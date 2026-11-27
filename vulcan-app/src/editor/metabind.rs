//! Meta Bind in editors: code actions that set the value an INPUT field
//! binds to, and the `vulcan.metabind.set` plan behind them (toggles and
//! options edit the buffer directly; other inputs ask the editor to prompt
//! for a value and run the command with it), and code actions that press a
//! button (`vulcan.metabind.press`), including buttons that run JavaScript.

use super::actions::{EditorAction, EditorActionKind, EditorCodeAction};
use super::edits::{text_edits, EditorDocumentEdit, EditorEditPlan};
use super::EditorSession;
use crate::metabind::{
    press_metabind_button, ButtonSelector, MetaBindFileWrite, MetaBindPressOptions,
    MetaBindPressReport, MetaBindUndo, MetaBindWriter,
};
use crate::AppError;
use std::collections::{BTreeMap, HashMap};
use vulcan_core::metabind::buttons::find_button;
use vulcan_core::metabind::{
    fields_in_source, inputs_bound_to, write_target_in_source, BindTarget, MetaBindDeclaration,
    MetaBindEnv, MetaBindOutcome, MetaBindStorage,
};
use vulcan_core::ordinary_write::OrdinaryWriteChange;
use vulcan_core::NoteRecord;

type NoIndex = HashMap<String, NoteRecord>;

/// A dry-run press writes nothing.
struct NoWrites;

impl MetaBindWriter for NoWrites {
    fn write(&mut self, _write: &MetaBindFileWrite) -> Result<(), AppError> {
        Ok(())
    }

    fn undo(&mut self, _undo: &MetaBindUndo) -> Result<(), AppError> {
        Ok(())
    }
}

/// Writes a pressed button's edits as the session writes planned changes.
struct SessionWriter<'a> {
    session: &'a EditorSession,
    written: Vec<String>,
}

impl SessionWriter<'_> {
    fn apply(
        &mut self,
        path: &str,
        before: Option<&str>,
        after: Option<&str>,
    ) -> Result<(), AppError> {
        self.session.apply_disk_changes(
            &[OrdinaryWriteChange {
                path: path.to_string(),
                before: before.map(ToOwned::to_owned),
                after: after.map(ToOwned::to_owned),
            }],
            &BTreeMap::new(),
        )?;
        if !self.written.iter().any(|written| written == path) {
            self.written.push(path.to_string());
        }
        Ok(())
    }
}

impl MetaBindWriter for SessionWriter<'_> {
    fn write(&mut self, write: &MetaBindFileWrite) -> Result<(), AppError> {
        self.apply(
            &write.path,
            (!write.created).then_some(write.before.as_str()),
            Some(&write.after),
        )
    }

    fn undo(&mut self, undo: &MetaBindUndo) -> Result<(), AppError> {
        self.apply(
            &undo.path,
            undo.written.as_deref(),
            undo.previous.as_deref(),
        )
    }
}

fn press_plan(report: &MetaBindPressReport) -> Result<EditorEditPlan, AppError> {
    Ok(EditorEditPlan {
        action: "metabind_press",
        report: serde_json::to_value(report).map_err(AppError::operation)?,
        disk: Vec::new(),
        disk_renames: BTreeMap::new(),
        open: Vec::new(),
        editor_rename: None,
        moved: None,
    })
}

fn press_action(
    path: &str,
    label: &str,
    button: Option<String>,
    line: Option<usize>,
) -> EditorCodeAction {
    EditorCodeAction {
        title: format!("Press {label}"),
        kind: EditorActionKind::Refactor,
        fixes: None,
        preferred: false,
        action: EditorAction::MetaBindPress {
            path: path.to_string(),
            button,
            line,
        },
    }
}

impl EditorSession {
    /// Actions for the Meta Bind input at `offset` in an open document.
    pub(super) fn metabind_actions(
        &self,
        path: &str,
        offset: usize,
        actions: &mut Vec<EditorCodeAction>,
    ) {
        let Some(document) = self.document(path) else {
            return;
        };
        let fields = fields_in_source::<std::hash::RandomState>(
            self.config(),
            None::<&NoIndex>,
            Some(path),
            &document.text,
            &MetaBindEnv {
                paths: Some(self.paths()),
                ..MetaBindEnv::with_clock()
            },
        );
        let Some(field) = fields
            .iter()
            .find(|field| field.byte_range.contains(&offset))
        else {
            return;
        };
        match &field.parsed {
            Some(MetaBindDeclaration::Button { button }) => {
                let label = button
                    .get("label")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("button");
                actions.push(press_action(path, label, None, Some(field.line_number)));
                return;
            }
            Some(MetaBindDeclaration::Buttons { ids }) => {
                for id in ids {
                    actions.push(press_action(path, id, Some(id.clone()), None));
                }
                return;
            }
            _ => {}
        }
        let (
            Some(MetaBindDeclaration::Input(declaration)),
            MetaBindOutcome::Input {
                settings, value, ..
            },
        ) = (&field.parsed, &field.outcome)
        else {
            return;
        };
        let Some(target) = declaration.target.as_ref().filter(|target| {
            target.storage == MetaBindStorage::Frontmatter && target.file.is_none()
        }) else {
            return;
        };
        let choices = settings.choices();
        if choices.is_empty() {
            actions.push(EditorCodeAction {
                title: format!("Set {target}…"),
                kind: EditorActionKind::Refactor,
                fixes: None,
                preferred: false,
                action: EditorAction::MetaBindPrompt {
                    path: path.to_string(),
                    target: target.to_string(),
                    input_type: settings.input_type.clone(),
                    current: value.clone(),
                },
            });
            return;
        }
        for choice in choices.into_iter().filter(|choice| choice.value != *value) {
            let Ok(Some(updated)) =
                write_target_in_source(&document.text, path, target, &choice.value)
            else {
                continue;
            };
            let title = if settings.input_type == "toggle" {
                format!("Turn {target} {}", choice.label)
            } else {
                format!("Set {target} to {}", choice.label)
            };
            actions.push(EditorCodeAction {
                title,
                kind: EditorActionKind::Refactor,
                fixes: None,
                preferred: settings.input_type == "toggle",
                action: EditorAction::Edit(EditorDocumentEdit {
                    path: path.to_string(),
                    version: document.version,
                    edits: text_edits(self, &document.text, &updated),
                }),
            });
        }
    }

    /// Plans pressing a button in the note at `path` (open or on disk):
    /// its edits, applied to open documents in the editor. A button with
    /// JavaScript actions (`js`, `inlineJS`) cannot be planned, since its
    /// scripts write through the vault API: unless `dry_run`, it is pressed
    /// here, on disk, after checking that no open document has unsaved
    /// changes, and the plan brings the open documents it changed up to
    /// date. A dry run runs the scripts read-only.
    pub fn plan_metabind_press(
        &self,
        path: &str,
        selector: &ButtonSelector,
        dry_run: bool,
    ) -> Result<EditorEditPlan, AppError> {
        let open = self.document(path);
        let source = match open {
            Some(document) => document.text.clone(),
            None => std::fs::read_to_string(self.paths().vault_root().join(path))
                .map_err(|error| AppError::operation_with_code("not_found", error))?,
        };
        let invalid = |message: String| AppError::operation_with_code("invalid_request", message);
        let parsed = vulcan_core::parse_document(&source, self.config());
        let button =
            find_button(&parsed, &source, &self.config().metabind, selector).map_err(invalid)?;
        let scripted = button.actions().map_err(invalid)?.iter().any(|action| {
            matches!(
                action.get("type").and_then(serde_json::Value::as_str),
                Some("js" | "inlineJS")
            )
        });
        if scripted && !dry_run {
            return self.press_scripted(path, &source, selector);
        }
        let report = press_metabind_button(
            self.paths(),
            self.config(),
            path,
            &source,
            selector,
            MetaBindPressOptions {
                dry_run: true,
                permission_profile: self.permission_profile(),
            },
            &mut NoWrites,
        )
        .map_err(|error| AppError::operation_with_code("invalid_request", error))?;
        let mut plan = press_plan(&report)?;
        for write in report.writes {
            match self.document(&write.path) {
                Some(document) if !write.created => plan.open.push(EditorDocumentEdit {
                    path: write.path.clone(),
                    version: document.version,
                    edits: text_edits(self, &document.text, &write.after),
                }),
                _ => plan.disk.push(OrdinaryWriteChange {
                    path: write.path,
                    before: (!write.created).then_some(write.before),
                    after: Some(write.after),
                }),
            }
        }
        Ok(plan)
    }

    /// Presses a button that runs JavaScript, writing to disk.
    fn press_scripted(
        &self,
        path: &str,
        source: &str,
        selector: &ButtonSelector,
    ) -> Result<EditorEditPlan, AppError> {
        let mut unsaved = self
            .documents
            .iter()
            .filter(|(open, document)| {
                std::fs::read_to_string(self.paths().vault_root().join(open))
                    .map_or(true, |disk| disk != document.text)
            })
            .map(|(open, _)| open.clone())
            .collect::<Vec<_>>();
        if !unsaved.is_empty() {
            unsaved.sort();
            return Err(AppError::operation_with_code(
                "conflict",
                format!(
                    "this button runs JavaScript, which writes to disk; save {} first",
                    unsaved.join(", ")
                ),
            ));
        }
        let mut writer = SessionWriter {
            session: self,
            written: Vec::new(),
        };
        let pressed = press_metabind_button(
            self.paths(),
            self.config(),
            path,
            source,
            selector,
            MetaBindPressOptions {
                dry_run: false,
                permission_profile: self.permission_profile(),
            },
            &mut writer,
        );
        if !writer.written.is_empty() {
            self.invalidate_cache();
        }
        let report = pressed?;
        let mut plan = press_plan(&report)?;
        // Scripts may have written open notes too: every open document that
        // no longer matches the disk is brought up to date.
        let mut open = self.documents.iter().collect::<Vec<_>>();
        open.sort_by(|left, right| left.0.cmp(right.0));
        for (open, document) in open {
            let Ok(disk) = std::fs::read_to_string(self.paths().vault_root().join(open)) else {
                continue;
            };
            if disk != document.text {
                plan.open.push(EditorDocumentEdit {
                    path: open.clone(),
                    version: document.version,
                    edits: text_edits(self, &document.text, &disk),
                });
            }
        }
        Ok(plan)
    }

    /// Plans writing `value` to `target` in the note at `path` (open or on
    /// disk), checked against every input in the note bound to `target`.
    pub fn plan_metabind_set(
        &self,
        path: &str,
        target: &str,
        value: &str,
    ) -> Result<EditorEditPlan, AppError> {
        let open = self.document(path);
        let source = match open {
            Some(document) => document.text.clone(),
            None => std::fs::read_to_string(self.paths().vault_root().join(path))
                .map_err(|error| AppError::operation_with_code("not_found", error))?,
        };
        let invalid = |message: String| AppError::operation_with_code("invalid_request", message);
        let target = BindTarget::parse(target).map_err(invalid)?;
        if target.storage != MetaBindStorage::Frontmatter || target.file.is_some() {
            return Err(invalid(format!(
                "editors set this note's frontmatter targets; use `vulcan metabind set` for `{target}`"
            )));
        }
        let fields = fields_in_source::<std::hash::RandomState>(
            self.config(),
            None::<&NoIndex>,
            Some(path),
            &source,
            &MetaBindEnv {
                paths: Some(self.paths()),
                ..MetaBindEnv::with_clock()
            },
        );
        let inputs = inputs_bound_to(&fields, &target);
        let first = inputs
            .first()
            .ok_or_else(|| invalid(format!("no input in {path} is bound to `{target}`")))?;
        let parsed = first.parse_value(value).map_err(invalid)?;
        for input in &inputs[1..] {
            input.parse_value(value).map_err(invalid)?;
        }
        let updated = write_target_in_source(&source, path, &target, &parsed)
            .map_err(invalid)?
            .unwrap_or_else(|| source.clone());
        let mut plan = EditorEditPlan {
            action: "metabind_set",
            report: serde_json::json!({
                "path": path,
                "target": target.to_string(),
                "value": parsed,
                "changed": updated != source,
            }),
            disk: Vec::new(),
            disk_renames: BTreeMap::new(),
            open: Vec::new(),
            editor_rename: None,
            moved: None,
        };
        if updated != source {
            match open {
                Some(document) => plan.open.push(EditorDocumentEdit {
                    path: path.to_string(),
                    version: document.version,
                    edits: text_edits(self, &source, &updated),
                }),
                None => plan.disk.push(OrdinaryWriteChange {
                    path: path.to_string(),
                    before: Some(source),
                    after: Some(updated),
                }),
            }
        }
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;

    #[test]
    fn buttons_offer_a_press_that_edits_the_open_document() {
        let text = concat!(
            "---\ncount: 1\n---\n",
            "```meta-bind-button\nlabel: Bump\nid: bump\naction:\n",
            "  type: updateMetadata\n  bindTarget: count\n  value: 2\n```\n",
            "`BUTTON[bump]`\n",
        );
        let (_dir, mut session) = vault(&[]);
        session.open("Note.md", 4, text.into());
        let actions = session
            .code_actions("Note.md", position_of(text, "label", 0))
            .unwrap();
        assert_eq!(actions[0].title, "Press Bump");
        assert_eq!(
            actions[0].action,
            EditorAction::MetaBindPress {
                path: "Note.md".into(),
                button: None,
                line: Some(4),
            }
        );
        let actions = session
            .code_actions("Note.md", position_of(text, "BUTTON", 0))
            .unwrap();
        assert_eq!(actions[0].title, "Press bump");

        let plan = session
            .plan_metabind_press("Note.md", &ButtonSelector::Line(4), false)
            .unwrap();
        assert!(plan.disk.is_empty());
        assert_eq!(plan.open[0].version, 4);
        assert_eq!(plan.open[0].edits[0].new_text, "2");
    }

    #[test]
    fn scripted_buttons_are_pressed_on_disk_once_buffers_are_saved() {
        let _trust = crate::trust::IsolatedTrust::new();
        let scripted = concat!(
            "---\ncount: 1\n---\n",
            "```meta-bind-button\nlabel: JS\nid: js\nactions:\n",
            "  - type: updateMetadata\n    bindTarget: count\n    value: 2\n",
            "  - type: inlineJS\n    code: \"await vault.create('Made.md', 'made')\"\n```\n",
        );
        let (dir, mut session) = vault(&[
            (
                ".vulcan/config.toml",
                "[metabind]\nenable_js = true\n\n[js_runtime]\ndefault_sandbox = \"fs\"\n",
            ),
            ("Script.md", scripted),
        ]);
        crate::trust::add_trust(dir.path()).unwrap();
        session.open("Script.md", 1, format!("{scripted}unsaved\n"));
        let selector = ButtonSelector::Id("js".into());
        let error = session
            .plan_metabind_press("Script.md", &selector, false)
            .unwrap_err();
        assert!(error.to_string().contains("save Script.md"), "{error}");

        // A dry run runs the scripts read-only, so this one cannot write.
        let error = session
            .plan_metabind_press("Script.md", &selector, true)
            .unwrap_err();
        assert!(error.to_string().contains("not allowed"), "{error}");
        assert!(!dir.path().join("Made.md").exists());

        session.open("Script.md", 2, scripted.into());
        let plan = session
            .plan_metabind_press("Script.md", &selector, false)
            .unwrap();
        assert!(dir.path().join("Made.md").exists(), "the script ran");
        let disk = std::fs::read_to_string(dir.path().join("Script.md")).unwrap();
        assert!(disk.contains("count: 2"), "{disk}");
        assert!(plan.disk.is_empty());
        assert_eq!(plan.open[0].path, "Script.md");
        assert_eq!(plan.open[0].version, 2);
    }

    #[test]
    fn inputs_offer_values_and_prompts() {
        let text = concat!(
            "---\ndone: false\nclass: rogue\nhp: 3\n---\n",
            "`INPUT[toggle:done]` `INPUT[inlineSelect(option(rogue, Rogue), option(mage, Mage)):class]` ",
            "`INPUT[number:hp]`\n",
        );
        let (_dir, mut session) = vault(&[]);
        session.open("Note.md", 2, text.into());

        let actions = session
            .code_actions("Note.md", position_of(text, "toggle", 0))
            .unwrap();
        assert_eq!(actions[0].title, "Turn done on");
        let EditorAction::Edit(edit) = &actions[0].action else {
            panic!("expected an edit");
        };
        assert_eq!(edit.version, 2);
        // The minimal edit turns `false` into `true`, keeping the shared `e`.
        assert_eq!(edit.edits[0].new_text, "tru");
        assert_eq!(edit.edits[0].range.start.line, 1);

        let actions = session
            .code_actions("Note.md", position_of(text, "inlineSelect", 0))
            .unwrap();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].title, "Set class to Mage");

        let actions = session
            .code_actions("Note.md", position_of(text, "number", 0))
            .unwrap();
        assert_eq!(
            actions[0].action,
            EditorAction::MetaBindPrompt {
                path: "Note.md".into(),
                target: "hp".into(),
                input_type: "number".into(),
                current: serde_json::json!(3),
            }
        );

        let plan = session.plan_metabind_set("Note.md", "hp", "12").unwrap();
        assert!(
            plan.disk.is_empty(),
            "open buffers are edited in the editor"
        );
        assert_eq!(plan.open[0].edits[0].new_text, "12");
        assert!(session.plan_metabind_set("Note.md", "hp", "lots").is_err());
    }
}
