//! Excalidraw drawings: plain `.excalidraw` JSON scenes and the Obsidian
//! Excalidraw plugin's `.excalidraw.md` notes, whose `## Drawing` section
//! holds the scene as a ` ```json ` block or LZ-String compressed in a
//! ` ```compressed-json ` block.
//!
//! Only what indexing needs is read: each live element's type, place,
//! text, link, image file, and frame and arrow bindings. Deleted elements
//! (the plugin keeps them in the scene for undo) are dropped. In a
//! `.excalidraw.md` note, images name their vault files in the
//! `## Embedded Files` section (`<file id>: [[path]]`), read by
//! [`embedded_files`].

use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::fmt;
use std::sync::LazyLock;

/// Version of what a drawing's index rows hold; bumping it re-reads every
/// drawing.
pub const EXCALIDRAW_INDEX_VERSION: u32 = 1;

/// How a drawing was stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DrawingFormat {
    /// A `.excalidraw` file: the scene as JSON.
    Excalidraw,
    /// A Markdown note with the scene in a ` ```json ` block.
    Json,
    /// A Markdown note with the scene in a ` ```compressed-json ` block.
    CompressedJson,
}

impl DrawingFormat {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Excalidraw => "excalidraw",
            Self::Json => "json",
            Self::CompressedJson => "compressed-json",
        }
    }
}

/// A parsed drawing: its live elements in scene order (bottom first).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Drawing {
    pub format: DrawingFormat,
    pub elements: Vec<DrawingElement>,
}

/// One element of a drawing.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DrawingElement {
    pub id: String,
    /// `rectangle`, `ellipse`, `diamond`, `arrow`, `line`, `freedraw`,
    /// `text`, `image`, `frame`, `embeddable`, … as written.
    pub element_type: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// A text element's text (unwrapped), or a frame's name.
    pub text: Option<String>,
    /// The shape a text element labels.
    pub container_id: Option<String>,
    /// The element's link: a `[[wikilink]]`, a URL, or other text.
    pub link: Option<String>,
    /// The file an image element shows, by the scene's file id.
    pub file_id: Option<String>,
    pub frame_id: Option<String>,
    /// The elements an arrow starts and ends at.
    pub start_id: Option<String>,
    pub end_id: Option<String>,
}

/// Why a drawing could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExcalidrawError {
    /// A `.excalidraw.md` note without a `## Drawing` code block.
    NoDrawing,
    /// The ` ```compressed-json ` block is not LZ-String base64.
    Decompress,
    Json(String),
    /// The scene's structure is wrong, `at` naming where.
    Invalid {
        at: String,
        message: String,
    },
}

impl fmt::Display for ExcalidrawError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDrawing => write!(f, "no `## Drawing` json or compressed-json block"),
            Self::Decompress => write!(f, "the compressed-json block does not decompress"),
            Self::Json(message) => write!(f, "invalid JSON: {message}"),
            Self::Invalid { at, message } => write!(f, "{at}: {message}"),
        }
    }
}

impl std::error::Error for ExcalidrawError {}

/// Whether a Markdown note is an Excalidraw drawing: its name ends in
/// `.excalidraw.md`, or its frontmatter has the plugin's
/// `excalidraw-plugin` key, as the plugin itself decides.
#[must_use]
pub fn is_drawing_note(path: &str, frontmatter: Option<&yaml_serde::Value>) -> bool {
    path.to_ascii_lowercase().ends_with(".excalidraw.md")
        || frontmatter.is_some_and(|frontmatter| frontmatter.get("excalidraw-plugin").is_some())
}

/// Parses a `.excalidraw` file.
///
/// # Errors
///
/// When the content is not an Excalidraw scene.
pub fn parse_excalidraw(content: &str) -> Result<Drawing, ExcalidrawError> {
    parse_scene(content, DrawingFormat::Excalidraw)
}

static DRAWING_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\n##? Drawing\n[^`]*```(json|compressed-json)\n((?s:.*?))```(?:\n|$)")
        .expect("drawing block pattern should compile")
});

/// Parses the drawing in a `.excalidraw.md` note: the first `# Drawing` or
/// `## Drawing` heading's ` ```json ` or ` ```compressed-json ` block.
///
/// # Errors
///
/// When there is no such block or it holds no Excalidraw scene.
pub fn parse_excalidraw_markdown(source: &str) -> Result<Drawing, ExcalidrawError> {
    let (scene, format) = markdown_scene(source)?;
    parse_scene(&scene, format)
}

/// The scene a `.excalidraw.md` note's `## Drawing` block holds, as JSON
/// text, decompressed when it was compressed.
fn markdown_scene(source: &str) -> Result<(String, DrawingFormat), ExcalidrawError> {
    let normalized;
    let source = if source.contains('\r') {
        normalized = source.replace("\r\n", "\n");
        normalized.as_str()
    } else {
        source
    };
    let captures = DRAWING_BLOCK
        .captures(source)
        .ok_or(ExcalidrawError::NoDrawing)?;
    let body = &captures[2];
    if &captures[1] == "json" {
        Ok((body.to_string(), DrawingFormat::Json))
    } else {
        let scene =
            crate::lz_string::decompress_from_base64(body).ok_or(ExcalidrawError::Decompress)?;
        Ok((scene, DrawingFormat::CompressedJson))
    }
}

/// A drawing with what drawing it again takes: the live elements as
/// written (styles, points, wrapped text, …), the image data the scene
/// carries, and its background colour.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub drawing: Drawing,
    /// The live elements as written, in the order of `drawing.elements`.
    pub elements: Vec<serde_json::Map<String, Value>>,
    /// The scene's `files`: image data by file id, as written.
    pub files: serde_json::Map<String, Value>,
    /// `appState.viewBackgroundColor`.
    pub background: Option<String>,
}

/// Reads the drawing at `path` (a `.md` note or a `.excalidraw` file) for
/// drawing it, not only indexing it.
///
/// # Errors
///
/// As [`parse_excalidraw`] and [`parse_excalidraw_markdown`].
pub fn read_scene(path: &str, source: &str) -> Result<Scene, ExcalidrawError> {
    let (content, format) = if path.to_ascii_lowercase().ends_with(".md") {
        markdown_scene(source)?
    } else {
        (source.to_string(), DrawingFormat::Excalidraw)
    };
    let scene = scene_object(&content)?;
    let drawing = drawing_of(&scene, format)?;
    let elements = match scene.get("elements") {
        Some(Value::Array(elements)) => elements
            .iter()
            .filter(|element| live(element))
            .filter_map(|element| element.as_object().cloned())
            .collect(),
        _ => Vec::new(),
    };
    let files = match scene.get("files") {
        Some(Value::Object(files)) => files.clone(),
        _ => serde_json::Map::new(),
    };
    let background = scene
        .get("appState")
        .and_then(|state| state.get("viewBackgroundColor"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(Scene {
        drawing,
        elements,
        files,
        background,
    })
}

/// An image's vault file, as the `## Embedded Files` section names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddedFile {
    pub file_id: String,
    /// The link as written, `[[path]]` or `![[path]]`.
    pub link: String,
    /// Where `link` starts in the note.
    pub byte_offset: usize,
}

static EMBEDDED_FILE_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^([\w\d]+):\s*(!?\[\[[^\]\n]*\]\])").expect("embedded file pattern")
});

static SECTION_END: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^(?:#{1,2} |%%)").expect("section end pattern should compile")
});

/// The vault files a `.excalidraw.md` note's images show: the
/// `<file id>: [[path]]` lines of its `## Embedded Files` section (or an
/// older note's `# Embedded files`). Hyperlinks and LaTeX equations, also
/// listed there, are not vault files.
#[must_use]
pub fn embedded_files(source: &str) -> Vec<EmbeddedFile> {
    let start = ["## Embedded Files\n", "# Embedded files\n"]
        .iter()
        .find_map(|heading| {
            source
                .match_indices(heading)
                .find(|(index, _)| *index == 0 || source.as_bytes()[index - 1] == b'\n')
                .map(|(index, _)| index + heading.len())
        });
    let Some(start) = start else {
        return Vec::new();
    };
    let section = &source[start..];
    let section = SECTION_END
        .find(section)
        .map_or(section, |end| &section[..end.start()]);
    EMBEDDED_FILE_LINE
        .captures_iter(section)
        .map(|captures| {
            let link = captures.get(2).expect("group 2 always matches");
            EmbeddedFile {
                file_id: captures[1].to_string(),
                link: link.as_str().to_string(),
                byte_offset: start + link.start(),
            }
        })
        .collect()
}

static TEXT_ELEMENTS_HEADING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^##? Text Elements[ \t]*\r?$").expect("text elements pattern should compile")
});

/// Whether a `.excalidraw.md` note shows its `## Text Elements` section,
/// which the plugin can also write inside a `%%` comment. A shown section
/// is searched as the note's text; otherwise the drawing's text is.
#[must_use]
pub(crate) fn text_elements_visible(source: &str) -> bool {
    TEXT_ELEMENTS_HEADING.is_match(&crate::parser::strip_comments(source))
}

/// Where a drawing's scene starts in its file: the `## Drawing` heading
/// of a note (0 for a `.excalidraw` file or a note without one).
#[must_use]
pub(crate) fn scene_offset(source: &str) -> usize {
    DRAWING_BLOCK
        .find(source)
        .map_or(0, |found| found.start() + 1)
}

/// The vault links a drawing makes: each image's embedded file and each
/// element's `[[wikilink]]` or Markdown link (URLs aside), in scene order,
/// skipping targets `known` already holds (in a note, the links its
/// visible sections make). Element links sit at `scene_offset`, or at
/// their element's id in a `.excalidraw` file's `source`.
#[must_use]
pub(crate) fn drawing_links(
    drawing: &Drawing,
    embedded: &[EmbeddedFile],
    source: &str,
    config: &crate::VaultConfig,
    known: &[crate::RawLink],
) -> Vec<crate::RawLink> {
    let anchor = scene_offset(source);
    let key = |link: &crate::RawLink| {
        (
            link.target_path_candidate.clone(),
            link.target_heading.clone(),
            link.target_block.clone(),
        )
    };
    let mut seen = known
        .iter()
        .map(key)
        .collect::<std::collections::HashSet<_>>();
    let mut links = Vec::new();
    for element in &drawing.elements {
        let file = element.file_id.as_ref().and_then(|id| {
            embedded
                .iter()
                .find(|file| &file.file_id == id)
                .map(|file| (file.link.as_str(), file.byte_offset))
        });
        let link = element.link.as_deref().map(|link| {
            let offset = if drawing.format == DrawingFormat::Excalidraw {
                crate::canvas::id_offset(source, &element.id)
            } else {
                anchor
            };
            (link, offset)
        });
        for (text, offset) in file.into_iter().chain(link) {
            for found in crate::parser::parse_document_fragment(text, config, offset).links {
                if found.link_kind != crate::LinkKind::External && seen.insert(key(&found)) {
                    links.push(found);
                }
            }
        }
    }
    links
}

/// A search chunk per text element and frame name, under the drawing's
/// file name and the element's frame name, numbered from `first_index`.
#[must_use]
pub(crate) fn drawing_chunks(
    drawing: &Drawing,
    document_path: &str,
    source: &str,
    first_index: usize,
) -> Vec<crate::ChunkText> {
    let name = document_path
        .rsplit_once('/')
        .map_or(document_path, |(_, name)| name);
    let anchor = scene_offset(source);
    drawing
        .elements
        .iter()
        .filter_map(|element| {
            let text = element.text.as_ref()?.trim();
            (!text.is_empty()).then_some((element, text))
        })
        .enumerate()
        .map(|(index, (element, text))| {
            let mut heading_path = vec![name.to_string()];
            let frame = element.frame_id.as_ref().and_then(|frame| {
                drawing
                    .elements
                    .iter()
                    .find(|candidate| &candidate.id == frame)
                    .and_then(|frame| frame.text.clone())
            });
            heading_path.extend(frame);
            let start = if drawing.format == DrawingFormat::Excalidraw {
                crate::canvas::id_offset(source, &element.id)
            } else {
                anchor
            };
            crate::ChunkText::new(
                text.to_string(),
                first_index + index,
                heading_path,
                start,
                start,
                "excalidraw_text".to_string(),
                EXCALIDRAW_INDEX_VERSION,
            )
        })
        .collect()
}

fn parse_scene(content: &str, format: DrawingFormat) -> Result<Drawing, ExcalidrawError> {
    drawing_of(&scene_object(content)?, format)
}

fn scene_object(content: &str) -> Result<serde_json::Map<String, Value>, ExcalidrawError> {
    // The plugin cuts what follows the scene's last brace, left behind
    // when sync merged two versions of a file.
    let content = content.rfind('}').map_or(content, |end| &content[..=end]);
    let value: Value =
        serde_json::from_str(content).map_err(|error| ExcalidrawError::Json(error.to_string()))?;
    let Value::Object(scene) = value else {
        return Err(invalid("scene", "not a JSON object"));
    };
    Ok(scene)
}

/// Whether an element is live: the plugin keeps deleted ones for undo.
fn live(element: &Value) -> bool {
    element.get("isDeleted") != Some(&Value::Bool(true))
}

fn drawing_of(
    scene: &serde_json::Map<String, Value>,
    format: DrawingFormat,
) -> Result<Drawing, ExcalidrawError> {
    if let Some(kind) = scene.get("type") {
        if kind.as_str() != Some("excalidraw") {
            return Err(invalid("type", "not \"excalidraw\""));
        }
    }
    let elements = match scene.get("elements") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(elements)) => elements
            .iter()
            .enumerate()
            .filter(|(_, element)| live(element))
            .map(|(index, element)| parse_element(index, element))
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(invalid("elements", "not an array")),
    };
    Ok(Drawing { format, elements })
}

fn parse_element(index: usize, element: &Value) -> Result<DrawingElement, ExcalidrawError> {
    let at = format!("elements[{index}]");
    let Value::Object(map) = element else {
        return Err(invalid(&at, "not an object"));
    };
    let string = |key: &str| map.get(key).and_then(Value::as_str).map(str::to_string);
    let number = |key: &str| map.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let binding = |key: &str| {
        map.get(key)
            .and_then(|binding| binding.get("elementId"))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let id = string("id").ok_or_else(|| invalid(&at, "no string `id`"))?;
    let element_type = string("type").ok_or_else(|| invalid(&at, "no string `type`"))?;
    let text = match element_type.as_str() {
        "text" => string("originalText").or_else(|| string("text")),
        "frame" | "magicframe" => string("name"),
        _ => None,
    };
    Ok(DrawingElement {
        id,
        x: number("x"),
        y: number("y"),
        width: number("width"),
        height: number("height"),
        text,
        container_id: string("containerId"),
        link: string("link").filter(|link| !link.trim().is_empty()),
        file_id: string("fileId"),
        frame_id: string("frameId"),
        start_id: binding("startBinding"),
        end_id: binding("endBinding"),
        element_type,
    })
}

fn invalid(at: &str, message: &str) -> ExcalidrawError {
    ExcalidrawError::Invalid {
        at: at.to_string(),
        message: message.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yaml(source: &str) -> yaml_serde::Value {
        yaml_serde::from_str(source).unwrap()
    }

    const SCENE: &str = r##"{
        "type": "excalidraw",
        "version": 2,
        "source": "https://excalidraw.com",
        "elements": [
            {"id": "box", "type": "rectangle", "x": 10, "y": 20.5, "width": 100, "height": 60,
             "link": "[[Projects/Alpha]]", "frameId": "f"},
            {"id": "label", "type": "text", "x": 15, "y": 25, "width": 80, "height": 20,
             "text": "Quokka\nhabitats", "originalText": "Quokka habitats", "containerId": "box"},
            {"id": "gone", "type": "text", "text": "deleted words", "isDeleted": true},
            {"id": "pic", "type": "image", "x": 0, "y": 0, "width": 5, "height": 5,
             "fileId": "abc123", "link": ""},
            {"id": "a", "type": "arrow", "startBinding": {"elementId": "box", "focus": 0},
             "endBinding": {"elementId": "pic"}},
            {"id": "f", "type": "frame", "name": "Overview"}
        ],
        "appState": {"viewBackgroundColor": "#ffffff"},
        "files": {}
    }"##;

    #[test]
    fn parses_live_elements_with_text_links_files_and_bindings() {
        let drawing = parse_excalidraw(SCENE).unwrap();
        assert_eq!(drawing.format, DrawingFormat::Excalidraw);
        let ids = drawing
            .elements
            .iter()
            .map(|element| (element.id.as_str(), element.element_type.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            vec![
                ("box", "rectangle"),
                ("label", "text"),
                ("pic", "image"),
                ("a", "arrow"),
                ("f", "frame"),
            ]
        );
        let [box_, label, pic, arrow, frame] = &drawing.elements[..] else {
            panic!("five elements");
        };
        assert_eq!((box_.y, box_.width), (20.5, 100.0));
        assert_eq!(box_.link.as_deref(), Some("[[Projects/Alpha]]"));
        assert_eq!(box_.frame_id.as_deref(), Some("f"));
        assert_eq!(label.text.as_deref(), Some("Quokka habitats"));
        assert_eq!(label.container_id.as_deref(), Some("box"));
        assert_eq!(pic.file_id.as_deref(), Some("abc123"));
        assert_eq!(pic.link, None);
        assert_eq!(
            (arrow.start_id.as_deref(), arrow.end_id.as_deref()),
            (Some("box"), Some("pic"))
        );
        assert_eq!(arrow.x, 0.0);
        assert_eq!(frame.text.as_deref(), Some("Overview"));
    }

    #[test]
    fn scenes_keep_live_elements_as_written_with_files_and_background() {
        let scene = read_scene("Map.excalidraw", SCENE).unwrap();
        assert_eq!(scene.drawing.elements.len(), 5);
        assert_eq!(scene.elements.len(), 5);
        assert_eq!(scene.elements[1]["text"], "Quokka\nhabitats");
        assert!(scene.elements.iter().all(|element| element["id"] != "gone"));
        assert_eq!(scene.background.as_deref(), Some("#ffffff"));
        assert!(scene.files.is_empty());

        let note = note(&format!("```json\n{SCENE}\n```"));
        let scene = read_scene("Map.excalidraw.md", &note).unwrap();
        assert_eq!(scene.drawing.format, DrawingFormat::Json);
        assert_eq!(scene.elements[0]["id"], "box");
        assert_eq!(
            read_scene("Map.excalidraw.md", "# Not a drawing\n"),
            Err(ExcalidrawError::NoDrawing)
        );
    }

    #[test]
    fn rejects_what_is_not_a_scene() {
        assert!(matches!(
            parse_excalidraw("not json"),
            Err(ExcalidrawError::Json(_))
        ));
        assert_eq!(
            parse_excalidraw(r#"{"type":"canvas","elements":[]}"#)
                .unwrap_err()
                .to_string(),
            "type: not \"excalidraw\""
        );
        assert_eq!(
            parse_excalidraw(r#"{"elements":{}}"#)
                .unwrap_err()
                .to_string(),
            "elements: not an array"
        );
        assert_eq!(
            parse_excalidraw(r#"{"elements":[{"type":"text"}]}"#)
                .unwrap_err()
                .to_string(),
            "elements[0]: no string `id`"
        );
        // An empty scene, and one without elements, are empty drawings.
        assert!(parse_excalidraw(r#"{"type":"excalidraw"}"#)
            .unwrap()
            .elements
            .is_empty());
    }

    fn note(block: &str) -> String {
        format!(
            "---\nexcalidraw-plugin: parsed\n---\n# Excalidraw Data\n\n## Text Elements\n\
             Quokka habitats ^label\n\n## Embedded Files\nabc123: [[Assets/backdrop.png]]\n\n\
             %%\n## Drawing\n{block}\n%%"
        )
    }

    #[test]
    fn reads_json_and_compressed_drawing_blocks() {
        let drawing = parse_excalidraw_markdown(&note(&format!("```json\n{SCENE}\n```"))).unwrap();
        assert_eq!(drawing.format, DrawingFormat::Json);
        assert_eq!(drawing.elements.len(), 5);

        // Written by lz-string's `compressToBase64` and broken into lines
        // as the plugin does.
        let compressed = "```compressed-json\n\
            N4IgLgngDgpiBcIYA8DGBDANgSwCYCd0B3EAGiUx\n\n\
            gFsYA7MAZwQG1Q8Fwzxo5EwUwXZAgCM5CAgBM5In\n\n\
            jAALBAGZy8mNgDm8wfAAs5fsh0gihKLFwAdWkQD2\n\n\
            +XE3L3N2WlgAqAjqltUo+DAMDDC4AAQAjgCutgDW\n\n\
            sehhdg5MAL4AuqlAA===\n```";
        let drawing = parse_excalidraw_markdown(&note(compressed)).unwrap();
        assert_eq!(drawing.format, DrawingFormat::CompressedJson);
        assert_eq!(drawing.elements.len(), 1);
        assert_eq!(
            drawing.elements[0].text.as_deref(),
            Some("compressed quokka words")
        );
        assert_eq!(drawing.elements[0].height, 4.0);
    }

    #[test]
    fn reports_notes_without_a_readable_drawing() {
        assert_eq!(
            parse_excalidraw_markdown("# Just a note\n"),
            Err(ExcalidrawError::NoDrawing)
        );
        assert_eq!(
            parse_excalidraw_markdown(&note("```compressed-json\n***\n```")),
            Err(ExcalidrawError::Decompress)
        );
        assert!(matches!(
            parse_excalidraw_markdown(&note("```json\n[1, 2]\n```")),
            Err(ExcalidrawError::Json(_) | ExcalidrawError::Invalid { .. })
        ));
    }

    #[test]
    fn embedded_files_come_from_their_section_only() {
        let source = note("```json\n{\"elements\":[]}\n```");
        let files = embedded_files(&source);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].file_id, "abc123");
        assert_eq!(files[0].link, "[[Assets/backdrop.png]]");
        assert_eq!(
            &source[files[0].byte_offset..files[0].byte_offset + files[0].link.len()],
            "[[Assets/backdrop.png]]"
        );
        let mixed = "## Embedded Files\neq1: $$x^2$$\n\nweb: https://example.com/a.png\n\n\
                     old: ![[Old.svg]]\n## Element Links\nzz: [[Not A File]]\n";
        let files = embedded_files(mixed);
        assert_eq!(
            files
                .iter()
                .map(|file| (file.file_id.as_str(), file.link.as_str()))
                .collect::<Vec<_>>(),
            vec![("old", "![[Old.svg]]")]
        );
        assert!(embedded_files("no section [[x]]").is_empty());
    }

    #[test]
    fn drawing_notes_are_known_by_name_or_frontmatter() {
        assert!(is_drawing_note("Drawings/Map.excalidraw.md", None));
        assert!(is_drawing_note("Drawings/Map.Excalidraw.md", None));
        assert!(is_drawing_note(
            "Map.md",
            Some(&yaml("excalidraw-plugin: parsed"))
        ));
        assert!(!is_drawing_note("Map.md", Some(&yaml("tags: [x]"))));
        assert!(!is_drawing_note("Map.md", None));
    }
}
