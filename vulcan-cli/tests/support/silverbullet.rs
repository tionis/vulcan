//! A fake SilverBullet 3.0 space for route tests.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

/// A SilverBullet 3.0 space at `/notes/` serving `/.ping`, the `/.fs`
/// listing, and file reads from a shared map, with bearer auth.
pub type SpaceFiles =
    std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<String, (i64, Vec<u8>)>>>;

pub fn spawn_silverbullet_space(files: SpaceFiles) -> String {
    use sha2::{Digest, Sha256};
    fn decode(path: &str) -> String {
        let bytes = path.as_bytes();
        let mut out = Vec::new();
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == b'%' && index + 2 < bytes.len() {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap();
                out.push(u8::from_str_radix(hex, 16).unwrap());
                index += 3;
            } else {
                out.push(bytes[index]);
                index += 1;
            }
        }
        String::from_utf8(out).unwrap()
    }
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock SilverBullet listener");
    let address = listener.local_addr().expect("mock SilverBullet address");
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            // Read the head, then exactly Content-Length body bytes.
            let mut raw = Vec::new();
            let mut buffer = [0_u8; 8192];
            let (head, request_body) = loop {
                let read = stream.read(&mut buffer).unwrap_or(0);
                raw.extend_from_slice(&buffer[..read]);
                if let Some(end) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..end]).to_string();
                    let length = head
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|value| value.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if raw.len() >= end + 4 + length || read == 0 {
                        break (head, raw[end + 4..].to_vec());
                    }
                } else if read == 0 {
                    break (String::from_utf8_lossy(&raw).to_string(), Vec::new());
                }
            };
            let request = head;
            let method = request.split_whitespace().next().unwrap_or("").to_string();
            let target = request.split_whitespace().nth(1).unwrap_or("").to_string();
            let lowered = request.to_ascii_lowercase();
            let authorized = lowered.contains("authorization: bearer sb-test-token");
            let header = |name: &str| {
                request.lines().find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.trim()
                        .eq_ignore_ascii_case(name)
                        .then(|| value.trim().to_string())
                })
            };
            let revision_of = |bytes: &[u8]| {
                Sha256::digest(bytes)
                    .iter()
                    .fold(String::new(), |mut hex, byte| {
                        use std::fmt::Write as _;
                        let _ = write!(hex, "{byte:02x}");
                        hex
                    })
            };
            let mut files = files.lock().expect("files");
            let (status, headers, body): (&str, String, Vec<u8>) = if !authorized {
                ("401 Unauthorized", String::new(), Vec::new())
            } else if let (true, Some(path)) = (
                method == "PUT" || method == "DELETE",
                target.strip_prefix("/notes/.fs/"),
            ) {
                let path = decode(path);
                let current = files.get(&path).map(|(_, bytes)| revision_of(bytes));
                let holds = match (header("If-Match"), header("If-None-Match"), &current) {
                    (Some(expected), _, Some(current)) => {
                        expected.trim_matches('"') == format!("sha256:{current}")
                    }
                    (Some(_), _, None) => false,
                    (None, Some(_), current) => current.is_none(),
                    (None, None, _) => true,
                };
                if !holds {
                    (
                        "412 Precondition Failed",
                        current.map_or_else(String::new, |current| {
                            format!("ETag: \"sha256:{current}\"\r\n")
                        }),
                        Vec::new(),
                    )
                } else if method == "PUT" {
                    let modified = files
                        .values()
                        .map(|(modified, _)| *modified)
                        .max()
                        .unwrap_or(0)
                        + 1;
                    let revision = revision_of(&request_body);
                    files.insert(path, (modified, request_body.clone()));
                    (
                        "200 OK",
                        format!("ETag: \"sha256:{revision}\"\r\n"),
                        Vec::new(),
                    )
                } else {
                    files.remove(&path);
                    ("200 OK", String::new(), Vec::new())
                }
            } else if target == "/notes/.ping" {
                (
                    "200 OK",
                    "X-Server-Version: 3.0.0\r\n".to_string(),
                    b"OK".to_vec(),
                )
            } else if target == "/notes/.fs" {
                let listing = files
                    .iter()
                    .map(|(name, (modified, bytes))| {
                        serde_json::json!({
                            "name": name,
                            "created": 1,
                            "lastModified": modified,
                            "contentType": "text/markdown",
                            "size": bytes.len(),
                            "perm": "rw",
                        })
                    })
                    .collect::<Vec<_>>();
                (
                    "200 OK",
                    "Content-Type: application/json\r\n".to_string(),
                    serde_json::to_vec(&listing).unwrap(),
                )
            } else if let Some(path) = target.strip_prefix("/notes/.fs/") {
                match files.get(&decode(path)) {
                    Some((modified, bytes)) => {
                        let hash =
                            Sha256::digest(bytes)
                                .iter()
                                .fold(String::new(), |mut hex, byte| {
                                    use std::fmt::Write as _;
                                    let _ = write!(hex, "{byte:02x}");
                                    hex
                                });
                        (
                            "200 OK",
                            format!(
                                "ETag: \"sha256:{hash}\"\r\nX-Last-Modified: {modified}\r\nX-Content-Type: text/markdown\r\n"
                            ),
                            bytes.clone(),
                        )
                    }
                    None => ("404 Not Found", String::new(), Vec::new()),
                }
            } else {
                ("404 Not Found", String::new(), Vec::new())
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(&body);
        }
    });
    format!("http://{address}/notes")
}
