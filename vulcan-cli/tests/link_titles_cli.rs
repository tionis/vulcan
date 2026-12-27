//! `vulcan refactor link-titles` against a local mock web server.
#![cfg(feature = "web")]

use predicates::prelude::*;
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

/// Serves canned pages until dropped and records the paths requested.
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
                while !stop.load(Ordering::SeqCst) {
                    let Ok((mut stream, _)) = listener.accept() else {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    stream.set_nonblocking(false).expect("blocking stream");
                    let mut buffer = [0_u8; 4096];
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                    let path = request
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_string();
                    let (status, headers, body): (&str, String, Vec<u8>) = match path.as_str() {
                        "/entities" => html(
                            "<html><head><title>\n  Caf&eacute; &amp; &#x201C;Bar&#x201D; | *Site*\n</title></head></html>",
                        ),
                        "/latin1" => (
                            "200 OK",
                            "Content-Type: text/html; charset=ISO-8859-1\r\n".to_string(),
                            b"<title>Stra\xdfe</title>".to_vec(),
                        ),
                        "/og" => html(r#"<html><head><meta property="og:title" content="From OG"></head></html>"#),
                        "/untitled" => html("<html><body>no title</body></html>"),
                        "/old" => (
                            "301 Moved Permanently",
                            "Location: /new\r\n".to_string(),
                            Vec::new(),
                        ),
                        "/new" => html("<title>Moved Here</title>"),
                        // robots.txt included: no rules
                        _ => ("404 Not Found", String::new(), Vec::new()),
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                    if path != "/robots.txt" {
                        requests.lock().unwrap().push(path);
                    }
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

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn html(body: &str) -> (&'static str, String, Vec<u8>) {
    (
        "200 OK",
        "Content-Type: text/html; charset=utf-8\r\n".to_string(),
        body.as_bytes().to_vec(),
    )
}

fn vault(files: &[(&str, &str)]) -> TempDir {
    let directory = TempDir::new().expect("temp dir");
    fs::create_dir_all(directory.path().join(".vulcan")).expect("vulcan dir");
    for (path, text) in files {
        fs::write(directory.path().join(path), text).expect("note");
    }
    directory
}

fn run(root: &Path, args: &[&str]) -> Value {
    let output = vulcan_command()
        .arg("--root")
        .arg(root)
        .args(["--output", "json", "refactor", "link-titles"])
        .args(args)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    serde_json::from_slice(&output).expect("json report")
}

#[test]
fn link_titles_fill_titles_from_a_mock_server_and_report_failures() {
    let server = Server::spawn();
    let note = format!(
        "# Links\n\n- {e}\n- [](<{e}> \"keep\") and {e} again\n- {l}\n- {o}, {old}\n- {u} {gone}\n- [Mine]({e}) `{e}`\n- [ref][][]\n\n[ref]: {e}\n",
        e = server.url("/entities"),
        l = server.url("/latin1"),
        o = server.url("/og"),
        old = server.url("/old"),
        u = server.url("/untitled"),
        gone = server.url("/gone"),
    );
    let directory = vault(&[("Links.md", &note)]);

    let dry = run(directory.path(), &["--dry-run"]);
    assert_eq!(dry["dry_run"], true);
    assert_eq!(
        fs::read_to_string(directory.path().join("Links.md")).unwrap(),
        note,
        "a dry run writes nothing"
    );
    let report = run(directory.path(), &[]);
    assert_eq!(
        report["files"], dry["files"],
        "dry runs plan what runs apply"
    );

    let title = r"Café & “Bar” \| \*Site\*";
    let expected = format!(
        "# Links\n\n- [{title}]({e})\n- [{title}](<{e}> \"keep\") and [{title}]({e}) again\n- [Straße]({l})\n- [From OG]({o}), [Moved Here]({old})\n- {u} {gone}\n- [Mine]({e}) `{e}`\n- [ref][][]\n\n[ref]: {e}\n",
        e = server.url("/entities"),
        l = server.url("/latin1"),
        o = server.url("/og"),
        old = server.url("/old"),
        u = server.url("/untitled"),
        gone = server.url("/gone"),
    );
    assert_eq!(
        fs::read_to_string(directory.path().join("Links.md")).unwrap(),
        expected
    );
    assert_eq!(report["summary"]["titled"], 6);
    assert_eq!(report["summary"]["failed"], 2);
    let fetches = report["fetches"].as_array().unwrap();
    let status_of = |path: &str| {
        fetches
            .iter()
            .find(|fetch| fetch["url"] == server.url(path))
            .map(|fetch| fetch["status"].as_str().unwrap().to_string())
    };
    assert_eq!(status_of("/untitled").as_deref(), Some("untitled"));
    assert_eq!(status_of("/gone").as_deref(), Some("failed"));
    let moved = fetches
        .iter()
        .find(|fetch| fetch["url"] == server.url("/old"))
        .unwrap();
    assert_eq!(moved["final_url"], server.url("/new"));

    // Each distinct URL was requested once per run, however often it occurs.
    let requests = server.requests();
    assert_eq!(
        requests.iter().filter(|path| *path == "/entities").count(),
        2
    );

    // A second run finds nothing left to title for the URLs that worked.
    let again = run(directory.path(), &[]);
    assert_eq!(again["summary"]["titled"], 0);
}

#[test]
fn link_titles_overwrite_only_when_asked_and_respect_url_filters() {
    let server = Server::spawn();
    let note = format!(
        "[Mine]({e}) [Other]({o})\n",
        e = server.url("/entities"),
        o = server.url("/og")
    );
    let directory = vault(&[("a.md", &note)]);
    let report = run(directory.path(), &[]);
    assert_eq!(report["summary"]["links"], 0);
    // A leftover Auto Link Title placeholder is a missing title, not an
    // authored one.
    let placeholder = format!("[Fetching Title#x9z1]({})\n", server.url("/og"));
    fs::write(directory.path().join("b.md"), &placeholder).unwrap();
    let report = run(directory.path(), &[]);
    assert_eq!(report["files"][0]["changes"][0]["kind"], "placeholder");
    assert_eq!(
        fs::read_to_string(directory.path().join("b.md")).unwrap(),
        format!("[From OG]({})\n", server.url("/og"))
    );
    run(
        directory.path(),
        &["--overwrite", "--url", &server.url("/og")],
    );
    assert_eq!(
        fs::read_to_string(directory.path().join("a.md")).unwrap(),
        format!(
            "[Mine]({e}) [From OG]({o})\n",
            e = server.url("/entities"),
            o = server.url("/og")
        )
    );
}

#[test]
fn link_titles_obey_network_permissions_and_exclusions() {
    let server = Server::spawn();
    let note = format!("{}\n", server.url("/entities"));
    let directory = vault(&[("a.md", &note)]);
    fs::write(
        directory.path().join(".vulcan/config.toml"),
        "[link_titles]\nexclude = [\"127.0.0.1\"]\n",
    )
    .unwrap();
    let report = run(directory.path(), &[]);
    assert_eq!(report["skipped"][0]["reason"], "excluded");
    assert!(server.requests().is_empty());

    fs::remove_file(directory.path().join(".vulcan/config.toml")).unwrap();
    // Local config, so the profile needs no pinning.
    fs::write(
        directory.path().join(".vulcan/config.local.toml"),
        "[permissions.profiles.offline]\nread = \"all\"\nwrite = \"all\"\nnetwork = \"deny\"\n",
    )
    .unwrap();
    let report: Value = serde_json::from_slice(
        &vulcan_command()
            .arg("--root")
            .arg(directory.path())
            .args([
                "--permissions",
                "offline",
                "--output",
                "json",
                "refactor",
                "link-titles",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert_eq!(report["fetches"][0]["status"], "failed");
    assert!(report["fetches"][0]["error"]
        .as_str()
        .unwrap()
        .contains("network"));
    assert!(server.requests().is_empty());
    assert_eq!(
        fs::read_to_string(directory.path().join("a.md")).unwrap(),
        note
    );
}

#[test]
fn link_titles_human_output_names_changes_and_failures() {
    let server = Server::spawn();
    let directory = vault(&[(
        "a.md",
        &format!("{} {}\n", server.url("/og"), server.url("/gone")),
    )]);
    vulcan_command()
        .arg("--root")
        .arg(directory.path())
        .args(["refactor", "link-titles", "--dry-run"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("Would title a.md:1")
                .and(predicate::str::contains("[From OG]"))
                .and(predicate::str::contains("Failed"))
                .and(predicate::str::contains("HTTP 404")),
        );
}
