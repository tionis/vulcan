//! The web editor's assistance (`docs/specs/web-app.md` §8, roadmap 14.1):
//! completion, a live preview and the properties form's field types, each
//! a JSON `POST` with the editor's current text, since that text is the
//! co-editing document's and may not have reached the file yet.
//!
//! Completion is an adapter over [`crate::editor`], the services `vulcan
//! lsp` answers from, run under the reader's profile: a note, heading,
//! block or tag the profile may not read is never offered. The preview is
//! the wiki's renderer over the posted text, which the index rule of
//! `docs/specs/wiki-shell.md` §3.5 exempts because the caller may write
//! the note it renders. All three need write access to the note, as the
//! editor does; a note outside the read paths answers as a missing one.

use serde::Deserialize;
use serde_json::{json, Value};
use vulcan_core::editor::{PositionEncoding, TextPosition};
use vulcan_core::paths::{normalize_relative_input_path, RelativePathOptions};
use vulcan_core::{
    HtmlRenderOptions, PermissionGuard as _, ProfilePermissionGuard, VaultHtmlRenderer, VaultPaths,
};

use super::{link_targets, WebApiResponse, WebAppAddress};
use crate::editor::{EditorCompletionKind, EditorSession};

/// Whether `route` (with `method`) is one of the routes here.
pub(super) fn handles(method: &str, route: &str) -> bool {
    method == "POST"
        && matches!(
            route,
            "editor/complete" | "editor/preview" | "editor/properties"
        )
}

/// Answers one editor request.
pub(super) fn handle(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    address: WebAppAddress<'_>,
    route: &str,
    body: &[u8],
) -> WebApiResponse {
    let result = match route {
        "editor/complete" => arguments(body).and_then(|args| complete(paths, guard, &args)),
        "editor/preview" => arguments(body).and_then(|args| preview(paths, guard, address, &args)),
        "editor/properties" => arguments(body).and_then(|args| properties(paths, guard, &args)),
        _ => Err(refuse(404, "not_found", "no such route")),
    };
    match result {
        Ok(body) => WebApiResponse::ok(body),
        Err(refused) => *refused,
    }
}

type Refused = Box<WebApiResponse>;

type Answer = Result<Value, Refused>;

fn refuse(status: u16, code: &str, message: impl Into<String>) -> Refused {
    Box::new(WebApiResponse::error(status, code, message))
}

fn arguments<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Refused> {
    serde_json::from_slice(body)
        .map_err(|error| refuse(400, "invalid_argument", format!("invalid body: {error}")))
}

/// The note the editor has open: a vault-relative Markdown path the
/// profile may read (else it is absent) and write (else it is denied).
fn editable_note(guard: &ProfilePermissionGuard, input: &str) -> Result<String, Refused> {
    let path = normalize_relative_input_path(
        input,
        RelativePathOptions {
            expected_extension: Some("md"),
            append_extension_if_missing: false,
        },
    )
    .map_err(|error| refuse(400, "invalid_argument", error.to_string()))?;
    if guard.check_read_path(&path).is_err() {
        return Err(refuse(404, "not_found", format!("no note `{path}`")));
    }
    guard
        .check_write_path(&path)
        .map_err(|error| refuse(403, "permission_denied", error.to_string()))?;
    Ok(path)
}

/// An editor session over the vault under the reader's profile with the
/// posted text open, positions counted in UTF-16 code units as the
/// browser's strings are.
fn session(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    path: &str,
    text: &str,
) -> EditorSession {
    let mut session = EditorSession::new(paths.clone(), PositionEncoding::Utf16);
    session.set_permission_guard(guard.clone());
    session.open(path, 0, text.to_string());
    session
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompleteArgs {
    path: String,
    text: String,
    /// Zero-based line of the cursor.
    line: u32,
    /// Zero-based column of the cursor in UTF-16 code units.
    character: u32,
}

fn kind_name(kind: EditorCompletionKind) -> &'static str {
    match kind {
        EditorCompletionKind::Note => "note",
        EditorCompletionKind::Alias => "alias",
        EditorCompletionKind::Attachment => "attachment",
        EditorCompletionKind::Heading => "heading",
        EditorCompletionKind::Block => "block",
        EditorCompletionKind::Tag => "tag",
        EditorCompletionKind::Property => "property",
        EditorCompletionKind::Value => "value",
    }
}

/// `POST editor/complete`: `{path, text, line, character}`. Answers
/// `{range: {start, end}, items: [{label, kind, insert, filter?,
/// detail?}], incomplete}` for a link target, heading, block id, tag,
/// property key or value being typed at the cursor, or `{items: []}` when
/// nothing is.
fn complete(paths: &VaultPaths, guard: &ProfilePermissionGuard, args: &CompleteArgs) -> Answer {
    let path = editable_note(guard, &args.path)?;
    let session = session(paths, guard, &path, &args.text);
    let position = TextPosition {
        line: args.line,
        column: args.character,
    };
    let completion = session
        .completion(&path, position)
        .map_err(|error| refuse(500, "failed", error.to_string()))?;
    let Some(completion) = completion else {
        return Ok(json!({ "items": [], "incomplete": false }));
    };
    let at =
        |position: TextPosition| json!({ "line": position.line, "character": position.column });
    let items = completion
        .items
        .into_iter()
        .map(|item| {
            json!({
                "label": item.label,
                "kind": kind_name(item.kind),
                "insert": item.insert_text,
                "filter": item.filter_text,
                "detail": item.detail,
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "range": { "start": at(completion.range.start), "end": at(completion.range.end) },
        "items": items,
        "incomplete": completion.incomplete,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TextArgs {
    path: String,
    text: String,
}

/// `POST editor/preview`: `{path, text}`. Answers `{html, headings,
/// diagnostics}`, the text rendered as the note's page renders it, with
/// app links; links resolve against the index, and an attachment links
/// to its file when the note's indexed links already reach it.
fn preview(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    address: WebAppAddress<'_>,
    args: &TextArgs,
) -> Answer {
    let path = editable_note(guard, &args.path)?;
    let filter = guard.read_filter();
    let links =
        vulcan_core::query_links_with_filter(paths, &path, Some(&filter)).unwrap_or_else(|_| {
            vulcan_core::OutgoingLinksReport {
                note_path: path.clone(),
                matched_by: vulcan_core::NoteMatchKind::Path,
                links: Vec::new(),
            }
        });
    let targets = link_targets(paths, guard, address, Some(&filter), &links)
        .map_err(|error| refuse(500, "failed", format!("{error:?}")))?;
    let profile = guard.profile_name();
    let rendered = VaultHtmlRenderer::load_with_guard(paths, Some(guard)).render(
        &blank_frontmatter(&args.text),
        &HtmlRenderOptions {
            source_path: Some(&path),
            guard: Some(guard),
            permission_profile: Some(profile),
            full_document: false,
            link_targets: Some(&targets),
            dataview_js_policy: vulcan_core::vault_dataview_js_policy(paths, None),
            ..HtmlRenderOptions::default()
        },
    );
    Ok(json!({
        "html": rendered.html,
        "headings": rendered.headings,
        "diagnostics": rendered.diagnostics,
    }))
}

/// `text` with its frontmatter's lines left empty: the page renders the
/// body alone, and the rendered blocks' `data-line`s stay the editor's
/// line numbers.
pub(super) fn blank_frontmatter(text: &str) -> String {
    let mut lines = text.split_inclusive('\n');
    if lines.next().map(str::trim_end) != Some("---") {
        return text.to_string();
    }
    let mut blanked = String::from("\n");
    for line in lines.by_ref() {
        blanked.push('\n');
        if matches!(line.trim_end(), "---" | "...") {
            blanked.extend(lines);
            return blanked;
        }
    }
    // An unclosed fence is no frontmatter.
    text.to_string()
}

/// One property the form knows a type for.
struct Field {
    key: String,
    /// `None`: a schema field that declares no type (yet).
    kind: Option<&'static str>,
    /// Where the type came from: `schema` (a matched mdbase type),
    /// `vault` (the vault's configured property types) or `observed` (the
    /// values notes the reader may read hold).
    source: &'static str,
    values: Vec<Value>,
    /// A matched mdbase type declares the property.
    declared: bool,
    required: bool,
}

/// The form type of an Obsidian property type (`.obsidian/types.json`).
fn vault_kind(kind: &str) -> &'static str {
    match kind {
        "multitext" | "aliases" | "tags" => "list",
        "number" => "number",
        "checkbox" => "checkbox",
        "date" => "date",
        "datetime" => "datetime",
        _ => "text",
    }
}

/// The form type of a value type the index observed.
fn observed_kind(kind: &str) -> &'static str {
    match kind {
        "list" => "list",
        "number" => "number",
        "boolean" => "checkbox",
        "date" => "date",
        "datetime" => "datetime",
        "object" => "object",
        _ => "text",
    }
}

/// `POST editor/properties`: `{path, text}`. Answers `{properties: [{key,
/// type, source, values, declared, required}]}`: the type of every
/// property the form can tell one for, `type` being `text`, `list`,
/// `number`, `checkbox`, `date`, `datetime` or `object`. A matched mdbase
/// type's schema (matched against the posted frontmatter) comes first,
/// then the vault's configured types, then what the readable notes hold;
/// `values` are the values a schema allows.
fn properties(paths: &VaultPaths, guard: &ProfilePermissionGuard, args: &TextArgs) -> Answer {
    let path = editable_note(guard, &args.path)?;
    let filter = guard.read_filter();
    let mut fields = Vec::<Field>::new();
    for (key, kind, values, required) in schema_fields(paths, &filter, &path, &args.text) {
        fields.push(Field {
            key,
            kind,
            source: "schema",
            values,
            declared: true,
            required,
        });
    }
    let config = vulcan_core::load_vault_config(paths).config;
    for (key, kind) in &config.property_types {
        if !fields.iter().any(|field| field.key == *key) {
            fields.push(Field {
                key: key.clone(),
                kind: Some(vault_kind(kind)),
                source: "vault",
                values: Vec::new(),
                declared: false,
                required: false,
            });
        }
    }
    let observed = vulcan_core::list_properties_with_filter(paths, Some(&filter))
        .map_err(|error| refuse(500, "failed", error.to_string()))?;
    for entry in observed.into_iter().filter(|entry| entry.count > 0) {
        if let Some(field) = fields.iter_mut().find(|field| field.key == entry.key) {
            // A schema field without a declared type takes the observed one.
            if field.kind.is_none() {
                field.kind = entry.types.first().map(|kind| observed_kind(kind));
            }
            continue;
        }
        fields.push(Field {
            kind: Some(
                entry
                    .types
                    .first()
                    .map_or("text", |kind| observed_kind(kind)),
            ),
            key: entry.key,
            source: "observed",
            values: Vec::new(),
            declared: false,
            required: false,
        });
    }
    let properties = fields
        .into_iter()
        .map(|field| {
            json!({
                "key": field.key,
                "type": field.kind.unwrap_or("text"),
                "source": field.source,
                "values": field.values,
                "declared": field.declared,
                "required": field.required,
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({ "properties": properties }))
}

/// The fields the mdbase types matching the note declare, with their
/// form type, allowed values and whether one is required; nothing when
/// the vault is no mdbase collection, the note is no record, or the
/// profile may not read the collection's configuration.
#[allow(clippy::type_complexity)]
fn schema_fields(
    paths: &VaultPaths,
    filter: &vulcan_core::PermissionFilter,
    path: &str,
    text: &str,
) -> Vec<(String, Option<&'static str>, Vec<Value>, bool)> {
    use vulcan_core::mdbase;
    if !filter.is_allowed("mdbase.yaml") {
        return Vec::new();
    }
    let Ok(Some(collection)) = mdbase::load_mdbase_collection(paths.vault_root()) else {
        return Vec::new();
    };
    if !mdbase::is_mdbase_record_path(&collection, path).unwrap_or(false) {
        return Vec::new();
    }
    let Ok(registry) = mdbase::load_mdbase_type_registry_authorized(&collection, Some(filter))
    else {
        return Vec::new();
    };
    let config = vulcan_core::load_vault_config(paths).config;
    let frontmatter = vulcan_core::parse_document_at(text, &config, path)
        .frontmatter
        .and_then(|frontmatter| serde_json::to_value(frontmatter).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    let matched = mdbase::match_mdbase_record_types(&collection, &registry, path, &frontmatter);
    let mut fields = Vec::<(String, Option<&'static str>, Vec<Value>, bool)>::new();
    for type_name in &matched.types {
        let Some(definition) = registry.get(type_name) else {
            continue;
        };
        let schema = &definition.schema;
        for (key, required) in mdbase::mdbase_schema_property_keys(schema) {
            let kind = mdbase::mdbase_schema_property_type(schema, &key);
            let values = mdbase::mdbase_schema_property_values(schema, &key)
                .into_iter()
                .map(|allowed| allowed.value);
            match fields.iter_mut().find(|field| field.0 == key) {
                Some(field) => {
                    field.1 = field.1.or(kind);
                    for value in values {
                        if !field.2.contains(&value) {
                            field.2.push(value);
                        }
                    }
                    field.3 |= required;
                }
                None => fields.push((key, kind, values.collect(), required)),
            }
        }
    }
    fields
}
