//! Asset folders, file names, and content types.

/// The folder new attachments of the note `note_path` go in, reading an
/// attachment-folder setting as `links.attachment_folder` is read: empty,
/// `.` or `/` is the vault root, `./` the note's own folder, `./sub` a
/// folder below it, anything else a vault path.
#[must_use]
pub fn attachment_folder_for(folder: &str, note_path: &str) -> String {
    let folder = folder.trim();
    let note_folder = note_path.rsplit_once('/').map_or("", |(folder, _)| folder);
    let joined = match folder.strip_prefix("./") {
        Some(rest) => join(note_folder, rest.trim_end_matches('/')),
        None if folder.trim_end_matches('/') == "." => String::new(),
        None => folder.trim_matches('/').to_string(),
    };
    joined
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// Joins a vault folder and a name.
#[must_use]
pub fn join(folder: &str, name: &str) -> String {
    let folder = folder.trim_end_matches('/');
    if folder.is_empty() {
        name.to_string()
    } else if name.is_empty() {
        folder.to_string()
    } else {
        format!("{folder}/{name}")
    }
}

/// The values a name or folder template can use.
#[derive(Debug, Clone, Default)]
pub struct NameContext<'a> {
    /// Lowercase hex content hash.
    pub hash: &'a str,
    /// The source's file name without extension (may be empty).
    pub source: &'a str,
    /// The note's file name without extension.
    pub note: &'a str,
}

const TOKENS: [&str; 3] = ["hash", "source", "note"];

/// Checks that a template only uses known tokens and is not empty.
///
/// # Errors
///
/// Describes the first problem.
pub fn validate_name_template(template: &str) -> Result<(), String> {
    if template.trim().is_empty() {
        return Err("the template is empty".to_string());
    }
    if template.contains('/') || template.contains('\\') {
        return Err("a file-name template cannot contain a path separator".to_string());
    }
    for token in template_tokens(template) {
        let (name, length) = token.split_once(':').unwrap_or((token, ""));
        if !TOKENS.contains(&name) {
            return Err(format!("unknown token `{{{token}}}`"));
        }
        if !length.is_empty() && (name != "hash" || length.parse::<usize>().is_err()) {
            return Err(format!(
                "only `{{hash:N}}` takes a length, not `{{{token}}}`"
            ));
        }
    }
    Ok(())
}

fn template_tokens(template: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let Some(end) = rest[start..].find('}') else {
            break;
        };
        tokens.push(&rest[start + 1..start + end]);
        rest = &rest[start + end + 1..];
    }
    tokens
}

/// Expands `{hash}`, `{hash:N}`, `{source}`, and `{note}` in `template`.
#[must_use]
pub fn expand_template(template: &str, context: &NameContext<'_>) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let token = &rest[start + 1..start + end];
        let (name, length) = token.split_once(':').unwrap_or((token, ""));
        match name {
            "hash" => {
                let length = length.parse::<usize>().unwrap_or(context.hash.len());
                out.push_str(&context.hash[..length.min(context.hash.len())]);
            }
            "source" => out.push_str(context.source),
            "note" => out.push_str(context.note),
            _ => out.push_str(&rest[start..=start + end]),
        }
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    out
}

/// A file-name stem safe on every platform: no separators, reserved or
/// control characters, leading dots, or trailing dots and spaces, at most
/// 120 characters. Falls back to `fallback` when nothing is left.
#[must_use]
pub fn sanitize_file_stem(stem: &str, fallback: &str) -> String {
    let cleaned = stem
        .chars()
        .map(|character| match character {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '#' | '^' | '[' | ']' => ' ',
            character if character.is_control() => ' ',
            character => character,
        })
        .collect::<String>();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut cleaned = cleaned
        .trim_start_matches(['.', ' '])
        .trim_end_matches(['.', ' '])
        .to_string();
    if cleaned.chars().count() > 120 {
        cleaned = cleaned.chars().take(120).collect::<String>();
        cleaned = cleaned.trim_end_matches(['.', ' ']).to_string();
    }
    let reserved = {
        let upper = cleaned.to_ascii_uppercase();
        matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || ((upper.starts_with("COM") || upper.starts_with("LPT"))
                && upper.len() == 4
                && upper.as_bytes()[3].is_ascii_digit())
    };
    if cleaned.is_empty() || reserved {
        fallback.to_string()
    } else {
        cleaned
    }
}

/// The file name and extension a URL path ends in, percent-decoded:
/// `("photo", Some("jpg"))` for `https://h/a/photo.jpg?x=1`.
#[must_use]
pub fn source_name_from_url_path(path: &str) -> (String, Option<String>) {
    let last = path.rsplit('/').next().unwrap_or_default();
    let decoded = percent_decode(last);
    match decoded.rsplit_once('.') {
        Some((stem, extension))
            if !stem.is_empty()
                && !extension.is_empty()
                && extension.len() <= 5
                && extension.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            (stem.to_string(), Some(extension.to_ascii_lowercase()))
        }
        _ => (decoded, None),
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = |byte: u8| char::from(byte).to_digit(16);
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                out.push(u8::try_from(high * 16 + low).unwrap_or_default());
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The image type `bytes` start with, by magic number; SVG by its root
/// element. `None` for anything else.
#[must_use]
pub fn sniff_image_type(bytes: &[u8]) -> Option<&'static str> {
    let starts = |prefix: &[u8]| bytes.starts_with(prefix);
    if starts(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if starts(b"\xff\xd8\xff") {
        return Some("image/jpeg");
    }
    if starts(b"GIF87a") || starts(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if starts(b"BM") && bytes.len() >= 14 {
        return Some("image/bmp");
    }
    if starts(b"\x00\x00\x01\x00") {
        return Some("image/x-icon");
    }
    if starts(b"II*\x00") || starts(b"MM\x00*") {
        return Some("image/tiff");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let brand = &bytes[8..12];
        if brand == b"avif" || brand == b"avis" {
            return Some("image/avif");
        }
        if matches!(brand, b"heic" | b"heix" | b"mif1" | b"msf1") {
            return Some("image/heic");
        }
    }
    let head = &bytes[..bytes.len().min(1024)];
    let text = String::from_utf8_lossy(head);
    let text = text.trim_start_matches('\u{feff}').trim_start();
    if (text.starts_with("<svg") || text.starts_with("<?xml") || text.starts_with("<!--"))
        && text.contains("<svg")
    {
        return Some("image/svg+xml");
    }
    None
}

/// The canonical extension for an image type.
#[must_use]
pub fn extension_for_image_type(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
        "image/tiff" => "tiff",
        "image/avif" => "avif",
        "image/heic" => "heic",
        "image/svg+xml" => "svg",
        _ => return None,
    })
}

/// Whether `extension` is a usual spelling for `mime`.
#[must_use]
pub fn extension_matches_type(extension: &str, mime: &str) -> bool {
    let extension = extension.to_ascii_lowercase();
    match mime {
        "image/jpeg" => matches!(extension.as_str(), "jpg" | "jpeg" | "jpe" | "jfif"),
        "image/tiff" => matches!(extension.as_str(), "tif" | "tiff"),
        "image/heic" => matches!(extension.as_str(), "heic" | "heif"),
        _ => extension_for_image_type(mime) == Some(extension.as_str()),
    }
}

/// Whether a path's extension is an image one, for frontmatter wildcards.
#[must_use]
pub fn has_image_extension(path: &str) -> bool {
    let path = path.split(['?', '#']).next().unwrap_or_default();
    path.rsplit_once('.').is_some_and(|(_, extension)| {
        matches!(
            extension.to_ascii_lowercase().as_str(),
            "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "svg"
                | "avif"
                | "bmp"
                | "ico"
                | "tif"
                | "tiff"
                | "heic"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_folders_follow_the_link_setting() {
        assert_eq!(attachment_folder_for(".", "a/b/Note.md"), "");
        assert_eq!(attachment_folder_for("", "a/Note.md"), "");
        assert_eq!(attachment_folder_for("./", "a/b/Note.md"), "a/b");
        assert_eq!(attachment_folder_for("./img", "a/Note.md"), "a/img");
        assert_eq!(attachment_folder_for("./img", "Note.md"), "img");
        assert_eq!(attachment_folder_for("/Assets/", "a/Note.md"), "Assets");
        assert_eq!(
            attachment_folder_for("_resources/Field Notes", "x/Field Notes.md"),
            "_resources/Field Notes"
        );
    }

    #[test]
    fn templates_expand_and_validate() {
        let context = NameContext {
            hash: "0123456789abcdef0123",
            source: "photo",
            note: "Trip",
        };
        assert_eq!(expand_template("{hash:8}", &context), "01234567");
        assert_eq!(expand_template("{note}-{source}", &context), "Trip-photo");
        assert_eq!(expand_template("{hash}", &context), context.hash);
        validate_name_template("{note}-{hash:8}").expect("valid");
        assert!(validate_name_template("{date}").is_err());
        assert!(validate_name_template("{source:4}").is_err());
        assert!(validate_name_template("a/{hash}").is_err());
        assert!(validate_name_template(" ").is_err());
    }

    #[test]
    fn stems_are_sanitized() {
        assert_eq!(sanitize_file_stem("../../etc/passwd", "x"), "etc passwd");
        assert_eq!(sanitize_file_stem("a:b*c?", "x"), "a b c");
        assert_eq!(sanitize_file_stem("...", "fallback"), "fallback");
        assert_eq!(sanitize_file_stem("CON", "fallback"), "fallback");
        assert_eq!(sanitize_file_stem("Ünïcode name", "x"), "Ünïcode name");
    }

    #[test]
    fn url_paths_give_names_and_extensions() {
        assert_eq!(
            source_name_from_url_path("/a/My%20Photo.JPG"),
            ("My Photo".to_string(), Some("jpg".to_string()))
        );
        assert_eq!(
            source_name_from_url_path("/render"),
            ("render".to_string(), None)
        );
        assert_eq!(source_name_from_url_path("/"), (String::new(), None));
        assert_eq!(
            source_name_from_url_path("/bad%zzname.png"),
            ("bad%zzname".to_string(), Some("png".to_string()))
        );
    }

    #[test]
    fn images_are_sniffed_by_content() {
        assert_eq!(
            sniff_image_type(b"\x89PNG\r\n\x1a\nrest"),
            Some("image/png")
        );
        assert_eq!(sniff_image_type(b"\xff\xd8\xff\xe0"), Some("image/jpeg"));
        assert_eq!(sniff_image_type(b"GIF89a.."), Some("image/gif"));
        assert_eq!(
            sniff_image_type(b"RIFF\x00\x00\x00\x00WEBPVP8 "),
            Some("image/webp")
        );
        assert_eq!(
            sniff_image_type(b"<?xml version=\"1.0\"?><svg xmlns=\"x\"/>"),
            Some("image/svg+xml")
        );
        assert_eq!(sniff_image_type(b"<html><body>"), None);
        assert_eq!(sniff_image_type(b""), None);
        assert!(extension_matches_type("JPEG", "image/jpeg"));
        assert!(!extension_matches_type("png", "image/jpeg"));
        assert!(has_image_extension("https://h/a.PNG?x=1"));
        assert!(!has_image_extension("https://h/page"));
    }
}
