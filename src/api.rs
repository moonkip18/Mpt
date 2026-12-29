//! Port of `lib/core/api/*` (Dio client + JWT interceptor).

use std::sync::{Arc, Mutex};
use std::time::Duration;


use serde_json::Value;

use crate::constants::{BASE_URL, JWT_PREFIX, USER_AGENT};
use crate::network::{client_for, classify_failure, Profile, Route, SocksRoute};
use crate::settings::SettingsState;
use crate::store::Store;

pub const KEY_JWT_TOKEN: &str = "jwt_token";

#[derive(Debug)]
pub enum ApiError {
    Timeout,
    Network(String),
    Http(u16, String),
    Decode(String),
}

impl ApiError {
    pub fn is_timeout(&self) -> bool {
        matches!(self, ApiError::Timeout)
    }

    pub fn is_connection(&self) -> bool {
        matches!(self, ApiError::Network(_))
    }

    pub fn status_code(&self) -> Option<u16> {
        match self {
            ApiError::Http(code, _) => Some(*code),
            _ => None,
        }
    }

    pub fn response_data(&self) -> Option<&str> {
        match self {
            ApiError::Http(_, body) => Some(body),
            _ => None,
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Timeout => write!(f, "connection timed out"),
            ApiError::Network(msg) => write!(f, "connection error: {msg}"),
            ApiError::Http(code, _) => write!(f, "HTTP {code}"),
            ApiError::Decode(msg) => write!(f, "decode error: {msg}"),
        }
    }
}

impl std::error::Error for ApiError {}

pub struct ApiResponse {
    pub status: Option<u16>,
    pub data: Value,
}

pub struct ApiClient {
    /// Kept beside the route: when settings change the next request swaps the
    /// whole client (and its pool), never mutates routing of an existing request.
    route: Mutex<Option<Route>>,
    client: Mutex<Option<reqwest::blocking::Client>>,
    base_url: String,
    store: Arc<Mutex<Store>>,
}

impl ApiClient {
    pub fn new(store: Arc<Mutex<Store>>) -> Self {
        Self::with_base_url(store, BASE_URL)
    }

    pub fn with_base_url(store: Arc<Mutex<Store>>, base_url: &str) -> Self {
        let client = Self {
            route: Mutex::new(None),
            client: Mutex::new(None),
            base_url: base_url.trim_end_matches('/').to_string(),
            store,
        };
        client.prepare();
        client
    }

    /// The live saved YPT route, read only when selecting/recycling a pool.
    pub fn selected_route(&self) -> Option<SocksRoute> {
        let settings = SettingsState::from_store(&*self.store.lock().ok()?);
        settings.configured_proxy_route()
    }

    /// Read the current saved route and keep the current pooled client if the
    /// selection is unchanged. A switch/port/host change updates every profile
    /// on its next request, including the already-running timer/group threads.
    pub fn prepare(&self) -> Option<SocksRoute> {
        let socks = self.selected_route();
        let wanted = Route { profile: Profile::Ypt, socks };
        let mut route = self.route.lock().unwrap_or_else(|e| e.into_inner());
        let mut slot = self.client.lock().unwrap_or_else(|e| e.into_inner());
        if route.as_ref() == Some(&wanted) && slot.is_some() {
            return wanted.socks.clone();
        }
        // Force closure of the previous pool (it may still hold a healthy old
        // route). If the new route cannot be built, drop the stale client too:
        // remote traffic must not silently continue via the old connection.
        let old = slot.take();
        *route = Some(wanted.clone());
        drop(route);
        drop(slot);
        drop(old);
        let intended = wanted.socks.clone();
        match client_for(&wanted.profile, intended.as_ref()) {
            Ok(client) => {
                *self.client.lock().unwrap_or_else(|e| e.into_inner()) = Some(client);
            }
            Err(_) => {
                // Do not silently fall back on bare Client::new(); callers get a
                // typed network error instead of sending via an unintended path.
                self.route.lock().unwrap_or_else(|e| e.into_inner()).take();
            }
        }
        intended
    }

    fn current_client(&self) -> Result<reqwest::blocking::Client, ApiError> {
        let socks = self.prepare();
        self.client
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| ApiError::Network(match socks {
                Some(route) => format!("Could not set up SOCKS5 {}. Check the host and port.", route.authority()),
                None => "Could not initialize the HTTP client.".into(),
            }))
    }

    fn resolve_url(&self, path: &str, absolute_base: Option<&str>) -> String {
        if path.starts_with("http://") || path.starts_with("https://") {
            return path.to_string();
        }
        let base = absolute_base
            .map(str::to_string)
            .unwrap_or_else(|| self.base_url.clone());
        if path.starts_with('/') {
            format!("{base}{path}")
        } else {
            format!("{base}/{path}")
        }
    }

    fn token(&self) -> Option<String> {
        let store = self.store.lock().ok()?;
        store
            .secure_get(KEY_JWT_TOKEN)
            .filter(|t| !t.is_empty())
            .or_else(|| store.prefs_get_string(KEY_JWT_TOKEN).filter(|t| !t.is_empty()))
    }

    fn auth_header(&self) -> Option<String> {
        self.token().map(|t| format!("{JWT_PREFIX}{t}"))
    }

    fn build_request(
        &self,
        client: &reqwest::blocking::Client,
        method: reqwest::Method,
        url: &str,
    ) -> reqwest::blocking::RequestBuilder {
        let mut req = client
            .request(method, url)
            .header("User-Agent", USER_AGENT)
            .header("Content-Type", "application/json");
        if let Some(auth) = self.auth_header() {
            req = req.header("Authorization", auth);
        }
        req
    }

    pub fn get(
        &self,
        path: &str,
        query: Option<&[(&str, &str)]>,
        absolute_base: Option<&str>,
    ) -> Result<ApiResponse, ApiError> {
        let url = self.resolve_url(path, absolute_base);
        let client = self.current_client()?;
        let mut builder = self.build_request(&client, reqwest::Method::GET, &url);
        if let Some(q) = query {
            builder = builder.query(q);
        }
        self.send(builder)
    }

    /// Fetch raw bytes with the same auth headers, for CDN avatar images.
    pub fn get_bytes(&self, url: &str) -> Result<Vec<u8>, ApiError> {
        let client = self.current_client()?;
        let response = self
            .build_request(&client, reqwest::Method::GET, url)
            .send()
            .map_err(|e| classify_api_error(self.selected_route().as_ref(), e))?;
        let status = response.status().as_u16();
        // A 4xx is a failure too: a 404 avatar must not be cached as bytes.
        if status >= 400 {
            return Err(ApiError::Http(status, String::new()));
        }
        response.bytes().map(|b| b.to_vec()).map_err(|e| classify_api_error(self.selected_route().as_ref(), e))
    }

    fn post_builder(
        &self,
        client: &reqwest::blocking::Client,
        url: &str,
        body: &Value,
        is_form: bool,
    ) -> reqwest::blocking::RequestBuilder {
        if is_form {
            let mut b = client.post(url).header("User-Agent", USER_AGENT);
            if let Some(auth) = self.auth_header() {
                b = b.header("Authorization", auth);
            }
            b.form(&serde_json::from_value::<std::collections::HashMap<String, String>>(body.clone()).unwrap_or_default())
        } else {
            self.build_request(client, reqwest::Method::POST, url).json(body)
        }
    }

    pub fn post(
        &self,
        path: &str,
        body: &Value,
        absolute_base: Option<&str>,
        is_form: bool,
    ) -> Result<ApiResponse, ApiError> {
        let url = self.resolve_url(path, absolute_base);
        let client = self.current_client()?;
        self.send(self.post_builder(&client, &url, body, is_form))
    }

    /// Same as `post`, with a tighter per-request timeout than the client's
    /// 15 s default (used by the best-effort session restore).
    pub fn post_with_timeout(
        &self,
        path: &str,
        body: &Value,
        absolute_base: Option<&str>,
        is_form: bool,
        timeout: Duration,
    ) -> Result<ApiResponse, ApiError> {
        let url = self.resolve_url(path, absolute_base);
        let client = self.current_client()?;
        self.send(self.post_builder(&client, &url, body, is_form).timeout(timeout))
    }

    pub fn put(
        &self,
        path: &str,
        body: &Value,
        absolute_base: Option<&str>,
    ) -> Result<ApiResponse, ApiError> {
        let url = self.resolve_url(path, absolute_base);
        let client = self.current_client()?;
        self.send(self.build_request(&client, reqwest::Method::PUT, &url).json(body))
    }

    pub fn delete(
        &self,
        path: &str,
        query: Option<&[(&str, &str)]>,
        body: Option<&Value>,
        absolute_base: Option<&str>,
    ) -> Result<ApiResponse, ApiError> {
        let url = self.resolve_url(path, absolute_base);
        let client = self.current_client()?;
        let mut builder = self.build_request(&client, reqwest::Method::DELETE, &url);
        if let Some(q) = query {
            builder = builder.query(q);
        }
        if let Some(b) = body {
            builder = builder.json(b);
        }
        self.send(builder)
    }

    fn send(&self, builder: reqwest::blocking::RequestBuilder) -> Result<ApiResponse, ApiError> {
        let response = builder.send().map_err(|e| classify_api_error(self.selected_route().as_ref(), e))?;
        let status = response.status().as_u16();
        let body_text = response.text().unwrap_or_default();
        let data = if body_text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&body_text).unwrap_or(Value::String(body_text.clone()))
        };
        // Dio validateStatus: < 500 is treated as a normal response.
        if status >= 500 {
            return Err(ApiError::Http(status, body_text));
        }
        Ok(ApiResponse {
            status: Some(status),
            data,
        })
    }
}

fn classify_api_error(route: Option<&SocksRoute>, err: reqwest::Error) -> ApiError {
    let message = classify_failure(route, &err);
    if err.is_timeout() { ApiError::Timeout } else { ApiError::Network(message) }
}

#[cfg(test)]
mod route_tests {
    use super::*;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn proxy_switching_recycles_pool_and_off_keeps_the_saved_endpoint() {
        let store = Arc::new(Mutex::new(Store::in_memory()));
        {
            let mut s = store.lock().unwrap();
            s.secure_set(KEY_JWT_TOKEN, "offline-test-placeholder");
            s.prefs_set_string(KEY_JWT_TOKEN, "offline-test-placeholder");
        }
        let api = ApiClient::with_base_url(store.clone(), "http://127.0.0.1:1");
        assert_eq!(api.selected_route(), None);
        api.prepare();
        assert_eq!(api.prepare(), None);
        {
            let mut s = store.lock().unwrap();
            s.prefs_set_bool("mpt_socks5_enabled", true);
            s.prefs_set_string("mpt_socks5_host", "127.0.0.1");
            s.prefs_set_int("mpt_socks5_port", 19999);
        }
        assert_eq!(api.prepare().map(|r| r.authority()).as_deref(), Some("127.0.0.1:19999"));
        api.prepare();
        store.lock().unwrap().prefs_set_bool("mpt_socks5_enabled", false);
        assert_eq!(api.selected_route(), None);
        assert!(api.prepare().is_none());
        assert_eq!(store.lock().unwrap().prefs_get_int("mpt_socks5_port"), Some(19999));
    }

    #[test]
    fn proxy_change_takes_effect_on_the_next_already_running_client_request() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut hello = [0u8; 3];
            stream.read_exact(&mut hello).unwrap();
            assert_eq!(hello, [5, 1, 0]);
            stream.write_all(&[5, 0]).unwrap();
            // Consume the domain destination, including the hostname in the
            // SOCKS request rather than a pre-resolved IP. `socks5h` does DNS
            // at the proxy; the injected non-routable `.invalid` domain would
            // fail locally if reqwest resolved it before the handshake.
            let mut head = [0u8; 5];
            stream.read_exact(&mut head).unwrap();
            let len = head[4] as usize;
            let mut destination = vec![0u8; len];
            stream.read_exact(&mut destination).unwrap();
            let mut port = [0u8; 2];
            stream.read_exact(&mut port).unwrap();
            (head[3], destination, u16::from_be_bytes(port))
        });
        let store = Arc::new(Mutex::new(Store::in_memory()));
        {
            let mut s = store.lock().unwrap();
            s.secure_set(KEY_JWT_TOKEN, "offline-test-placeholder");
            s.prefs_set_string(KEY_JWT_TOKEN, "offline-test-placeholder");
            s.prefs_set_bool("mpt_socks5_enabled", false);
            s.prefs_set_string("mpt_socks5_host", "127.0.0.1");
            s.prefs_set_int("mpt_socks5_port", proxy_addr.port() as i64);
        }
        let api = ApiClient::with_base_url(store.clone(), "http://ypt.example.invalid");
        api.prepare(); // This client was already in use before the user enabled SOCKS.
        store.lock().unwrap().prefs_set_bool("mpt_socks5_enabled", true);
        // The proxy closes after the handshake; this must get as far as SOCKS,
        // not quietly continue using the old direct pool.
        assert!(api.get("/probe", None, None).is_err());
        let (atyp, domain, port) = handle.join().unwrap();
        assert_eq!(atyp, 3);
        assert_eq!(domain.as_slice(), b"ypt.example.invalid");
        assert_eq!(port, 80);
        assert!(store.lock().unwrap().prefs_get_bool("mpt_socks5_enabled") == Some(true));
        assert!(api.selected_route().is_some());
        assert_eq!(json!({}), json!({}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Answers one HTTP request and returns the raw request text.
    fn serve_once(status: &str, body: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let status = status.to_string();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut data = Vec::new();
            let mut buf = [0u8; 1024];
            loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let header_end = pos + 4;
                    let headers = String::from_utf8_lossy(&data[..header_end]).to_lowercase();
                    let content_length = headers
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if data.len() >= header_end + content_length {
                        break;
                    }
                }
            }
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            String::from_utf8_lossy(&data).to_string()
        });
        (format!("http://{addr}"), handle)
    }

    fn client_at(base: &str) -> ApiClient {
        ApiClient::with_base_url(Arc::new(Mutex::new(Store::in_memory())), base)
    }

    #[test]
    fn get_bytes_rejects_4xx_and_returns_body_on_200() {
        let (base, handle) = serve_once("404 Not Found", "missing");
        let c = client_at(&base);
        match c.get_bytes(&format!("{base}/missing.png")) {
            Err(ApiError::Http(404, _)) => {}
            other => panic!("expected HTTP 404, got {other:?}"),
        }
        handle.join().unwrap();

        let (base, handle) = serve_once("200 OK", "hello");
        let bytes = c.get_bytes(&format!("{base}/ok.png")).unwrap();
        assert_eq!(bytes, b"hello");
        handle.join().unwrap();
    }

    #[test]
    fn post_sends_json_without_authorization_when_no_token() {
        let (base, handle) = serve_once("200 OK", "{\"s\":true}");
        let c = client_at(&base);
        let resp = c
            .post("/study/stop", &json!({"subject_id": 1}), None, false)
            .unwrap();
        assert_eq!(resp.status, Some(200));
        assert_eq!(resp.data["s"], json!(true));
        let req = handle.join().unwrap();
        assert!(req.starts_with("POST /study/stop HTTP/1.1"));
        assert!(req.contains("\"subject_id\":1"));
        assert!(!req.to_lowercase().contains("authorization:"));
    }

    #[test]
    fn post_includes_jwt_header_when_token_is_stored() {
        let store = Arc::new(Mutex::new(Store::in_memory()));
        store.lock().unwrap().prefs_set_string(KEY_JWT_TOKEN, "tok");
        let (base, handle) = serve_once("200 OK", "{\"s\":true}");
        let c = ApiClient::with_base_url(store, &base);
        c.post("/study/stop", &json!({}), None, false).unwrap();
        let req = handle.join().unwrap();
        assert!(req.to_lowercase().contains("authorization: jwt tok"));
    }

    #[test]
    fn server_error_is_returned_as_http_error() {
        let (base, handle) = serve_once("500 Internal Server Error", "boom");
        let c = client_at(&base);
        let err = c
            .post("/x", &json!({}), None, false)
            .err()
            .expect("expected an error");
        match err {
            ApiError::Http(500, body) => assert_eq!(body, "boom"),
            other => panic!("expected HTTP 500, got {other:?}"),
        }
        handle.join().unwrap();
    }
}
