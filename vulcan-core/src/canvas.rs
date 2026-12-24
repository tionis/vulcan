//! JSON Canvas 1.0 (`.canvas`, <https://jsoncanvas.org/spec/1.0/>), the
//! format of Obsidian's canvases: parsing into a typed model and checking
//! its structure.
//!
//! Nodes are kept in file order, which is their z-order (the first is
//! drawn at the bottom). Positions and sizes are read as numbers, not only
//! integers: other tools write fractional ones, which the spec's integers
//! round to without loss for rendering.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::fmt;

/// A parsed canvas: its nodes in z-order and the edges between them.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Canvas {
    pub nodes: Vec<CanvasNode>,
    pub edges: Vec<CanvasEdge>,
}

/// A node's place on the canvas, in canvas pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct CanvasRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// A colour: one of the six presets or a hex colour. Serialized as JSON
/// Canvas writes it, a string either way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanvasColor {
    /// `"1"` (red) to `"6"` (purple); the application picks the shade.
    Preset(u8),
    /// `#rgb` or `#rrggbb`, as written.
    Hex(String),
}

impl Serialize for CanvasColor {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Preset(preset) => serializer.collect_str(preset),
            Self::Hex(hex) => serializer.serialize_str(hex),
        }
    }
}

impl CanvasColor {
    fn parse(value: &str) -> Option<Self> {
        if let Ok(preset @ 1..=6) = value.parse::<u8>() {
            if value.len() == 1 {
                return Some(Self::Preset(preset));
            }
        }
        let hex = value.strip_prefix('#')?;
        (matches!(hex.len(), 3 | 6) && hex.chars().all(|c| c.is_ascii_hexdigit()))
            .then(|| Self::Hex(value.to_string()))
    }
}

/// How a group's background image fills it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasBackgroundStyle {
    Cover,
    Ratio,
    Repeat,
}

/// One node, by its `type`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum CanvasNode {
    /// Markdown text.
    Text {
        id: String,
        #[serde(flatten)]
        rect: CanvasRect,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        color: Option<CanvasColor>,
    },
    /// A vault file, optionally one heading or block of it (`subpath`
    /// starts with `#`).
    File {
        id: String,
        #[serde(flatten)]
        rect: CanvasRect,
        file: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        subpath: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        color: Option<CanvasColor>,
    },
    /// An external URL.
    Link {
        id: String,
        #[serde(flatten)]
        rect: CanvasRect,
        url: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        color: Option<CanvasColor>,
    },
    /// A labelled area holding the nodes inside its bounds.
    Group {
        id: String,
        #[serde(flatten)]
        rect: CanvasRect,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// A background image's vault path.
        #[serde(skip_serializing_if = "Option::is_none")]
        background: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        background_style: Option<CanvasBackgroundStyle>,
        #[serde(skip_serializing_if = "Option::is_none")]
        color: Option<CanvasColor>,
    },
}

impl CanvasNode {
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Text { id, .. }
            | Self::File { id, .. }
            | Self::Link { id, .. }
            | Self::Group { id, .. } => id,
        }
    }

    #[must_use]
    pub fn rect(&self) -> CanvasRect {
        match self {
            Self::Text { rect, .. }
            | Self::File { rect, .. }
            | Self::Link { rect, .. }
            | Self::Group { rect, .. } => *rect,
        }
    }

    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Text { .. } => "text",
            Self::File { .. } => "file",
            Self::Link { .. } => "link",
            Self::Group { .. } => "group",
        }
    }
}

/// The side of a node an edge attaches to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasSide {
    Top,
    Right,
    Bottom,
    Left,
}

/// What an edge's end looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasEnd {
    None,
    Arrow,
}

/// An edge between two nodes. Ends default as the spec says: no arrow at
/// `from`, an arrow at `to`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CanvasEdge {
    pub id: String,
    pub from_node: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_side: Option<CanvasSide>,
    pub from_end: CanvasEnd,
    pub to_node: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_side: Option<CanvasSide>,
    pub to_end: CanvasEnd,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<CanvasColor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Why a canvas could not be read: its JSON, or the first structural
/// problem found, with where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanvasError {
    Json(String),
    Invalid { location: String, message: String },
}

impl fmt::Display for CanvasError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(message) => write!(f, "not JSON: {message}"),
            Self::Invalid { location, message } => write!(f, "{location}: {message}"),
        }
    }
}

impl std::error::Error for CanvasError {}

fn invalid(location: impl Into<String>, message: impl Into<String>) -> CanvasError {
    CanvasError::Invalid {
        location: location.into(),
        message: message.into(),
    }
}

/// Parses a canvas and checks it: the node types and each type's required
/// fields, colours, sides and ends, IDs unique across nodes and edges, and
/// every edge joining existing nodes. An empty file or object is an empty
/// canvas, as Obsidian creates one.
///
/// # Errors
///
/// When `content` is not JSON or breaks one of those rules.
pub fn parse_canvas(content: &str) -> Result<Canvas, CanvasError> {
    if content.trim().is_empty() {
        return Ok(Canvas {
            nodes: Vec::new(),
            edges: Vec::new(),
        });
    }
    let root: Value =
        serde_json::from_str(content).map_err(|error| CanvasError::Json(error.to_string()))?;
    let root = root
        .as_object()
        .ok_or_else(|| invalid("canvas", "is not a JSON object"))?;
    let mut ids = HashSet::new();
    let mut nodes = Vec::new();
    for (index, value) in array(root.get("nodes"), "nodes")?.iter().enumerate() {
        let node = parse_node(value, &format!("nodes[{index}]"))?;
        if !ids.insert(node.id().to_string()) {
            return Err(invalid(
                format!("nodes[{index}]"),
                format!("duplicate id `{}`", node.id()),
            ));
        }
        nodes.push(node);
    }
    let node_ids = ids.clone();
    let mut edges = Vec::new();
    for (index, value) in array(root.get("edges"), "edges")?.iter().enumerate() {
        let location = format!("edges[{index}]");
        let edge = parse_edge(value, &location)?;
        if !ids.insert(edge.id.clone()) {
            return Err(invalid(location, format!("duplicate id `{}`", edge.id)));
        }
        for end in [&edge.from_node, &edge.to_node] {
            if !node_ids.contains(end) {
                return Err(invalid(&location, format!("no node `{end}`")));
            }
        }
        edges.push(edge);
    }
    Ok(Canvas { nodes, edges })
}

fn array<'a>(value: Option<&'a Value>, location: &str) -> Result<&'a [Value], CanvasError> {
    match value {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(invalid(location, "is not an array")),
    }
}

fn parse_node(value: &Value, location: &str) -> Result<CanvasNode, CanvasError> {
    let fields = Fields::new(value, location)?;
    let id = fields.required_string("id")?;
    let rect = CanvasRect {
        x: fields.number("x")?,
        y: fields.number("y")?,
        width: fields.number("width")?,
        height: fields.number("height")?,
    };
    let color = fields.color("color")?;
    Ok(match fields.required_string("type")?.as_str() {
        "text" => CanvasNode::Text {
            id,
            rect,
            text: fields.required_string("text")?,
            color,
        },
        "file" => CanvasNode::File {
            id,
            rect,
            file: fields.required_string("file")?,
            subpath: fields.string("subpath")?,
            color,
        },
        "link" => CanvasNode::Link {
            id,
            rect,
            url: fields.required_string("url")?,
            color,
        },
        "group" => CanvasNode::Group {
            id,
            rect,
            label: fields.string("label")?,
            background: fields.string("background")?,
            background_style: fields.enumeration("backgroundStyle")?,
            color,
        },
        other => {
            return Err(invalid(
                format!("{location}.type"),
                format!("unknown node type `{other}`"),
            ))
        }
    })
}

fn parse_edge(value: &Value, location: &str) -> Result<CanvasEdge, CanvasError> {
    let fields = Fields::new(value, location)?;
    Ok(CanvasEdge {
        id: fields.required_string("id")?,
        from_node: fields.required_string("fromNode")?,
        from_side: fields.enumeration("fromSide")?,
        from_end: fields.enumeration("fromEnd")?.unwrap_or(CanvasEnd::None),
        to_node: fields.required_string("toNode")?,
        to_side: fields.enumeration("toSide")?,
        to_end: fields.enumeration("toEnd")?.unwrap_or(CanvasEnd::Arrow),
        color: fields.color("color")?,
        label: fields.string("label")?,
    })
}

/// The version of what the index stores for each canvas (nodes, edges,
/// text chunks, file references); a change re-reads every canvas.
pub const CANVAS_INDEX_VERSION: u32 = 1;

/// Which field of a node names a vault file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CanvasRefField {
    /// A file node's `file`.
    File,
    /// A group's `background` image.
    Background,
}

/// A vault file a node names: a file node's file or a group's background.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CanvasFileRef<'a> {
    pub node_id: &'a str,
    pub field: CanvasRefField,
    pub path: &'a str,
    /// A file node's heading or block, starting with `#`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subpath: Option<&'a str>,
}

impl Canvas {
    /// For each node, the index of the innermost group whose bounds hold
    /// it (the smallest, when groups nest), as Obsidian groups by area.
    #[must_use]
    pub fn group_membership(&self) -> Vec<Option<usize>> {
        let groups = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| matches!(node, CanvasNode::Group { .. }))
            .map(|(index, node)| (index, node.rect()))
            .collect::<Vec<_>>();
        self.nodes
            .iter()
            .enumerate()
            .map(|(index, node)| {
                let rect = node.rect();
                groups
                    .iter()
                    .filter(|(group, bounds)| *group != index && bounds.contains(&rect))
                    .min_by(|(_, left), (_, right)| left.area().total_cmp(&right.area()))
                    .map(|(group, _)| *group)
            })
            .collect()
    }

    /// The vault files the nodes name, in node order.
    #[must_use]
    pub fn file_refs(&self) -> Vec<CanvasFileRef<'_>> {
        self.nodes
            .iter()
            .filter_map(|node| match node {
                CanvasNode::File {
                    id, file, subpath, ..
                } => Some(CanvasFileRef {
                    node_id: id,
                    field: CanvasRefField::File,
                    path: file,
                    subpath: subpath.as_deref(),
                }),
                CanvasNode::Group {
                    id,
                    background: Some(background),
                    ..
                } => Some(CanvasFileRef {
                    node_id: id,
                    field: CanvasRefField::Background,
                    path: background,
                    subpath: None,
                }),
                _ => None,
            })
            .collect()
    }

    /// The labels of the edges that touch a node, in edge order.
    #[must_use]
    pub fn edge_labels_of(&self, node_id: &str) -> Vec<&str> {
        self.edges
            .iter()
            .filter(|edge| edge.from_node == node_id || edge.to_node == node_id)
            .filter_map(|edge| edge.label.as_deref())
            .collect()
    }
}

impl CanvasRect {
    /// Whether `other` lies wholly within this rectangle.
    #[must_use]
    pub fn contains(&self, other: &CanvasRect) -> bool {
        other.x >= self.x
            && other.y >= self.y
            && other.x + other.width <= self.x + self.width
            && other.y + other.height <= self.y + self.height
    }

    #[must_use]
    pub fn area(&self) -> f64 {
        self.width * self.height
    }

    /// Whether the two rectangles share some area (touching edges do not).
    #[must_use]
    pub fn overlaps(&self, other: &CanvasRect) -> bool {
        self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }
}

/// Where a node or edge with `id` is written in `source`: the first
/// occurrence of the ID as a JSON string, 0 when absent. IDs are unique, but
/// an edge names its nodes too, so this is the node only when it comes
/// before its edges, as Obsidian writes canvases.
#[must_use]
pub fn id_offset(source: &str, id: &str) -> usize {
    serde_json::to_string(id)
        .ok()
        .and_then(|quoted| source.find(&quoted))
        .unwrap_or(0)
}

/// `source` with every `file` and `background` value naming `from` (as a
/// vault path, ignoring a leading `./` or `/`) set to `to`, and how many it
/// changed. Only those JSON strings are rewritten, so the file keeps its
/// formatting and everything else byte for byte; a string that only
/// contains such text (say, in a text node) is left alone.
#[must_use]
pub fn rewrite_file_paths(source: &str, from: &str, to: &str) -> (String, usize) {
    let normalize = |path: &str| {
        path.trim_start_matches("./")
            .trim_start_matches('/')
            .to_string()
    };
    let from = normalize(from);
    let mut output = String::with_capacity(source.len());
    let mut changed = 0;
    let mut copied = 0;
    // The key whose value comes next, once its colon has been read.
    let mut key: Option<String> = None;
    let mut after_colon = false;
    let bytes = source.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                let start = index;
                index += 1;
                while index < bytes.len() && bytes[index] != b'"' {
                    index += if bytes[index] == b'\\' { 2 } else { 1 };
                }
                let end = (index + 1).min(bytes.len());
                let token = &source[start..end];
                index = end;
                let next = bytes[index..]
                    .iter()
                    .find(|byte| !byte.is_ascii_whitespace())
                    .copied();
                let text = serde_json::from_str::<String>(token).ok();
                if next == Some(b':') && !after_colon {
                    key = text;
                    continue;
                }
                if after_colon
                    && matches!(key.as_deref(), Some("file" | "background"))
                    && text.is_some_and(|value| normalize(&value) == from)
                {
                    if let Ok(quoted) = serde_json::to_string(to) {
                        output.push_str(&source[copied..start]);
                        output.push_str(&quoted);
                        copied = end;
                        changed += 1;
                    }
                }
                key = None;
                after_colon = false;
            }
            b':' if key.is_some() => {
                after_colon = true;
                index += 1;
            }
            byte if byte.is_ascii_whitespace() => index += 1,
            _ => {
                key = None;
                after_colon = false;
                index += 1;
            }
        }
    }
    output.push_str(&source[copied..]);
    (output, changed)
}

/// One node's or edge's object, read field by field with locations.
struct Fields<'a> {
    object: &'a serde_json::Map<String, Value>,
    location: &'a str,
}

impl<'a> Fields<'a> {
    fn new(value: &'a Value, location: &'a str) -> Result<Self, CanvasError> {
        value
            .as_object()
            .map(|object| Self { object, location })
            .ok_or_else(|| invalid(location, "is not a JSON object"))
    }

    fn at(&self, key: &str) -> String {
        format!("{}.{key}", self.location)
    }

    fn string(&self, key: &str) -> Result<Option<String>, CanvasError> {
        match self.object.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(invalid(self.at(key), "is not a string")),
        }
    }

    fn required_string(&self, key: &str) -> Result<String, CanvasError> {
        self.string(key)?
            .ok_or_else(|| invalid(self.at(key), "is required"))
    }

    fn number(&self, key: &str) -> Result<f64, CanvasError> {
        match self.object.get(key) {
            None | Some(Value::Null) => Err(invalid(self.at(key), "is required")),
            Some(value) => value
                .as_f64()
                .filter(|number| number.is_finite())
                .ok_or_else(|| invalid(self.at(key), "is not a number")),
        }
    }

    fn color(&self, key: &str) -> Result<Option<CanvasColor>, CanvasError> {
        self.string(key)?
            .map(|value| {
                CanvasColor::parse(&value).ok_or_else(|| {
                    invalid(
                        self.at(key),
                        format!("`{value}` is neither a preset `1`-`6` nor a hex colour"),
                    )
                })
            })
            .transpose()
    }

    fn enumeration<T: serde::de::DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<Option<T>, CanvasError> {
        self.string(key)?
            .map(|value| {
                serde_json::from_value(Value::String(value.clone()))
                    .map_err(|_| invalid(self.at(key), format!("`{value}` is not allowed")))
            })
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn error_of(content: &str) -> String {
        parse_canvas(content).expect_err("invalid").to_string()
    }

    #[test]
    fn nodes_belong_to_their_innermost_group_and_name_files() {
        let canvas = parse_canvas(
            &json!({
                "nodes": [
                    {"id": "outer", "type": "group", "x": 0, "y": 0, "width": 1000,
                     "height": 1000, "background": "bg.png"},
                    {"id": "inner", "type": "group", "x": 100, "y": 100, "width": 400,
                     "height": 400, "label": "Inner"},
                    {"id": "deep", "type": "file", "file": "A.md", "subpath": "#H",
                     "x": 150, "y": 150, "width": 100, "height": 100},
                    {"id": "shallow", "type": "text", "text": "t",
                     "x": 600, "y": 600, "width": 100, "height": 100},
                    {"id": "astride", "type": "link", "url": "https://x",
                     "x": 950, "y": 0, "width": 100, "height": 100}
                ],
                "edges": [
                    {"id": "e1", "fromNode": "shallow", "toNode": "deep", "label": "see"},
                    {"id": "e2", "fromNode": "deep", "toNode": "astride"}
                ]
            })
            .to_string(),
        )
        .expect("valid");
        assert_eq!(
            canvas.group_membership(),
            vec![None, Some(0), Some(1), Some(0), None]
        );
        assert_eq!(
            canvas.file_refs(),
            vec![
                CanvasFileRef {
                    node_id: "outer",
                    field: CanvasRefField::Background,
                    path: "bg.png",
                    subpath: None,
                },
                CanvasFileRef {
                    node_id: "deep",
                    field: CanvasRefField::File,
                    path: "A.md",
                    subpath: Some("#H"),
                },
            ]
        );
        assert_eq!(canvas.edge_labels_of("deep"), vec!["see"]);
        assert!(canvas.edge_labels_of("outer").is_empty());
        let rect = |x, y| CanvasRect {
            x,
            y,
            width: 10.0,
            height: 10.0,
        };
        assert!(rect(0.0, 0.0).overlaps(&rect(5.0, 5.0)));
        assert!(!rect(0.0, 0.0).overlaps(&rect(10.0, 0.0)));
    }

    #[test]
    fn ids_are_found_where_they_are_written() {
        let source = r#"{"nodes":[{"id":"a\"b","type":"text"}],"edges":[]}"#;
        assert_eq!(id_offset(source, "a\"b"), 16);
        assert_eq!(id_offset(source, "missing"), 0);
    }

    #[test]
    fn file_paths_are_rewritten_in_place() {
        let source = "{\n\t\"nodes\":[\n\t\t{\"id\":\"a\",\"type\":\"file\",\"file\":\"Notes/A.md\",\"x\":0},\n\t\t{\"id\":\"g\",\"type\":\"group\",\"background\" : \"./Notes/A.md\"},\n\t\t{\"id\":\"t\",\"type\":\"text\",\"text\":\"\\\"file\\\":\\\"Notes/A.md\\\"\"},\n\t\t{\"id\":\"Notes/A.md\",\"type\":\"file\",\"file\":\"Notes/B.md\"}\n\t]\n}";
        let (rewritten, changed) = rewrite_file_paths(source, "Notes/A.md", "Archive/A \"1\".md");
        assert_eq!(changed, 2);
        let expected = source
            .replacen(
                "\"file\":\"Notes/A.md\"",
                "\"file\":\"Archive/A \\\"1\\\".md\"",
                1,
            )
            .replacen("\"./Notes/A.md\"", "\"Archive/A \\\"1\\\".md\"", 1);
        assert_eq!(rewritten, expected);
        let json: Value = serde_json::from_str(&rewritten).expect("still JSON");
        assert_eq!(json["nodes"][0]["file"], "Archive/A \"1\".md");
        assert_eq!(json["nodes"][2]["text"], "\"file\":\"Notes/A.md\"");
        assert_eq!(
            rewrite_file_paths(source, "Missing.md", "X.md"),
            (source.to_string(), 0)
        );
    }

    #[test]
    fn empty_files_and_objects_are_empty_canvases() {
        for content in ["", "  \n", "{}", r#"{"nodes": [], "edges": []}"#] {
            let canvas = parse_canvas(content).expect("empty");
            assert!(canvas.nodes.is_empty() && canvas.edges.is_empty());
        }
    }

    // The spec's examples: a text node, a project board of groups, files
    // and edges, a link and a coloured edge.
    #[test]
    fn parses_every_node_type_and_edges() {
        let canvas = parse_canvas(
            r##"{
              "nodes": [
                {"id": "group1", "type": "group", "x": -50, "y": -50, "width": 700, "height": 400,
                 "label": "Ideas", "color": "4", "background": "bg.png", "backgroundStyle": "cover"},
                {"id": "text1", "type": "text", "x": 0, "y": 0, "width": 300, "height": 150,
                 "text": "# Hello\n\nThis is **Markdown**."},
                {"id": "file1", "type": "file", "x": 350, "y": 0, "width": 250, "height": 200,
                 "file": "Notes/Project.md", "subpath": "#Goals"},
                {"id": "link1", "type": "link", "x": 0, "y": 400, "width": 300, "height": 100.5,
                 "url": "https://obsidian.md", "color": "#FF0000"}
              ],
              "edges": [
                {"id": "edge1", "fromNode": "text1", "fromSide": "right", "toNode": "file1",
                 "toSide": "left", "label": "details"},
                {"id": "edge2", "fromNode": "file1", "toNode": "link1", "fromEnd": "arrow",
                 "toEnd": "none", "color": "2"}
              ]
            }"##,
        )
        .expect("canvas");
        assert_eq!(
            canvas
                .nodes
                .iter()
                .map(CanvasNode::kind)
                .collect::<Vec<_>>(),
            ["group", "text", "file", "link"]
        );
        assert_eq!(
            canvas.nodes[0],
            CanvasNode::Group {
                id: "group1".into(),
                rect: CanvasRect {
                    x: -50.0,
                    y: -50.0,
                    width: 700.0,
                    height: 400.0
                },
                label: Some("Ideas".into()),
                background: Some("bg.png".into()),
                background_style: Some(CanvasBackgroundStyle::Cover),
                color: Some(CanvasColor::Preset(4)),
            }
        );
        assert!(matches!(
            &canvas.nodes[2],
            CanvasNode::File { file, subpath: Some(subpath), .. }
                if file == "Notes/Project.md" && subpath == "#Goals"
        ));
        assert_eq!(canvas.nodes[3].rect().height, 100.5);
        let first = &canvas.edges[0];
        assert_eq!(
            (first.from_side, first.from_end, first.to_side, first.to_end),
            (
                Some(CanvasSide::Right),
                CanvasEnd::None,
                Some(CanvasSide::Left),
                CanvasEnd::Arrow
            )
        );
        assert_eq!(first.label.as_deref(), Some("details"));
        let second = &canvas.edges[1];
        assert_eq!(
            (second.from_end, second.to_end),
            (CanvasEnd::Arrow, CanvasEnd::None)
        );
        assert_eq!(second.color, Some(CanvasColor::Preset(2)));
    }

    #[test]
    fn serializes_for_the_app_with_the_type_and_flat_geometry() {
        let canvas = parse_canvas(
            r##"{"nodes": [{"id": "a", "type": "text", "x": 1, "y": 2, "width": 3, "height": 4,
                "text": "hi", "color": "#abc"}]}"##,
        )
        .expect("canvas");
        assert_eq!(
            serde_json::to_value(&canvas.nodes[0]).expect("json"),
            json!({"type": "text", "id": "a", "x": 1.0, "y": 2.0, "width": 3.0, "height": 4.0,
                   "text": "hi", "color": "#abc"})
        );
        assert_eq!(
            serde_json::to_value(CanvasColor::Preset(3)).expect("json"),
            json!("3")
        );
    }

    #[test]
    fn rejects_structural_problems_with_their_location() {
        let node = |extra: &str| {
            format!(
                r#"{{"nodes": [{{"id": "a", "x": 0, "y": 0, "width": 1, "height": 1, {extra}}}]}}"#
            )
        };
        assert!(error_of("[1]").contains("not a JSON object"));
        assert!(error_of("{").starts_with("not JSON"));
        assert_eq!(
            error_of(&node(r#""type": "shape""#)),
            "nodes[0].type: unknown node type `shape`"
        );
        assert_eq!(
            error_of(&node(r#""type": "text""#)),
            "nodes[0].text: is required"
        );
        assert_eq!(
            error_of(&node(r#""type": "file""#)),
            "nodes[0].file: is required"
        );
        assert_eq!(
            error_of(&node(r#""type": "link""#)),
            "nodes[0].url: is required"
        );
        assert!(
            error_of(&node(r#""type": "text", "text": "", "color": "7""#))
                .starts_with("nodes[0].color: `7` is neither")
        );
        assert!(error_of(&node(r##""type": "group", "color": "#12345""##)).contains("hex colour"));
        assert_eq!(
            error_of(
                r#"{"nodes": [{"id": "a", "type": "group", "x": "0", "y": 0, "width": 1, "height": 1}]}"#
            ),
            "nodes[0].x: is not a number"
        );
        assert_eq!(
            error_of(
                r#"{"nodes": [{"id": "a", "type": "group", "y": 0, "width": 1, "height": 1}]}"#
            ),
            "nodes[0].x: is required"
        );
        assert_eq!(
            error_of(&node(r#""type": "group", "backgroundStyle": "tile""#)),
            "nodes[0].backgroundStyle: `tile` is not allowed"
        );
    }

    #[test]
    fn rejects_duplicate_ids_and_dangling_or_malformed_edges() {
        let group = |id: &str| {
            format!(r#"{{"id": "{id}", "type": "group", "x": 0, "y": 0, "width": 1, "height": 1}}"#)
        };
        let (a, b) = (group("a"), group("b"));
        assert_eq!(
            error_of(&format!(r#"{{"nodes": [{a}, {a}]}}"#)),
            "nodes[1]: duplicate id `a`"
        );
        assert_eq!(
            error_of(&format!(
                r#"{{"nodes": [{a}, {b}], "edges": [{{"id": "a", "fromNode": "a", "toNode": "b"}}]}}"#
            )),
            "edges[0]: duplicate id `a`"
        );
        assert_eq!(
            error_of(&format!(
                r#"{{"nodes": [{a}], "edges": [{{"id": "e", "fromNode": "a", "toNode": "z"}}]}}"#
            )),
            "edges[0]: no node `z`"
        );
        assert_eq!(
            error_of(&format!(
                r#"{{"nodes": [{a}, {b}], "edges": [{{"id": "e", "fromNode": "a", "toNode": "b", "toSide": "middle"}}]}}"#
            )),
            "edges[0].toSide: `middle` is not allowed"
        );
        assert_eq!(
            error_of(&format!(
                r#"{{"nodes": [{a}, {b}], "edges": [{{"id": "e", "fromNode": "a", "toNode": "b", "fromEnd": "dot"}}]}}"#
            )),
            "edges[0].fromEnd: `dot` is not allowed"
        );
        assert_eq!(error_of(r#"{"nodes": {}}"#), "nodes: is not an array");
    }
}
