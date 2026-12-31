use super::*;
use std::fs;
#[cfg(feature = "browser-cookies")]
use std::path::Path;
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

    #[cfg(feature = "browser-cookies")]
    mod browser {
        use super::*;
        use crate::browser_cookies::tests::firefox_store;

        const FAR: i64 = 4_000_000_000;

        /// A vault whose `portal` profile reads a synthetic Firefox
        /// profile directory; `permissions` adds permission profiles.
        fn browser_vault(
            note: &str,
            store: impl FnOnce(&Path),
            permissions: &str,
        ) -> (TempDir, VaultPaths, TempDir) {
            let profile = TempDir::new().expect("profile");
            store(profile.path());
            let (temp, paths) = vault(
                &[("N.md", note)],
                &format!(
                    "{LOCAL}\n[assets.localize.credentials.portal]\ndomains = [\"127.0.0.1\"]\nbrowser = {{ name = \"firefox\", path = '{}' }}\n{permissions}",
                    profile.path().display()
                ),
            );
            (temp, paths, profile)
        }

        fn portal(dry_run: bool, permission_profile: Option<&str>) -> AssetLocalizeRequest {
            AssetLocalizeRequest {
                dry_run,
                credentials: Some("portal".into()),
                permission_profile: permission_profile.map(ToString::to_string),
                ..AssetLocalizeRequest::default()
            }
        }

        #[test]
        fn browser_cookies_reach_their_host_and_not_a_redirect_elsewhere() {
            let target = serve(vec![ok("image/png", PNG)]);
            let port = target.base.rsplit(':').next().unwrap().to_string();
            let first = serve(vec![
                ok("image/png", PNG),
                status(302, &format!("Location: http://localhost:{port}/b.png\r\n")),
            ]);
            let note = format!("![a]({0}/a.png)\n![b]({0}/private/b.png)\n", first.base);
            let (_temp, paths, _profile) = browser_vault(
                &note,
                |dir| {
                    firefox_store(
                        &dir.join("cookies.sqlite"),
                        &[
                            ("127.0.0.1", "/", "sid", "br0wser-s3cret", false, FAR, ""),
                            ("127.0.0.1", "/", "tls", "only-https", true, FAR, ""),
                            ("127.0.0.1", "/", "stale", "gone", false, 1_000, ""),
                            ("localhost", "/", "other", "never-sent", false, FAR, ""),
                        ],
                    );
                },
                "",
            );
            let report = localize_assets(&paths, &portal(false, None), None).expect("localize");
            let requests = first.requests.lock().expect("lock").clone();
            assert_eq!(requests.len(), 2);
            for request in &requests {
                let lower = request.to_ascii_lowercase();
                assert!(
                    lower.contains("cookie: sid=br0wser-s3cret\r\n"),
                    "{request}"
                );
                assert!(!lower.contains("only-https") && !lower.contains("gone"));
            }
            // The redirect left the profile's domains: no cookie there,
            // not even the store's cookie for that host.
            let redirected = target.requests.lock().expect("lock").clone();
            assert_eq!(redirected.len(), 1);
            assert!(!redirected[0].to_ascii_lowercase().contains("cookie"));
            assert_eq!(report.summary.failed, 0, "{report:#?}");

            let json = serde_json::to_string(&report).expect("json");
            for secret in ["br0wser-s3cret", "only-https", "never-sent", "sid="] {
                assert!(!json.contains(secret), "{secret} leaked: {json}");
            }
            let diagnostic = report
                .diagnostics
                .iter()
                .find(|diagnostic| diagnostic.code == "browser_cookies")
                .expect("counts");
            assert!(
                diagnostic.message.contains("uses 2 cookies"),
                "{diagnostic:?}"
            );
            assert!(diagnostic.message.contains("1 expired"), "{diagnostic:?}");
        }

        #[test]
        fn a_dry_run_checks_the_profile_but_never_opens_the_store_or_the_network() {
            let server = serve(vec![ok("image/png", PNG)]);
            let note = format!("![a]({}/a.png)\n", server.base);
            // Not a database: opening it would fail the run.
            let (_temp, paths, _profile) = browser_vault(
                &note,
                |dir| fs::write(dir.join("cookies.sqlite"), b"garbage, not sqlite").expect("store"),
                "",
            );
            let report = localize_assets(&paths, &portal(true, None), None).expect("dry run");
            assert!(server.requests.lock().expect("lock").is_empty());
            assert!(report
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "browser_cookies_planned"));
            let error = localize_assets(&paths, &portal(false, None), None)
                .expect_err("a real run opens it");
            assert!(
                error
                    .to_string()
                    .contains("not a readable firefox cookie store"),
                "{error}"
            );
            assert!(server.requests.lock().expect("lock").is_empty());
        }

        #[test]
        fn a_missing_store_fails_dry_runs_too() {
            let note = "![a](http://127.0.0.1:9/a.png)\n";
            let (_temp, paths, _profile) = browser_vault(note, |_| {}, "");
            let error = localize_assets(&paths, &portal(true, None), None).expect_err("no store");
            assert!(error.to_string().contains("no cookie store"), "{error}");
        }

        #[test]
        fn browser_cookies_need_their_own_permission_beyond_network() {
            let server = serve(vec![ok("image/png", PNG)]);
            let note = format!("![a]({}/a.png)\n", server.base);
            let (_temp, paths, _profile) = browser_vault(
                &note,
                |dir| {
                    firefox_store(
                        &dir.join("cookies.sqlite"),
                        &[("127.0.0.1", "/", "sid", "x", false, FAR, "")],
                    );
                },
                "\n[permissions.profiles.fetcher]\nread = \"all\"\nwrite = \"all\"\nnetwork = \"allow\"\n\n[permissions.profiles.cookies]\nread = \"all\"\nwrite = \"all\"\nnetwork = \"allow\"\nbrowser_cookies = \"allow\"\n",
            );
            for dry_run in [true, false] {
                let error = localize_assets(&paths, &portal(dry_run, Some("fetcher")), None)
                    .expect_err("denied");
                assert!(
                    error.to_string().contains("browser cookie access"),
                    "{error}"
                );
            }
            assert!(server.requests.lock().expect("lock").is_empty());
            let report =
                localize_assets(&paths, &portal(false, Some("cookies")), None).expect("allowed");
            assert_eq!(report.summary.written, 1);
        }

        #[test]
        fn a_store_without_cookies_for_the_domains_fails_instead_of_going_unauthenticated() {
            let server = serve(vec![ok("image/png", PNG)]);
            let note = format!("![a]({}/a.png)\n", server.base);
            let (_temp, paths, _profile) = browser_vault(
                &note,
                |dir| {
                    firefox_store(
                        &dir.join("cookies.sqlite"),
                        &[(".example.com", "/", "sid", "x", false, FAR, "")],
                    );
                },
                "",
            );
            let error =
                localize_assets(&paths, &portal(false, None), None).expect_err("no cookies");
            assert!(
                error.to_string().contains("found no usable cookies"),
                "{error}"
            );
            assert!(server.requests.lock().expect("lock").is_empty());
        }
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
