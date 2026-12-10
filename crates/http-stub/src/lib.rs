//! A scripted HTTP/1.1 server for tests of the gateway and runtime clients.
//!
//! Each accepted connection is answered with the next scripted [`Reply`] and then closed, so
//! a test controls status, headers, body chunks, pauses between chunks and a connection that
//! drops mid-body. Every request is recorded for assertions. It binds to `127.0.0.1` on a free
//! port and runs on the calling test's Tokio runtime.

use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// One scripted response.
#[derive(Clone, Debug)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// Written in order, with `pause` before each chunk after the first.
    pub chunks: Vec<Vec<u8>>,
    pub pause: Duration,
    /// Close the connection before the body is complete (no `Content-Length` honesty).
    pub truncate: bool,
}

impl Reply {
    pub fn json(status: u16, body: &str) -> Reply {
        Reply {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            chunks: vec![body.as_bytes().to_vec()],
            pause: Duration::ZERO,
            truncate: false,
        }
    }

    /// A streamed body: sent without `Content-Length`, closed after the last chunk.
    pub fn stream(content_type: &str, chunks: &[&str]) -> Reply {
        Reply {
            status: 200,
            headers: vec![("Content-Type".into(), content_type.into())],
            chunks: chunks.iter().map(|c| c.as_bytes().to_vec()).collect(),
            pause: Duration::ZERO,
            truncate: false,
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Reply {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn paused(mut self, pause: Duration) -> Reply {
        self.pause = pause;
        self
    }

    pub fn truncated(mut self) -> Reply {
        self.truncate = true;
        self
    }
}

/// A request as the server received it.
#[derive(Clone, Debug, Default)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    /// Header names lower-cased.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers.iter().find(|(n, _)| *n == name).map(|(_, v)| v.as_str())
    }

    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

pub struct Stub {
    pub base: String,
    recorded: Arc<Mutex<Vec<Recorded>>>,
}

impl Stub {
    /// Starts serving `replies`, one per connection, in order. Further connections get 500.
    pub async fn start(replies: Vec<Reply>) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind a free loopback port");
        let base = format!("http://{}", listener.local_addr().expect("local addr"));
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&recorded);
        tokio::spawn(async move {
            let mut replies = replies.into_iter();
            loop {
                let Ok((mut socket, _)) = listener.accept().await else { return };
                let request = read_request(&mut socket).await;
                log.lock().expect("stub log").push(request);
                let reply = replies.next().unwrap_or_else(|| Reply::json(500, r#"{"error":"stub has no more replies"}"#));
                write_reply(&mut socket, &reply).await;
            }
        });
        Stub { base, recorded }
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.recorded.lock().expect("stub log").clone()
    }
}

async fn read_request(socket: &mut tokio::net::TcpStream) -> Recorded {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = socket.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return Recorded::default();
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let method = first.next().unwrap_or("").to_owned();
    let path = first.next().unwrap_or("").to_owned();
    let headers: Vec<(String, String)> =
        lines.filter_map(|l| l.split_once(':')).map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned())).collect();
    let length: usize = headers.iter().find(|(n, _)| n == "content-length").and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
    let mut body = buf[header_end..].to_vec();
    while body.len() < length {
        let n = socket.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Recorded { method, path, headers, body }
}

async fn write_reply(socket: &mut tokio::net::TcpStream, reply: &Reply) {
    let mut head = format!("HTTP/1.1 {} STUB\r\nConnection: close\r\n", reply.status);
    for (name, value) in &reply.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    let total: usize = reply.chunks.iter().map(Vec::len).sum();
    if reply.chunks.len() == 1 && !reply.truncate {
        head.push_str(&format!("Content-Length: {total}\r\n"));
    } else if reply.truncate {
        // Promise more than will arrive, so the client sees a body cut short.
        head.push_str(&format!("Content-Length: {}\r\n", total + 1024));
    }
    head.push_str("\r\n");
    if socket.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    for (i, chunk) in reply.chunks.iter().enumerate() {
        if i > 0 && !reply.pause.is_zero() {
            tokio::time::sleep(reply.pause).await;
        }
        if socket.write_all(chunk).await.is_err() {
            return;
        }
        let _ = socket.flush().await;
    }
    let _ = socket.shutdown().await;
}
