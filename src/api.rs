//! Port of `lib/core/api/*` (Dio client + JWT interceptor).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use crate::constants::{BASE_URL, JWT_PREFIX, USER_AGENT};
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
    client: reqwest::blocking::Client,
    base_url: String,
    store: Arc<Mutex<Store>>,
}

impl ApiClient {
    pub fn new(store: Arc<Mutex<Store>>) -> Self {
        Self::with_base_url(store, BASE_URL)
    }

    pub fn with_base_url(store: Arc<Mutex<Store>>, base_url: &str) -> Self {
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::blocking::Client::new());
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            store,
        }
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

    fn build_request(&self, method: reqwest::Method, url: &str) -> reqwest::blocking::RequestBuilder {
        let mut req = self.client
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
        let mut builder = self.build_request(reqwest::Method::GET, &url);
        if let Some(q) = query {
            builder = builder.query(q);
        }
        self.send(builder)
    }

    /// Fetch raw bytes with the same auth headers, for CDN avatar images.
    pub fn get_bytes(&self, url: &str) -> Result<Vec<u8>, ApiError> {
        let response = self
            .build_request(reqwest::Method::GET, url)
            .send()
            .map_err(classify_send_error)?;
        let status = response.status().as_u16();
        // A 4xx is a failure too: a 404 avatar must not be cached as bytes.
        if status >= 400 {
            return Err(ApiError::Http(status, String::new()));
        }
        response.bytes().map(|b| b.to_vec()).map_err(|e| ApiError::Network(e.to_string()))
    }

    fn post_builder(
        &self,
        url: &str,
        body: &Value,
        is_form: bool,
    ) -> reqwest::blocking::RequestBuilder {
        if is_form {
            let mut b = self.client.post(url).header("User-Agent", USER_AGENT);
            if let Some(auth) = self.auth_header() {
                b = b.header("Authorization", auth);
            }
            b.form(&serde_json::from_value::<std::collections::HashMap<String, String>>(body.clone()).unwrap_or_default())
        } else {
            self.build_request(reqwest::Method::POST, url).json(body)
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
        self.send(self.post_builder(&url, body, is_form))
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
        self.send(self.post_builder(&url, body, is_form).timeout(timeout))
    }

    pub fn put(
        &self,
        path: &str,
        body: &Value,
        absolute_base: Option<&str>,
    ) -> Result<ApiResponse, ApiError> {
        let url = self.resolve_url(path, absolute_base);
        self.send(self.build_request(reqwest::Method::PUT, &url).json(body))
    }

    pub fn delete(
        &self,
        path: &str,
        query: Option<&[(&str, &str)]>,
        body: Option<&Value>,
        absolute_base: Option<&str>,
    ) -> Result<ApiResponse, ApiError> {
        let url = self.resolve_url(path, absolute_base);
        let mut builder = self.build_request(reqwest::Method::DELETE, &url);
        if let Some(q) = query {
            builder = builder.query(q);
        }
        if let Some(b) = body {
            builder = builder.json(b);
        }
        self.send(builder)
    }

    fn send(&self, builder: reqwest::blocking::RequestBuilder) -> Result<ApiResponse, ApiError> {
        let response = builder.send().map_err(classify_send_error)?;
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

fn classify_send_error(err: reqwest::Error) -> ApiError {
    if err.is_timeout() {
        ApiError::Timeout
    } else if err.is_connect() {
        ApiError::Network(err.to_string())
    } else {
        ApiError::Network(err.to_string())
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
