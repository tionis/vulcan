//! Canvas Bases 0.1 (`canvas-bases`) boards, laid out from a view's rows
//! and stored positions and drawn statically.
//!
//! The plugin keeps each card's geometry in the `.base` view under
//! `canvasBasesNodePositions`, keyed by a node id hashed from the note's
//! path; cards without a stored position take the plugin's automatic
//! layout. `docs/specs/bases-plugin-views.md` §7 is the contract.

use crate::bases::BasesRow;
use crate::bases_charts::value_text;
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

const HEADER: f64 = 42.0;
const PADDING: f64 = 18.0;
const GAP: f64 = 16.0;
const GROUP_GAP: f64 = 48.0;
const GRID_COLUMNS: usize = 4;

/// The plugin's node colours `1` to `6`.
const NODE_COLORS: [&str; 6] = [
    "#e93147", "#ec7500", "#e0ac00", "#08b94e", "#00bfbc", "#8b5cf6",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CanvasNodeKind {
    /// A note.
    File,
    /// A frame around a group's cards.
    Group,
    /// A board-local text card.
    Text,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CanvasProperty {
    pub name: String,
    /// `Empty` when the note has no value.
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CanvasNode {
    /// The plugin's node id (`canvas-bases-file-…`).
    pub id: String,
    pub kind: CanvasNodeKind,
    /// The note, for a file card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// A card's title, a frame's label, or a text card's text.
    pub title: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<CanvasProperty>,
    /// A frame: how many cards its group has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    /// Whether the position came from the view rather than the layout.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stored: bool,
}

/// A link from one card to another.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CanvasEdge {
    pub from: String,
    pub to: String,
    /// The property a property edge comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BasesCanvas {
    /// Frames first, then cards, as drawn from back to front.
    pub nodes: Vec<CanvasNode>,
    pub edges: Vec<CanvasEdge>,
}

/// What a board needs from its view.
pub struct CanvasViewContext<'a> {
    pub view_name: Option<&'a str>,
    pub config: &'a Map<String, Value>,
    pub columns: &'a [String],
    pub grouped: bool,
    pub display_name: &'a dyn Fn(&str) -> String,
}

/// Whether a view type is a Canvas Bases board.
#[must_use]
pub fn is_canvas_view_type(view_type: &str) -> bool {
    view_type.eq_ignore_ascii_case("canvas-bases")
}

/// The property ids a board reads from each row: its card properties and
/// what its edges come from.
#[must_use]
pub fn canvas_value_keys(config: &Map<String, Value>, columns: &[String]) -> Vec<String> {
    let mut keys: Vec<String> = columns.to_vec();
    let mode = edge_mode(config);
    if matches!(mode, "wikilinks" | "all") {
        keys.push("file.links".to_string());
    }
    if matches!(mode, "properties" | "all") {
        keys.extend(edge_properties(config));
    }
    let mut seen = HashSet::new();
    keys.retain(|key| seen.insert(key.clone()));
    keys
}

fn edge_mode(config: &Map<String, Value>) -> &str {
    config
        .get("canvasBasesEdgeMode")
        .and_then(Value::as_str)
        .unwrap_or("none")
}

/// `canvasBasesEdgeProperties` as property ids.
fn edge_properties(config: &Map<String, Value>) -> Vec<String> {
    let names: Vec<String> = match config.get("canvasBasesEdgeProperties") {
        Some(Value::String(text)) => text
            .split(',')
            .map(|name| name.trim().to_string())
            .collect(),
        Some(Value::Array(names)) => names
            .iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    names
        .into_iter()
        .filter(|name| !name.is_empty())
        .map(|name| {
            if ["note.", "file.", "formula."]
                .iter()
                .any(|prefix| name.starts_with(prefix))
            {
                name
            } else {
                format!("note.{name}")
            }
        })
        .collect()
}

/// FNV-1a over UTF-16 code units, in base 36: the plugin's node id hash.
fn node_hash(value: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for unit in value.encode_utf16() {
        hash ^= u32::from(unit);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    let mut digits = Vec::new();
    loop {
        let digit = u8::try_from(hash % 36).unwrap_or(0);
        digits.push(if digit < 10 {
            b'0' + digit
        } else {
            b'a' + digit - 10
        });
        hash /= 36;
        if hash == 0 {
            break;
        }
    }
    digits.reverse();
    String::from_utf8(digits).unwrap_or_default()
}

fn node_id(scope: &str, value: &str) -> String {
    format!("canvas-bases-{scope}-{}", node_hash(value))
}

fn number(config: &Map<String, Value>, key: &str, default: f64, low: f64, high: f64) -> f64 {
    let value = match config.get(key) {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.trim().parse().ok(),
        _ => None,
    };
    value.unwrap_or(default).clamp(low, high)
}

/// A node colour: `1` to `6` or `#rrggbb`.
fn node_color(value: Option<&Value>) -> Option<String> {
    let text = match value? {
        Value::String(text) => text.trim().to_string(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    if let Ok(index) = text.parse::<usize>() {
        return NODE_COLORS
            .get(index.checked_sub(1)?)
            .map(|color| (*color).to_string());
    }
    let hex = text.strip_prefix('#')?;
    (matches!(hex.len(), 3 | 6) && hex.chars().all(|c| c.is_ascii_hexdigit())).then_some(text)
}

fn row_value(row: &BasesRow, key: &str) -> Value {
    if let Some(value) = row.cells.get(key) {
        return value.clone();
    }
    match key {
        "file.name" | "file.basename" => Value::String(row.file_name.clone()),
        "file.path" => Value::String(row.document_path.clone()),
        _ => row
            .properties
            .get(key.strip_prefix("note.").unwrap_or(key))
            .cloned()
            .unwrap_or(Value::Null),
    }
}

/// The notes a value links to, as link targets (`[[Target|alias]]` and
/// bare text alike).
fn link_targets(value: &Value) -> Vec<String> {
    let texts: Vec<&str> = match value {
        Value::String(text) => vec![text],
        Value::Array(values) => values.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let mut targets = Vec::new();
    for text in texts {
        let mut rest = text;
        let mut found = false;
        while let Some(start) = rest.find("[[") {
            let after = &rest[start + 2..];
            let Some(end) = after.find("]]") else { break };
            targets.push(after[..end].to_string());
            rest = &after[end + 2..];
            found = true;
        }
        if !found && !text.trim().is_empty() {
            targets.push(text.trim().to_string());
        }
    }
    targets
        .into_iter()
        .map(|target| {
            let target = target.split('|').next().unwrap_or("");
            let target = target.split('#').next().unwrap_or("");
            target.trim().trim_end_matches(".md").to_string()
        })
        .filter(|target| !target.is_empty())
        .collect()
}

/// Lay out a board.
#[allow(clippy::too_many_lines)] // the plugin's layout, step by step
#[must_use]
pub fn build_canvas(context: &CanvasViewContext<'_>, rows: &[BasesRow]) -> BasesCanvas {
    let config = context.config;
    let width = number(config, "canvasBasesNodeWidth", 320.0, 160.0, 520.0);
    let height = number(config, "canvasBasesNodeHeight", 160.0, 80.0, 320.0);
    let layout = config
        .get("canvasBasesLayout")
        .and_then(Value::as_str)
        .unwrap_or("columns");
    let positions = config
        .get("canvasBasesNodePositions")
        .and_then(Value::as_object);
    let view_name = context.view_name.unwrap_or("Canvas Bases");

    // Groups in row order.
    let mut groups: Vec<(String, Vec<&BasesRow>)> = Vec::new();
    for row in rows {
        let label = if context.grouped {
            match &row.group_value {
                None | Some(Value::Null) => "Empty".to_string(),
                Some(value) => {
                    let text = value_text(value);
                    if text.is_empty() {
                        "Empty".to_string()
                    } else {
                        text
                    }
                }
            }
        } else {
            "All notes".to_string()
        };
        match groups.iter_mut().find(|(name, _)| *name == label) {
            Some((_, members)) => members.push(row),
            None => groups.push((label, vec![row])),
        }
    }

    let properties: Vec<&String> = context
        .columns
        .iter()
        .filter(|column| {
            !matches!(
                column.as_str(),
                "file.name" | "file.basename" | "file.fullname" | "file.path"
            )
        })
        .collect();
    let card = |row: &BasesRow, x: f64, y: f64| CanvasNode {
        id: node_id("file", &row.document_path),
        kind: CanvasNodeKind::File,
        path: Some(row.document_path.clone()),
        title: row.file_name.clone(),
        x,
        y,
        width,
        height,
        color: None,
        properties: properties
            .iter()
            .map(|key| {
                let text = value_text(&row_value(row, key));
                CanvasProperty {
                    name: (context.display_name)(key),
                    value: if text.is_empty() {
                        "Empty".to_string()
                    } else {
                        text
                    },
                }
            })
            .collect(),
        count: None,
        stored: false,
    };
    let frame_size = |columns: usize, rows: usize| {
        #[allow(clippy::cast_precision_loss)]
        let (columns, rows) = (columns.max(1) as f64, rows.max(1) as f64);
        (
            columns * width + (columns - 1.0) * GAP + 2.0 * PADDING,
            HEADER + 2.0 * PADDING + rows * height + (rows - 1.0) * GAP,
        )
    };

    let mut frames = Vec::new();
    let mut cards = Vec::new();
    if context.grouped && layout != "grid" {
        let mut y = 0.0;
        for (index, (label, members)) in groups.iter().enumerate() {
            let (columns, frame_x, frame_y) = if layout == "rows" {
                (GRID_COLUMNS.min(members.len()).max(1), 0.0, y)
            } else {
                #[allow(clippy::cast_precision_loss)]
                let x = index as f64 * (width + 2.0 * PADDING + GROUP_GAP);
                (1, x, 0.0)
            };
            let card_rows = members.len().div_ceil(columns);
            let (frame_width, frame_height) = frame_size(columns, card_rows);
            if layout == "rows" {
                // The plugin steps by a four-column frame's height.
                let (_, step) = frame_size(GRID_COLUMNS, members.len().div_ceil(GRID_COLUMNS));
                y += step + GROUP_GAP;
            }
            frames.push(CanvasNode {
                id: node_id("group", &format!("{view_name}:{label}")),
                kind: CanvasNodeKind::Group,
                path: None,
                title: label.clone(),
                x: frame_x,
                y: frame_y,
                width: frame_width,
                height: frame_height,
                color: None,
                properties: Vec::new(),
                count: Some(members.len()),
                stored: false,
            });
            for (position, row) in members.iter().enumerate() {
                #[allow(clippy::cast_precision_loss)]
                let (column, line) = ((position % columns) as f64, (position / columns) as f64);
                cards.push(card(
                    row,
                    frame_x + PADDING + column * (width + GAP),
                    frame_y + HEADER + PADDING + line * (height + GAP),
                ));
            }
        }
    } else {
        let members: Vec<&BasesRow> = groups
            .iter()
            .flat_map(|(_, rows)| rows.iter().copied())
            .collect();
        let count = members.len();
        let columns = match layout {
            "rows" => GRID_COLUMNS.min(count),
            "grid" => {
                #[allow(
                    clippy::cast_precision_loss,
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss
                )]
                let side = (count as f64).sqrt().ceil() as usize;
                GRID_COLUMNS.min(side)
            }
            _ => 1,
        }
        .max(1);
        for (position, row) in members.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let (column, line) = ((position % columns) as f64, (position / columns) as f64);
            cards.push(card(row, column * (width + GAP), line * (height + GAP)));
        }
    }

    // Manual frames and text cards go below, at the left edge.
    let mut extra = Vec::new();
    if let Some(Value::Array(manual)) = config.get("canvasBasesManualGroups") {
        for group in manual {
            let Some(id) = group.get("id").and_then(Value::as_str) else {
                continue;
            };
            let label = group.get("label").and_then(Value::as_str).unwrap_or(id);
            let (frame_width, frame_height) = frame_size(1, 1);
            extra.push(CanvasNode {
                id: node_id("manual-group", id),
                kind: CanvasNodeKind::Group,
                path: None,
                title: label.to_string(),
                x: 0.0,
                y: 0.0,
                width: frame_width,
                height: frame_height,
                color: None,
                properties: Vec::new(),
                count: Some(0),
                stored: false,
            });
        }
    }
    if let Some(Value::Array(texts)) = config.get("canvasBasesTextCards") {
        for text in texts {
            let Some(id) = text.get("id").and_then(Value::as_str) else {
                continue;
            };
            extra.push(CanvasNode {
                id: node_id("text", id),
                kind: CanvasNodeKind::Text,
                path: None,
                title: text
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                x: 0.0,
                y: 0.0,
                width: width.max(220.0),
                height: height.max(120.0),
                color: None,
                properties: Vec::new(),
                count: None,
                stored: false,
            });
        }
    }
    let mut bottom = frames
        .iter()
        .chain(&cards)
        .map(|node| node.y + node.height)
        .fold(0.0_f64, f64::max);
    for node in &mut extra {
        node.y = bottom + GROUP_GAP;
        bottom = node.y + node.height;
    }

    let mut nodes: Vec<CanvasNode> = frames.into_iter().chain(cards).chain(extra).collect();
    // Stored geometry wins, node by node.
    if let Some(positions) = positions {
        for node in &mut nodes {
            let Some(stored) = positions.get(&node.id).and_then(Value::as_object) else {
                continue;
            };
            let read = |key: &str| stored.get(key).and_then(Value::as_f64);
            if let (Some(x), Some(y)) = (read("x"), read("y")) {
                node.x = x.max(0.0);
                node.y = y.max(0.0);
                node.stored = true;
            }
            if let Some(width) = read("width") {
                node.width = width.max(48.0);
            }
            if let Some(height) = read("height") {
                node.height = height.max(48.0);
            }
            node.color = node_color(stored.get("color"));
        }
    }
    // Groups behind cards.
    nodes.sort_by_key(|node| node.kind != CanvasNodeKind::Group);

    let edges = canvas_edges(config, rows);
    BasesCanvas { nodes, edges }
}

/// Edges between the board's cards from links or link properties, one per
/// source, target, and label; self-links are dropped.
fn canvas_edges(config: &Map<String, Value>, rows: &[BasesRow]) -> Vec<CanvasEdge> {
    let mode = edge_mode(config);
    if mode == "none" {
        return Vec::new();
    }
    // A link target names a card by path or by file name.
    let mut by_name: HashMap<String, Option<&str>> = HashMap::new();
    let mut by_path: HashMap<String, &str> = HashMap::new();
    for row in rows {
        let path = row.document_path.trim_end_matches(".md").to_string();
        by_path.insert(path.to_lowercase(), &row.document_path);
        by_name
            .entry(row.file_name.to_lowercase())
            .and_modify(|found| *found = None)
            .or_insert(Some(&row.document_path));
    }
    let resolve = |target: &str| -> Option<&str> {
        let key = target.to_lowercase();
        by_path
            .get(&key)
            .copied()
            .or_else(|| by_name.get(&key).copied().flatten())
    };
    let mut sources: Vec<(String, Option<String>)> = Vec::new();
    if matches!(mode, "wikilinks" | "all") {
        sources.push(("file.links".to_string(), None));
    }
    if matches!(mode, "properties" | "all") {
        for key in edge_properties(config) {
            let label = key.strip_prefix("note.").unwrap_or(&key).to_string();
            sources.push((key, Some(label)));
        }
    }
    let mut seen = HashSet::new();
    let mut edges = Vec::new();
    for row in rows {
        for (key, label) in &sources {
            for target in link_targets(&row_value(row, key)) {
                let Some(target) = resolve(&target) else {
                    continue;
                };
                if target == row.document_path {
                    continue;
                }
                let edge = CanvasEdge {
                    from: node_id("file", &row.document_path),
                    to: node_id("file", target),
                    label: label.clone(),
                };
                if seen.insert((edge.from.clone(), edge.to.clone(), edge.label.clone())) {
                    edges.push(edge);
                }
            }
        }
    }
    edges
}

// ── Drawing ──────────────────────────────────────────────────────────────────

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn clip(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(chars.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

const CANVAS_CSS: &str = ".cb-frame{fill:var(--background-secondary,var(--bg,#f6f6f6));stroke:var(--background-modifier-border,var(--border-strong,#ccc))}.cb-card{fill:var(--background-primary,var(--bg,#fff));stroke:var(--background-modifier-border,var(--border-strong,#bbb))}.cb-text{fill:var(--background-primary-alt,var(--bg,#fffbe6));stroke:var(--background-modifier-border,var(--border-strong,#ccc))}.cb-title{fill:var(--text-normal,var(--text,#222));font-weight:600}.cb-body{fill:var(--text-normal,var(--text,#222))}.cb-muted{fill:var(--text-muted,var(--muted,#666))}.cb-edge{stroke:var(--text-muted,var(--muted,#888))}.cb-arrow{fill:var(--text-muted,var(--muted,#888))}";

/// A board as a static SVG: frames, cards (linked to their notes where
/// `href` knows them), text cards, and edges.
#[must_use]
#[allow(clippy::too_many_lines)] // one drawing pass: frames, edges, cards
pub fn render_canvas_svg(canvas: &BasesCanvas, href: &dyn Fn(&str) -> Option<String>) -> String {
    const MARGIN: f64 = 20.0;
    let right = canvas
        .nodes
        .iter()
        .map(|node| node.x + node.width)
        .fold(0.0_f64, f64::max);
    let bottom = canvas
        .nodes
        .iter()
        .map(|node| node.y + node.height)
        .fold(0.0_f64, f64::max);
    let (width, height) = (right + 2.0 * MARGIN, bottom + 2.0 * MARGIN);
    let marker = format!(
        "cb{}",
        node_hash(&serde_json::to_string(canvas).unwrap_or_default())
    );
    let mut out = format!(
        "<figure class=\"bases-canvas\"><svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{x} {y} {width} {height}\" style=\"max-width:100%;height:auto\" width=\"{width}\" role=\"img\" aria-label=\"Canvas\" font-family=\"sans-serif\" font-size=\"13\"><style>{CANVAS_CSS}</style><defs><marker id=\"{marker}\" viewBox=\"0 0 10 10\" refX=\"10\" refY=\"5\" markerWidth=\"8\" markerHeight=\"8\" orient=\"auto-start-reverse\"><path d=\"M0,0L10,5L0,10z\" class=\"cb-arrow\" fill=\"#888\"/></marker></defs>",
        x = -MARGIN,
        y = -MARGIN,
    );
    let nodes: BTreeMap<&str, &CanvasNode> = canvas
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();
    for node in canvas
        .nodes
        .iter()
        .filter(|node| node.kind == CanvasNodeKind::Group)
    {
        let stroke = node
            .color
            .as_deref()
            .map_or_else(String::new, |color| format!(" style=\"stroke:{color}\""));
        let _ = write!(
            out,
            "<g><rect x=\"{:.0}\" y=\"{:.0}\" width=\"{:.0}\" height=\"{:.0}\" rx=\"10\" class=\"cb-frame\" fill=\"#f6f6f6\" stroke=\"#ccc\"{stroke}/><text x=\"{:.0}\" y=\"{:.0}\" class=\"cb-title\" fill=\"#222\">{}</text><text x=\"{:.0}\" y=\"{:.0}\" text-anchor=\"end\" class=\"cb-muted\" fill=\"#666\">{}</text></g>",
            node.x,
            node.y,
            node.width,
            node.height,
            node.x + PADDING,
            node.y + 27.0,
            escape(&clip(&node.title, 40)),
            node.x + node.width - PADDING,
            node.y + 27.0,
            node.count.unwrap_or(0)
        );
    }
    // Edges between the same two cards, either way, are spread apart.
    let mut pairs: HashMap<(&str, &str), usize> = HashMap::new();
    for edge in &canvas.edges {
        let key = if edge.from < edge.to {
            (edge.from.as_str(), edge.to.as_str())
        } else {
            (edge.to.as_str(), edge.from.as_str())
        };
        *pairs.entry(key).or_default() += 1;
    }
    let mut drawn: HashMap<(&str, &str), usize> = HashMap::new();
    for edge in &canvas.edges {
        let (Some(from), Some(to)) = (nodes.get(edge.from.as_str()), nodes.get(edge.to.as_str()))
        else {
            continue;
        };
        let key = if edge.from < edge.to {
            (edge.from.as_str(), edge.to.as_str())
        } else {
            (edge.to.as_str(), edge.from.as_str())
        };
        let count = pairs.get(&key).copied().unwrap_or(1);
        let index = drawn.entry(key).or_default();
        #[allow(clippy::cast_precision_loss)]
        let offset = (*index as f64 - (count as f64 - 1.0) / 2.0) * 10.0;
        *index += 1;
        let ((mut x1, mut y1), (mut x2, mut y2)) = edge_ends(from, to);
        let length = (x2 - x1).hypot(y2 - y1);
        if length > 0.0 {
            // Perpendicular, the same side whichever way the edge runs.
            let sign = if edge.from < edge.to { 1.0 } else { -1.0 };
            let (nx, ny) = (-(y2 - y1) / length * sign, (x2 - x1) / length * sign);
            x1 += nx * offset;
            x2 += nx * offset;
            y1 += ny * offset;
            y2 += ny * offset;
        }
        let from_title = from.title.as_str();
        let to_title = to.title.as_str();
        let tooltip = match &edge.label {
            Some(label) => format!("{from_title} → {to_title} ({label})"),
            None => format!("{from_title} → {to_title}"),
        };
        let _ = write!(
            out,
            "<g><title>{}</title><line x1=\"{x1:.0}\" y1=\"{y1:.0}\" x2=\"{x2:.0}\" y2=\"{y2:.0}\" class=\"cb-edge\" stroke=\"#888\" stroke-width=\"1.5\" marker-end=\"url(#{marker})\"/>",
            escape(&tooltip)
        );
        // A label only where the edge has room for it.
        if let Some(label) = edge.label.as_ref().filter(|_| length >= 80.0) {
            let _ = write!(
                out,
                "<text x=\"{:.0}\" y=\"{:.0}\" text-anchor=\"middle\" class=\"cb-muted\" fill=\"#666\" font-size=\"11\">{}</text>",
                f64::midpoint(x1, x2),
                f64::midpoint(y1, y2) - 4.0,
                escape(label)
            );
        }
        out.push_str("</g>");
    }
    for node in canvas
        .nodes
        .iter()
        .filter(|node| node.kind != CanvasNodeKind::Group)
    {
        let class = if node.kind == CanvasNodeKind::Text {
            "cb-text"
        } else {
            "cb-card"
        };
        let stroke = node.color.as_deref().map_or_else(String::new, |color| {
            format!(" style=\"stroke:{color};stroke-width:3\"")
        });
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let chars = ((node.width - 24.0) / 7.0).max(4.0) as usize;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lines = ((node.height - 50.0) / 17.0).max(0.0) as usize;
        let mut body = format!(
            "<rect x=\"{:.0}\" y=\"{:.0}\" width=\"{:.0}\" height=\"{:.0}\" rx=\"8\" class=\"{class}\" fill=\"#fff\" stroke=\"#bbb\"{stroke}/>",
            node.x, node.y, node.width, node.height
        );
        let text_x = node.x + 12.0;
        if node.kind == CanvasNodeKind::File {
            let _ = write!(
                body,
                "<text x=\"{text_x:.0}\" y=\"{:.0}\" class=\"cb-title\" fill=\"#222\">{}</text>",
                node.y + 22.0,
                escape(&clip(&node.title, chars))
            );
            let path = node.path.as_deref().unwrap_or("");
            let _ = write!(
                    body,
                    "<text x=\"{text_x:.0}\" y=\"{:.0}\" class=\"cb-muted\" fill=\"#666\" font-size=\"11\">{}</text>",
                    node.y + 38.0,
                    escape(&clip(path, chars + 2))
                );
            for (index, property) in node.properties.iter().take(lines).enumerate() {
                #[allow(clippy::cast_precision_loss)]
                let y = node.y + 58.0 + 17.0 * index as f64;
                let _ = write!(
                        body,
                        "<text x=\"{text_x:.0}\" y=\"{y:.0}\" font-size=\"12\"><tspan class=\"cb-muted\" fill=\"#666\">{}: </tspan><tspan class=\"cb-body\" fill=\"#222\">{}</tspan></text>",
                        escape(&property.name),
                        escape(&clip(&property.value, chars.saturating_sub(property.name.chars().count() + 2)))
                    );
            }
            let card = format!("<g><title>{}</title>{body}</g>", escape(path));
            match node.path.as_deref().and_then(href) {
                Some(url) => {
                    let _ = write!(out, "<a href=\"{}\">{card}</a>", escape(&url));
                }
                None => out.push_str(&card),
            }
        } else {
            for (index, line) in node.title.lines().take(lines + 2).enumerate() {
                #[allow(clippy::cast_precision_loss)]
                let y = node.y + 24.0 + 17.0 * index as f64;
                let _ = write!(
                        body,
                        "<text x=\"{text_x:.0}\" y=\"{y:.0}\" class=\"cb-body\" fill=\"#222\">{}</text>",
                        escape(&clip(line, chars))
                    );
            }
            let _ = write!(out, "<g>{body}</g>");
        }
    }
    out.push_str("</svg></figure>");
    out
}

/// An edge's ends: the facing sides' midpoints, left and right when the
/// cards are further apart across than down, else top and bottom.
fn edge_ends(from: &CanvasNode, to: &CanvasNode) -> ((f64, f64), (f64, f64)) {
    let center = |node: &CanvasNode| (node.x + node.width / 2.0, node.y + node.height / 2.0);
    let ((fx, fy), (tx, ty)) = (center(from), center(to));
    if (tx - fx).abs() >= (ty - fy).abs() {
        let (from_x, to_x) = if tx >= fx {
            (from.x + from.width, to.x)
        } else {
            (from.x, to.x + to.width)
        };
        ((from_x, fy), (to_x, ty))
    } else {
        let (from_y, to_y) = if ty >= fy {
            (from.y + from.height, to.y)
        } else {
            (from.y, to.y + to.height)
        };
        ((fx, from_y), (tx, to_y))
    }
}

/// A board as text: each frame's cards with their properties, the cards
/// outside frames, text cards, then the edges.
#[must_use]
pub fn render_canvas_text(canvas: &BasesCanvas) -> String {
    let mut out = String::new();
    let titles: HashMap<&str, &str> = canvas
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node.title.as_str()))
        .collect();
    let inside = |frame: &CanvasNode, node: &CanvasNode| {
        let (x, y) = (node.x + node.width / 2.0, node.y + node.height / 2.0);
        frame.x <= x && x <= frame.x + frame.width && frame.y <= y && y <= frame.y + frame.height
    };
    let frames: Vec<&CanvasNode> = canvas
        .nodes
        .iter()
        .filter(|node| node.kind == CanvasNodeKind::Group)
        .collect();
    let cards: Vec<&CanvasNode> = canvas
        .nodes
        .iter()
        .filter(|node| node.kind != CanvasNodeKind::Group)
        .collect();
    let write_card = |out: &mut String, node: &CanvasNode, indent: &str| {
        let line = match node.kind {
            CanvasNodeKind::Text => format!("[text] {}", node.title.lines().next().unwrap_or("")),
            _ => node.title.clone(),
        };
        let properties: Vec<String> = node
            .properties
            .iter()
            .map(|property| format!("{}: {}", property.name, property.value))
            .collect();
        if properties.is_empty() {
            let _ = writeln!(out, "{indent}- {line}");
        } else {
            let _ = writeln!(out, "{indent}- {line} ({})", properties.join(", "));
        }
    };
    let mut placed = HashSet::new();
    for frame in &frames {
        let _ = writeln!(out, "{} ({})", frame.title, frame.count.unwrap_or(0));
        for card in cards.iter().filter(|card| inside(frame, card)) {
            if placed.insert(card.id.as_str()) {
                write_card(&mut out, card, "  ");
            }
        }
    }
    for card in cards
        .iter()
        .filter(|card| !placed.contains(card.id.as_str()))
    {
        write_card(&mut out, card, "");
    }
    if !canvas.edges.is_empty() {
        out.push_str("Links:\n");
        for edge in &canvas.edges {
            let from = titles.get(edge.from.as_str()).copied().unwrap_or("?");
            let to = titles.get(edge.to.as_str()).copied().unwrap_or("?");
            match &edge.label {
                Some(label) => {
                    let _ = writeln!(out, "  {from} → {to} ({label})");
                }
                None => {
                    let _ = writeln!(out, "  {from} → {to}");
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(path: &str, cells: Value, group: Option<Value>) -> BasesRow {
        BasesRow {
            document_path: path.to_string(),
            file_name: path
                .rsplit('/')
                .next()
                .unwrap_or(path)
                .trim_end_matches(".md")
                .to_string(),
            file_ext: "md".to_string(),
            file_mtime: 0,
            properties: json!({}),
            formulas: BTreeMap::new(),
            cells: match cells {
                Value::Object(cells) => cells.into_iter().collect(),
                other => panic!("cells must be an object: {other}"),
            },
            group_value: group,
        }
    }

    fn board(config: &Value, columns: &[String], grouped: bool, rows: &[BasesRow]) -> BasesCanvas {
        let Value::Object(config) = config else {
            panic!("config must be an object")
        };
        let display = |key: &str| key.trim_start_matches("note.").to_string();
        build_canvas(
            &CanvasViewContext {
                view_name: Some("Board"),
                config,
                columns,
                grouped,
                display_name: &display,
            },
            rows,
        )
    }

    #[test]
    fn node_ids_hash_paths_as_the_plugin_does() {
        // The plugin's starter board.
        assert_eq!(
            node_id("file", "Canvas Bases/Demo/Arrange the board.md"),
            "canvas-bases-file-1l8qzm"
        );
        assert_eq!(node_hash(""), "ztntfp");
    }

    #[test]
    fn grouped_columns_get_frames_and_stored_positions_win() {
        let rows = [
            row("a.md", json!({"note.status": "todo"}), Some(json!("todo"))),
            row("b.md", json!({"note.status": "todo"}), Some(json!("todo"))),
            row("c.md", json!({"note.status": null}), Some(json!("doing"))),
        ];
        let columns = ["file.name".to_string(), "note.status".to_string()];
        let c_id = node_id("file", "c.md");
        let config = json!({"canvasBasesNodePositions": {
            c_id.clone(): {"x": 900, "y": 40, "width": 200, "height": 100, "color": "4"}}});
        let canvas = board(&config, &columns, true, &rows);
        let frames: Vec<(&str, f64, f64, f64, f64)> = canvas
            .nodes
            .iter()
            .filter(|node| node.kind == CanvasNodeKind::Group)
            .map(|node| (node.title.as_str(), node.x, node.y, node.width, node.height))
            .collect();
        // Side by side: 320 + 36 wide, 42 + 36 + two 160 cards + 16 high.
        assert_eq!(
            frames,
            [
                ("todo", 0.0, 0.0, 356.0, 414.0),
                ("doing", 404.0, 0.0, 356.0, 238.0)
            ]
        );
        let b = canvas
            .nodes
            .iter()
            .find(|node| node.path.as_deref() == Some("b.md"))
            .unwrap();
        assert_eq!((b.x, b.y), (18.0, 236.0));
        assert_eq!(
            b.properties,
            [CanvasProperty {
                name: "status".into(),
                value: "todo".into()
            }]
        );
        let c = canvas.nodes.iter().find(|node| node.id == c_id).unwrap();
        assert_eq!((c.x, c.y, c.width, c.height), (900.0, 40.0, 200.0, 100.0));
        assert!(c.stored);
        assert_eq!(c.color.as_deref(), Some("#08b94e"));
        assert_eq!(c.properties[0].value, "Empty");

        let text = render_canvas_text(&canvas);
        assert!(text.starts_with("todo (2)\n  - a (status: todo)\n  - b (status: todo)\ndoing (1)\n- c (status: Empty)\n"), "{text}");
    }

    #[test]
    fn ungrouped_layouts_and_extra_cards() {
        let rows: Vec<BasesRow> = (0..5)
            .map(|n| row(&format!("n{n}.md"), json!({}), None))
            .collect();
        let at = |canvas: &BasesCanvas, path: &str| {
            let node = canvas
                .nodes
                .iter()
                .find(|node| node.path.as_deref() == Some(path))
                .unwrap();
            (node.x, node.y)
        };
        let column = board(&json!({}), &[], false, &rows);
        assert_eq!(at(&column, "n4.md"), (0.0, 704.0));
        let grid = board(
            &json!({"canvasBasesLayout": "grid", "canvasBasesNodeWidth": 200}),
            &[],
            false,
            &rows,
        );
        assert_eq!(at(&grid, "n4.md"), (216.0, 176.0));
        let rows_layout = board(&json!({"canvasBasesLayout": "rows"}), &[], false, &rows);
        assert_eq!(at(&rows_layout, "n4.md"), (0.0, 176.0));
        assert!(column
            .nodes
            .iter()
            .all(|node| node.kind == CanvasNodeKind::File));

        let config = json!({"canvasBasesTextCards": [{"id": "t1", "text": "Remember\nthis"}],
            "canvasBasesManualGroups": [{"id": "g", "label": "Later"}]});
        let canvas = board(&config, &[], false, &rows[..1]);
        let text = canvas
            .nodes
            .iter()
            .find(|node| node.kind == CanvasNodeKind::Text)
            .unwrap();
        let group = canvas
            .nodes
            .iter()
            .find(|node| node.kind == CanvasNodeKind::Group)
            .unwrap();
        assert_eq!((group.title.as_str(), group.y), ("Later", 208.0));
        assert_eq!(
            (text.y, text.width, text.height),
            (208.0 + 238.0 + 48.0, 320.0, 160.0)
        );
        assert_eq!(text.id, node_id("text", "t1"));
    }

    #[test]
    fn edges_come_from_links_and_properties() {
        let rows = [
            row(
                "Board/Plan.md",
                json!({"file.links": ["[[Board/Ship]]", "[[Design]]", "[[Ship|the ship]]", "[[Plan]]"],
                "note.blocks": "[[Board/Ship]]"}),
                None,
            ),
            row(
                "Board/Design.md",
                json!({"file.links": ["[[Missing]]"]}),
                None,
            ),
            row("Board/Ship.md", json!({"note.blocks": ["Design"]}), None),
        ];
        let config = json!({"canvasBasesEdgeMode": "all", "canvasBasesEdgeProperties": "blocks"});
        let keys = canvas_value_keys(config.as_object().unwrap(), &[]);
        assert_eq!(keys, ["file.links", "note.blocks"]);
        let canvas = board(&config, &[], false, &rows);
        let text = render_canvas_text(&canvas);
        assert!(text.ends_with("Links:\n  Plan → Ship\n  Plan → Design\n  Plan → Ship (blocks)\n  Ship → Design (blocks)\n"), "{text}");

        let svg = render_canvas_svg(&canvas, &|path| Some(format!("/{path}")));
        assert!(
            svg.starts_with("<figure class=\"bases-canvas\"><svg"),
            "{svg}"
        );
        assert_eq!(svg.matches("<line ").count(), 4, "{svg}");
        assert!(
            svg.contains("<a href=\"/Board/Plan.md\"><g><title>Board/Plan.md</title>"),
            "{svg}"
        );
        assert!(
            svg.contains(">blocks</text>"),
            "a long edge is labelled: {svg}"
        );
        assert!(
            svg.contains("<title>Ship → Design (blocks)</title>"),
            "{svg}"
        );
        assert_eq!(
            svg.matches(">blocks</text>").count(),
            1,
            "a short one is not: {svg}"
        );
        // Stacked in one column, so the edges run bottom to top.
        let none = board(&json!({}), &[], false, &rows);
        assert!(none.edges.is_empty());
    }
}
