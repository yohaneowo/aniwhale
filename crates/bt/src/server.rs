//! The local HTTP server mpv streams from: GET/HEAD with Range over a file
//! of a torrent (librqbit's `FileStream`, which waits for the pieces it
//! needs and moves the download to where mpv reads).
//!
//! Bound to 127.0.0.1 on a random port. Every URL carries a random token, so
//! another program, or a web page in a browser, cannot guess one; the Host
//! header must name this server (no DNS rebinding). It can only read: there
//! is no way to add, start or change a torrent through it (unlike rqbit's own
//! HTTP API, which is not used).

use crate::range::{self, Range};
use anyhow::Result;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub trait ReadSeek: AsyncRead + AsyncSeek + Send + Unpin {}
impl<T: AsyncRead + AsyncSeek + Send + Unpin> ReadSeek for T {}

pub struct Opened {
    pub reader: Box<dyn ReadSeek>,
    pub len: u64,
    /// the file's name (for the Content-Type)
    pub name: String,
}

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Opens file `file` of torrent `torrent` for reading.
pub trait Opener: Send + Sync + 'static {
    fn open(&self, torrent: usize, file: usize) -> BoxFuture<Result<Opened>>;
}

pub struct Server {
    pub addr: SocketAddr,
    token: String,
    stop: tokio::sync::watch::Sender<bool>,
}

fn random_token() -> String {
    use rand::RngCore;
    let mut b = [0u8; 24];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn content_type(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "mkv" => "video/x-matroska",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "ts" | "m2ts" => "video/mp2t",
        "flv" => "video/x-flv",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    }
}

impl Server {
    /// Start serving on 127.0.0.1:<random>. Must run inside a tokio runtime.
    pub async fn start(opener: Arc<dyn Opener>) -> std::io::Result<Server> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let token = random_token();
        let (stop, mut stopped) = tokio::sync::watch::channel(false);
        let tok = token.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stopped.changed() => break,
                    acc = listener.accept() => {
                        let Ok((sock, _)) = acc else { continue };
                        let (opener, tok, mut stopped) = (opener.clone(), tok.clone(), stopped.clone());
                        tokio::spawn(async move {
                            tokio::select! {
                                _ = stopped.changed() => {}
                                _ = serve(sock, addr, &tok, opener) => {}
                            }
                        });
                    }
                }
            }
        });
        Ok(Server { addr, token, stop })
    }

    /// The URL mpv plays (the name is only for display).
    pub fn url(&self, torrent: usize, file: usize, name: &str) -> String {
        let safe: String =
            name.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c.to_string() } else { "_".into() }).collect::<String>().chars().take(80).collect();
        format!("http://{}/{}/{torrent}/{file}/{safe}", self.addr, self.token)
    }

    /// Stop accepting and drop every open connection.
    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Head {
    method: String,
    target: String,
    host: Option<String>,
    range: Option<String>,
}

async fn read_head(sock: &mut (impl AsyncRead + Unpin)) -> Option<Head> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let n = tokio::time::timeout(Duration::from_secs(10), sock.read(&mut chunk)).await.ok()?.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if buf.len() > 16 * 1024 {
            return None;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    let (method, target) = (first.next()?.to_string(), first.next()?.to_string());
    let mut head = Head { method, target, host: None, range: None };
    for l in lines.take_while(|line| !line.is_empty()) {
        let Some((k, v)) = l.split_once(':') else { continue };
        match k.trim().to_ascii_lowercase().as_str() {
            "host" => head.host = Some(v.trim().to_string()),
            "range" => head.range = Some(v.trim().to_string()),
            _ => {}
        }
    }
    Some(head)
}

async fn reply(sock: &mut TcpStream, status: &str, extra: &[(&str, String)]) {
    let mut s = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n");
    for (k, v) in extra {
        s.push_str(&format!("{k}: {v}\r\n"));
    }
    s.push_str("\r\n");
    let _ = sock.write_all(s.as_bytes()).await;
}

/// Constant-time-ish comparison (the token is the only secret here).
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn serve(mut sock: TcpStream, addr: SocketAddr, token: &str, opener: Arc<dyn Opener>) {
    let Some(h) = read_head(&mut sock).await else { return };
    let port = addr.port();
    let host_ok = h.host.as_deref().is_some_and(|host| host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}"));
    if !host_ok {
        return reply(&mut sock, "403 Forbidden", &[]).await;
    }
    let head_only = match h.method.as_str() {
        "GET" => false,
        "HEAD" => true,
        _ => return reply(&mut sock, "405 Method Not Allowed", &[("Allow", "GET, HEAD".into())]).await,
    };
    let path = h.target.split('?').next().unwrap_or("");
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let (Some(t), Some(id), Some(file)) = (parts.first(), parts.get(1).and_then(|x| x.parse().ok()), parts.get(2).and_then(|x| x.parse().ok())) else {
        return reply(&mut sock, "404 Not Found", &[]).await;
    };
    if !same(t, token) {
        return reply(&mut sock, "404 Not Found", &[]).await;
    }
    let Ok(mut o) = opener.open(id, file).await else {
        return reply(&mut sock, "404 Not Found", &[]).await;
    };
    let (status, start, len) = match range::parse(h.range.as_deref(), o.len) {
        Range::Full => ("200 OK", 0, o.len),
        Range::Part { start, end } => ("206 Partial Content", start, end - start + 1),
        Range::Unsatisfiable => return reply(&mut sock, "416 Range Not Satisfiable", &[("Content-Range", format!("bytes */{}", o.len))]).await,
    };
    let mut head = format!("HTTP/1.1 {status}\r\nConnection: close\r\nAccept-Ranges: bytes\r\nContent-Type: {}\r\nContent-Length: {len}\r\n", content_type(&o.name));
    if status.starts_with("206") {
        head.push_str(&format!("Content-Range: bytes {start}-{}/{}\r\n", start + len - 1, o.len));
    }
    head.push_str("\r\n");
    if sock.write_all(head.as_bytes()).await.is_err() || head_only {
        return;
    }
    if o.reader.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return;
    }
    let mut body = o.reader.take(len);
    let _ = tokio::io::copy(&mut body, &mut sock).await;
    let _ = sock.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// Serves files of a folder: torrent 1, file n = the n-th entry.
    struct Files(Vec<std::path::PathBuf>);
    impl Opener for Files {
        fn open(&self, torrent: usize, file: usize) -> BoxFuture<Result<Opened>> {
            let p = (torrent == 1).then(|| self.0.get(file).cloned()).flatten();
            Box::pin(async move {
                let p = p.ok_or_else(|| anyhow::anyhow!("no such file"))?;
                let f = tokio::fs::File::open(&p).await?;
                let len = f.metadata().await?.len();
                Ok(Opened { reader: Box::new(f), len, name: p.file_name().unwrap().to_string_lossy().to_string() })
            })
        }
    }

    fn raw(addr: SocketAddr, req: &str) -> (String, Vec<u8>) {
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut out = vec![];
        s.read_to_end(&mut out).unwrap();
        let split = out.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4).unwrap_or(out.len());
        (String::from_utf8_lossy(&out[..split]).to_string(), out[split..].to_vec())
    }

    fn setup() -> (tokio::runtime::Runtime, Server, Vec<u8>, tempfile::TempDir) {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let p = dir.path().join("ep01.mkv");
        std::fs::write(&p, &data).unwrap();
        let server = rt.block_on(Server::start(Arc::new(Files(vec![p])))).unwrap();
        (rt, server, data, dir)
    }

    fn get(server: &Server, path: &str, extra: &str) -> (String, Vec<u8>) {
        let host = format!("127.0.0.1:{}", server.addr.port());
        raw(server.addr, &format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n{extra}\r\n"))
    }

    fn path_of(server: &Server, t: usize, f: usize) -> String {
        let u = server.url(t, f, "ep01.mkv");
        u.splitn(4, '/').nth(3).map(|p| format!("/{p}")).unwrap()
    }

    #[tokio::test]
    async fn pipelined_request_cannot_change_the_first_host_or_range() {
        let mut requests = &b"GET /one HTTP/1.1\r\nHost: first\r\nRange: bytes=0-9\r\n\r\nGET /two HTTP/1.1\r\nHost: second\r\nRange: bytes=10-19\r\n\r\n"[..];
        let head = read_head(&mut requests).await.unwrap();
        assert_eq!(head.host.as_deref(), Some("first"));
        assert_eq!(head.range.as_deref(), Some("bytes=0-9"));
    }

    #[test]
    fn serves_ranges_like_mpv_asks() {
        let (_rt, s, data, _d) = setup();
        assert!(s.addr.ip().is_loopback(), "only on 127.0.0.1");
        let p = path_of(&s, 1, 0);
        let (h, body) = get(&s, &p, "");
        assert!(h.starts_with("HTTP/1.1 200"), "{h}");
        assert!(h.contains("Accept-Ranges: bytes") && h.contains("video/x-matroska"));
        assert_eq!(body, data);
        let (h, body) = get(&s, &p, "Range: bytes=1000-1999\r\n");
        assert!(h.starts_with("HTTP/1.1 206") && h.contains("Content-Range: bytes 1000-1999/100000"), "{h}");
        assert_eq!(body, &data[1000..2000]);
        let (h, body) = get(&s, &p, "Range: bytes=99990-\r\n");
        assert!(h.contains("Content-Length: 10"));
        assert_eq!(body, &data[99_990..]);
        let (h, _) = get(&s, &p, "Range: bytes=200000-\r\n");
        assert!(h.starts_with("HTTP/1.1 416") && h.contains("bytes */100000"), "{h}");
        let host = format!("127.0.0.1:{}", s.addr.port());
        let (h, body) = raw(s.addr, &format!("HEAD {p} HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        assert!(h.starts_with("HTTP/1.1 200") && body.is_empty());
    }

    #[test]
    fn nothing_without_the_token_the_right_host_or_a_read_method() {
        let (_rt, s, _data, _d) = setup();
        let good = path_of(&s, 1, 0);
        let token_len = good.split('/').nth(1).unwrap().len();
        assert!(token_len >= 48, "a long random token");
        let wrong = good.replacen(&good[1..9], "00000000", 1);
        assert!(get(&s, &wrong, "").0.starts_with("HTTP/1.1 404"));
        assert!(get(&s, "/", "").0.starts_with("HTTP/1.1 404"));
        assert!(get(&s, &path_of(&s, 2, 0), "").0.starts_with("HTTP/1.1 404"), "unknown torrent");
        // a web page reaching it through another host name (DNS rebinding)
        let (h, _) = raw(s.addr, &format!("GET {good} HTTP/1.1\r\nHost: evil.example:{}\r\n\r\n", s.addr.port()));
        assert!(h.starts_with("HTTP/1.1 403"), "{h}");
        let (h, _) = raw(s.addr, &format!("GET {good} HTTP/1.1\r\n\r\n"));
        assert!(h.starts_with("HTTP/1.1 403"), "no Host at all");
        let host = format!("127.0.0.1:{}", s.addr.port());
        for m in ["POST", "PUT", "DELETE"] {
            let (h, _) = raw(s.addr, &format!("{m} {good} HTTP/1.1\r\nHost: {host}\r\nContent-Length: 0\r\n\r\n"));
            assert!(h.starts_with("HTTP/1.1 405"), "{m}: {h}");
        }
    }

    #[test]
    fn stop_closes_the_port() {
        let (rt, s, _data, _d) = setup();
        let addr = s.addr;
        drop(s);
        rt.block_on(async { tokio::time::sleep(Duration::from_millis(200)).await });
        let r = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(500));
        assert!(
            r.is_err() || {
                let mut c = r.unwrap();
                let _ = c.write_all(b"GET / HTTP/1.1\r\n\r\n");
                let mut b = [0u8; 1];
                matches!(c.read(&mut b), Ok(0) | Err(_))
            }
        );
    }
}
