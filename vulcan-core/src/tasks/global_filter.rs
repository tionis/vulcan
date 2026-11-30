//! The Tasks plugin's global filter and global query, which apply to every
//! Tasks query a note's code block runs: only checklist items carrying the
//! global filter tag are tasks, the global query's lines come before the
//! block's own, and with `remove_global_filter` the tag is hidden from the
//! tasks a query shows.

use serde_json::Value;

use crate::config::TasksConfig;

use super::TasksQueryResult;

/// The query a Tasks query `source` runs as: the global filter as a
/// `tag includes` line, then the global query when `include_global_query`
/// (code blocks include it, as in Obsidian), then `source`.
#[must_use]
pub fn tasks_query_source(
    config: &TasksConfig,
    source: &str,
    include_global_query: bool,
) -> String {
    let mut sections = Vec::new();
    if let Some(tag) = global_filter(config) {
        sections.push(format!("tag includes {tag}"));
    }
    if include_global_query {
        if let Some(query) = config
            .global_query
            .as_deref()
            .map(str::trim)
            .filter(|query| !query.is_empty())
        {
            sections.push(query.to_string());
        }
    }
    if !source.trim().is_empty() {
        sections.push(source.trim().to_string());
    }
    sections.join("\n")
}

/// Hides the global filter tag from `result`'s tasks when
/// `remove_global_filter` is set.
pub fn strip_global_filter_from_output(result: &mut TasksQueryResult, config: &TasksConfig) {
    if !config.remove_global_filter {
        return;
    }
    let Some(global_filter) = global_filter(config) else {
        return;
    };
    let normalized = normalize_tag_name(global_filter);
    for task in &mut result.tasks {
        strip_task_global_filter(task, global_filter, &normalized);
    }
    for group in &mut result.groups {
        for task in &mut group.tasks {
            strip_task_global_filter(task, global_filter, &normalized);
        }
    }
}

fn global_filter(config: &TasksConfig) -> Option<&str> {
    config
        .global_filter
        .as_deref()
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
}

fn normalize_tag_name(tag: &str) -> String {
    tag.trim().trim_start_matches('#').to_ascii_lowercase()
}

fn strip_task_global_filter(task: &mut Value, raw_tag: &str, normalized_tag: &str) {
    let Some(object) = task.as_object_mut() else {
        return;
    };

    if let Some(Value::Array(tags)) = object.get_mut("tags") {
        tags.retain(|tag| {
            tag.as_str()
                .is_none_or(|tag| normalize_tag_name(tag) != normalized_tag)
        });
    }

    for field in ["text", "visual"] {
        if let Some(Value::String(text)) = object.get_mut(field) {
            *text = strip_tag_from_text(text, raw_tag, normalized_tag);
        }
    }

    if let Some(Value::Array(children)) = object.get_mut("children") {
        for child in children {
            strip_task_global_filter(child, raw_tag, normalized_tag);
        }
    }
}

fn strip_tag_from_text(text: &str, raw_tag: &str, normalized_tag: &str) -> String {
    text.split_whitespace()
        .filter(|token| {
            !token.eq_ignore_ascii_case(raw_tag) && normalize_tag_name(token) != normalized_tag
        })
        .collect::<Vec<_>>()
        .join(" ")
}
