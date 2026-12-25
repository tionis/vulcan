use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

pub const VULCAN_DIR_NAME: &str = ".vulcan";
pub const CACHE_DB_NAME: &str = "cache.db";
pub const CONFIG_FILE_NAME: &str = "config.toml";
pub const LOCAL_CONFIG_FILE_NAME: &str = "config.local.toml";
pub const GITIGNORE_FILE_NAME: &str = ".gitignore";
pub const REPORTS_DIR_NAME: &str = "reports";
pub const PIM_REPLICA_DIR_NAME: &str = "pim";
pub const TRUSTED_VAULTS_FILE_NAME: &str = "trusted_vaults.json";
/// Upper bound when reading the trusted-vault list; it holds a few paths.
pub const MAX_TRUSTED_VAULTS_FILE_BYTES: u64 = 4 * 1024 * 1024;
pub const DEFAULT_ATTACHMENT_FOLDER: &str = ".";
const DEFAULT_VULCAN_GITIGNORE: &str =
    "*\n!.gitignore\n!config.toml\nconfig.local.toml\n!reports/\nreports/*\n!reports/*.toml\n!templates/\n!templates/**\n!bindings/\n!bindings/**\n";

fn missing_vulcan_dir_error(paths: &VaultPaths) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::NotFound,
        format!(
            "missing {}. Run `vulcan init` in {} first",
            paths.vulcan_dir().display(),
            paths.vault_root().display()
        ),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelativePathOptions {
    pub expected_extension: Option<&'static str>,
    pub append_extension_if_missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelativePathError {
    path: String,
    expected_extension: Option<&'static str>,
}

impl RelativePathError {
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }
}

impl std::fmt::Display for RelativePathError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.expected_extension {
            Some(extension) => write!(
                formatter,
                "expected a relative .{extension} path without control characters or traversal: {}",
                self.path
            ),
            None => write!(
                formatter,
                "expected a relative path without control characters or traversal: {}",
                self.path
            ),
        }
    }
}

impl std::error::Error for RelativePathError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultPaths {
    vault_root: PathBuf,
    vulcan_dir: PathBuf,
    cache_db: PathBuf,
    config_file: PathBuf,
    local_config_file: PathBuf,
    reports_dir: PathBuf,
}

impl VaultPaths {
    #[must_use]
    pub fn new(vault_root: impl Into<PathBuf>) -> Self {
        let vault_root = vault_root.into();
        let vulcan_dir = vault_root.join(VULCAN_DIR_NAME);
        #[cfg(target_os = "android")]
        let cache_db = vulcan_user_state_dir()
            .and_then(|state| private_cache_db_path(&vault_root, &state).ok())
            .unwrap_or_else(|| vulcan_dir.join(CACHE_DB_NAME));
        #[cfg(not(target_os = "android"))]
        let cache_db = vulcan_dir.join(CACHE_DB_NAME);

        Self {
            cache_db,
            config_file: vulcan_dir.join(CONFIG_FILE_NAME),
            local_config_file: vulcan_dir.join(LOCAL_CONFIG_FILE_NAME),
            reports_dir: vulcan_dir.join(REPORTS_DIR_NAME),
            vulcan_dir,
            vault_root,
        }
    }

    #[must_use]
    pub fn vault_root(&self) -> &Path {
        &self.vault_root
    }

    #[must_use]
    pub fn vulcan_dir(&self) -> &Path {
        &self.vulcan_dir
    }

    #[must_use]
    pub fn cache_db(&self) -> &Path {
        &self.cache_db
    }

    /// Directory of the derived, device-local calendar and contact replicas: one
    /// SQLite file per reference source, beside `cache.db` (so in private state
    /// on Android) but separate from it, so rebuilding the cache never forces a
    /// network refetch. Never synced; deleting it is always safe.
    #[must_use]
    pub fn pim_replica_dir(&self) -> PathBuf {
        self.cache_db
            .parent()
            .unwrap_or(&self.vulcan_dir)
            .join(PIM_REPLICA_DIR_NAME)
    }

    /// Device-local authoritative workflow state. On Android this stays off
    /// the shared worktree so locks and directory synchronization remain usable.
    pub fn operational_state_dir(&self) -> Result<PathBuf, std::io::Error> {
        #[cfg(target_os = "android")]
        {
            let root = vulcan_user_state_dir().ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "cannot determine the private Vulcan state directory",
                )
            })?;
            return private_operational_state_dir(&self.vault_root, &root);
        }
        #[cfg(not(target_os = "android"))]
        {
            Ok(self.vulcan_dir.clone())
        }
    }

    #[must_use]
    pub fn config_file(&self) -> &Path {
        &self.config_file
    }

    #[must_use]
    pub fn local_config_file(&self) -> &Path {
        &self.local_config_file
    }

    #[must_use]
    pub fn reports_dir(&self) -> &Path {
        &self.reports_dir
    }

    #[must_use]
    pub fn gitignore_file(&self) -> PathBuf {
        self.vulcan_dir.join(GITIGNORE_FILE_NAME)
    }

    #[must_use]
    pub fn relative_to_vault(&self, path: &Path) -> Option<PathBuf> {
        path.strip_prefix(&self.vault_root)
            .ok()
            .map(Path::to_path_buf)
    }

    /// Like [`Self::relative_to_vault`], but also accepts a canonical path,
    /// such as one from `fs::canonicalize` or a backend that watches the
    /// canonical root. A vault opened through a symlink (`/var` is
    /// `/private/var` on macOS) or without Windows' `\\?\` verbatim prefix
    /// otherwise appears not to contain its own files.
    #[must_use]
    pub fn resolve_relative_to_vault(&self, path: &Path) -> Option<PathBuf> {
        self.relative_to_vault(path).or_else(|| {
            let canonical = fs::canonicalize(&self.vault_root).ok()?;
            path.strip_prefix(canonical).ok().map(Path::to_path_buf)
        })
    }
}

#[cfg(any(test, target_os = "android"))]
pub(crate) fn device_local_vault_key(vault_root: &Path) -> Result<String, std::io::Error> {
    let canonical = fs::canonicalize(vault_root)?;
    Ok(blake3::hash(canonical.to_string_lossy().as_bytes()).to_hex()[..32].to_string())
}

#[cfg(any(test, target_os = "android"))]
pub(crate) fn private_cache_db_path(
    vault_root: &Path,
    state_root: &Path,
) -> Result<PathBuf, std::io::Error> {
    let key = device_local_vault_key(vault_root)?;
    Ok(state_root.join("caches").join(key).join(CACHE_DB_NAME))
}

#[cfg(any(test, target_os = "android"))]
fn private_operational_state_dir(
    vault_root: &Path,
    state_root: &Path,
) -> Result<PathBuf, std::io::Error> {
    Ok(state_root
        .join("vaults")
        .join(device_local_vault_key(vault_root)?))
}

/// Whether `path` names a Markdown note: an `.md` extension in any letter
/// case, as the scanner classifies notes.
#[must_use]
pub fn has_markdown_extension(path: impl AsRef<Path>) -> bool {
    path.as_ref()
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("md"))
}

#[must_use]
pub fn user_config_dir() -> Option<PathBuf> {
    user_config_dir_from_env(|name| std::env::var_os(name))
}

#[must_use]
pub fn vulcan_user_config_dir() -> Option<PathBuf> {
    user_config_dir().map(|path| path.join("vulcan"))
}

#[must_use]
pub fn user_data_dir() -> Option<PathBuf> {
    user_data_dir_from_env(|name| std::env::var_os(name))
}

#[must_use]
pub fn vulcan_user_data_dir() -> Option<PathBuf> {
    user_data_dir().map(|path| path.join("vulcan"))
}

#[must_use]
pub fn user_state_dir() -> Option<PathBuf> {
    user_state_dir_from_env(|name| std::env::var_os(name))
}

#[must_use]
pub fn vulcan_user_state_dir() -> Option<PathBuf> {
    user_state_dir().map(|path| path.join("vulcan"))
}

#[must_use]
pub fn trusted_vaults_file() -> Option<PathBuf> {
    vulcan_user_config_dir().map(|path| path.join(TRUSTED_VAULTS_FILE_NAME))
}

#[must_use]
pub fn is_trusted_vault(vault_root: &Path) -> bool {
    let Some(path) = trusted_vaults_file() else {
        return false;
    };
    crate::config::memo_consulted(&path);
    let Ok(canonical_root) = vault_root.canonicalize() else {
        return false;
    };
    let Ok(Some(bytes)) = crate::durable::read_bounded(&path, MAX_TRUSTED_VAULTS_FILE_BYTES) else {
        return false;
    };
    let Ok(content) = String::from_utf8(bytes) else {
        return false;
    };
    trusted_vaults_contain(&content, &canonical_root)
}

/// Whether the trusted-vaults JSON `content` lists `canonical_root`.
fn trusted_vaults_contain(content: &str, canonical_root: &Path) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(content) else {
        return false;
    };
    let Some(vaults) = value.get("vaults").and_then(serde_json::Value::as_array) else {
        return false;
    };
    let entries = vaults
        .iter()
        .filter_map(serde_json::Value::as_str)
        .map(Path::new);
    // `vulcan trust add` stores canonical paths, so an exact match settles it
    // without touching the filesystem. Only a hand-edited entry naming the same
    // final component is canonicalized, which keeps the check cheap however
    // many vaults are trusted.
    entries.clone().any(|entry| entry == canonical_root)
        || entries
            .filter(|entry| entry.file_name() == canonical_root.file_name())
            .filter_map(|entry| entry.canonicalize().ok())
            .any(|entry| entry == canonical_root)
}

fn user_config_dir_from_env(mut env: impl FnMut(&str) -> Option<OsString>) -> Option<PathBuf> {
    if let Some(path) = env_path(&mut env, "XDG_CONFIG_HOME") {
        return Some(path);
    }

    #[cfg(windows)]
    {
        if let Some(path) = env_path(&mut env, "APPDATA") {
            return Some(path);
        }
        if let Some(path) = env_path(&mut env, "LOCALAPPDATA") {
            return Some(path);
        }
    }

    if let Some(home) = env_path(&mut env, "HOME") {
        return Some(home.join(".config"));
    }

    #[cfg(windows)]
    {
        if let Some(home) = env_path(&mut env, "USERPROFILE") {
            return Some(home.join(".config"));
        }
        let drive = non_empty_os(env("HOMEDRIVE"));
        let path = non_empty_os(env("HOMEPATH"));
        if let (Some(mut drive), Some(path)) = (drive, path) {
            drive.push(path);
            return Some(PathBuf::from(drive).join(".config"));
        }
    }

    None
}

fn user_data_dir_from_env(mut env: impl FnMut(&str) -> Option<OsString>) -> Option<PathBuf> {
    if let Some(path) = env_path(&mut env, "XDG_DATA_HOME") {
        return Some(path);
    }

    #[cfg(windows)]
    {
        if let Some(path) = env_path(&mut env, "LOCALAPPDATA") {
            return Some(path);
        }
        if let Some(path) = env_path(&mut env, "APPDATA") {
            return Some(path);
        }
    }

    if let Some(home) = env_path(&mut env, "HOME") {
        return Some(home.join(".local/share"));
    }

    #[cfg(windows)]
    {
        if let Some(home) = env_path(&mut env, "USERPROFILE") {
            return Some(home.join("AppData/Local"));
        }
        let drive = non_empty_os(env("HOMEDRIVE"));
        let path = non_empty_os(env("HOMEPATH"));
        if let (Some(mut drive), Some(path)) = (drive, path) {
            drive.push(path);
            return Some(PathBuf::from(drive).join("AppData/Local"));
        }
    }

    None
}

fn user_state_dir_from_env(mut env: impl FnMut(&str) -> Option<OsString>) -> Option<PathBuf> {
    if let Some(path) = env_path(&mut env, "XDG_STATE_HOME") {
        return Some(path);
    }

    #[cfg(windows)]
    {
        if let Some(path) = env_path(&mut env, "LOCALAPPDATA") {
            return Some(path);
        }
        if let Some(path) = env_path(&mut env, "APPDATA") {
            return Some(path);
        }
    }

    if let Some(home) = env_path(&mut env, "HOME") {
        return Some(home.join(".local/state"));
    }

    #[cfg(windows)]
    {
        if let Some(home) = env_path(&mut env, "USERPROFILE") {
            return Some(home.join("AppData/Local"));
        }
        let drive = non_empty_os(env("HOMEDRIVE"));
        let path = non_empty_os(env("HOMEPATH"));
        if let (Some(mut drive), Some(path)) = (drive, path) {
            drive.push(path);
            return Some(PathBuf::from(drive).join("AppData/Local"));
        }
    }

    None
}

fn env_path(env: &mut impl FnMut(&str) -> Option<OsString>, name: &str) -> Option<PathBuf> {
    non_empty_os(env(name)).map(PathBuf::from)
}

fn non_empty_os(value: Option<OsString>) -> Option<OsString> {
    value.filter(|value| !value.is_empty())
}

pub fn initialize_vulcan_dir(paths: &VaultPaths) -> Result<(), std::io::Error> {
    match fs::create_dir(paths.vulcan_dir()) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    ensure_vulcan_dir(paths)
}

pub fn ensure_vulcan_dir(paths: &VaultPaths) -> Result<(), std::io::Error> {
    let metadata = match fs::symlink_metadata(paths.vulcan_dir()) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(missing_vulcan_dir_error(paths));
        }
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "expected {} to be a directory. Run `vulcan init` after fixing it",
                paths.vulcan_dir().display()
            ),
        ));
    }

    ensure_directory_no_symlink(paths.reports_dir())?;

    if !paths.gitignore_file().exists() {
        secure_create(
            paths.vault_root(),
            Path::new(".vulcan/.gitignore"),
            DEFAULT_VULCAN_GITIGNORE,
        )?;
    }

    Ok(())
}

fn ensure_directory_no_symlink(path: &Path) -> Result<(), std::io::Error> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = fs::symlink_metadata(path)?;
            if metadata.is_dir() && !metadata.file_type().is_symlink() {
                Ok(())
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("expected {} to be a non-symlink directory", path.display()),
                ))
            }
        }
        Err(error) => Err(error),
    }
}

pub fn normalize_relative_input_path(
    path: &str,
    options: RelativePathOptions,
) -> Result<String, RelativePathError> {
    if path.is_empty() || path.chars().any(char::is_control) {
        return Err(RelativePathError {
            path: path.to_string(),
            expected_extension: options.expected_extension,
        });
    }

    let mut parts = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::ParentDir | Component::Prefix(_) | Component::RootDir => {
                return Err(RelativePathError {
                    path: path.to_string(),
                    expected_extension: options.expected_extension,
                });
            }
        }
    }

    if parts.is_empty() {
        return Err(RelativePathError {
            path: path.to_string(),
            expected_extension: options.expected_extension,
        });
    }

    let mut normalized = parts.join("/");
    if let Some(expected_extension) = options.expected_extension {
        if options.append_extension_if_missing && Path::new(&normalized).extension().is_none() {
            normalized.push('.');
            normalized.push_str(expected_extension);
        }

        if !Path::new(&normalized)
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case(expected_extension))
        {
            return Err(RelativePathError {
                path: path.to_string(),
                expected_extension: options.expected_extension,
            });
        }
    }

    Ok(normalized)
}

pub fn secure_read_to_string(root: &Path, relative_path: &Path) -> Result<String, std::io::Error> {
    let mut file = secure_open(root, relative_path, SecureOpenMode::Read)?;
    let mut contents = String::new();
    file.read_to_string(&mut contents)?;
    Ok(contents)
}

pub fn secure_read(root: &Path, relative_path: &Path) -> Result<Vec<u8>, std::io::Error> {
    let mut file = secure_open(root, relative_path, SecureOpenMode::Read)?;
    let mut contents = Vec::new();
    file.read_to_end(&mut contents)?;
    Ok(contents)
}

/// Opens an existing path below `root` without following symlinks in
/// any component. Callers can inspect descriptor metadata and perform bounded
/// streaming reads without reopening the path.
pub fn secure_open_read(root: &Path, relative_path: &Path) -> Result<fs::File, std::io::Error> {
    secure_open(root, relative_path, SecureOpenMode::Read)
}

/// Open only a regular file without following symlinks. On Unix the initial
/// open is nonblocking so an untrusted FIFO cannot wait for a writer before
/// descriptor metadata rejects it. `O_NONBLOCK` has no effect on regular files.
pub fn secure_open_regular_read(
    root: &Path,
    relative_path: &Path,
) -> Result<fs::File, std::io::Error> {
    let file = secure_open(root, relative_path, SecureOpenMode::ReadRegular)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    Ok(file)
}

/// Remove an existing regular file below `root` without following symlinked
/// path components. Callers serialize cooperating writers and check the
/// expected content before calling this function.
#[cfg(unix)]
pub fn secure_remove(root: &Path, relative_path: &Path) -> Result<(), std::io::Error> {
    use std::ffi::{CString, OsStr};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;

    fn c_string(value: &OsStr) -> Result<CString, std::io::Error> {
        CString::new(value.as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL bytes")
        })
    }

    let components = validated_components(relative_path)?;
    let root = c_string(root.as_os_str())?;
    // SAFETY: the path is NUL-terminated and the descriptor is owned below.
    let root_fd = unsafe {
        libc::open(
            root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if root_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `open` returned this unique descriptor.
    let mut directory = unsafe { fs::File::from_raw_fd(root_fd) };
    for component in &components[..components.len() - 1] {
        let component = c_string(component)?;
        // SAFETY: the descriptor is an opened directory and the component has no separator.
        let next_fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                component.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if next_fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `openat` returned this unique descriptor.
        directory = unsafe { fs::File::from_raw_fd(next_fd) };
    }
    let target = c_string(components.last().expect("validated file name"))?;
    // SAFETY: descriptor-relative O_NOFOLLOW open rejects a symlinked target.
    let target_fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            target.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if target_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `openat` returned this unique descriptor.
    let target_file = unsafe { fs::File::from_raw_fd(target_fd) };
    if !target_file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "remove target is not a regular file",
        ));
    }
    // SAFETY: the target name is NUL-terminated and removal stays in the pinned parent.
    if unsafe { libc::unlinkat(directory.as_raw_fd(), target.as_ptr(), 0) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    directory.sync_all()
}

#[cfg(not(unix))]
pub fn secure_remove(root: &Path, relative_path: &Path) -> Result<(), std::io::Error> {
    let components = validated_components(relative_path)?;
    let root = root.canonicalize()?;
    let mut parent = root;
    for component in &components[..components.len() - 1] {
        parent.push(component);
        let metadata = fs::symlink_metadata(&parent)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "remove parent is not a plain directory",
            ));
        }
    }
    let target = parent.join(components.last().expect("validated file name"));
    let metadata = fs::symlink_metadata(&target)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "remove target is not a plain file",
        ));
    }
    fs::remove_file(target)
}

pub fn secure_write(
    root: &Path,
    relative_path: &Path,
    contents: impl AsRef<[u8]>,
) -> Result<(), std::io::Error> {
    secure_write_with_mode(
        root,
        relative_path,
        contents.as_ref(),
        SecureOpenMode::Write,
    )
}

/// Atomically replace an existing regular file below `root` without following
/// symlinks. The replacement is synced before publication; callers serialize
/// cooperating writers and perform their own stale-content check first.
pub fn secure_replace(
    root: &Path,
    relative_path: &Path,
    contents: impl AsRef<[u8]>,
) -> Result<(), std::io::Error> {
    secure_replace_with_hook(root, relative_path, contents.as_ref(), || Ok(()))
}

#[cfg(unix)]
fn secure_replace_with_hook<F>(
    root: &Path,
    relative_path: &Path,
    contents: &[u8],
    before_publish: F,
) -> Result<(), std::io::Error>
where
    F: FnOnce() -> Result<(), std::io::Error>,
{
    use std::ffi::{CString, OsStr};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    fn c_string(value: &OsStr) -> Result<CString, std::io::Error> {
        CString::new(value.as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL bytes")
        })
    }

    let components = validated_components(relative_path)?;
    let root = c_string(root.as_os_str())?;
    // SAFETY: the path is NUL-terminated and the returned descriptor is owned below.
    let root_fd = unsafe {
        libc::open(
            root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if root_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `open` returned this unique descriptor.
    let mut directory = unsafe { fs::File::from_raw_fd(root_fd) };
    for component in &components[..components.len() - 1] {
        let component = c_string(component)?;
        // SAFETY: the descriptor is an opened directory and the component has no separator.
        let next_fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                component.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if next_fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `openat` returned this unique descriptor.
        directory = unsafe { fs::File::from_raw_fd(next_fd) };
    }
    let target = c_string(components.last().expect("validated file name"))?;
    // SAFETY: descriptor-relative O_NOFOLLOW open rejects a symlinked target.
    let target_fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            target.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if target_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `openat` returned this unique descriptor.
    let target_file = unsafe { fs::File::from_raw_fd(target_fd) };
    let metadata = target_file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "replacement target is not a regular file",
        ));
    }
    let temporary_name = CString::new(format!(".vulcan-replace-{}", ulid::Ulid::new()))
        .expect("generated name has no NUL");
    // SAFETY: descriptor-relative exclusive open creates a new file in the pinned parent.
    let temporary_fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            temporary_name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            0o600,
        )
    };
    if temporary_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `openat` returned this unique descriptor.
    let mut temporary = unsafe { fs::File::from_raw_fd(temporary_fd) };
    let result = (|| {
        temporary.write_all(contents)?;
        temporary.set_permissions(fs::Permissions::from_mode(metadata.permissions().mode()))?;
        temporary.sync_all()?;
        before_publish()?;
        // SAFETY: both names are NUL-terminated and resolve under the same pinned directory.
        if unsafe {
            libc::renameat(
                directory.as_raw_fd(),
                temporary_name.as_ptr(),
                directory.as_raw_fd(),
                target.as_ptr(),
            )
        } < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        directory.sync_all()
    })();
    if result.is_err() {
        // SAFETY: cleanup is constrained to the generated name in the pinned parent.
        unsafe { libc::unlinkat(directory.as_raw_fd(), temporary_name.as_ptr(), 0) };
    }
    result
}

#[cfg(not(unix))]
fn secure_replace_with_hook<F>(
    root: &Path,
    relative_path: &Path,
    contents: &[u8],
    before_publish: F,
) -> Result<(), std::io::Error>
where
    F: FnOnce() -> Result<(), std::io::Error>,
{
    let components = validated_components(relative_path)?;
    let root = root.canonicalize()?;
    let mut parent = root;
    for component in &components[..components.len() - 1] {
        parent.push(component);
        let metadata = fs::symlink_metadata(&parent)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "replacement parent is not a plain directory",
            ));
        }
    }
    let target = parent.join(components.last().expect("validated file name"));
    let metadata = fs::symlink_metadata(&target)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "replacement target is not a plain file",
        ));
    }
    let mut temporary = tempfile::NamedTempFile::new_in(&parent)?;
    temporary.write_all(contents)?;
    temporary
        .as_file()
        .set_permissions(metadata.permissions())?;
    temporary.as_file().sync_all()?;
    before_publish()?;
    persist_retrying(temporary, &target)
}

/// Replacing a file another process has open (a reader, an editor, the
/// indexer) is briefly refused on Windows. Retry for a moment before failing,
/// since the caller (a live session, an auto-commit) would otherwise give up.
#[cfg(not(unix))]
fn persist_retrying(
    mut temporary: tempfile::NamedTempFile,
    target: &Path,
) -> Result<(), std::io::Error> {
    const RETRIES: u64 = 10;
    let mut attempt = 0;
    loop {
        match temporary.persist(target) {
            Ok(_) => return Ok(()),
            Err(error)
                if error.error.kind() == std::io::ErrorKind::PermissionDenied
                    && attempt < RETRIES =>
            {
                attempt += 1;
                temporary = error.file;
                std::thread::sleep(std::time::Duration::from_millis(10 * attempt));
            }
            Err(error) => return Err(error.error),
        }
    }
}

/// Atomically writes a regular file below `root` without following
/// symlinks: an existing file is replaced keeping its permissions, a missing
/// one is created from a synced staging file. A crash leaves either the old
/// or the new contents, never a truncated file. Callers that need lost-update
/// protection check the current contents first under their own lock.
pub fn secure_write_atomic(
    root: &Path,
    relative_path: &Path,
    contents: impl AsRef<[u8]>,
) -> Result<(), std::io::Error> {
    let contents = contents.as_ref();
    match secure_replace(root, relative_path, contents) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            secure_create_atomic(root, relative_path, contents)
        }
        result => result,
    }
}

/// [`secure_write_atomic`] for a file named by its full path, such as a
/// configuration file or a note outside any vault.
pub fn write_file_atomic(path: &Path, contents: impl AsRef<[u8]>) -> Result<(), std::io::Error> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} does not name a file", path.display()),
        ));
    };
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    secure_write_atomic(parent, Path::new(name), contents)
}

pub fn secure_create(
    root: &Path,
    relative_path: &Path,
    contents: impl AsRef<[u8]>,
) -> Result<(), std::io::Error> {
    secure_write_with_mode(
        root,
        relative_path,
        contents.as_ref(),
        SecureOpenMode::CreateNew,
    )
}

/// Stage and sync a complete new file before publishing it below `root`.
/// The target must not already exist, including as a symlink.
pub fn secure_create_atomic(
    root: &Path,
    relative_path: &Path,
    contents: impl AsRef<[u8]>,
) -> Result<(), std::io::Error> {
    secure_create_atomic_with_hook(root, relative_path, contents.as_ref(), || Ok(()))
}

#[cfg(unix)]
fn secure_create_atomic_with_hook<F>(
    root: &Path,
    relative_path: &Path,
    contents: &[u8],
    before_publish: F,
) -> Result<(), std::io::Error>
where
    F: FnOnce() -> Result<(), std::io::Error>,
{
    use std::ffi::{CString, OsStr};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;

    fn c_string(value: &OsStr) -> Result<CString, std::io::Error> {
        CString::new(value.as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL bytes")
        })
    }

    let components = validated_components(relative_path)?;
    let root = c_string(root.as_os_str())?;
    // SAFETY: the path is NUL-terminated and the returned descriptor is owned below.
    let root_fd = unsafe {
        libc::open(
            root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if root_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `open` returned this unique descriptor.
    let mut directory = unsafe { fs::File::from_raw_fd(root_fd) };
    for component in &components[..components.len() - 1] {
        let component = c_string(component)?;
        // SAFETY: the descriptor is a directory and the component has no separator.
        let mut next_fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                component.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if next_fd < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound {
            // SAFETY: mkdirat operates under the already-open no-follow parent.
            if unsafe { libc::mkdirat(directory.as_raw_fd(), component.as_ptr(), 0o755) } < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(error);
                }
            } else {
                directory.sync_all()?;
            }
            // SAFETY: re-open the created or concurrently present component without following it.
            next_fd = unsafe {
                libc::openat(
                    directory.as_raw_fd(),
                    component.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                )
            };
        }
        if next_fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `openat` returned this unique descriptor.
        directory = unsafe { fs::File::from_raw_fd(next_fd) };
    }
    let target = c_string(components.last().expect("validated file name"))?;
    let temporary_name = CString::new(format!(".vulcan-create-{}", ulid::Ulid::new()))
        .expect("generated name has no NUL");
    // SAFETY: exclusive descriptor-relative open creates a new temporary in the pinned parent.
    let temporary_fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            temporary_name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            0o644,
        )
    };
    if temporary_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `openat` returned this unique descriptor.
    let mut temporary = unsafe { fs::File::from_raw_fd(temporary_fd) };
    let result = (|| {
        temporary.write_all(contents)?;
        temporary.sync_all()?;
        before_publish()?;
        // SAFETY: both names are NUL-terminated under the same pinned directory.
        // Hard-link publication fails with EEXIST rather than replacing any target.
        if unsafe {
            libc::linkat(
                directory.as_raw_fd(),
                temporary_name.as_ptr(),
                directory.as_raw_fd(),
                target.as_ptr(),
                0,
            )
        } < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: remove only the generated staging name after the complete target is linked.
        if unsafe { libc::unlinkat(directory.as_raw_fd(), temporary_name.as_ptr(), 0) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        directory.sync_all()
    })();
    if result.is_err() {
        // SAFETY: cleanup is constrained to the generated name in the pinned parent.
        unsafe { libc::unlinkat(directory.as_raw_fd(), temporary_name.as_ptr(), 0) };
    }
    result
}

#[cfg(not(unix))]
fn secure_create_atomic_with_hook<F>(
    root: &Path,
    relative_path: &Path,
    contents: &[u8],
    before_publish: F,
) -> Result<(), std::io::Error>
where
    F: FnOnce() -> Result<(), std::io::Error>,
{
    let components = validated_components(relative_path)?;
    let root = root.canonicalize()?;
    let mut parent = root;
    for component in &components[..components.len() - 1] {
        parent.push(component);
        match fs::symlink_metadata(&parent) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "creation parent is not a plain directory",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&parent)?;
            }
            Err(error) => return Err(error),
        }
    }
    let target = parent.join(components.last().expect("validated file name"));
    let mut temporary = tempfile::NamedTempFile::new_in(&parent)?;
    temporary.write_all(contents)?;
    temporary.as_file().sync_all()?;
    before_publish()?;
    temporary
        .persist_noclobber(target)
        .map_err(|error| error.error)?;
    Ok(())
}

/// Open a new regular file below `root` without following symlinks in any path
/// component. Callers can stream large trusted-by-digest payloads into the
/// returned handle without buffering them in memory.
pub fn secure_create_file(root: &Path, relative_path: &Path) -> Result<fs::File, std::io::Error> {
    secure_open(root, relative_path, SecureOpenMode::CreateNew)
}

pub fn secure_set_permissions(
    root: &Path,
    relative_path: &Path,
    permissions: fs::Permissions,
) -> Result<(), std::io::Error> {
    secure_open(root, relative_path, SecureOpenMode::Read)?.set_permissions(permissions)
}

fn secure_write_with_mode(
    root: &Path,
    relative_path: &Path,
    contents: &[u8],
    mode: SecureOpenMode,
) -> Result<(), std::io::Error> {
    let mut file = secure_open(root, relative_path, mode)?;
    file.write_all(contents)
}

#[derive(Clone, Copy)]
enum SecureOpenMode {
    Read,
    ReadRegular,
    Write,
    CreateNew,
}

fn validated_components(relative_path: &Path) -> Result<Vec<OsString>, std::io::Error> {
    let mut components = Vec::new();
    for component in relative_path.components() {
        match component {
            Component::Normal(value) if !value.is_empty() => components.push(value.to_os_string()),
            Component::CurDir => {}
            Component::Normal(_)
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "expected a non-empty relative path without traversal: {}",
                        relative_path.display()
                    ),
                ));
            }
        }
    }
    if components.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "expected a non-empty relative path",
        ));
    }
    Ok(components)
}

#[cfg(unix)]
fn secure_open(
    root: &Path,
    relative_path: &Path,
    mode: SecureOpenMode,
) -> Result<fs::File, std::io::Error> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;

    fn c_string(value: &std::ffi::OsStr) -> Result<CString, std::io::Error> {
        CString::new(value.as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "paths containing NUL bytes are not supported",
            )
        })
    }

    let components = validated_components(relative_path)?;
    let root = c_string(root.as_os_str())?;
    // SAFETY: `root` is a valid NUL-terminated path and the returned descriptor is
    // immediately owned by `File`. O_NOFOLLOW rejects a symlinked security root.
    let root_fd = unsafe {
        libc::open(
            root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if root_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `root_fd` was returned by `open` and has not been transferred elsewhere.
    let mut directory = unsafe { fs::File::from_raw_fd(root_fd) };

    for component in &components[..components.len() - 1] {
        let component = c_string(component)?;
        // SAFETY: the directory descriptor and component C string are valid. No path
        // separators are present because components came from `Path::components`.
        let mut next_fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                component.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if next_fd < 0 && matches!(mode, SecureOpenMode::Write | SecureOpenMode::CreateNew) {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::NotFound {
                // SAFETY: arguments are valid and mkdirat operates relative to the
                // already-open, no-follow parent directory.
                let result =
                    unsafe { libc::mkdirat(directory.as_raw_fd(), component.as_ptr(), 0o755) };
                if result < 0 {
                    let mkdir_error = std::io::Error::last_os_error();
                    if mkdir_error.kind() != std::io::ErrorKind::AlreadyExists {
                        return Err(mkdir_error);
                    }
                }
                // SAFETY: same validated descriptor-relative open as above.
                next_fd = unsafe {
                    libc::openat(
                        directory.as_raw_fd(),
                        component.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                    )
                };
            }
        }
        if next_fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `next_fd` was returned by `openat` and is uniquely owned here.
        directory = unsafe { fs::File::from_raw_fd(next_fd) };
    }

    let file_name = c_string(components.last().expect("validated path has a file name"))?;
    let flags = match mode {
        SecureOpenMode::Read => libc::O_RDONLY,
        SecureOpenMode::ReadRegular => libc::O_RDONLY | libc::O_NONBLOCK,
        SecureOpenMode::Write => libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
        SecureOpenMode::CreateNew => libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
    } | libc::O_CLOEXEC
        | libc::O_NOFOLLOW;
    // SAFETY: the parent descriptor and file-name C string are valid. O_NOFOLLOW
    // prevents the final component from redirecting the operation through a symlink.
    let file_fd = unsafe { libc::openat(directory.as_raw_fd(), file_name.as_ptr(), flags, 0o644) };
    if file_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `file_fd` was returned by `openat` and is uniquely owned here.
    Ok(unsafe { fs::File::from_raw_fd(file_fd) })
}

#[cfg(not(unix))]
fn secure_open(
    root: &Path,
    relative_path: &Path,
    mode: SecureOpenMode,
) -> Result<fs::File, std::io::Error> {
    use std::fs::OpenOptions;

    let components = validated_components(relative_path)?;
    let root = root.canonicalize()?;
    let mut parent = root.clone();
    for component in &components[..components.len() - 1] {
        parent.push(component);
        match fs::symlink_metadata(&parent) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("refusing to follow symlink: {}", parent.display()),
                ));
            }
            Ok(metadata) if !metadata.is_dir() => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("expected directory: {}", parent.display()),
                ));
            }
            Ok(_) => {}
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && matches!(mode, SecureOpenMode::Write | SecureOpenMode::CreateNew) =>
            {
                fs::create_dir(&parent)?;
            }
            Err(error) => return Err(error),
        }
    }
    let target = parent.join(components.last().expect("validated path has a file name"));
    if fs::symlink_metadata(&target).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("refusing to follow symlink: {}", target.display()),
        ));
    }
    let mut options = OpenOptions::new();
    match mode {
        SecureOpenMode::Read | SecureOpenMode::ReadRegular => {
            options.read(true);
        }
        SecureOpenMode::Write => {
            options.write(true).create(true).truncate(true);
        }
        SecureOpenMode::CreateNew => {
            options.write(true).create_new(true);
        }
    }
    options.open(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::BTreeMap;

    #[cfg(not(target_os = "android"))]
    #[test]
    fn pim_replicas_live_beside_the_cache_and_are_ignored() {
        let paths = VaultPaths::new("/tmp/example-vault");
        assert_eq!(
            paths.pim_replica_dir(),
            Path::new("/tmp/example-vault/.vulcan/pim")
        );
        // `.vulcan/.gitignore` ignores everything not explicitly allowed.
        assert!(!DEFAULT_VULCAN_GITIGNORE.contains("!pim"));
    }

    #[test]
    fn regular_read_preserves_bytes_and_rejects_directories() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("note.md"), "body").unwrap();
        fs::create_dir(dir.path().join("folder")).unwrap();
        let mut file = secure_open_regular_read(dir.path(), Path::new("note.md")).unwrap();
        let mut content = String::new();
        file.read_to_string(&mut content).unwrap();
        assert_eq!(content, "body");
        assert!(secure_open_regular_read(dir.path(), Path::new("folder")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn regular_read_rejects_fifo_without_waiting_for_a_writer() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pipe");
        let c_path = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: the C string is NUL-terminated and names our temporary fixture.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let root = dir.path().to_path_buf();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = secure_open_regular_read(&root, Path::new("pipe"));
            let _ = sender.send(result.map(|_| ()));
        });
        assert!(receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("regular read must not block on a FIFO")
            .is_err());
    }
    use tempfile::TempDir;

    fn path_segment_strategy() -> impl Strategy<Value = String> {
        proptest::string::string_regex("[A-Za-z0-9_-]{1,8}")
            .expect("path segment regex should be valid")
    }

    #[test]
    fn derives_standard_vulcan_paths() {
        let paths = VaultPaths::new("/tmp/example-vault");

        assert_eq!(paths.vault_root(), Path::new("/tmp/example-vault"));
        assert_eq!(paths.vulcan_dir(), Path::new("/tmp/example-vault/.vulcan"));
        #[cfg(not(target_os = "android"))]
        assert_eq!(
            paths.operational_state_dir().expect("state directory"),
            Path::new("/tmp/example-vault/.vulcan")
        );
        #[cfg(not(target_os = "android"))]
        assert_eq!(
            paths.cache_db(),
            Path::new("/tmp/example-vault/.vulcan/cache.db")
        );
        assert_eq!(
            paths.config_file(),
            Path::new("/tmp/example-vault/.vulcan/config.toml")
        );
        assert_eq!(
            paths.local_config_file(),
            Path::new("/tmp/example-vault/.vulcan/config.local.toml")
        );
        assert_eq!(
            paths.reports_dir(),
            Path::new("/tmp/example-vault/.vulcan/reports")
        );
        assert_eq!(
            paths.gitignore_file(),
            PathBuf::from("/tmp/example-vault/.vulcan/.gitignore")
        );
    }

    #[test]
    fn private_cache_path_uses_canonical_vault_identity_outside_the_worktree() {
        let temporary = TempDir::new().expect("temporary directory");
        let vault = temporary.path().join("vault");
        fs::create_dir(&vault).expect("vault directory");
        fs::create_dir(vault.join("subdir")).expect("subdirectory");
        let state = temporary.path().join("device-state");
        let direct = private_cache_db_path(&vault, &state).expect("private cache path");
        let equivalent = private_cache_db_path(&vault.join("subdir/.."), &state)
            .expect("equivalent private cache path");
        assert_eq!(direct, equivalent);
        assert!(direct.starts_with(&state));
        assert!(!direct.starts_with(&vault));
        assert_eq!(direct.file_name().expect("cache filename"), CACHE_DB_NAME);
        assert!(!direct.exists(), "path calculation is read-only");
    }

    #[test]
    fn private_operational_state_uses_the_same_canonical_vault_identity() {
        let temporary = TempDir::new().expect("temporary directory");
        let vault = temporary.path().join("vault");
        fs::create_dir(&vault).expect("vault directory");
        let state = temporary.path().join("device-state");
        let operational = private_operational_state_dir(&vault, &state).expect("state path");
        let cache = private_cache_db_path(&vault, &state).expect("cache path");
        assert_eq!(
            operational.file_name(),
            cache.parent().and_then(Path::file_name)
        );
        assert!(operational.starts_with(&state));
        assert!(!operational.starts_with(&vault));
    }

    #[cfg(target_os = "android")]
    #[test]
    fn android_vault_paths_select_the_private_cache() {
        let temporary = TempDir::new().expect("temporary directory");
        let state = vulcan_user_state_dir().expect("Termux state directory");
        let paths = VaultPaths::new(temporary.path());
        assert_eq!(
            paths.cache_db(),
            private_cache_db_path(temporary.path(), &state)
                .expect("private cache path")
                .as_path()
        );
        assert_eq!(
            paths.operational_state_dir().expect("private state path"),
            private_operational_state_dir(temporary.path(), &state).expect("private state path")
        );
    }

    #[test]
    fn user_config_dir_prefers_xdg_config_home() {
        let mut env = BTreeMap::new();
        env.insert("XDG_CONFIG_HOME", OsString::from("/tmp/xdg"));
        env.insert("HOME", OsString::from("/tmp/home"));

        let config_dir = user_config_dir_from_env(|name| env.get(name).cloned());

        assert_eq!(config_dir, Some(PathBuf::from("/tmp/xdg")));
    }

    #[test]
    fn user_state_dir_prefers_xdg_and_falls_back_to_home() {
        let mut env = BTreeMap::new();
        env.insert("XDG_STATE_HOME", OsString::from("/tmp/xdg-state"));
        env.insert("HOME", OsString::from("/tmp/home"));
        assert_eq!(
            user_state_dir_from_env(|name| env.get(name).cloned()),
            Some(PathBuf::from("/tmp/xdg-state"))
        );

        env.remove("XDG_STATE_HOME");
        assert_eq!(
            user_state_dir_from_env(|name| env.get(name).cloned()),
            Some(PathBuf::from("/tmp/home/.local/state"))
        );
    }

    #[test]
    fn user_data_dir_prefers_xdg_and_falls_back_to_home() {
        let mut env = BTreeMap::new();
        env.insert("XDG_DATA_HOME", OsString::from("/tmp/xdg-data"));
        env.insert("HOME", OsString::from("/tmp/home"));
        assert_eq!(
            user_data_dir_from_env(|name| env.get(name).cloned()),
            Some(PathBuf::from("/tmp/xdg-data"))
        );

        env.remove("XDG_DATA_HOME");
        assert_eq!(
            user_data_dir_from_env(|name| env.get(name).cloned()),
            Some(PathBuf::from("/tmp/home/.local/share"))
        );
    }

    #[test]
    fn vulcan_user_data_dir_uses_vulcan_subdirectory() {
        let data_dir = vulcan_user_data_dir();
        if let Some(path) = data_dir {
            assert_eq!(path.file_name(), Some(std::ffi::OsStr::new("vulcan")));
        }
    }

    #[test]
    fn vulcan_user_state_dir_uses_vulcan_subdirectory() {
        let state_dir = vulcan_user_state_dir();
        if let Some(path) = state_dir {
            assert_eq!(path.file_name(), Some(std::ffi::OsStr::new("vulcan")));
        }
    }

    #[test]
    fn trusted_vaults_match_exact_and_hand_edited_entries() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let vault = temporary.path().join("vault");
        fs::create_dir(&vault).expect("vault directory");
        let canonical = vault.canonicalize().expect("canonical vault");
        let listing = |entries: &[String]| serde_json::json!({ "vaults": entries }).to_string();

        let exact = listing(&[
            "/missing/one/vault".to_owned(),
            canonical.display().to_string(),
        ]);
        assert!(trusted_vaults_contain(&exact, &canonical));

        #[cfg(unix)]
        {
            let link = temporary.path().join("link");
            std::os::unix::fs::symlink(temporary.path(), &link).expect("parent symlink");
            let hand_edited = listing(&[link.join("vault").display().to_string()]);
            assert!(trusted_vaults_contain(&hand_edited, &canonical));
        }

        let other = listing(&[temporary.path().join("other").display().to_string()]);
        assert!(!trusted_vaults_contain(&other, &canonical));
        assert!(!trusted_vaults_contain("not json", &canonical));
        assert!(!trusted_vaults_contain("{}", &canonical));
    }

    #[test]
    fn trusted_vaults_file_uses_vulcan_user_config_dir() {
        let file = trusted_vaults_file();
        let file_name = file
            .as_ref()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str());

        if let Some(name) = file_name {
            assert_eq!(name, TRUSTED_VAULTS_FILE_NAME);
        }
    }

    #[cfg(windows)]
    #[test]
    fn user_config_dir_uses_windows_appdata_without_home() {
        let mut env = BTreeMap::new();
        env.insert(
            "APPDATA",
            OsString::from(r"C:\Users\runner\AppData\Roaming"),
        );

        let config_dir = user_config_dir_from_env(|name| env.get(name).cloned());

        assert_eq!(
            config_dir,
            Some(PathBuf::from(r"C:\Users\runner\AppData\Roaming"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn user_state_dir_uses_windows_local_appdata_without_home() {
        let mut env = BTreeMap::new();
        env.insert(
            "LOCALAPPDATA",
            OsString::from(r"C:\Users\runner\AppData\Local"),
        );

        let state_dir = user_state_dir_from_env(|name| env.get(name).cloned());

        assert_eq!(
            state_dir,
            Some(PathBuf::from(r"C:\Users\runner\AppData\Local"))
        );
    }

    #[test]
    fn computes_relative_paths_from_vault_root() {
        let paths = VaultPaths::new("/tmp/example-vault");
        let file = Path::new("/tmp/example-vault/notes/alpha.md");

        assert_eq!(
            paths.relative_to_vault(file),
            Some(PathBuf::from("notes/alpha.md"))
        );
    }

    #[test]
    fn resolves_canonical_paths_inside_a_vault_opened_through_a_symlink() {
        let temporary = tempfile::TempDir::new().expect("temporary directory");
        let real = temporary.path().join("real");
        fs::create_dir_all(real.join("notes")).expect("vault directory");
        fs::write(real.join("notes/alpha.md"), "alpha\n").expect("note");
        let linked = temporary.path().join("linked");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &linked).expect("vault symlink");
        #[cfg(windows)]
        if std::os::windows::fs::symlink_dir(&real, &linked).is_err() {
            // Creating symlinks needs Developer Mode or elevation on Windows.
            return;
        }
        let paths = VaultPaths::new(&linked);
        let canonical = fs::canonicalize(linked.join("notes/alpha.md")).expect("canonical note");

        assert_eq!(paths.relative_to_vault(&canonical), None);
        assert_eq!(
            paths.resolve_relative_to_vault(&canonical),
            Some(PathBuf::from("notes").join("alpha.md"))
        );
        assert_eq!(
            paths.resolve_relative_to_vault(&temporary.path().join("elsewhere.md")),
            None
        );
    }

    #[test]
    fn returns_none_for_paths_outside_the_vault() {
        let paths = VaultPaths::new("/tmp/example-vault");
        let file = Path::new("/tmp/other-vault/notes/alpha.md");

        assert_eq!(paths.relative_to_vault(file), None);
    }

    #[test]
    fn ensure_vulcan_dir_requires_initialized_root_directory() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let paths = VaultPaths::new(temp_dir.path());

        let error = ensure_vulcan_dir(&paths).expect_err("missing .vulcan should fail");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(
            error.to_string().contains("Run `vulcan init`"),
            "expected actionable init guidance: {error}"
        );
        assert!(!paths.vulcan_dir().exists());
    }

    #[test]
    fn initialize_vulcan_dir_creates_default_gitignore_without_overwriting() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let paths = VaultPaths::new(temp_dir.path());

        initialize_vulcan_dir(&paths).expect("vulcan dir should be created");
        assert!(paths.reports_dir().exists());
        assert_eq!(
            fs::read_to_string(paths.gitignore_file()).expect("gitignore should exist"),
            DEFAULT_VULCAN_GITIGNORE
        );

        fs::write(paths.gitignore_file(), "custom\n").expect("custom gitignore should be written");
        ensure_vulcan_dir(&paths).expect("vulcan dir should remain available");
        assert_eq!(
            fs::read_to_string(paths.gitignore_file()).expect("gitignore should remain readable"),
            "custom\n"
        );
    }

    #[test]
    fn normalize_relative_input_path_rejects_traversal_and_controls() {
        for invalid in ["../outside.md", "/absolute.md", "bad\nname.md", ""] {
            assert!(normalize_relative_input_path(
                invalid,
                RelativePathOptions {
                    expected_extension: Some("md"),
                    append_extension_if_missing: true,
                }
            )
            .is_err());
        }
    }

    #[test]
    fn normalize_relative_input_path_normalizes_and_appends_extensions() {
        assert_eq!(
            normalize_relative_input_path(
                "./notes/alpha",
                RelativePathOptions {
                    expected_extension: Some("md"),
                    append_extension_if_missing: true,
                }
            )
            .expect("path should normalize"),
            "notes/alpha.md"
        );
        assert_eq!(
            normalize_relative_input_path(
                "./views/release.base",
                RelativePathOptions {
                    expected_extension: Some("base"),
                    append_extension_if_missing: false,
                }
            )
            .expect("path should normalize"),
            "views/release.base"
        );
    }

    #[test]
    fn normalize_relative_input_path_rejects_wrong_extension() {
        assert!(normalize_relative_input_path(
            "release.md",
            RelativePathOptions {
                expected_extension: Some("base"),
                append_extension_if_missing: false,
            }
        )
        .is_err());
    }

    #[test]
    fn secure_file_helpers_read_write_and_create_contained_files() {
        let temp_dir = TempDir::new().expect("temp dir should be created");

        secure_create(temp_dir.path(), Path::new("notes/alpha.md"), "first")
            .expect("contained file should be created");
        assert_eq!(
            secure_read_to_string(temp_dir.path(), Path::new("notes/alpha.md"))
                .expect("contained file should be readable"),
            "first"
        );
        secure_write(temp_dir.path(), Path::new("notes/alpha.md"), "second")
            .expect("contained file should be writable");
        let mut streamed = secure_create_file(temp_dir.path(), Path::new("assets/large.bin"))
            .expect("stream destination should be created");
        streamed
            .write_all(b"streamed")
            .expect("stream payload should be written");
        drop(streamed);
        assert_eq!(
            secure_read(temp_dir.path(), Path::new("assets/large.bin"))
                .expect("streamed file should be readable"),
            b"streamed"
        );
        assert_eq!(
            fs::read_to_string(temp_dir.path().join("notes/alpha.md")).expect("file should exist"),
            "second"
        );
        assert_eq!(
            secure_create(temp_dir.path(), Path::new("notes/alpha.md"), "overwrite")
                .expect_err("create must not overwrite")
                .kind(),
            std::io::ErrorKind::AlreadyExists
        );
    }

    #[test]
    fn secure_replace_keeps_original_visible_until_publish_and_cleans_failed_staging() {
        let temporary = TempDir::new().expect("temporary root");
        let relative = Path::new("notes/alpha.md");
        secure_create(temporary.path(), relative, "original\n").expect("original note");
        let original = fs::metadata(temporary.path().join(relative)).expect("original metadata");

        secure_replace_with_hook(temporary.path(), relative, b"updated\n", || {
            assert_eq!(
                secure_read_to_string(temporary.path(), relative).expect("old note before publish"),
                "original\n"
            );
            Err(std::io::Error::other(
                "simulated interruption before publish",
            ))
        })
        .expect_err("staging failure must not change the note");
        assert_eq!(
            secure_read_to_string(temporary.path(), relative).expect("note after failure"),
            "original\n"
        );
        assert_eq!(
            fs::read_dir(temporary.path().join("notes"))
                .expect("notes directory")
                .count(),
            1,
            "failed staging must remove its temporary file"
        );

        secure_replace(temporary.path(), relative, "updated\n").expect("atomic replacement");
        assert_eq!(
            secure_read_to_string(temporary.path(), relative).expect("published note"),
            "updated\n"
        );
        assert_eq!(
            fs::metadata(temporary.path().join(relative))
                .expect("replacement metadata")
                .permissions(),
            original.permissions(),
        );
    }

    #[test]
    fn atomic_writes_create_replace_and_never_follow_symlinks() {
        let temporary = TempDir::new().expect("temporary root");
        let relative = Path::new("config.toml");
        secure_write_atomic(temporary.path(), relative, "first\n").expect("create");
        assert_eq!(
            fs::read_to_string(temporary.path().join(relative)).expect("created"),
            "first\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                temporary.path().join(relative),
                fs::Permissions::from_mode(0o640),
            )
            .expect("mode");
        }
        let absolute = temporary.path().join(relative);
        write_file_atomic(&absolute, "second\n").expect("replace by full path");
        assert_eq!(fs::read_to_string(&absolute).expect("replaced"), "second\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&absolute)
                    .expect("metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o640
            );
            fs::write(temporary.path().join("target.md"), "untouched").expect("target");
            std::os::unix::fs::symlink("target.md", temporary.path().join("linked.md"))
                .expect("symlink");
            assert!(secure_write_atomic(temporary.path(), Path::new("linked.md"), "new").is_err());
            std::os::unix::fs::symlink("absent.md", temporary.path().join("dangling.md"))
                .expect("dangling symlink");
            assert!(
                secure_write_atomic(temporary.path(), Path::new("dangling.md"), "new").is_err()
            );
            assert!(!temporary.path().join("absent.md").exists());
            assert_eq!(
                fs::read_to_string(temporary.path().join("target.md")).expect("target"),
                "untouched"
            );
        }
        assert!(write_file_atomic(Path::new("/"), "root").is_err());
    }

    #[test]
    fn secure_replace_requires_an_existing_plain_file() {
        let temporary = TempDir::new().expect("temporary root");
        assert!(secure_replace(temporary.path(), Path::new("missing.md"), "new").is_err());
        fs::create_dir(temporary.path().join("directory.md")).expect("directory");
        assert!(secure_replace(temporary.path(), Path::new("directory.md"), "new").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("missing.md", temporary.path().join("linked.md"))
                .expect("symlink");
            assert!(secure_replace(temporary.path(), Path::new("linked.md"), "new").is_err());
        }
    }

    /// A reader holding the note open for a moment delays the replacement
    /// instead of failing it (Windows refuses the rename meanwhile).
    #[test]
    fn secure_replace_waits_out_a_reader_holding_the_file() {
        let temporary = TempDir::new().expect("temporary root");
        let path = temporary.path().join("held.md");
        fs::write(&path, "old").expect("seed");
        let reader = fs::File::open(&path).expect("open");
        // Well inside the retries' half second, so a loaded runner that
        // starts the holder late still releases the file in time.
        let holder = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            drop(reader);
        });
        secure_replace(temporary.path(), Path::new("held.md"), "new").expect("replaced");
        holder.join().expect("holder");
        assert_eq!(fs::read_to_string(&path).expect("read"), "new");
    }

    #[test]
    fn secure_create_atomic_publishes_only_complete_bytes_and_refuses_collisions() {
        let temporary = TempDir::new().expect("temporary root");
        let relative = Path::new("notes/new.md");
        secure_create_atomic_with_hook(temporary.path(), relative, b"complete\n", || {
            assert!(!temporary.path().join(relative).exists());
            Err(std::io::Error::other(
                "simulated interruption before publish",
            ))
        })
        .expect_err("failed staging must not publish a target");
        assert!(!temporary.path().join(relative).exists());
        assert_eq!(
            fs::read_dir(temporary.path().join("notes"))
                .expect("notes directory")
                .count(),
            0,
            "failed staging must remove its temporary file"
        );

        secure_create_atomic(temporary.path(), relative, "complete\n")
            .expect("publish complete note");
        assert_eq!(
            secure_read_to_string(temporary.path(), relative).expect("published note"),
            "complete\n"
        );
        assert_eq!(
            secure_create_atomic(temporary.path(), relative, "replacement\n")
                .expect_err("creation must not overwrite")
                .kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            secure_read_to_string(temporary.path(), relative).expect("original note"),
            "complete\n"
        );
    }

    #[test]
    fn secure_remove_deletes_only_an_existing_plain_file() {
        let temporary = TempDir::new().expect("temporary root");
        fs::create_dir(temporary.path().join("notes")).expect("notes folder");
        fs::write(temporary.path().join("notes/old.md"), "old\n").expect("note");
        secure_remove(temporary.path(), Path::new("notes/old.md")).expect("remove note");
        assert!(!temporary.path().join("notes/old.md").exists());
        assert!(secure_remove(temporary.path(), Path::new("notes/old.md")).is_err());
        assert!(secure_remove(temporary.path(), Path::new("../outside.md")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn secure_remove_rejects_symlinked_target_and_parent() {
        let temporary = TempDir::new().expect("temporary root");
        fs::create_dir(temporary.path().join("real")).expect("real folder");
        fs::write(temporary.path().join("real/note.md"), "keep\n").expect("note");
        std::os::unix::fs::symlink("real", temporary.path().join("linked")).expect("linked folder");
        std::os::unix::fs::symlink("real/note.md", temporary.path().join("alias.md"))
            .expect("linked note");
        assert!(secure_remove(temporary.path(), Path::new("linked/note.md")).is_err());
        assert!(secure_remove(temporary.path(), Path::new("alias.md")).is_err());
        assert_eq!(
            fs::read_to_string(temporary.path().join("real/note.md")).expect("note"),
            "keep\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn secure_create_atomic_does_not_follow_symlinked_targets_or_parents() {
        let temporary = TempDir::new().expect("temporary root");
        fs::create_dir(temporary.path().join("real")).expect("real directory");
        std::os::unix::fs::symlink("real", temporary.path().join("linked"))
            .expect("linked directory");
        assert!(
            secure_create_atomic(temporary.path(), Path::new("linked/note.md"), "content").is_err()
        );
        std::os::unix::fs::symlink("real/missing.md", temporary.path().join("alias.md"))
            .expect("linked target");
        assert_eq!(
            secure_create_atomic(temporary.path(), Path::new("alias.md"), "content")
                .expect_err("symlink collision")
                .kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert!(!temporary.path().join("real/missing.md").exists());
    }

    #[test]
    fn secure_file_helpers_reject_absolute_and_parent_paths() {
        let temp_dir = TempDir::new().expect("temp dir should be created");

        for path in [Path::new("../outside.md"), Path::new("/tmp/outside.md")] {
            assert_eq!(
                secure_write(temp_dir.path(), path, "blocked")
                    .expect_err("outside path should fail")
                    .kind(),
                std::io::ErrorKind::InvalidInput
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn secure_file_helpers_reject_symlinked_files_and_directories() {
        use std::os::unix::fs::symlink;

        let root = TempDir::new().expect("root temp dir should be created");
        let outside = TempDir::new().expect("outside temp dir should be created");
        let outside_file = outside.path().join("secret.md");
        fs::write(&outside_file, "secret").expect("outside file should be seeded");
        symlink(&outside_file, root.path().join("linked.md")).expect("file symlink should exist");
        symlink(outside.path(), root.path().join("linked-dir"))
            .expect("directory symlink should exist");

        assert!(secure_read_to_string(root.path(), Path::new("linked.md")).is_err());
        assert!(secure_open_read(root.path(), Path::new("linked-dir/secret.md")).is_err());
        assert!(secure_write(root.path(), Path::new("linked.md"), "changed").is_err());
        assert!(secure_write(root.path(), Path::new("linked-dir/new.md"), "changed").is_err());
        assert_eq!(
            fs::read_to_string(outside_file).expect("outside file should remain readable"),
            "secret"
        );
        assert!(!outside.path().join("new.md").exists());
    }

    proptest! {
        #[test]
        fn normalize_relative_input_path_is_idempotent_for_valid_markdown_paths(
            mut segments in prop::collection::vec(path_segment_strategy(), 1..4),
            include_current_dir in any::<bool>(),
            include_extension in any::<bool>(),
        ) {
            let last = segments
                .last_mut()
                .expect("segment list should always include at least one segment");
            if include_extension {
                last.push_str(".md");
            }

            let raw = if include_current_dir {
                format!("./{}", segments.join("/"))
            } else {
                segments.join("/")
            };
            let options = RelativePathOptions {
                expected_extension: Some("md"),
                append_extension_if_missing: true,
            };

            let normalized = normalize_relative_input_path(&raw, options)
                .expect("generated markdown path should normalize");

            prop_assert!(Path::new(&normalized)
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md")));
            prop_assert!(!normalized.contains("/./"));
            prop_assert_eq!(
                normalize_relative_input_path(&normalized, options)
                    .expect("normalized path should remain valid"),
                normalized
            );
        }
    }
}
