use crate::{Cli, CliError};
use serde::Serialize;
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListOutputControls {
    pub(crate) fields: Option<Vec<String>>,
    pub(crate) limit: Option<usize>,
    pub(crate) offset: usize,
}

impl ListOutputControls {
    pub(crate) fn from_cli(cli: &Cli) -> Self {
        Self {
            fields: cli.fields.clone(),
            limit: cli.limit,
            offset: cli.offset,
        }
    }

    pub(crate) fn with_saved_defaults(
        &self,
        fields: Option<Vec<String>>,
        limit: Option<usize>,
    ) -> Self {
        Self {
            fields: self.fields.clone().or(fields),
            limit: self.limit.or(limit),
            offset: self.offset,
        }
    }

    pub(crate) fn requested_result_limit(&self) -> Option<usize> {
        self.limit.map(|limit| limit.saturating_add(self.offset))
    }
}

pub(crate) fn print_json<T: Serialize>(value: &T) -> Result<(), CliError> {
    println!(
        "{}",
        serde_json::to_string(value).map_err(CliError::operation)?
    );
    Ok(())
}

pub(crate) fn print_json_lines(
    rows: Vec<Value>,
    fields: Option<&[String]>,
) -> Result<(), CliError> {
    for row in rows {
        let selected = select_fields(row, fields);
        println!(
            "{}",
            serde_json::to_string(&selected).map_err(CliError::operation)?
        );
    }
    Ok(())
}

pub(crate) fn select_fields(row: Value, fields: Option<&[String]>) -> Value {
    let Some(fields) = fields else {
        return row;
    };
    let Some(object) = row.as_object() else {
        return row;
    };
    let mut selected = Map::new();
    for field in fields {
        if let Some(value) = selected_field_value(object, field) {
            selected.insert(field.clone(), value);
        }
    }
    Value::Object(selected)
}

fn selected_field_value(object: &Map<String, Value>, field: &str) -> Option<Value> {
    if let Some(value) = object.get(field) {
        return Some(value.clone());
    }

    if field.contains('.') {
        if let Some(value) = nested_field_value(object, field) {
            return Some(value);
        }
        if let Some(value) = file_alias_field_value(object, field) {
            return Some(value);
        }
    } else if let Some(Value::Object(properties)) = object.get("properties") {
        if let Some(value) = properties.get(field) {
            return Some(value.clone());
        }
    }

    None
}

fn nested_field_value(object: &Map<String, Value>, field: &str) -> Option<Value> {
    let mut segments = field.split('.');
    let first = segments.next()?;
    let mut current = object.get(first)?;

    for segment in segments {
        let Value::Object(map) = current else {
            return None;
        };
        current = map.get(segment)?;
    }

    Some(current.clone())
}

fn file_alias_field_value(object: &Map<String, Value>, field: &str) -> Option<Value> {
    let alias = match field {
        "file.path" => "document_path",
        "file.name" => "file_name",
        "file.ext" | "file.extension" => "file_ext",
        "file.ctime" => "file_ctime",
        "file.mtime" => "file_mtime",
        "file.tags" => "tags",
        "file.starred" => "starred",
        _ => return None,
    };
    object.get(alias).cloned()
}

pub(crate) fn print_selected_human_fields(row: &Value, fields: &[String]) {
    let Some(object) = row.as_object() else {
        println!("{row}");
        return;
    };

    let rendered = fields
        .iter()
        .filter_map(|field| {
            object
                .get(field)
                .map(|value| format!("{field}={}", render_human_value(value)))
        })
        .collect::<Vec<_>>();

    println!("{}", rendered.join(" | "));
}

#[allow(clippy::float_cmp, clippy::cast_possible_truncation)]
pub(crate) fn render_human_value(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Null => "null".to_string(),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(0.0);
            if f == f.trunc() && f.abs() < 1e15 {
                format!("{}", f as i64)
            } else {
                n.to_string()
            }
        }
        _ => value.to_string(),
    }
}

pub(crate) fn paginated_items<'a, T>(items: &'a [T], controls: &ListOutputControls) -> &'a [T] {
    let start = controls.offset.min(items.len());
    let end = controls.limit.map_or(items.len(), |limit| {
        start.saturating_add(limit).min(items.len())
    });

    &items[start..end]
}

pub(crate) fn render_dataview_inline_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        _ => serde_json::to_string(value).expect("inline result should serialize"),
    }
}

pub(crate) fn markdown_table_column_count(
    header_count: usize,
    row_widths: impl IntoIterator<Item = usize>,
) -> usize {
    row_widths.into_iter().fold(header_count, usize::max)
}

pub(crate) fn markdown_table_header_lines(headers: &[String], column_count: usize) -> [String; 2] {
    [
        markdown_table_row(headers.iter().map(String::as_str), column_count),
        markdown_table_row((0..column_count).map(|_| "---"), column_count),
    ]
}

pub(crate) fn markdown_table_row<I, S>(cells: I, column_count: usize) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    if column_count == 0 {
        return String::new();
    }

    let mut rendered = cells
        .into_iter()
        .take(column_count)
        .map(|cell| escape_markdown_table_cell(cell.as_ref()))
        .collect::<Vec<_>>();
    rendered.resize(column_count, String::new());
    format!("| {} |", rendered.join(" | "))
}

fn escape_markdown_table_cell(value: &str) -> String {
    value
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('|', "\\|")
        .replace('\n', "<br>")
}

#[cfg(test)]
mod tests {
    use super::{
        markdown_table_column_count, markdown_table_header_lines, markdown_table_row, select_fields,
    };
    use serde_json::json;

    #[test]
    fn select_fields_supports_property_keys_and_file_aliases() {
        let row = json!({
            "document_path": "Projects/Alpha.md",
            "file_name": "Alpha",
            "file_ext": "md",
            "file_mtime": 123,
            "tags": ["#project"],
            "starred": true,
            "properties": {
                "status": "done",
                "owner": "alice"
            }
        });

        let selected = select_fields(
            row,
            Some(&[
                "file.path".to_string(),
                "file.tags".to_string(),
                "status".to_string(),
                "properties.owner".to_string(),
            ]),
        );

        assert_eq!(
            selected,
            json!({
                "file.path": "Projects/Alpha.md",
                "file.tags": ["#project"],
                "status": "done",
                "properties.owner": "alice"
            })
        );
    }

    #[test]
    fn markdown_table_rows_escape_pipes_and_newlines() {
        assert_eq!(
            markdown_table_row(["[[Projects/Alpha|Alias]]", "line 1\nline 2"], 2),
            "| [[Projects/Alpha\\|Alias]] | line 1<br>line 2 |"
        );
    }

    #[test]
    fn markdown_table_headers_pad_to_the_widest_row() {
        let column_count = markdown_table_column_count(1, [3]);
        let [header, separator] =
            markdown_table_header_lines(&["Status".to_string()], column_count);

        assert_eq!(column_count, 3);
        assert_eq!(header, "| Status |  |  |");
        assert_eq!(separator, "| --- | --- | --- |");
    }
}

/// One table cell: its plain text, which sets the column width, and how it
/// shows (the same text, possibly with ANSI styling).
pub(crate) struct Cell {
    pub(crate) text: String,
    pub(crate) styled: String,
}

impl Cell {
    pub(crate) fn plain(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            styled: text.clone(),
            text,
        }
    }

    pub(crate) fn styled(text: impl Into<String>, style: impl FnOnce(&str) -> String) -> Self {
        let text = text.into();
        Self {
            styled: style(&text),
            text,
        }
    }
}

/// Left-aligned columns two spaces apart, widths by display width; the last
/// column is not padded.
pub(crate) fn render_table(
    out: &mut String,
    headers: &[&str],
    rows: &[Vec<Cell>],
    no_header: bool,
    palette: crate::AnsiPalette,
) {
    use unicode_width::UnicodeWidthStr;
    let mut widths = headers
        .iter()
        .map(|header| if no_header { 0 } else { header.width() })
        .collect::<Vec<_>>();
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.text.width());
        }
    }
    let last = headers.len() - 1;
    let line = |cells: Vec<(String, usize)>| {
        let mut line = String::new();
        for (index, (styled, text_width)) in cells.into_iter().enumerate() {
            line.push_str(&styled);
            if index < last {
                line.push_str(&" ".repeat(widths[index] - text_width + 2));
            }
        }
        line.trim_end().to_string() + "\n"
    };
    if !no_header {
        out.push_str(&line(
            headers
                .iter()
                .map(|header| (palette.bold(header), header.width()))
                .collect(),
        ));
    }
    for row in rows {
        out.push_str(&line(
            row.iter()
                .map(|cell| (cell.styled.clone(), cell.text.width()))
                .collect(),
        ));
    }
}

/// A Markdown table of the cells' plain text.
pub(crate) fn render_markdown_table(out: &mut String, headers: &[&str], rows: &[Vec<Cell>]) {
    let headers = headers.iter().map(ToString::to_string).collect::<Vec<_>>();
    for line in markdown_table_header_lines(&headers, headers.len()) {
        out.push_str(&line);
        out.push('\n');
    }
    for row in rows {
        out.push_str(&markdown_table_row(
            row.iter().map(|cell| cell.text.as_str()),
            headers.len(),
        ));
        out.push('\n');
    }
}

/// A table for human output, or a Markdown table for `--output markdown`.
pub(crate) fn render_table_for(
    output: crate::OutputFormat,
    out: &mut String,
    headers: &[&str],
    rows: &[Vec<Cell>],
    palette: crate::AnsiPalette,
) {
    if output == crate::OutputFormat::Markdown {
        render_markdown_table(out, headers, rows);
    } else {
        render_table(out, headers, rows, false, palette);
    }
}

/// Candidates close to `name` (a prefix either way, containing a name of three
/// or more characters, or at most two edits away), closest first.
pub(crate) fn close_matches<'a>(
    name: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Vec<&'a str> {
    let mut close = candidates
        .into_iter()
        .filter(|candidate| {
            candidate.starts_with(name)
                || name.starts_with(*candidate)
                || (name.chars().count() >= 3 && candidate.contains(name))
                || edit_distance(name, candidate) <= 2
        })
        .collect::<Vec<_>>();
    close.sort_by_key(|candidate| (edit_distance(name, candidate), *candidate));
    close.dedup();
    close
}

/// "did you mean `x`?" for up to three close matches, or `None`.
pub(crate) fn did_you_mean(close: &[&str]) -> Option<String> {
    match close {
        [] => None,
        [one] => Some(format!("did you mean `{one}`?")),
        several => Some(format!(
            "did you mean one of {}?",
            several
                .iter()
                .take(3)
                .map(|candidate| format!("`{candidate}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// "<what> `<name>` does not exist", followed by close matches, or by the
/// configured names when there are only a few, or by `hint`.
pub(crate) fn unknown_name_message<'a>(
    what: &str,
    name: &str,
    candidates: impl IntoIterator<Item = &'a str>,
    hint: &str,
) -> String {
    let candidates = candidates.into_iter().collect::<Vec<_>>();
    let mut message = format!("{what} `{name}` does not exist");
    if let Some(suggestion) = did_you_mean(&close_matches(name, candidates.iter().copied())) {
        message.push_str("; ");
        message.push_str(&suggestion);
    } else if candidates.is_empty() {
        message.push_str("; none are configured");
    } else if candidates.len() <= 8 {
        message.push_str("; configured: ");
        message.push_str(
            &candidates
                .iter()
                .map(|candidate| format!("`{candidate}`"))
                .collect::<Vec<_>>()
                .join(", "),
        );
    } else if !hint.is_empty() {
        message.push_str("; ");
        message.push_str(hint);
    }
    message
}

/// Levenshtein distance over characters.
pub(crate) fn edit_distance(left: &str, right: &str) -> usize {
    let right = right.chars().collect::<Vec<_>>();
    let mut previous = (0..=right.len()).collect::<Vec<_>>();
    for (i, left_char) in left.chars().enumerate() {
        let mut current = vec![i + 1];
        for (j, right_char) in right.iter().enumerate() {
            let substitution = previous[j] + usize::from(left_char != *right_char);
            current.push(substitution.min(previous[j + 1] + 1).min(current[j] + 1));
        }
        previous = current;
    }
    previous[right.len()]
}

#[cfg(test)]
mod table_tests {
    use super::*;

    #[test]
    fn edit_distance_counts_single_character_edits() {
        assert_eq!(edit_distance("saga", "saga"), 0);
        assert_eq!(edit_distance("sag", "saga"), 1);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(edit_distance("", "abc"), 3);
    }

    #[test]
    fn tables_align_by_display_width_without_trailing_spaces() {
        let mut out = String::new();
        render_table(
            &mut out,
            &["ID", "PATH"],
            &[
                vec![Cell::plain("ä-wiki"), Cell::plain("~/a")],
                vec![Cell::plain("b"), Cell::plain("~/b")],
            ],
            false,
            crate::AnsiPalette::new(false),
        );
        assert_eq!(out, "ID      PATH\nä-wiki  ~/a\nb       ~/b\n");
    }

    #[test]
    fn markdown_tables_escape_pipes() {
        let mut out = String::new();
        render_markdown_table(
            &mut out,
            &["ROUTE", "ROOT"],
            &[vec![Cell::plain("logs"), Cell::plain("a|b")]],
        );
        assert_eq!(out, "| ROUTE | ROOT |\n| --- | --- |\n| logs | a\\|b |\n");
    }

    #[test]
    fn unknown_names_suggest_close_ones_or_list_the_few_there_are() {
        let profiles = [
            "players_starwars",
            "players_shadowrun",
            "players_chronicles",
        ];
        assert_eq!(
            unknown_name_message("Outline profile", "players_star_wars", profiles, ""),
            "Outline profile `players_star_wars` does not exist; did you mean `players_starwars`?"
        );
        assert_eq!(
            unknown_name_message("integration route", "logs", ["shadowrun_logs"], ""),
            "integration route `logs` does not exist; did you mean `shadowrun_logs`?"
        );
        assert_eq!(
            unknown_name_message("integration route", "wiki", ["shadowrun_logs"], ""),
            "integration route `wiki` does not exist; configured: `shadowrun_logs`"
        );
        assert_eq!(
            unknown_name_message("integration route", "logs", [], ""),
            "integration route `logs` does not exist; none are configured"
        );
        let many = [
            "a1",
            "b22",
            "c333",
            "d4444",
            "e5555",
            "f66666",
            "g777777",
            "h8888888",
            "i99999999",
        ];
        assert_eq!(
            unknown_name_message("Outline profile", "zzzzzzzzzzz", many, "see `x`"),
            "Outline profile `zzzzzzzzzzz` does not exist; see `x`"
        );
    }
}
