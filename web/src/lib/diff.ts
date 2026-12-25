// Line diffs for history (roadmap 14.3, docs/specs/web-app.md §8): the API
// answers both sides of a diff, and these work out what changed and lay
// it out side by side, unchanged stretches folded.

export interface DiffOp {
  kind: "same" | "add" | "del";
  text: string;
}

/** The lines of `text`, without the empty one after a final newline. */
export function lines(text: string): string[] {
  if (text === "") return [];
  const all = text.split(/\r?\n/);
  if (all[all.length - 1] === "") all.pop();
  return all;
}

/** Beyond this many differing lines the diff stops looking for a shorter edit. */
const MAX_EDITS = 4000;

/**
 * The shortest edit (Myers' O(ND) algorithm) from `before` to `after`, as
 * lines kept, added and deleted, in order. Common ends are trimmed first;
 * a middle too different to search lists all its old lines deleted and
 * its new lines added.
 */
export function diffLines(before: string, after: string): DiffOp[] {
  const a = lines(before);
  const b = lines(after);
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let endA = a.length;
  let endB = b.length;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) {
    endA--;
    endB--;
  }
  const same = (text: string): DiffOp => ({ kind: "same", text });
  return [
    ...a.slice(0, start).map(same),
    ...middle(a.slice(start, endA), b.slice(start, endB)),
    ...a.slice(endA).map(same),
  ];
}

function middle(a: string[], b: string[]): DiffOp[] {
  const n = a.length;
  const m = b.length;
  const del = (text: string): DiffOp => ({ kind: "del", text });
  const add = (text: string): DiffOp => ({ kind: "add", text });
  if (n === 0 || m === 0) return [...a.map(del), ...b.map(add)];
  const max = Math.min(n + m, MAX_EDITS);
  const offset = max + 1;
  let v: Int32Array = new Int32Array(2 * max + 3);
  const trace: Int32Array[] = [];
  let found = -1;
  for (let d = 0; d <= max && found < 0; d++) {
    trace.push(v.slice());
    for (let k = -d; k <= d; k += 2) {
      let x =
        k === -d || (k !== d && v[offset + k - 1]! < v[offset + k + 1]!)
          ? v[offset + k + 1]!
          : v[offset + k - 1]! + 1;
      let y = x - k;
      while (x < n && y < m && a[x] === b[y]) {
        x++;
        y++;
      }
      v[offset + k] = x;
      if (x >= n && y >= m) {
        found = d;
        break;
      }
    }
  }
  if (found < 0) return [...a.map(del), ...b.map(add)];
  // Walk the trace back from the end, collecting the edits in reverse.
  const reversed: DiffOp[] = [];
  let x = n;
  let y = m;
  for (let d = found; d > 0; d--) {
    v = trace[d]!;
    const k = x - y;
    const down = k === -d || (k !== d && v[offset + k - 1]! < v[offset + k + 1]!);
    const previousK = down ? k + 1 : k - 1;
    const previousX = v[offset + previousK]!;
    const previousY = previousX - previousK;
    while (x > previousX && y > previousY) {
      reversed.push({ kind: "same", text: a[--x]! });
      y--;
    }
    if (down) reversed.push(add(b[--y]!));
    else reversed.push(del(a[--x]!));
  }
  while (x > 0 && y > 0) {
    reversed.push({ kind: "same", text: a[--x]! });
    y--;
  }
  return reversed.reverse();
}

export interface DiffCell {
  /** The line's number on its side, from 1. */
  number: number;
  text: string;
}

export type DiffRow =
  | { kind: "same" | "change" | "add" | "del"; left: DiffCell | null; right: DiffCell | null }
  /** Unchanged lines left out between changes. */
  | { kind: "fold"; count: number };

/**
 * The rows of a side-by-side diff: deletions paired with the additions
 * that follow them as changed lines, unchanged runs folded down to
 * `context` lines next to a change. Empty when nothing changed.
 */
export function sideBySide(ops: DiffOp[], context = 3): DiffRow[] {
  if (ops.every((op) => op.kind === "same")) return [];
  const rows: DiffRow[] = [];
  let left = 0;
  let right = 0;
  for (let index = 0; index < ops.length; ) {
    const op = ops[index]!;
    if (op.kind === "same") {
      left++;
      right++;
      rows.push({ kind: "same", left: { number: left, text: op.text }, right: { number: right, text: op.text } });
      index++;
      continue;
    }
    const dels: string[] = [];
    const adds: string[] = [];
    while (index < ops.length && ops[index]!.kind === "del") dels.push(ops[index++]!.text);
    while (index < ops.length && ops[index]!.kind === "add") adds.push(ops[index++]!.text);
    for (let pair = 0; pair < Math.max(dels.length, adds.length); pair++) {
      const removed = pair < dels.length ? { number: ++left, text: dels[pair]! } : null;
      const added = pair < adds.length ? { number: ++right, text: adds[pair]! } : null;
      rows.push({
        kind: removed && added ? "change" : removed ? "del" : "add",
        left: removed,
        right: added,
      });
    }
  }
  return fold(rows, context);
}

function fold(rows: DiffRow[], context: number): DiffRow[] {
  const folded: DiffRow[] = [];
  for (let index = 0; index < rows.length; ) {
    if (rows[index]!.kind !== "same") {
      folded.push(rows[index++]!);
      continue;
    }
    let end = index;
    while (end < rows.length && rows[end]!.kind === "same") end++;
    const keepBefore = index === 0 ? 0 : context;
    const keepAfter = end === rows.length ? 0 : context;
    if (end - index > keepBefore + keepAfter + 1) {
      folded.push(...rows.slice(index, index + keepBefore));
      folded.push({ kind: "fold", count: end - index - keepBefore - keepAfter });
      folded.push(...rows.slice(end - keepAfter, end));
    } else {
      folded.push(...rows.slice(index, end));
    }
    index = end;
  }
  return folded;
}
