//! OBS.10: commands of several OBS capabilities working together, in the
//! order `docs/specs/mutation-coordination.md` ("Operations spanning several
//! capabilities") fixes: writes and their scan, then generated navigation,
//! then the optional commit, then `on_refactor` hooks.

use assert_cmd::Command;
use serde_json::Value;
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
