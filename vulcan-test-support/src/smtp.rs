//! A local SMTP stand-in for notification tests: plain SMTP on a loopback
//! port, `AUTH PLAIN` and `AUTH LOGIN` accepted for one username and
//! password, every message kept for the test to read. No real mail leaves.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

/// One message the stand-in accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedMail {
    pub from: String,
    pub to: Vec<String>,
    /// The message as sent, headers and body, with CRLF line ends.
    pub data: String,
    /// The username it authenticated as, if it did.
    pub user: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SmtpStandIn {
    pub port: u16,
    mails: Arc<Mutex<Vec<CapturedMail>>>,
}

impl SmtpStandIn {
    /// Starts a stand-in accepting `user` with `password` (any other login
    /// gets `535`). A recipient whose address starts with `reject` gets
    /// `550`; one starting with `busy` gets `451`.
    #[must_use]
    pub fn start(user: &str, password: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind smtp stand-in");
        let port = listener.local_addr().expect("address").port();
        let mails = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::clone(&mails);
        let credentials = (user.to_string(), password.to_string());
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mails = Arc::clone(&shared);
                let credentials = credentials.clone();
                thread::spawn(move || {
                    let _ = serve(stream, &credentials, &mails);
                });
            }
        });
        Self { port, mails }
    }

    /// Every message accepted so far.
    #[must_use]
    pub fn mails(&self) -> Vec<CapturedMail> {
        self.mails.lock().expect("mails").clone()
    }
}

fn serve(
    stream: TcpStream,
    (user, password): &(String, String),
    mails: &Mutex<Vec<CapturedMail>>,
) -> std::io::Result<()> {
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let mut reply = |line: &str| writer.write_all(format!("{line}\r\n").as_bytes());
    reply("220 stand-in ESMTP")?;
    let mut authenticated = None;
    let mut from = String::new();
    let mut to = Vec::new();
    let mut line = String::new();
    let read = |reader: &mut BufReader<TcpStream>, line: &mut String| -> std::io::Result<bool> {
        line.clear();
        Ok(reader.read_line(line)? > 0)
    };
    while read(&mut reader, &mut line)? {
        let command = line.trim_end().to_string();
        let upper = command.to_ascii_uppercase();
        if upper.starts_with("EHLO") {
            reply("250-stand-in")?;
            reply("250-AUTH PLAIN LOGIN")?;
            reply("250 8BITMIME")?;
        } else if upper.starts_with("HELO") {
            reply("250 stand-in")?;
        } else if upper.starts_with("AUTH PLAIN") {
            let encoded = command[10..].trim().to_string();
            let encoded = if encoded.is_empty() {
                reply("334 ")?;
                read(&mut reader, &mut line)?;
                line.trim().to_string()
            } else {
                encoded
            };
            let decoded = decode_base64(&encoded);
            let mut parts = decoded.split('\0').skip(1);
            let (given_user, given_password) = (parts.next(), parts.next());
            if given_user == Some(user.as_str()) && given_password == Some(password.as_str()) {
                authenticated = Some(user.clone());
                reply("235 ok")?;
            } else {
                reply("535 authentication failed")?;
            }
        } else if upper.starts_with("AUTH LOGIN") {
            reply("334 VXNlcm5hbWU6")?;
            read(&mut reader, &mut line)?;
            let given_user = decode_base64(line.trim());
            reply("334 UGFzc3dvcmQ6")?;
            read(&mut reader, &mut line)?;
            let given_password = decode_base64(line.trim());
            if &given_user == user && &given_password == password {
                authenticated = Some(user.clone());
                reply("235 ok")?;
            } else {
                reply("535 authentication failed")?;
            }
        } else if upper.starts_with("MAIL FROM:") {
            from = address(&command[10..]);
            to.clear();
            reply("250 ok")?;
        } else if upper.starts_with("RCPT TO:") {
            let recipient = address(&command[8..]);
            if recipient.starts_with("reject") {
                reply("550 no such user")?;
            } else if recipient.starts_with("busy") {
                reply("451 try again later")?;
            } else {
                to.push(recipient);
                reply("250 ok")?;
            }
        } else if upper == "DATA" {
            reply("354 go ahead")?;
            let mut data = String::new();
            while read(&mut reader, &mut line)? {
                if line == ".\r\n" || line == ".\n" {
                    break;
                }
                let content = line.strip_prefix('.').unwrap_or(&line);
                data.push_str(content);
            }
            mails.lock().expect("mails").push(CapturedMail {
                from: from.clone(),
                to: to.clone(),
                data,
                user: authenticated.clone(),
            });
            reply("250 queued")?;
        } else if upper == "RSET" || upper == "NOOP" {
            reply("250 ok")?;
        } else if upper == "QUIT" {
            reply("221 bye")?;
            break;
        } else {
            reply("502 not implemented")?;
        }
    }
    Ok(())
}

fn address(argument: &str) -> String {
    argument
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .trim_matches(|ch| ch == '<' || ch == '>')
        .to_string()
}

fn decode_base64(encoded: &str) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits = 0u32;
    let mut count = 0;
    let mut bytes = Vec::new();
    for byte in encoded.bytes() {
        let Some(value) = ALPHABET.iter().position(|&candidate| candidate == byte) else {
            continue;
        };
        bits = (bits << 6) | u32::try_from(value).unwrap_or_default();
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push(u8::try_from((bits >> count) & 0xff).unwrap_or_default());
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}
