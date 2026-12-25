//! Line-aware diffs and three-way merges for the shared document.
//!
//! `hedgesync_core::diff` strips the common prefix and suffix by
//! characters, so inserting the line `<b>\n` before `<a>\n` reads as
//! "insert `b>\n<` after `<`": the new line reuses the old line's first
//! character. When an editor deletes the old line at the same time (by Yjs
//! item, or in a three-way merge), the new line loses that character. Here
//! changes are found between whole lines first; only a changed line paired
//! with a similar new line is refined by characters, inside that line. New
//! and removed lines are inserted and deleted whole, so a concurrent edit of
//! a neighbouring line can never take part of them along.
//!
//! Two edits racing on one line still merge by characters, as in any
//! co-editor: text inserted into a line someone else deleted survives on its
//! own. Keeping both versions of such a line instead would duplicate its
//! unchanged part (I2).

use hedgesync_core::operation::{Op, OtError, TextOperation};
use std::collections::HashMap;

/// More distinct lines than this, and the diff falls back to characters.
const MAX_DISTINCT_LINES: usize = 60_000;

fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The `index`th token character: BMP scalars, skipping the surrogate range
/// and `\n` (which the character diff treats specially), one UTF-16 unit
/// each.
fn token(index: usize) -> Option<char> {
    let mut code = u32::try_from(index).ok()? + 0x20;
    if code >= 0xD800 {
        code += 0x800;
    }
    if code > 0xFFFF {
        return None;
    }
    char::from_u32(code)
}

/// One token character per line, the same for equal lines; `None` past
/// [`MAX_DISTINCT_LINES`].
fn tokenize<'a>(tokens: &mut HashMap<&'a str, char>, lines: &[&'a str]) -> Option<String> {
    let mut out = String::with_capacity(lines.len());
    for line in lines {
        let next = tokens.len();
        if let Some(known) = tokens.get(line) {
            out.push(*known);
            continue;
        }
        if next >= MAX_DISTINCT_LINES {
            return None;
        }
        let character = token(next)?;
        tokens.insert(line, character);
        out.push(character);
    }
    Some(out)
}

/// Whether a changed line should be refined by characters: the two lines
/// share at least half of the longer one as common prefix and suffix.
fn similar(old: &str, new: &str) -> bool {
    let prefix = old
        .chars()
        .zip(new.chars())
        .take_while(|(left, right)| left == right)
        .count();
    let (old_len, new_len) = (old.chars().count(), new.chars().count());
    let suffix = old
        .chars()
        .rev()
        .zip(new.chars().rev())
        .take(old_len.min(new_len) - prefix)
        .take_while(|(left, right)| left == right)
        .count();
    2 * (prefix + suffix) >= old_len.max(new_len)
}

/// An operation turning `a` into `b` that inserts and deletes whole lines,
/// refining only similar replaced lines by characters.
#[must_use]
pub fn diff(a: &str, b: &str) -> TextOperation {
    if a == b {
        return TextOperation::identity(utf16_len(a));
    }
    let (old, new) = (lines(a), lines(b));
    let mut tokens: HashMap<&str, char> = HashMap::new();
    let (Some(old_tokens), Some(new_tokens)) =
        (tokenize(&mut tokens, &old), tokenize(&mut tokens, &new))
    else {
        return hedgesync_core::diff::diff(a, b);
    };
    let line_ops = hedgesync_core::diff::diff(&old_tokens, &new_tokens);
    let mut op = TextOperation::new();
    let (mut old_at, mut new_at) = (0_usize, 0_usize);
    // A run of deleted and inserted lines, emitted when it ends.
    let mut deleted: Vec<&str> = Vec::new();
    let mut inserted: Vec<&str> = Vec::new();
    let flush = |op: &mut TextOperation, deleted: &mut Vec<&str>, inserted: &mut Vec<&str>| {
        if deleted.len() == inserted.len()
            && deleted
                .iter()
                .zip(inserted.iter())
                .all(|(old, new)| similar(old, new))
        {
            for (old, new) in deleted.iter().zip(inserted.iter()) {
                for part in hedgesync_core::diff::diff(old, new).ops() {
                    match part {
                        Op::Retain(units) => op.retain(*units),
                        Op::Insert(text) => op.insert(text),
                        Op::Delete(units) => op.delete(*units),
                    };
                }
            }
        } else {
            let removed: usize = deleted.iter().map(|line| utf16_len(line)).sum();
            if removed > 0 {
                op.delete(removed);
            }
            let added: String = inserted.concat();
            if !added.is_empty() {
                op.insert(&added);
            }
        }
        deleted.clear();
        inserted.clear();
    };
    for part in line_ops.ops() {
        match part {
            Op::Retain(count) => {
                flush(&mut op, &mut deleted, &mut inserted);
                let units: usize = old[old_at..old_at + count]
                    .iter()
                    .map(|line| utf16_len(line))
                    .sum();
                op.retain(units);
                old_at += count;
                new_at += count;
            }
            Op::Delete(count) => {
                deleted.extend_from_slice(&old[old_at..old_at + count]);
                old_at += count;
            }
            Op::Insert(text) => {
                let count = text.chars().count();
                inserted.extend_from_slice(&new[new_at..new_at + count]);
                new_at += count;
            }
        }
    }
    flush(&mut op, &mut deleted, &mut inserted);
    op
}

/// Applies `base → local` onto `current`, keeping the changes made since
/// `base` on both sides (local text first where both insert at one place),
/// with changes found by [`diff`].
///
/// # Errors
///
/// When the operations do not fit the texts (never for consistent inputs).
pub fn merge(base: &str, local: &str, current: &str) -> Result<String, OtError> {
    let mine = diff(base, local);
    let theirs = diff(base, current);
    let (operation, _) = TextOperation::transform(&mine, &theirs)?;
    operation.apply(current)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // hedgesync's character diff loses the shared `<` here.
        let characters = hedgesync_core::merge::merge("x\n<a>\n", "x\n<b>\n<a>\n", "x\n")
            .unwrap()
            .text;
        assert_ne!(characters, "x\n<b>\n");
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
