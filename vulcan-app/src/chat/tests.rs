use super::*;
use crate::execution::Ungated;
use std::fs;
use tempfile::{tempdir, TempDir};
use vulcan_core::{
    initialize_vulcan_dir, resolve_permission_profile, scan_vault_with_progress, ScanMode,
};

#[test]
fn parses_text_commands_and_bot_suffixes() {
    assert_eq!(
        parse_chat_message("  buy milk "),
        ChatCommand::Capture {
            text: "buy milk".to_string()
        }
    );
    assert_eq!(parse_chat_message(""), ChatCommand::Empty);
    assert_eq!(
        parse_chat_message("/task@VulcanBot call Anna tomorrow"),
        ChatCommand::Task {
            text: "call Anna tomorrow".to_string()
        }
    );
    assert_eq!(
        parse_chat_message("/TODAY"),
        ChatCommand::Today,
        "commands are case-insensitive"
    );
    assert_eq!(parse_chat_message("/due"), ChatCommand::Due { days: 7 });
    assert_eq!(parse_chat_message("/due 3d"), ChatCommand::Due { days: 3 });
    assert_eq!(
        parse_chat_message("/due soon"),
        ChatCommand::Usage { command: "due" }
    );
    assert_eq!(
        parse_chat_message("/reminders"),
        ChatCommand::Reminders {
            window: "24h".to_string()
        }
    );
    assert_eq!(
        parse_chat_message("/task"),
        ChatCommand::Usage { command: "task" }
    );
    assert_eq!(
        parse_chat_message("/vault rpg"),
        ChatCommand::Vault {
            name: Some("rpg".to_string())
        }
    );
    assert_eq!(parse_chat_message("/start"), ChatCommand::Help);
    assert_eq!(
        parse_chat_message("/frobnicate now"),
        ChatCommand::Unknown {
            command: "frobnicate".to_string()
        }
    );
    assert!(parse_chat_message("note to self").writes());
    assert!(!parse_chat_message("/find x").writes());
}

#[test]
fn help_lists_every_command() {
    let help = chat_help_text();
    for (command, _) in CHAT_COMMANDS {
        assert!(help.contains(&format!("/{command} ")), "{help}");
    }
}

struct Fixture {
    _temp: TempDir,
    paths: VaultPaths,
}

impl Fixture {
    fn new(config: &str, notes: &[(&str, &str)]) -> Self {
        let temp = tempdir().unwrap();
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).unwrap();
        fs::write(paths.config_file(), config).unwrap();
        for (path, content) in notes {
            let file = temp.path().join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, content).unwrap();
        }
        scan_vault_with_progress(&paths, ScanMode::Full, |_| {}).unwrap();
        Self { _temp: temp, paths }
    }

    fn guard(&self, profile: &str) -> ProfilePermissionGuard {
        ProfilePermissionGuard::new(
            &self.paths,
            resolve_permission_profile(&self.paths, Some(profile)).unwrap(),
        )
    }

    fn run(&self, profile: &str, message: &str) -> Result<ChatReply, AppError> {
        let guard = self.guard(profile);
        let vault = ChatVault {
            paths: &self.paths,
            guard: &guard,
            profile,
            gate: &Ungated,
            today: jiff::civil::date(2026, 11, 7),
        };
        run_chat_command(&vault, &parse_chat_message(message))
    }

    fn act(&self, action: &ChatAction) -> Result<ChatReply, AppError> {
        let guard = self.guard("unrestricted");
        let vault = ChatVault {
            paths: &self.paths,
            guard: &guard,
            profile: "unrestricted",
            gate: &Ungated,
            today: jiff::civil::date(2026, 11, 7),
        };
        run_chat_action(&vault, action)
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.paths.vault_root().join(path)).unwrap()
    }
}

#[test]
fn free_text_is_captured_to_the_inbox_and_indexed() {
    let fixture = Fixture::new(
        "[inbox]\npath = \"Inbox.md\"\nformat = \"- {text}\"\ntimestamp = false\n",
        &[],
    );
    let reply = fixture.run("unrestricted", "call the plumber").unwrap();
    assert_eq!(reply.text, "Captured to Inbox.md");
    assert_eq!(reply.changed_paths, vec!["Inbox.md".to_string()]);
    assert!(fixture.read("Inbox.md").contains("- call the plumber"));

    // The capture is indexed, so a search finds it immediately.
    let reply = fixture.run("unrestricted", "/find plumber").unwrap();
    assert!(reply.text.contains("Inbox.md"), "{}", reply.text);
    assert_eq!(
        reply.buttons[0].action,
        ChatAction::ShowNote {
            path: "Inbox.md".to_string()
        }
    );
}

#[test]
fn captures_go_to_the_daily_note_when_configured() {
    let fixture = Fixture::new(
        "[bot]\ndefault_capture = \"daily\"\n[periodic.daily]\nfolder = \"Journal\"\n",
        &[],
    );
    let reply = fixture.run("unrestricted", "met Anna for lunch").unwrap();
    assert_eq!(
        reply.changed_paths,
        vec!["Journal/2026-11-07.md".to_string()]
    );
    assert!(fixture
        .read("Journal/2026-11-07.md")
        .contains("met Anna for lunch"));
}

#[test]
fn daily_captures_use_the_configured_heading_and_format_in_local_time() {
    let fixture = Fixture::new(
        "[bot]\ndefault_capture = \"daily\"\ndaily_heading = \"## Notes\"\ndaily_format = \"- {time} {text}\"\n\
         [periodic.daily]\nfolder = \"Journal\"\n[tasks.reminders]\ntimezone = \"Pacific/Kiritimati\"\n",
        &[("Journal/2026-11-07.md", "# 2026-11-07\n\n## Notes\n- 08:00 earlier\n\n## Tasks\n- [ ] keep\n")],
    );
    let before = (jiff::Timestamp::now() + jiff::SignedDuration::from_hours(14))
        .strftime("%H:%M")
        .to_string();
    let reply = fixture.run("unrestricted", "met Anna for lunch").unwrap();
    let after = (jiff::Timestamp::now() + jiff::SignedDuration::from_hours(14))
        .strftime("%H:%M")
        .to_string();
    let note = fixture.read("Journal/2026-11-07.md");
    let line = note.lines().nth(4).unwrap_or_default().to_string();
    assert!(
        [before, after]
            .iter()
            .any(|time| line == format!("- {time} met Anna for lunch")),
        "{note}"
    );
    assert!(note.ends_with("\n## Tasks\n- [ ] keep\n"), "{note}");

    let guard = fixture.guard("unrestricted");
    let vault = ChatVault {
        today: jiff::civil::date(2026, 11, 7),
        ..vault_for(&fixture, &guard, "unrestricted")
    };
    super::run_chat_undo(&vault, &reply.undo).expect("undo");
    assert!(!fixture.read("Journal/2026-11-07.md").contains("Anna"));

    // A missing heading is created; /daily uses the same settings.
    let fixture = Fixture::new(
        "[bot]\ndaily_heading = \"## Notes\"\ndaily_format = \"* {text}\"\n[periodic.daily]\nfolder = \"Journal\"\n",
        &[("Journal/2026-11-07.md", "# 2026-11-07\n")],
    );
    fixture.run("unrestricted", "/daily idea").unwrap();
    assert_eq!(
        fixture.read("Journal/2026-11-07.md"),
        "# 2026-11-07\n\n## Notes\n* idea\n"
    );
}

#[test]
fn writes_are_refused_outside_the_profile() {
    let fixture = Fixture::new("[inbox]\npath = \"Inbox.md\"\n", &[]);
    let error = fixture.run("readonly", "sneaky capture").unwrap_err();
    assert!(
        error.to_string().to_lowercase().contains("permission")
            || error.to_string().contains("denied"),
        "{error}"
    );
    assert!(!fixture.paths.vault_root().join("Inbox.md").exists());
}

#[test]
fn inline_task_target_adds_a_task_to_the_inbox() {
    let fixture = Fixture::new(
        "[bot]\ntask_target = \"inline\"\n[inbox]\npath = \"Inbox.md\"\n",
        &[],
    );
    let reply = fixture
        .run("unrestricted", "/task water the plants")
        .unwrap();
    assert!(reply.text.starts_with("Task added: "), "{}", reply.text);
    assert!(fixture.read("Inbox.md").contains("- [ ] water the plants"));
}

#[test]
fn tasknotes_target_creates_a_task_note() {
    let fixture = Fixture::new("", &[]);
    let reply = fixture.run("unrestricted", "/task Renew passport").unwrap();
    assert!(
        reply.text.starts_with("Task added: Renew passport"),
        "{}",
        reply.text
    );
    assert_eq!(reply.changed_paths.len(), 1);
    assert!(fixture
        .read(&reply.changed_paths[0])
        .contains("Renew passport"));
}

#[test]
fn task_replies_show_dates_and_reminders_in_words() {
    let tomorrow = jiff::Zoned::now().date().tomorrow().unwrap();
    let fixture = Fixture::new(
        "[tasknotes]\nnlp_default_to_scheduled = true\n\
         [[tasknotes.task_creation_defaults.default_reminders]]\n\
         id = \"at-time\"\ntype = \"relative\"\nrelated_to = \"scheduled\"\n\
         offset = 0\nunit = \"minutes\"\ndirection = \"before\"\n",
        &[],
    );
    let guard = fixture.guard("unrestricted");
    let vault = ChatVault {
        today: jiff::Zoned::now().date(),
        ..vault_for(&fixture, &guard, "unrestricted")
    };
    let reply = run_chat_command(
        &vault,
        &parse_chat_message("/task call Anna tomorrow 10:00"),
    )
    .unwrap();
    let lines = reply.text.lines().collect::<Vec<_>>();
    assert_eq!(lines[0], "Task added: call Anna");
    assert_eq!(lines[1], "Scheduled: Tomorrow 10:00");
    assert_eq!(lines[2], "Reminder: Tomorrow 10:00");
    assert_eq!(lines[3], reply.changed_paths[0], "{}", reply.text);
    assert!(fixture.read(&reply.changed_paths[0]).contains(&format!(
        "scheduled: {}T10:00:00",
        tomorrow.strftime("%Y-%m-%d")
    )));
    assert_eq!(reply.undo.len(), 1, "the reply offers undo");
}

#[test]
fn friendly_task_dates_are_relative_near_today() {
    let today = jiff::civil::date(2026, 11, 7);
    assert_eq!(friendly_task_date("2026-11-07", today), "Today");
    assert_eq!(
        friendly_task_date("2026-11-08T12:00:00", today),
        "Tomorrow 12:00"
    );
    assert_eq!(
        friendly_task_date("2026-11-06 09:30", today),
        "Yesterday 09:30"
    );
    assert_eq!(friendly_task_date("2026-11-12", today), "Thu 12 Nov");
    assert_eq!(friendly_task_date("2027-02-01", today), "Mon 1 Feb 2027");
    assert_eq!(friendly_task_date("someday", today), "someday");
}

#[test]
fn reminders_already_due_when_a_task_was_created_are_not_planned() {
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"UTC\"\n",
        &[(
            "Tasks/Old.md",
            "---\ntitle: Old\nstatus: open\ntags: [task]\nscheduled: 2026-11-01T09:00:00Z\n\
             dateCreated: 2026-11-01T10:30:00.000+01:00\nreminders:\n  - id: r\n    type: relative\n\
             \x20   relatedTo: scheduled\n    offset: -PT0M\n---\n",
        ), (
            "Tasks/Missed.md",
            "---\ntitle: Missed\nstatus: open\ntags: [task]\nscheduled: 2026-11-01T09:00:00Z\n\
             dateCreated: 2026-10-30T10:00:00.000+01:00\nreminders:\n  - id: r\n    type: relative\n\
             \x20   relatedTo: scheduled\n    offset: -PT0M\n---\n",
        )],
    );
    let guard = fixture.guard("readonly");
    let vault = vault_for(&fixture, &guard, "readonly");
    let plan = reminders::plan_chat_reminders(&vault).unwrap();
    let paths = plan
        .reminders
        .iter()
        .map(|r| r.path.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        paths,
        ["Tasks/Missed.md"],
        "created at 09:00 UTC, after its reminder"
    );
}

#[test]
fn today_lists_due_tasks_and_done_buttons_complete_them() {
    let fixture = Fixture::new(
        "",
        &[(
            "Projects/Alpha.md",
            "# Alpha\n\n\
             - [ ] Overdue thing 📅 2026-11-01\n\
             - [ ] Today thing ⏳ 2026-11-07\n\
             - [ ] Later thing 📅 2026-11-12\n\
             - [x] Done thing 📅 2026-11-07\n",
        )],
    );
    let reply = fixture.run("unrestricted", "/today").unwrap();
    assert!(reply.text.starts_with("Due today (2):"), "{}", reply.text);
    assert!(
        reply.text.contains("• Overdue thing · Sun 1 Nov (overdue)"),
        "{}",
        reply.text
    );
    assert!(
        reply.text.contains("• Today thing · Today"),
        "{}",
        reply.text
    );
    assert!(!reply.text.contains("Later thing"));
    assert_eq!(reply.buttons.len(), 2);

    let week = fixture.run("unrestricted", "/due 7").unwrap();
    assert!(week.text.contains("Later thing"), "{}", week.text);

    let overdue = reply
        .buttons
        .iter()
        .find(|button| button.label.contains("Overdue thing"))
        .unwrap();
    let done = fixture.act(&overdue.action).unwrap();
    assert_eq!(done.text, "Done: Overdue thing");
    assert!(fixture
        .read("Projects/Alpha.md")
        .contains("- [x] Overdue thing 📅 2026-11-01 ✅ 2026-11-07"));
    let reply = fixture.run("unrestricted", "/today").unwrap();
    assert!(reply.text.starts_with("Due today (1):"), "{}", reply.text);
}

#[test]
fn notes_are_shown_inline_or_as_documents_when_long() {
    let long = format!("# Long\n\n{}\n", "word ".repeat(1000));
    let fixture = Fixture::new(
        "",
        &[
            ("Short.md", "# Short\n\nHello there.\n"),
            ("Long.md", long.as_str()),
        ],
    );
    let reply = fixture.run("readonly", "/note Short").unwrap();
    assert!(
        reply.text.starts_with("Short.md\n\n# Short"),
        "{}",
        reply.text
    );
    assert_eq!(reply.document, None);

    let reply = fixture.run("readonly", "/note Long.md").unwrap();
    let document = reply.document.expect("long note is sent as a document");
    assert_eq!(document.file_name, "Long.md");
    assert_eq!(document.content, long);
}

#[test]
fn reminders_lists_upcoming_inline_reminders() {
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"UTC\"\n",
        &[("Calls.md", "- [ ] Call the bank ⏰ 2999-01-01 10:00\n")],
    );
    let reply = fixture.run("readonly", "/reminders 2000y").unwrap();
    assert_eq!(
        reply.text,
        "Reminders in the next 2000y:\n\nTue 1 Jan 2999\n• 10:00 Call the bank"
    );
    let reply = fixture.run("readonly", "/reminders 1h").unwrap();
    assert_eq!(reply.text, "No reminders in the next 1h.");
}

#[test]
fn reminders_are_grouped_by_local_day() {
    // The fixture's today is 2026-11-07; Berlin is UTC+1 in November.
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"Europe/Berlin\"\n",
        &[(
            "Calls.md",
            "- [ ] Call the bank ⏰ 2999-01-01 10:00\n- [ ] Pay rent ⏰ 2999-01-01 08:15\n\
             - [ ] Water plants ⏰ 2999-01-02 23:30\n",
        )],
    );
    let reply = fixture.run("readonly", "/reminders 2000y").unwrap();
    assert_eq!(
        reply.text,
        "Reminders in the next 2000y:\n\n\
         Tue 1 Jan 2999\n• 08:15 Pay rent\n• 10:00 Call the bank\n\n\
         Wed 2 Jan 2999\n• 23:30 Water plants"
    );
}

#[test]
fn day_headings_name_nearby_days() {
    let today = jiff::civil::date(2026, 11, 7);
    let day = |offset: i64| {
        super::day_heading(
            today.checked_add(jiff::Span::new().days(offset)).unwrap(),
            today,
        )
    };
    assert_eq!(day(-1), "Yesterday, Fri 6 Nov");
    assert_eq!(day(0), "Today, Sat 7 Nov");
    assert_eq!(day(1), "Tomorrow, Sun 8 Nov");
    assert_eq!(day(3), "Tue 10 Nov");
    assert_eq!(day(60), "Wed 6 Jan 2027");
}

#[test]
fn reminder_plans_render_in_the_vault_timezone_with_path_privacy() {
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"Europe/Berlin\"\n\
         [bot.reminders]\ncatch_up_window = \"2h\"\n\
         [[bot.reminders.privacy_overrides]]\nglob = \"GM/**\"\nprivacy = \"title_only\"\n",
        &[
            (
                "Calls.md",
                "- [ ] Call the bank ⏰ 2026-01-01 10:00\n- [x] Done ⏰ 2026-01-01 09:00\n",
            ),
            (
                "GM/Secrets.md",
                "- [ ] Prepare the twist ⏰ 2026-01-02 11:00\n",
            ),
        ],
    );
    let guard = fixture.guard("readonly");
    let vault = ChatVault {
        paths: &fixture.paths,
        guard: &guard,
        profile: "readonly",
        gate: &Ungated,
        today: jiff::civil::date(2026, 11, 7),
    };
    let plan = reminders::plan_chat_reminders(&vault).unwrap();
    assert_eq!(plan.catch_up_ms, 2 * 60 * 60 * 1_000);
    assert_eq!(plan.reminders.len(), 2, "{plan:?}");
    let call = &plan.reminders[0];
    assert_eq!(call.path, "Calls.md");
    assert_eq!(call.task, "Calls.md:1");
    assert_eq!(
        call.message(false),
        "⏰ Call the bank\nCalls.md\nThu 1 Jan 10:00",
        "10:00 Berlin, shown as written"
    );
    assert_eq!(
        plan.reminders[1].message(true),
        "⏰ Prepare the twist\nFri 2 Jan 11:00 (late)",
        "title_only hides the GM path"
    );

    fs::write(
        fixture.paths.config_file(),
        "[bot.reminders]\ncatch_up_window = \"soon\"\n",
    )
    .unwrap();
    let error = reminders::plan_chat_reminders(&vault).unwrap_err();
    assert!(error.to_string().contains("catch_up_window"), "{error}");
}

fn vault_for<'a>(
    fixture: &'a Fixture,
    guard: &'a ProfilePermissionGuard,
    profile: &'a str,
) -> ChatVault<'a> {
    ChatVault {
        paths: &fixture.paths,
        guard,
        profile,
        gate: &Ungated,
        today: jiff::Timestamp::now()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date(),
    }
}

#[test]
fn reminder_buttons_complete_and_snooze_inline_tasks() {
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"UTC\"\n",
        &[(
            "Calls.md",
            "- [ ] Call the bank ⏰ 2026-01-01 10:00\n- [ ] Water plants ⏰ 2026-01-01 11:00\n- [ ] Pay rent [remind:: 2026-01-01T12:00]\n",
        )],
    );
    let readonly = fixture.guard("readonly");
    let plan = reminders::plan_chat_reminders(&vault_for(&fixture, &readonly, "readonly")).unwrap();
    assert!(
        plan.reminders.iter().all(|r| r.actions.is_empty()),
        "no buttons without write access"
    );

    let guard = fixture.guard("unrestricted");
    let vault = vault_for(&fixture, &guard, "unrestricted");
    let plan = reminders::plan_chat_reminders(&vault).unwrap();
    assert_eq!(
        plan.reminders[0].actions,
        vec!["done", "1h", "tomorrow", "later"]
    );
    let [bank, plants, rent] = [0, 1, 2].map(|i| plan.reminders[i].occurrence_id.clone());

    let now = jiff::Timestamp::now().as_millisecond();
    let snoozed = reminders::run_reminder_action(&vault, &bank, "1h", now).unwrap();
    let at = now + 60 * 60 * 1_000;
    let at = at + (60_000 - at % 60_000) % 60_000;
    let expected = jiff::Timestamp::from_millisecond(at)
        .unwrap()
        .strftime("%Y-%m-%d %H:%M")
        .to_string();
    let local = jiff::Timestamp::from_millisecond(at)
        .unwrap()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .datetime();
    assert_eq!(
        snoozed,
        format!(
            "Snoozed until {} {}.",
            calendar_date(local.date(), vault.today),
            local.strftime("%H:%M")
        )
    );
    assert!(fixture
        .read("Calls.md")
        .contains(&format!("- [ ] Call the bank ⏰ {expected}")));
    assert_eq!(
        reminders::run_reminder_action(&vault, &bank, "1h", now).unwrap(),
        "This task already changed; nothing was done.",
        "a second press finds the old occurrence gone"
    );

    let tomorrow = jiff::Timestamp::now()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
        .tomorrow()
        .unwrap()
        .strftime("%Y-%m-%d");
    reminders::run_reminder_action(&vault, &rent, "tomorrow", now).unwrap();
    assert!(
        fixture
            .read("Calls.md")
            .contains(&format!("- [ ] Pay rent ⏰ {tomorrow} 09:00")),
        "{}",
        fixture.read("Calls.md")
    );

    assert_eq!(
        reminders::run_reminder_action(&vault, &plants, "done", now).unwrap(),
        "Done."
    );
    assert!(fixture.read("Calls.md").contains("- [x] Water plants"));

    fs::write(
        fixture.paths.config_file(),
        "[bot.reminders]\nsnooze_options = [\"later\"]\n",
    )
    .unwrap();
    let error = reminders::plan_chat_reminders(&vault).unwrap_err();
    assert!(error.to_string().contains("snooze_options"), "{error}");
}

#[test]
fn snoozing_a_task_note_adds_an_absolute_reminder() {
    let fixture = Fixture::new("[tasks.reminders]\ntimezone = \"UTC\"\n", &[]);
    let path = fixture
        .run("unrestricted", "/task Renew passport")
        .unwrap()
        .changed_paths
        .remove(0);
    crate::tasks::apply_task_reminder_add_with_guard(
        &fixture.paths,
        &crate::tasks::TaskReminderAddRequest {
            task: path.clone(),
            // Later than the task's creation: an earlier one was never missed.
            spec: (jiff::Timestamp::now() + jiff::SignedDuration::from_hours(24))
                .strftime("%Y-%m-%dT10:00")
                .to_string(),
            description: None,
            dry_run: false,
        },
        None,
    )
    .unwrap();
    let guard = fixture.guard("unrestricted");
    let vault = vault_for(&fixture, &guard, "unrestricted");
    let plan = reminders::plan_chat_reminders(&vault).unwrap();
    let occurrence = plan
        .reminders
        .iter()
        .find(|r| r.path == path)
        .expect("task note reminder planned")
        .occurrence_id
        .clone();
    let outcome = reminders::run_reminder_action(
        &vault,
        &occurrence,
        "tomorrow",
        jiff::Timestamp::now().as_millisecond(),
    )
    .unwrap();
    assert!(outcome.starts_with("Snoozed until "), "{outcome}");
    let note = fixture.read(&path);
    assert!(note.contains("Snoozed"), "{note}");
    // Absolute times are RFC 3339 instants, as TaskNotes and its mdbase
    // schema expect, not floating `YYYY-MM-DDTHH:MM` wall-clock times.
    let times = note
        .lines()
        .filter_map(|line| line.split_once("absoluteTime: ").map(|(_, time)| time))
        .map(|time| time.trim().trim_matches(['\'', '"']))
        .collect::<Vec<_>>();
    assert_eq!(times.len(), 2, "{note}");
    for time in times {
        assert!(
            time.parse::<jiff::Timestamp>().is_ok() && time.ends_with('Z'),
            "{time} in {note}"
        );
    }
    let plan = reminders::plan_chat_reminders(&vault).unwrap();
    assert_eq!(
        plan.reminders.iter().filter(|r| r.path == path).count(),
        2,
        "the original and the snoozed reminder"
    );
}

#[test]
fn undo_reverts_the_last_capture_only_while_unchanged() {
    let fixture = Fixture::new(
        "[inbox]\npath = \"Inbox.md\"\nformat = \"- {text}\"\ntimestamp = false\n",
        &[("Inbox.md", "# Inbox\n")],
    );
    let guard = fixture.guard("unrestricted");
    let vault = vault_for(&fixture, &guard, "unrestricted");
    assert_eq!(parse_chat_message("/undo"), ChatCommand::Undo);

    let first = fixture.run("unrestricted", "first thought").unwrap();
    assert_eq!(first.undo.len(), 1);
    assert_eq!(first.undo[0].before.as_deref(), Some("# Inbox\n"));
    let reply = run_chat_undo(&vault, &first.undo).unwrap();
    assert_eq!(reply.text, "Undone: Inbox.md");
    assert_eq!(fixture.read("Inbox.md"), "# Inbox\n");
    assert!(run_chat_undo(&vault, &first.undo)
        .unwrap()
        .text
        .contains("changed since the capture"));

    // An edit after the capture blocks the undo.
    let second = fixture.run("unrestricted", "second thought").unwrap();
    fs::write(
        fixture.paths.vault_root().join("Inbox.md"),
        format!("{}- edited by hand\n", fixture.read("Inbox.md")),
    )
    .unwrap();
    let reply = run_chat_undo(&vault, &second.undo).unwrap();
    assert_eq!(
        reply.text,
        "Inbox.md changed since the capture; nothing was undone."
    );
    assert!(fixture.read("Inbox.md").contains("edited by hand"));

    // A created task note is removed again.
    let task = fixture.run("unrestricted", "/task Renew passport").unwrap();
    assert_eq!(task.undo[0].before, None);
    run_chat_undo(&vault, &task.undo).unwrap();
    assert!(!fixture
        .paths
        .vault_root()
        .join(&task.changed_paths[0])
        .exists());

    // Read-only profiles cannot undo.
    let readonly = fixture.guard("readonly");
    let third = fixture.run("unrestricted", "third").unwrap();
    assert!(run_chat_undo(&vault_for(&fixture, &readonly, "readonly"), &third.undo).is_err());
}

#[test]
fn undo_restores_and_removes_notes_an_mdbase_collection_manages() {
    let fixture = Fixture::new(
        "[inbox]\npath = \"Inbox.md\"\nformat = \"- {text}\"\ntimestamp = false\n",
        &[
            ("mdbase.yaml", "spec_version: '0.3.0'\n"),
            ("Inbox.md", "# Inbox\n"),
        ],
    );
    assert!(crate::notes::note_path_is_mdbase_managed(&fixture.paths, "Inbox.md", None).unwrap());
    let guard = fixture.guard("unrestricted");
    let vault = vault_for(&fixture, &guard, "unrestricted");

    let capture = fixture.run("unrestricted", "first thought").unwrap();
    let reply = run_chat_undo(&vault, &capture.undo).unwrap();
    assert_eq!(reply.text, "Undone: Inbox.md");
    assert_eq!(fixture.read("Inbox.md"), "# Inbox\n");

    // A capture that created the inbox note removes it again.
    fs::remove_file(fixture.paths.vault_root().join("Inbox.md")).unwrap();
    let created = fixture.run("unrestricted", "second thought").unwrap();
    assert_eq!(created.undo[0].before, None);
    run_chat_undo(&vault, &created.undo).unwrap();
    assert!(!fixture.paths.vault_root().join("Inbox.md").exists());
}

#[test]
fn markdown_attachments_in_a_collection_are_validated_records() {
    let fixture = Fixture::new(
        "[inbox]\npath = \"Inbox.md\"\nformat = \"- {text}\"\ntimestamp = false\n\
         [bot]\nattachment_folder = \"Clips\"\n",
        &[
            ("mdbase.yaml", "spec_version: '0.3.0'\n"),
            (
                "_types/clip.md",
                "---\nkind: mdbase.type\nname: clip\nmatch:\n  where:\n    type: clip\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\n    required: [source]\n---\n",
            ),
        ],
    );
    let guard = fixture.guard("unrestricted");
    let vault = vault_for(&fixture, &guard, "unrestricted");
    let send = |bytes: &[u8]| {
        run_chat_attachment(
            &vault,
            &ChatAttachment {
                file_name: "clip.md".to_string(),
                bytes: bytes.to_vec(),
                caption: None,
            },
        )
    };
    let error = send(b"---\ntype: clip\n---\nText\n").expect_err("missing source");
    assert!(error.to_string().contains("required"), "{error}");
    assert!(!fixture.paths.vault_root().join("Clips/clip.md").exists());

    let reply = send(b"---\ntype: clip\nsource: phone\n---\nText\n").expect("valid clip");
    assert!(fixture.paths.vault_root().join("Clips/clip.md").is_file());
    run_chat_undo(&vault, &reply.undo).expect("undo");
    assert!(!fixture.paths.vault_root().join("Clips/clip.md").exists());
}

#[test]
fn attachments_are_saved_and_embedded_with_their_caption() {
    let fixture = Fixture::new(
        "[inbox]\npath = \"Inbox.md\"\nformat = \"- {text}\"\ntimestamp = false\n\
         [bot]\nattachment_folder = \"Media/Bot\"\n",
        &[],
    );
    let guard = fixture.guard("unrestricted");
    let vault = vault_for(&fixture, &guard, "unrestricted");
    let attachment = ChatAttachment {
        file_name: "../My receipt?.pdf".to_string(),
        bytes: b"%PDF-1.4 fake".to_vec(),
        caption: Some("Hardware store".to_string()),
    };
    let reply = run_chat_attachment(&vault, &attachment).unwrap();
    assert_eq!(
        reply.text,
        "Saved Media/Bot/My-receipt-.pdf\nCaptured to Inbox.md"
    );
    assert_eq!(
        fs::read(fixture.paths.vault_root().join("Media/Bot/My-receipt-.pdf")).unwrap(),
        b"%PDF-1.4 fake"
    );
    assert!(fixture
        .read("Inbox.md")
        .contains("- Hardware store ![[Media/Bot/My-receipt-.pdf]]"));

    // Same name again: a free name, not an overwrite.
    let again = run_chat_attachment(&vault, &attachment).unwrap();
    assert!(
        again.text.starts_with("Saved Media/Bot/My-receipt--1.pdf"),
        "{}",
        again.text
    );

    // Undo removes the file together with its capture.
    assert_eq!(again.undo.len(), 2);
    run_chat_undo(&vault, &again.undo).unwrap();
    assert!(!fixture
        .paths
        .vault_root()
        .join("Media/Bot/My-receipt--1.pdf")
        .exists());
    assert!(!fixture.read("Inbox.md").contains("My-receipt--1"));

    let readonly = fixture.guard("readonly");
    assert!(run_chat_attachment(&vault_for(&fixture, &readonly, "readonly"), &attachment).is_err());
}

#[test]
fn file_names_are_sanitized() {
    assert_eq!(sanitize_file_name("photo.jpg"), "photo.jpg");
    assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
    assert_eq!(sanitize_file_name(".hidden"), "hidden");
    assert_eq!(sanitize_file_name("..."), "file");
    assert_eq!(sanitize_file_name("a b:c*d.txt"), "a-b-c-d.txt");
    let long = format!("{}.ogg", "x".repeat(200));
    let clean = sanitize_file_name(&long);
    assert!(clean.len() <= 100, "{clean}");
    assert_eq!(clean.rsplit_once('.').map(|(_, ext)| ext), Some("ogg"));
}

/// One clock for a test: the dates it writes into notes, the vault's today,
/// and the `now` the agenda reads all come from it, so a run that crosses
/// midnight cannot put them on different days.
#[derive(Clone, Copy)]
struct Clock(jiff::Timestamp);

impl Clock {
    /// A fixed morning, for tests that need no real time.
    fn fixed() -> Self {
        Self::at("2026-11-07T10:00:00Z")
    }

    fn at(instant: &str) -> Self {
        Self(instant.parse().unwrap())
    }

    /// The real time, read once: for tests whose fixtures carry real
    /// timestamps, such as Git commits.
    fn now() -> Self {
        Self(jiff::Timestamp::now())
    }

    fn ms(self) -> i64 {
        self.0.as_millisecond()
    }

    /// The UTC day `offset` days from this clock's.
    fn day(self, offset: i64) -> jiff::civil::Date {
        self.0
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date()
            .checked_add(jiff::Span::new().days(offset))
            .unwrap()
    }

    /// [`vault_for`] on this clock's day.
    fn vault<'a>(
        self,
        fixture: &'a Fixture,
        guard: &'a ProfilePermissionGuard,
        profile: &'a str,
    ) -> ChatVault<'a> {
        ChatVault {
            today: self.day(0),
            ..vault_for(fixture, guard, profile)
        }
    }
}

#[test]
fn digests_report_the_whole_day_of_a_vault() {
    let clock = Clock::fixed();
    let [long_ago, yesterday, today, soon, far] =
        [-10, -1, 0, 3, 30].map(|offset| clock.day(offset));
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"UTC\"\n\
         [periodic.daily]\nschedule_heading = \"Schedule\"\n\
         [inbox]\npath = \"Inbox\"\n",
        &[
            (
                "Tasks.md",
                &format!(
                    "- [ ] Renew passport 📅 {long_ago}\n\
                     - [ ] Pay rent 📅 {yesterday}\n\
                     - [ ] Water plants 📅 {today}\n\
                     - [ ] Call the bank ⏰ {today} 23:59\n\
                     - [ ] Book flights 📅 {soon}\n\
                     - [ ] Next month 📅 {far}\n\
                     - [x] Filed taxes ✅ {yesterday}\n"
                ),
            ),
            (
                &format!("Journal/Daily/{today}.md"),
                "## Schedule\n- all-day Offsite\n- 09:00 Standup\n",
            ),
            ("Inbox.md", "- idea one\n- idea two\n- [x] filed\n"),
        ],
    );
    let guard = fixture.guard("unrestricted");
    let vault = clock.vault(&fixture, &guard, "unrestricted");
    let now = clock.ms();
    let agenda = chat_vault_agenda(&vault, now).unwrap();

    let titles = |tasks: &[crate::agenda::AgendaTask]| {
        tasks
            .iter()
            .map(|task| task.title.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(titles(&agenda.overdue), ["Renew passport", "Pay rent"]);
    assert_eq!(
        agenda
            .slipping()
            .map(|task| task.days_late)
            .collect::<Vec<_>>(),
        [10]
    );
    assert_eq!(titles(&agenda.today_tasks), ["Water plants"]);
    assert_eq!(titles(&agenda.this_week), ["Book flights"]);
    assert_eq!(agenda.done_yesterday, ["Filed taxes"]);
    assert_eq!(agenda.inbox, Some(2));
    assert_eq!(
        agenda
            .events
            .iter()
            .map(|event| (event.time.as_deref(), event.title.as_str()))
            .collect::<Vec<_>>(),
        [(None, "Offsite"), (Some("09:00"), "Standup")]
    );
    assert_eq!(agenda.reminders.len(), 1);
    assert_eq!(agenda.reminders[0].time, "23:59");

    let digest = render_chat_digest(&[("notes".to_string(), agenda)]).expect("a digest");
    let text = digest.text;
    assert!(text.starts_with("☀️ Today, "), "{text}");
    assert!(
        !text.contains("📂"),
        "one vault needs no vault headings: {text}"
    );
    for expected in [
        "Overdue (2):\n• Renew passport · ",
        " (10 days late)\n• Pay rent · Yesterday\n",
        "Due today (1):\n• Water plants · Today\n",
        "Today's plan:\n• Offsite\n• 09:00 Standup\n",
        "Reminders today:\n• 23:59 Call the bank\n",
        "Later this week (1):\n• Book flights",
        "✅ Done yesterday (1): Filed taxes",
        "📥 2 entries in the inbox",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    assert!(!text.contains("Next month"), "{text}");
    // Done buttons for late and due-today tasks, bound to their vault.
    assert_eq!(digest.buttons.len(), 3);
    assert!(digest.buttons.iter().all(|(vault, _)| vault == "notes"));
}

#[test]
fn digests_keep_to_their_clock_at_midnight() {
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"UTC\"\n",
        &[(
            "Tasks.md",
            "- [ ] Water plants 📅 2026-11-07\n\
             - [ ] Dentist 📅 2026-11-08\n\
             - [ ] Call the bank ⏰ 2026-11-07 23:59\n\
             - [ ] Pack bags ⏰ 2026-11-08 00:00\n",
        )],
    );
    let guard = fixture.guard("unrestricted");
    let titles = |tasks: &[crate::agenda::AgendaTask]| {
        tasks
            .iter()
            .map(|task| task.title.clone())
            .collect::<Vec<_>>()
    };

    // A tenth of a second before midnight it is still the 7th: the minute
    // left reaches past midnight, but tomorrow's reminder stays tomorrow's.
    let clock = Clock::at("2026-11-07T23:59:59.9Z");
    let vault = clock.vault(&fixture, &guard, "unrestricted");
    let agenda = chat_vault_agenda(&vault, clock.ms()).unwrap();
    assert_eq!(agenda.today, "2026-11-07");
    assert!(agenda.overdue.is_empty());
    assert_eq!(titles(&agenda.today_tasks), ["Water plants"]);
    assert_eq!(titles(&agenda.this_week), ["Dentist"]);
    assert!(agenda.reminders.is_empty(), "{:?}", agenda.reminders);
    let text = render_chat_digest(&[("notes".to_string(), agenda)])
        .expect("a digest")
        .text;
    assert!(text.starts_with("☀️ Today, Sat 7 Nov"), "{text}");
    assert!(
        text.contains("Due today (1):\n• Water plants · Today\n"),
        "{text}"
    );
    assert!(text.contains("• Dentist · Tomorrow"), "{text}");

    // Just after midnight the same tasks move on a day.
    let clock = Clock::at("2026-11-08T00:00:00.1Z");
    let vault = clock.vault(&fixture, &guard, "unrestricted");
    let agenda = chat_vault_agenda(&vault, clock.ms()).unwrap();
    assert_eq!(agenda.today, "2026-11-08");
    assert_eq!(titles(&agenda.overdue), ["Water plants"]);
    assert_eq!(titles(&agenda.today_tasks), ["Dentist"]);
    let text = render_chat_digest(&[("notes".to_string(), agenda)])
        .expect("a digest")
        .text;
    assert!(text.starts_with("☀️ Today, Sun 8 Nov"), "{text}");
    assert!(text.contains("• Water plants · Yesterday"), "{text}");
}

#[test]
fn agendas_cover_another_day() {
    let clock = Clock::fixed();
    let [before, yesterday, today, tomorrow, later] =
        [-2, -1, 0, 1, 3].map(|offset| clock.day(offset));
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"UTC\"\n\
         [periodic.daily]\nschedule_heading = \"Schedule\"\n\
         [inbox]\npath = \"Inbox\"\n",
        &[
            (
                "Tasks.md",
                &format!(
                    "- [ ] Old errand 📅 {before}\n\
                     - [ ] Water plants 📅 {today}\n\
                     - [ ] Dentist 📅 {tomorrow}\n\
                     - [ ] Book flights 📅 {later}\n\
                     - [ ] Call the bank ⏰ {today} 23:59\n\
                     - [ ] Pack bags ⏰ {tomorrow} 08:00\n\
                     - [x] Filed taxes ✅ {yesterday}\n"
                ),
            ),
            (
                &format!("Journal/Daily/{tomorrow}.md"),
                "## Schedule\n- 10:00 Workshop\n",
            ),
            ("Inbox.md", "- idea\n"),
        ],
    );
    let guard = fixture.guard("unrestricted");
    let vault = clock.vault(&fixture, &guard, "unrestricted");
    let now = clock.ms();
    let agenda = chat_vault_agenda_for(&vault, now, Some(tomorrow)).unwrap();

    let titles = |tasks: &[crate::agenda::AgendaTask]| {
        tasks
            .iter()
            .map(|task| task.title.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(agenda.day, tomorrow.to_string());
    assert_eq!(agenda.today, today.to_string());
    // Late and due are counted from the agenda's day.
    assert_eq!(titles(&agenda.overdue), ["Old errand", "Water plants"]);
    assert_eq!(titles(&agenda.today_tasks), ["Dentist"]);
    assert_eq!(titles(&agenda.this_week), ["Book flights"]);
    assert_eq!(
        agenda
            .reminders
            .iter()
            .map(|reminder| (reminder.time.as_str(), reminder.title.as_str()))
            .collect::<Vec<_>>(),
        [("08:00", "Pack bags")]
    );
    assert_eq!(agenda.events.len(), 1);
    // Yesterday's completions and the inbox belong to today's agenda only.
    assert!(agenda.done_yesterday.is_empty());
    assert_eq!(agenda.inbox, None);

    let text = render_chat_agenda(&[("notes".to_string(), agenda)], tomorrow, today).text;
    assert!(text.starts_with("📅 Tomorrow, "), "{text}");
    for expected in [
        "Due tomorrow (1):\n• Dentist",
        "Plan for tomorrow:\n• 10:00 Workshop\n",
        "Reminders tomorrow:\n• 08:00 Pack bags\n",
        "The week after (1):\n• Book flights",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }

    // A day long past has no reminders still to come.
    let past = chat_vault_agenda_for(&vault, now, Some(clock.day(-30))).unwrap();
    assert!(past.reminders.is_empty());
}

#[test]
fn agendas_list_what_was_captured_yesterday() {
    let clock = Clock::fixed();
    let [before, yesterday] = [-2, -1].map(|offset| clock.day(offset));
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"UTC\"\n\
         [bot]\ndaily_heading = \"## Notes\"\n\
         [inbox]\npath = \"Inbox\"\nformat = \"- {date} {time} {text}\"\ntimestamp = false\n",
        &[
            (
                &format!("Journal/Daily/{yesterday}.md"),
                "## Plan\n- not a capture\n## Notes\n- 09:12 call back Anna\n\
                 - 18:00 [[Idea]] about gardens\n  - nested detail\n",
            ),
            (
                "Inbox.md",
                &format!(
                    "- {yesterday} 07:30 buy milk\n- {before} 08:00 older idea\n\
                     - [x] {yesterday} 09:00 already filed\n"
                ),
            ),
        ],
    );
    let guard = fixture.guard("unrestricted");
    let vault = clock.vault(&fixture, &guard, "unrestricted");
    let now = clock.ms();
    let agenda = chat_vault_agenda(&vault, now).unwrap();
    assert_eq!(
        agenda.captured_yesterday,
        ["call back Anna", "[[Idea]] about gardens", "buy milk"]
    );
    let text = render_chat_digest(&[("notes".to_string(), agenda)])
        .expect("captures alone are worth a digest")
        .text;
    assert!(
        text.contains("📝 Captured yesterday (3):\n• call back Anna\n"),
        "{text}"
    );

    // Not on another day's agenda, and not through a profile that cannot
    // read the notes.
    let tomorrow = chat_vault_agenda_for(&vault, now, Some(clock.day(1))).unwrap();
    assert!(tomorrow.captured_yesterday.is_empty());
    fs::write(
        fixture.paths.vulcan_dir().join("config.local.toml"),
        "[permissions.profiles.work]\nread = { allow = [\"folder:Work/**\"] }\nwrite = \"none\"\n",
    )
    .unwrap();
    let restricted = fixture.guard("work");
    let vault = clock.vault(&fixture, &restricted, "work");
    assert!(chat_vault_agenda(&vault, now)
        .unwrap()
        .captured_yesterday
        .is_empty());
}

#[test]
fn agendas_mark_tasks_postponed_again_and_again() {
    let clock = Clock::now();
    let [today, d1, d2, d3] = [0, 1, 2, 3].map(|offset| clock.day(offset));
    let tasks = |report: jiff::civil::Date, standup: jiff::civil::Date, mum: jiff::civil::Date| {
        format!(
            "- [ ] Write report 📅 {report}\n\
             - [ ] Standup 🔁 every day 📅 {standup}\n\
             - [ ] Call mum 📅 {mum}\n"
        )
    };
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"UTC\"\n",
        &[("Tasks.md", &tasks(d1, d1, d1))],
    );
    let root = fixture.paths.vault_root().to_path_buf();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(status.status.success(), "{status:?}");
    };
    let commit = |text: &str| {
        fs::write(root.join("Tasks.md"), text).unwrap();
        git(&["add", "Tasks.md"]);
        git(&["commit", "-q", "-m", "edit"]);
    };
    git(&["init", "-q"]);
    commit(&tasks(d1, d1, d1));
    // The report moves later twice; the recurring standup moves on as it is
    // completed; the call moves earlier.
    commit(&tasks(d2, d2, today));
    commit(&tasks(d3, d2, today));

    let guard = fixture.guard("unrestricted");
    let vault = clock.vault(&fixture, &guard, "unrestricted");
    let agenda = chat_vault_agenda(&vault, clock.ms()).unwrap();
    let postponed = agenda
        .today_tasks
        .iter()
        .chain(&agenda.this_week)
        .map(|task| (task.title.as_str(), task.postponed))
        .collect::<Vec<_>>();
    assert_eq!(
        postponed,
        [("Call mum", 0), ("Standup", 0), ("Write report", 2)]
    );
    let text = render_chat_digest(&[("notes".to_string(), agenda)])
        .unwrap()
        .text;
    assert!(text.contains("• Write report · "), "{text}");
    assert!(text.contains(" (postponed 2×)"), "{text}");
    assert_eq!(text.matches("postponed").count(), 1, "{text}");
}

#[test]
fn agenda_days_and_empty_agendas_read_naturally() {
    let clock = Clock::fixed();
    let fixture = Fixture::new("[tasks.reminders]\ntimezone = \"UTC\"\n", &[]);
    let guard = fixture.guard("unrestricted");
    let vault = clock.vault(&fixture, &guard, "unrestricted");
    let now = clock.ms();
    let today = vault.today;
    for (text, expected) in [
        ("", Some(today)),
        ("Today", Some(today)),
        ("tomorrow", today.tomorrow().ok()),
        ("yesterday", today.yesterday().ok()),
        ("2031-04-05", Some(jiff::civil::date(2031, 4, 5))),
        ("banana", None),
    ] {
        assert_eq!(
            parse_chat_agenda_day(&vault, text, now),
            expected,
            "{text:?}"
        );
    }
    assert_eq!(
        parse_chat_message("/agenda friday"),
        ChatCommand::Agenda {
            day: "friday".to_string()
        }
    );
    assert_eq!(
        parse_chat_message("/agenda"),
        ChatCommand::Agenda { day: String::new() }
    );

    let tomorrow = today.tomorrow().unwrap();
    let empty = render_chat_agenda(&[], tomorrow, today);
    assert_eq!(empty.text, "Nothing on the agenda for tomorrow.");
    assert!(empty.buttons.is_empty());
    let far = jiff::civil::date(2031, 4, 5);
    assert!(render_chat_agenda(&[], far, today)
        .text
        .starts_with("Nothing on the agenda for Sat 5 Apr"));
}

#[test]
fn digests_respect_the_permission_profile() {
    let clock = Clock::fixed();
    let today = clock.day(0);
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"UTC\"\n",
        &[
            ("Work/Tasks.md", &format!("- [ ] Ship release 📅 {today}\n")),
            (
                "Private/Tasks.md",
                &format!("- [ ] Secret errand 📅 {today}\n"),
            ),
            ("Inbox.md", "- private idea\n"),
        ],
    );
    fs::write(
        fixture.paths.vulcan_dir().join("config.local.toml"),
        "[permissions.profiles.work]\nread = { allow = [\"folder:Work/**\"] }\nwrite = \"none\"\n",
    )
    .unwrap();
    let guard = fixture.guard("work");
    let vault = clock.vault(&fixture, &guard, "work");
    let agenda = chat_vault_agenda(&vault, clock.ms()).unwrap();
    assert_eq!(agenda.today_tasks.len(), 1);
    assert_eq!(agenda.today_tasks[0].title, "Ship release");
    assert_eq!(agenda.inbox, None, "the inbox note is not readable");
}

#[test]
fn digests_include_readable_calendar_and_contact_sources() {
    use crate::pim::replica::{meta, replica_path, Replica, Resource};
    let clock = Clock::fixed();
    let today = clock.day(0);
    let compact = today.strftime("%Y%m%d").to_string();
    let birthday = today.strftime("%m%d").to_string();
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"UTC\"\n\
         [integrations.routes.team]\nconnector = \"webcal\"\nprofile = \"team\"\ndirection = \"pull\"\nauthority = \"remote\"\n\
         [integrations.routes.people]\nconnector = \"carddav\"\nprofile = \"people\"\ndirection = \"pull\"\nauthority = \"remote\"\n",
        &[("Notes.md", "body\n")],
    );
    let store = |name: &str, body: String| {
        let mut replica = Replica::open(&replica_path(&fixture.paths, name)).unwrap();
        replica
            .replace_all(
                &[Resource {
                    href: "item".into(),
                    etag: None,
                    body: body.into_bytes(),
                }],
                &[(meta::REFRESHED, Some("1"))],
            )
            .unwrap();
    };
    store(
        "team",
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:review\r\nDTSTART:{compact}T120000Z\r\nSUMMARY:Design review\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:off\r\nDTSTART:{compact}T150000Z\r\nSTATUS:CANCELLED\r\nSUMMARY:Cancelled call\r\nEND:VEVENT\r\nBEGIN:VTODO\r\nUID:milk\r\nSUMMARY:Buy milk\r\nDUE;VALUE=DATE:{compact}\r\nEND:VTODO\r\nBEGIN:VTODO\r\nUID:someday\r\nSUMMARY:Someday\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
        ),
    );
    store(
        "people",
        format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Kim\r\nBDAY:--{birthday}\r\nEND:VCARD\r\n"),
    );
    fs::write(
        fixture.paths.vulcan_dir().join("config.local.toml"),
        "[permissions.profiles.notes-only]\nread = \"all\"\nwrite = \"none\"\n\
         [permissions.profiles.team-only]\nread = \"all\"\nwrite = \"none\"\nsources = { read = [\"team\"] }\n",
    )
    .unwrap();
    let now = clock.ms();

    let guard = fixture.guard("unrestricted");
    let agenda = chat_vault_agenda(&clock.vault(&fixture, &guard, "unrestricted"), now).unwrap();
    assert_eq!(
        agenda
            .events
            .iter()
            .map(|event| (
                event.time.as_deref(),
                event.title.as_str(),
                event.source.as_deref()
            ))
            .collect::<Vec<_>>(),
        [(Some("12:00"), "Design review", Some("team"))]
    );
    assert_eq!(agenda.birthdays[0].name, "Kim");
    assert_eq!(agenda.source_tasks.len(), 1);
    assert_eq!(agenda.source_tasks[0].days_late, 0);
    let text = render_chat_digest(&[("notes".to_string(), agenda)])
        .expect("a digest")
        .text;
    assert!(
        text.contains("Today's plan:\n• 12:00 Design review"),
        "{text}"
    );
    assert!(text.contains("Birthdays today:\n• 🎂 Kim"), "{text}");
    assert!(
        text.contains("Task lists (1):\n• Buy milk · Today [team]"),
        "{text}"
    );

    let guard = fixture.guard("notes-only");
    let agenda = chat_vault_agenda(&clock.vault(&fixture, &guard, "notes-only"), now).unwrap();
    assert!(agenda.events.is_empty() && agenda.birthdays.is_empty());
    assert!(agenda.source_tasks.is_empty());

    let guard = fixture.guard("team-only");
    let agenda = chat_vault_agenda(&clock.vault(&fixture, &guard, "team-only"), now).unwrap();
    assert_eq!(agenda.events.len(), 1);
    assert!(
        agenda.birthdays.is_empty(),
        "the contact source is not named"
    );
}

#[test]
fn meetings_list_todays_events_and_create_their_notes() {
    use crate::pim::replica::{replica_path, Replica, Resource};
    let clock = Clock::fixed();
    let compact = clock.day(0).strftime("%Y%m%d").to_string();
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"UTC\"\n\
         [integrations.routes.team]\nconnector = \"webcal\"\nprofile = \"team\"\ndirection = \"pull\"\nauthority = \"remote\"\n",
        &[("Notes.md", "body\n")],
    );
    Replica::open(&replica_path(&fixture.paths, "team"))
        .unwrap()
        .replace_all(
            &[Resource {
                href: "feed".into(),
                etag: None,
                body: format!(
                    "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:review\r\nDTSTART:{compact}T120000Z\r\nDTEND:{compact}T130000Z\r\nSUMMARY:Design review\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
                )
                .into_bytes(),
            }],
            &[],
        )
        .unwrap();
    let guard = fixture.guard("unrestricted");
    let vault = clock.vault(&fixture, &guard, "unrestricted");
    let reply = run_chat_command(&vault, &parse_chat_message("/meetings")).unwrap();
    assert!(
        reply.text.contains("• 12:00 Design review"),
        "{}",
        reply.text
    );
    let action = reply.buttons[0].action.clone();
    let created = run_chat_action(&vault, &action).unwrap();
    let path = format!("Meetings/{} Design review.md", clock.day(0));
    assert!(fixture.paths.vault_root().join(&path).is_file());
    assert_eq!(created.changed_paths, [path]);
    assert!(run_chat_action(&vault, &action).is_err(), "created once");
}

#[test]
fn meetings_keep_to_their_clock_at_midnight() {
    use crate::pim::replica::{replica_path, Replica, Resource};
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"UTC\"\n\
         [integrations.routes.team]\nconnector = \"webcal\"\nprofile = \"team\"\ndirection = \"pull\"\nauthority = \"remote\"\n",
        &[("Notes.md", "body\n")],
    );
    let event = |uid: &str, start: &str, end: &str, summary: &str| {
        format!(
            "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:{start}\r\nDTEND:{end}\r\nSUMMARY:{summary}\r\nEND:VEVENT\r\n"
        )
    };
    Replica::open(&replica_path(&fixture.paths, "team"))
        .unwrap()
        .replace_all(
            &[Resource {
                href: "feed".into(),
                etag: None,
                body: format!(
                    "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{}{}END:VCALENDAR\r\n",
                    event("late", "20261107T233000Z", "20261107T235500Z", "Late call"),
                    event(
                        "early",
                        "20261108T000500Z",
                        "20261108T003000Z",
                        "Early call"
                    ),
                )
                .into_bytes(),
            }],
            &[],
        )
        .unwrap();
    let guard = fixture.guard("unrestricted");

    // A tenth of a second before midnight only the 7th's call is today's.
    let clock = Clock::at("2026-11-07T23:59:59.9Z");
    let vault = clock.vault(&fixture, &guard, "unrestricted");
    let reply = run_chat_command(&vault, &parse_chat_message("/meetings")).unwrap();
    assert_eq!(reply.text, "Today's events:\n• 23:30 Late call");

    // Just after midnight the 8th's call is, and its note is dated the 8th.
    let clock = Clock::at("2026-11-08T00:00:00.1Z");
    let vault = clock.vault(&fixture, &guard, "unrestricted");
    let reply = run_chat_command(&vault, &parse_chat_message("/meetings")).unwrap();
    assert_eq!(reply.text, "Today's events:\n• 00:05 Early call");
    let created = run_chat_action(&vault, &reply.buttons[0].action).unwrap();
    assert_eq!(created.changed_paths, ["Meetings/2026-11-08 Early call.md"]);
}

#[test]
fn digests_merge_vaults_into_one_message() {
    use crate::agenda::{AgendaTask, VaultAgenda};
    let clock = Clock::fixed();
    let today = clock.day(0).to_string();
    let task = |title: &str| AgendaTask {
        reference: format!("{title}.md"),
        title: title.to_string(),
        date: today.clone(),
        days_late: 0,
        postponed: 0,
    };
    let quiet = VaultAgenda {
        today: today.clone(),
        ..VaultAgenda::default()
    };
    let vaults = [
        (
            "work".to_string(),
            VaultAgenda {
                today_tasks: vec![task("Ship release")],
                ..quiet.clone()
            },
        ),
        ("empty".to_string(), quiet.clone()),
        (
            "home".to_string(),
            VaultAgenda {
                today_tasks: vec![task("Water plants")],
                ..quiet.clone()
            },
        ),
    ];
    let digest = render_chat_digest(&vaults).expect("a digest");
    assert!(
        digest
            .text
            .contains("📂 work\n\nDue today (1):\n• Ship release"),
        "{}",
        digest.text
    );
    assert!(digest
        .text
        .contains("📂 home\n\nDue today (1):\n• Water plants"));
    assert!(!digest.text.contains("empty"), "{}", digest.text);
    assert_eq!(
        digest
            .buttons
            .iter()
            .map(|(vault, _)| vault.as_str())
            .collect::<Vec<_>>(),
        ["work", "home"]
    );
    assert_eq!(render_chat_digest(&[("empty".to_string(), quiet)]), None);
    assert_eq!(render_chat_digest(&[]), None);
}

#[test]
fn replies_reschedule_tasks_in_their_own_date_field() {
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"UTC\"\n[tasknotes]\nnlp_default_to_scheduled = true\n",
        &[("Calls.md", "- [ ] Call the bank 📅 2026-11-08\n")],
    );
    let guard = fixture.guard("unrestricted");
    let vault = vault_for(&fixture, &guard, "unrestricted");
    let now = jiff::Timestamp::now().as_millisecond();
    let created =
        run_chat_command(&vault, &parse_chat_message("/task Renew passport tomorrow")).unwrap();
    let Some(ChatReplyTarget::Task { task }) = created.reply_target else {
        panic!("a created task is a reply target");
    };

    let hint = run_chat_reschedule(&vault, &task, "whenever", now).unwrap();
    assert_eq!(hint.text, CHAT_WHEN_HINT);
    let moved = run_chat_reschedule(&vault, &task, "2026-12-01 10:00", now).unwrap();
    assert!(
        moved.text.starts_with("Moved: Renew passport\nScheduled: "),
        "{}",
        moved.text
    );
    let note = fixture.read(&task);
    assert!(note.contains("scheduled: 2026-12-01T10:00"), "{note}");
    assert!(!note.contains("due:"), "{note}");

    let moved = run_chat_reschedule(&vault, "Calls.md:1", "2026-12-02", now).unwrap();
    assert!(moved.text.contains("Due: "), "{}", moved.text);
    assert!(fixture.read("Calls.md").contains("📅 2026-12-02"));
}

/// Serve each response in turn to one connection apiece, on loopback.
#[cfg(feature = "web")]
fn serve_http(responses: Vec<String>) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for response in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut request = [0_u8; 4096];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(response.as_bytes());
        }
    });
    base
}

#[cfg(feature = "web")]
#[test]
fn lone_links_are_captured_with_their_page_title() {
    let page = "<html><head><title>Rust &amp; Vulcan</title></head></html>";
    let base = serve_http(vec![
        "HTTP/1.1 301 Moved\r\nLocation: /article\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_string(),
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
            page.len()
        ),
    ]);
    let fixture = Fixture::new(
        "[inbox]\npath = \"Inbox.md\"\nformat = \"- {text}\"\ntimestamp = false\n",
        &[],
    );
    fixture
        .run("unrestricted", &format!("{base}/short"))
        .unwrap();
    assert!(
        fixture
            .read("Inbox.md")
            .contains(&format!("- [Rust & Vulcan]({base}/short)")),
        "{}",
        fixture.read("Inbox.md")
    );

    // Off, or not a lone link: captured as sent, without fetching.
    fs::write(
        fixture.paths.config_file(),
        "[inbox]\npath = \"Inbox.md\"\nformat = \"- {text}\"\ntimestamp = false\n[bot]\nlink_titles = false\n",
    )
    .unwrap();
    fixture
        .run("unrestricted", "https://example.invalid/x")
        .unwrap();
    fixture
        .run("unrestricted", "see https://example.invalid/y later")
        .unwrap();
    let inbox = fixture.read("Inbox.md");
    assert!(inbox.contains("- https://example.invalid/x\n"), "{inbox}");
    assert!(
        inbox.contains("- see https://example.invalid/y later"),
        "{inbox}"
    );
}

const QUICKADD_CONFIG: &str = r###"
[templates]
obsidian_folder = "Templates"
[[quickadd.capture_choices]]
id = "log"
name = "Log"
capture_to = "Journal/{{DATE:YYYY}}"
format = "- {{VALUE}}"
[quickadd.capture_choices.create_file_if_missing]
enabled = true
[quickadd.capture_choices.insert_after]
heading = "## Log"

[[quickadd.capture_choices]]
id = "log-work"
name = "Log work"
capture_to = "Work.md"
task = true

[[quickadd.capture_choices]]
id = "here"
name = "Here"
capture_to_active_file = true

[[quickadd.template_choices]]
id = "project"
name = "Project"
template_path = "Templates/Project.md"
file_name_format = "{{VALUE}}"
[quickadd.template_choices.folder]
folders = ["Projects"]
"###;

#[test]
fn quickadd_lists_and_runs_choices_by_name() {
    let year = jiff::Zoned::now().strftime("%Y").to_string();
    let fixture = Fixture::new(
        QUICKADD_CONFIG,
        &[
            ("Work.md", "# Work\n"),
            ("Templates/Project.md", "# Project\n\nStatus: new\n"),
        ],
    );
    assert_eq!(
        parse_chat_message("/qa"),
        ChatCommand::QuickAdd {
            input: String::new()
        }
    );
    assert!(!parse_chat_message("/qa").writes(), "listing is a read");
    assert!(parse_chat_message("/qa log x").writes());

    let list = fixture.run("unrestricted", "/qa").unwrap();
    assert!(list.text.contains("• Log (capture)"), "{}", list.text);
    assert!(list.text.contains("• Project (new note)"), "{}", list.text);

    // "Log work" wins over "Log" as the longer match; the choice adds a task.
    let reply = fixture
        .run("unrestricted", "/qa log WORK fix the build")
        .unwrap();
    assert_eq!(reply.text, "Added to Work.md (Log work)");
    assert!(fixture.read("Work.md").contains("- [ ] fix the build"));
    assert_eq!(reply.undo.len(), 1);

    // A missing target is created, then the line goes under the heading.
    let journal = format!("Journal/{year}.md");
    let reply = fixture.run("unrestricted", "/qa Log slept well").unwrap();
    assert_eq!(reply.text, format!("Created {journal} (Log)"));
    assert_eq!(reply.changed_paths, vec![journal.clone()]);
    assert!(fixture.read(&journal).contains("- slept well"));
    assert_eq!(reply.undo[0].before, None, "undo removes the new note");

    let reply = fixture.run("unrestricted", "/qa project Garden").unwrap();
    assert_eq!(reply.text, "Created Projects/Garden.md (Project)");
    assert!(fixture.read("Projects/Garden.md").contains("Status: new"));
    let error = fixture
        .run("unrestricted", "/qa project Garden")
        .unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error}");

    let error = fixture.run("unrestricted", "/qa here text").unwrap_err();
    assert!(error.to_string().contains("active file"), "{error}");
    let reply = fixture.run("unrestricted", "/qa nothing like it").unwrap();
    assert!(reply.text.starts_with("No QuickAdd choice matches."));
    assert!(fixture.run("readonly", "/qa log work x").is_err());
}

#[test]
fn rejected_writes_are_explained_for_chat() {
    let error = AppError::operation_with_code(
        "validation_failed",
        "mdbase validation rejected the managed note write: format_invalid in Tasks/a.md (scheduled): \"x\" is not a \"date\"; schema_required in Tasks/a.md: \"id\" is a required property; use explicit raw repair only when preserving invalid source is intentional",
    );
    assert_eq!(
        chat_error_text(&error),
        "Not saved: this change would break the note's schema, so nothing was written.\n\
         • format_invalid in Tasks/a.md (scheduled): \"x\" is not a \"date\"\n\
         • schema_required in Tasks/a.md: \"id\" is a required property\n\
         Problems the note already had do not block a change, so the value above came from \
         this command: check what you sent. If it looks right, Vulcan wrote it wrongly; \
         please report it."
    );
    assert_eq!(
        chat_error_text(&AppError::operation("no such task")),
        "Error: no such task"
    );
}

#[test]
fn validation_checks_announce_each_new_problem_once() {
    let task_type = "---\nkind: mdbase.type\nname: task\nmatch:\n  where:\n    type: task\nschema:\n  dialect: json-schema-2020-12\n  value: {type: object, properties: {due: {type: string, format: date}}}\n---\n";
    let fixture = Fixture::new(
        "",
        &[
            ("mdbase.yaml", "spec_version: '0.3.0'\n"),
            ("_types/task.md", task_type),
            ("ok.md", "---\ntype: task\ndue: 2026-11-08\n---\n"),
            ("bad.md", "---\ntype: task\ndue: soon\n---\n"),
        ],
    );
    let guard = fixture.guard("unrestricted");
    let vault = ChatVault {
        paths: &fixture.paths,
        guard: &guard,
        profile: "unrestricted",
        gate: &Ungated,
        today: jiff::civil::date(2026, 11, 7),
    };
    let first = validation::chat_validation_check(&vault, "notes", &[]).unwrap();
    assert_eq!(first.problems.len(), 1, "{:?}", first.problems);
    assert!(
        first.problems[0].starts_with("bad.md (due): "),
        "{:?}",
        first.problems
    );
    let alert = first.alert.expect("a new problem is announced").text;
    assert!(
        alert.starts_with("⚠️ Notes in notes that fail their mdbase schema:\n• bad.md (due): "),
        "{alert}"
    );

    let again = validation::chat_validation_check(&vault, "notes", &first.problems).unwrap();
    assert_eq!(again.problems, first.problems);
    assert!(again.alert.is_none(), "a reported problem is not repeated");

    fs::write(
        fixture.paths.vault_root().join("worse.md"),
        "---\ntype: task\ndue: later\n---\n",
    )
    .unwrap();
    let next = validation::chat_validation_check(&vault, "notes", &again.problems).unwrap();
    assert_eq!(next.problems.len(), 2);
    let alert = next.alert.expect("the new problem is announced").text;
    assert!(
        alert.contains("worse.md") && !alert.contains("bad.md"),
        "{alert}"
    );

    fs::remove_file(fixture.paths.vault_root().join("mdbase.yaml")).unwrap();
    let none = validation::chat_validation_check(&vault, "notes", &next.problems).unwrap();
    assert!(none.problems.is_empty() && none.alert.is_none());
}

#[test]
fn source_reminders_join_the_plan_for_their_recipients() {
    let fixture = Fixture::new(
        "[tasks.reminders]\ntimezone = \"UTC\"\n\n\
         [integrations.profiles.team]\nconnector = \"webcal\"\nurl = \"https://example.com/team.ics\"\n\n\
         [integrations.routes.team]\nconnector = \"webcal\"\nprofile = \"team\"\ndirection = \"pull\"\nauthority = \"remote\"\n\n\
         [integrations.routes.team.reminders]\nmode = \"rules\"\nrules = [{ before = \"15m\" }]\nrecipients = [\"eric\"]\n",
        &[],
    );
    let mut replica = crate::pim::replica::Replica::open(&crate::pim::replica::replica_path(
        &fixture.paths,
        "team",
    ))
    .unwrap();
    replica
        .replace_all(
            &[crate::pim::replica::Resource {
                href: "feed".into(),
                etag: None,
                body: b"BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:review\r\nDTSTART:20261107T090000Z\r\nSUMMARY:Review\r\nLOCATION:Room 2\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n".to_vec(),
            }],
            &[],
        )
        .unwrap();
    let guard = fixture.guard("unrestricted");
    let vault = vault_for(&fixture, &guard, "unrestricted");
    let now = "2026-11-07T08:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_millisecond();
    let mut plan = reminders::plan_chat_reminders(&vault).unwrap();
    reminders::add_source_reminders(&mut plan, &vault, &["eric"], now).unwrap();
    assert_eq!(plan.sources_from_ms, Some(now - plan.catch_up_ms));
    let source = plan
        .reminders
        .iter()
        .find(|r| r.occurrence_id.starts_with("pim:"))
        .expect("the event is planned");
    assert_eq!(
        source.occurrence_id,
        "pim:team:review:2026-11-07T09:00:00Z:rule0"
    );
    assert_eq!(source.notify_ms, now + 45 * 60 * 1_000);
    assert!(source.actions.is_empty(), "nothing to complete or snooze");
    assert!(source
        .message(false)
        .starts_with("📅 Review\nteam · Room 2\n"));
    assert!(source.message(false).ends_with("09:00"));

    let mut other = reminders::plan_chat_reminders(&vault).unwrap();
    reminders::add_source_reminders(&mut other, &vault, &["someone-else"], now).unwrap();
    assert!(other
        .reminders
        .iter()
        .all(|r| !r.occurrence_id.starts_with("pim:")));
}
