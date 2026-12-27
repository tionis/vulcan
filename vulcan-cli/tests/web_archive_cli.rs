//! `vulcan web archive` against a local mock of the Wayback Machine APIs.
#![cfg(feature = "web")]

use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;
use vulcan_test_support::vulcan_command;

const ACCESS: &str = "test-access-key";
const SECRET: &str = "s3cr3t-value";

/// Serves the CDX, Save Page Now 2, and archive.today `TimeMap` endpoints
/// until dropped, recording each request line with its authorization.
struct Server {
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn spawn() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let handle = {
            let requests = Arc::clone(&requests);
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                let mut saved: Vec<String> = Vec::new();
                while !stop.load(Ordering::SeqCst) {
                    let Ok((mut stream, _)) = listener.accept() else {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    stream.set_nonblocking(false).expect("blocking stream");
                    let request = read_request(&mut stream);
                    let line = request.lines().next().unwrap_or("").to_string();
                    let authorized = request.lines().any(|line| {
                        line.eq_ignore_ascii_case(&format!("authorization: LOW {ACCESS}:{SECRET}"))
                    });
                    let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let (status, body) = if path.starts_with("/cdx/search/cdx") {
                        if path.contains("old.example") {
                            (
                                "200 OK",
                                r#"[["timestamp","original"],["20190101000000","https://old.example/"]]"#
                                    .to_string(),
                            )
                        } else {
                            ("200 OK", "[]".to_string())
                        }
                    } else if path == "/save" {
                        if authorized {
                            let body = request.split_once("\r\n\r\n").map_or("", |(_, body)| body);
                            saved.push(
                                body.split('&')
                                    .find_map(|pair| pair.strip_prefix("url="))
                                    .map_or_else(String::new, |value| {
                                        value.replace("%3A", ":").replace("%2F", "/")
                                    }),
                            );
                            (
                                "200 OK",
                                format!(r#"{{"job_id":"spn2-{}"}}"#, saved.len() - 1),
                            )
                        } else {
                            ("401 Unauthorized", String::new())
                        }
                    } else if let Some(job) = path
                        .strip_prefix("/save/status/spn2-")
                        .and_then(|index| index.parse::<usize>().ok())
                        .and_then(|index| saved.get(index))
                    {
                        (
                            "200 OK",
                            format!(
                                r#"{{"status":"success","timestamp":"20240102030405","original_url":"{job}"}}"#
                            ),
                        )
                    } else {
                        ("404 Not Found", String::new())
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
                    requests
                        .lock()
                        .unwrap()
                        .push(format!("{line}{}", if authorized { " [auth]" } else { "" }));
                }
            })
        };
        Self {
            base,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

/// One HTTP request, head and body.
fn read_request(stream: &mut std::net::TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_millis(200)))
        .expect("timeout");
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    while let Ok(read) = stream.read(&mut buffer) {
        if read == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..read]);
        let text = String::from_utf8_lossy(&request);
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|value| value.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            if body.len() >= length {
                break;
            }
        }
    }
    String::from_utf8_lossy(&request).to_string()
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn vault(server: &Server, files: &[(&str, &str)]) -> TempDir {
    let directory = TempDir::new().expect("temp dir");
    fs::create_dir_all(directory.path().join(".vulcan")).expect("vulcan dir");
    fs::write(
        directory.path().join(".vulcan/config.local.toml"),
        format!(
            "[web.archive.providers.wayback]\nendpoint = \"{}\"\npoll_interval_seconds = 1\nretries = 0\n\n\
             [web.archive.providers.archive_today]\nendpoint = \"{}\"\n\n\
             [permissions.profiles.offline]\nread = \"all\"\nwrite = \"all\"\nnetwork = \"deny\"\n",
            server.base, server.base
        ),
    )
    .expect("local config");
    for (path, text) in files {
        fs::write(directory.path().join(path), text).expect("note");
    }
    directory
}

fn archive(root: &Path, args: &[&str], keys: bool) -> (Value, String) {
    let mut command = vulcan_command();
    command
        .arg("--root")
        .arg(root)
        .args(["--output", "json"])
        .args(args.iter().take_while(|arg| **arg != "--"))
        .args(["web", "archive"])
        .args(args.iter().skip_while(|arg| **arg != "--").skip(1));
    if keys {
        command
            .env("VULCAN_WAYBACK_ACCESS_KEY", ACCESS)
            .env("VULCAN_WAYBACK_SECRET_KEY", SECRET);
    } else {
        command
            .env_remove("VULCAN_WAYBACK_ACCESS_KEY")
            .env_remove("VULCAN_WAYBACK_SECRET_KEY");
    }
    let output = command.assert().success().get_output().stdout.clone();
    let text = String::from_utf8(output).expect("utf-8");
    (serde_json::from_str(&text).expect("json report"), text)
}

#[test]
fn web_archive_plans_offline_then_records_and_repeats_idempotently() {
    let server = Server::spawn();
    let note = "# Sources\n\nSee [A](https://a.example/page) and https://b.example/.\n";
    let directory = vault(&server, &[("a.md", note)]);

    let (plan, _) = archive(directory.path(), &["--", "--dry-run"], true);
    assert_eq!(plan["dry_run"], true);
    assert_eq!(plan["summary"]["planned"], 2);
    assert_eq!(plan["summary"]["urls"], 2);
    assert!(server.requests().is_empty(), "{:?}", server.requests());
    assert_eq!(
        fs::read_to_string(directory.path().join("a.md")).unwrap(),
        note
    );

    let (report, text) = archive(directory.path(), &[], true);
    assert_eq!(report["summary"]["recorded"], 2, "{report:#}");
    assert_eq!(report["changed_paths"][0], "a.md");
    assert_eq!(report["urls"][0]["status"], "captured");
    assert!(!text.contains(SECRET));
    assert_eq!(
        fs::read_to_string(directory.path().join("a.md")).unwrap(),
        "# Sources\n\nSee [A](https://a.example/page) [(Archived on 2024-01-02)](https://web.archive.org/web/20240102030405/https://a.example/page) and https://b.example/ [(Archived on 2024-01-02)](https://web.archive.org/web/20240102030405/https://b.example/).\n"
    );
    let requests = server.requests();
    assert!(
        requests.contains(&"POST /save HTTP/1.1 [auth]".to_string()),
        "{requests:?}"
    );

    let (again, _) = archive(directory.path(), &[], true);
    assert_eq!(again["summary"]["current"], 2);
    assert!(again["changed_paths"].as_array().unwrap().is_empty());
    assert_eq!(
        server.requests().len(),
        requests.len(),
        "a repeat asks nobody"
    );
}

#[test]
fn web_archive_reports_missing_keys_falls_back_to_lookups_and_obeys_permissions() {
    let server = Server::spawn();
    let note = "[Old](https://old.example/)\n";
    let directory = vault(&server, &[("a.md", note)]);

    let (report, _) = archive(directory.path(), &[], false);
    assert_eq!(report["summary"]["failed"], 1);
    assert_eq!(report["providers"][0]["state"], "auth_failed");
    assert!(report["files"][0]["items"][0]["detail"]
        .as_str()
        .unwrap()
        .contains("VULCAN_WAYBACK_ACCESS_KEY"));
    assert!(server.requests().is_empty(), "no request without keys");
    assert_eq!(
        fs::read_to_string(directory.path().join("a.md")).unwrap(),
        note
    );

    let (denied, _) = archive(
        directory.path(),
        &["--permissions", "offline", "--", "--mode", "lookup"],
        false,
    );
    assert_eq!(denied["summary"]["failed"], 1);
    assert_eq!(denied["urls"][0]["attempts"][0]["error_kind"], "denied");
    assert!(server.requests().is_empty());

    let (looked_up, _) = archive(directory.path(), &["--", "--mode", "lookup"], false);
    assert_eq!(looked_up["summary"]["recorded"], 1, "{looked_up:#}");
    assert_eq!(looked_up["urls"][0]["status"], "found");
    assert_eq!(
        fs::read_to_string(directory.path().join("a.md")).unwrap(),
        "[Old](https://old.example/) [(Archived on 2019-01-01)](https://web.archive.org/web/20190101000000/https://old.example/)\n"
    );
}

#[test]
fn web_archive_falls_back_to_archive_today_and_records_in_frontmatter() {
    let server = Server::spawn();
    let directory = vault(
        &server,
        &[("a.md", "---\ntitle: T\n---\n[New](https://new.example/)\n")],
    );
    fs::write(
        directory.path().join(".vulcan/config.toml"),
        "[web.archive.profiles.notes]\nproviders = [\"archive_today\", \"wayback\"]\nrecord = \"frontmatter\"\n",
    )
    .unwrap();
    let (report, _) = archive(directory.path(), &["--", "--profile", "notes"], true);
    assert_eq!(report["profile"], "notes");
    assert_eq!(
        report["urls"][0]["attempts"][0]["provider"],
        "archive_today"
    );
    assert_eq!(report["urls"][0]["attempts"][0]["outcome"], "not_found");
    assert_eq!(report["urls"][0]["provider"], "wayback");
    let text = fs::read_to_string(directory.path().join("a.md")).unwrap();
    assert!(
        text.contains("https://web.archive.org/web/20240102030405/https://new.example/"),
        "{text}"
    );
    assert!(
        text.ends_with("---\n[New](https://new.example/)\n"),
        "{text}"
    );

    let unknown = vulcan_command()
        .arg("--root")
        .arg(directory.path())
        .args(["web", "archive", "--profile", "missing"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    assert!(String::from_utf8_lossy(&unknown).contains("unknown archive profile `missing`"));
}

#[test]
fn web_archive_human_output_summarizes_the_plan() {
    let server = Server::spawn();
    let directory = vault(&server, &[("a.md", "https://a.example/\n")]);
    let output = vulcan_command()
        .arg("--root")
        .arg(directory.path())
        .args(["web", "archive", "--dry-run"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8(output).unwrap();
    assert!(
        text.contains("Would archive a.md:1 https://a.example/"),
        "{text}"
    );
    assert!(
        text.contains("1 URLs in 1 notes (profile default)"),
        "{text}"
    );
}
