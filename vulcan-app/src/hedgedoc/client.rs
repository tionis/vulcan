//! [`HedgeDocApi`] over `hedgesync-core`'s blocking client.

use super::{HedgeDocApi, HistoryNote, RemoteIdentity};
use crate::remote_error::RemoteErrorKind;
use crate::AppError;
use hedgesync_core::blocking::{Client, ClientConfig};
use hedgesync_core::cookie_store::{default_path, CookieStore};
use hedgesync_core::ErrorKind;
use std::time::Duration;
use vulcan_core::config::HedgeDocProfileConfig;

/// A HedgeDoc server as one profile reaches it.
pub struct HedgeDocClient {
    client: Client,
    timeout: Duration,
}

/// The `AppError` for a `hedgesync-core` error, with the remote error code
/// scripts branch on.
#[must_use]
pub fn hedgedoc_error(error: &hedgesync_core::Error) -> AppError {
    let kind = match error.kind {
        ErrorKind::Unauthorized => RemoteErrorKind::Unauthorized,
        ErrorKind::Forbidden => RemoteErrorKind::Forbidden,
        ErrorKind::NotFound => RemoteErrorKind::NotFound,
        ErrorKind::IncompatibleServer => RemoteErrorKind::Incompatible,
        ErrorKind::RateLimited => RemoteErrorKind::RateLimited,
        ErrorKind::Unavailable => RemoteErrorKind::Unavailable,
        ErrorKind::Protocol => RemoteErrorKind::Protocol,
        ErrorKind::TooLarge => RemoteErrorKind::TooLarge,
        ErrorKind::Transport | ErrorKind::Timeout => RemoteErrorKind::Transport,
        ErrorKind::Cancelled => return AppError::operation(format!("HedgeDoc: {}", error.message)),
    };
    kind.error(format!("HedgeDoc: {}", error.message))
}

impl HedgeDocClient {
    /// A client for `server_url` (normalized) with the profile's session:
    /// the cookie in `cookie_env`, else the `hedgesync` cookie store's for
    /// this server unless `cookie_store = false`, else none (anonymous).
    ///
    /// # Errors
    ///
    /// When the cookie store cannot be read or the client cannot be built.
    pub fn for_profile(
        server_url: &str,
        profile: &HedgeDocProfileConfig,
        max_note_bytes: Option<usize>,
    ) -> Result<Self, AppError> {
        let from_env = profile
            .cookie_env
            .as_deref()
            .and_then(|name| std::env::var(name).ok())
            .filter(|value| !value.trim().is_empty());
        let cookie = match from_env {
            Some(cookie) => Some(cookie),
            None if profile.cookie_store != Some(false) => match default_path() {
                Some(path) => CookieStore::new(path)
                    .get(server_url)
                    .map_err(|error| hedgedoc_error(&error))?
                    .map(|session| session.cookie),
                None => None,
            },
            None => None,
        };
        let timeout = Duration::from_secs(profile.timeout_seconds.unwrap_or(30));
        let mut config = ClientConfig::new(server_url);
        config.cookie = cookie;
        config.http_timeout = timeout;
        config.max_note_len = max_note_bytes;
        Ok(Self {
            client: Client::new(config).map_err(|error| hedgedoc_error(&error))?,
            timeout,
        })
    }
}

impl HedgeDocClient {
    /// Creates a HedgeDoc note holding `text`, under `alias` when given
    /// (HedgeDoc's FreeURL) and with `permission` set when given (which needs
    /// a signed-in session); returns its note ID.
    ///
    /// # Errors
    ///
    /// On remote failures.
    pub fn create(
        &self,
        text: &str,
        alias: Option<&str>,
        permission: Option<&str>,
    ) -> Result<String, AppError> {
        self.client
            .create(&hedgesync_core::blocking::CreateNote {
                text,
                alias,
                permission,
            })
            .map(|note| note.note_id)
            .map_err(|error| hedgedoc_error(&error))
    }
}

impl HedgeDocClient {
    /// Opens a realtime session on `note_id`, cancellable through `cancel`
    /// while it connects and afterwards.
    ///
    /// # Errors
    ///
    /// When the note cannot be opened (the remote error codes).
    pub fn open_live(
        &self,
        note_id: &str,
        cancel: hedgesync_core::blocking::CancelHandle,
    ) -> Result<hedgesync_core::blocking::LiveSession, AppError> {
        self.client
            .open_with(note_id, cancel)
            .map_err(|error| hedgedoc_error(&error))
    }
}

impl HedgeDocApi for HedgeDocClient {
    fn identity(&self, note_id: &str) -> Result<RemoteIdentity, AppError> {
        let identity = self
            .client
            .resolve(note_id)
            .map_err(|error| hedgedoc_error(&error))?;
        Ok(RemoteIdentity {
            public_id: identity.public_id,
            created: identity.created,
        })
    }

    fn download(&self, note_id: &str) -> Result<String, AppError> {
        self.client
            .download(note_id)
            .map_err(|error| hedgedoc_error(&error))
    }

    fn replace_if_unchanged(
        &self,
        note_id: &str,
        expected: &str,
        text: &str,
    ) -> Result<bool, AppError> {
        let mut session = self
            .client
            .open(note_id)
            .map_err(|error| hedgedoc_error(&error))?;
        let written = session
            .replace_if_unchanged(expected, text)
            .map_err(|error| hedgedoc_error(&error))?;
        if written {
            session
                .flush(self.timeout)
                .map_err(|error| hedgedoc_error(&error))?;
        }
        Ok(written)
    }

    fn create_note(&self, text: &str, permission: Option<&str>) -> Result<String, AppError> {
        self.create(text, None, permission)
    }

    fn header_style(&self) -> Result<hedgesync_core::markdown::HeaderStyle, AppError> {
        let config = self
            .client
            .run(self.client.api().server_config())
            .map_err(|error| hedgedoc_error(&error))?;
        Ok(hedgesync_core::markdown::Conventions::from_config(&config).header_style)
    }

    fn download_upload(&self, name: &str, max_bytes: usize) -> Result<Vec<u8>, AppError> {
        self.client
            .run(self.client.api().download_upload(name, Some(max_bytes)))
            .map(|upload| upload.data)
            .map_err(|error| hedgedoc_error(&error))
    }

    fn upload(&self, data: &[u8], filename: &str, content_type: &str) -> Result<String, AppError> {
        self.client
            .run(self.client.api().upload_image(data, filename, content_type))
            .map_err(|error| hedgedoc_error(&error))
    }

    fn history(&self) -> Result<Vec<HistoryNote>, AppError> {
        Ok(self
            .client
            .history()
            .map_err(|error| hedgedoc_error(&error))?
            .into_iter()
            .map(|entry| HistoryNote {
                id: entry.id,
                title: entry.title,
                tags: entry.tags,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hedgedoc::{
        run_route, HedgeDocActionKind, HedgeDocAuthority, HedgeDocDirection, HedgeDocRouteRequest,
    };
    use hedgesync_testserver::{NoteSpec, TestServer};
    use vulcan_core::VaultPaths;

    fn profile() -> HedgeDocProfileConfig {
        HedgeDocProfileConfig {
            cookie_store: Some(false),
            timeout_seconds: Some(10),
            ..HedgeDocProfileConfig::default()
        }
    }

    fn sync(
        paths: &VaultPaths,
        client: &HedgeDocClient,
        server: &str,
        direction: HedgeDocDirection,
    ) -> crate::hedgedoc::HedgeDocRouteReport {
        run_route(
            paths,
            client,
            &HedgeDocRouteRequest {
                route: "pad",
                server_url: server,
                property: "hedgedoc",
                direction,
                authority: HedgeDocAuthority::Review,
                candidates: &["Plan.md".to_string()],
                max_notes: 10,
                max_content_bytes: 1_000_000,
                max_changes: None,
                import: None,
                links: None,
                create: None,
                managed_metadata: false,
                dry_run: false,
            },
            &|_| Ok(()),
        )
        .expect("route run")
    }

    #[test]
    fn routes_pull_push_and_merge_against_a_hedgedoc_server() {
        let server = TestServer::start();
        server.add_note("plan", "one\ntwo\n");
        let url = hedgesync_core::note_ref::normalize_server_url(server.url()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).unwrap();
        let note = |body: &str| format!("---\nhedgedoc: {url}/plan\n---\n{body}");
        std::fs::write(dir.path().join("Plan.md"), note("")).unwrap();
        let client = HedgeDocClient::for_profile(&url, &profile(), None).unwrap();

        let pulled = sync(&paths, &client, &url, HedgeDocDirection::Pull);
        assert_eq!(pulled.actions[0].kind, HedgeDocActionKind::Pull);
        let read = || std::fs::read_to_string(dir.path().join("Plan.md")).unwrap();
        assert_eq!(read(), note("one\ntwo\n"));

        // Edits on both sides on different lines merge into both.
        std::fs::write(dir.path().join("Plan.md"), note("ONE\ntwo\n")).unwrap();
        server.edit("plan", "one\ntwo\nthree\n");
        let merged = sync(&paths, &client, &url, HedgeDocDirection::Mirror);
        assert_eq!(merged.actions[0].kind, HedgeDocActionKind::Merge);
        assert_eq!(server.text("plan").unwrap(), "ONE\ntwo\nthree\n");
        assert_eq!(read(), note("ONE\ntwo\nthree\n"));
    }

    #[test]
    fn translating_routes_render_links_and_pull_edits_back_as_vault_links() {
        let server = TestServer::start();
        server.add_note("plan", "");
        server.add_note("notes", "");
        let url = hedgesync_core::note_ref::normalize_server_url(server.url()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).unwrap();
        let note = |id: &str, body: &str| format!("---\nhedgedoc: {url}/{id}\n---\n{body}");
        std::fs::write(
            dir.path().join("Plan.md"),
            note("plan", "Next: [[Notes#Next steps]]\n"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("Notes.md"),
            note("notes", "## Next steps\n"),
        )
        .unwrap();
        let client = HedgeDocClient::for_profile(&url, &profile(), None).unwrap();
        assert_eq!(
            client.header_style().unwrap(),
            hedgesync_core::markdown::HeaderStyle::KeepCase
        );
        let config = vulcan_core::config::VaultConfig::default();
        let candidates = ["Plan.md".to_string(), "Notes.md".to_string()];
        let run = || {
            vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Incremental).unwrap();
            run_route(
                &paths,
                &client,
                &HedgeDocRouteRequest {
                    route: "pad",
                    server_url: &url,
                    property: "hedgedoc",
                    direction: HedgeDocDirection::Mirror,
                    authority: HedgeDocAuthority::Review,
                    candidates: &candidates,
                    max_notes: 10,
                    max_content_bytes: 1_000_000,
                    max_changes: None,
                    import: None,
                    links: Some(crate::hedgedoc::HedgeDocLinks {
                        config: &config,
                        filter: None,
                        attachments: vulcan_core::config::HedgeDocAttachmentsConfig::Pull,
                    }),
                    create: None,
                    managed_metadata: false,
                    dry_run: false,
                },
                &|_| Ok(()),
            )
            .expect("route run")
        };

        run();
        let rendered = format!("Next: [Notes > Next steps]({url}/notes#Next-steps)\n");
        assert_eq!(server.text("plan").unwrap(), rendered);

        server.edit("plan", &format!("{rendered}Also [Notes]({url}/notes).\n"));
        let pulled = run();
        assert!(pulled
            .actions
            .iter()
            .any(|action| action.path == "Plan.md" && action.kind == HedgeDocActionKind::Pull));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("Plan.md")).unwrap(),
            note("plan", "Next: [[Notes#Next steps]]\nAlso [[Notes]].\n")
        );
        assert!(run()
            .actions
            .iter()
            .all(|action| action.kind == HedgeDocActionKind::Unchanged));
    }

    #[test]
    fn images_upload_once_and_uploads_come_down_as_vault_embeds() {
        let server = TestServer::start();
        server.add_note("plan", "");
        let url = hedgesync_core::note_ref::normalize_server_url(server.url()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).unwrap();
        std::fs::create_dir_all(dir.path().join("Attachments")).unwrap();
        std::fs::write(dir.path().join("Attachments/photo.png"), b"PNG1").unwrap();
        let note = |body: &str| format!("---\nhedgedoc: {url}/plan\n---\n{body}");
        std::fs::write(dir.path().join("Plan.md"), note("See ![[photo.png|200]]\n")).unwrap();
        let client = HedgeDocClient::for_profile(&url, &profile(), None).unwrap();
        let config = vulcan_core::config::VaultConfig {
            attachment_folder: "Attachments".into(),
            ..Default::default()
        };
        let run = |dry_run: bool| {
            vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Incremental).unwrap();
            run_route(
                &paths,
                &client,
                &HedgeDocRouteRequest {
                    route: "pad",
                    server_url: &url,
                    property: "hedgedoc",
                    direction: HedgeDocDirection::Mirror,
                    authority: HedgeDocAuthority::Local,
                    candidates: &["Plan.md".to_string()],
                    max_notes: 10,
                    max_content_bytes: 1_000_000,
                    max_changes: None,
                    import: None,
                    links: Some(crate::hedgedoc::HedgeDocLinks {
                        config: &config,
                        filter: None,
                        attachments: vulcan_core::config::HedgeDocAttachmentsConfig::Both,
                    }),
                    create: None,
                    managed_metadata: false,
                    dry_run,
                },
                &|_| Ok(()),
            )
            .expect("route run")
        };

        // The dry run names the upload and makes none.
        let planned = run(true);
        assert_eq!(planned.transfers.len(), 1, "{:?}", planned.transfers);
        assert_eq!(planned.transfers[0].path, "Attachments/photo.png");
        assert_eq!(
            planned.transfers[0].kind,
            crate::hedgedoc::HedgeDocTransferKind::Upload
        );
        assert!(planned.transfers[0].url.is_none());
        assert!(server.uploads().is_empty());

        let pushed = run(false);
        let uploads = server.uploads();
        assert_eq!(uploads.len(), 1);
        assert_eq!(uploads[0].2, b"PNG1");
        let upload = pushed.transfers[0].url.clone().unwrap();
        assert_eq!(
            server.text("plan").unwrap(),
            format!("See ![]({upload} =200x)\n")
        );
        // Uploaded once: the next run finds HedgeDoc has the file.
        let again = run(false);
        assert!(again.transfers.is_empty(), "{:?}", again.transfers);
        assert_eq!(server.uploads().len(), 1);

        // An image pasted in HedgeDoc comes down into the attachment folder.
        let pasted = server.add_upload("pasted.png", "image/png", b"PNG2");
        server.edit("plan", &format!("See ![]({upload} =200x)\n![]({pasted})\n"));
        let pulled = run(false);
        assert!(pulled
            .actions
            .iter()
            .any(|action| action.kind == HedgeDocActionKind::Pull));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("Plan.md")).unwrap(),
            note("See ![[photo.png|200]]\n![[2-pasted.png]]\n")
        );
        assert_eq!(
            std::fs::read(dir.path().join("Attachments/2-pasted.png")).unwrap(),
            b"PNG2"
        );
        let settled = run(false);
        assert!(
            settled
                .actions
                .iter()
                .all(|action| action.kind == HedgeDocActionKind::Unchanged),
            "{:?}",
            settled.actions
        );
        assert!(settled.transfers.is_empty(), "{:?}", settled.transfers);
        assert_eq!(server.uploads().len(), 2);

        // A changed file is a new upload.
        std::fs::write(dir.path().join("Attachments/photo.png"), b"PNG3").unwrap();
        let changed = run(false);
        assert_eq!(server.uploads().len(), 3);
        let new = changed.transfers[0].url.clone().unwrap();
        assert!(server
            .text("plan")
            .unwrap()
            .contains(&format!("![]({new} =200x)")));
    }

    #[test]
    fn private_and_missing_notes_are_unavailable_and_errors_keep_their_codes() {
        let server = TestServer::start();
        server.add(&NoteSpec {
            alias: Some("secret"),
            text: "hidden",
            permission: "private",
            owner: Some("u1"),
        });
        let url = hedgesync_core::note_ref::normalize_server_url(server.url()).unwrap();
        let client = HedgeDocClient::for_profile(&url, &profile(), None).unwrap();
        let forbidden = client.identity("secret").unwrap_err();
        assert_eq!(forbidden.code(), Some("remote_forbidden"));
        let missing = client.identity("nothing-here").unwrap_err();
        assert_eq!(missing.code(), Some("remote_not_found"));
        assert_eq!(server.note_count(), 1, "lookups must not create notes");

        // A signed-in owner, through the profile's cookie variable, can read it.
        server.sign_in("good", "u1");
        let variable = "VULCAN_TEST_HEDGEDOC_COOKIE_CLIENT";
        std::env::set_var(variable, "connect.sid=good");
        let owner = HedgeDocClient::for_profile(
            &url,
            &HedgeDocProfileConfig {
                cookie_env: Some(variable.to_string()),
                ..profile()
            },
            None,
        )
        .unwrap();
        assert_eq!(owner.download("secret").unwrap(), "hidden");
    }

    #[test]
    fn signed_in_routes_import_notes_from_the_history() {
        let server = TestServer::start();
        server.add_note("plan", "# Plan\n");
        server.add_note("kept", "kept\n");
        server.sign_in("good", "u1");
        let url = hedgesync_core::note_ref::normalize_server_url(server.url()).unwrap();
        let variable = "VULCAN_TEST_HEDGEDOC_COOKIE_HISTORY";
        std::env::set_var(variable, "connect.sid=good");
        let client = HedgeDocClient::for_profile(
            &url,
            &HedgeDocProfileConfig {
                cookie_env: Some(variable.to_string()),
                ..profile()
            },
            None,
        )
        .unwrap();
        // Opening a note as a signed-in user records the visit.
        drop(client.client.open("plan").unwrap());
        drop(client.client.open("kept").unwrap());
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).unwrap();
        std::fs::create_dir_all(dir.path().join("Pads")).unwrap();
        std::fs::write(
            dir.path().join("Pads/Mine.md"),
            format!("---\nhedgedoc: {url}/kept\n---\nkept\n"),
        )
        .unwrap();

        let report = run_route(
            &paths,
            &client,
            &HedgeDocRouteRequest {
                route: "pad",
                server_url: &url,
                property: "hedgedoc",
                direction: HedgeDocDirection::Pull,
                authority: HedgeDocAuthority::Review,
                candidates: &["Pads/Mine.md".to_string()],
                max_notes: 10,
                max_content_bytes: 1_000_000,
                max_changes: None,
                import: Some(crate::hedgedoc::HedgeDocImport {
                    local_root: "Pads",
                    tags: &[],
                }),
                links: None,
                create: None,
                managed_metadata: false,
                dry_run: false,
            },
            &|_| Ok(()),
        )
        .expect("route run");
        assert_eq!(report.imported, 1, "{:?}", report.actions);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("Pads/Plan.md")).unwrap(),
            format!("---\nhedgedoc: \"{url}/plan\"\n---\n# Plan\n")
        );

        // Without a session the history cannot be read.
        let anonymous = HedgeDocClient::for_profile(&url, &profile(), None).unwrap();
        assert_eq!(
            anonymous.history().unwrap_err().code(),
            Some("remote_unauthorized")
        );
    }

    #[test]
    fn signed_in_routes_create_private_notes_for_unbound_notes() {
        let server = TestServer::start();
        server.sign_in("good", "u1");
        let url = hedgesync_core::note_ref::normalize_server_url(server.url()).unwrap();
        let variable = "VULCAN_TEST_HEDGEDOC_COOKIE_CREATE";
        std::env::set_var(variable, "connect.sid=good");
        let client = HedgeDocClient::for_profile(
            &url,
            &HedgeDocProfileConfig {
                cookie_env: Some(variable.to_string()),
                ..profile()
            },
            None,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).unwrap();
        std::fs::write(dir.path().join("Plan.md"), "# Plan\n").unwrap();
        let run = || {
            run_route(
                &paths,
                &client,
                &HedgeDocRouteRequest {
                    route: "pad",
                    server_url: &url,
                    property: "hedgedoc",
                    direction: HedgeDocDirection::Push,
                    authority: HedgeDocAuthority::Local,
                    candidates: &["Plan.md".to_string()],
                    max_notes: 10,
                    max_content_bytes: 1_000_000,
                    max_changes: None,
                    import: None,
                    links: None,
                    create: Some(crate::hedgedoc::HedgeDocCreate {
                        permission: Some("private"),
                    }),
                    managed_metadata: false,
                    dry_run: false,
                },
                &|_| Ok(()),
            )
            .expect("route run")
        };
        let report = run();
        assert_eq!(report.created, 1, "{:?}", report.actions);
        let note_url = report.actions[0].note_url.clone().unwrap();
        let note_id = note_url.rsplit('/').next().unwrap();
        assert_eq!(client.download(note_id).unwrap(), "# Plan\n");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("Plan.md")).unwrap(),
            format!("---\nhedgedoc: {note_url}\n---\n# Plan\n")
        );
        let anonymous = HedgeDocClient::for_profile(&url, &profile(), None).unwrap();
        assert_eq!(
            anonymous.identity(note_id).unwrap_err().code(),
            Some("remote_forbidden"),
            "the new note is private"
        );
        assert!(run()
            .actions
            .iter()
            .all(|action| action.kind == HedgeDocActionKind::Unchanged));
    }
}
