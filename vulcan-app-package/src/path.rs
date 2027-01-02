//! Canonical package path grammar (SPEC §3.3):
//! `[A-Za-z0-9._@+-]+(/[A-Za-z0-9._@+-]+)*`, at most 240 bytes and 16
//! components, with no `.` or `..` component, no component ending in `.`,
//! and no Windows device name (`CON`, `aux.js`, `COM1`, …) as a component
//! or component stem.

use super::error::{AppPackageError, AppPackageErrorCode};
use super::limits::{MAX_PATH_BYTES, MAX_PATH_COMPONENTS};

/// Reserved directory for detached signature records.
pub const SIGNATURE_DIRECTORY: &str = "META-INF/signatures/";
/// The manifest's fixed archive path.
pub const MANIFEST_PATH: &str = "manifest.json";

fn is_path_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'@' | b'+' | b'-')
}

/// Check that `path` is a canonical package path.
///
/// The grammar already excludes absolute paths, backslashes, NUL and control
/// bytes, drive prefixes (`:`), and empty components; `.` and `..` are
/// rejected separately because they match the character class.
///
/// # Errors
///
/// Returns an [`AppPackageErrorCode::InvalidPath`] error describing the first violation.
pub fn validate_package_path(path: &[u8]) -> Result<(), AppPackageError> {
    let display = || String::from_utf8_lossy(path).into_owned();
    let invalid = |message: &str| {
        AppPackageError::new(AppPackageErrorCode::InvalidPath, message.to_owned()).at(display())
    };
    if path.is_empty() {
        return Err(invalid("path is empty"));
    }
    if path.len() > MAX_PATH_BYTES {
        return Err(invalid("path exceeds 240 bytes"));
    }
    let mut components = 0_usize;
    for component in path.split(|byte| *byte == b'/') {
        components += 1;
        if component.is_empty() {
            return Err(invalid(
                "path has an empty component or a leading or trailing slash",
            ));
        }
        if component == b"." || component == b".." {
            return Err(invalid("path has a `.` or `..` component"));
        }
        if component.ends_with(b".") {
            return Err(invalid("path has a component ending in `.`"));
        }
        if is_windows_device_name(component) {
            return Err(invalid("path has a Windows device name as a component"));
        }
        if let Some(byte) = component.iter().find(|byte| !is_path_byte(**byte)) {
            return Err(invalid(&format!(
                "path contains byte 0x{byte:02x} outside [A-Za-z0-9._@+-]"
            )));
        }
    }
    if components > MAX_PATH_COMPONENTS {
        return Err(invalid("path has more than 16 components"));
    }
    Ok(())
}

/// Whether a component, or its stem before the first `.`, is a Windows
/// device name, compared ASCII case-insensitively.
fn is_windows_device_name(component: &[u8]) -> bool {
    let stem = component
        .split(|byte| *byte == b'.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    match stem.as_slice() {
        b"CON" | b"PRN" | b"AUX" | b"NUL" => true,
        [b'C', b'O', b'M', digit] | [b'L', b'P', b'T', digit] => digit.is_ascii_digit(),
        _ => false,
    }
}

/// The first path that is also a directory of another path (such as
/// `assets` beside `assets/index.html`), compared under ASCII case folding.
#[must_use]
pub fn find_file_directory_collision<'a>(
    paths: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let paths: Vec<&str> = paths.into_iter().collect();
    let folded: std::collections::BTreeSet<String> =
        paths.iter().map(|path| case_fold_key(path)).collect();
    paths.into_iter().find(|path| {
        let key = case_fold_key(path);
        key.match_indices('/')
            .any(|(index, _)| folded.contains(&key[..index]))
    })
}

/// The key two paths collide under: ASCII case folding.
#[must_use]
pub fn case_fold_key(path: &str) -> String {
    path.to_ascii_lowercase()
}

/// Whether `path` lies in the reserved signature directory.
#[must_use]
pub fn is_signature_path(path: &str) -> bool {
    path.starts_with(SIGNATURE_DIRECTORY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_canonical_paths() {
        for path in [
            "manifest.json",
            "assets/index.html",
            "a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p",
            "META-INF/signatures/test-key.json",
            "x@2+y_z-.w",
            "...a",
            ".hidden",
            "console.js",
            "com10",
            "lpt/x",
            "auxiliary",
        ] {
            validate_package_path(path.as_bytes())
                .unwrap_or_else(|error| panic!("{path}: {error}"));
        }
        validate_package_path("a".repeat(240).as_bytes()).unwrap();
    }

    #[test]
    fn rejects_the_hostile_path_vectors() {
        for path in [
            "",
            "/abs",
            "trailing/",
            "a//b",
            ".",
            "..",
            "a/./b",
            "a/../b",
            "../escape",
            "a\\b",
            "C:/windows",
            "c:evil",
            "nul\0byte",
            "tab\tname",
            "new\nline",
            "del\x7f",
            "space name",
            "percent%2e",
            "ümlaut",
            "a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q",
            "CON",
            "assets/aux.js",
            "nul.tar.gz",
            "Com1",
            "lpt9.txt",
            "trailing.",
            "dir./file",
        ] {
            let error = validate_package_path(path.as_bytes()).unwrap_err();
            assert_eq!(error.code, AppPackageErrorCode::InvalidPath, "{path:?}");
        }
        assert!(validate_package_path("a".repeat(241).as_bytes()).is_err());
        assert!(validate_package_path(&[b'a', 0xff]).is_err());
    }

    #[test]
    fn files_cannot_also_be_directories() {
        assert_eq!(
            find_file_directory_collision(["assets", "assets/index.html"]),
            Some("assets/index.html")
        );
        assert_eq!(
            find_file_directory_collision(["Assets", "assets/a/b"]),
            Some("assets/a/b")
        );
        assert_eq!(
            find_file_directory_collision(["assets/a", "assets/ab", "assetsx/a"]),
            None
        );
    }

    #[test]
    fn case_folding_is_ascii_only() {
        assert_eq!(
            case_fold_key("Assets/Index.HTML"),
            case_fold_key("assets/index.html")
        );
        assert!(is_signature_path("META-INF/signatures/k.json"));
        assert!(!is_signature_path("meta-inf/signatures/k.json"));
    }
}
