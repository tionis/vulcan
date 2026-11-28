//! Quick capture into the configured inbox note.

use crate::templates::{template_variables_for_path, TemplateTimestamp, TemplateVariables};
use crate::AppError;
use vulcan_core::paths::{normalize_relative_input_path, RelativePathOptions};
use vulcan_core::{InboxConfig, VaultPaths};

/// The inbox note's vault-relative path (`inbox.path`, `.md` added).
pub fn inbox_path(config: &InboxConfig) -> Result<String, AppError> {
    normalize_relative_input_path(
        &config.path,
        RelativePathOptions {
            expected_extension: Some("md"),
            append_extension_if_missing: true,
        },
    )
    .map_err(AppError::operation)
}

/// The number of open entries in the inbox note `text`; see
/// [`open_list_entries`].
#[must_use]
pub fn count_inbox_entries(text: &str, heading: Option<&str>) -> usize {
    open_list_entries(text, heading).len()
}

/// The open entries in `text`: top-level list items, under `heading` when
/// one is given, that are not checked-off tasks. Each is the item's text
/// after its list marker.
#[must_use]
pub fn open_list_entries<'a>(text: &'a str, heading: Option<&str>) -> Vec<&'a str> {
    let heading = heading.map(|heading| heading.trim().trim_start_matches('#').trim());
    let mut inside = heading.is_none();
    let mut level = 0;
    let mut entries = Vec::new();
    for line in text.lines() {
        let hashes = line.chars().take_while(|c| *c == '#').count();
        if hashes > 0 && line[hashes..].starts_with(' ') {
            if let Some(heading) = heading {
                if line[hashes..].trim() == heading {
                    inside = true;
                    level = hashes;
                } else if inside && hashes <= level {
                    inside = false;
                }
            }
            continue;
        }
        let Some(item) = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .or_else(|| line.strip_prefix("+ "))
        else {
            continue;
        };
        let done = item
            .strip_prefix('[')
            .and_then(|rest| rest.chars().next())
            .is_some_and(|mark| matches!(mark, 'x' | 'X' | '-'));
        if inside && !done {
            entries.push(item.trim());
        }
    }
    entries
}

/// Fill `inbox.format` placeholders (`{text}`, `{date}`, `{time}`,
/// `{datetime}`).
#[must_use]
pub fn render_inbox_entry(format: &str, text: &str, variables: &TemplateVariables) -> String {
    format
        .replace("{text}", text.trim_end())
        .replace("{date}", &variables.date)
        .replace("{time}", &variables.time)
        .replace("{datetime}", &variables.datetime)
}

/// The inbox note's path and its text after capturing `text` into
/// `current` (the note's current text, empty when it does not exist yet):
/// the entry is formatted, timestamped when configured, and appended under
/// `inbox.heading` or at the end.
pub fn plan_inbox_capture(
    paths: &VaultPaths,
    current: &str,
    text: &str,
) -> Result<(String, String), AppError> {
    let config = vulcan_core::load_vault_config(paths).config.inbox;
    let path = inbox_path(&config)?;
    let variables = template_variables_for_path(&path, TemplateTimestamp::current());
    let rendered = render_inbox_entry(&config.format, text, &variables);
    let entry = config.stamp_entry(rendered, &variables.datetime);
    let updated = match config.heading.as_deref() {
        Some(heading) => crate::notes::append_entry_under_heading(current, heading, &entry),
        None => crate::notes::append_entry_at_end(current, &entry),
    };
    Ok((path, updated))
}

/// Captures `text` into the configured inbox note, creating it when it does
/// not exist, and returns the note's vault-relative path. The caller checks
/// write access, refreshes the cache, and auto-commits.
pub fn write_inbox_capture(
    paths: &VaultPaths,
    text: &str,
    permission_profile: Option<&str>,
    verbosity: vulcan_core::Verbosity,
) -> Result<String, AppError> {
    let relative_path = inbox_path(&vulcan_core::load_vault_config(paths).config.inbox)?;
    let absolute_path = paths.vault_root().join(&relative_path);
    if let Some(parent) = absolute_path.parent() {
        std::fs::create_dir_all(parent).map_err(AppError::operation)?;
    }
    let existing = crate::notes::read_note_for_update(paths, &relative_path)?;
    let (_, updated) = plan_inbox_capture(paths, existing.as_deref().unwrap_or_default(), text)?;
    crate::notes::write_note_content(
        paths,
        &relative_path,
        existing.as_deref(),
        &updated,
        "inbox",
        permission_profile,
        verbosity,
    )?;
    Ok(relative_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_open_entries_without_their_markers() {
        let text = "- one\n* [ ] two\n- [x] done\n  - nested\n+ three\n";
        assert_eq!(open_list_entries(text, None), ["one", "[ ] two", "three"]);
    }

    #[test]
    fn counts_open_top_level_entries_under_the_heading() {
        let note = "# Inbox\n\n## Captured\n- one\n  - nested detail\n* two\n- [ ] three\n- [x] filed\n\n## Notes\n- not an entry\n";
        assert_eq!(super::count_inbox_entries(note, Some("## Captured")), 3);
        assert_eq!(super::count_inbox_entries(note, Some("Captured")), 3);
        assert_eq!(super::count_inbox_entries(note, None), 4);
        assert_eq!(super::count_inbox_entries(note, Some("Missing")), 0);
        assert_eq!(super::count_inbox_entries("", None), 0);
    }

    #[test]
    fn writing_a_capture_creates_the_inbox_note_and_appends_to_it() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        vulcan_core::paths::initialize_vulcan_dir(&paths).unwrap();
        std::fs::write(
            paths.config_file(),
            "[inbox]\npath = \"Capture/Inbox\"\nformat = \"- {text}\"\ntimestamp = false\n",
        )
        .unwrap();
        let path =
            write_inbox_capture(&paths, "first", None, vulcan_core::Verbosity::Quiet).unwrap();
        assert_eq!(path, "Capture/Inbox.md");
        write_inbox_capture(&paths, "second", None, vulcan_core::Verbosity::Quiet).unwrap();
        let text = std::fs::read_to_string(dir.path().join("Capture/Inbox.md")).unwrap();
        assert!(
            text.contains("- first") && text.contains("- second"),
            "{text}"
        );
        assert!(text.find("- first") < text.find("- second"));
    }

    #[test]
    fn default_timestamps_keep_captures_list_items() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        vulcan_core::paths::initialize_vulcan_dir(&paths).unwrap();
        // The defaults: `format = "- {text}"`, `timestamp = true`.
        write_inbox_capture(&paths, "buy milk", None, vulcan_core::Verbosity::Quiet).unwrap();
        let text = std::fs::read_to_string(dir.path().join("Inbox.md")).unwrap();
        let line = text.lines().find(|line| line.contains("buy milk")).unwrap();
        assert!(
            line.starts_with("- 20"),
            "the stamp follows the marker: {line:?}"
        );
        assert!(line.ends_with(" buy milk"), "{line:?}");
        assert_eq!(count_inbox_entries(&text, None), 1);
    }

    #[test]
    fn captures_under_the_configured_heading() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        vulcan_core::paths::initialize_vulcan_dir(&paths).unwrap();
        std::fs::write(
            paths.config_file(),
            "[inbox]\npath = \"Capture/Inbox\"\nformat = \"- [ ] {text}\"\ntimestamp = false\nheading = \"## Todo\"\n",
        )
        .unwrap();
        let (path, updated) = plan_inbox_capture(
            &paths,
            "# Inbox\n\n## Todo\n\n- [ ] old\n\n## Later\n",
            "new idea\n",
        )
        .unwrap();
        assert_eq!(path, "Capture/Inbox.md");
        assert_eq!(
            updated,
            "# Inbox\n\n## Todo\n\n- [ ] old\n- [ ] new idea\n\n## Later\n"
        );
        let (_, created) = plan_inbox_capture(&paths, "", "first").unwrap();
        assert_eq!(created, "## Todo\n- [ ] first\n");
    }
}
