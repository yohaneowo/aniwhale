//! A tiny blocking HTTP abstraction so every network call can be replaced by a
//! recorder in tests (the dry-run gate tests assert on it).

use anyhow::Result;
use serde_json::Value;
use std::fmt;
use std::io::Read;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
        }
    }
}

#[derive(Clone)]
pub struct Request {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Value>,
}

/// Headers that carry credentials are never printed.
pub fn is_secret_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "authorization" || n.contains("secret") || n == "cookie"
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers: Vec<(String, String)> = self.headers.iter().map(|(k, v)| (k.clone(), if is_secret_header(k) { "***".into() } else { v.clone() })).collect();
        let body = self.body.as_ref().map(|b| redact_json(b.clone()));
        f.debug_struct("Request").field("method", &self.method).field("url", &site_only(&self.url)).field("headers", &headers).field("body", &body).finish()
    }
}

/// For Debug output: the site, not the path or the query (a key can be in either).
fn site_only(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => format!("{}://{}{}/…", u.scheme(), u.host_str().unwrap_or("-"), u.port().map(|p| format!(":{p}")).unwrap_or_default()),
        Err(_) => "…".into(),
    }
}

/// Replace token-like fields in a JSON value (for logs and Debug output).
pub fn redact_json(mut v: Value) -> Value {
    const KEYS: &[&str] = &["access_token", "refresh_token", "code", "code_verifier", "client_secret", "token"];
    fn walk(v: &mut Value) {
        match v {
            Value::Object(m) => {
                for (k, x) in m.iter_mut() {
                    if KEYS.contains(&k.as_str()) {
                        *x = Value::String("***".into());
                    } else {
                        walk(x);
                    }
                }
            }
            Value::Array(a) => a.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut v);
    v
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    pub fn json(&self) -> Result<Value> {
        if self.body.trim().is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_str(&self.body)?)
    }
}

pub trait Http: Send + Sync {
    fn send(&self, req: &Request) -> Result<Response>;

    /// The status and the body as it is, for pictures ([`Response`] holds text).
    /// A body longer than `limit` is an error.
    fn bytes(&self, req: &Request, limit: u64) -> Result<(u16, Vec<u8>)> {
        let resp = self.send(req)?;
        within(resp.body.into_bytes(), limit).map(|b| (resp.status, b))
    }
}

fn within(body: Vec<u8>, limit: u64) -> Result<Vec<u8>> {
    anyhow::ensure!(body.len() as u64 <= limit, "回應超過 {limit} 位元組");
    Ok(body)
}

/// Real transport (rustls via ureq).
pub struct UreqHttp {
    agent: ureq::Agent,
}

impl Default for UreqHttp {
    fn default() -> Self {
        let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(15)).timeout(Duration::from_secs(60)).redirects(0).build();
        UreqHttp { agent }
    }
}

impl UreqHttp {
    fn call(&self, req: &Request) -> Result<ureq::Response> {
        let mut r = self.agent.request(req.method.as_str(), &req.url);
        for (k, v) in &req.headers {
            r = r.set(k, v);
        }
        let result = match &req.body {
            Some(b) => r.send_json(b.clone()),
            None => r.call(),
        };
        match result {
            Ok(resp) | Err(ureq::Error::Status(_, resp)) => Ok(resp),
            Err(e) => Err(anyhow::anyhow!("{} {}: {}", req.method.as_str(), strip_query(&req.url), e)),
        }
    }
}

impl Http for UreqHttp {
    fn send(&self, req: &Request) -> Result<Response> {
        let resp = self.call(req)?;
        let status = resp.status();
        let headers = resp.headers_names().into_iter().filter_map(|n| resp.header(&n).map(|v| (n.clone(), v.to_string()))).collect();
        let body = resp.into_string()?;
        Ok(Response { status, headers, body })
    }

    fn bytes(&self, req: &Request, limit: u64) -> Result<(u16, Vec<u8>)> {
        let resp = self.call(req)?;
        let status = resp.status();
        let mut body = vec![];
        resp.into_reader().take(limit.saturating_add(1)).read_to_end(&mut body)?;
        Ok((status, within(body, limit)?))
    }
}

/// For error messages: never echo query strings (they may carry keys).
pub fn strip_query(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

/// A request that got an HTTP error status. The message is the one the app
/// always showed ("GET /path → HTTP 500", no query string); the status can
/// be read back with [`status_of`] so a caller may treat a server error
/// differently from a bad answer (phase 1 read test L1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusError {
    pub method: &'static str,
    /// without the query string
    pub url: String,
    pub status: u16,
}

impl fmt::Display for StatusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} → HTTP {}", self.method, self.url, self.status)
    }
}

impl std::error::Error for StatusError {}

impl StatusError {
    pub fn new(method: Method, url: &str, status: u16) -> Self {
        StatusError { method: method.as_str(), url: strip_query(url).to_string(), status }
    }
}

/// The HTTP status of the first [`StatusError`] in the chain, if any.
pub fn status_of(e: &anyhow::Error) -> Option<u16> {
    e.chain().find_map(|c| c.downcast_ref::<StatusError>()).map(|s| s.status)
}

/// A temporary failure on the server side: 5xx, or 429 after every retry.
/// Asking again later may work; nothing is known about the answer.
pub fn is_temporary(e: &anyhow::Error) -> bool {
    status_of(e).is_some_and(|s| s == 429 || (500..600).contains(&s))
}

/// Test double: records every request and answers from a closure.
pub struct Recorder {
    pub log: Mutex<Vec<Request>>,
    pub answer: Box<dyn Fn(&Request) -> Response + Send + Sync>,
}

impl Recorder {
    pub fn new(answer: impl Fn(&Request) -> Response + Send + Sync + 'static) -> Self {
        Recorder { log: Mutex::new(vec![]), answer: Box::new(answer) }
    }
    pub fn requests(&self) -> Vec<Request> {
        self.log.lock().unwrap().clone()
    }
    pub fn count(&self, method: Method) -> usize {
        self.log.lock().unwrap().iter().filter(|r| r.method == method).count()
    }
}

impl Http for Recorder {
    fn send(&self, req: &Request) -> Result<Response> {
        self.log.lock().unwrap().push(req.clone());
        Ok((self.answer)(req))
    }
}

pub fn json_response(status: u16, body: Value) -> Response {
    Response { status, headers: vec![], body: body.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn debug_never_prints_credentials() {
        let r = Request {
            method: Method::Post,
            url: "https://api.trakt.tv/oauth/token".into(),
            headers: vec![("Authorization".into(), "Bearer abc123".into()), ("trakt-api-key".into(), "cid".into())],
            body: Some(json!({"refresh_token": "rt-secret", "nested": {"access_token": "at-secret"}, "client_id": "cid"})),
        };
        let s = format!("{r:?}");
        assert!(!s.contains("abc123"));
        assert!(!s.contains("rt-secret"));
        assert!(!s.contains("at-secret"));
        assert!(s.contains("cid"));
    }

    #[test]
    fn strip_query_hides_keys() {
        assert_eq!(strip_query("https://x/y?api_key=SECRET"), "https://x/y");
    }

    #[test]
    fn status_error_keeps_the_old_message_and_hides_the_query() {
        let e: anyhow::Error = StatusError::new(Method::Get, "https://api.trakt.tv/search/show?query=SECRET", 500).into();
        assert_eq!(e.to_string(), "GET https://api.trakt.tv/search/show → HTTP 500");
        assert_eq!(status_of(&e), Some(500));
        assert!(is_temporary(&e));
        let wrapped = e.context("日期配對");
        assert_eq!(status_of(&wrapped), Some(500), "found through context");
        let not_found: anyhow::Error = StatusError::new(Method::Get, "https://x/y", 404).into();
        assert!(!is_temporary(&not_found));
        assert!(is_temporary(&StatusError::new(Method::Get, "https://x/y", 429).into()));
        assert!(!is_temporary(&anyhow::anyhow!("GET x → HTTP 500")), "only a typed status counts");
    }
}
