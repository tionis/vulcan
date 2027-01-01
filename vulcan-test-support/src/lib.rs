//! Helpers shared by the tests of every Vulcan crate. Only ever a
//! dev-dependency.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

pub mod home_assistant;
pub mod smtp;

/// The factor `VULCAN_TEST_TIME_SCALE` sets (a number of at least 1, default
/// 1). CI raises it on runners that start processes and serve sockets
/// several times slower than the others under the suite's parallel load.
#[must_use]
pub fn time_scale() -> f64 {
    static SCALE: OnceLock<f64> = OnceLock::new();
    *SCALE.get_or_init(|| parse_scale(std::env::var("VULCAN_TEST_TIME_SCALE").ok().as_deref()))
}

/// `duration` stretched by [`time_scale`]. Every deadline, read timeout and
/// "returns well before" cap a test waits on goes through this, so a slow
/// runner gets more patience without slowing a test that succeeds: waits
/// poll and return as soon as their condition holds. Sleeps and limits that
/// measure the product's own windows (a 5 s retract window, a debounce)
/// must not be scaled.
#[must_use]
pub fn patient(duration: Duration) -> Duration {
    duration.mul_f64(time_scale())
}

/// A stream whose reads and writes go on when a signal interrupts them, for
/// test clients that read a socket with a timeout. Tests that wait for Git
/// with a timeout install a SIGCHLD handler (through `wait-timeout`), and a
/// socket read with a timeout is not restarted after a handler runs
/// (signal(7)), so a child exiting elsewhere in the test process would fail
/// the read with EINTR. std's `read_exact`, `read_to_string` and `read_line`
/// already retry; a WebSocket client calling `read` directly does not.
pub struct RetryInterrupted<S>(pub S);

impl<S: std::io::Read> std::io::Read for RetryInterrupted<S> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        loop {
            match self.0.read(buffer) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }
}

impl<S: std::io::Write> std::io::Write for RetryInterrupted<S> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        loop {
            match self.0.write(buffer) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// A directory standing in for the user's home and XDG base directories,
/// created once per test process under the system temporary directory and
/// shared by every test in it. Nothing removes it when the process exits, so
/// the first call removes those a day old or older. See [`user_dir_env`].
#[must_use]
pub fn isolated_user_dirs() -> &'static Path {
    const PREFIX: &str = "vulcan-test-home-";
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let temp = std::env::temp_dir();
        for entry in std::fs::read_dir(&temp).into_iter().flatten().flatten() {
            let stale = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age >= Duration::from_hours(24));
            if stale && entry.file_name().to_string_lossy().starts_with(PREFIX) {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
        let root = temp.join(format!(
            "{PREFIX}{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos())
        ));
        for (_, path) in user_dir_env_at(&root) {
            std::fs::create_dir_all(path).expect("isolated user directory should be created");
        }
        root
    })
}

/// The environment that points a spawned `vulcan` at
/// [`isolated_user_dirs`] instead of the real user's: `HOME` and the XDG base
/// directories (which Vulcan prefers on every system), and on Windows the
/// profile directories editor integrations fall back to. Pass it to
/// `Command::envs` before a test's own `env` calls, which override it.
/// Without it a test writes the real `~/.local/state/vulcan` (the MCP request
/// log, device state) and reads the real `~/.config/vulcan`.
#[must_use]
pub fn user_dir_env() -> Vec<(&'static str, OsString)> {
    user_dir_env_at(isolated_user_dirs())
}

/// Points this test process's own `HOME` and XDG base directories at
/// [`isolated_user_dirs`], once, for tests that run Vulcan's device-level
/// code in process (an MCP server recording to the device request log,
/// device identity) rather than spawning `vulcan`. Call it at the start of
/// such a test; children the process spawns inherit it.
pub fn isolate_process_user_dirs() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        for (name, value) in user_dir_env() {
            std::env::set_var(name, value);
        }
    });
}

/// The `HOME` that [`user_dir_env`] sets.
#[must_use]
pub fn isolated_home() -> PathBuf {
    isolated_user_dirs().join("home")
}

/// The built `vulcan` binary as an `assert_cmd` command, with
/// [`user_dir_env`] applied.
#[must_use]
pub fn vulcan_command() -> assert_cmd::Command {
    let mut command =
        assert_cmd::Command::cargo_bin("vulcan").expect("the vulcan binary should build");
    command.envs(user_dir_env());
    command
}

fn user_dir_env_at(root: &Path) -> Vec<(&'static str, OsString)> {
    let mut names = vec![
        ("HOME", "home"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_CACHE_HOME", "cache"),
    ];
    if cfg!(windows) {
        names.extend([
            ("USERPROFILE", "home"),
            ("APPDATA", "appdata"),
            ("LOCALAPPDATA", "localappdata"),
        ]);
    }
    names
        .into_iter()
        .map(|(name, child)| (name, root.join(child).into_os_string()))
        .collect()
}

fn parse_scale(value: Option<&str>) -> f64 {
    value
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|scale| scale.is_finite() && *scale >= 1.0)
        .unwrap_or(1.0)
}

#[cfg(test)]
mod tests {
    use super::{parse_scale, user_dir_env, RetryInterrupted};

    #[test]
    fn the_scale_defaults_to_one_and_never_shrinks() {
        assert!((parse_scale(None) - 1.0).abs() < f64::EPSILON);
        assert!((parse_scale(Some(" 3 ")) - 3.0).abs() < f64::EPSILON);
        assert!((parse_scale(Some("2.5")) - 2.5).abs() < f64::EPSILON);
        for ignored in ["0.5", "0", "-2", "inf", "NaN", "fast", ""] {
            assert!(
                (parse_scale(Some(ignored)) - 1.0).abs() < f64::EPSILON,
                "{ignored}"
            );
        }
    }

    #[test]
    fn user_dirs_are_isolated_existing_directories() {
        let env = user_dir_env();
        assert!(env.iter().any(|(name, _)| *name == "XDG_STATE_HOME"));
        for (name, path) in env {
            let path = std::path::Path::new(&path);
            assert!(path.is_dir(), "{name}");
            assert!(path.starts_with(std::env::temp_dir()), "{name}");
        }
    }

    /// Fails its first call of each kind with EINTR, then succeeds.
    struct Interrupting {
        read: bool,
        wrote: bool,
        written: Vec<u8>,
    }

    impl std::io::Read for Interrupting {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if !std::mem::replace(&mut self.read, true) {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            buffer[0] = b'x';
            Ok(1)
        }
    }

    impl std::io::Write for Interrupting {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            if !std::mem::replace(&mut self.wrote, true) {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            self.written.extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn interrupted_reads_and_writes_are_retried() {
        use std::io::{Read, Write};
        let mut stream = RetryInterrupted(Interrupting {
            read: false,
            wrote: false,
            written: Vec::new(),
        });
        let mut buffer = [0; 4];
        assert_eq!(stream.read(&mut buffer).unwrap(), 1);
        assert_eq!(buffer[0], b'x');
        assert_eq!(stream.write(b"hi").unwrap(), 2);
        assert_eq!(stream.0.written, b"hi");
    }
}
