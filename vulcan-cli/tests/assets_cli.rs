//! `vulcan assets localize`: remote and data images become vault attachments.

use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Write as _};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use vulcan_test_support::vulcan_command;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRpng-body";
/// `PNG` in base64.
const PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUnBuZy1ib2R5";

fn vulcan(vault: &Path) -> Command {
    let mut command = vulcan_command();
    command.arg("--root").arg(vault);
    command
}

fn json(assert: &assert_cmd::assert::Assert) -> Value {
    serde_json::from_slice(&assert.get_output().stdout).expect("JSON output")
}

fn write(vault: &Path, path: &str, contents: &str) {
    let path = vault.join(path);
    fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    fs::write(path, contents).expect("write");
}

fn read(vault: &Path, path: &str) -> String {
    fs::read_to_string(vault.join(path)).expect("read")
}

fn scan(vault: &Path) {
    fs::create_dir_all(vault.join(".vulcan")).expect(".vulcan");
    vulcan(vault).args(["scan", "--full"]).assert().success();
}

/// Answers each connection with the next response; counts requests.
fn serve(responses: Vec<Vec<u8>>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    std::thread::spawn(move || {
        for response in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut head = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            seen.lock().expect("lock").push(head);
            let _ = stream.write_all(&response);
        }
    });
    (base, requests)
}

fn ok_png() -> Vec<u8> {
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        PNG.len()
    )
    .into_bytes();
    response.extend_from_slice(PNG);
    response
}

#[test]
fn data_images_are_localized_after_a_mutation_free_dry_run() {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path();
    let note = format!("# Trip\n\n![dot](data:image/png;base64,{PNG_BASE64})\n");
    write(vault, "Trip.md", &note);
    write(
        vault,
        ".vulcan/config.toml",
        "[assets.localize]\nfolder = \"_resources/{note}\"\nname = \"{note}-{hash:8}\"\n",
    );
    scan(vault);

    let preview = vulcan(vault)
        .args(["--output", "json", "assets", "localize", "--dry-run"])
        .assert()
        .success();
    let preview = json(&preview);
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["updated"], serde_json::json!(["Trip.md"]));
    assert_eq!(preview["assets"][0]["status"], "planned");
    assert_eq!(read(vault, "Trip.md"), note);
    assert!(!vault.join("_resources").exists());

    let applied = vulcan(vault)
        .args(["--output", "json", "assets", "localize", "--no-commit"])
        .assert()
        .success();
    let applied = json(&applied);
    let path = applied["written"][0]
        .as_str()
        .expect("written path")
        .to_string();
    assert!(path.starts_with("_resources/Trip/Trip-"), "{path}");
    assert_eq!(fs::read(vault.join(&path)).expect("asset"), PNG);
    assert_eq!(
        read(vault, "Trip.md"),
        format!("# Trip\n\n![dot]({path})\n")
    );

    // The localized image is an ordinary, resolved embed.
    let doctor = vulcan(vault)
        .args(["--output", "json", "doctor"])
        .assert()
        .success();
    assert_eq!(json(&doctor)["broken_embeds"], serde_json::json!([]));
}

#[test]
fn remote_images_download_once_and_report_failures() {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path();
    let (base, requests) = serve(vec![
        ok_png(),
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
    ]);
    let note = format!("![a]({base}/a.png)\n<img src=\"{base}/a.png\">\n![b]({base}/b.png)\n");
    write(vault, "N.md", &note);
    write(
        vault,
        ".vulcan/config.local.toml",
        "[assets.localize]\nhttps_only = false\nallow_private_addresses = true\nretries = 0\nconcurrency = 1\nname = \"{source}\"\n",
    );
    scan(vault);

    vulcan(vault)
        .args(["assets", "localize", "--dry-run"])
        .assert()
        .success();
    assert!(
        requests.lock().expect("lock").is_empty(),
        "dry runs never fetch"
    );

    let assert = vulcan(vault)
        .args(["--output", "json", "assets", "localize", "--no-commit"])
        .assert()
        .success();
    let report = json(&assert);
    assert_eq!(report["written"], serde_json::json!(["a.png"]));
    assert_eq!(report["summary"]["failed"], 1);
    assert_eq!(report["assets"][1]["error"]["code"], "http_error");
    assert_eq!(
        read(vault, "N.md"),
        format!("![a](a.png)\n<img src=\"a.png\">\n![b]({base}/b.png)\n")
    );
    assert_eq!(requests.lock().expect("lock").len(), 2);
}

#[test]
fn unknown_credential_profiles_fail_before_any_request() {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path();
    write(vault, "N.md", "![a](https://example.invalid/a.png)\n");
    scan(vault);
    vulcan(vault)
        .args(["assets", "localize", "--credentials", "wiki"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no credential profile `wiki`"));
}

#[test]
fn help_describes_the_safety_rules() {
    let assert = vulcan_command()
        .args(["assets", "--help"])
        .assert()
        .success();
    let help = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    assert!(help.contains("--dry-run` sends no request"));
    assert!(help.contains("localize"));
}

#[test]
fn local_images_plus_settings_seed_the_localizer() {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path();
    write(
        vault,
        ".obsidian/plugins/obsidian-local-images-plus/data.json",
        r#"{"saveAttE": "nextToNoteS", "mediaRootDir": "_resources/${notename}", "FileNameTemplate": "${originalname}", "PngToJpeg": true}"#,
    );
    let note = format!("![dot](data:image/png;base64,{PNG_BASE64})\n");
    write(vault, "Notes/Trip.md", &note);
    scan(vault);
    let assert = vulcan(vault)
        .args([
            "--output",
            "json",
            "config",
            "import",
            "local-images-plus",
            "--no-commit",
        ])
        .assert()
        .success();
    let report = json(&assert);
    assert!(report["skipped"]
        .as_array()
        .expect("skipped")
        .iter()
        .any(|item| item["source"] == "PngToJpeg"));
    let applied = vulcan(vault)
        .args(["--output", "json", "assets", "localize", "--no-commit"])
        .assert()
        .success();
    let path = json(&applied)["written"][0]
        .as_str()
        .expect("written")
        .to_string();
    assert!(path.starts_with("Notes/_resources/Trip/"), "{path}");
}

#[test]
fn dedupe_and_orphans_only_remove_after_rewriting_or_when_asked() {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path();
    write(vault, "A.md", "![[img/a.png]]\n![[img/a.png]]\n");
    write(vault, "B.md", "![[copy/a.png]]\n");
    write(vault, "img/a.png", "same");
    write(vault, "copy/a.png", "same");
    write(vault, "lonely.png", "x");
    scan(vault);

    let duplicates = vulcan(vault)
        .args(["--output", "json", "assets", "duplicates"])
        .assert()
        .success();
    let duplicates = json(&duplicates);
    assert_eq!(duplicates["groups"][0]["keep"], "img/a.png");
    assert_eq!(
        duplicates["groups"][0]["duplicates"],
        serde_json::json!(["copy/a.png"])
    );

    vulcan(vault)
        .args(["assets", "dedupe", "--dry-run"])
        .assert()
        .success();
    assert!(vault.join("copy/a.png").exists());
    let dedupe = vulcan(vault)
        .args(["--output", "json", "assets", "dedupe", "--no-commit"])
        .assert()
        .success();
    assert_eq!(json(&dedupe)["updated"], serde_json::json!(["B.md"]));
    assert!(!vault.join("copy/a.png").exists());
    assert!(vault.join(".trash/copy/a.png").exists());
    assert!(!read(vault, "B.md").contains("copy/"));

    let listed = vulcan(vault)
        .args(["--output", "json", "assets", "orphans"])
        .assert()
        .success();
    assert_eq!(json(&listed)["orphans"], serde_json::json!(["lonely.png"]));
    assert!(vault.join("lonely.png").exists());
    vulcan(vault)
        .args(["assets", "orphans", "--trash", "--no-commit"])
        .assert()
        .success();
    assert!(!vault.join("lonely.png").exists());
    assert!(vault.join(".trash/lonely.png").exists());
}

#[test]
fn localized_assets_follow_moves_and_reach_exports() {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path();
    let note = format!(
        "---\ncover: data:image/png;base64,{PNG_BASE64}\n---\n![dot](data:image/png;base64,{PNG_BASE64})\n"
    );
    write(vault, "Notes/Trip.md", &note);
    write(
        vault,
        ".vulcan/config.toml",
        "[assets.localize]\nfolder = \"./img\"\nname = \"dot\"\n",
    );
    scan(vault);
    vulcan(vault)
        .args(["assets", "localize", "--no-commit"])
        .assert()
        .success();
    assert_eq!(
        read(vault, "Notes/Trip.md"),
        "---\ncover: \"[[Notes/img/dot.png]]\"\n---\n![dot](img/dot.png)\n"
    );

    // A move of the asset rewrites both references.
    vulcan(vault)
        .args([
            "refactor",
            "move",
            "Notes/img/dot.png",
            "Assets/dot.png",
            "--no-commit",
        ])
        .assert()
        .success();
    let moved = read(vault, "Notes/Trip.md");
    assert!(!moved.contains("img/"), "{moved}");
    let links = vulcan(vault)
        .args(["--output", "json", "links", "Notes/Trip.md"])
        .assert()
        .success();
    let targets = String::from_utf8_lossy(&links.get_output().stdout)
        .lines()
        .map(|line| {
            serde_json::from_str::<Value>(line).expect("link")["resolved_target_path"].clone()
        })
        .collect::<Vec<_>>();
    assert_eq!(targets, vec![serde_json::json!("Assets/dot.png"); 2]);

    // A ZIP export carries the attachment.
    let archive = vault.join("export.zip");
    vulcan(vault)
        .args(["export", "zip", "--path"])
        .arg(&archive)
        .assert()
        .success();
    let mut zip = zip::ZipArchive::new(fs::File::open(&archive).expect("archive")).expect("zip");
    let names = (0..zip.len())
        .map(|index| {
            zip.by_index(index)
                .expect("entry")
                .name()
                .expect("name")
                .to_string()
        })
        .collect::<Vec<_>>();
    assert!(
        names.iter().any(|name| name.ends_with("Assets/dot.png")),
        "{names:?}"
    );
}

/// A 2x2 PNG with a transparent pixel, made with the image crate.
fn translucent_png() -> Vec<u8> {
    let image = image::RgbaImage::from_fn(2, 2, |x, y| {
        image::Rgba([10, 20, 30, if x == 0 && y == 0 { 0 } else { 255 }])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("encode");
    out.into_inner()
}

#[test]
fn convert_is_opt_in_reports_losses_and_retargets_links() {
    let temp = TempDir::new().expect("temp");
    let vault = temp.path();
    write(vault, "Note.md", "![[shot.png]]\n");
    fs::write(vault.join("shot.png"), translucent_png()).expect("png");
    scan(vault);

    let preview = vulcan(vault)
        .args([
            "--output",
            "json",
            "assets",
            "convert",
            "--to",
            "jpeg",
            "--dry-run",
        ])
        .assert()
        .success();
    let preview = json(&preview);
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["quality"], 85);
    assert_eq!(preview["assets"][0]["target"], "shot.jpg");
    let codes = preview["assets"][0]["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .map(|diagnostic| diagnostic["code"].as_str().expect("code").to_string())
        .collect::<Vec<_>>();
    assert!(codes.contains(&"alpha_dropped".to_string()), "{codes:?}");
    assert!(codes.contains(&"lossy_reencode".to_string()), "{codes:?}");
    assert_eq!(preview["updated"][0], "Note.md");
    assert!(!vault.join("shot.jpg").exists());

    vulcan(vault)
        .args(["assets", "convert", "--to", "webp", "--quality", "50"])
        .assert()
        .failure();

    vulcan(vault)
        .args([
            "assets",
            "convert",
            "--to",
            "jpeg",
            "--quality",
            "90",
            "--trash-originals",
            "--no-commit",
        ])
        .assert()
        .success();
    assert_eq!(read(vault, "Note.md"), "![[shot.jpg]]\n");
    assert!(vault.join(".trash/shot.png").exists());
    let jpeg = fs::read(vault.join("shot.jpg")).expect("jpg");
    assert_eq!(&jpeg[..3], b"\xff\xd8\xff");
}
