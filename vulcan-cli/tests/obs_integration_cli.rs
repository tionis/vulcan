//! OBS.10: commands of several OBS capabilities working together, in the
//! order `docs/specs/mutation-coordination.md` ("Operations spanning several
//! capabilities") fixes: writes and their scan, then generated navigation,
//! then the optional commit, then `on_refactor` hooks; and the surface every
//! new OBS command shares: human, Markdown, and JSON output without a
//! terminal, permission denial, dry runs, opt-in auto-commit, JSON that is
//! the application's report (what the daemon would serve), and builds
//! without the `web` feature.

use assert_cmd::Command;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command as ProcessCommand;
use tempfile::TempDir;
use vulcan_test_support::vulcan_command;

fn vulcan(vault: &Path) -> Command {
    let mut command = vulcan_command();
    command.arg("--root").arg(vault);
    command
}

fn json(assert: &assert_cmd::assert::Assert) -> Value {
    serde_json::from_slice(&assert.get_output().stdout).expect("JSON output")
}

fn write(vault: &Path, path: &str, contents: impl AsRef<[u8]>) {
    let path = vault.join(path);
    fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    fs::write(path, contents).expect("write");
}

fn read(vault: &Path, path: &str) -> String {
    fs::read_to_string(vault.join(path)).expect("read")
}

fn git(vault: &Path, arguments: &[&str]) -> String {
    let output = ProcessCommand::new("git")
        .arg("-C")
        .arg(vault)
        .args(arguments)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn init_git(vault: &Path) {
    git(vault, &["-c", "init.defaultBranch=main", "init", "--quiet"]);
    git(vault, &["config", "user.name", "Vulcan Test"]);
    git(vault, &["config", "user.email", "vulcan@example.com"]);
    git(vault, &["config", "core.autocrlf", "false"]);
    git(vault, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(vault: &Path) {
    git(vault, &["add", "."]);
    git(vault, &["commit", "--quiet", "-m", "initial"]);
}

/// The files the last commit changed.
fn last_commit_files(vault: &Path) -> Vec<String> {
    git(vault, &["show", "--name-only", "--format=", "HEAD"])
        .lines()
        .map(ToString::to_string)
        .collect()
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
const PNG_DATA_URL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUg==";

const CARD: &str =
    "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Grace Hopper\r\nUID:urn:uuid:grace\r\nEND:VCARD\r\n";

/// A plugin that records each `on_refactor` event as a note under `hooks/`,
/// named after its action.
const RECORDER: &str = r"
let count = 0;
function on_refactor(event) {
  count += 1;
  vault.create(`hooks/${event.action}-${Date.now()}-${count}.md`,
    { content: JSON.stringify(event.paths) });
}
";

fn hooks(vault: &Path, action: &str) -> usize {
    fs::read_dir(vault.join("hooks")).map_or(0, |entries| {
        entries
            .filter(|entry| {
                entry
                    .as_ref()
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .starts_with(&format!("{action}-"))
            })
            .count()
    })
}

/// Every OBS command that writes the vault without the network runs the
/// shared tail: it commits (auto-commit opt-in) and then fires `on_refactor`
/// with its action, as the older refactors do.
#[test]
fn obs_mutations_commit_and_then_fire_on_refactor_hooks() {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path().join("vault");
    write(
        &vault,
        ".vulcan/config.toml",
        "[git]\nauto_commit = true\n\n[plugins.recorder]\nenabled = true\nevents = [\"on_refactor\"]\nsandbox = \"fs\"\n",
    );
    write(&vault, ".vulcan/plugins/recorder.js", RECORDER);
    write(
        &vault,
        "Projects/Projects.md",
        "# Projects\n\n%% Waypoint %%\n",
    );
    write(&vault, "Projects/Alpha.md", "# Alpha\n");
    write(&vault, "Notes/Inline.md", format!("![x]({PNG_DATA_URL})\n"));
    write(&vault, "Notes/Uses.md", "![[a.png]] and ![[b.png]]\n");
    write(&vault, "a.png", PNG);
    write(&vault, "b.png", PNG);
    write(&vault, "orphan.gif", b"GIF89a");
    write(&vault, "Rename.md", "# Rename\n");
    write(temp.path(), "cards.vcf", CARD);
    init_git(&vault);
    commit_all(&vault);
    vulcan(&vault).args(["trust", "add"]).assert().success();
    vulcan(&vault)
        .args(["index", "scan", "--full"])
        .assert()
        .success();

    let cards = temp.path().join("cards.vcf");
    let commands: Vec<(Vec<&str>, &str, &str)> = vec![
        (
            vec!["navigation", "reconcile"],
            "navigation-reconcile",
            "Projects/Projects.md",
        ),
        (
            vec!["contact", "import-vcf", cards.to_str().expect("path")],
            "contact-import",
            "Contacts/Grace Hopper.md",
        ),
        (
            vec!["assets", "localize"],
            "assets-localize",
            "Notes/Inline.md",
        ),
        (vec!["assets", "dedupe"], "assets-dedupe", "Notes/Uses.md"),
        (
            vec!["assets", "orphans", "--trash"],
            "assets-orphans",
            "orphan.gif",
        ),
        (
            vec!["note", "rename", "Rename.md", "Renamed"],
            "note-rename",
            "Renamed.md",
        ),
    ];
    for (arguments, action, committed) in commands {
        let head = git(&vault, &["rev-parse", "HEAD"]);
        vulcan(&vault)
            .args(["--output", "json"])
            .args(&arguments)
            .assert()
            .success();
        assert_ne!(
            git(&vault, &["rev-parse", "HEAD"]),
            head,
            "{arguments:?} committed nothing"
        );
        assert!(
            last_commit_files(&vault).contains(&committed.to_string()),
            "{arguments:?}: {:?}",
            last_commit_files(&vault)
        );
        assert_eq!(hooks(&vault, action), 1, "{arguments:?} fired no hook");
    }

    // `--no-commit` keeps the write and the hook and skips the commit.
    write(&vault, "Projects/Beta.md", "# Beta\n");
    vulcan(&vault).args(["index", "scan"]).assert().success();
    let head = git(&vault, &["rev-parse", "HEAD"]);
    vulcan(&vault)
        .args(["navigation", "reconcile", "--no-commit"])
        .assert()
        .success();
    assert_eq!(git(&vault, &["rev-parse", "HEAD"]), head);
    assert!(read(&vault, "Projects/Projects.md").contains("[[Beta]]"));
    assert_eq!(hooks(&vault, "navigation-reconcile"), 2);
}

/// A command that adds files reconciles the generated navigation it makes
/// stale when `[navigation] on_change = "reconcile"`, and commits it with its
/// own changes; with the default it reports the regions on stderr.
#[test]
fn file_creating_commands_follow_up_generated_navigation() {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path().join("vault");
    write(&vault, ".vulcan/config.toml", "[git]\nauto_commit = true\n");
    write(
        &vault,
        "Contacts/Contacts.md",
        "# Contacts\n\n%% Begin Waypoint %%\n- [[Ada Lovelace]]\n\n%% End Waypoint %%\n",
    );
    write(
        &vault,
        "Contacts/Ada Lovelace.md",
        "---\nname: Ada Lovelace\n---\n",
    );
    write(temp.path(), "cards.vcf", CARD);
    init_git(&vault);
    commit_all(&vault);
    vulcan(&vault)
        .args(["index", "scan", "--full"])
        .assert()
        .success();
    let cards = temp.path().join("cards.vcf");

    let reported = vulcan(&vault)
        .args(["contact", "import-vcf", "--no-commit"])
        .arg(&cards)
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&reported.get_output().stderr).into_owned();
    assert!(
        stderr.contains("Generated navigation is now stale: Contacts/Contacts.md"),
        "{stderr}"
    );
    assert!(!read(&vault, "Contacts/Contacts.md").contains("Grace"));

    // Start over with reconciliation configured.
    git(&vault, &["checkout", "--quiet", "--", "."]);
    git(&vault, &["clean", "--quiet", "-fd", "Contacts"]);
    write(
        &vault,
        ".vulcan/config.toml",
        "[git]\nauto_commit = true\n\n[navigation]\non_change = \"reconcile\"\n",
    );
    vulcan(&vault)
        .args(["index", "scan", "--full"])
        .assert()
        .success();
    let report = json(
        &vulcan(&vault)
            .args(["--output", "json", "contact", "import-vcf"])
            .arg(&cards)
            .assert()
            .success(),
    );
    assert_eq!(report["summary"]["created"], 1, "{report}");
    assert_eq!(
        read(&vault, "Contacts/Contacts.md"),
        "# Contacts\n\n%% Begin Waypoint %%\n- [[Ada Lovelace]]\n- [[Grace Hopper]]\n\n%% End Waypoint %%\n"
    );
    let committed = last_commit_files(&vault);
    assert!(
        committed.contains(&"Contacts/Contacts.md".to_string())
            && committed.contains(&"Contacts/Grace Hopper.md".to_string()),
        "{committed:?}"
    );
    assert!(git(&vault, &["status", "--porcelain", "--", "Contacts"])
        .trim()
        .is_empty());
}

/// A vault holding something for every OBS capability: a folder note with a
/// waypoint, a typed relationship missing from frontmatter, a contact, a
/// `data:` image, a link to title, an archived and an unarchived link,
/// duplicate and orphaned attachments.
fn obs_vault(temp: &TempDir) -> std::path::PathBuf {
    let vault = temp.path().join("vault");
    write(
        &vault,
        ".vulcan/config.toml",
        "[[relationships.types]]\nkey = \"depends_on\"\n\n[contacts]\nfolder = \"Contacts\"\n\n\
         [language_check]\nendpoint = \"http://127.0.0.1:9\"\nretries = 0\n",
    );
    write(
        &vault,
        "Projects/Projects.md",
        "# Projects\n\n%% Waypoint %%\n",
    );
    write(
        &vault,
        "Projects/Alpha.md",
        "Needs [[Library|@depends_on]].\n",
    );
    write(&vault, "Library.md", "# Library\n");
    write(
        &vault,
        "Contacts/Ada.md",
        "---\nname: Ada\nuid: urn:uuid:ada\n---\n",
    );
    write(&vault, "Inline.md", format!("![x]({PNG_DATA_URL})\n"));
    write(
        &vault,
        "Links.md",
        "[](https://title.invalid/)\n\n[Spec](https://spec.invalid/) [(Archived on 2025-01-02)](https://web.archive.org/web/20250102030405/https://spec.invalid/)\n",
    );
    write(&vault, "Uses.md", "![[a.png]] and ![[b.png]]\n");
    write(&vault, "a.png", PNG);
    write(&vault, "b.png", PNG);
    write(&vault, "orphan.gif", b"GIF89a");
    write(temp.path(), "cards.vcf", CARD);
    // Each OBS importer's settings, from the plugins' fixture vaults.
    let fixtures =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/vaults/obsidian-plugins");
    for (fixture, plugin) in IMPORTED_PLUGINS {
        let settings = format!(".obsidian/plugins/{plugin}/data.json");
        write(
            &vault,
            &settings,
            fs::read(fixtures.join(fixture).join(&settings)).expect("settings"),
        );
    }
    vulcan(&vault)
        .args(["index", "scan", "--full"])
        .assert()
        .success();
    vault
}

/// The OBS settings importers: (fixture vault, plugin folder).
const IMPORTED_PLUGINS: [(&str, &str); 6] = [
    ("waypoint", "waypoint"),
    ("wikilink-types", "wikilink-types"),
    ("vcf-contacts", "vcf-contacts"),
    ("local-images-plus", "obsidian-local-images-plus"),
    ("languagetool", "languagetool"),
    ("mixed", "obsidian-auto-link-title"),
];

/// `config import` names for [`IMPORTED_PLUGINS`].
const IMPORTERS: [&str; 6] = [
    "waypoint",
    "wikilink-types",
    "vcf-contacts",
    "local-images-plus",
    "languagetool",
    "auto-link-title",
];

/// The bytes of every file outside `.vulcan/` and `.git/`.
fn snapshot(vault: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, files: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).expect("read dir") {
            let path = entry.expect("entry").path();
            let name = path
                .file_name()
                .expect("name")
                .to_string_lossy()
                .into_owned();
            if name == ".vulcan" || name == ".git" {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, files);
            } else {
                let relative = path.strip_prefix(root).expect("relative");
                files.insert(
                    relative.to_string_lossy().into_owned(),
                    fs::read(&path).expect("read"),
                );
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(vault, vault, &mut files);
    files
}

/// One JSON value, or the values of a streamed report, one per line.
fn parse_json(output: &[u8]) -> Value {
    let text = String::from_utf8_lossy(output);
    serde_json::from_str(&text).unwrap_or_else(|_| {
        Value::Array(
            text.lines()
                .map(|line| {
                    serde_json::from_str(line)
                        .unwrap_or_else(|error| panic!("not JSON ({error}): {line}"))
                })
                .collect(),
        )
    })
}

/// The read-only and dry-run forms of every new OBS command.
fn read_only_commands(cards: &str) -> Vec<Vec<String>> {
    let mut commands = vec![
        "doctor --group-by folder",
        "navigation plan",
        "navigation reconcile --dry-run",
        "graph relationships",
        "refactor relationships reconcile",
        "refactor relationships reconcile --direction alias-to-frontmatter --dry-run",
        "contact validate",
        "contact query",
        "contact export-vcf",
        "assets localize --dry-run",
        "assets duplicates",
        "assets dedupe --dry-run",
        "assets orphans",
        "assets orphans --trash --dry-run",
    ]
    .into_iter()
    .map(|command| {
        command
            .split(' ')
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    })
    .collect::<Vec<_>>();
    commands.push(vec![
        "contact".into(),
        "import-vcf".into(),
        cards.into(),
        "--dry-run".into(),
    ]);
    for importer in IMPORTERS {
        commands.push(vec![
            "config".into(),
            "import".into(),
            importer.into(),
            "--dry-run".into(),
        ]);
    }
    if cfg!(feature = "web") {
        commands.push(vec!["web".into(), "archive".into(), "--dry-run".into()]);
    }
    commands
}

/// Every new OBS command answers in human, Markdown, and JSON output with
/// no terminal and stdin closed, and none of these forms changes a file.
#[test]
fn obs_commands_answer_in_every_output_format_without_a_terminal() {
    let temp = TempDir::new().expect("temp dir");
    let vault = obs_vault(&temp);
    let before = snapshot(&vault);
    let cards = temp.path().join("cards.vcf");
    for command in read_only_commands(cards.to_str().expect("path")) {
        for format in ["human", "markdown", "json"] {
            let assert = vulcan(&vault)
                .args(["--output", format])
                .args(&command)
                .write_stdin("")
                .assert()
                .success();
            let output = assert.get_output();
            if format == "json" {
                parse_json(&output.stdout);
            } else {
                assert!(
                    !output.stdout.is_empty(),
                    "{command:?} printed nothing in {format}"
                );
            }
        }
    }
    assert_eq!(
        before,
        snapshot(&vault),
        "a read-only or dry-run form wrote"
    );
}

/// The JSON a command prints is the application report serialized as is,
/// the type the daemon's routes serve, so REST and CLI output stay one
/// format.
#[test]
fn obs_json_output_is_the_application_report() {
    use vulcan_app::assets::maintenance::{
        find_duplicate_assets, orphan_assets, AssetMaintenanceRequest,
    };
    use vulcan_app::contacts::{query_contacts, validate_contacts, ContactSelection};
    use vulcan_app::navigation::{plan_navigation, NavigationRequest};
    use vulcan_core::{load_vault_config, VaultPaths};

    let temp = TempDir::new().expect("temp dir");
    let vault = obs_vault(&temp);
    let paths = VaultPaths::new(&vault);
    let config = load_vault_config(&paths).config;
    let cli = |arguments: &[&str]| {
        parse_json(
            &vulcan(&vault)
                .args(["--output", "json"])
                .args(arguments)
                .assert()
                .success()
                .get_output()
                .stdout,
        )
    };
    let value = |report: serde_json::Result<Value>| report.expect("serializes");
    assert_eq!(
        cli(&["navigation", "plan"]),
        value(serde_json::to_value(
            plan_navigation(&paths, &NavigationRequest::default(), None).expect("plan")
        ))
    );
    assert_eq!(
        cli(&["contact", "query"]),
        value(serde_json::to_value(
            query_contacts(&paths, &config.contacts, &ContactSelection::default()).expect("query")
        ))
    );
    assert_eq!(
        cli(&["contact", "validate"]),
        value(serde_json::to_value(
            validate_contacts(&paths, &config.contacts, &ContactSelection::default())
                .expect("validate")
        ))
    );
    assert_eq!(
        cli(&["assets", "duplicates"]),
        value(serde_json::to_value(
            find_duplicate_assets(&paths, None).expect("duplicates")
        ))
    );
    assert_eq!(
        cli(&["assets", "orphans"]),
        value(serde_json::to_value(
            orphan_assets(&paths, &AssetMaintenanceRequest::default(), false, None)
                .expect("orphans")
        ))
    );
}

/// Every mutating OBS command refuses a profile that may not write what it
/// would change, writing nothing; `assets dedupe` keeps each duplicate it
/// may not touch and says why. Without `[git] auto_commit`, a write commits
/// nothing.
#[test]
fn obs_mutations_honor_permissions_and_commit_only_when_asked() {
    let temp = TempDir::new().expect("temp dir");
    let vault = obs_vault(&temp);
    init_git(&vault);
    commit_all(&vault);
    let cards = temp.path().join("cards.vcf");
    let mut mutations: Vec<Vec<&str>> = vec![
        vec!["navigation", "reconcile"],
        vec![
            "refactor",
            "relationships",
            "reconcile",
            "--direction",
            "alias-to-frontmatter",
        ],
        vec!["contact", "import-vcf", cards.to_str().expect("path")],
        vec!["assets", "localize"],
        vec!["assets", "orphans", "--trash"],
    ];
    if cfg!(feature = "web") {
        mutations.push(vec!["refactor", "link-titles"]);
    }
    let before = snapshot(&vault);
    let config = read(&vault, ".vulcan/config.toml");
    for importer in IMPORTERS {
        vulcan(&vault)
            .args(["--permissions", "readonly", "config", "import", importer])
            .assert()
            .failure();
        assert_eq!(read(&vault, ".vulcan/config.toml"), config, "{importer}");
    }
    for arguments in &mutations {
        let assert = vulcan(&vault)
            .args(["--permissions", "readonly"])
            .args(arguments)
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
        assert!(
            stderr.contains("permission denied"),
            "{arguments:?}: {stderr}"
        );
        assert_eq!(before, snapshot(&vault), "{arguments:?} wrote while denied");
    }
    let dedupe = json(
        &vulcan(&vault)
            .args([
                "--permissions",
                "readonly",
                "--output",
                "json",
                "assets",
                "dedupe",
            ])
            .assert()
            .success(),
    );
    assert!(
        dedupe["trashed"].as_array().expect("trashed").is_empty(),
        "{dedupe}"
    );
    assert!(
        dedupe["skipped"][0]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("permission denied")),
        "{dedupe}"
    );
    assert_eq!(before, snapshot(&vault));

    // Allowed, the offline mutations write, and nothing is committed.
    let head = git(&vault, &["rev-parse", "HEAD"]);
    for arguments in mutations
        .iter()
        .filter(|arguments| arguments[0] != "refactor" || arguments[1] != "link-titles")
    {
        vulcan(&vault).args(arguments).assert().success();
    }
    assert_ne!(before, snapshot(&vault));
    assert_eq!(git(&vault, &["rev-parse", "HEAD"]), head);
}

/// Without the `web` feature the network commands stay listed and explain
/// what they need instead of disappearing.
#[cfg(not(feature = "web"))]
#[test]
fn network_commands_name_the_missing_feature() {
    let temp = TempDir::new().expect("temp dir");
    let vault = obs_vault(&temp);
    for arguments in [
        vec!["web", "archive", "--dry-run"],
        vec!["lint", "language"],
        vec!["refactor", "link-titles", "--dry-run"],
    ] {
        let assert = vulcan(&vault).args(&arguments).assert().failure();
        let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
        assert!(stderr.contains("`web` feature"), "{arguments:?}: {stderr}");
    }
    // Local work needs no network: data images are still localized.
    vulcan(&vault)
        .args(["assets", "localize"])
        .assert()
        .success();
    assert!(!read(&vault, "Inline.md").contains("data:image"));
}
