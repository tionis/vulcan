//! Line-aware diffs and three-way merges for the shared document.
//!
//! Both come from `hedgesync_core`, whose diff finds changes between whole
//! lines first and refines only a changed line paired with a similar new
//! line by characters, inside that line. New and removed lines are inserted
//! and deleted whole, so a concurrent edit of a neighbouring line (by Yjs
//! item, or in a three-way merge) can never take part of them along: a
//! character diff would read inserting `<b>\n` before `<a>\n` as "insert
//! `b>\n<` after `<`", and the new line would lose its `<` when someone
//! deleted `<a>`. The tests here pin the behaviour the document relies on.
//!
//! Two edits racing on one line still merge by characters, as in any
//! co-editor: text inserted into a line someone else deleted survives on its
//! own. Keeping both versions of such a line instead would duplicate its
//! unchanged part (I2).

use hedgesync_core::operation::{OtError, TextOperation};

/// An operation turning `a` into `b` that inserts and deletes whole lines,
/// refining only similar replaced lines by characters.
#[must_use]
pub fn diff(a: &str, b: &str) -> TextOperation {
    hedgesync_core::diff::diff(a, b)
}

/// Applies `base → local` onto `current`, keeping the changes made since
/// `base` on both sides (local text first where both insert at one place),
/// with changes found by [`diff`].
///
/// # Errors
///
/// When the operations do not fit the texts (never for consistent inputs).
pub fn merge(base: &str, local: &str, current: &str) -> Result<String, OtError> {
    hedgesync_core::merge::merge(base, local, current).map(|merged| merged.text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hedgesync_core::operation::Op;

    fn apply(a: &str, b: &str) -> String {
        diff(a, b).apply(a).unwrap()
    }

    #[test]
    fn diffs_turn_one_text_into_the_other() {
        for (a, b) in [
            ("", "x"),
            ("x", ""),
            ("a\nb\n", "a\nX\nb\n"),
            ("a\nb", "a\nb\nc"),
            ("one two three\n", "one 2 three\n"),
            ("日本😀\n", "日本😀🎉\n"),
            ("<a>\n<b>\n", "<c>\n<a>\n<b>\n"),
            ("same\nsame\n", "same\n"),
        ] {
            assert_eq!(apply(a, b), b, "{a:?} -> {b:?}");
        }
    }

    #[test]
    fn new_lines_are_inserted_whole_not_rotated_into_their_neighbours() {
        let op = diff("x\n<a>\n", "x\n<b>\n<a>\n");
        assert_eq!(
            op.ops(),
            [Op::Retain(2), Op::Insert("<b>\n".into()), Op::Retain(4)]
        );
    }

    #[test]
    fn a_concurrent_delete_of_a_neighbouring_line_keeps_a_new_line_whole() {
        // The file adds <b> before <a>; the document deletes <a>.
        let merged = merge("x\n<a>\n", "x\n<b>\n<a>\n", "x\n").unwrap();
        assert_eq!(merged, "x\n<b>\n");
    }

    #[test]
    fn edits_inside_one_line_still_merge_by_characters() {
        let merged = merge(
            "the quick brown fox\n",
            "the quick red fox\n",
            "the very quick brown fox\n",
        )
        .unwrap();
        assert_eq!(merged, "the very quick red fox\n");
        // Both sides changing one line never duplicate its unchanged part.
        let merged = merge("a\nx", "a\nxx", "a\nxb\n").unwrap();
        assert_eq!(merged.matches('x').count(), 2, "{merged:?}");
    }

    #[test]
    fn an_unrelated_replaced_line_is_replaced_whole() {
        let op = diff("<c0-3>\n", "<f9>\n");
        assert_eq!(op.apply("<c0-3>\n").unwrap(), "<f9>\n");
        assert!(op
            .ops()
            .iter()
            .any(|part| matches!(part, Op::Insert(text) if text == "<f9>\n")));
        // Deleted on the other side, the replacement stays whole.
        assert_eq!(merge("<c0-3>\n", "<f9>\n", "").unwrap(), "<f9>\n");
    }
}
