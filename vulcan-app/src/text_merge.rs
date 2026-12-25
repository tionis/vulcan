//! Line-oriented three-way merges through `git merge-file`, shared by the
//! connectors that pull Markdown into the vault (Outline, SilverBullet).

use crate::AppError;
use std::io::Write;
use std::process::Command;

/// The result of merging two sides against their common base.
pub(crate) struct ThreeWayMerge {
    /// The merged text, with diff3 conflict markers where the sides
    /// overlapped.
    pub(crate) content: String,
    pub(crate) has_conflicts: bool,
}

/// Merges `local` and `remote` against `base`. Conflict markers name the
/// sides `LOCAL`, `BASE`, and `remote_label` (such as `OUTLINE <id>`).
pub(crate) fn three_way_merge(
    local: &str,
    base: &str,
    remote: &str,
    remote_label: &str,
) -> Result<ThreeWayMerge, AppError> {
    let mut local_file = tempfile::NamedTempFile::new().map_err(AppError::operation)?;
    let mut base_file = tempfile::NamedTempFile::new().map_err(AppError::operation)?;
    let mut remote_file = tempfile::NamedTempFile::new().map_err(AppError::operation)?;
    local_file
        .write_all(local.as_bytes())
        .map_err(AppError::operation)?;
    base_file
        .write_all(base.as_bytes())
        .map_err(AppError::operation)?;
    remote_file
        .write_all(remote.as_bytes())
        .map_err(AppError::operation)?;
    let output = Command::new("git")
        .arg("merge-file")
        .arg("--stdout")
        .arg("--diff3")
        .arg("-L")
        .arg("LOCAL")
        .arg("-L")
        .arg("BASE")
        .arg("-L")
        .arg(remote_label)
        .arg(local_file.path())
        .arg(base_file.path())
        .arg(remote_file.path())
        .output()
        .map_err(|error| {
            AppError::operation(format!(
                "failed to run `git merge-file` for a three-way merge: {error}"
            ))
        })?;
    let has_conflicts = match output.status.code() {
        Some(0) => false,
        Some(1..=127) => true,
        _ => {
            let detail = String::from_utf8_lossy(&output.stderr);
            return Err(AppError::operation(format!(
                "`git merge-file` failed during a three-way merge: {}",
                detail.trim()
            )));
        }
    };
    let content = String::from_utf8(output.stdout)
        .map_err(|_| AppError::operation("`git merge-file` returned non-UTF-8 Markdown"))?;
    Ok(ThreeWayMerge {
        content,
        has_conflicts,
    })
}

/// The LOCAL side of a file holding the diff3 markers [`three_way_merge`]
/// writes, whose remote side is labelled `remote_label_prefix` followed by
/// the remote's name, with the number of complete marker blocks; `None` when
/// it holds none. A file with incomplete or stray markers is an error.
pub(crate) fn local_side(
    content: &str,
    remote_label_prefix: &str,
) -> Result<Option<(String, usize)>, ()> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        Normal,
        Local,
        Base,
        Remote,
    }
    let remote_marker = format!(">>>>>>> {remote_label_prefix}");
    let mut section = Section::Normal;
    let mut extracted = String::with_capacity(content.len());
    let mut complete_markers = 0usize;
    let mut saw_marker = false;
    for line in content.split_inclusive('\n') {
        let marker = line.trim_end_matches(['\r', '\n']);
        match section {
            Section::Normal if marker == "<<<<<<< LOCAL" => {
                saw_marker = true;
                section = Section::Local;
            }
            Section::Local if marker == "||||||| BASE" => section = Section::Base,
            Section::Base if marker == "=======" => section = Section::Remote,
            Section::Remote if marker.starts_with(&remote_marker) => {
                section = Section::Normal;
                complete_markers += 1;
            }
            Section::Normal | Section::Local => {
                if saw_marker
                    && (matches!(marker, "||||||| BASE" | "=======")
                        || marker.starts_with(&remote_marker))
                {
                    return Err(());
                }
                extracted.push_str(line);
            }
            Section::Base | Section::Remote => {}
        }
    }
    if section != Section::Normal {
        Err(())
    } else if complete_markers > 0 {
        Ok(Some((extracted, complete_markers)))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separate_edits_merge_and_overlapping_edits_get_markers() {
        let base = "one\ntwo\nthree\n";
        let clean = three_way_merge("ONE\ntwo\nthree\n", base, "one\ntwo\nTHREE\n", "REMOTE")
            .expect("merge");
        assert!(!clean.has_conflicts);
        assert_eq!(clean.content, "ONE\ntwo\nTHREE\n");

        let conflicted = three_way_merge(
            "one\nmine\nthree\n",
            base,
            "one\ntheirs\nthree\n",
            "SB a.md",
        )
        .expect("merge");
        assert!(conflicted.has_conflicts);
        assert!(conflicted.content.contains("<<<<<<< LOCAL\nmine\n"));
        assert!(conflicted.content.contains(">>>>>>> SB a.md\n"));
    }

    #[test]
    fn local_side_restores_marked_files_and_rejects_broken_markers() {
        let merged = three_way_merge(
            "one\nmine\nthree\n",
            "one\ntwo\nthree\n",
            "one\ntheirs\nthree\n",
            "SILVERBULLET a.md",
        )
        .expect("merge");
        assert_eq!(
            local_side(&merged.content, "SILVERBULLET "),
            Ok(Some(("one\nmine\nthree\n".to_string(), 1)))
        );
        assert_eq!(local_side("plain\n", "SILVERBULLET "), Ok(None));
        assert_eq!(
            local_side("<<<<<<< LOCAL\nmine\n", "SILVERBULLET "),
            Err(())
        );
        // Markers labelled for another remote are not ours to strip.
        assert_eq!(local_side(&merged.content, "OUTLINE "), Err(()));
    }
}
