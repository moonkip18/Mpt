//! Port of `lib/core/oauth/*` — PKCE helpers, loopback server, Google flow.

use base64::Engine;
use sha2::{Digest, Sha256};

use crate::config::env_instance;
use crate::network::{classify_failure, client_for, Profile, SocksRoute};
use crate::localization::tr_msg;

const CHARSET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";

pub struct OAuthException {
    pub message: String,
    pub is_cancelled: bool,
}

pub struct OAuthUserInfo {
    pub provider: String,
    pub social_id: String,
    pub email: String,
    pub name: String,
}

fn secure_pick(len: usize) -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..len)
        .map(|_| CHARSET[rng.gen_range(0..CHARSET.len())] as char)
        .collect()
}

/// PKCE verifier (64), S256 challenge, and CSRF state — matches `OAuthPkce`.
pub struct OAuthPkce;

impl OAuthPkce {
    pub fn generate_verifier(length: usize) -> String {
        secure_pick(length)
    }

    pub fn generate_challenge(verifier: &str) -> String {
        let digest = Sha256::digest(verifier.as_bytes());
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
    }

    pub fn generate_state(length: usize) -> String {
        secure_pick(length)
    }

    pub fn decode_jwt_payload(jwt: &str) -> Result<serde_json::Value, String> {
        let parts: Vec<&str> = jwt.split('.').collect();
        if parts.len() != 3 {
            return Err(tr_msg(
                "oauth_invalid_jwt_structure",
                None,
                Some("Token JWT inválido: estrutura incorreta"),
            ));
        }
        let mut payload = parts[1].to_string();
        match payload.len() % 4 {
            2 => payload.push_str("=="),
            3 => payload.push('='),
            _ => {}
        }
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&payload)
            .map_err(|_| "invalid base64".to_string())?;
        let decoded = String::from_utf8_lossy(&bytes);
        let json: serde_json::Value = serde_json::from_str(&decoded)
            .map_err(|_| {
                tr_msg(
                    "oauth_invalid_jwt_payload",
                    None,
                    Some("Payload JWT não é um objeto JSON válido"),
                )
            })?;
        if json.is_object() {
            Ok(json)
        } else {
            Err(tr_msg(
                "oauth_invalid_jwt_payload",
                None,
                Some("Payload JWT não é um objeto JSON válido"),
            ))
        }
    }
}

/// Loopback HTTP server for the desktop auth redirect (port in, params out).
pub struct OAuthDesktopService {
    pub active_port: Option<u16>,
    pub auth_url: String,
    /// Shared with the auth worker so a cancel request ends the loopback wait
    /// promptly instead of blocking the worker for the entire timeout.
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl OAuthDesktopService {
    pub fn new() -> Self {
        Self {
            active_port: None,
            auth_url: String::new(),
            cancelled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    pub fn cancel_handle(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.cancelled.clone()
    }

    pub fn set_cancel_handle(&mut self, cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        self.cancelled = cancelled;
    }

    /// Starts a one-shot listener on 127.0.0.1:0 and blocks until the browser
    /// returns with `code`/`state`, or `timeout` elapses. Returns the callback
    /// query parameters.
    pub fn start_auth_flow(
        &mut self,
        auth_url_builder: impl FnOnce(u16) -> String,
        expected_state: Option<&str>,
        timeout: std::time::Duration,
    ) -> Result<std::collections::HashMap<String, String>, OAuthException> {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| OAuthException {
            message: format!("Could not start local callback server: {e}"),
            is_cancelled: false,
        })?;
        let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        self.active_port = Some(port);
        let url = auth_url_builder(port);
        self.auth_url = url.clone();

        // Open the default browser (parity with `url_launcher`).
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", &url])
            .spawn();

        listener
            .set_nonblocking(true)
            .map_err(|_| OAuthException {
                message: "listener setup failed".into(),
                is_cancelled: false,
            })?;

        // Non-blocking accept, polled so the deadline or a cancel still fires
        // with no traffic.
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if self.cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(OAuthException {
                    message: "Sign-in cancelled.".into(),
                    is_cancelled: true,
                });
            }
            if std::time::Instant::now() >= deadline {
                return Err(OAuthException {
                    message: "Sign-in timed out. Please try again.".into(),
                    is_cancelled: false,
                });
            }
            let stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(40));
                    continue;
                }
                Err(_) => continue,
            };
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .ok();
            let mut reader = BufReader::new(stream.try_clone().map_err(|_| OAuthException {
                message: "stream error".into(),
                is_cancelled: false,
            })?);
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_err() || request_line.is_empty() {
                continue;
            }
            // Drain headers so the browser finishes the request.
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(n) if line == "\r\n" || line == "\n" || n == 0 => break,
                    Ok(_) => continue,
                    Err(_) => break,
                }
            }

            // GET /?code=...&state=...
            let target = request_line.split_whitespace().nth(1).unwrap_or("/");
            let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
            let mut params: std::collections::HashMap<String, String> = Default::default();
            for pair in query.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    params.insert(
                        k.to_string(),
                        urlencoding_decode(v),
                    );
                }
            }

            let success = params.contains_key("code") && !params.contains_key("error");
            if let Some(expected) = expected_state {
                if params.get("state").map(String::as_str) != Some(expected) {
                    // Wrong state: keep listening rather than accepting a spoof.
                    let mut stream2 = stream.try_clone().unwrap_or(stream);
                    let _ = stream2.write_all(http_response(&error_page()).as_bytes());
                    continue;
                }
            }

            let page = if success { success_page() } else { error_page() };
            let mut writer = stream;
            let _ = writer.write_all(http_response(&page).as_bytes());

            if success {
                return Ok(params);
            }
            let message = params
                .get("error_description")
                .cloned()
                .or_else(|| params.get("error").cloned())
                .unwrap_or_else(|| "Authentication was cancelled.".into());
            return Err(OAuthException { message, is_cancelled: false });
        }
    }
}

fn urlencoding_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = &s[i + 1..i + 3];
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(bytes[i]);
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Wrap the callback HTML in a valid HTTP/1.1 response; browsers treat a bare
/// body without a status line as malformed (HTTP/0.9 fallback).
fn http_response(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn success_page() -> String {
    format!(
        r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>MPT — Sign in</title>
<style>
body {{ margin:0; background:#050506; color:#E9EAEC; font-family:'Segoe UI',sans-serif;
display:flex; align-items:center; justify-content:center; height:100vh; }}
.card {{ text-align:center; padding:48px; }}
.badge {{ display:inline-block; font-size:10px; letter-spacing:2px; text-transform:uppercase;
color:#6E8F72; border:1px solid #14FFFFFF; border-radius:999px; padding:4px 12px; margin-bottom:24px; }}
h1 {{ font-family:Georgia,serif; font-weight:400; font-size:34px; margin:0 0 12px; }}
p {{ color:#8B8F97; font-size:14px; line-height:1.6; max-width:380px; margin:0 auto; }}
.tag {{ margin-top:36px; font-size:11px; letter-spacing:3px; color:#565A61; }}
</style></head>
<body><div class="card">
<div class="badge">Connected</div>
<h1>Login successful!</h1>
<p>You can now close this tab and return to <strong>MPT</strong>.</p>
<div class="tag">MPT — DESKTOP STUDY TIMER</div>
</div></body></html>"#
    )
}

fn error_page() -> String {
    format!(
        r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>MPT — Sign in</title>
<style>
body {{ margin:0; background:#050506; color:#E9EAEC; font-family:'Segoe UI',sans-serif;
display:flex; align-items:center; justify-content:center; height:100vh; }}
.card {{ text-align:center; padding:48px; }}
.badge {{ display:inline-block; font-size:10px; letter-spacing:2px; text-transform:uppercase;
color:#C8433C; border:1px solid #24FFFFFF; border-radius:999px; padding:4px 12px; margin-bottom:24px; }}
h1 {{ font-family:Georgia,serif; font-weight:400; font-size:34px; margin:0 0 12px; }}
p {{ color:#8B8F97; font-size:14px; line-height:1.6; max-width:380px; margin:0 auto; }}
.tag {{ margin-top:36px; font-size:11px; letter-spacing:3px; color:#565A61; }}
</style></head>
<body><div class="card">
<div class="badge">Error</div>
<h1>Authentication failed</h1>
<p>An error occurred during authentication. Return to <strong>MPT</strong> to try again.</p>
<div class="tag">MPT — DESKTOP STUDY TIMER</div>
</div></body></html>"#
    )
}

/// Google OAuth: PKCE authorization-code flow through the loopback server.
pub struct GoogleOAuthService {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub desktop: OAuthDesktopService,
}

impl GoogleOAuthService {
    pub fn new() -> Self {
        let env = env_instance();
        let client_id = env.get_google_client_id();
        let secret = env.get_google_client_secret();
        Self {
            client_id,
            client_secret: if secret.is_empty() { None } else { Some(secret) },
            desktop: OAuthDesktopService::new(),
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.client_id.is_empty()
    }

    pub fn cancel(&self) {
        self.desktop
            .cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn authenticate(
        &mut self,
        timeout: std::time::Duration,
    ) -> Result<OAuthUserInfo, OAuthException> {
        if self.client_id.is_empty() {
            return Err(OAuthException {
                message: tr_msg(
                    "oauth_google_missing_client_id",
                    None,
                    Some("Google Client ID não configurado no arquivo .env."),
                ),
                is_cancelled: false,
            });
        }

        let verifier = OAuthPkce::generate_verifier(64);
        let challenge = OAuthPkce::generate_challenge(&verifier);
        let state = OAuthPkce::generate_state(32);
        let client_id = self.client_id.clone();
        let expected_state = state.clone();

        let callback = self.desktop.start_auth_flow(
            |port| {
                let redirect = format!("http://127.0.0.1:{port}");
                format!(
                    "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope=openid%20email%20profile&code_challenge={}&code_challenge_method=S256&state={}&nonce={}&prompt=select_account",
                    urlencoding_encode(&client_id),
                    urlencoding_encode(&redirect),
                    urlencoding_encode(&challenge),
                    urlencoding_encode(&expected_state),
                    urlencoding_encode(&expected_state),
                )
            },
            Some(&expected_state),
            timeout,
        )?;

        let code = callback
            .get("code")
            .cloned()
            .filter(|c| !c.is_empty())
            .ok_or_else(|| OAuthException {
                message: tr_msg(
                    "oauth_google_no_code",
                    None,
                    Some("Código de autorização não recebido do Google."),
                ),
                is_cancelled: false,
            })?;

        let port = self.desktop.active_port.unwrap_or(0);
        let redirect_uri = format!("http://127.0.0.1:{port}");

        // Token exchange (form-encoded).
        let mut form: std::collections::HashMap<String, String> = Default::default();
        form.insert("client_id".into(), self.client_id.clone());
        form.insert("code".into(), code);
        form.insert("code_verifier".into(), verifier);
        form.insert("grant_type".into(), "authorization_code".into());
        form.insert("redirect_uri".into(), redirect_uri);
        if let Some(secret) = self.client_secret.clone() {
            if !secret.is_empty() {
                form.insert("client_secret".into(), secret);
            }
        }

        // The token request is a separate profile from the browser. Turning on
        // MPT's SOCKS does not silently opt Google sign-in into that route.
        let client = client_for(&Profile::Google, proxy_url)
            .map_err(|message| OAuthException { message, is_cancelled: false })?;
        let resp = client
            .post("https://oauth2.googleapis.com/token")
            .form(&form)
            .send()
            .map_err(|e| OAuthException { message: classify_failure(proxy_url, &e), is_cancelled: false })?;
        if !resp.status().is_success() {
            return Err(OAuthException {
                message: format!("Google sign-in returned HTTP {}.", resp.status().as_u16()),
                is_cancelled: false,
            });
        }
        let token_data: serde_json::Value = resp
            .json()
            .unwrap_or(serde_json::Value::Object(Default::default()));

        let id_token = token_data
            .get("id_token")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let Some(id_token) = id_token else {
            let error_desc = token_data
                .get("error_description")
                .or_else(|| token_data.get("error"))
                .map(|v| v.to_string().trim_matches('"').to_string())
                .unwrap_or_else(|| {
                    tr_msg(
                        "oauth_google_token_exchange_failed",
                        None,
                        Some("Falha ao trocar código Google por token"),
                    )
                });
            return Err(OAuthException { message: error_desc, is_cancelled: false });
        };

        let payload = validate_id_token(&id_token, &self.client_id, proxy_url, &expected_state)
            .map_err(|message| OAuthException { message, is_cancelled: false })?;
        let social_id = payload.get("sub").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let email = payload.get("email").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let name = payload
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if !email.is_empty() {
                    email.split('@').next().unwrap_or("").to_string()
                } else {
                    tr_msg("oauth_google_user", None, Some("Usuário Google"))
                }
            });

        Ok(OAuthUserInfo { provider: "Google".into(), social_id, email, name })
    }
}

/// Verify a Google ID token against signing keys and bind it to this client and
/// this login. A response from the token endpoint alone does not make an
/// arbitrary unsigned `sub` safe to pass into YPT's social sign-in API.
fn validate_id_token(token: &str, client_id: &str, socks: Option<&SocksRoute>, nonce: &str) -> Result<serde_json::Value, String> {
    let fetched = client_for(&Profile::Google, socks)
        .and_then(|client| {
            client.get("https://www.googleapis.com/oauth2/v3/certs").send()
                .map_err(|e| classify_failure(socks, &e))
        })
        .and_then(|response| {
            if !response.status().is_success() {
                return Err(format!("Google key lookup returned HTTP {}.", response.status().as_u16()));
            }
            response.json::<serde_json::Value>().map_err(|_| "Google returned invalid signing keys.".to_string())
        });
    let now = chrono::Utc::now().timestamp();
    let mut cache = JWKS.lock().unwrap_or_else(|e| e.into_inner());
    match fetched {
        Ok(keys) if keys.get("keys").is_some_and(|k| k.is_array()) => {
            let fresh = keys["keys"].as_array().cloned().unwrap_or_default();
            // This response came over TLS from Google's fixed cert endpoint.
            // Use its signing keys for this login and keep them as fallback.
            let result = validate_google_id_token(token, client_id, &fresh, &[], &now, Some(nonce));
            *cache = Some(JwksCache { fetched_at: now, keys: fresh.clone() });
            result
        }
        Err(_) if cache.as_ref().is_some_and(|c| now.saturating_sub(c.fetched_at) < 600) => {
            let keys = cache.as_ref().unwrap().keys.clone();
            validate_google_id_token(token, client_id, &[], &keys, now, Some(nonce))
        }
        Ok(keys) => {
            // Some valid responses have no explicit key list when a key was
            // rotated; cached signatures still work for up to ten minutes.
            if let Some(keys) = cache.as_ref().filter(|c| now.saturating_sub(c.fetched_at) < 600).map(|c| c.keys.clone()) {
                validate_google_id_token(token, client_id, &[], &keys, now, Some(nonce))
            } else {
                Err("Google returned no signing keys.".into())
            }
        }
        Err(message) => Err(message),
    }
}

struct JwksCache {
    fetched_at: i64,
    keys: Vec<serde_json::Value>,
}

static JWKS: std::sync::Mutex<Option<JwksCache>> = std::sync::Mutex::new(None);

fn validate_google_id_token(
    token: &str,
    client_id: &str,
    fetched_keys: &[serde_json::Value],
    cached_keys: &[serde_json::Value],
    now: i64,
    expected_nonce: Option<&str>,
) -> Result<serde_json::Value, String> {
    use base64::Engine;
    use ring::rsa::RsaPublicKeyComponents;
    use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_3072_8192_SHA384, RsaParameters};
    let invalid = || "Google identity could not be verified. Try signing in again.".to_string();
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 || client_id.is_empty() {
        return Err(invalid());
    }
    let decode = |part: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(part).map_err(|_| invalid());
    let header: serde_json::Value = serde_json::from_slice(&decode(parts[0])?).map_err(|_| invalid())?;
    let payload: serde_json::Value = serde_json::from_slice(&decode(parts[1])?).map_err(|_| invalid())?;
    let signature = decode(parts[2])?;
    if header.get("alg").and_then(|v| v.as_str()) != Some("RS256") {
        return Err(invalid());
    }
    if header.get("typ").and_then(|v| v.as_str()).is_some_and(|typ| typ != "JWT") {
        return Err(invalid());
    }
    let Some(kid) = header.get("kid").and_then(|v| v.as_str()) else { return Err(invalid()); };
    let key = fetched_keys.iter().chain(cached_keys.iter()).find(|k| {
        k.get("kid").and_then(|v| v.as_str()) == Some(kid)
            && k.get("use").and_then(|v| v.as_str()).is_none_or(|value| value == "sig")
            && k.get("alg").and_then(|v| v.as_str()).is_none_or(|alg| alg == "RS256")
    }).ok_or_else(invalid)?;
    let Some(n) = key.get("n").and_then(|v| v.as_str()) else { return Err(invalid()); };
    let Some(e) = key.get("e").and_then(|v| v.as_str()) else { return Err(invalid()); };
    let n = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(n).map_err(|_| invalid())?;
    let e = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(e).map_err(|_| invalid())?;
    if n.len() < 256 || n.len() > 1024 {
        return Err(invalid());
    }
    let params: &RsaParameters = if n.len() > 384 { &RSA_PKCS1_3072_8192_SHA384 } else { &RSA_PKCS1_2048_8192_SHA256 };
    let signed = format!("{}.{}", parts[0], parts[1]);
    RsaPublicKeyComponents { n: n.as_slice(), e: e.as_slice() }
        .verify(params, signed.as_bytes(), &signature).map_err(|_| invalid())?;

    let iss = payload.get("iss").and_then(|v| v.as_str());
    if !matches!(iss, Some("https://accounts.google.com") | Some("accounts.google.com")) {
        return Err(invalid());
    }
    let aud_ok = match payload.get("aud") {
        Some(serde_json::Value::String(id)) => id == client_id,
        Some(serde_json::Value::Array(ids)) => ids.len() == 1 && ids[0].as_str() == Some(client_id),
        _ => false,
    };
    if !aud_ok {
        return Err(invalid());
    }
    if let Some(azp) = payload.get("azp").and_then(|v| v.as_str()) {
        if azp != client_id { return Err(invalid()); }
    }
    let exp = payload.get("exp").and_then(|v| v.as_i64()).ok_or_else(invalid)?;
    let iat = payload.get("iat").and_then(|v| v.as_i64()).ok_or_else(invalid)?;
    // Small skew covers small clock differences; don't accept expired tokens.
    if now >= exp.saturating_add(60) || iat > now.saturating_add(60) {
        return Err(invalid());
    }
    if payload.get("sub").and_then(|v| v.as_str()).is_none_or(str::is_empty) {
        return Err(invalid());
    }
    if payload.get("nonce").and_then(|v| v.as_str()) != expected_nonce {
        return Err(invalid());
    }
    Ok(payload)
}

pub fn urlencoding_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
