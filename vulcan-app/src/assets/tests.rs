use super::*;
use std::fs;
use tempfile::TempDir;
use vulcan_core::{scan_vault, ScanMode};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRpng-body";
#[cfg(feature = "web")]
const JPEG: &[u8] = b"\xff\xd8\xff\xe0jpeg-body";
/// `PNG` as base64.
fn png_base64() -> String {
    base64::engine::general_purpose::STANDARD.encode(PNG)
}

fn vault(files: &[(&str, &str)], local_config: &str) -> (TempDir, VaultPaths) {
    let temp = TempDir::new().expect("temp dir");
    fs::create_dir_all(temp.path().join(".vulcan")).expect(".vulcan");
    fs::write(temp.path().join(".vulcan/config.local.toml"), local_config).expect("config");
    for (path, contents) in files {
        let path = temp.path().join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(path, contents).expect("write");
    }
    let paths = VaultPaths::new(temp.path());
    scan_vault(&paths, ScanMode::Full).expect("scan");
    (temp, paths)
}

#[cfg(feature = "web")]
const LOCAL: &str =
    "[assets.localize]\nhttps_only = false\nallow_private_addresses = true\nretries = 0\nconcurrency = 1\n";

fn run(paths: &VaultPaths, dry_run: bool) -> AssetLocalizeReport {
    localize_assets(
        paths,
        &AssetLocalizeRequest {
            dry_run,
            ..AssetLocalizeRequest::default()
        },
        None,
    )
    .expect("localize")
}

fn read(temp: &TempDir, path: &str) -> String {
    fs::read_to_string(temp.path().join(path)).expect("read")
}

#[test]
fn data_images_are_decoded_named_by_hash_and_rewritten() {
    let note = format!("# Trip\n\n![dot](data:image/png;base64,{})\n", png_base64());
    let (temp, paths) = vault(
        &[("Notes/Trip.md", &note)],
        "[assets.localize]\nfolder = \"./img\"\n",
    );
    let preview = run(&paths, true);
    assert_eq!(preview.updated, vec!["Notes/Trip.md".to_string()]);
    assert!(preview.written.is_empty());
    assert_eq!(
        read(&temp, "Notes/Trip.md"),
        note,
        "a dry run writes nothing"
    );
    assert!(!temp.path().join("Notes/img").exists());

    let report = run(&paths, false);
    let hash = blake3::hash(PNG).to_hex().to_string();
    let expected = format!("Notes/img/{}.png", &hash[..16]);
    assert_eq!(report.written, vec![expected.clone()]);
    assert_eq!(fs::read(temp.path().join(&expected)).expect("asset"), PNG);
    assert_eq!(
        read(&temp, "Notes/Trip.md"),
        format!("# Trip\n\n![dot](img/{}.png)\n", &hash[..16])
    );

    // Idempotent: nothing left to localize.
    let again = run(&paths, false);
    assert_eq!(again.summary.references, 0);
}

#[cfg(feature = "web")]
mod remote {
    use super::super::fetch::tests::{ok, serve, status};
    use super::*;

    #[test]
    fn remote_images_in_every_form_are_localized_once() {
        let server = serve(vec![ok("image/png", PNG), ok("image/jpeg", JPEG)]);
        let base = &server.base;
        let note = format!(
            "---\ncover: {base}/c.jpg\n---\n![a]({base}/a.png?size=2#frag)\n<img src=\"{base}/a.png?size=2\">\n![[{base}/c.jpg|200]]\n"
        );
        let (temp, paths) = vault(
            &[("Field Notes.md", &note)],
            &format!("{LOCAL}folder = \"_resources/{{note}}\"\nname = \"{{source}}\"\n"),
        );

        let preview = run(&paths, true);
        assert!(
            server.requests.lock().expect("lock").is_empty(),
            "a dry run never fetches"
        );
        assert!(preview
            .assets
            .iter()
            .all(|asset| asset.status == AssetStatus::WouldDownload));
        assert!(preview.updated.is_empty());

        let report = run(&paths, false);
        assert_eq!(report.summary.failed, 0, "{report:#?}");
        assert_eq!(
            report.written,
            vec![
                "_resources/Field Notes/a.png".to_string(),
                "_resources/Field Notes/c.jpg".to_string()
            ]
        );
        assert_eq!(server.requests.lock().expect("lock").len(), 2);
        assert_eq!(
            read(&temp, "Field Notes.md"),
            "---\ncover: \"[[_resources/Field Notes/c.jpg]]\"\n---\n![a](<_resources/Field Notes/a.png>)\n<img src=\"_resources/Field%20Notes/a.png\">\n![[_resources/Field Notes/c.jpg|200]]\n"
        );
        // The vault indexes the new files and their links resolve.
        let doctor = vulcan_core::doctor_vault(&paths).expect("doctor");
        assert!(
            doctor.broken_embeds.is_empty(),
            "{:?}",
            doctor.broken_embeds
        );
    }

    #[test]
    fn failures_leave_their_references_remote() {
        let server = serve(vec![
            ok("text/html", b"<html>login</html>"),
            status(404, ""),
            ok("image/png", PNG),
        ]);
        let base = &server.base;
        let note = format!("![x]({base}/x.png)\n![y]({base}/y.png)\n![z]({base}/z.png)\n");
        let (temp, paths) = vault(&[("N.md", &note)], LOCAL);
        let report = run(&paths, false);
        let codes = report
            .assets
            .iter()
            .map(|asset| asset.error.as_ref().map(|error| error.code.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(codes, vec![Some("not_an_image"), Some("http_error"), None]);
        let hash = blake3::hash(PNG).to_hex().to_string();
        assert_eq!(
            read(&temp, "N.md"),
            format!(
                "![x]({base}/x.png)\n![y]({base}/y.png)\n![z]({}.png)\n",
                &hash[..16]
            )
        );
    }

    #[test]
    fn mime_mismatches_are_diagnosed_and_the_real_type_wins() {
        let server = serve(vec![ok("image/png", JPEG)]);
        let note = format!("![x]({}/photo.png)\n", server.base);
        let (temp, paths) = vault(
            &[("N.md", &note)],
            &format!("{LOCAL}name = \"{{source}}\"\n"),
        );
        let report = run(&paths, false);
        assert_eq!(report.written, vec!["photo.jpg".to_string()]);
        let codes = report
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.code.as_str())
            .collect::<Vec<_>>();
        assert_eq!(codes, vec!["content_type_mismatch", "extension_mismatch"]);
        assert_eq!(read(&temp, "N.md"), "![x](photo.jpg)\n");
    }

    #[test]
    fn existing_files_with_other_bytes_are_never_overwritten() {
        let server = serve(vec![ok("image/png", PNG)]);
        let note = format!("![x]({}/a.png)\n", server.base);
        let (temp, paths) = vault(
            &[("N.md", &note), ("A.png", "other bytes")],
            &format!("{LOCAL}name = \"{{source}}\"\n"),
        );
        let report = run(&paths, false);
        assert_eq!(report.written, vec!["a-1.png".to_string()]);
        assert_eq!(
            report.assets[0].collisions,
            vec![AssetCollision::CaseInsensitive]
        );
        assert_eq!(read(&temp, "A.png"), "other bytes");
    }

    #[test]
    fn path_traversal_in_urls_stays_in_the_folder() {
        let server = serve(vec![ok("image/png", PNG)]);
        let note = format!("![x]({}/..%2F..%2Fescape.png)\n", server.base);
        let (temp, paths) = vault(
            &[("N.md", &note)],
            &format!("{LOCAL}name = \"{{source}}\"\n"),
        );
        let report = run(&paths, false);
        assert_eq!(report.written.len(), 1);
        assert!(!report.written[0].contains('/'), "{:?}", report.written);
        assert!(temp.path().join(&report.written[0]).exists());
    }

    #[test]
    fn network_permission_denial_fails_assets_without_requests() {
        let server = serve(vec![ok("image/png", PNG)]);
        let note = format!("![x]({}/a.png)\n", server.base);
        let (_temp, paths) = vault(
            &[("N.md", &note)],
            &format!("{LOCAL}\n[permissions.profiles.offline]\nread = \"all\"\nwrite = \"all\"\nnetwork = \"deny\"\n"),
        );
        let report = localize_assets(
            &paths,
            &AssetLocalizeRequest {
                permission_profile: Some("offline".into()),
                ..AssetLocalizeRequest::default()
            },
            None,
        )
        .expect("localize");
        assert_eq!(
            report.assets[0]
                .error
                .as_ref()
                .map(|error| error.code.as_str()),
            Some("permission_denied")
        );
        assert!(server.requests.lock().expect("lock").is_empty());
    }

    /// A note the profile may not write fails the run before anything is
    /// downloaded or written, so no asset is left behind for it.
    #[test]
    fn a_note_the_profile_cannot_write_fails_before_any_download() {
        let server = serve(vec![ok("image/png", PNG)]);
        let note = format!("![x]({}/a.png)\n", server.base);
        let (temp, paths) = vault(
            &[("N.md", &note)],
            &format!("{LOCAL}\n[permissions.profiles.assets]\nread = \"all\"\nwrite = {{ allow = [\"folder:Other/**\"] }}\nnetwork = \"allow\"\n"),
        );
        let error = localize_assets(
            &paths,
            &AssetLocalizeRequest {
                permission_profile: Some("assets".into()),
                ..AssetLocalizeRequest::default()
            },
            None,
        )
        .expect_err("the note is not writable");
        assert!(error.to_string().contains("N.md"), "{error}");
        assert!(server.requests.lock().expect("lock").is_empty());
        assert_eq!(read(&temp, "N.md"), note);
        let files = fs::read_dir(temp.path())
            .expect("dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 2, "{files:?}");
    }

    #[test]
    fn credentials_come_from_the_environment_only_when_named() {
        let server = serve(vec![ok("image/png", PNG)]);
        let note = format!("![x]({}/a.png)\n", server.base);
        let env = "VULCAN_TEST_ASSET_TOKEN_7F3A";
        let (_temp, paths) = vault(
            &[("N.md", &note)],
            &format!(
                "{LOCAL}\n[assets.localize.credentials.wiki]\ndomains = [\"127.0.0.1\"]\nheaders = {{ Authorization = {{ env = \"{env}\" }} }}\n"
            ),
        );
        let request = |dry_run| AssetLocalizeRequest {
            dry_run,
            credentials: Some("wiki".into()),
            ..AssetLocalizeRequest::default()
        };
        // A dry run validates the profile without reading the variable.
        localize_assets(&paths, &request(true), None).expect("dry run");
        let error = localize_assets(&paths, &request(false), None).expect_err("unset variable");
        assert!(error.to_string().contains(env));
        assert!(server.requests.lock().expect("lock").is_empty());
        let unknown = localize_assets(
            &paths,
            &AssetLocalizeRequest {
                credentials: Some("missing".into()),
                ..AssetLocalizeRequest::default()
            },
            None,
        )
        .expect_err("unknown profile");
        assert!(unknown.to_string().contains("missing"));
    }

    #[test]
    fn credential_values_reach_their_host_but_never_the_report() {
        let server = serve(vec![ok("image/png", PNG)]);
        let note = format!("![x]({}/a.png?sig=abc)\n", server.base);
        let env = "VULCAN_TEST_ASSET_COOKIE_91C2";
        let (_temp, paths) = vault(
            &[("N.md", &note)],
            &format!(
                "{LOCAL}\n[assets.localize.credentials.wiki]\ndomains = [\"127.0.0.1\"]\ncookie = {{ env = \"{env}\" }}\n"
            ),
        );
        std::env::set_var(env, "session=t0p-s3cret");
        let report = localize_assets(
            &paths,
            &AssetLocalizeRequest {
                credentials: Some("wiki".into()),
                ..AssetLocalizeRequest::default()
            },
            None,
        )
        .expect("localize");
        std::env::remove_var(env);
        assert_eq!(report.summary.written, 1);
        assert!(server.requests.lock().expect("lock")[0]
            .to_ascii_lowercase()
            .contains("cookie: session=t0p-s3cret"));
        let json = serde_json::to_string(&report).expect("json");
        assert!(!json.contains("t0p-s3cret"));
        assert!(!json.contains("sig=abc"), "queries are redacted: {json}");
        assert_eq!(report.credentials.as_deref(), Some("wiki"));
    }
}

#[test]
fn shared_config_cannot_define_credentials() {
    let temp = TempDir::new().expect("temp dir");
    fs::create_dir_all(temp.path().join(".vulcan")).expect(".vulcan");
    fs::write(
        temp.path().join(".vulcan/config.toml"),
        "[assets.localize]\nallow_private_addresses = true\n[assets.localize.credentials.wiki]\ndomains = [\"example.com\"]\ncookie = { env = \"HOME\" }\n",
    )
    .expect("config");
    let paths = VaultPaths::new(temp.path());
    let loaded = load_vault_config(&paths);
    assert!(loaded.config.assets.localize.credentials.is_empty());
    assert!(!loaded.config.assets.localize.allow_private_addresses);
}
