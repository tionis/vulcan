//! `vulcan metabind press`: runs a Meta Bind button's actions in order.
//! Text actions edit the in-memory notes; JavaScript actions (`js`,
//! `inlineJS`) run in a trusted vault with `metabind.enable_js`, after the
//! edits before them are written, and may write through the vault API.
//! Templater actions use Vulcan's Templater engine. Actions that need
//! Obsidian's interface (`command`, `open`, `input`) are reported, not run.
//! When an action fails, the writes of the actions before it are undone.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::Value;
use vulcan_core::metabind::buttons::{
    find_button, insert_at_line, line_number, regexp_replace, replace_block, replace_lines,
    ButtonBlock, ButtonSelector, PressableButton,
};
use vulcan_core::metabind::{frontmatter_json, read_path, resolve_target_note, BindTarget};
use vulcan_core::{
    DataviewJsEvalOptions, DataviewJsMutationChange, DataviewJsMutationCommitter,
    DataviewJsSession, VaultConfig, VaultPaths,
};

use super::{write_value, MetaBindChange, MetaBindFileWrite, Scope};
use crate::AppError;

const PLAIN_PATH: vulcan_core::paths::RelativePathOptions =
    vulcan_core::paths::RelativePathOptions {
        expected_extension: None,
        append_extension_if_missing: false,
    };

/// Writes a pressed button's edits as they become due: before a
/// JavaScript action and at the end.
pub trait MetaBindWriter {
    fn write(&mut self, write: &MetaBindFileWrite) -> Result<(), AppError>;

    /// Puts back a file an earlier action of a press that then failed
    /// wrote; [`undo_metabind_write`] does it as `vulcan` writes notes.
    fn undo(&mut self, undo: &MetaBindUndo) -> Result<(), AppError>;
}

/// A write to reverse: the file at `path` holds `written` (`None`: it was
/// deleted) and goes back to `previous` (`None`: it did not exist).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaBindUndo {
    pub path: String,
    pub written: Option<String>,
    pub previous: Option<String>,
}

/// Reverses `undo` through the note write path (`write_note_content` and
/// note deletion), which refuses when the file no longer holds `written`.
pub fn undo_metabind_write(
    paths: &VaultPaths,
    undo: &MetaBindUndo,
    permission_profile: Option<&str>,
    verbosity: vulcan_core::Verbosity,
) -> Result<(), AppError> {
    match &undo.previous {
        Some(previous) => crate::notes::write_note_content(
            paths,
            &undo.path,
            undo.written.as_deref(),
            previous,
            "metabind",
            permission_profile,
            verbosity,
        )
        .map(drop),
        None if std::path::Path::new(&undo.path)
            .extension()
            .is_some_and(|extension| extension == "md") =>
        {
            crate::notes::apply_note_delete(
                paths,
                &crate::notes::NoteDeleteRequest {
                    note: undo.path.clone(),
                    dry_run: false,
                },
                permission_profile,
                verbosity,
            )
            .map(drop)
        }
        None => std::fs::remove_file(paths.vault_root().join(&undo.path))
            .map_err(|error| AppError::operation(format!("{}: {error}", undo.path))),
    }
}

/// Records the vault writes a JavaScript action makes, for undoing them.
struct RecordingCommitter {
    inner: Arc<dyn DataviewJsMutationCommitter>,
    changes: Arc<Mutex<Vec<DataviewJsMutationChange>>>,
    moves: Arc<Mutex<Vec<(String, String)>>>,
}

impl DataviewJsMutationCommitter for RecordingCommitter {
    fn commit(&self, changes: &[DataviewJsMutationChange]) -> Result<bool, String> {
        let committed = self.inner.commit(changes)?;
        // `false` asks the runtime to write the changes itself.
        self.changes
            .lock()
            .map_err(|error| error.to_string())?
            .extend_from_slice(changes);
        Ok(committed)
    }

    fn move_note(
        &self,
        source: &str,
        destination: &str,
    ) -> Option<Result<vulcan_core::MoveSummary, String>> {
        let moved = self.inner.move_note(source, destination);
        if !matches!(moved, Some(Err(_))) {
            if let Ok(mut moves) = self.moves.lock() {
                moves.push((source.to_string(), destination.to_string()));
            }
        }
        moved
    }
}

/// Options for [`press_metabind_button`].
#[derive(Debug, Clone, Copy, Default)]
pub struct MetaBindPressOptions<'a> {
    /// Plan only: nothing is written and JavaScript actions run read-only.
    pub dry_run: bool,
    pub permission_profile: Option<&'a str>,
}

/// What pressing a button did.
#[derive(Debug, Clone, Serialize)]
pub struct MetaBindPressReport {
    pub path: String,
    pub label: String,
    pub dry_run: bool,
    pub actions: Vec<MetaBindActionReport>,
    pub changes: Vec<MetaBindChange>,
    /// Notes written (or, for a dry run, that would be), in order.
    pub written: Vec<String>,
    /// Of those, the notes created.
    pub created: Vec<String>,
    /// The writes themselves, for editors that apply them.
    #[serde(skip)]
    pub writes: Vec<MetaBindFileWrite>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MetaBindActionReport {
    #[serde(rename = "type")]
    pub action_type: String,
    /// `false` for an action that runs only in Obsidian.
    pub ran: bool,
    pub detail: String,
}

struct Press<'a> {
    paths: &'a VaultPaths,
    config: &'a VaultConfig,
    scope: Scope,
    path: &'a str,
    /// The button's block as declared, to find it again after edits.
    block_text: Option<String>,
    button: PressableButton,
    options: MetaBindPressOptions<'a>,
    sources: BTreeMap<String, (String, String)>,
    created: BTreeSet<String>,
    report: MetaBindPressReport,
    writes: Vec<MetaBindFileWrite>,
    /// Every write so far, oldest first, to reverse if an action fails.
    undo: Vec<MetaBindUndo>,
    /// Notes scripts moved, which an undo leaves where they are.
    moves: Vec<(String, String)>,
}

/// Presses the button `selector` names in `source`, the note at `path`.
/// Edits reach `writer` before each JavaScript action and at the end;
/// with `dry_run` they are only reported.
pub fn press_metabind_button(
    paths: &VaultPaths,
    config: &VaultConfig,
    path: &str,
    source: &str,
    selector: &ButtonSelector,
    options: MetaBindPressOptions<'_>,
    writer: &mut dyn MetaBindWriter,
) -> Result<MetaBindPressReport, AppError> {
    if !config.metabind.enabled {
        return Err(AppError::operation(
            "Meta Bind support is off (`metabind.enabled`)",
        ));
    }
    let scope = Scope::load(paths, path, options.permission_profile)?;
    let parsed = vulcan_core::parse_document(source, config);
    let button =
        find_button(&parsed, source, &config.metabind, selector).map_err(AppError::operation)?;
    let actions = button.actions().map_err(AppError::operation)?;
    let block_text = button
        .block
        .as_ref()
        .and_then(|block| source.get(block.byte_range.clone()))
        .map(ToOwned::to_owned);
    let mut sources = BTreeMap::new();
    sources.insert(path.to_string(), (source.to_string(), source.to_string()));
    let mut press = Press {
        paths,
        config,
        scope,
        path,
        block_text,
        report: MetaBindPressReport {
            path: path.to_string(),
            label: button.label().to_string(),
            dry_run: options.dry_run,
            actions: Vec::new(),
            changes: Vec::new(),
            written: Vec::new(),
            created: Vec::new(),
            writes: Vec::new(),
        },
        button,
        options,
        sources,
        created: BTreeSet::new(),
        writes: Vec::new(),
        undo: Vec::new(),
        moves: Vec::new(),
    };
    for (index, action) in actions.iter().enumerate() {
        let action_type = action
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let outcome = match press.run(&action_type, action, writer) {
            Ok(outcome) => outcome,
            Err(error) => {
                let undone = press.undo(writer);
                return Err(AppError::operation(format!(
                    "action {} (`{action_type}`): {}{undone}",
                    index + 1,
                    error.message()
                )));
            }
        };
        press.report.actions.push(MetaBindActionReport {
            action_type,
            ran: outcome.0,
            detail: outcome.1,
        });
    }
    if let Err(error) = press.flush(writer) {
        let undone = press.undo(writer);
        return Err(AppError::operation(format!("{}{undone}", error.message())));
    }
    let mut report = press.report;
    for write in &press.writes {
        if write.created {
            report.created.push(write.path.clone());
        }
        if !report.written.contains(&write.path) {
            report.written.push(write.path.clone());
        }
    }
    report.writes = press.writes;
    Ok(report)
}

fn text<'v>(action: &'v Value, key: &str) -> Result<&'v str, AppError> {
    action
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::operation(format!("needs `{key}`")))
}

fn field<'v>(action: &'v Value, key: &str) -> Result<&'v Value, AppError> {
    action
        .get(key)
        .ok_or_else(|| AppError::operation(format!("needs `{key}`")))
}

impl Press<'_> {
    /// Runs one action: whether it ran, and what it did.
    fn run(
        &mut self,
        action_type: &str,
        action: &Value,
        writer: &mut dyn MetaBindWriter,
    ) -> Result<(bool, String), AppError> {
        // `templater: true` runs an action's text through Templater first.
        let templater = action.get("templater").and_then(Value::as_bool) == Some(true);
        let template_text = |press: &Self, key: &str| -> Result<String, AppError> {
            let raw = text(action, key)?;
            if templater {
                press
                    .render_template(None, raw, press.path, Some(press.current()))
                    .map(|output| output.content)
            } else {
                Ok(raw.to_string())
            }
        };
        match action_type {
            "updateMetadata" => self.update_metadata(action),
            "createNote" => self.create_note(action, None),
            "templaterCreateNote" => {
                let template = text(action, "templateFile")?;
                self.create_note(action, Some(template))
            }
            "runTemplaterFile" => self.run_templater_file(text(action, "templateFile")?),
            "replaceInNote" => {
                let replacement = template_text(self, "replacement")?;
                self.edit_own_note(|source, block| {
                    let from = line_number(field(action, "fromLine")?, block)
                        .map_err(AppError::operation)?;
                    let to = line_number(field(action, "toLine")?, block)
                        .map_err(AppError::operation)?;
                    replace_lines(source, from, to, &replacement)
                        .map(|updated| (updated, format!("replaced lines {from} to {to}")))
                        .map_err(AppError::operation)
                })
            }
            "insertIntoNote" => {
                let value = template_text(self, "value")?;
                self.edit_own_note(|source, block| {
                    let line =
                        line_number(field(action, "line")?, block).map_err(AppError::operation)?;
                    insert_at_line(source, line, &value)
                        .map(|updated| (updated, format!("inserted at line {line}")))
                        .map_err(AppError::operation)
                })
            }
            "regexpReplaceInNote" => self.edit_own_note(|source, _| {
                let pattern = text(action, "regexp")?;
                let flags = action.get("regexpFlags").and_then(Value::as_str);
                regexp_replace(source, pattern, flags, text(action, "replacement")?)
                    .map(|updated| (updated, format!("replaced matches of `{pattern}`")))
                    .map_err(AppError::operation)
            }),
            "replaceSelf" => {
                let replacement = template_text(self, "replacement")?;
                self.edit_own_note(|source, block| {
                    let block = block.ok_or_else(|| {
                        AppError::operation("only a button declared in the note can replace itself")
                    })?;
                    replace_block(source, block, &replacement)
                        .map(|updated| (updated, "replaced the button".to_string()))
                        .map_err(AppError::operation)
                })
            }
            "sleep" => Ok(self.sleep(action)),
            "js" | "inlineJS" => self.run_js(action_type, action, writer),
            "open" => Ok((
                false,
                action.get("link").and_then(Value::as_str).map_or_else(
                    || "opens a link in Obsidian".to_string(),
                    |link| format!("open {link} (Obsidian opens it)"),
                ),
            )),
            "command" | "input" => Ok((false, "runs in Obsidian".to_string())),
            other => Ok((false, format!("unknown action type `{other}`"))),
        }
    }

    /// The longest `sleep` a press waits.
    const MAX_SLEEP: std::time::Duration = std::time::Duration::from_secs(60);

    /// Waits `ms` milliseconds (at most a minute), except in a dry run.
    fn sleep(&self, action: &Value) -> (bool, String) {
        let ms = action.get("ms").and_then(Value::as_u64).unwrap_or(0);
        let wait = std::time::Duration::from_millis(ms).min(Self::MAX_SLEEP);
        if self.options.dry_run {
            return (false, format!("would wait {} ms", wait.as_millis()));
        }
        std::thread::sleep(wait);
        (true, format!("waited {} ms", wait.as_millis()))
    }

    /// Renders Templater `text` (the template at `template_path`, or an
    /// action's own text) for the note at `target`; template code may change
    /// other notes, except in a dry run.
    fn render_template(
        &self,
        template_path: Option<&std::path::Path>,
        text: &str,
        target: &str,
        target_contents: Option<&str>,
    ) -> Result<crate::templates::TemplateRenderOutput, AppError> {
        use vulcan_core::PermissionGuard;
        let templates = crate::templates::discover_templates(
            self.paths,
            self.config.templates.obsidian_folder.as_deref(),
            self.config.templates.templater_folder.as_deref(),
        )?;
        let vars = std::collections::HashMap::new();
        let read_filter = self.scope.guard.as_ref().map(PermissionGuard::read_filter);
        crate::templates::render_template_request_with_authority(
            crate::templates::TemplateRenderRequest {
                paths: self.paths,
                vault_config: self.config,
                templates: &templates.templates,
                template_path,
                template_text: text,
                target_path: target,
                target_contents,
                engine: crate::templates::TemplateEngineKind::Templater,
                vars: &vars,
                allow_mutations: !self.options.dry_run,
                run_mode: if target_contents.is_some() {
                    crate::templates::TemplateRunMode::Dynamic
                } else {
                    crate::templates::TemplateRunMode::Create
                },
                reference_date: None,
            },
            read_filter.as_ref(),
            self.scope.guard.as_ref(),
            None,
        )
    }

    /// Reads a button's `templateFile`: a vault path, as Meta Bind takes
    /// it, or a template name as `vulcan template` takes it.
    fn load_template(&self, name: &str) -> Result<(std::path::PathBuf, String), AppError> {
        let relative = vulcan_core::paths::normalize_relative_input_path(
            name.trim_start_matches('/'),
            PLAIN_PATH,
        )
        .map_err(AppError::operation)?;
        let absolute = self.paths.vault_root().join(&relative);
        if absolute.is_file() {
            if let Some(guard) = &self.scope.guard {
                vulcan_core::PermissionGuard::check_read_path(guard, &relative)
                    .map_err(AppError::operation)?;
            }
            let source = std::fs::read_to_string(&absolute)
                .map_err(|error| AppError::operation(format!("{relative}: {error}")))?;
            return Ok((absolute, source));
        }
        let loaded = match &self.scope.guard {
            Some(guard) => crate::templates::load_named_template_with_guard(
                self.paths,
                self.config,
                name,
                guard,
            )?,
            None => crate::templates::load_named_template(self.paths, self.config, name)?,
        };
        Ok((loaded.template.absolute_path, loaded.source))
    }

    /// `runTemplaterFile`: runs a template for its code's effects; its text
    /// is dropped.
    fn run_templater_file(&mut self, name: &str) -> Result<(bool, String), AppError> {
        let (template_path, source) = self.load_template(name)?;
        let output = self.render_template(
            Some(&template_path),
            &source,
            self.path,
            Some(self.current()),
        )?;
        let changed = if output.changed_paths.is_empty() {
            String::new()
        } else {
            format!(", which changed {}", output.changed_paths.join(", "))
        };
        Ok((true, format!("ran template {name}{changed}")))
    }

    fn current(&self) -> &str {
        &self.sources[self.path].1
    }

    /// Finds the button's block in the note as it now is.
    fn block(&self) -> Result<Option<ButtonBlock>, AppError> {
        let Some(text) = &self.block_text else {
            return Ok(None);
        };
        let source = self.current();
        let mut found = source.match_indices(text.as_str());
        let (Some((start, _)), None) = (found.next(), found.next()) else {
            return Err(AppError::operation(
                "an earlier action changed the button's block, so it cannot be found again",
            ));
        };
        let line = |offset: usize| source[..offset].matches('\n').count() + 1;
        let end = start + text.len();
        Ok(Some(ButtonBlock {
            byte_range: start..end,
            first_line: line(start),
            last_line: line(source[..end].trim_end_matches(['\n', '\r']).len()),
        }))
    }

    fn edit_own_note(
        &mut self,
        edit: impl FnOnce(&str, Option<&ButtonBlock>) -> Result<(String, String), AppError>,
    ) -> Result<(bool, String), AppError> {
        if let Some(guard) = &self.scope.guard {
            vulcan_core::PermissionGuard::check_write_path(guard, self.path)
                .map_err(AppError::operation)?;
        }
        let block = self.block()?;
        let (updated, detail) = edit(self.current(), block.as_ref())?;
        if !self.sources.contains_key(self.path) {
            let source = std::fs::read_to_string(self.paths.vault_root().join(self.path))
                .map_err(AppError::operation)?;
            self.sources
                .insert(self.path.to_string(), (source.clone(), source));
        }
        self.sources.get_mut(self.path).expect("loaded").1 = updated;
        Ok((true, detail))
    }

    fn update_metadata(&mut self, action: &Value) -> Result<(bool, String), AppError> {
        let target = BindTarget::parse(text(action, "bindTarget")?).map_err(AppError::operation)?;
        let value = field(action, "value")?;
        let value = if action.get("evaluate").and_then(Value::as_bool) == Some(true) {
            if !self.config.metabind.enable_js {
                return Err(AppError::operation(
                    "`evaluate: true` runs JavaScript, which needs `metabind.enable_js`",
                ));
            }
            let expression = value
                .as_str()
                .map_or_else(|| value.to_string(), ToOwned::to_owned);
            self.evaluate(&target, &expression)?
        } else {
            value.clone()
        };
        let before = self.report.changes.len();
        let mut sources = std::mem::take(&mut self.sources);
        let mut plan = super::MetaBindWritePlan::default();
        let result = write_value(
            self.paths,
            &self.scope,
            self.path,
            &sources[self.path].1.clone(),
            &target,
            value.clone(),
            &mut sources,
            &mut plan,
        );
        self.sources = sources;
        result?;
        self.report.changes.extend(plan.changes);
        Ok((
            true,
            if self.report.changes.len() > before {
                format!("set `{target}` to {value}")
            } else {
                format!("`{target}` is already {value}")
            },
        ))
    }

    /// Reads `target` from the notes as they now are.
    fn read_target(&self, target: &BindTarget) -> Result<Value, AppError> {
        let file = match &target.file {
            None => self.path.to_string(),
            Some(file) => {
                let index = self.scope.note_index.as_ref().ok_or_else(|| {
                    AppError::operation("the vault is not indexed; run `vulcan scan`")
                })?;
                resolve_target_note(index, self.path, file)
                    .map(|note| note.document_path.clone())
                    .ok_or_else(|| AppError::operation(format!("no note `{file}`")))?
            }
        };
        let source = if let Some((_, current)) = self.sources.get(&file) {
            current.clone()
        } else {
            if let Some(guard) = &self.scope.guard {
                vulcan_core::PermissionGuard::check_read_path(guard, &file)
                    .map_err(AppError::operation)?;
            }
            std::fs::read_to_string(self.paths.vault_root().join(&file))
                .map_err(AppError::operation)?
        };
        let parsed = vulcan_core::parse_document(&source, &VaultConfig::default());
        Ok(read_path(&frontmatter_json(&parsed), &target.path)
            .cloned()
            .unwrap_or(Value::Null))
    }

    /// Evaluates an `updateMetadata` expression with `x` (the target's
    /// value) and `getMetadata(target)`, in the strict sandbox. Targets
    /// written as string literals are read up front; a call with any other
    /// target stops the expression, which runs again once that target is
    /// read, so `getMetadata` takes any target the notes resolve.
    fn evaluate(&self, target: &BindTarget, expression: &str) -> Result<Value, AppError> {
        /// More targets than any button names.
        const MAX_TARGETS: usize = 256;
        const NEEDS: &str = "__vulcan_metabind_needs:";
        let x = self.read_target(target)?;
        let mut metadata = serde_json::Map::new();
        let read = |name: &str, metadata: &mut serde_json::Map<String, Value>| {
            let named = BindTarget::parse(name).map_err(AppError::operation)?;
            metadata.insert(name.to_string(), self.read_target(&named)?);
            Ok::<_, AppError>(())
        };
        let pattern = regex::Regex::new(r#"getMetadata\(\s*(?:'([^']*)'|"([^"]*)")\s*\)"#)
            .expect("valid pattern");
        for captures in pattern.captures_iter(expression) {
            let name = captures
                .get(1)
                .or_else(|| captures.get(2))
                .map_or("", |name| name.as_str());
            read(name, &mut metadata)?;
        }
        let session = DataviewJsSession::new(
            self.paths,
            Some(self.path),
            DataviewJsEvalOptions {
                sandbox: Some(vulcan_core::config::JsRuntimeSandbox::Strict),
                read_only: true,
                permission_profile: self.options.permission_profile.map(ToOwned::to_owned),
                ..DataviewJsEvalOptions::default()
            },
        )
        .map_err(AppError::operation)?;
        loop {
            let body = format!(
                "const x = {x};\nconst __metadata = {};\n\
                 const getMetadata = (target) => {{ \
                 if (typeof target !== 'string') throw new TypeError('getMetadata takes a bind target string'); \
                 if (!Object.prototype.hasOwnProperty.call(__metadata, target)) throw new Error({NEEDS:?} + JSON.stringify(target)); \
                 return __metadata[target]; }};\n\
                 return ({expression}\n);",
                Value::Object(metadata.clone())
            );
            match session.evaluate_async_function(&body) {
                Ok(value) => return Ok(value.unwrap_or(Value::Null)),
                Err(error) => {
                    let message = error.to_string();
                    let needed = message.find(NEEDS).and_then(|start| {
                        let mut stream =
                            serde_json::Deserializer::from_str(&message[start + NEEDS.len()..])
                                .into_iter::<String>();
                        stream.next().and_then(Result::ok)
                    });
                    match needed {
                        Some(name)
                            if !metadata.contains_key(&name) && metadata.len() < MAX_TARGETS =>
                        {
                            read(&name, &mut metadata)?;
                        }
                        _ => return Err(AppError::operation(message)),
                    }
                }
            }
        }
    }

    /// `createNote`, or with `template` `templaterCreateNote`, whose note
    /// starts as the rendered template.
    fn create_note(
        &mut self,
        action: &Value,
        template: Option<&str>,
    ) -> Result<(bool, String), AppError> {
        let folder = action
            .get("folderPath")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim_matches('/');
        let name = action
            .get("fileName")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or("Untitled");
        let name = name.strip_suffix(".md").unwrap_or(name);
        let note_path = |suffix: &str| {
            let file = format!("{name}{suffix}.md");
            if folder.is_empty() {
                file
            } else {
                format!("{folder}/{file}")
            }
        };
        let exists = |path: &str| {
            self.sources.contains_key(path) || self.paths.vault_root().join(path).exists()
        };
        let mut path = note_path("");
        if exists(&path) {
            if action.get("openIfAlreadyExists").and_then(Value::as_bool) == Some(true) {
                return Ok((true, format!("{path} already exists")));
            }
            let mut counter = 1;
            loop {
                path = note_path(&format!(" {counter}"));
                if !exists(&path) {
                    break;
                }
                counter += 1;
            }
        }
        let path = vulcan_core::paths::normalize_relative_input_path(&path, PLAIN_PATH)
            .map_err(AppError::operation)?;
        if let Some(guard) = &self.scope.guard {
            vulcan_core::PermissionGuard::check_write_path(guard, &path)
                .map_err(AppError::operation)?;
        }
        let contents = match template {
            Some(name) => {
                let (template_path, source) = self.load_template(name)?;
                self.render_template(Some(&template_path), &source, &path, None)?
                    .content
            }
            None => String::new(),
        };
        self.sources.insert(path.clone(), (String::new(), contents));
        self.created.insert(path.clone());
        let opened = if action.get("openNote").and_then(Value::as_bool) == Some(true) {
            " (open it in your editor)"
        } else {
            ""
        };
        Ok((true, format!("created {path}{opened}")))
    }

    fn run_js(
        &mut self,
        action_type: &str,
        action: &Value,
        writer: &mut dyn MetaBindWriter,
    ) -> Result<(bool, String), AppError> {
        if !self.config.metabind.enable_js {
            return Err(AppError::operation(
                "JavaScript actions need `metabind.enable_js`",
            ));
        }
        crate::plugins::require_trusted_plugin_execution(self.paths, Some("Meta Bind JavaScript"))?;
        let (code, js_file) = if action_type == "js" {
            let file = text(action, "file")?.trim_start_matches('/');
            let relative = vulcan_core::paths::normalize_relative_input_path(file, PLAIN_PATH)
                .map_err(AppError::operation)?;
            if let Some(guard) = &self.scope.guard {
                vulcan_core::PermissionGuard::check_read_path(guard, &relative)
                    .map_err(AppError::operation)?;
            }
            let code = std::fs::read_to_string(self.paths.vault_root().join(&relative))
                .map_err(|error| AppError::operation(format!("{relative}: {error}")))?;
            (code, Some(relative))
        } else {
            (text(action, "code")?.to_string(), None)
        };
        // The script sees the edits of the actions before it.
        self.flush(writer)?;
        let changes = Arc::new(Mutex::new(Vec::new()));
        let moves = Arc::new(Mutex::new(Vec::new()));
        let session = super::super::customjs::invocation_session_with(
            self.paths,
            self.options.permission_profile,
            self.options.dry_run,
            |inner| {
                Arc::new(RecordingCommitter {
                    inner,
                    changes: Arc::clone(&changes),
                    moves: Arc::clone(&moves),
                })
            },
        )?;
        let block = self.block().ok().flatten();
        let context = serde_json::json!({
            "args": action.get("args").cloned().unwrap_or(Value::Object(serde_json::Map::new())),
            "file": { "path": self.path },
            "jsFile": js_file.as_ref().map(|path| serde_json::json!({ "path": path })),
            "buttonConfig": self.button.config,
            "buttonContext": {
                "position": block.map(|block| serde_json::json!({
                    "lineStart": block.first_line - 1,
                    "lineEnd": block.last_line - 1,
                })),
                "isInGroup": false,
                "isInline": self.button.block.is_none(),
            },
        });
        let body = format!(
            "const context = {context};\n\
             const __notices = [];\n\
             class Notice {{ constructor(message) {{ __notices.push(String(message)); }} }}\n\
             await (async () => {{\n{code}\n}})();\n\
             return __notices;"
        );
        let notices = session.evaluate_async_function(&body);
        // What the script wrote is undone with the rest, even when it then
        // failed.
        let recorded = std::mem::take(&mut *changes.lock().map_err(AppError::operation)?);
        self.undo
            .extend(recorded.into_iter().map(|change| MetaBindUndo {
                path: change.path,
                written: change.after,
                previous: change.before,
            }));
        self.moves.extend(std::mem::take(
            &mut *moves.lock().map_err(AppError::operation)?,
        ));
        let notices = notices.map_err(AppError::operation)?;
        let notices =
            notices
                .as_ref()
                .and_then(Value::as_array)
                .map_or_else(String::new, |notices| {
                    notices
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("; ")
                });
        let ran = js_file.map_or_else(
            || "ran inline JavaScript".to_string(),
            |file| format!("ran {file}"),
        );
        Ok((
            true,
            if notices.is_empty() {
                ran
            } else {
                format!("{ran}: {notices}")
            },
        ))
    }

    /// Writes the edits so far (for a dry run, only records them) and
    /// forgets the notes, so later actions read what scripts wrote.
    fn flush(&mut self, writer: &mut dyn MetaBindWriter) -> Result<(), AppError> {
        let sources = std::mem::take(&mut self.sources);
        let mut kept = BTreeMap::new();
        for (path, (before, after)) in sources {
            let created = self.created.contains(&path);
            if before == after && !created {
                if self.options.dry_run {
                    kept.insert(path, (before, after));
                }
                continue;
            }
            let write = MetaBindFileWrite {
                path: path.clone(),
                before: before.clone(),
                after: after.clone(),
                created,
            };
            if self.options.dry_run {
                kept.insert(path, (before, after));
            } else {
                writer.write(&write)?;
                self.created.remove(&path);
                self.undo.push(MetaBindUndo {
                    path: write.path.clone(),
                    written: Some(write.after.clone()),
                    previous: (!write.created).then(|| write.before.clone()),
                });
                self.writes.push(write);
            }
        }
        if self.options.dry_run {
            self.sources = kept;
            self.finish_dry_run();
            return Ok(());
        }
        let source = std::fs::read_to_string(self.paths.vault_root().join(self.path))
            .map_err(AppError::operation)?;
        self.sources
            .insert(self.path.to_string(), (source.clone(), source));
        Ok(())
    }

    /// Reverses the writes so far, newest first, and says what it did as
    /// the end of the error message. A file changed since its write (by
    /// something other than this press) is left as it is.
    fn undo(&mut self, writer: &mut dyn MetaBindWriter) -> String {
        let mut restored = Vec::new();
        let mut kept = Vec::new();
        for undo in std::mem::take(&mut self.undo).into_iter().rev() {
            let current = std::fs::read_to_string(self.paths.vault_root().join(&undo.path)).ok();
            if current != undo.written {
                kept.push(format!("{} (changed since)", undo.path));
                continue;
            }
            match writer.undo(&undo) {
                Ok(()) => {
                    if !restored.contains(&undo.path) {
                        restored.push(undo.path);
                    }
                }
                Err(error) => kept.push(format!("{} ({})", undo.path, error.message())),
            }
        }
        kept.extend(
            self.moves
                .drain(..)
                .map(|(source, destination)| format!("{destination} (moved from {source})")),
        );
        let mut message = String::new();
        if !restored.is_empty() {
            restored.reverse();
            message = format!("; undid the earlier writes to {}", restored.join(", "));
        }
        if !kept.is_empty() {
            message = format!("{message}; left as they are: {}", kept.join(", "));
        }
        message
    }

    /// A dry run keeps every edit in memory; its writes are what differs.
    fn finish_dry_run(&mut self) {
        self.writes = self
            .sources
            .iter()
            .filter(|(path, (before, after))| before != after || self.created.contains(*path))
            .map(|(path, (before, after))| MetaBindFileWrite {
                path: path.clone(),
                before: before.clone(),
                after: after.clone(),
                created: self.created.contains(path),
            })
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes to disk, as the CLI's writer does without hooks and refresh.
    struct DiskWriter<'a>(&'a VaultPaths, Vec<String>);

    impl MetaBindWriter for DiskWriter<'_> {
        fn write(&mut self, write: &MetaBindFileWrite) -> Result<(), AppError> {
            let target = self.0.vault_root().join(&write.path);
            std::fs::create_dir_all(target.parent().expect("parent")).expect("dir");
            std::fs::write(target, &write.after).expect("write");
            self.1.push(write.path.clone());
            Ok(())
        }

        fn undo(&mut self, undo: &MetaBindUndo) -> Result<(), AppError> {
            undo_metabind_write(self.0, undo, None, vulcan_core::Verbosity::Quiet)
        }
    }

    fn vault(config: &str, files: &[(&str, &str)]) -> (tempfile::TempDir, VaultPaths) {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir_all(dir.path().join(".vulcan")).expect(".vulcan");
        std::fs::write(dir.path().join(".vulcan/config.toml"), config).expect("config");
        for (path, source) in files {
            let target = dir.path().join(path);
            std::fs::create_dir_all(target.parent().expect("parent")).expect("dir");
            std::fs::write(target, source).expect("write");
        }
        let paths = VaultPaths::new(dir.path());
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).expect("scan");
        (dir, paths)
    }

    fn press(
        paths: &VaultPaths,
        path: &str,
        selector: &ButtonSelector,
        dry_run: bool,
    ) -> Result<(MetaBindPressReport, Vec<String>), AppError> {
        let config = vulcan_core::load_vault_config(paths).config;
        let source = std::fs::read_to_string(paths.vault_root().join(path)).expect("read");
        let mut writer = DiskWriter(paths, Vec::new());
        let report = press_metabind_button(
            paths,
            &config,
            path,
            &source,
            selector,
            MetaBindPressOptions {
                dry_run,
                permission_profile: None,
            },
            &mut writer,
        )?;
        Ok((report, writer.1))
    }

    const TEXT_BUTTON: &str = "---\ncount: 1\n---\nInsert below:\nold\n\n```meta-bind-button\nlabel: Edit\nid: edit\nactions:\n  - type: updateMetadata\n    bindTarget: count\n    value: 5\n  - type: insertIntoNote\n    line: selfStart - 2\n    value: inserted\n  - type: regexpReplaceInNote\n    regexp: \"old\\\\n\"\n    replacement: \"\"\n  - type: command\n    command: workspace:new-tab\n  - type: replaceSelf\n    replacement: done\n```\n";

    #[test]
    fn text_actions_edit_the_note_in_order() {
        let (_dir, paths) = vault("", &[("Note.md", TEXT_BUTTON)]);
        let (dry, written) = press(
            &paths,
            "Note.md",
            &ButtonSelector::Id("edit".to_string()),
            true,
        )
        .expect("dry");
        assert!(written.is_empty(), "a dry run writes nothing");
        assert_eq!(dry.written, vec!["Note.md".to_string()]);
        assert_eq!(
            std::fs::read_to_string(paths.vault_root().join("Note.md")).expect("read"),
            TEXT_BUTTON
        );

        let (report, written) =
            press(&paths, "Note.md", &ButtonSelector::Line(8), false).expect("press");
        assert_eq!(written, vec!["Note.md".to_string()]);
        assert_eq!(report.label, "Edit");
        assert_eq!(report.changes[0].after, Value::from(5));
        assert!(!report.actions[3].ran, "{:?}", report.actions[3]);
        assert_eq!(
            std::fs::read_to_string(paths.vault_root().join("Note.md")).expect("read"),
            "---\ncount: 5\n---\nInsert below:\ninserted\n\ndone\n"
        );
    }

    #[test]
    fn evaluated_updates_need_enable_js_and_see_other_values() {
        let note = "---\ncount: 2\nstep: 3\n---\n```meta-bind-button\nlabel: Add\nid: add\naction:\n  type: updateMetadata\n  bindTarget: count\n  evaluate: true\n  value: \"x + getMetadata('step') + getMetadata('Other#bonus') + getMetadata(['Other', 'extra'].join('#'))\"\n```\n";
        let other = "---\nbonus: 10\nextra: 100\n---\n";
        let (_dir, paths) = vault("", &[("Note.md", note), ("Other.md", other)]);
        let error = press(
            &paths,
            "Note.md",
            &ButtonSelector::Id("add".to_string()),
            false,
        )
        .expect_err("needs enable_js");
        assert!(error.to_string().contains("metabind.enable_js"), "{error}");

        std::fs::write(
            paths.vault_root().join(".vulcan/config.toml"),
            "[metabind]\nenable_js = true\n",
        )
        .expect("config");
        press(
            &paths,
            "Note.md",
            &ButtonSelector::Id("add".to_string()),
            false,
        )
        .expect("press");
        let updated = std::fs::read_to_string(paths.vault_root().join("Note.md")).expect("read");
        assert!(updated.contains("count: 115"), "{updated}");
    }

    #[test]
    fn create_note_numbers_names_that_are_taken() {
        let note = "```meta-bind-button\nlabel: New\nid: new\nactions:\n  - type: createNote\n    folderPath: Inbox\n    fileName: Idea\n  - type: createNote\n    folderPath: Inbox\n    fileName: Idea\n```\n";
        let (_dir, paths) = vault("", &[("Note.md", note), ("Inbox/Idea.md", "taken\n")]);
        let (report, _) = press(
            &paths,
            "Note.md",
            &ButtonSelector::Id("new".to_string()),
            false,
        )
        .expect("press");
        assert_eq!(
            report.created,
            vec!["Inbox/Idea 1.md".to_string(), "Inbox/Idea 2.md".to_string()]
        );
        assert!(paths.vault_root().join("Inbox/Idea 2.md").exists());
    }

    #[test]
    fn js_actions_need_trust_and_see_earlier_edits() {
        let _trust = crate::trust::IsolatedTrust::new();
        let note = "---\ncount: 1\n---\n```meta-bind-button\nlabel: Run\nid: run\nactions:\n  - type: updateMetadata\n    bindTarget: count\n    value: 7\n  - type: js\n    file: scripts/hello.js\n    args:\n      greeting: you\n```\n";
        let script = "const page = dv.page(context.file.path);\nnew Notice(`Hello ${context.args.greeting} from ${context.jsFile.path}`);\n";
        let (_dir, paths) = vault(
            "[metabind]\nenable_js = true\n",
            &[("Note.md", note), ("scripts/hello.js", script)],
        );
        let error = press(
            &paths,
            "Note.md",
            &ButtonSelector::Id("run".to_string()),
            false,
        )
        .expect_err("untrusted");
        assert!(error.to_string().contains("trusted vault"), "{error}");

        crate::trust::add_trust(paths.vault_root()).expect("trust");
        let (report, written) = press(
            &paths,
            "Note.md",
            &ButtonSelector::Id("run".to_string()),
            false,
        )
        .expect("press");
        assert_eq!(
            written,
            vec!["Note.md".to_string()],
            "flushed before the script"
        );
        assert_eq!(
            report.actions[1].detail,
            "ran scripts/hello.js: Hello you from scripts/hello.js"
        );
    }

    #[test]
    fn templater_actions_render_with_vulcans_templater() {
        let note = concat!(
            "Total: x\n",
            "```meta-bind-button\nlabel: T\nid: t\nactions:\n",
            "  - type: templaterCreateNote\n    templateFile: Templates/Idea.md\n",
            "    folderPath: Inbox\n    fileName: Spark\n",
            "  - type: sleep\n    ms: 1\n",
            "  - type: replaceInNote\n    fromLine: 1\n    toLine: 1\n",
            "    replacement: \"Total: <% 2 + 3 %>\"\n    templater: true\n",
            "  - type: runTemplaterFile\n    templateFile: Templates/Idea.md\n",
            "```\n",
        );
        let (_dir, paths) = vault(
            "",
            &[
                ("Note.md", note),
                ("Templates/Idea.md", "# <% tp.file.title %>\n"),
            ],
        );
        let (dry, _) =
            press(&paths, "Note.md", &ButtonSelector::Id("t".into()), true).expect("dry");
        assert!(!dry.actions[1].ran, "a dry run does not wait");
        assert!(!paths.vault_root().join("Inbox/Spark.md").exists());

        let (report, _) =
            press(&paths, "Note.md", &ButtonSelector::Id("t".into()), false).expect("press");
        assert_eq!(report.created, vec!["Inbox/Spark.md".to_string()]);
        assert_eq!(
            std::fs::read_to_string(paths.vault_root().join("Inbox/Spark.md")).expect("read"),
            "# Spark\n"
        );
        assert_eq!(report.actions[1].detail, "waited 1 ms");
        assert!(report.actions[3].ran, "{:?}", report.actions[3]);
        let updated = std::fs::read_to_string(paths.vault_root().join("Note.md")).expect("read");
        assert!(updated.starts_with("Total: 5\n"), "{updated}");
    }

    #[test]
    fn a_failed_action_undoes_the_writes_before_it() {
        let _trust = crate::trust::IsolatedTrust::new();
        let note = concat!(
            "---\ncount: 1\n---\n",
            "```meta-bind-button\nlabel: Run\nid: run\nactions:\n",
            "  - type: updateMetadata\n    bindTarget: count\n    value: 7\n",
            "  - type: createNote\n    fileName: Fresh\n",
            "  - type: inlineJS\n",
            "    code: \"await vault.create('Scripted.md', 'made'); throw new Error('boom')\"\n",
            "```\n",
        );
        let (_dir, paths) = vault(
            "[metabind]\nenable_js = true\n\n[js_runtime]\ndefault_sandbox = \"fs\"\n",
            &[("Note.md", note)],
        );
        crate::trust::add_trust(paths.vault_root()).expect("trust");
        let error = press(&paths, "Note.md", &ButtonSelector::Id("run".into()), false)
            .expect_err("the script fails");
        let message = error.to_string();
        assert!(message.contains("boom"), "{message}");
        assert!(
            message.contains("undid the earlier writes to Fresh.md, Note.md, Scripted.md"),
            "{message}"
        );
        assert_eq!(
            std::fs::read_to_string(paths.vault_root().join("Note.md")).expect("read"),
            note
        );
        assert!(!paths.vault_root().join("Fresh.md").exists());
        assert!(!paths.vault_root().join("Scripted.md").exists());
    }
}
