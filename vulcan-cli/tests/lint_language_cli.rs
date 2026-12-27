//! `vulcan lint language` and `vulcan lint apply` against a mock
//! LanguageTool server.
#![cfg(feature = "web")]

use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;
use vulcan_test_support::vulcan_command;

type Form = BTreeMap<String, String>;
type Responder = dyn Fn(usize, &Form) -> (&'static str, String) + Send + Sync;

/// A mock LanguageTool server: records each `/v2/check` form and answers
/// with what the responder returns for it (and the request's number).
struct Server {
    base: String,
    forms: Arc<Mutex<Vec<Form>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn spawn(responder: Box<Responder>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        let forms = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let handle = {
            let forms = Arc::clone(&forms);
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    let Ok((stream, _)) = listener.accept() else {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    stream.set_nonblocking(false).expect("blocking stream");
                    let mut reader = BufReader::new(stream);
                    let mut length = 0;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some((name, value)) = line.split_once(':') {
                            if name.eq_ignore_ascii_case("content-length") {
                                length = value.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    let mut body = vec![0; length];
                    let _ = reader.read_exact(&mut body);
                    let form = decode_form(&String::from_utf8_lossy(&body));
                    let number = {
                        let mut forms = forms.lock().unwrap();
                        forms.push(form.clone());
                        forms.len()
                    };
                    let (status, body) = responder(number, &form);
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let mut stream = reader.into_inner();
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
                }
            })
        };
        Self {
            base,
            forms,
            stop,
            handle: Some(handle),
        }
    }

    fn forms(&self) -> Vec<Form> {
        self.forms.lock().unwrap().clone()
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

fn decode_form(body: &str) -> Form {
    body.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (percent_decode(key), percent_decode(value)))
        .collect()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => out.push(b' '),
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap();
                out.push(u8::from_str_radix(hex, 16).unwrap());
                index += 2;
            }
            byte => out.push(byte),
        }
        index += 1;
    }
    String::from_utf8(out).unwrap()
}

/// The request's original text, markup included.
fn original_text(form: &Form) -> String {
    let data: Value = serde_json::from_str(&form["data"]).unwrap();
    data["annotation"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            item.get("text")
                .or_else(|| item.get("markup"))
                .and_then(Value::as_str)
                .unwrap()
                .to_string()
        })
        .collect()
}

/// A LanguageTool answer flagging every `teh` and `Fehlerr` in the
/// request's text at its UTF-16 offset.
fn answer(form: &Form) -> String {
    let text = original_text(form);
    let mut matches = Vec::new();
    for (word, rule, replacement) in [
        ("teh", "MORFOLOGIK_RULE_EN_US", "the"),
        ("Fehlerr", "GERMAN_SPELLER_RULE", "Fehler"),
    ] {
        for (at, _) in text.match_indices(word) {
            matches.push(serde_json::json!({
                "message": "Possible spelling mistake found.",
                "shortMessage": "Spelling mistake",
                "replacements": [{"value": replacement}],
                "offset": text[..at].encode_utf16().count(),
                "length": word.len(),
                "rule": {
                    "id": rule,
                    "description": "Possible spelling mistake",
                    "issueType": "misspelling",
                    "category": {"id": "TYPOS", "name": "Possible Typo"}
                }
            }));
        }
    }
    let language = if form["language"] == "auto" {
        if text.contains("Ein ") {
            "de-DE"
        } else {
            "en-US"
        }
    } else {
        form["language"].as_str()
    };
    serde_json::json!({
        "software": {"name": "LanguageTool", "version": "6.5"},
        "language": {"name": language, "code": language},
        "matches": matches
    })
    .to_string()
}

fn vault(files: &[(&str, &str)], config: &str) -> TempDir {
    let directory = TempDir::new().expect("temp dir");
    fs::create_dir_all(directory.path().join(".vulcan")).expect("vulcan dir");
    fs::write(directory.path().join(".vulcan/config.toml"), config).unwrap();
    for (path, text) in files {
        let target = directory.path().join(path);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(target, text).unwrap();
    }
    directory
}

fn lint(root: &Path, args: &[&str]) -> assert_cmd::assert::Assert {
    vulcan_command()
        .arg("--root")
        .arg(root)
        .args(["--output", "json", "lint", "language"])
        .args(args)
        .env("LT_TEST_KEY", "secret-test-key")
        .assert()
}

fn json(assert: &assert_cmd::assert::Assert) -> Value {
    serde_json::from_slice(&assert.get_output().stdout).expect("json report")
}

fn config(server: &Server, extra: &str) -> String {
    format!(
        "[language_check]\nendpoint = \"{}\"\nretries = 1\n{extra}",
        server.base
    )
}

const NOTE: &str = "---\nlt-disabledRules: [EN_QUOTES]\n---\n# Grüße 😀\n\nI saw teh `teh` cat at https://teh.example/ today.\n";

#[test]
#[allow(clippy::too_many_lines)]
fn lint_language_reports_diagnostics_without_writing_and_lint_apply_fixes_them() {
    let server = Server::spawn(Box::new(|_, form| ("200 OK", answer(form))));
    let directory = vault(
        &[("Note.md", NOTE), ("Deutsch.md", "Ein Fehlerr hier.\n")],
        &config(
            &server,
            "username = \"me@example.com\"\napi_key_env = \"LT_TEST_KEY\"\ndisabled_rules = [\"WHITESPACE_RULE\"]\n",
        ),
    );
    let assert = lint(directory.path(), &["--exit-code"]).code(2);
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    assert!(!stdout.contains("secret-test-key"), "{stdout}");
    let report = json(&assert);
    assert_eq!(report["summary"]["diagnostics"], 2);
    assert_eq!(report["summary"]["checked"], 2);
    let files = report["files"].as_array().unwrap();
    assert_eq!(files[0]["path"], "Deutsch.md");
    assert_eq!(files[0]["languages"][0], "de-DE");
    let note = &files[1];
    assert_eq!(note["path"], "Note.md");
    let diagnostic = &note["diagnostics"][0];
    assert_eq!(diagnostic["text"], "teh");
    assert_eq!(diagnostic["line"], 6);
    assert_eq!(diagnostic["column"], 7);
    let start = usize::try_from(diagnostic["start"].as_u64().unwrap()).unwrap();
    assert_eq!(&NOTE[start..start + 3], "teh");
    assert_eq!(diagnostic["fixable"], true);
    assert_eq!(note["diagnostics"].as_array().unwrap().len(), 1);

    let forms = server.forms();
    assert_eq!(forms.len(), 2);
    let form = forms
        .iter()
        .find(|form| original_text(form).contains("Grüße"))
        .unwrap();
    assert_eq!(form["language"], "auto");
    assert_eq!(form["level"], "default");
    assert_eq!(form["disabledRules"], "WHITESPACE_RULE,EN_QUOTES");
    assert_eq!(form["username"], "me@example.com");
    assert_eq!(form["apiKey"], "secret-test-key");
    assert_eq!(
        fs::read_to_string(directory.path().join("Note.md")).unwrap(),
        NOTE
    );

    let saved = directory.path().join("report.json");
    fs::write(&saved, assert.get_output().stdout.clone()).unwrap();
    let id = diagnostic["id"].as_str().unwrap().to_string();
    let preview = vulcan_command()
        .arg("--root")
        .arg(directory.path())
        .args(["lint", "apply"])
        .arg(&saved)
        .args(["--accept", &id, "--dry-run"])
        .assert()
        .success();
    let preview = String::from_utf8_lossy(&preview.get_output().stdout).to_string();
    assert!(
        preview.contains("Would apply Note.md:6 teh -> the"),
        "{preview}"
    );
    assert!(preview.contains("+ I saw the `teh` cat"), "{preview}");
    assert_eq!(
        fs::read_to_string(directory.path().join("Note.md")).unwrap(),
        NOTE
    );

    let applied: Value = serde_json::from_slice(
        &vulcan_command()
            .arg("--root")
            .arg(directory.path())
            .args(["--output", "json", "lint", "apply"])
            .arg(&saved)
            .arg("--all")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert_eq!(applied["applied"], 2);
    assert_eq!(
        fs::read_to_string(directory.path().join("Note.md")).unwrap(),
        NOTE.replace("saw teh", "saw the")
    );
    assert_eq!(
        fs::read_to_string(directory.path().join("Deutsch.md")).unwrap(),
        "Ein Fehler hier.\n"
    );
    // Applying the same report again finds the notes changed.
    let again: Value = serde_json::from_slice(
        &vulcan_command()
            .arg("--root")
            .arg(directory.path())
            .args(["--output", "json", "lint", "apply"])
            .arg(&saved)
            .arg("--all")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert_eq!(again["applied"], 0);
    assert_eq!(again["rejected"][0]["reason"], "changed");
}

#[test]
fn lint_language_reports_server_failures_and_retries_transient_ones() {
    // The first request gets a 503 and is retried; the "locked" note always
    // gets a 401; the "broken" note gets a non-LanguageTool answer.
    let server = Server::spawn(Box::new(|number, form| {
        let text = original_text(form);
        if text.contains("locked") {
            ("401 Unauthorized", "{\"message\":\"bad key\"}".to_string())
        } else if text.contains("broken") {
            ("200 OK", "<html>maintenance</html>".to_string())
        } else if number == 1 {
            ("503 Service Unavailable", String::new())
        } else {
            ("200 OK", answer(form))
        }
    }));
    let directory = vault(
        &[
            ("a.md", "first teh\n"),
            ("b.md", "locked teh\n"),
            ("c.md", "broken teh\n"),
        ],
        &config(&server, "concurrency = 1\n"),
    );
    let assert = lint(directory.path(), &[]).code(1);
    let report = json(&assert);
    assert_eq!(report["files"][0]["path"], "a.md");
    let failures = report["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 2);
    assert_eq!(failures[0]["path"], "b.md");
    assert_eq!(failures[0]["kind"], "authentication");
    assert_eq!(failures[0]["attempts"], 1);
    assert_eq!(failures[1]["path"], "c.md");
    assert_eq!(failures[1]["kind"], "malformed");
    assert_eq!(server.forms().len(), 4, "one retry after the 503");
}

#[test]
fn lint_language_reports_an_unreachable_server() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let directory = vault(
        &[("a.md", "teh\n")],
        &format!("[language_check]\nendpoint = \"http://127.0.0.1:{port}\"\nretries = 0\ntimeout_seconds = 5\n"),
    );
    let report = json(&lint(directory.path(), &[]).code(1));
    assert_eq!(report["failures"][0]["kind"], "unavailable");
}

#[test]
fn lint_language_needs_an_endpoint_and_network_permission() {
    let directory = vault(&[("a.md", "teh\n")], "");
    let assert = vulcan_command()
        .arg("--root")
        .arg(directory.path())
        .args(["lint", "language"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).to_string();
    assert!(stderr.contains("language_check.endpoint"), "{stderr}");

    let server = Server::spawn(Box::new(|_, form| ("200 OK", answer(form))));
    let directory = vault(&[("a.md", "teh\n")], &config(&server, ""));
    fs::write(
        directory.path().join(".vulcan/config.local.toml"),
        "[permissions.profiles.offline]\nread = \"all\"\nwrite = \"all\"\nnetwork = \"deny\"\n",
    )
    .unwrap();
    let assert = vulcan_command()
        .arg("--root")
        .arg(directory.path())
        .args(["--permissions", "offline", "lint", "language"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).to_string();
    assert!(stderr.contains("network"), "{stderr}");
    assert!(server.forms().is_empty(), "nothing is sent when denied");
}

#[test]
fn lint_language_profiles_and_flags_shape_requests_and_human_output() {
    let server = Server::spawn(Box::new(|_, form| ("200 OK", answer(form))));
    let directory = vault(
        &[("a.md", "Ein Fehlerr und teh.\n")],
        &config(
            &server,
            "[language_check.profiles.german]\nlanguage = \"de-DE\"\npicky = true\n",
        ),
    );
    let assert = vulcan_command()
        .arg("--root")
        .arg(directory.path())
        .args([
            "lint",
            "language",
            "--profile",
            "german",
            "--disable-category",
            "STYLE",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    assert!(
        stdout.contains("a.md:1:5: Possible spelling mistake found. [GERMAN_SPELLER_RULE] \"Fehlerr\" -> 1. Fehler"),
        "{stdout}"
    );
    assert!(stdout.contains("2 issues (2 fixable)"), "{stdout}");
    let form = &server.forms()[0];
    assert_eq!(form["language"], "de-DE");
    assert_eq!(form["level"], "picky");
    assert_eq!(form["disabledCategories"], "STYLE");
    assert!(!form.contains_key("apiKey"));

    vulcan_command()
        .arg("--root")
        .arg(directory.path())
        .args(["lint", "language", "--profile", "missing"])
        .assert()
        .failure();
}
