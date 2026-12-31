//! The platform keys Chromium encrypts cookies with: the Safe Storage
//! password from the Secret Service or `KWallet` (Linux, through the
//! `secret-tool` and `kwallet-query` commands) or the login Keychain
//! (macOS, through `security`), and DPAPI (Windows). Passwords are read
//! only when a cookie in scope needs them and never appear in errors.

use super::{Browser, CookieError, Platform};
use std::process::{Command, Stdio};

/// Where Chromium's keys come from; tests substitute their own.
pub trait ChromiumKeys {
    /// The Safe Storage password: Linux `v11` values, macOS values.
    ///
    /// # Errors
    ///
    /// `browser_key_unavailable` when no keyring holds it.
    fn safe_storage_password(
        &self,
        browser: Browser,
        platform: Platform,
    ) -> Result<Vec<u8>, CookieError>;

    /// Unprotect DPAPI data of the current Windows user.
    ///
    /// # Errors
    ///
    /// `browser_key_unavailable` off Windows or when DPAPI refuses.
    fn unprotect(&self, data: &[u8]) -> Result<Vec<u8>, CookieError>;
}

/// The keys of this device's user.
#[derive(Debug, Clone, Default)]
pub struct SystemKeys {
    /// Where the keyring commands are; `PATH` when unset (tests point it at
    /// stand-ins).
    tools: Option<std::path::PathBuf>,
}

/// The name a browser files its Safe Storage password under.
fn keyring_name(browser: Browser, platform: Platform) -> &'static str {
    match (browser, platform) {
        (Browser::Chrome, _) => "Chrome",
        (Browser::Brave, _) => "Brave",
        (Browser::Edge, Platform::MacOs) => "Microsoft Edge",
        // Edge on Linux keeps Chromium's name.
        (Browser::Chromium | Browser::Edge | Browser::Firefox, _) => "Chromium",
    }
}

impl SystemKeys {
    /// The trimmed standard output of a command that succeeded with output.
    fn command_output(&self, program: &str, args: &[&str]) -> Option<Vec<u8>> {
        let program = self
            .tools
            .as_ref()
            .map_or_else(|| program.into(), |tools| tools.join(program));
        command_output(&program, args)
    }
}

fn command_output(program: &std::path::Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let mut stdout = output.stdout;
    while stdout
        .last()
        .is_some_and(|byte| *byte == b'\n' || *byte == b'\r')
    {
        stdout.pop();
    }
    (!stdout.is_empty()).then_some(stdout)
}

impl ChromiumKeys for SystemKeys {
    fn safe_storage_password(
        &self,
        browser: Browser,
        platform: Platform,
    ) -> Result<Vec<u8>, CookieError> {
        let name = keyring_name(browser, platform);
        let service = format!("{name} Safe Storage");
        let password = match platform {
            Platform::Linux => self
                .command_output(
                    "secret-tool",
                    &["lookup", "application", &name.to_ascii_lowercase()],
                )
                .or_else(|| {
                    self.command_output(
                        "kwallet-query",
                        &[
                            "--read-password",
                            &service,
                            "--folder",
                            &format!("{name} Keys"),
                            "kdewallet",
                        ],
                    )
                    .filter(|output| !output.starts_with(b"Failed to read"))
                }),
            Platform::MacOs => self.command_output(
                "security",
                &["find-generic-password", "-w", "-a", name, "-s", &service],
            ),
            Platform::Windows => None,
        };
        password.ok_or_else(|| {
            CookieError::new(
                "browser_key_unavailable",
                match platform {
                    Platform::Linux => format!(
                        "no keyring returned \"{service}\" (tried secret-tool and kwallet-query)"
                    ),
                    Platform::MacOs => {
                        format!("the Keychain did not return \"{service}\" (security)")
                    }
                    Platform::Windows => format!(
                        "{} keeps no Safe Storage password on Windows",
                        browser.name()
                    ),
                },
            )
        })
    }

    #[cfg(windows)]
    fn unprotect(&self, data: &[u8]) -> Result<Vec<u8>, CookieError> {
        vulcan_winacl::unprotect_user_data(data).map_err(|_| {
            CookieError::new(
                "browser_key_unavailable",
                "DPAPI could not unprotect the browser's cookie key (another Windows user's profile?)",
            )
        })
    }

    #[cfg(not(windows))]
    fn unprotect(&self, _data: &[u8]) -> Result<Vec<u8>, CookieError> {
        Err(CookieError::new(
            "browser_key_unavailable",
            "DPAPI is available on Windows only",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyring_names_follow_chromium() {
        assert_eq!(keyring_name(Browser::Chrome, Platform::Linux), "Chrome");
        assert_eq!(keyring_name(Browser::Edge, Platform::Linux), "Chromium");
        assert_eq!(
            keyring_name(Browser::Edge, Platform::MacOs),
            "Microsoft Edge"
        );
        assert_eq!(keyring_name(Browser::Brave, Platform::MacOs), "Brave");
    }

    /// Stand-in keyring commands that answer only the exact arguments
    /// Chromium's keyrings expect.
    #[cfg(unix)]
    fn tools(scripts: &[(&str, &str)]) -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tools");
        for (name, body) in scripts {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("mode");
        }
        dir
    }

    #[cfg(unix)]
    #[test]
    fn linux_keyrings_are_asked_through_secret_tool_then_kwallet() {
        let dir = tools(&[(
            "secret-tool",
            r#"[ "$*" = "lookup application brave" ] && printf 'from-secret-service\n' || exit 1"#,
        )]);
        let keys = SystemKeys {
            tools: Some(dir.path().to_path_buf()),
        };
        assert_eq!(
            keys.safe_storage_password(Browser::Brave, Platform::Linux)
                .expect("secret service"),
            b"from-secret-service"
        );
        let dir = tools(&[
            ("secret-tool", "exit 1"),
            (
                "kwallet-query",
                r#"[ "$*" = "--read-password Chrome Safe Storage --folder Chrome Keys kdewallet" ] && echo from-kwallet || echo 'Failed to read'"#,
            ),
        ]);
        let keys = SystemKeys {
            tools: Some(dir.path().to_path_buf()),
        };
        assert_eq!(
            keys.safe_storage_password(Browser::Chrome, Platform::Linux)
                .expect("kwallet"),
            b"from-kwallet"
        );
        let error = keys
            .safe_storage_password(Browser::Chromium, Platform::Linux)
            .expect_err("kwallet has no Chromium entry");
        assert_eq!(error.code, "browser_key_unavailable");
        // No keyring commands at all.
        let empty = tools(&[]);
        let keys = SystemKeys {
            tools: Some(empty.path().to_path_buf()),
        };
        assert!(keys
            .safe_storage_password(Browser::Chrome, Platform::Linux)
            .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn macos_keychain_is_asked_through_security() {
        let dir = tools(&[(
            "security",
            r#"[ "$*" = "find-generic-password -w -a Microsoft Edge -s Microsoft Edge Safe Storage" ] && echo keychain-secret || exit 44"#,
        )]);
        let keys = SystemKeys {
            tools: Some(dir.path().to_path_buf()),
        };
        assert_eq!(
            keys.safe_storage_password(Browser::Edge, Platform::MacOs)
                .expect("keychain"),
            b"keychain-secret"
        );
        let error = keys
            .safe_storage_password(Browser::Chrome, Platform::MacOs)
            .expect_err("no Chrome entry");
        assert!(!error.message.contains("keychain-secret"));
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_round_trips_for_the_current_user() {
        let protected =
            vulcan_winacl::protect_user_data(b"0123456789abcdef0123456789abcdef").expect("protect");
        assert_ne!(protected, b"0123456789abcdef0123456789abcdef");
        assert_eq!(
            SystemKeys::default()
                .unprotect(&protected)
                .expect("unprotect"),
            b"0123456789abcdef0123456789abcdef"
        );
    }
}
