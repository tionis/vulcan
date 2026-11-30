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
}
