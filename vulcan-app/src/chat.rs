//! Transport-neutral chat bot commands.
//!
//! A chat adapter (the daemon's Telegram service) turns an incoming message
//! into a [`ChatCommand`] with [`parse_chat_message`], runs it against one
//! vault with [`run_chat_command`], and renders the [`ChatReply`]. Buttons
//! carry a [`ChatAction`] that the adapter keeps on its side and hands to
//! [`run_chat_action`] when pressed. Nothing here knows the chat platform,
//! and every write goes through the same workflows, permission checks,
//! cache refresh, and auto-commit as the CLI.

use crate::commit::AutoCommitPolicy;
use crate::execution::MutationGate;
use crate::mcp_protocol::{McpMethodError, McpNoteAppendArgs, McpTaskCreateArgs};
use crate::notes::{read_note, NoteGetOptions, NoteReadMode};
use crate::scan::{refresh_cache_for_paths, refresh_cache_incrementally};
use crate::tasks::{
    apply_task_add_with_guard, build_task_reminders_report_with_guard,
    build_tasks_query_result_with_guard, ReminderTimezone, TaskAddRequest,
};
use crate::AppError;
use jiff::civil::{Date, Time};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use vulcan_core::config::{BotCaptureTarget, BotTaskTarget};
use vulcan_core::expression::functions::parse_date_like_string;
use vulcan_core::search::{search_vault_with_filter, SearchQuery};
use vulcan_core::tasks::inline_task_title;
use vulcan_core::{
    load_vault_config, DataviewJsRenderPolicy, PermissionGuard, ProfilePermissionGuard, VaultPaths,
    Verbosity,
};

/// The most rows a list reply shows.
pub const CHAT_LIST_LIMIT: usize = 15;
/// The most search hits a reply shows.
pub const CHAT_SEARCH_LIMIT: usize = 8;
/// Longest text sent inline; longer notes are sent as a document.
pub const CHAT_INLINE_TEXT_LIMIT: usize = 3500;

/// The bot's commands, for help text and the platform's command menu.
pub const CHAT_COMMANDS: &[(&str, &str)] = &[
    ("task", "Create a task, e.g. /task call Anna tomorrow 10:00"),
    ("daily", "Append a line to today's daily note"),
    ("qa", "Run a QuickAdd choice, e.g. /qa Journal slept well"),
    ("agenda", "Your day across vaults, e.g. /agenda tomorrow"),
    ("today", "Open tasks due or scheduled up to today"),
    ("due", "Open tasks due within N days, e.g. /due 7"),
    ("reminders", "Upcoming reminders, e.g. /reminders 2d"),
    ("find", "Search the vault"),
    ("note", "Show a note by path or title"),
    (
        "meetings",
        "Today's calendar events, with buttons that create their meeting notes",
    ),
    (
        "post",
        "Message the hub, e.g. /post @dispatcher look at the build",
    ),
    ("inbox", "Unread hub threads (with text: capture it)"),
    ("hub", "Unread hub messages and questions in each vault"),
    (
        "asks",
        "Asks waiting for you in every vault, with their cards",
    ),
    ("unmute", "Lift hub mutes"),
    ("vault", "Show or switch the active vault"),
    ("undo", "Revert the last capture from this chat"),
    ("help", "List commands"),
];

/// One parsed chat message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatCommand {
    /// Plain text: capture it to `bot.default_capture`.
    Capture {
        text: String,
    },
    Daily {
        text: String,
    },
    Task {
        text: String,
    },
    /// Run the `QuickAdd` choice named at the start of `input`; list the
    /// choices when `input` is empty.
    QuickAdd {
        input: String,
    },
    Today,
    Due {
        days: u32,
    },
    Reminders {
        window: String,
    },
    Find {
        query: String,
    },
    Note {
        reference: String,
    },
    /// Today's events from the readable calendar sources.
    Meetings,
    /// The agenda of every vault of the user for the day `day` names
    /// (today when empty); handled by the adapter, which knows the vaults.
    Agenda {
        day: String,
    },
    /// Post to the hub (`docs/specs/chat-interface.md` §4.2–4.3): no
    /// address lists the addresses; an address without text asks for the
    /// message. Handled by the adapter, which knows the person.
    Post {
        address: Option<String>,
        text: String,
    },
    /// The person's unread hub threads; handled by the adapter.
    HubInbox,
    /// One line per vault about the hub; handled by the adapter.
    Hub,
    /// The asks waiting for the person in every vault.
    HubAsks,
    /// The chat's hub mutes, each with a button that lifts it; handled by
    /// the adapter, which keeps them.
    HubUnmute,
    /// Handled by the adapter, which owns the chat's active vault.
    Vault {
        name: Option<String>,
    },
    /// Handled by the adapter, which keeps each chat's last capture; it
    /// runs [`run_chat_undo`].
    Undo,
    Help,
    /// A known command given without its required argument.
    Usage {
        command: &'static str,
    },
    Unknown {
        command: String,
    },
    Empty,
}

impl ChatCommand {
    /// Whether the command may write to the vault.
    #[must_use]
    pub fn writes(&self) -> bool {
        matches!(
            self,
            Self::Capture { .. } | Self::Daily { .. } | Self::Task { .. } | Self::Undo
        ) || matches!(self, Self::QuickAdd { input } if !input.is_empty())
    }
}

/// Parse a chat message. `/command@BotName args` is accepted as sent in group
/// menus; commands are case-insensitive.
#[must_use]
pub fn parse_chat_message(text: &str) -> ChatCommand {
    let text = text.trim();
    if text.is_empty() {
        return ChatCommand::Empty;
    }
    let Some(rest) = text.strip_prefix('/') else {
        return ChatCommand::Capture {
            text: text.to_string(),
        };
    };
    let (head, args) = rest
        .split_once(char::is_whitespace)
        .map_or((rest, ""), |(head, args)| (head, args.trim()));
    let command = head
        .split_once('@')
        .map_or(head, |(command, _)| command)
        .to_ascii_lowercase();
    let required = |name: &'static str, build: fn(String) -> ChatCommand| {
        if args.is_empty() {
            ChatCommand::Usage { command: name }
        } else {
            build(args.to_string())
        }
    };
    match command.as_str() {
        "start" | "help" => ChatCommand::Help,
        "task" | "t" => required("task", |text| ChatCommand::Task { text }),
        "daily" | "d" => required("daily", |text| ChatCommand::Daily { text }),
        "qa" | "quickadd" => ChatCommand::QuickAdd {
            input: args.to_string(),
        },
        "capture" | "c" => required("capture", |text| ChatCommand::Capture { text }),
        // `/inbox <text>` captures, as before; alone it lists hub threads.
        "inbox" if args.is_empty() => ChatCommand::HubInbox,
        "inbox" => ChatCommand::Capture {
            text: args.to_string(),
        },
        "hub" => ChatCommand::Hub,
        "asks" => ChatCommand::HubAsks,
        "unmute" => ChatCommand::HubUnmute,
        "post" | "p" => {
            let (address, text) = args
                .split_once(char::is_whitespace)
                .map_or((args, ""), |(address, text)| (address, text.trim()));
            ChatCommand::Post {
                address: (!address.is_empty()).then(|| address.to_string()),
                text: text.to_string(),
            }
        }
        "today" => ChatCommand::Today,
        "agenda" | "a" => ChatCommand::Agenda {
            day: args.to_string(),
        },
        "due" => match args.trim_end_matches('d') {
            "" => ChatCommand::Due { days: 7 },
            days => days
                .parse::<u32>()
                .ok()
                .filter(|days| *days <= 366)
                .map_or(ChatCommand::Usage { command: "due" }, |days| {
                    ChatCommand::Due { days }
                }),
        },
        "reminders" | "r" => ChatCommand::Reminders {
            window: if args.is_empty() {
                "24h".to_string()
            } else {
                args.to_string()
            },
        },
        "find" | "search" | "f" => required("find", |query| ChatCommand::Find { query }),
        "note" | "n" => required("note", |reference| ChatCommand::Note { reference }),
        "meetings" | "meeting" | "events" => ChatCommand::Meetings,
        "undo" => ChatCommand::Undo,
        "vault" | "v" => ChatCommand::Vault {
            name: (!args.is_empty()).then(|| args.to_string()),
        },
        _ => ChatCommand::Unknown { command },
    }
}

/// The help text listing every command.
#[must_use]
pub fn chat_help_text() -> String {
    let mut text = String::from("Send any text to capture it. Commands:\n");
    for (command, description) in CHAT_COMMANDS {
        let _ = writeln!(text, "/{command} - {description}");
    }
    text.trim_end().to_string()
}

/// The usage line of a command given without its argument.
#[must_use]
pub fn chat_usage_text(command: &str) -> String {
    match command {
        "task" => "Usage: /task <what> [when], e.g. /task call Anna tomorrow 10:00".to_string(),
        "daily" => "Usage: /daily <text>".to_string(),
        "capture" => "Usage: /capture <text>".to_string(),
        "due" => "Usage: /due [days], e.g. /due 7".to_string(),
        "find" => "Usage: /find <words>".to_string(),
        "note" => "Usage: /note <path or title>".to_string(),
        other => format!("Usage: /{other}"),
    }
}

/// What a button does when pressed. The adapter stores it and passes it
/// back; it is never decoded from untrusted callback payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatAction {
    /// Complete a task (`path:line` or a `TaskNotes` path), as `tasks complete`.
    CompleteTask { task: String, title: String },
    /// Send a note.
    ShowNote { path: String },
    /// Create the meeting note for an event (one occurrence when set).
    MeetingNote {
        source: String,
        uid: String,
        occurrence: Option<String>,
        title: String,
    },
    /// Revert the capture whose undo record has this [`chat_undo_id`], if it
    /// is still the chat's latest. Handled by the adapter, which keeps the
    /// undo record.
    UndoCapture { id: String },
    /// Ask for a message to this hub address (a `ForceReply` prompt).
    HubCompose { address: String },
    /// Ask for an answer to this post's question.
    HubAnswer { thread: String, post: String },
    /// Show a thread's newest posts.
    HubRead { thread: String },
    /// Move the person's hub read position to this position.
    HubMarkRead { through: u64 },
    /// Offer to mute a delivered post's thread or sender.
    HubMuteMenu {
        thread: String,
        title: String,
        sender: String,
        sender_display: String,
    },
    /// Stop delivering a thread's posts (`thread`) or a sender's (`sender`,
    /// a grant name) to this chat for a while.
    HubMute {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender: Option<String>,
        label: String,
    },
    /// Lift a mute.
    HubUnmute {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender: Option<String>,
    },
    /// Offer times to send a delivered post again.
    HubRemindMenu { thread: String, position: u64 },
    /// Send the post at `position` again after `delay` (`1h`, `3h` or
    /// `tomorrow`), and shorten the message `message_id` to a stub.
    HubRemind {
        thread: String,
        position: u64,
        message_id: i64,
        delay: String,
    },
    /// Post a voice message's transcript, with the stored recording
    /// (`sha256:<hex>`) attached, in reply to `post`.
    HubVoicePost {
        thread: String,
        post: String,
        transcript: String,
        recording: String,
    },
    /// Drop a transcribed voice message without posting it.
    HubVoiceDiscard,
    /// Answer the question at `position` with one of its choices, after a
    /// short wait in which it can be undone.
    HubChoose {
        thread: String,
        post: String,
        position: u64,
        choice: String,
    },
    /// Call off a choice still waiting to be posted.
    HubChooseUndo,
    /// Answer an ask with one of its buttons, at once
    /// (`docs/specs/hub-attention.md` §7.2); Undo takes it back.
    HubAskAnswer {
        ask: String,
        thread: String,
        position: u64,
        choice: String,
    },
    /// Take an answer back within its 5 seconds.
    HubAskRetract {
        ask: String,
        thread: String,
        position: u64,
    },
    /// Send the ask's card again in an hour.
    HubAskSnooze { thread: String, position: u64 },
    /// Send the card of a pending ask again, at the bottom of the chat.
    HubAskResend {
        ask: String,
        thread: String,
        position: u64,
    },
}

const VALIDATION_PREFIX: &str = "mdbase validation rejected the managed note write: ";

/// A failed request worded for a chat reader. A rejected note write names
/// the note and field; only problems the write introduces reject it, so the
/// reply points at the command's input rather than the note. Other errors
/// keep their message.
pub fn chat_error_text(error: &impl std::fmt::Display) -> String {
    let message = error.to_string();
    let Some((_, details)) = message.split_once(VALIDATION_PREFIX) else {
        return format!("Error: {message}");
    };
    // The CLI advice about raw repair is not something to do from a chat.
    let details = details
        .split("; use explicit raw repair")
        .next()
        .unwrap_or(details);
    let problems = details
        .split("; ")
        .map(|problem| format!("• {problem}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Not saved: this change would break the note's schema, so nothing was written.\n{problems}\n\
         Problems the note already had do not block a change, so the value above came from \
         this command: check what you sent. If it looks right, Vulcan wrote it wrongly; \
         please report it."
    )
}

/// A short, stable id of an undo record, so an Undo button only reverts the
/// capture it was sent with.
#[must_use]
pub fn chat_undo_id(undo: &[ChatUndo]) -> String {
    let mut hasher = blake3::Hasher::new();
    for entry in undo {
        hasher.update(entry.path.as_bytes());
        hasher.update(&[0]);
        hasher.update(entry.after_hash.as_bytes());
        hasher.update(&[0]);
    }
    hasher.finalize().to_hex()[..16].to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatButton {
    pub label: String,
    pub action: ChatAction,
}

/// A file to send instead of, or beside, the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatDocument {
    pub file_name: String,
    pub content: String,
}

/// A reply: plain text, one button per row, and an optional document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChatReply {
    pub text: String,
    pub buttons: Vec<ChatButton>,
    pub document: Option<ChatDocument>,
    /// Vault-relative paths this command wrote.
    pub changed_paths: Vec<String>,
    /// How to revert this command's writes with [`run_chat_undo`]; empty
    /// when it wrote nothing or cannot be undone. The adapter keeps it for
    /// the chat's `/undo`.
    pub undo: Vec<ChatUndo>,
    /// What a reply to this message acts on: the adapter records it with
    /// the sent message's id.
    pub reply_target: Option<ChatReplyTarget>,
}

/// What replying to a bot message with a time does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatReplyTarget {
    /// Reschedule this task (`path` or `path:line`).
    Task { task: String },
    /// Snooze the reminder in this ledger row (a "Later…" prompt).
    Reminder { row: i64 },
    /// Post the reply in this hub thread, answering this post.
    HubPost { thread: String, post: String },
    /// Start a thread to this hub address with the reply.
    HubCompose { address: String },
}

/// The hint shown when a reply is not a time.
pub const CHAT_WHEN_HINT: &str = "Reply with a time, e.g. in 2h, 15:00, or tomorrow 9:00.";

/// One file as a capture left it: restore `before` (or remove the file
/// when it did not exist) while its content still hashes to `after_hash`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatUndo {
    pub path: String,
    pub before: Option<String>,
    pub after_hash: String,
}

/// Notes larger than this are not kept for `/undo`.
const UNDO_LIMIT_BYTES: usize = 1024 * 1024;

/// What a file held before a write.
enum Prior {
    Absent,
    Content(String),
}

/// The content of `path` before a write, for undo; `None` when it is too
/// large to keep or unreadable.
fn undo_before(paths: &VaultPaths, path: &str) -> Option<Prior> {
    match crate::notes::read_note_for_update(paths, path) {
        Ok(Some(text)) if text.len() > UNDO_LIMIT_BYTES => None,
        Ok(Some(text)) => Some(Prior::Content(text)),
        Ok(None) => Some(Prior::Absent),
        Err(_) => None,
    }
}

/// The undo entry for `path` after a write, given what it held before.
fn undo_after(paths: &VaultPaths, path: &str, before: Option<Prior>) -> Option<ChatUndo> {
    let bytes =
        vulcan_core::paths::secure_read(paths.vault_root(), std::path::Path::new(path)).ok()?;
    Some(ChatUndo {
        path: path.to_string(),
        before: match before? {
            Prior::Absent => None,
            Prior::Content(text) => Some(text),
        },
        after_hash: blake3::hash(&bytes).to_hex().to_string(),
    })
}

impl ChatReply {
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
}

/// The vault a command runs against and the authority it runs with.
pub struct ChatVault<'a> {
    pub paths: &'a VaultPaths,
    pub guard: &'a ProfilePermissionGuard,
    /// The permission profile name recorded in auto-commits.
    pub profile: &'a str,
    /// Held around every write: the daemon's per-vault mutation permit.
    pub gate: &'a dyn MutationGate,
    /// Today in the vault's reminder timezone.
    pub today: Date,
}

/// Run a vault command. [`ChatCommand::Vault`], [`ChatCommand::Help`],
/// usage, and unknown commands are the adapter's.
pub fn run_chat_command(
    vault: &ChatVault<'_>,
    command: &ChatCommand,
) -> Result<ChatReply, AppError> {
    match command {
        ChatCommand::Capture { text } => capture(vault, text),
        ChatCommand::Daily { text } => append_daily(vault, text),
        ChatCommand::Task { text } => create_task(vault, text),
        ChatCommand::QuickAdd { input } => quickadd(vault, input),
        ChatCommand::Today => due_tasks(vault, 0),
        ChatCommand::Due { days } => due_tasks(vault, *days),
        ChatCommand::Reminders { window } => reminders(vault, window),
        ChatCommand::Find { query } => find(vault, query),
        ChatCommand::Note { reference } => show_note(vault, reference),
        ChatCommand::Meetings => meetings(vault),
        ChatCommand::Help => Ok(ChatReply::text(chat_help_text())),
        ChatCommand::Usage { command } => Ok(ChatReply::text(chat_usage_text(command))),
        ChatCommand::Vault { .. }
        | ChatCommand::Post { .. }
        | ChatCommand::HubInbox
        | ChatCommand::Hub
        | ChatCommand::HubAsks
        | ChatCommand::HubUnmute
        | ChatCommand::Agenda { .. }
        | ChatCommand::Undo
        | ChatCommand::Unknown { .. }
        | ChatCommand::Empty => Err(AppError::operation(
            "this command is handled by the chat adapter",
        )),
    }
}

/// Revert a capture: every file must still be exactly as the capture
/// left it, or nothing is changed. A note an mdbase collection manages is
/// restored through a validated mdbase write, like the capture itself.
pub fn run_chat_undo(vault: &ChatVault<'_>, undo: &[ChatUndo]) -> Result<ChatReply, AppError> {
    if undo.is_empty() {
        return Ok(ChatReply::text("Nothing to undo."));
    }
    let root = vault.paths.vault_root();
    let changed = with_write(vault, || {
        let mut current = Vec::with_capacity(undo.len());
        for entry in undo {
            vault
                .guard
                .check_write_path(&entry.path)
                .map_err(AppError::operation)?;
            match vulcan_core::paths::secure_read(root, std::path::Path::new(&entry.path)) {
                Ok(bytes) if blake3::hash(&bytes).to_hex().as_str() == entry.after_hash => {
                    current.push(bytes);
                }
                _ => return Ok(Err(entry.path.clone())),
            }
        }
        // Each write below checks the file still holds `now` under the
        // write lock, so a change after this point fails rather than being
        // overwritten.
        for (entry, now) in undo.iter().zip(&current) {
            restore_undo_entry(vault, entry, now)?;
        }
        let changed = undo
            .iter()
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>();
        Ok(Ok(changed))
    })?;
    match changed {
        Ok(changed) => {
            finish_write(vault, "bot-undo", &changed)?;
            Ok(ChatReply {
                text: format!("Undone: {}", changed.join(", ")),
                changed_paths: changed,
                ..ChatReply::default()
            })
        }
        Err(path) => Ok(ChatReply::text(format!(
            "{path} changed since the capture; nothing was undone."
        ))),
    }
}

/// Put one file back as `entry` recorded it, given what it holds `now`.
/// A note an mdbase collection manages goes through a validated mdbase
/// write; any other file is replaced or removed while it still holds `now`.
fn restore_undo_entry(vault: &ChatVault<'_>, entry: &ChatUndo, now: &[u8]) -> Result<(), AppError> {
    let profile = Some(vault.profile);
    let root = vault.paths.vault_root();
    let path = std::path::Path::new(&entry.path);
    if !crate::notes::note_path_is_mdbase_managed(vault.paths, &entry.path, profile)? {
        let _lock = vulcan_core::write_lock::acquire_write_lock(vault.paths)
            .map_err(AppError::operation)?;
        if vulcan_core::paths::secure_read(root, path).ok().as_deref() != Some(now) {
            return Err(AppError::operation(format!(
                "{} changed during undo; nothing more was undone",
                entry.path
            )));
        }
        return match &entry.before {
            Some(before) => vulcan_core::paths::secure_replace(root, path, before),
            None => vulcan_core::paths::secure_remove(root, path),
        }
        .map_err(AppError::operation);
    }
    let now = std::str::from_utf8(now).map_err(AppError::operation)?;
    if let Some(before) = &entry.before {
        crate::notes::write_note_content(
            vault.paths,
            &entry.path,
            Some(now),
            before,
            "undo",
            profile,
            Verbosity::Quiet,
        )
        .map(|_| ())
    } else {
        let deleted = crate::notes::apply_mdbase_note_change(
            vault.paths,
            &crate::mdbase::MdbaseManagedNoteWriteRequest {
                path: &entry.path,
                before: Some(now),
                after: None,
                operation: crate::mdbase::MdbaseWriteOperation::Delete,
                mode: crate::mdbase::MdbaseManagedWriteMode::Validated,
                dry_run: false,
                permission_profile: profile,
                verbosity: Verbosity::Quiet,
            },
        )?;
        if deleted {
            Ok(())
        } else {
            Err(AppError::operation(
                "mdbase collection changed during undo; retry the operation",
            ))
        }
    }
}

/// A file sent to the bot: a photo, document, or voice message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatAttachment {
    /// The sender's file name, or a generated one such as
    /// `photo-20261107-101500.jpg`. It is sanitized before use.
    pub file_name: String,
    pub bytes: Vec<u8>,
    /// Text sent with the file, captured beside the embed.
    pub caption: Option<String>,
}

/// Save an attachment under `bot.attachment_folder` and capture an embed
/// of it, with its caption, to the default capture target.
pub fn run_chat_attachment(
    vault: &ChatVault<'_>,
    attachment: &ChatAttachment,
) -> Result<ChatReply, AppError> {
    let config = load_vault_config(vault.paths).config;
    let folder = match config.bot.attachment_folder.trim() {
        "" | "." | "./" => String::new(),
        folder => vulcan_core::paths::normalize_relative_input_path(
            folder,
            vulcan_core::paths::RelativePathOptions {
                expected_extension: None,
                append_extension_if_missing: false,
            },
        )
        .map_err(|_| {
            AppError::operation(format!(
                "bot.attachment_folder must be a folder inside the vault: {folder}"
            ))
        })?,
    };
    let name = sanitize_file_name(&attachment.file_name);
    let path = with_write(vault, || {
        let root = vault.paths.vault_root();
        let (stem, extension) = name
            .rsplit_once('.')
            .map_or((name.as_str(), String::new()), |(stem, extension)| {
                (stem, format!(".{extension}"))
            });
        let path = (0..100)
            .map(|attempt| {
                let file = if attempt == 0 {
                    name.clone()
                } else {
                    format!("{stem}-{attempt}{extension}")
                };
                if folder.is_empty() {
                    file
                } else {
                    format!("{folder}/{file}")
                }
            })
            .find(|path| !root.join(path).exists())
            .ok_or_else(|| AppError::operation("could not find a free attachment file name"))?;
        vault
            .guard
            .check_write_path(&path)
            .map_err(AppError::operation)?;
        // A Markdown file sent into an mdbase collection becomes a record,
        // created through a validated mdbase write.
        if crate::notes::note_path_is_mdbase_managed(vault.paths, &path, Some(vault.profile))? {
            let text = std::str::from_utf8(&attachment.bytes).map_err(|_| {
                AppError::operation(format!(
                    "{path} would be an mdbase record, but the file is not UTF-8 text"
                ))
            })?;
            crate::notes::write_note_content(
                vault.paths,
                &path,
                None,
                text,
                "bot-attachment",
                Some(vault.profile),
                Verbosity::Quiet,
            )?;
        } else {
            vulcan_core::paths::secure_create_atomic(
                root,
                std::path::Path::new(&path),
                &attachment.bytes,
            )
            .map_err(AppError::operation)?;
        }
        finish_write(vault, "bot-attachment", std::slice::from_ref(&path))?;
        Ok(path)
    })?;
    // Hash the file as written: an mdbase create may have added defaults.
    let saved = undo_after(vault.paths, &path, Some(Prior::Absent)).unwrap_or_else(|| ChatUndo {
        path: path.clone(),
        before: None,
        after_hash: blake3::hash(&attachment.bytes).to_hex().to_string(),
    });
    let embed = format!("![[{path}]]");
    let text = match attachment.caption.as_deref().map(str::trim) {
        Some(caption) if !caption.is_empty() => format!("{caption} {embed}"),
        _ => embed,
    };
    let mut reply = capture(vault, &text)?;
    reply.text = format!("Saved {path}\n{}", reply.text);
    reply.changed_paths.insert(0, path);
    // Undo removes the file only together with the capture that embeds it.
    if !reply.undo.is_empty() {
        reply.undo.insert(0, saved);
    }
    Ok(reply)
}

/// A file name safe on every platform: letters, digits, `.`, `-`, and `_`,
/// at most 100 characters, never hidden or empty.
fn sanitize_file_name(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut clean = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect::<String>();
    clean = clean.trim_start_matches(['.', '-']).to_string();
    if clean.chars().count() > 100 {
        let extension = clean
            .rsplit_once('.')
            .map_or_default(|(_, extension)| extension.chars().take(10).collect::<String>());
        let stem = clean.chars().take(88).collect::<String>();
        clean = if extension.is_empty() {
            stem
        } else {
            format!("{stem}.{extension}")
        };
    }
    if clean.is_empty() || clean.starts_with('.') {
        format!("file{clean}")
    } else {
        clean
    }
}

/// Run a pressed button's action.
pub fn run_chat_action(vault: &ChatVault<'_>, action: &ChatAction) -> Result<ChatReply, AppError> {
    match action {
        ChatAction::CompleteTask { task, title } => {
            let report = with_write(vault, || {
                crate::mcp_tasks::task_complete(
                    vault.paths,
                    vault.guard,
                    vault.profile,
                    crate::mcp_protocol::McpTaskCompleteArgs {
                        task: task.clone(),
                        date: Some(vault.today.to_string()),
                        dry_run: false,
                        no_commit: false,
                    },
                )
                .map_err(mcp_error)
            })?;
            let mut reply = ChatReply::text(format!("Done: {title}"));
            reply.changed_paths = report.changed_paths;
            Ok(reply)
        }
        ChatAction::ShowNote { path } => show_note(vault, path),
        ChatAction::MeetingNote {
            source,
            uid,
            occurrence,
            title,
        } => {
            let path = with_write(vault, || {
                let config = load_vault_config(vault.paths).config;
                let plan = crate::pim::meeting::plan_meeting_note(
                    vault.paths,
                    &config,
                    vault.guard,
                    uid,
                    Some(source),
                    occurrence.as_deref(),
                    None,
                )?;
                vault
                    .guard
                    .check_write_path(&plan.path)
                    .map_err(AppError::operation)?;
                let report = crate::pim::meeting::create_meeting_note(
                    vault.paths,
                    &plan,
                    Some(vault.profile),
                )?;
                finish_write(vault, "meeting-note", &report.changed_paths)?;
                Ok(plan.path)
            })?;
            let mut reply = ChatReply::text(format!("Created the note for {title}: {path}"));
            reply.changed_paths = vec![path.clone()];
            reply.buttons.push(ChatButton {
                label: "Open".to_string(),
                action: ChatAction::ShowNote { path },
            });
            Ok(reply)
        }
        ChatAction::UndoCapture { .. } => Err(AppError::operation(
            "undo buttons are handled by the chat adapter",
        )),
        ChatAction::HubCompose { .. }
        | ChatAction::HubAnswer { .. }
        | ChatAction::HubRead { .. }
        | ChatAction::HubMarkRead { .. }
        | ChatAction::HubMuteMenu { .. }
        | ChatAction::HubMute { .. }
        | ChatAction::HubUnmute { .. }
        | ChatAction::HubRemindMenu { .. }
        | ChatAction::HubRemind { .. }
        | ChatAction::HubVoicePost { .. }
        | ChatAction::HubVoiceDiscard
        | ChatAction::HubChoose { .. }
        | ChatAction::HubChooseUndo
        | ChatAction::HubAskAnswer { .. }
        | ChatAction::HubAskRetract { .. }
        | ChatAction::HubAskSnooze { .. }
        | ChatAction::HubAskResend { .. } => Err(AppError::operation(
            "hub buttons are handled by the chat adapter",
        )),
    }
}

/// Move `task` to the time in `text`, a reply to the message that created
/// it. A `TaskNotes` task keeps its date field: `scheduled` when it has only
/// that, `due` otherwise; an inline task moves its due date.
pub fn run_chat_reschedule(
    vault: &ChatVault<'_>,
    task: &str,
    text: &str,
    now_ms: i64,
) -> Result<ChatReply, AppError> {
    let config = load_vault_config(vault.paths).config;
    let timezone = ReminderTimezone::from_config(&config.tasks.reminders)?;
    let Some(when) = when::parse_chat_when(text, &config.tasknotes, &timezone, now_ms) else {
        return Ok(ChatReply::text(CHAT_WHEN_HINT));
    };
    let value = match when {
        when::ChatWhen::At(at) => at.strftime("%Y-%m-%dT%H:%M").to_string(),
        when::ChatWhen::Day(day) => day.to_string(),
    };
    let shown =
        crate::tasks::build_task_show_report_with_guard(vault.paths, task, vault.guard).ok();
    let report = with_write(vault, || {
        let report = match &shown {
            Some(note) if note.scheduled.is_some() && note.due.is_none() => {
                crate::tasks::apply_task_set_with_guard(
                    vault.paths,
                    &crate::tasks::TaskSetRequest {
                        task: task.to_string(),
                        fields: vec![crate::tasks::TaskFieldAssignment::from_cli(
                            "scheduled",
                            &value,
                        )],
                        expected_hash: None,
                        dry_run: false,
                    },
                    Some(vault.guard),
                )?
            }
            _ => crate::tasks::apply_task_reschedule_with_guard(
                vault.paths,
                &crate::tasks::TaskRescheduleRequest {
                    task: task.to_string(),
                    due: value.clone(),
                    dry_run: false,
                },
                Some(vault.guard),
            )?,
        };
        finish_write(vault, "bot-reschedule", &report.changed_paths)?;
        Ok(report)
    })?;
    let field = match &shown {
        Some(note) if note.scheduled.is_some() && note.due.is_none() => "Scheduled",
        _ => "Due",
    };
    let title = shown.map_or_else(|| task.to_string(), |note| note.title);
    let mut lines = vec![format!(
        "Moved: {title}\n{field}: {}",
        friendly_task_date(&value, vault.today)
    )];
    if shown_has_reminders(vault, task) {
        lines.extend(task_reminder_lines(vault, task));
    }
    Ok(ChatReply {
        text: lines.join("\n"),
        changed_paths: report.changed_paths,
        reply_target: Some(ChatReplyTarget::Task {
            task: task.to_string(),
        }),
        ..ChatReply::default()
    })
}

fn shown_has_reminders(vault: &ChatVault<'_>, task: &str) -> bool {
    crate::tasks::build_task_show_report_with_guard(vault.paths, task, vault.guard)
        .is_ok_and(|note| !note.reminders.is_empty())
}

/// Hold the vault's mutation permit around a write, after finishing any
/// interrupted mdbase write, as the CLI does before each command.
fn with_write<T>(
    vault: &ChatVault<'_>,
    write: impl FnOnce() -> Result<T, AppError>,
) -> Result<T, AppError> {
    let _permit = vault.gate.enter()?;
    let _ = crate::mdbase::recover_interrupted_mdbase_write_with_guard(vault.paths, vault.guard);
    write()
}

fn finish_write(vault: &ChatVault<'_>, action: &str, changed: &[String]) -> Result<(), AppError> {
    if changed.is_empty() {
        return Ok(());
    }
    refresh_cache_for_paths(vault.paths, changed)?;
    AutoCommitPolicy::for_mutation(vault.paths, false)
        .commit(
            vault.paths,
            action,
            changed,
            Some(vault.profile),
            Verbosity::Quiet,
        )
        .map(|_| ())
        .map_err(AppError::operation)
}

/// Reads see the vault as it is on disk: a cheap freshness proof, else an
/// incremental scan.
pub(crate) fn ensure_fresh(vault: &ChatVault<'_>) -> Result<(), AppError> {
    if matches!(
        vulcan_core::prove_note_store_fresh(vault.paths),
        Ok(vulcan_core::NoteStoreFreshness::Fresh)
    ) {
        return Ok(());
    }
    refresh_cache_incrementally(vault.paths).map(|_| ())
}

fn capture(vault: &ChatVault<'_>, text: &str) -> Result<ChatReply, AppError> {
    let linked = links::link_with_title(vault, text);
    let text = linked.as_deref().unwrap_or(text);
    match load_vault_config(vault.paths).config.bot.default_capture {
        BotCaptureTarget::Inbox => capture_inbox(vault, text),
        BotCaptureTarget::Daily => append_daily(vault, text),
    }
}

fn capture_inbox(vault: &ChatVault<'_>, text: &str) -> Result<ChatReply, AppError> {
    let (path, undo) = with_write(vault, || {
        let inbox = crate::inbox::inbox_path(&load_vault_config(vault.paths).config.inbox)?;
        vault
            .guard
            .check_write_path(&inbox)
            .map_err(AppError::operation)?;
        let before = undo_before(vault.paths, &inbox);
        let path = crate::inbox::write_inbox_capture(
            vault.paths,
            text,
            Some(vault.profile),
            Verbosity::Quiet,
        )?;
        let undo = (path == inbox)
            .then(|| undo_after(vault.paths, &path, before))
            .flatten();
        finish_write(vault, "bot-capture", std::slice::from_ref(&path))?;
        Ok((path, undo))
    })?;
    Ok(ChatReply {
        text: format!("Captured to {path}"),
        changed_paths: vec![path],
        undo: undo.into_iter().collect(),
        ..ChatReply::default()
    })
}

fn append_daily(vault: &ChatVault<'_>, text: &str) -> Result<ChatReply, AppError> {
    let date = vault.today.to_string();
    let config = load_vault_config(vault.paths).config;
    let expected =
        vulcan_core::periodic::expected_periodic_note_path(&config.periodic, "daily", &date);
    let entry = render_daily_capture(&config, expected.as_deref().unwrap_or_default(), text);
    let heading = config.bot.daily_heading.clone();
    let (report, undo) = with_write(vault, || {
        let before = expected
            .as_deref()
            .and_then(|path| undo_before(vault.paths, path));
        crate::mcp_notes::note_append(
            vault.paths,
            vault.guard,
            vault.profile,
            McpNoteAppendArgs {
                note: None,
                text: entry.clone(),
                mode: None,
                heading: heading.clone(),
                periodic: Some("daily".to_string()),
                date: Some(date.clone()),
                vars: BTreeMap::new(),
                check: false,
                dry_run: false,
                no_commit: false,
                expected_hash: None,
                idempotency_key: None,
            },
        )
        .map_err(mcp_error)
        .map(|report| {
            let undo = (expected.as_deref() == Some(report.path.as_str()))
                .then(|| undo_after(vault.paths, &report.path, before))
                .flatten();
            (report, undo)
        })
    })?;
    Ok(ChatReply {
        text: format!("Added to {}", report.path),
        changed_paths: vec![report.path],
        undo: undo.into_iter().collect(),
        ..ChatReply::default()
    })
}

/// A daily capture as `bot.daily_format` renders it, with times on the
/// vault's reminder-timezone wall clock (the clock `vault.today` follows).
fn render_daily_capture(config: &vulcan_core::VaultConfig, path: &str, text: &str) -> String {
    let now = vulcan_core::current_utc_timestamp_ms();
    let timezone = crate::tasks::reminders::ReminderTimezone::from_config(&config.tasks.reminders)
        .unwrap_or_else(|_| crate::tasks::reminders::ReminderTimezone::local());
    let wall = timezone.wall_clock_ms(now);
    let timestamp = crate::templates::TemplateTimestamp::from_wall_millis(wall, wall - now);
    let mut variables = crate::templates::template_variables_for_path(path, timestamp);
    // `{time}` is the clock time a reader expects in a note, as `{{time}}`
    // renders it in templates; `{datetime}` keeps the full timestamp.
    variables.time = timestamp.format_obsidian(config.templates.time_format.trim());
    crate::inbox::render_inbox_entry(&config.bot.daily_format, text, &variables)
}

fn quickadd(vault: &ChatVault<'_>, input: &str) -> Result<ChatReply, AppError> {
    use crate::quickadd::{
        match_quickadd_choice, quickadd_choices, quickadd_target_path, run_quickadd_choice,
        QuickAddChoice,
    };
    let choices = quickadd_choices(&load_vault_config(vault.paths).config);
    let list = || {
        if choices.is_empty() {
            return "No QuickAdd choices are configured. Import them with `vulcan config import quickadd`.".to_string();
        }
        let mut text = String::from("QuickAdd choices:\n");
        for choice in &choices {
            let kind = match choice {
                QuickAddChoice::Capture(_) => "capture",
                QuickAddChoice::Template(_) => "new note",
            };
            let _ = writeln!(text, "• {} ({kind})", choice.name());
        }
        text.push_str("Send /qa <choice> <text>.");
        text
    };
    if input.trim().is_empty() {
        return Ok(ChatReply::text(list()));
    }
    let Some((choice, value)) = match_quickadd_choice(&choices, input) else {
        return Ok(ChatReply::text(format!(
            "No QuickAdd choice matches.\n{}",
            list()
        )));
    };
    let (report, undo) = with_write(vault, || {
        let target = quickadd_target_path(vault.paths, choice, &value)?;
        let before = undo_before(vault.paths, &target);
        let report = run_quickadd_choice(vault.paths, vault.guard, vault.profile, choice, &value)?;
        let undo = (report.path == target && report.changed_paths == [target.clone()])
            .then(|| undo_after(vault.paths, &report.path, before))
            .flatten();
        Ok((report, undo))
    })?;
    let verb = if report.created {
        "Created"
    } else {
        "Added to"
    };
    Ok(ChatReply {
        text: format!("{verb} {} ({})", report.path, report.choice),
        changed_paths: report.changed_paths,
        undo: undo.into_iter().collect(),
        ..ChatReply::default()
    })
}

fn create_task(vault: &ChatVault<'_>, text: &str) -> Result<ChatReply, AppError> {
    match load_vault_config(vault.paths).config.bot.task_target {
        BotTaskTarget::Tasknotes => {
            let report = with_write(vault, || {
                let report = apply_task_add_with_guard(
                    vault.paths,
                    &TaskAddRequest {
                        text: text.to_string(),
                        no_nlp: false,
                        status: None,
                        priority: None,
                        due: None,
                        scheduled: None,
                        contexts: Vec::new(),
                        projects: Vec::new(),
                        tags: Vec::new(),
                        template: None,
                        reminders: Vec::new(),
                        blocked_by: Vec::new(),
                        fields: Vec::new(),
                        file: None,
                        body: None,
                        dry_run: false,
                    },
                    Some(vault.guard),
                )?;
                finish_write(vault, "bot-task", &report.changed_paths)?;
                Ok(report)
            })?;
            let mut lines = vec![format!("Task added: {}", report.title)];
            if let Some(scheduled) = &report.scheduled {
                lines.push(format!(
                    "Scheduled: {}",
                    friendly_task_date(scheduled, vault.today)
                ));
            }
            if let Some(due) = &report.due {
                lines.push(format!("Due: {}", friendly_task_date(due, vault.today)));
            }
            lines.extend(task_reminder_lines(vault, &report.path));
            lines.push(report.path.clone());
            // `tasks add` always creates a new note, so undo removes it.
            let undo = undo_after(vault.paths, &report.path, Some(Prior::Absent));
            Ok(ChatReply {
                text: lines.join("\n"),
                changed_paths: report.changed_paths,
                undo: undo.into_iter().collect(),
                reply_target: Some(ChatReplyTarget::Task {
                    task: report.path.clone(),
                }),
                ..ChatReply::default()
            })
        }
        BotTaskTarget::Inline => {
            let inbox = crate::inbox::inbox_path(&load_vault_config(vault.paths).config.inbox).ok();
            let (report, undo) = with_write(vault, || {
                let before = inbox
                    .as_deref()
                    .and_then(|path| undo_before(vault.paths, path));
                crate::mcp_tasks::task_create_inline(
                    vault.paths,
                    vault.guard,
                    vault.profile,
                    McpTaskCreateArgs {
                        text: text.to_string(),
                        ..McpTaskCreateArgs::default()
                    },
                )
                .map_err(mcp_error)
                .map(|report| {
                    let undo = match (inbox.as_deref(), report.changed_paths.as_slice()) {
                        (Some(inbox), [changed]) if changed == inbox => {
                            undo_after(vault.paths, inbox, before)
                        }
                        _ => None,
                    };
                    (report, undo)
                })
            })?;
            Ok(ChatReply {
                text: format!("Task added: {}", inline_task_title(&report.task)),
                changed_paths: report.changed_paths,
                undo: undo.into_iter().collect(),
                ..ChatReply::default()
            })
        }
    }
}

/// Open tasks due or scheduled up to `days` days from today (inclusive),
/// from inline tasks and `TaskNotes` alike.
/// Today's events from the calendar sources the chat user may read, each
/// with a button that creates its meeting note.
fn meetings(vault: &ChatVault<'_>) -> Result<ChatReply, AppError> {
    let config = load_vault_config(vault.paths).config;
    let zone = ReminderTimezone::from_config(&config.tasks.reminders)?;
    let zone = zone.time_zone();
    let bound = |day: Date| {
        zone.to_ambiguous_timestamp(day.to_datetime(jiff::civil::Time::midnight()))
            .compatible()
            .map_err(AppError::operation)
    };
    let from = bound(vault.today)?;
    let to = bound(vault.today.tomorrow().unwrap_or(vault.today))?;
    let agenda = crate::pim::source_agenda(
        vault.paths,
        &config,
        vault.guard,
        &[],
        from,
        to,
        zone,
        vulcan_core::pim::occurrences::DEFAULT_SERIES_LIMIT,
    )?;
    if agenda.occurrences.is_empty() {
        return Ok(ChatReply::text("No calendar events today."));
    }
    let mut lines = vec!["Today's events:".to_string()];
    let mut buttons = Vec::new();
    for row in agenda.occurrences.iter().take(CHAT_LIST_LIMIT) {
        let occurrence = &row.occurrence;
        let title = occurrence
            .summary
            .clone()
            .unwrap_or_else(|| "(untitled event)".to_string());
        let time = match &occurrence.start {
            vulcan_core::pim::occurrences::OccurrenceTime::Instant { at, .. } => {
                at.to_zoned(zone.clone()).strftime("%H:%M ").to_string()
            }
            vulcan_core::pim::occurrences::OccurrenceTime::Floating(local) => {
                local.strftime("%H:%M ").to_string()
            }
            vulcan_core::pim::occurrences::OccurrenceTime::Date(_) => String::new(),
        };
        lines.push(format!("• {time}{title}"));
        if let Some(uid) = &occurrence.uid {
            buttons.push(ChatButton {
                label: format!("Note: {}", truncate(&title, 40)),
                action: ChatAction::MeetingNote {
                    source: row.source.clone(),
                    uid: uid.clone(),
                    occurrence: occurrence.recurrence_id.clone(),
                    title,
                },
            });
        }
    }
    let mut reply = ChatReply::text(lines.join("\n"));
    reply.buttons = buttons;
    Ok(reply)
}

fn due_tasks(vault: &ChatVault<'_>, days: u32) -> Result<ChatReply, AppError> {
    ensure_fresh(vault)?;
    let bound = vault
        .today
        .checked_add(jiff::Span::new().days(i64::from(days) + 1))
        .unwrap_or(vault.today);
    let query = format!(
        "NOT (done OR status.type is cancelled)\n\
         (due before {bound}) OR (scheduled before {bound})\n\
         sort by due"
    );
    let result = build_tasks_query_result_with_guard(vault.paths, &query, vault.guard)?;
    let heading = if days == 0 {
        "Due today".to_string()
    } else {
        format!("Due within {days} days")
    };
    if result.tasks.is_empty() {
        return Ok(ChatReply::text(format!("{heading}: nothing open.")));
    }
    let today = vault.today.to_string();
    let mut lines = vec![format!("{heading} ({}):", result.tasks.len())];
    let mut buttons = Vec::new();
    for task in result.tasks.iter().take(CHAT_LIST_LIMIT) {
        let Some(row) = TaskRow::from_value(task) else {
            continue;
        };
        let date = row
            .due
            .as_deref()
            .or(row.scheduled.as_deref())
            .unwrap_or("");
        let marker = if !date.is_empty() && date.get(..10).unwrap_or(date) < today.as_str() {
            " (overdue)"
        } else {
            ""
        };
        let when = if date.is_empty() {
            String::new()
        } else {
            format!(" · {}", friendly_task_date(date, vault.today))
        };
        lines.push(format!("• {}{when}{marker}", row.title));
        buttons.push(ChatButton {
            label: format!("Done: {}", truncate(&row.title, 40)),
            action: ChatAction::CompleteTask {
                task: row.reference,
                title: row.title,
            },
        });
    }
    if result.tasks.len() > CHAT_LIST_LIMIT {
        lines.push(format!(
            "... and {} more",
            result.tasks.len() - CHAT_LIST_LIMIT
        ));
    }
    Ok(ChatReply {
        text: lines.join("\n"),
        buttons,
        ..ChatReply::default()
    })
}

/// One vault's agenda for the morning digest, read through the chat user's
/// permission profile after bringing the cache up to date.
pub fn chat_vault_agenda(
    vault: &ChatVault<'_>,
    now_ms: i64,
) -> Result<crate::agenda::VaultAgenda, AppError> {
    chat_vault_agenda_for(vault, now_ms, None)
}

/// One vault's agenda for `day` (today when `None`), as `/agenda` shows it.
pub fn chat_vault_agenda_for(
    vault: &ChatVault<'_>,
    now_ms: i64,
    day: Option<Date>,
) -> Result<crate::agenda::VaultAgenda, AppError> {
    ensure_fresh(vault)?;
    crate::agenda::build_vault_agenda_for(vault.paths, vault.guard, now_ms, day)
}

/// The day an `/agenda` argument names, in the vault's timezone: empty is
/// today; `yesterday`, `tomorrow`, a weekday, a date, or anything else a
/// reply time accepts (its day is taken). `None` when it names no day.
#[must_use]
pub fn parse_chat_agenda_day(vault: &ChatVault<'_>, text: &str, now_ms: i64) -> Option<Date> {
    let text = text.trim().to_lowercase();
    match text.as_str() {
        "" | "today" => return Some(vault.today),
        "yesterday" => return vault.today.yesterday().ok(),
        _ => {}
    }
    let config = load_vault_config(vault.paths).config;
    let timezone = ReminderTimezone::from_config(&config.tasks.reminders).ok()?;
    match when::parse_chat_when(&text, &config.tasknotes, &timezone, now_ms)? {
        when::ChatWhen::Day(day) => Some(day),
        when::ChatWhen::At(at) => Some(at.date()),
    }
}

/// The morning digest: one message for all of a user's vaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatDigest {
    pub text: String,
    /// Done buttons, each with the vault its task lives in.
    pub buttons: Vec<(String, ChatButton)>,
}

/// Render the agendas of `vaults` (name and agenda, in order, all for the
/// same day) as one message. Vaults with nothing to report are left out;
/// `None` when none has anything. Late and due tasks get Done buttons.
#[must_use]
pub fn render_chat_digest(vaults: &[(String, crate::agenda::VaultAgenda)]) -> Option<ChatDigest> {
    let reporting = vaults
        .iter()
        .filter(|(_, agenda)| !agenda.is_empty())
        .collect::<Vec<_>>();
    let (day, today) = reporting
        .first()
        .and_then(|(_, agenda)| agenda_days(agenda))?;
    let icon = if day == today { "☀️" } else { "📅" };
    let mut lines = vec![format!("{icon} {}", day_heading(day, today))];
    let mut buttons = Vec::new();
    for (name, agenda) in &reporting {
        if reporting.len() > 1 {
            lines.push(String::new());
            lines.push(format!("📂 {name}"));
        }
        push_agenda_sections(&mut lines, agenda, day, today);
        for task in agenda
            .overdue
            .iter()
            .chain(&agenda.today_tasks)
            .take(CHAT_LIST_LIMIT)
        {
            buttons.push((
                name.clone(),
                ChatButton {
                    label: format!("Done: {}", truncate(&task.title, 40)),
                    action: ChatAction::CompleteTask {
                        task: task.reference.clone(),
                        title: task.title.clone(),
                    },
                },
            ));
        }
    }
    Some(ChatDigest {
        text: lines.join("\n"),
        buttons,
    })
}

/// The `/agenda` reply: [`render_chat_digest`], or a line saying that `day`
/// has nothing on it.
#[must_use]
pub fn render_chat_agenda(
    vaults: &[(String, crate::agenda::VaultAgenda)],
    day: Date,
    today: Date,
) -> ChatDigest {
    render_chat_digest(vaults).unwrap_or_else(|| ChatDigest {
        text: format!(
            "Nothing on the agenda {}.",
            day_phrase(day, today, "for", "for")
        ),
        buttons: Vec::new(),
    })
}

fn agenda_days(agenda: &crate::agenda::VaultAgenda) -> Option<(Date, Date)> {
    let parse = |value: &str| Date::strptime("%Y-%m-%d", value).ok();
    let today = parse(&agenda.today)?;
    Some((parse(&agenda.day).unwrap_or(today), today))
}

/// `today`, `tomorrow`, `yesterday`, or `<on> Fri 4 Dec`, after `<relative>`
/// for the relative words when it is not empty.
fn day_phrase(day: Date, today: Date, relative: &str, on: &str) -> String {
    let (prefix, word) = match relative_day(day, today) {
        Some(word) => (relative, word.to_lowercase()),
        None => (on, calendar_date(day, today)),
    };
    if prefix.is_empty() {
        word
    } else {
        format!("{prefix} {word}")
    }
}

/// The sections of one vault's agenda, each after a blank line.
/// One agenda task as a bullet: its title, date, and slipping marks.
fn agenda_task_line(task: &crate::agenda::AgendaTask, today: Date) -> String {
    let when = if task.date.is_empty() {
        String::new()
    } else {
        format!(" · {}", friendly_task_date(&task.date, today))
    };
    let mut notes = Vec::new();
    if task.days_late >= crate::agenda::SLIPPING_AFTER_DAYS {
        notes.push(format!("{} days late", task.days_late));
    }
    if task.postponed >= crate::agenda::POSTPONED_MARK {
        notes.push(format!("postponed {}×", task.postponed));
    }
    let notes = if notes.is_empty() {
        String::new()
    } else {
        format!(" ({})", notes.join(", "))
    };
    format!("• {}{when}{notes}", task.title)
}

/// The "Task lists" lines: open tasks of task-list sources.
fn source_task_lines(tasks: &[crate::agenda::AgendaSourceTask], today: Date) -> Vec<String> {
    let mut items: Vec<String> = tasks
        .iter()
        .take(CHAT_LIST_LIMIT)
        .map(|task| {
            format!(
                "• {} · {} [{}]",
                task.title,
                friendly_task_date(&task.date, today),
                task.source
            )
        })
        .collect();
    if tasks.len() > CHAT_LIST_LIMIT {
        items.push(format!("... and {} more", tasks.len() - CHAT_LIST_LIMIT));
    }
    items
}

fn push_agenda_sections(
    lines: &mut Vec<String>,
    agenda: &crate::agenda::VaultAgenda,
    day: Date,
    today: Date,
) {
    let when = day_phrase(day, today, "", "on");
    let task_line = |task: &crate::agenda::AgendaTask| agenda_task_line(task, today);
    let mut section = |title: String, items: Vec<String>| {
        if !items.is_empty() {
            lines.push(String::new());
            lines.push(title);
            lines.extend(items);
        }
    };
    let limited = |tasks: &[crate::agenda::AgendaTask]| {
        let mut items = tasks
            .iter()
            .take(CHAT_LIST_LIMIT)
            .map(task_line)
            .collect::<Vec<_>>();
        if tasks.len() > CHAT_LIST_LIMIT {
            items.push(format!("... and {} more", tasks.len() - CHAT_LIST_LIMIT));
        }
        items
    };
    section(
        format!("Overdue ({}):", agenda.overdue.len()),
        limited(&agenda.overdue),
    );
    section(
        format!("Due {when} ({}):", agenda.today_tasks.len()),
        limited(&agenda.today_tasks),
    );
    section(
        if day == today {
            "Today's plan:".to_string()
        } else {
            format!("Plan {}:", day_phrase(day, today, "for", "for"))
        },
        agenda
            .events
            .iter()
            .map(|event| match &event.time {
                Some(time) => format!("• {time} {}", event.title),
                None => format!("• {}", event.title),
            })
            .collect(),
    );
    section(
        format!("Task lists ({}):", agenda.source_tasks.len()),
        source_task_lines(&agenda.source_tasks, today),
    );
    section(
        format!("Birthdays {when}:"),
        agenda
            .birthdays
            .iter()
            .map(|birthday| match birthday.age {
                Some(age) => format!("• 🎂 {} ({age})", birthday.name),
                None => format!("• 🎂 {}", birthday.name),
            })
            .collect(),
    );
    section(
        format!("Reminders {when}:"),
        agenda
            .reminders
            .iter()
            .take(CHAT_LIST_LIMIT)
            .map(|reminder| format!("• {} {}", reminder.time, reminder.title))
            .collect(),
    );
    section(
        format!(
            "{} ({}):",
            if day == today {
                "Later this week"
            } else {
                "The week after"
            },
            agenda.this_week.len()
        ),
        limited(&agenda.this_week),
    );
    if !agenda.done_yesterday.is_empty() {
        lines.push(String::new());
        lines.push(format!(
            "✅ Done yesterday ({}): {}",
            agenda.done_yesterday.len(),
            truncate(&agenda.done_yesterday.join(", "), 200)
        ));
    }
    push_captured(lines, &agenda.captured_yesterday);
    if let Some(inbox) = agenda.inbox.filter(|count| *count > 0) {
        lines.push(String::new());
        lines.push(format!(
            "📥 {inbox} {} in the inbox",
            if inbox == 1 { "entry" } else { "entries" }
        ));
    }
}

/// The "captured yesterday" section, when there is anything.
fn push_captured(lines: &mut Vec<String>, captured: &[String]) {
    if captured.is_empty() {
        return;
    }
    lines.push(String::new());
    lines.push(format!("📝 Captured yesterday ({}):", captured.len()));
    lines.extend(
        captured
            .iter()
            .take(CHAT_LIST_LIMIT)
            .map(|entry| format!("• {}", truncate(entry, 80))),
    );
    if captured.len() > CHAT_LIST_LIMIT {
        lines.push(format!("... and {} more", captured.len() - CHAT_LIST_LIMIT));
    }
}

fn reminders(vault: &ChatVault<'_>, window: &str) -> Result<ChatReply, AppError> {
    ensure_fresh(vault)?;
    let report = build_task_reminders_report_with_guard(vault.paths, window, Some(vault.guard))?;
    if report.reminders.is_empty() {
        return Ok(ChatReply::text(format!(
            "No reminders in the next {window}."
        )));
    }
    let timezone =
        ReminderTimezone::from_config(&load_vault_config(vault.paths).config.tasks.reminders)?;
    let mut lines = vec![format!("Reminders in the next {window}:")];
    let mut current_day = None;
    for reminder in report.reminders.iter().take(CHAT_LIST_LIMIT) {
        let Some(local) =
            parse_date_like_string(&reminder.notify_at).map(|ms| timezone.local_datetime(ms))
        else {
            lines.push(format!("• {} {}", reminder.notify_at, reminder.title));
            continue;
        };
        if current_day != Some(local.date()) {
            current_day = Some(local.date());
            lines.push(String::new());
            lines.push(day_heading(local.date(), vault.today));
        }
        let overdue = if reminder.overdue { " (overdue)" } else { "" };
        lines.push(format!(
            "• {} {}{overdue}",
            local.strftime("%H:%M"),
            reminder.title
        ));
    }
    if report.reminders.len() > CHAT_LIST_LIMIT {
        lines.push(String::new());
        lines.push(format!(
            "... and {} more",
            report.reminders.len() - CHAT_LIST_LIMIT
        ));
    }
    Ok(ChatReply::text(lines.join("\n")))
}

/// `Today, Sat 7 Nov`, `Tomorrow, Sun 8 Nov`, `Tue 10 Nov`, or with the year when it differs.
fn day_heading(date: Date, today: Date) -> String {
    let label = calendar_date(date, today);
    match relative_day(date, today) {
        Some(relative) => format!("{relative}, {label}"),
        None => label,
    }
}

/// `Sun 8 Nov`, with the year when it is not `today`'s.
pub(crate) fn calendar_date(date: Date, today: Date) -> String {
    let format = if date.year() == today.year() {
        "%a %-d %b"
    } else {
        "%a %-d %b %Y"
    };
    date.strftime(format).to_string()
}

fn relative_day(date: Date, today: Date) -> Option<&'static str> {
    match today.until(date).ok()?.get_days() {
        -1 => Some("Yesterday"),
        0 => Some("Today"),
        1 => Some("Tomorrow"),
        _ => None,
    }
}

/// A day relative to `today` where that is shorter: `Today`, `Tomorrow`,
/// `Yesterday`, else `Sun 8 Nov`.
#[must_use]
pub fn friendly_day(date: Date, today: Date) -> String {
    relative_day(date, today).map_or_else(|| calendar_date(date, today), ToString::to_string)
}

/// A task date or date-time as written in frontmatter or inline fields
/// (`2026-11-08`, `2026-11-08T12:00`), as `Tomorrow` or `Tomorrow 12:00`.
/// Anything else is returned unchanged.
#[must_use]
pub fn friendly_task_date(value: &str, today: Date) -> String {
    let value = value.trim();
    let Some(date) = value
        .get(..10)
        .and_then(|day| Date::strptime("%Y-%m-%d", day).ok())
    else {
        return value.to_string();
    };
    let time = value
        .get(11..16)
        .filter(|_| {
            value
                .as_bytes()
                .get(10)
                .is_some_and(|c| matches!(c, b'T' | b' '))
        })
        .and_then(|time| Time::strptime("%H:%M", time).ok());
    match time {
        Some(time) => format!("{} {}", friendly_day(date, today), time.strftime("%H:%M")),
        None => friendly_day(date, today),
    }
}

/// `Reminder: Tomorrow 12:00` lines for the task note at `path`, in the
/// reminder timezone. A reminder that was already due when the task was
/// created is not delivered, so it is shown as passed.
fn task_reminder_lines(vault: &ChatVault<'_>, path: &str) -> Vec<String> {
    let Ok(timezone) =
        ReminderTimezone::from_config(&load_vault_config(vault.paths).config.tasks.reminders)
    else {
        return Vec::new();
    };
    let Ok(report) = build_task_reminders_report_with_guard(vault.paths, "400d", Some(vault.guard))
    else {
        return Vec::new();
    };
    report
        .reminders
        .iter()
        .filter(|reminder| reminder.path == path)
        .filter_map(|reminder| {
            let at = parse_date_like_string(&reminder.notify_at)?;
            let local = timezone.local_datetime(at);
            let when = format!(
                "{} {}",
                friendly_day(local.date(), vault.today),
                local.strftime("%H:%M")
            );
            Some(if reminder.overdue {
                format!("Reminder: {when} (already passed, not sent)")
            } else {
                format!("Reminder: {when}")
            })
        })
        .collect()
}

fn find(vault: &ChatVault<'_>, query: &str) -> Result<ChatReply, AppError> {
    ensure_fresh(vault)?;
    let report = search_vault_with_filter(
        vault.paths,
        &SearchQuery {
            text: query.to_string(),
            limit: Some(CHAT_SEARCH_LIMIT),
            ..SearchQuery::default()
        },
        Some(&vault.guard.read_filter()),
    )
    .map_err(AppError::operation)?;
    if report.hits.is_empty() {
        return Ok(ChatReply::text(format!("No matches for \"{query}\".")));
    }
    let mut lines = vec![format!("Matches for \"{query}\":")];
    let mut buttons = Vec::new();
    let mut seen = Vec::new();
    for hit in &report.hits {
        let snippet = hit.snippet.split_whitespace().collect::<Vec<_>>().join(" ");
        lines.push(format!(
            "- {}: {}",
            hit.document_path,
            truncate(&snippet, 120)
        ));
        if !seen.contains(&hit.document_path) {
            seen.push(hit.document_path.clone());
            buttons.push(ChatButton {
                label: truncate(&hit.document_path, 48),
                action: ChatAction::ShowNote {
                    path: hit.document_path.clone(),
                },
            });
        }
    }
    Ok(ChatReply {
        text: lines.join("\n"),
        buttons,
        ..ChatReply::default()
    })
}

fn show_note(vault: &ChatVault<'_>, reference: &str) -> Result<ChatReply, AppError> {
    ensure_fresh(vault)?;
    let guard: &dyn PermissionGuard = vault.guard;
    let report = read_note(
        vault.paths,
        NoteGetOptions {
            note: reference,
            mode: NoteReadMode::Markdown,
            section_id: None,
            heading: None,
            block_ref: None,
            lines: None,
            match_pattern: None,
            context: 0,
            no_frontmatter: false,
            raw: false,
            evaluate: false,
            dataview_js: DataviewJsRenderPolicy::Off,
            guard: Some(guard),
        },
    )?;
    if report.content.chars().count() <= CHAT_INLINE_TEXT_LIMIT {
        return Ok(ChatReply::text(format!(
            "{}\n\n{}",
            report.path, report.content
        )));
    }
    let file_name = report
        .path
        .rsplit('/')
        .next()
        .unwrap_or(&report.path)
        .to_string();
    Ok(ChatReply {
        text: format!("{} (sent as a file: too long to show)", report.path),
        document: Some(ChatDocument {
            file_name,
            content: report.content,
        }),
        ..ChatReply::default()
    })
}

/// The fields a reply needs from a Tasks query row.
struct TaskRow {
    reference: String,
    title: String,
    due: Option<String>,
    scheduled: Option<String>,
}

impl TaskRow {
    fn from_value(task: &Value) -> Option<Self> {
        let path = task.get("path")?.as_str()?.to_string();
        let text = |key: &str| {
            task.get(key)
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .filter(|value| !value.is_empty())
        };
        let inline = task.get("taskSource").and_then(Value::as_str) != Some("file");
        let (reference, title) = if inline {
            let line = task.get("line")?.as_i64()?;
            (
                format!("{path}:{line}"),
                inline_task_title(&text("text").unwrap_or_default()),
            )
        } else {
            let title = text("title")
                .or_else(|| text("text"))
                .unwrap_or_else(|| path.clone());
            (path, title)
        };
        Some(Self {
            reference,
            title,
            due: text("due"),
            scheduled: text("scheduled"),
        })
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated = text
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect::<String>();
    truncated.push('…');
    truncated
}

fn mcp_error(error: McpMethodError) -> AppError {
    match error {
        McpMethodError::JsonRpc { message, .. } | McpMethodError::Tool { message, .. } => {
            AppError::operation(message)
        }
    }
}

pub mod hub;
mod links;
pub mod reminders;
pub mod state;
pub mod validation;
pub mod when;

#[cfg(test)]
mod tests;
