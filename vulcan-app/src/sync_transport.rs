//! Optional device-key Git-over-SSH transport binding (Roadmap 12.21.1).
//!
//! A binding is device-local operational state that tells Vulcan's own Git
//! engine to authenticate with the installation's device key. It never changes
//! global Git/SSH configuration and, unless requested, not even the
//! repository's. See `docs/specs/device-transport-auth.md`.

use crate::device_identity::{DeviceIdentityStatus, DeviceIdentityStore};
use crate::sync_state::SyncStateStore;
use crate::AppError;
use serde::{Deserialize, Serialize};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use vulcan_core::VaultPaths;
use vulcan_sync::GitCliEngine;

const BINDING_FILE: &str = "git-transport.json";
const BINDING_VERSION: u32 = 1;
const MAX_BINDING_BYTES: u64 = 4 * 1024;
const ELIGIBLE_PROVIDER: &str = "file_v1";
/// The shell script behind a Vulcan-owned `core.sshCommand`. Git runs the value
/// through `sh` with the SSH arguments appended, so `$0` is the `vulcan`
/// executable and `"$@"` are those arguments. If the executable has gone
/// missing (an upgrade moved it, a build directory was removed), plain `ssh`
/// runs instead, so a stale value can never leave `git` worse off than before.
const WRAPPER_SCRIPT: &str = r#"[ -x "$0" ] && exec "$0" device ssh-command "$@" || exec ssh "$@""#;
const SSH_OPTIONS: [&str; 6] = [
    "-o",
    "IdentitiesOnly=yes",
    "-o",
    "IdentityAgent=none",
    "-o",
    "BatchMode=yes",
];

/// How long a shared SSH connection outlives its last Git process. A sync
/// cycle makes several remote trips; sharing one authenticated connection
/// saves a TCP and SSH handshake on each. Kept short so a replaced or revoked
/// key stops being used soon after.
const CONTROL_PERSIST_SECONDS: u32 = 60;
/// Hex digits of the key tag in a control socket name.
const KEY_TAG_LENGTH: usize = 8;
/// macOS limits socket paths to 104 bytes including the terminator, and
/// OpenSSH binds through a temporary name 17 bytes longer than the final one.
#[cfg(unix)]
const MAX_CONTROL_SOCKET_PATH: usize = 103 - 17;
/// Length of an expanded control socket name: `vulcan-`, the key tag, `-`, and
/// the 40-character connection hash OpenSSH substitutes for `%C`.
#[cfg(unix)]
const EXPANDED_CONTROL_SOCKET_NAME: usize = "vulcan-".len() + KEY_TAG_LENGTH + 1 + 40;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BindingRecord {
    version: u32,
    /// Device ID the user bound. A later key replacement must be re-bound.
    device_id: String,
    /// Whether `bind` wrote the repository-local `core.sshCommand`.
    git_config: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GitTransportState {
    NotBound,
    Usable,
    /// Bound, but the device key cannot currently authenticate. Sync fails
    /// closed; it never falls back to another credential.
    DeviceKeyUnavailable,
}

/// Whether `bind` also sets the repository-local `core.sshCommand`, so plain
/// `git` in the repository uses the device key too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GitConfigMode {
    /// Set it unless another tool already owns the setting; then leave that
    /// value alone and say so. The default.
    #[default]
    Auto,
    /// Set it, failing if a value Vulcan does not own is present.
    Require,
    /// Do not set it, and remove a Vulcan-owned value.
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GitConfigState {
    /// The binding does not manage `core.sshCommand`.
    NotManaged,
    /// No binding exists, yet the repository holds a Vulcan-owned value,
    /// left by a vault that moved or a binding removed by hand. Plain `git`
    /// still uses it. `sync transport bind` adopts it, `unbind` removes it.
    Orphaned,
    /// Managed and present with a working Vulcan-owned value.
    Managed,
    /// Managed but the value is absent.
    Missing,
    /// Managed but another tool replaced the value.
    Foreign,
    /// Managed, but the executable it names no longer exists, so plain `git`
    /// falls back to ordinary `ssh`. Re-run `sync transport bind` to repair.
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitTransportStatus {
    pub state: GitTransportState,
    pub bound_device_id: Option<String>,
    pub git_config: GitConfigState,
    pub diagnostic: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[allow(clippy::struct_excessive_bools)] // A report: one flag per distinct outcome.
pub struct GitTransportBindReport {
    pub dry_run: bool,
    pub device_id: String,
    pub git_config_written: bool,
    pub git_config_removed: bool,
    /// Why plain `git` was not configured, when it was not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_config_skipped: Option<String>,
    pub changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitTransportUnbindReport {
    pub dry_run: bool,
    pub was_bound: bool,
    pub git_config_removed: bool,
}

fn load_binding(
    paths: &VaultPaths,
    state: &SyncStateStore,
) -> Result<Option<BindingRecord>, AppError> {
    let Some(bytes) = state.read_vault_local(paths, BINDING_FILE, MAX_BINDING_BYTES)? else {
        return Ok(None);
    };
    let record: BindingRecord = serde_json::from_slice(&bytes)
        .map_err(|error| AppError::operation(format!("invalid git transport binding: {error}")))?;
    if record.version != BINDING_VERSION {
        return Err(AppError::operation(format!(
            "unsupported git transport binding version {}",
            record.version
        )));
    }
    Ok(Some(record))
}

/// Resolve the eligible device key path, or explain why it is unusable.
pub(crate) fn eligible_key(store: &DeviceIdentityStore) -> Result<(String, PathBuf), String> {
    let report = store.inspect();
    match report.status {
        DeviceIdentityStatus::Uninitialized => {
            return Err("device identity is uninitialized; run `vulcan device init`".to_owned())
        }
        DeviceIdentityStatus::Ready => {}
        DeviceIdentityStatus::Degraded | DeviceIdentityStatus::Invalid => {
            return Err(report
                .diagnostic
                .unwrap_or_else(|| "device identity is not usable".to_owned()))
        }
    }
    if report.key_provider.as_deref() != Some(ELIGIBLE_PROVIDER) || !report.private_key_available {
        return Err(format!(
            "device key provider must be `{ELIGIBLE_PROVIDER}` with an available private key"
        ));
    }
    let device_id = report
        .device_id
        .ok_or_else(|| "device identity has no device ID".to_owned())?;
    // Only file custody can serve as an OpenSSH `IdentityFile`; other
    // providers need their own reviewed transport path.
    let provider = crate::device_key::open_device_key(store).map_err(|error| error.to_string())?;
    let key = provider.identity_file().ok_or_else(|| {
        format!(
            "device key provider `{}` cannot be used as an SSH identity file",
            provider.kind().as_str()
        )
    })?;
    Ok((device_id, key))
}

/// Explains why the identity this process uses is not the bound one. When the
/// installation's own identity is the bound one, this process is reading a
/// different identity directory (a different `HOME` or `XDG_DATA_HOME`, as a
/// service environment can have), and re-binding would lock the installation
/// key out; only a genuinely replaced key should be re-bound.
fn binding_mismatch(
    store: &DeviceIdentityStore,
    current: &str,
    bound: &str,
    installation: Option<&DeviceIdentityStore>,
) -> String {
    let installation = installation.filter(|installation| {
        installation.directory() != store.directory()
            && installation
                .device_id()
                .ok()
                .flatten()
                .is_some_and(|id| id == bound)
    });
    match installation {
        Some(installation) => format!(
            "this process uses device {current} from {}, but the vault is bound to this installation's device {bound} in {}; check this process's HOME and XDG_DATA_HOME (for a daemon, its service environment) and do not re-bind, which would lock the installation key out",
            store.directory().display(),
            installation.directory().display()
        ),
        None => format!(
            "the device key changed since binding (bound to {bound}, this process uses {current} from {}); if the key was replaced on purpose, run `vulcan sync transport bind` again",
            store.directory().display()
        ),
    }
}

/// POSIX-quote one word for the shell command line Git runs.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn path_word(path: &Path) -> String {
    shell_quote(&path.to_string_lossy())
}

/// Exact `GIT_SSH_COMMAND` for Vulcan-spawned Git processes. Where a private
/// socket directory exists, these processes share one SSH connection.
fn ssh_command_for(key: &Path) -> String {
    let mut command = ssh_command_with("ssh", key);
    for option in connection_sharing_options(key, control_directory().as_deref()) {
        command.push(' ');
        command.push_str(&shell_word(&option));
    }
    command
}

/// As [`ssh_command_for`] with an explicit `ssh` program, which tests replace,
/// and without the connection sharing options.
fn ssh_command_with(program: &str, key: &Path) -> String {
    let program = if program == "ssh" {
        program.to_owned()
    } else {
        shell_quote(program)
    };
    let mut parts = vec![program, "-i".to_owned(), path_word(key)];
    parts.extend(SSH_OPTIONS.iter().map(|option| (*option).to_owned()));
    parts.join(" ")
}

/// A shell word for `value`, quoted only when it holds something the shell
/// would interpret.
fn shell_word(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"=%/._-".contains(&byte))
    {
        value.to_owned()
    } else {
        shell_quote(value)
    }
}

/// SSH options that decide whether a device-key `ssh` shares a connection.
///
/// They are always explicit. OpenSSH takes the first value it sees for an
/// option, and the command line comes before `~/.ssh/config`, so these
/// override any `ControlMaster`/`ControlPath` the user configured for the same
/// host. Without them, a device-key connection could become the master on the
/// user's own socket, and the user's later `git` or `ssh` to that host would
/// silently run with the device key's narrow access; or a device-key `ssh`
/// could ride an existing user connection and act with the user's access.
///
/// With a private `directory`, the connection is shared only with other
/// Vulcan processes using the same key: the socket name carries a tag of the
/// key path besides OpenSSH's `%C` connection hash, which covers only the
/// endpoints and user. Without one, sharing is turned off.
fn connection_sharing_options(key: &Path, directory: Option<&Path>) -> Vec<String> {
    match directory {
        Some(directory) => {
            let socket = format!("vulcan-{}-%C", key_tag(key));
            vec![
                "-o".to_owned(),
                "ControlMaster=auto".to_owned(),
                "-o".to_owned(),
                format!("ControlPath={}", directory.join(socket).to_string_lossy()),
                "-o".to_owned(),
                format!("ControlPersist={CONTROL_PERSIST_SECONDS}"),
            ]
        }
        None => isolated_connection_options(),
    }
}

/// Options that neither use nor create any shared connection.
fn isolated_connection_options() -> Vec<String> {
    ["-o", "ControlMaster=no", "-o", "ControlPath=none"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// Short hex tag naming the key in a control socket name, so connections made
/// with different keys never share a socket.
fn key_tag(key: &Path) -> String {
    let hash = blake3::hash(key.as_os_str().as_encoded_bytes());
    hash.to_hex()[..KEY_TAG_LENGTH].to_owned()
}

/// The first of `$XDG_RUNTIME_DIR` and `$TMPDIR` that can safely hold control
/// sockets. Without one, connections are simply not shared.
fn control_directory() -> Option<PathBuf> {
    ["XDG_RUNTIME_DIR", "TMPDIR"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .find(|directory| is_control_directory(directory))
}

/// A control socket grants use of an authenticated connection, so it must
/// live in a directory only this user can write. The path must also fit the
/// platform socket limit and avoid `%`, which OpenSSH would expand.
#[cfg(unix)]
fn is_control_directory(directory: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    let Some(text) = directory.to_str() else {
        return false;
    };
    if !directory.is_absolute()
        || text.contains('%')
        || text.len() + 1 + EXPANDED_CONTROL_SOCKET_NAME > MAX_CONTROL_SOCKET_PATH
    {
        return false;
    }
    std::fs::metadata(directory).is_ok_and(|metadata| {
        metadata.is_dir()
            && metadata.uid() == rustix::process::geteuid().as_raw()
            && metadata.mode() & 0o022 == 0
    })
}

/// Windows OpenSSH does not support connection sharing.
#[cfg(not(unix))]
fn is_control_directory(_directory: &Path) -> bool {
    false
}

/// Command that fails every SSH connection with a clear message.
fn failing_ssh_command(reason: &str) -> String {
    let script = format!(
        "echo {} >&2; exit 255",
        shell_quote(&format!(
            "vulcan: device-key Git transport unavailable: {reason}"
        ))
    );
    format!("sh -c {} --", shell_quote(&script))
}

/// The exact `GIT_SSH_COMMAND` that authenticates with the device key alone,
/// for operations that begin before any binding exists, such as a clone.
pub fn device_git_ssh_command(store: &DeviceIdentityStore) -> Result<String, AppError> {
    let (_, key) = eligible_key(store).map_err(AppError::operation)?;
    Ok(ssh_command_for(&key))
}

/// Argv for the `vulcan device ssh-command` wrapper: `ssh` with the device
/// key and the pinned options, followed by Git's own arguments. Plain `git`
/// shares Vulcan's own connection for the key, never the user's.
pub fn device_ssh_argv(store: &DeviceIdentityStore) -> Result<Vec<String>, AppError> {
    let (_, key) = eligible_key(store).map_err(AppError::operation)?;
    let mut argv = vec!["-i".to_owned(), key.to_string_lossy().into_owned()];
    argv.extend(SSH_OPTIONS.iter().map(|option| (*option).to_owned()));
    argv.extend(connection_sharing_options(
        &key,
        control_directory().as_deref(),
    ));
    Ok(argv)
}

/// Builds the sync engine for a vault, honoring its transport binding.
///
/// Never fails: a bound vault whose key is unavailable gets an engine whose
/// SSH transport fails closed, so local capture and recovery still run.
#[must_use]
pub fn git_engine(paths: &VaultPaths) -> GitCliEngine {
    apply_transport(GitCliEngine::default(), paths)
}

/// Layers the vault's transport binding from an explicit state store, so a sync
/// that was given a store derives its transport from that same store.
#[must_use]
pub fn apply_transport_with_state(
    engine: GitCliEngine,
    paths: &VaultPaths,
    state: &SyncStateStore,
) -> GitCliEngine {
    git_engine_with_store(engine, paths, state, Some(state.identity()))
}

/// Layers the vault's transport binding, if any, onto an existing engine.
#[must_use]
pub fn apply_transport(engine: GitCliEngine, paths: &VaultPaths) -> GitCliEngine {
    match SyncStateStore::user_default() {
        Ok(state) => git_engine_with_store(engine, paths, &state, Some(state.identity())),
        // Without a state directory no binding can exist.
        Err(_) => engine,
    }
}

fn git_engine_with_store(
    engine: GitCliEngine,
    paths: &VaultPaths,
    state: &SyncStateStore,
    store: Option<&DeviceIdentityStore>,
) -> GitCliEngine {
    match load_binding(paths, state) {
        Ok(None) => engine,
        Ok(Some(record)) => match store.map(|store| (store, eligible_key(store))) {
            Some((_, Ok((device_id, key)))) if device_id == record.device_id => {
                redact_key_path(engine.with_ssh_command(ssh_command_for(&key)), &key)
            }
            Some((store, Ok((device_id, _)))) => {
                engine.with_ssh_command(failing_ssh_command(&binding_mismatch(
                    store,
                    &device_id,
                    &record.device_id,
                    DeviceIdentityStore::user_default().ok().as_ref(),
                )))
            }
            Some((_, Err(reason))) => engine.with_ssh_command(failing_ssh_command(&reason)),
            None => engine.with_ssh_command(failing_ssh_command("no device identity directory")),
        },
        Err(error) => engine.with_ssh_command(failing_ssh_command(&error.to_string())),
    }
}

/// What a device-key probe found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", content = "detail", rename_all = "snake_case")]
pub enum ProbeOutcome {
    /// The remote accepted the device key.
    Accepted,
    /// The remote answered and refused the key (not authorized, repository not found).
    Denied(String),
    /// No answer: DNS, network, timeout, or a missing `git`/`ssh`.
    Unreachable(String),
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// Asks `target` (a remote name inside `repo_dir`, or a URL) whether it accepts
/// this installation's device key *alone*: one `git ls-remote` authenticated
/// with that key, batch mode, other credentials excluded. It sends no other
/// credential and cannot lock a repository out. Binding must follow only an
/// `Accepted` result, because binding a refused key breaks plain `git`.
pub fn probe_device_key(
    store: &DeviceIdentityStore,
    target: &str,
    repo_dir: Option<&Path>,
) -> Result<ProbeOutcome, AppError> {
    probe_device_key_with(store, "ssh", target, repo_dir, PROBE_TIMEOUT)
}

pub(crate) fn probe_device_key_with(
    store: &DeviceIdentityStore,
    ssh_program: &str,
    target: &str,
    repo_dir: Option<&Path>,
    timeout: Duration,
) -> Result<ProbeOutcome, AppError> {
    if target.is_empty() || target.starts_with('-') || target.contains(char::is_control) {
        return Err(AppError::operation("invalid remote for a device-key probe"));
    }
    let (_, key) = eligible_key(store).map_err(AppError::operation)?;
    let mut command = Command::new("git");
    if let Some(dir) = repo_dir {
        command.arg("-C").arg(dir);
    }
    command
        .args(["ls-remote", "--heads", "--", target, "HEAD"])
        .env_remove("GIT_SSH")
        .env(
            "GIT_SSH_COMMAND",
            format!(
                "{} {} -o ConnectTimeout=15",
                ssh_command_with(ssh_program, &key),
                isolated_connection_options().join(" ")
            ),
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| AppError::operation(format!("could not run git: {error}")))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait().map_err(AppError::operation)? {
            Some(status) => break status,
            None if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(ProbeOutcome::Unreachable("the probe timed out".to_owned()));
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    };
    if status.success() {
        return Ok(ProbeOutcome::Accepted);
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = std::io::Read::take(&mut pipe, 8192).read_to_string(&mut stderr);
    }
    Ok(classify_probe_failure(&stderr, &key))
}

/// How each way of reaching a vault's remote fared, for
/// `vulcan sync transport test`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitTransportTestReport {
    pub remote: String,
    pub status: GitTransportStatus,
    /// Vulcan's own Git operations, the daemon's included.
    pub vulcan: GitTransportProbe,
    /// `git` run by a person or an agent in the repository.
    pub plain_git: GitTransportProbe,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitTransportProbe {
    /// The SSH command this path uses, with the key path redacted; absent
    /// when it uses ssh as configured outside the repository.
    pub ssh_command: Option<String>,
    pub outcome: ProbeOutcome,
}

/// Reaches `remote` once the way Vulcan's engine does and once the way plain
/// `git` does, so a difference between them (an orphaned or foreign
/// `core.sshCommand`, a moved executable, an unauthorized key) shows up.
pub fn test_transport(
    paths: &VaultPaths,
    remote: &str,
) -> Result<GitTransportTestReport, AppError> {
    let state = SyncStateStore::user_default()?;
    test_transport_with_store(paths, &state, state.identity(), remote)
}

fn test_transport_with_store(
    paths: &VaultPaths,
    state: &SyncStateStore,
    store: &DeviceIdentityStore,
    remote: &str,
) -> Result<GitTransportTestReport, AppError> {
    if remote.is_empty() || remote.starts_with('-') || remote.contains(char::is_control) {
        return Err(AppError::operation("invalid remote name"));
    }
    let status = transport_status_with_store(paths, state, store)?;
    let key = eligible_key(store).ok().map(|(_, key)| key);
    let root = paths.vault_root();
    let redact = |command: String| match &key {
        Some(key) => command.replace(&*key.to_string_lossy(), "<device key>"),
        None => command,
    };
    let configured = read_core_ssh_command(root)?;
    let vulcan = match (load_binding(paths, state)?, &key) {
        (Some(_), Some(key)) if status.state == GitTransportState::Usable => {
            let command = ssh_command_for(key);
            GitTransportProbe {
                outcome: ls_remote(root, remote, Some(&command), Some(key)),
                ssh_command: Some(redact(command)),
            }
        }
        // A bound vault whose key is unusable fails closed without trying.
        (Some(_), _) => GitTransportProbe {
            ssh_command: None,
            outcome: ProbeOutcome::Denied(
                status
                    .diagnostic
                    .clone()
                    .unwrap_or_else(|| "the device key is unavailable".to_string()),
            ),
        },
        // Unbound, Vulcan runs Git exactly as a person would.
        (None, _) => GitTransportProbe {
            ssh_command: configured.clone().map(redact),
            outcome: ls_remote(root, remote, None, key.as_deref()),
        },
    };
    let plain_git = GitTransportProbe {
        ssh_command: configured.map(redact),
        outcome: ls_remote(root, remote, None, key.as_deref()),
    };
    Ok(GitTransportTestReport {
        remote: remote.to_string(),
        status,
        vulcan,
        plain_git,
    })
}

/// One bounded `git ls-remote` against `remote`, with `ssh_command`
/// overriding every configured one when given.
fn ls_remote(
    root: &Path,
    remote: &str,
    ssh_command: Option<&str>,
    key: Option<&Path>,
) -> ProbeOutcome {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args(["ls-remote", "--heads", "--", remote, "HEAD"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(ssh_command) = ssh_command {
        command
            .env_remove("GIT_SSH")
            .env("GIT_SSH_COMMAND", ssh_command);
    }
    let Ok(mut child) = command.spawn() else {
        return ProbeOutcome::Unreachable("could not run git".to_string());
    };
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < PROBE_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return ProbeOutcome::Unreachable("the probe timed out".to_owned());
            }
        }
    };
    if status.success() {
        return ProbeOutcome::Accepted;
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = std::io::Read::take(&mut pipe, 8192).read_to_string(&mut stderr);
    }
    match key {
        Some(key) => classify_probe_failure(&stderr, key),
        None => classify_probe_failure(&stderr, Path::new("/nonexistent/vulcan-device-key")),
    }
}

/// Keeps the device key's path, which ssh may name in an error, out of
/// every Git error and report the engine produces.
fn redact_key_path(engine: GitCliEngine, key: &Path) -> GitCliEngine {
    let mut engine = engine.with_stderr_redaction(&key.to_string_lossy(), "<device key>");
    if let Some(directory) = key.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        engine =
            engine.with_stderr_redaction(&directory.to_string_lossy(), "<device key directory>");
    }
    engine
}

/// A single-line, bounded message from Git/ssh output, never anything else.
/// ssh can name the key file it was given (`Load key "...": bad
/// permissions`); that path, and the identity directory holding it, are
/// replaced before the message can reach a report.
fn classify_probe_failure(stderr: &str, key: &Path) -> ProbeOutcome {
    let mut redacted = stderr.replace(&*key.to_string_lossy(), "<device key>");
    if let Some(directory) = key.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        redacted = redacted.replace(&*directory.to_string_lossy(), "<device key directory>");
    }
    let stderr = redacted.as_str();
    let lower = stderr.to_ascii_lowercase();
    let line = stderr
        .lines()
        .map(str::trim)
        .find(|line| {
            !line.is_empty() && !line.starts_with("fatal:") && !line.contains("Please make sure")
        })
        .or_else(|| stderr.lines().map(str::trim).find(|line| !line.is_empty()))
        .unwrap_or("the remote refused the connection");
    let message: String = line.chars().filter(|c| !c.is_control()).take(200).collect();
    let denied = [
        "permission denied",
        "not authorized",
        "authentication failed",
        "repository not found",
        "does not appear to be a git repository",
        "access denied",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if denied {
        ProbeOutcome::Denied(message)
    } else {
        ProbeOutcome::Unreachable(message)
    }
}

/// Read-only transport state; never initializes identity or touches a remote.
pub fn transport_status(paths: &VaultPaths) -> Result<GitTransportStatus, AppError> {
    let Ok(state) = SyncStateStore::user_default() else {
        return Ok(not_bound());
    };
    transport_status_with_store(paths, &state, state.identity())
}

fn not_bound() -> GitTransportStatus {
    GitTransportStatus {
        state: GitTransportState::NotBound,
        bound_device_id: None,
        git_config: GitConfigState::NotManaged,
        diagnostic: None,
    }
}

pub(crate) fn transport_status_with_store(
    paths: &VaultPaths,
    state: &SyncStateStore,
    store: &DeviceIdentityStore,
) -> Result<GitTransportStatus, AppError> {
    let Some(record) = load_binding(paths, state)? else {
        let mut status = not_bound();
        if read_core_ssh_command(paths.vault_root())?
            .as_deref()
            .is_some_and(is_owned)
        {
            status.git_config = GitConfigState::Orphaned;
            status.diagnostic = Some(
                "the repository's core.sshCommand is Vulcan's, but this device has no binding for the vault (it moved, or the binding was removed); run `vulcan sync transport bind` to adopt it or `vulcan sync transport unbind` to remove it".to_string(),
            );
        }
        return Ok(status);
    };
    let (transport, diagnostic) = match eligible_key(store) {
        Ok((device_id, _)) if device_id == record.device_id => (GitTransportState::Usable, None),
        Ok((device_id, _)) => (
            GitTransportState::DeviceKeyUnavailable,
            Some(binding_mismatch(
                store,
                &device_id,
                &record.device_id,
                DeviceIdentityStore::user_default().ok().as_ref(),
            )),
        ),
        Err(reason) => (GitTransportState::DeviceKeyUnavailable, Some(reason)),
    };
    let git_config = if record.git_config {
        match read_core_ssh_command(paths.vault_root())? {
            None => GitConfigState::Missing,
            Some(value) if is_owned(&value) => {
                if owned_executable(&value).is_some_and(|path| path.is_file()) {
                    GitConfigState::Managed
                } else {
                    GitConfigState::Stale
                }
            }
            Some(_) => GitConfigState::Foreign,
        }
    } else {
        GitConfigState::NotManaged
    };
    Ok(GitTransportStatus {
        state: transport,
        bound_device_id: Some(record.device_id),
        git_config,
        diagnostic,
    })
}

/// Binds the vault's Git transport to the device key.
pub fn bind_transport(
    paths: &VaultPaths,
    remote: &str,
    mode: GitConfigMode,
    dry_run: bool,
) -> Result<GitTransportBindReport, AppError> {
    let state = SyncStateStore::user_default()?;
    bind_transport_with_store(
        paths,
        &state,
        state.identity(),
        remote,
        mode,
        dry_run,
        &std::env::current_exe().map_err(AppError::operation)?,
    )
}

/// The `core.sshCommand` value naming `executable`.
fn wrapper_value(executable: &Path) -> String {
    format!("{}{}", wrapper_prefix(), path_word(executable))
}

fn wrapper_prefix() -> String {
    format!("sh -c {} ", shell_quote(WRAPPER_SCRIPT))
}

/// The executable a Vulcan-owned value names.
fn owned_executable(value: &str) -> Option<PathBuf> {
    let quoted = value.strip_prefix(wrapper_prefix().as_str())?;
    let inner = quoted.strip_prefix('\'')?.strip_suffix('\'')?;
    Some(PathBuf::from(inner.replace("'\\''", "'")))
}

pub(crate) fn bind_transport_with_store(
    paths: &VaultPaths,
    state: &SyncStateStore,
    store: &DeviceIdentityStore,
    remote: &str,
    mode: GitConfigMode,
    dry_run: bool,
    executable: &Path,
) -> Result<GitTransportBindReport, AppError> {
    let url = remote_url(paths.vault_root(), remote)?;
    bind_transport_for_url(paths, state, store, &url, mode, dry_run, executable)
}

/// As [`bind_transport_with_store`] for a caller that already knows the
/// remote's URL (the enrollment pipeline), so Git is not asked twice.
pub(crate) fn bind_transport_for_url(
    paths: &VaultPaths,
    state: &SyncStateStore,
    store: &DeviceIdentityStore,
    url: &str,
    mode: GitConfigMode,
    dry_run: bool,
    executable: &Path,
) -> Result<GitTransportBindReport, AppError> {
    let (device_id, _) = eligible_key(store).map_err(AppError::operation)?;
    if !is_ssh_url(url) {
        return Err(AppError::operation(
            "the remote is not an SSH remote; device-key transport needs ssh:// or scp-like URLs",
        ));
    }
    let existing = load_binding(paths, state)?;
    let current = read_core_ssh_command(paths.vault_root())?;
    let owned_current = current.as_deref().is_some_and(is_owned);
    let foreign_current = current.is_some() && !owned_current;
    let mut skipped = None;
    let manage = match mode {
        GitConfigMode::Skip => false,
        GitConfigMode::Require if foreign_current => {
            return Err(AppError::operation(
                "core.sshCommand already holds a value Vulcan does not own; refusing to overwrite it",
            ));
        }
        GitConfigMode::Auto if foreign_current => {
            skipped = Some(
                "core.sshCommand is already set by something else and was left alone, so plain `git` still uses its own SSH setup"
                    .to_owned(),
            );
            false
        }
        GitConfigMode::Require | GitConfigMode::Auto => true,
    };
    let wrapper = wrapper_value(executable);
    let desired = BindingRecord {
        version: BINDING_VERSION,
        device_id: device_id.clone(),
        git_config: manage,
    };
    let config_written = manage && current.as_deref() != Some(wrapper.as_str());
    let config_removed = !manage && owned_current;
    let changed = existing.as_ref() != Some(&desired) || config_written || config_removed;
    if !dry_run && changed {
        if config_written {
            run_git_config(
                paths.vault_root(),
                &["config", "--local", "core.sshCommand", &wrapper],
            )?;
        } else if config_removed {
            run_git_config(
                paths.vault_root(),
                &["config", "--local", "--unset", "core.sshCommand"],
            )?;
        }
        let bytes = serde_json::to_vec_pretty(&desired).map_err(AppError::operation)?;
        state.write_vault_local(paths, BINDING_FILE, &bytes)?;
    }
    Ok(GitTransportBindReport {
        dry_run,
        device_id,
        git_config_written: config_written,
        git_config_removed: config_removed,
        git_config_skipped: skipped,
        changed,
    })
}

/// Removes the binding and, only when Vulcan-owned, the repository config value.
pub fn unbind_transport(
    paths: &VaultPaths,
    dry_run: bool,
) -> Result<GitTransportUnbindReport, AppError> {
    unbind_transport_with_store(paths, &SyncStateStore::user_default()?, dry_run)
}

fn unbind_transport_with_store(
    paths: &VaultPaths,
    state: &SyncStateStore,
    dry_run: bool,
) -> Result<GitTransportUnbindReport, AppError> {
    let Some(record) = load_binding(paths, state)? else {
        // A Vulcan-owned value without a binding is an orphan; remove it.
        let orphaned = read_core_ssh_command(paths.vault_root())?
            .as_deref()
            .is_some_and(is_owned);
        if orphaned && !dry_run {
            run_git_config(
                paths.vault_root(),
                &["config", "--local", "--unset", "core.sshCommand"],
            )?;
        }
        return Ok(GitTransportUnbindReport {
            dry_run,
            was_bound: false,
            git_config_removed: orphaned,
        });
    };
    let owned_value = record.git_config
        && read_core_ssh_command(paths.vault_root())?
            .as_deref()
            .is_some_and(is_owned);
    if !dry_run {
        if owned_value {
            run_git_config(
                paths.vault_root(),
                &["config", "--local", "--unset", "core.sshCommand"],
            )?;
        }
        state.remove_vault_local(paths, BINDING_FILE)?;
    }
    Ok(GitTransportUnbindReport {
        dry_run,
        was_bound: true,
        git_config_removed: owned_value,
    })
}

fn is_owned(value: &str) -> bool {
    value.starts_with(wrapper_prefix().as_str())
}

pub(crate) fn is_ssh_url(url: &str) -> bool {
    if let Some(rest) = url
        .strip_prefix("ssh://")
        .or_else(|| url.strip_prefix("git+ssh://"))
    {
        return !rest.is_empty();
    }
    if url.contains("://") {
        return false;
    }
    // scp-like `[user@]host:path`; a lone letter before `:` is a Windows drive.
    match url.split_once(':') {
        Some((host, path)) => {
            let drive_letter = host.len() == 1 && host.chars().all(|c| c.is_ascii_alphabetic());
            !host.is_empty() && !path.is_empty() && !host.contains('/') && !drive_letter
        }
        None => false,
    }
}

/// Whether the clone at `root` has a remote named `remote`; an error when
/// Git could not list its remotes, which says nothing either way.
pub(crate) fn remote_exists(root: &Path, remote: &str) -> Result<bool, AppError> {
    let output = git_output(root, &["remote"])?;
    Ok(output.lines().any(|name| name.trim() == remote))
}

pub(crate) fn remote_url(root: &Path, remote: &str) -> Result<String, AppError> {
    let output = git_output(root, &["remote", "get-url", remote])?;
    Ok(output.trim().to_owned())
}

fn read_core_ssh_command(root: &Path) -> Result<Option<String>, AppError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["config", "--local", "--get", "core.sshCommand"])
        .output()
        .map_err(AppError::operation)?;
    match output.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&output.stdout)
                .trim_end()
                .to_owned(),
        )),
        Some(1) => Ok(None),
        _ => Err(AppError::operation("failed to read core.sshCommand")),
    }
}

fn git_output(root: &Path, args: &[&str]) -> Result<String, AppError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(AppError::operation)?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(AppError::operation(format!(
            "git {} failed: {}",
            args.first().copied().unwrap_or_default(),
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

fn run_git_config(root: &Path, args: &[&str]) -> Result<(), AppError> {
    git_output(root, args).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn classifies_ssh_remotes() {
        for url in [
            "ssh://git@forge.example/o/r.git",
            "git+ssh://forge.example/o/r.git",
            "git@forge.example:o/r.git",
            "forge.example:o/r.git",
        ] {
            assert!(is_ssh_url(url), "{url}");
        }
        for url in [
            "https://forge.example/o/r.git",
            "file:///srv/r.git",
            "/srv/r.git",
            "C:\\repos\\r.git",
            "C:/repos/r.git",
            "ssh://",
        ] {
            assert!(!is_ssh_url(url), "{url}");
        }
    }

    #[test]
    fn quoting_survives_spaces_and_single_quotes() {
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        let command = ssh_command_for(Path::new("/home/me/it's here/id"));
        assert!(command.starts_with("ssh -i '/home/me/it'\\''s here/id' -o IdentitiesOnly=yes"));
        assert!(command.contains("IdentityAgent=none"));
        assert!(command.contains("BatchMode=yes"));
        assert!(!command.contains("StrictHostKeyChecking"));
    }

    // The expected paths use `/`.
    #[cfg(unix)]
    #[test]
    fn shared_connections_use_a_vulcan_socket_tagged_with_the_key() {
        let key = Path::new("/home/me/id");
        let options = connection_sharing_options(key, Some(Path::new("/run/user/it's")));
        let tag = key_tag(key);
        assert_eq!(tag.len(), KEY_TAG_LENGTH);
        assert_eq!(
            options,
            [
                "-o".to_owned(),
                "ControlMaster=auto".to_owned(),
                "-o".to_owned(),
                format!("ControlPath=/run/user/it's/vulcan-{tag}-%C"),
                "-o".to_owned(),
                "ControlPersist=60".to_owned(),
            ]
        );
        let words: Vec<String> = options.iter().map(|option| shell_word(option)).collect();
        assert_eq!(
            words[3],
            format!("'ControlPath=/run/user/it'\\''s/vulcan-{tag}-%C'")
        );
        assert_eq!(shell_word("ControlMaster=auto"), "ControlMaster=auto");
        assert_ne!(
            key_tag(Path::new("/home/me/other")),
            tag,
            "different keys must never share a socket"
        );
    }

    #[test]
    fn without_a_private_directory_sharing_is_explicitly_off() {
        // Leaving the options out would let `~/.ssh/config` multiplexing apply.
        assert_eq!(
            connection_sharing_options(Path::new("/home/me/id"), None).join(" "),
            "-o ControlMaster=no -o ControlPath=none"
        );
    }

    /// The effective `controlmaster` and `controlpath` OpenSSH resolves for
    /// `options` against a user config that multiplexes every host, or `None`
    /// where no `ssh` is installed.
    #[cfg(unix)]
    fn resolved_multiplexing(options: &[String]) -> Option<(String, String)> {
        let directory = tempfile::tempdir().expect("temporary directory");
        let config = directory.path().join("config");
        fs::write(
            &config,
            "Host *\n  ControlMaster auto\n  ControlPath /home/me/.ssh/cm-%C\n  ControlPersist 600\n",
        )
        .expect("ssh config");
        let output = Command::new("ssh")
            .arg("-G")
            .arg("-F")
            .arg(&config)
            .args(options)
            .arg("git@forge.example")
            .output()
            .ok()?;
        assert!(output.status.success(), "ssh -G failed: {output:?}");
        let resolved = String::from_utf8_lossy(&output.stdout).into_owned();
        let value = |name: &str| {
            resolved
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
                .unwrap_or_default()
                .to_owned()
        };
        Some((value("controlmaster"), value("controlpath")))
    }

    #[cfg(unix)]
    #[test]
    fn device_key_connections_never_use_the_users_control_socket() {
        let key = Path::new("/home/me/id");
        let Some(shared) =
            resolved_multiplexing(&connection_sharing_options(key, Some(Path::new("/run/v"))))
        else {
            return;
        };
        assert_eq!(shared.0, "auto");
        assert!(
            shared
                .1
                .starts_with(&format!("/run/v/vulcan-{}-", key_tag(key))),
            "{shared:?}"
        );

        let isolated = resolved_multiplexing(&connection_sharing_options(key, None))
            .expect("ssh ran once already");
        // `ssh -G` leaves out a `none` control path.
        assert_eq!(isolated.0, "false");
        assert_eq!(isolated.1, "");
    }

    #[cfg(unix)]
    #[test]
    fn control_sockets_need_a_short_private_directory() {
        use std::os::unix::fs::PermissionsExt as _;

        let temporary = tempfile::Builder::new()
            .prefix("vs")
            .tempdir_in("/tmp")
            .expect("temporary directory");
        let private = temporary.path().join("private");
        fs::create_dir(&private).expect("private directory");
        fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).expect("chmod");
        assert!(is_control_directory(&private));

        let shared = temporary.path().join("shared");
        fs::create_dir(&shared).expect("shared directory");
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).expect("chmod");
        assert!(
            !is_control_directory(&shared),
            "a directory others can write must never hold control sockets"
        );

        let token = temporary.path().join("a%b");
        fs::create_dir(&token).expect("token directory");
        assert!(!is_control_directory(&token), "OpenSSH would expand `%`");

        let long = temporary.path().join("x".repeat(40));
        fs::create_dir(&long).expect("long directory");
        assert!(
            !is_control_directory(&long),
            "the expanded socket path must fit the platform limit"
        );

        assert!(!is_control_directory(Path::new("relative")));
        assert!(!is_control_directory(&temporary.path().join("missing")));
    }

    #[test]
    fn failing_command_exits_nonzero_with_reason() {
        let command = failing_ssh_command("locked 'store'");
        let output = Command::new("sh")
            .arg("-c")
            .arg(format!("{command} host git-upload-pack repo"))
            .output()
            .expect("sh");
        assert_eq!(output.status.code(), Some(255));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("device-key Git transport unavailable: locked 'store'"));
    }

    #[test]
    fn ownership_marker_matches_only_the_wrapper() {
        assert!(is_owned(&wrapper_value(Path::new("/usr/bin/vulcan"))));
        assert!(!is_owned("ssh -i ~/.ssh/other"));
        assert!(
            !is_owned("'/usr/bin/vulcan' device ssh-command"),
            "the old suffix form is not ours"
        );
    }

    #[test]
    fn the_wrapper_value_round_trips_its_executable_even_with_awkward_paths() {
        for path in [
            "/usr/bin/vulcan",
            "/opt/my tools/vulcan",
            "/home/me/it's here/vulcan",
        ] {
            let value = wrapper_value(Path::new(path));
            assert_eq!(
                owned_executable(&value),
                Some(PathBuf::from(path)),
                "{value}"
            );
        }
        assert_eq!(owned_executable("ssh -i /other"), None);
    }

    fn git(root: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?}");
    }

    struct Fixture {
        dir: tempfile::TempDir,
        paths: VaultPaths,
        store: DeviceIdentityStore,
        state: SyncStateStore,
        exe: PathBuf,
    }

    /// A fixture whose "vulcan" is a real executable script, so the written
    /// `core.sshCommand` can actually be run.
    fn fixture(remote: &str, init_identity: bool) -> Fixture {
        let dir = tempfile::tempdir().expect("tempdir");
        let vault = dir.path().join("vault");
        fs::create_dir_all(&vault).expect("vault");
        git(&vault, &["init", "-q"]);
        git(&vault, &["remote", "add", "origin", remote]);
        let store = DeviceIdentityStore::at(dir.path().join("identity"));
        if init_identity {
            store.initialize(false).expect("identity");
        }
        let exe = dir.path().join("my tools").join("vulcan");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, "#!/bin/sh\necho \"vulcan:$*\"\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        }
        Fixture {
            paths: VaultPaths::new(&vault),
            store,
            state: SyncStateStore::at(dir.path().join("state/sync/repositories")),
            exe,
            dir,
        }
    }

    fn bind(
        fx: &Fixture,
        mode: GitConfigMode,
        dry_run: bool,
    ) -> Result<GitTransportBindReport, AppError> {
        bind_transport_with_store(
            &fx.paths, &fx.state, &fx.store, "origin", mode, dry_run, &fx.exe,
        )
    }

    fn status(fx: &Fixture) -> GitTransportStatus {
        transport_status_with_store(&fx.paths, &fx.state, &fx.store).unwrap()
    }

    fn config_value(fx: &Fixture) -> Option<String> {
        read_core_ssh_command(fx.paths.vault_root()).unwrap()
    }

    #[test]
    fn bind_configures_plain_git_by_default() {
        let fx = fixture("git@forge.example:o/r.git", true);
        assert_eq!(status(&fx).state, GitTransportState::NotBound);

        let preview = bind(&fx, GitConfigMode::default(), true).unwrap();
        assert!(preview.dry_run && preview.changed && preview.git_config_written);
        assert_eq!(
            status(&fx).state,
            GitTransportState::NotBound,
            "a dry run binds nothing"
        );
        assert_eq!(config_value(&fx), None);

        let report = bind(&fx, GitConfigMode::default(), false).unwrap();
        assert!(report.git_config_written && report.git_config_skipped.is_none());
        let state = status(&fx);
        assert_eq!(
            (state.state, state.git_config),
            (GitTransportState::Usable, GitConfigState::Managed)
        );
        let value = config_value(&fx).unwrap();
        assert!(is_owned(&value));
        assert!(
            !value.contains("id_ed25519"),
            "the key path stays out of Git config"
        );
        assert!(
            !bind(&fx, GitConfigMode::default(), false).unwrap().changed,
            "idempotent"
        );

        let engine = git_engine_with_store(
            GitCliEngine::default(),
            &fx.paths,
            &fx.state,
            Some(&fx.store),
        );
        assert_ne!(engine, GitCliEngine::default());

        let removed = unbind_transport_with_store(&fx.paths, &fx.state, false).unwrap();
        assert!(removed.was_bound && removed.git_config_removed);
        assert_eq!(config_value(&fx), None);
        assert_eq!(status(&fx).state, GitTransportState::NotBound);
        assert_eq!(
            git_engine_with_store(
                GitCliEngine::default(),
                &fx.paths,
                &fx.state,
                Some(&fx.store)
            ),
            GitCliEngine::default()
        );
    }

    #[test]
    fn opting_out_binds_without_touching_git_config_and_removes_an_owned_value() {
        let fx = fixture("git@forge.example:o/r.git", true);
        let report = bind(&fx, GitConfigMode::Skip, false).unwrap();
        assert!(!report.git_config_written && !report.git_config_removed);
        let state = status(&fx);
        assert_eq!(
            (state.state, state.git_config),
            (GitTransportState::Usable, GitConfigState::NotManaged)
        );
        assert_eq!(config_value(&fx), None);

        // Opting out later removes only what Vulcan wrote.
        bind(&fx, GitConfigMode::Auto, false).unwrap();
        assert!(config_value(&fx).is_some());
        let report = bind(&fx, GitConfigMode::Skip, false).unwrap();
        assert!(report.git_config_removed && report.changed);
        assert_eq!(config_value(&fx), None);
        assert_eq!(
            status(&fx).state,
            GitTransportState::Usable,
            "the binding itself stays"
        );
    }

    #[test]
    fn a_foreign_core_ssh_command_is_left_alone_and_never_blocks_the_bind() {
        let fx = fixture("git@forge.example:o/r.git", true);
        git(
            fx.paths.vault_root(),
            &["config", "core.sshCommand", "ssh -i /mine"],
        );

        let report = bind(&fx, GitConfigMode::Auto, false).unwrap();
        assert!(!report.git_config_written);
        assert!(report
            .git_config_skipped
            .as_deref()
            .unwrap()
            .contains("left alone"));
        let state = status(&fx);
        assert_eq!(
            (state.state, state.git_config),
            (GitTransportState::Usable, GitConfigState::NotManaged)
        );
        assert_eq!(config_value(&fx).as_deref(), Some("ssh -i /mine"));

        // Skip never removes a value it does not own either.
        bind(&fx, GitConfigMode::Skip, false).unwrap();
        assert_eq!(config_value(&fx).as_deref(), Some("ssh -i /mine"));
        unbind_transport_with_store(&fx.paths, &fx.state, false).unwrap();
        assert_eq!(config_value(&fx).as_deref(), Some("ssh -i /mine"));
    }

    #[test]
    fn requiring_the_git_config_fails_on_a_foreign_value_and_changes_nothing() {
        let fx = fixture("git@forge.example:o/r.git", true);
        git(
            fx.paths.vault_root(),
            &["config", "core.sshCommand", "ssh -i /mine"],
        );
        let error = bind(&fx, GitConfigMode::Require, false).unwrap_err();
        assert!(error.to_string().contains("does not own"));
        assert_eq!(status(&fx).state, GitTransportState::NotBound);
        assert_eq!(config_value(&fx).as_deref(), Some("ssh -i /mine"));
    }

    #[test]
    fn a_value_naming_a_missing_executable_is_stale_and_rebinding_repairs_it() {
        let fx = fixture("git@forge.example:o/r.git", true);
        bind(&fx, GitConfigMode::Auto, false).unwrap();
        assert_eq!(status(&fx).git_config, GitConfigState::Managed);

        fs::remove_file(&fx.exe).unwrap();
        assert_eq!(status(&fx).git_config, GitConfigState::Stale);

        // A new executable (an upgrade, a different install path) is adopted by re-binding.
        let moved = fx.dir.path().join("elsewhere").join("vulcan");
        fs::create_dir_all(moved.parent().unwrap()).unwrap();
        fs::write(&moved, "#!/bin/sh\n").unwrap();
        let report = bind_transport_with_store(
            &fx.paths,
            &fx.state,
            &fx.store,
            "origin",
            GitConfigMode::Auto,
            false,
            &moved,
        )
        .unwrap();
        assert!(report.git_config_written);
        assert_eq!(owned_executable(&config_value(&fx).unwrap()), Some(moved));
        assert_eq!(status(&fx).git_config, GitConfigState::Managed);
    }

    #[test]
    fn a_vulcan_value_without_a_binding_is_orphaned_and_unbind_removes_it() {
        let fx = fixture("git@forge.example:o/r.git", true);
        bind(&fx, GitConfigMode::Auto, false).unwrap();
        // The binding is gone (the vault moved), the repository value stays.
        fx.state
            .remove_vault_local(&fx.paths, BINDING_FILE)
            .unwrap();
        let orphaned = status(&fx);
        assert_eq!(orphaned.state, GitTransportState::NotBound);
        assert_eq!(orphaned.git_config, GitConfigState::Orphaned);
        assert!(orphaned.diagnostic.unwrap().contains("unbind"));

        let preview = unbind_transport_with_store(&fx.paths, &fx.state, true).unwrap();
        assert!(preview.git_config_removed);
        assert!(config_value(&fx).is_some());
        let report = unbind_transport_with_store(&fx.paths, &fx.state, false).unwrap();
        assert!(!report.was_bound);
        assert!(report.git_config_removed);
        assert!(config_value(&fx).is_none());
        assert_eq!(status(&fx).git_config, GitConfigState::NotManaged);
    }

    /// Runs the stored value the way Git does: through `sh` with the SSH
    /// arguments appended.
    #[cfg(unix)]
    fn run_like_git(value: &str, path: &str) -> (String, String) {
        let output = Command::new("sh")
            .arg("-c")
            .arg(format!("{value} \"$@\""))
            .arg("sh")
            .args(["git@forge.example", "git-upload-pack 'o/r'"])
            .env("PATH", path)
            .output()
            .expect("sh");
        (
            String::from_utf8_lossy(&output.stdout).trim().to_owned(),
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        )
    }

    #[cfg(unix)]
    #[test]
    fn the_stored_value_runs_vulcan_and_falls_back_to_ssh_when_it_is_gone() {
        let fx = fixture("git@forge.example:o/r.git", true);
        bind(&fx, GitConfigMode::Auto, false).unwrap();
        let value = config_value(&fx).unwrap();

        // A fake `ssh` earlier on PATH proves which program actually ran.
        let bin = fx.dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("ssh"), "#!/bin/sh\necho \"plain-ssh:$*\"\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(bin.join("ssh"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = format!("{}:/usr/bin:/bin", bin.display());

        // The executable exists (and has a space in its path): vulcan runs with
        // `device ssh-command` followed by Git's SSH arguments.
        let (stdout, _) = run_like_git(&value, &path);
        assert_eq!(
            stdout,
            "vulcan:device ssh-command git@forge.example git-upload-pack 'o/r'"
        );

        // The executable is gone: plain `ssh` runs with the same arguments, so
        // a stale value never leaves `git` worse off than before.
        fs::remove_file(&fx.exe).unwrap();
        let (stdout, _) = run_like_git(&value, &path);
        assert_eq!(stdout, "plain-ssh:git@forge.example git-upload-pack 'o/r'");
    }

    #[test]
    fn bind_rejects_non_ssh_remotes_and_uninitialized_identity() {
        let https = fixture("https://forge.example/o/r.git", true);
        assert!(bind(&https, GitConfigMode::Auto, false)
            .unwrap_err()
            .to_string()
            .contains("not an SSH remote"));
        assert_eq!(config_value(&https), None);

        let bare = fixture("git@forge.example:o/r.git", false);
        let error = bind(&bare, GitConfigMode::Auto, false).unwrap_err();
        assert!(error.to_string().contains("vulcan device init"));
        assert!(
            bare.store.inspect().device_id.is_none(),
            "bind must not initialize identity"
        );
        assert_eq!(
            config_value(&bare),
            None,
            "a failed bind writes no Git config"
        );
    }

    /// Only an unattended-capable key provider (`file_v1`) may back the
    /// transport: an identity naming another provider is refused for
    /// binding, for the device `ssh` command, and for probing, and no other
    /// key or provider is substituted.
    #[test]
    fn an_unsupported_key_provider_is_refused_everywhere() {
        let fx = fixture("git@forge.example:o/r.git", true);
        let manifest = fx.dir.path().join("identity").join("identity.json");
        let text = fs::read_to_string(&manifest).expect("identity manifest");
        assert!(text.contains("\"file_v1\""), "{text}");
        fs::write(&manifest, text.replace("\"file_v1\"", "\"hardware_v1\"")).unwrap();

        // The identity manifest itself refuses a provider this version does
        // not implement; `eligible_key`'s `file_v1` check stands behind it.
        let error = bind(&fx, GitConfigMode::Auto, false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("malformed or unsafe"), "{error}");
        assert_eq!(
            config_value(&fx),
            None,
            "a refused bind writes no Git config"
        );
        assert!(device_git_ssh_command(&fx.store).is_err());
        assert!(device_ssh_argv(&fx.store).is_err());
        assert!(probe_device_key(&fx.store, "git@forge.example:o/r.git", None).is_err());
    }

    #[test]
    fn a_mismatched_identity_says_whether_to_re_bind() {
        let dir = tempfile::tempdir().expect("tempdir");
        let installation = DeviceIdentityStore::at(dir.path().join("installation"));
        let bound = installation
            .ensure_device_id()
            .expect("installation identity");
        let stray = DeviceIdentityStore::at(dir.path().join("stray"));
        let current = stray.ensure_device_id().expect("stray identity");

        // The installation key is the bound one: this process reads the wrong
        // directory, and re-binding would lock the installation out.
        let wrong_directory = binding_mismatch(&stray, &current, &bound, Some(&installation));
        assert!(wrong_directory.contains(&current));
        assert!(wrong_directory.contains(&bound));
        assert!(wrong_directory.contains("XDG_DATA_HOME"));
        assert!(wrong_directory.contains("do not re-bind"));

        // No identity on this installation is the bound one: the key really
        // changed, so re-binding is the remedy.
        let other = DeviceIdentityStore::at(dir.path().join("other"));
        let other_id = other.ensure_device_id().expect("other identity");
        for installation in [None, Some(&other), Some(&stray)] {
            let replaced = binding_mismatch(&stray, &current, &bound, installation);
            assert!(replaced.contains("changed since binding"), "{replaced}");
            assert!(replaced.contains("vulcan sync transport bind"));
            assert!(!replaced.contains("do not re-bind"));
        }
        assert_ne!(other_id, bound);
    }

    #[test]
    fn transport_status_names_both_identities_on_a_mismatch() {
        let fx = fixture("git@forge.example:o/r.git", true);
        bind(&fx, GitConfigMode::Auto, false).unwrap();
        let replacement = DeviceIdentityStore::at(fx.dir.path().join("replacement"));
        let current = replacement
            .ensure_device_id()
            .expect("replacement identity");
        let bound = fx.store.device_id().unwrap().expect("bound identity");

        let state = transport_status_with_store(&fx.paths, &fx.state, &replacement).unwrap();
        assert_eq!(state.state, GitTransportState::DeviceKeyUnavailable);
        let diagnostic = state.diagnostic.expect("diagnostic");
        assert!(diagnostic.contains(&current));
        assert!(diagnostic.contains(&bound));
    }

    #[test]
    fn bound_vault_fails_closed_when_the_device_key_is_unusable() {
        let fx = fixture("git@forge.example:o/r.git", true);
        bind(&fx, GitConfigMode::Auto, false).unwrap();
        fs::remove_file(fx.store.private_key_path().unwrap()).unwrap();

        let state = status(&fx);
        assert_eq!(state.state, GitTransportState::DeviceKeyUnavailable);
        assert!(state.diagnostic.is_some());
        // The engine still builds, with a transport that cannot authenticate
        // and cannot silently use another key.
        let engine = git_engine_with_store(
            GitCliEngine::default(),
            &fx.paths,
            &fx.state,
            Some(&fx.store),
        );
        assert_ne!(engine, GitCliEngine::default());
    }

    #[test]
    fn the_transport_test_compares_vulcan_with_plain_git() {
        let fx = fixture("git@forge.example:o/r.git", true);
        // Unbound, both reach a local remote the same way.
        let bare = fx.paths.vault_root().join("../remote.git");
        let init = Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(&bare)
            .status()
            .unwrap();
        assert!(init.success());
        let add = Command::new("git")
            .arg("-C")
            .arg(fx.paths.vault_root())
            .args(["remote", "add", "local"])
            .arg(&bare)
            .status()
            .unwrap();
        assert!(add.success());
        let report = test_transport_with_store(&fx.paths, &fx.state, &fx.store, "local").unwrap();
        assert_eq!(report.vulcan.outcome, ProbeOutcome::Accepted);
        assert_eq!(report.plain_git.outcome, ProbeOutcome::Accepted);
        assert!(report.vulcan.ssh_command.is_none());

        // Bound with the key gone, Vulcan fails closed without trying.
        bind(&fx, GitConfigMode::Auto, false).unwrap();
        fs::remove_file(fx.store.private_key_path().unwrap()).unwrap();
        let report = test_transport_with_store(&fx.paths, &fx.state, &fx.store, "local").unwrap();
        assert!(matches!(report.vulcan.outcome, ProbeOutcome::Denied(_)));
        assert!(test_transport_with_store(&fx.paths, &fx.state, &fx.store, "-x").is_err());
    }

    #[test]
    fn binding_state_never_lands_in_the_work_tree() {
        let fx = fixture("git@forge.example:o/r.git", true);
        bind(&fx, GitConfigMode::Auto, false).unwrap();
        // Plain Git vaults replicate everything in the work tree, so the
        // binding must live in device-local state, and `.vulcan/` must not
        // even be created for it. (core.sshCommand lives in `.git/config`,
        // which is never replicated.)
        assert!(!fx.paths.vault_root().join(".vulcan").exists());
        let entries = fs::read_dir(fx.paths.vault_root())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(entries, [std::ffi::OsString::from(".git")]);
        assert!(fx
            .state
            .vault_local_dir(&fx.paths)
            .join(BINDING_FILE)
            .is_file());
    }

    /// A fake `ssh` whose behaviour is chosen per test: it serves a local bare
    /// repository (accept), refuses, reports an unreachable host, or hangs. It
    /// logs its arguments so the exact options can be asserted.
    #[cfg(unix)]
    struct FakeSsh {
        dir: PathBuf,
        program: String,
    }

    #[cfg(unix)]
    impl FakeSsh {
        fn new(root: &Path) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = root.join("fake-ssh");
            fs::create_dir_all(&dir).unwrap();
            let program = dir.join("ssh");
            fs::write(
                &program,
                "#!/bin/sh\n\
                 echo \"$@\" > \"$(dirname \"$0\")/args.log\"\n\
                 for last; do :; done\n\
                 case \"$(cat \"$(dirname \"$0\")/mode\")\" in\n\
                   accept) exec sh -c \"$(printf '%s' \"$last\" | sed 's/^git-upload-pack/git upload-pack/')\" ;;\n\
                   deny) echo 'git@forge.example: Permission denied (publickey).' >&2; exit 255 ;;\n\
                   notfound) echo 'Forgejo: Public (Deploy) Key: 23:x is not authorized to read o/r.' >&2; exit 128 ;;\n\
                   hang) sleep 20 ;;\n\
                   *) echo 'ssh: Could not resolve hostname forge.example: Name or service not known' >&2; exit 255 ;;\n\
                 esac\n",
            )
            .unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            let fake = Self {
                program: program.to_string_lossy().into_owned(),
                dir,
            };
            fake.mode("accept");
            fake
        }

        fn mode(&self, mode: &str) {
            fs::write(self.dir.join("mode"), mode).unwrap();
        }

        fn logged_arguments(&self) -> String {
            fs::read_to_string(self.dir.join("args.log")).unwrap_or_default()
        }
    }

    /// A bare repository with one commit, reachable as `git@forge.example:<path>`.
    #[cfg(unix)]
    fn bare_remote(root: &Path) -> String {
        let bare = root.join("served.git");
        git(root, &["init", "-q", "--bare", bare.to_str().unwrap()]);
        let work = root.join("seed");
        fs::create_dir_all(&work).unwrap();
        git(&work, &["-c", "init.defaultBranch=main", "init", "-q"]);
        git(&work, &["config", "user.name", "T"]);
        git(&work, &["config", "user.email", "t@example.invalid"]);
        fs::write(work.join("a.md"), "x").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "seed"]);
        git(
            &work,
            &["push", "-q", bare.to_str().unwrap(), "HEAD:refs/heads/main"],
        );
        format!("git@forge.example:{}", bare.display())
    }

    #[cfg(unix)]
    #[test]
    fn the_probe_classifies_accepted_denied_and_unreachable() {
        let fx = fixture("git@forge.example:o/r.git", true);
        let ssh = FakeSsh::new(fx.dir.path());
        let url = bare_remote(fx.dir.path());
        let probe = |url: &str| {
            probe_device_key_with(&fx.store, &ssh.program, url, None, Duration::from_secs(10))
                .unwrap()
        };

        assert_eq!(probe(&url), ProbeOutcome::Accepted);
        let arguments = ssh.logged_arguments();
        assert!(
            arguments.contains("IdentitiesOnly=yes") && arguments.contains("IdentityAgent=none"),
            "{arguments}"
        );
        assert!(
            arguments.contains("BatchMode=yes") && arguments.contains("ConnectTimeout=15"),
            "{arguments}"
        );
        assert!(arguments.contains(
            &fx.store
                .private_key_path()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        ));

        ssh.mode("deny");
        assert!(
            matches!(probe(&url), ProbeOutcome::Denied(message) if message.contains("Permission denied"))
        );
        ssh.mode("notfound");
        assert!(
            matches!(probe(&url), ProbeOutcome::Denied(message) if message.contains("not authorized"))
        );
        ssh.mode("unreachable");
        assert!(
            matches!(probe(&url), ProbeOutcome::Unreachable(message) if message.contains("Could not resolve"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_probe_times_out_instead_of_hanging() {
        let fx = fixture("git@forge.example:o/r.git", true);
        let ssh = FakeSsh::new(fx.dir.path());
        ssh.mode("hang");
        let started = Instant::now();
        let outcome = probe_device_key_with(
            &fx.store,
            &ssh.program,
            "git@forge.example:o/r.git",
            None,
            Duration::from_millis(400),
        )
        .unwrap();
        assert!(
            matches!(outcome, ProbeOutcome::Unreachable(message) if message.contains("timed out"))
        );
        assert!(started.elapsed() < vulcan_test_support::patient(Duration::from_secs(5)));
    }

    #[cfg(unix)]
    #[test]
    fn the_probe_ignores_the_repositorys_own_ssh_configuration() {
        let fx = fixture("git@forge.example:o/r.git", true);
        let ssh = FakeSsh::new(fx.dir.path());
        let url = bare_remote(fx.dir.path());
        git(
            fx.paths.vault_root(),
            &["remote", "set-url", "origin", &url],
        );
        // A foreign core.sshCommand that would fail must not influence the probe.
        git(
            fx.paths.vault_root(),
            &["config", "core.sshCommand", "false"],
        );
        let outcome = probe_device_key_with(
            &fx.store,
            &ssh.program,
            "origin",
            Some(fx.paths.vault_root()),
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(outcome, ProbeOutcome::Accepted);
    }

    /// A throwaway OpenSSH server on loopback, authorizing whatever key is
    /// in its `authorized_keys`; killed on drop.
    #[cfg(target_os = "linux")]
    struct LoopbackSshd {
        child: std::process::Child,
        port: u16,
        authorized: PathBuf,
        known_hosts: PathBuf,
    }

    #[cfg(target_os = "linux")]
    impl LoopbackSshd {
        fn start(dir: &Path) -> Option<Self> {
            let sshd = Path::new("/usr/sbin/sshd");
            if !sshd.exists() {
                return None;
            }
            fs::create_dir_all(dir).unwrap();
            let host_key = dir.join("host_key");
            run(Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(&host_key));
            let port = std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let authorized = dir.join("authorized_keys");
            fs::write(&authorized, "").unwrap();
            let config = dir.join("sshd_config");
            fs::write(
                &config,
                format!(
                    "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nPidFile {}\nAuthorizedKeysFile {}\nStrictModes no\nUsePAM no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nPubkeyAuthentication yes\nLogLevel ERROR\n",
                    host_key.display(),
                    dir.join("sshd.pid").display(),
                    authorized.display()
                ),
            )
            .unwrap();
            let child = Command::new(sshd)
                .args(["-D", "-e", "-f"])
                .arg(&config)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(10));
            while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
                if Instant::now() > deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let public = fs::read_to_string(host_key.with_extension("pub")).unwrap();
            let known_hosts = dir.join("known_hosts");
            fs::write(&known_hosts, format!("[127.0.0.1]:{port} {public}")).unwrap();
            Some(Self {
                child,
                port,
                authorized,
                known_hosts,
            })
        }

        fn authorize(&self, public_key: &str) {
            fs::write(&self.authorized, format!("{}\n", public_key.trim())).unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for LoopbackSshd {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// Kills a helper process when dropped.
    #[cfg(target_os = "linux")]
    struct Kill(std::process::Child);

    #[cfg(target_os = "linux")]
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[cfg(target_os = "linux")]
    fn run(command: &mut Command) -> String {
        let output = command.output().expect("command runs");
        assert!(
            output.status.success(),
            "{command:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// The device-key `ssh` against a real server: an agent holding another
    /// key the server accepts, an ambient `GIT_SSH`, and the user's own
    /// identities change nothing. Only the device key gets in, so a device
    /// key's narrow access can never be swapped for the user's. (OpenSSH
    /// reads `~/.ssh/config` from the account's home, not `$HOME`, so this
    /// test cannot plant a hostile user config; the command-line options
    /// that override one are checked by the unit tests above.)
    #[cfg(target_os = "linux")]
    #[test]
    fn a_real_ssh_uses_only_the_device_key_despite_an_ambient_agent() {
        let fx = fixture("origin", true);
        let Some(server) = LoopbackSshd::start(&fx.dir.path().join("sshd")) else {
            eprintln!("skipping: no /usr/sbin/sshd to run");
            return;
        };
        let remote = bare_remote(fx.dir.path());
        let repository = remote.strip_prefix("git@forge.example:").unwrap();
        let user = run(Command::new("id").arg("-un")).trim().to_string();
        let url = format!("ssh://{user}@127.0.0.1:{}{repository}", server.port);

        // A hostile agent holds a key of its own.
        let agent_dir = fx.dir.path().join("agent");
        fs::create_dir_all(&agent_dir).unwrap();
        let socket = agent_dir.join("socket");
        let hostile = agent_dir.join("hostile");
        run(Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&hostile));
        let agent = Command::new("ssh-agent")
            .arg("-D")
            .arg("-a")
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("ssh-agent");
        let _agent = Kill(agent);
        let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(10));
        while !socket.exists() {
            assert!(Instant::now() < deadline, "ssh-agent never listened");
            std::thread::sleep(Duration::from_millis(20));
        }
        run(Command::new("ssh-add")
            .arg(&hostile)
            .env("SSH_AUTH_SOCK", &socket));

        // The device command as Vulcan binds it, pinned to this server's host
        // key so nothing reads or writes the user's known_hosts.
        let command = format!(
            "{} -o UserKnownHostsFile={} -o GlobalKnownHostsFile=/dev/null -o StrictHostKeyChecking=yes",
            device_git_ssh_command(&fx.store).unwrap(),
            server.known_hosts.display()
        );
        let ls_remote = || {
            Command::new("git")
                .args(["ls-remote", "--heads", &url])
                .env("GIT_SSH_COMMAND", &command)
                .env("GIT_SSH", "/bin/false")
                .env("SSH_AUTH_SOCK", &socket)
                .env("GIT_TERMINAL_PROMPT", "0")
                .stdin(Stdio::null())
                .output()
                .unwrap()
        };

        // Only the agent's key is authorized: refused, so it was never used.
        server.authorize(&fs::read_to_string(hostile.with_extension("pub")).unwrap());
        let refused = ls_remote();
        assert!(!refused.status.success());
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains("Permission denied"),
            "{}",
            String::from_utf8_lossy(&refused.stderr)
        );

        // Only the device key is authorized: it gets in.
        server.authorize(&fx.store.public_key().unwrap());
        let listed = ls_remote();
        assert!(
            listed.status.success(),
            "{}",
            String::from_utf8_lossy(&listed.stderr)
        );
        assert!(String::from_utf8_lossy(&listed.stdout).contains("refs/heads/main"));
    }

    #[test]
    fn the_probe_refuses_bad_targets_and_needs_an_identity() {
        let fx = fixture("git@forge.example:o/r.git", true);
        for target in ["", "--upload-pack=evil", "a\nb"] {
            assert!(
                probe_device_key(&fx.store, target, None).is_err(),
                "{target:?}"
            );
        }
        let bare = fixture("git@forge.example:o/r.git", false);
        let error = probe_device_key(&bare.store, "git@forge.example:o/r.git", None).unwrap_err();
        assert!(error.to_string().contains("vulcan device init"), "{error}");
        assert!(
            bare.store.inspect().device_id.is_none(),
            "probing never initializes the identity"
        );
    }

    #[test]
    fn failure_text_is_classified_without_leaking_control_characters() {
        let key = Path::new("/home/user/.local/share/vulcan/device/id_ed25519");
        let denied = classify_probe_failure("\x1b[31mPermission denied (publickey).\nfatal: Could not read from remote repository.\n", key);
        assert!(
            matches!(&denied, ProbeOutcome::Denied(message) if message == "[31mPermission denied (publickey)."),
            "{denied:?}"
        );
        assert!(matches!(
            classify_probe_failure("ssh: connect to host x port 22: Connection refused", key),
            ProbeOutcome::Unreachable(_)
        ));
        assert!(matches!(
            classify_probe_failure("", key),
            ProbeOutcome::Unreachable(_)
        ));
        let long = classify_probe_failure(&"x".repeat(1000), key);
        assert!(matches!(long, ProbeOutcome::Unreachable(message) if message.len() == 200));
    }

    #[test]
    fn git_errors_from_a_bound_engine_never_name_the_device_key_file() {
        use vulcan_sync::{GitEngine, GitRefName, GitRemote};
        // A remote that is the key file itself makes Git print its path.
        let probe = fixture("origin", true);
        let (_, key) = eligible_key(&probe.store).expect("eligible key");
        let fx = fixture(&key.to_string_lossy(), false);
        let engine = redact_key_path(GitCliEngine::default(), &key);
        let repository = engine
            .discover_repository(fx.paths.vault_root())
            .expect("repository");
        let error = engine
            .list_remote_refs(
                &repository,
                &GitRemote::parse("origin").expect("remote"),
                &GitRefName::parse("refs/heads").expect("prefix"),
            )
            .expect_err("the key file is not a repository");
        let rendered = format!("{error} {error:?}");
        assert!(!rendered.contains(&*key.to_string_lossy()), "{rendered}");
        assert!(rendered.contains("<device key>"), "{rendered}");
    }

    #[test]
    fn failure_text_never_names_the_device_key_file() {
        let key = Path::new("/home/user/.local/share/vulcan/device/id_ed25519");
        for stderr in [
            "Load key \"/home/user/.local/share/vulcan/device/id_ed25519\": bad permissions\ngit@host: Permission denied (publickey).\n",
            "no such identity: /home/user/.local/share/vulcan/device/id_ed25519: No such file or directory\n",
            "Permissions 0644 for '/home/user/.local/share/vulcan/device/id_ed25519.pub' are too open.\n",
        ] {
            let (ProbeOutcome::Denied(message) | ProbeOutcome::Unreachable(message)) =
                classify_probe_failure(stderr, key)
            else {
                panic!("a failure outcome");
            };
            assert!(!message.contains("/home/user"), "{message}");
            assert!(!message.contains("id_ed25519"), "{message}");
            assert!(message.contains("<device key"), "{message}");
        }
    }
}
