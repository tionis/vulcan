// The properties form's view of a note's frontmatter (roadmap 14.1): the
// YAML block at the top of the co-editing text read as one entry per key,
// and each form edit turned into the smallest change to that text, so it
// goes through the shared document and merges with whatever anyone is
// typing instead of rewriting the note.
//
// Only the shapes a form can edit are read: scalars (plain, quoted,
// booleans, numbers, null) and lists of scalars (block `- item` lines or a
// `[a, b]` flow list). Anything else (nested maps, block scalars, anchors)
// is kept as raw text the form shows read-only, and a change to another
// key never touches it.

export type Scalar = string | number | boolean | null;
export type PropertyValue = Scalar | Scalar[];

export interface Entry {
  key: string;
  /** Offsets of the entry's lines in the text, its line break included. */
  from: number;
  to: number;
  /** The value, or `undefined` when the form cannot edit it. */
  value: PropertyValue | undefined;
  /** The entry's text as written. */
  raw: string;
  /** A list written `[a, b]`, rewritten in the same style. */
  flow: boolean;
}

export interface Frontmatter {
  /** Where the closing fence's line starts: new keys go before it. */
  end: number;
  entries: Entry[];
}

export interface TextChange {
  from: number;
  to: number;
  insert: string;
}

const KEY = /^([^\s#:'"\-?[\]{},&*!|>%@`][^:]*?|"(?:[^"\\]|\\.)*"|'(?:[^']|'')*'):(?:\s+(.*))?$/;

/** The frontmatter at the start of `text`, or `null` when it has none (or it is not closed). */
export function parseFrontmatter(text: string): Frontmatter | null {
  const lines = splitLines(text);
  if (lines.length === 0 || lines[0]!.text.trimEnd() !== "---") return null;
  let close = -1;
  for (let index = 1; index < lines.length; index++) {
    const trimmed = lines[index]!.text.trimEnd();
    if (trimmed === "---" || trimmed === "...") {
      close = index;
      break;
    }
  }
  if (close < 0) return null;
  const entries: Entry[] = [];
  let index = 1;
  while (index < close) {
    const line = lines[index]!;
    const match = /^\S/.test(line.text) && !line.text.startsWith("#") ? KEY.exec(line.text.trimEnd()) : null;
    if (!match) {
      // A comment, a blank line or text that belongs to no key: kept as it is.
      index++;
      continue;
    }
    let next = index + 1;
    while (next < close && (/^\s/.test(lines[next]!.text) || lines[next]!.text.startsWith("- ") || lines[next]!.text === "-")) {
      next++;
    }
    const key = unquoteKey(match[1]!.trim());
    const inline = (match[2] ?? "").trim();
    const continuation = lines.slice(index + 1, next).map((each) => each.text);
    const from = line.from;
    const to = lines[next - 1]!.to;
    const { value, flow } = readValue(inline, continuation);
    entries.push({ key, from, to, value, raw: text.slice(from, to), flow });
    index = next;
  }
  return { end: lines[close]!.from, entries };
}

/** The change that sets `key` to `value`: in place when the key is there, else a new line at the end of the block (or a new block). */
export function setProperty(text: string, key: string, value: PropertyValue): TextChange {
  const frontmatter = parseFrontmatter(text);
  if (!frontmatter) {
    return { from: 0, to: 0, insert: `---\n${formatEntry(key, value)}---\n` };
  }
  const entry = frontmatter.entries.find((each) => each.key === key);
  if (!entry) {
    return { from: frontmatter.end, to: frontmatter.end, insert: formatEntry(key, value) };
  }
  return narrow(text, entry.from, entry.to, formatEntry(key, value, entry.flow));
}

/** The change that removes `key`, or `null` when it is not there. */
export function removeProperty(text: string, key: string): TextChange | null {
  const entry = parseFrontmatter(text)?.entries.find((each) => each.key === key);
  return entry ? { from: entry.from, to: entry.to, insert: "" } : null;
}

/** `key: value` as YAML lines, each ending in a line break. */
export function formatEntry(key: string, value: PropertyValue, flow = false): string {
  const name = formatKey(key);
  if (Array.isArray(value)) {
    if (value.length === 0) return `${name}: []\n`;
    if (flow) return `${name}: [${value.map((item) => formatScalar(item, true)).join(", ")}]\n`;
    return `${name}:\n${value.map((item) => `  - ${formatScalar(item)}\n`).join("")}`;
  }
  const scalar = formatScalar(value);
  return scalar === "" ? `${name}:\n` : `${name}: ${scalar}\n`;
}

/** A scalar as YAML reads it back: quoted when plain text would read as something else. */
export function formatScalar(value: Scalar, inFlow = false): string {
  if (value === null) return "";
  if (typeof value === "boolean" || typeof value === "number") return String(value);
  if (needsQuotes(value, inFlow)) return JSON.stringify(value);
  return value;
}

function needsQuotes(value: string, inFlow: boolean): boolean {
  if (value === "" || value !== value.trim()) return true;
  if (/^(true|false|yes|no|on|off|null|~)$/i.test(value)) return true;
  if (/^[-+]?(\d[\d_]*(\.\d*)?|\.\d+)([eE][-+]?\d+)?$/.test(value) || /^0[xo]/i.test(value)) return true;
  if (/^[-?:,[\]{}#&*!|>'"%@`]/.test(value)) return true;
  if (/: |:$| #|[\n\r\t]/.test(value)) return true;
  if (inFlow && /[,[\]{}]/.test(value)) return true;
  return false;
}

function formatKey(key: string): string {
  return /^[^\s#:'"\-?[\]{},&*!|>%@`][^:#]*$/.test(key) && key === key.trim() ? key : JSON.stringify(key);
}

function unquoteKey(key: string): string {
  if (key.startsWith('"') && key.endsWith('"')) {
    try {
      return JSON.parse(key) as string;
    } catch {
      return key.slice(1, -1);
    }
  }
  if (key.startsWith("'") && key.endsWith("'")) return key.slice(1, -1).replaceAll("''", "'");
  return key;
}

/** Reads a scalar, or `undefined` when it is not one the form edits. */
export function readScalar(text: string): Scalar | undefined {
  const value = stripComment(text).trim();
  if (value === "" || value === "~" || value === "null") return null;
  if (value === "true" || value === "false") return value === "true";
  if (value.startsWith('"')) {
    if (!value.endsWith('"') || value.length < 2) return undefined;
    try {
      return JSON.parse(value) as string;
    } catch {
      return undefined;
    }
  }
  if (value.startsWith("'")) {
    if (!value.endsWith("'") || value.length < 2) return undefined;
    const inner = value.slice(1, -1);
    return /(^|[^'])'([^']|$)/.test(inner) ? undefined : inner.replaceAll("''", "'");
  }
  if (/^[-+]?(\d+(\.\d*)?|\.\d+)([eE][-+]?\d+)?$/.test(value)) return Number(value);
  // Block scalars, anchors, aliases, tags and maps are not for the form.
  if (/^[|>&*!{]/.test(value)) return undefined;
  if (value.startsWith("[")) return undefined;
  return value;
}

/** A `#` comment after a plain value (a quoted value keeps its own). */
function stripComment(text: string): string {
  if (/^\s*["']/.test(text)) return text;
  const at = text.search(/\s#/);
  return at < 0 ? text : text.slice(0, at);
}

function readValue(inline: string, continuation: string[]): { value: PropertyValue | undefined; flow: boolean } {
  const items = continuation.filter((line) => line.trim() !== "" && !line.trim().startsWith("#"));
  if (inline === "" || inline.startsWith("#")) {
    if (items.length === 0) return { value: null, flow: false };
    const list: Scalar[] = [];
    for (const line of items) {
      const match = /^\s*-(?:\s+(.*))?$/.exec(line);
      if (!match) return { value: undefined, flow: false };
      const item = readScalar(match[1] ?? "");
      if (item === undefined || (match[1] ?? "").trim().startsWith("- ")) return { value: undefined, flow: false };
      list.push(item);
    }
    return { value: list, flow: false };
  }
  if (items.length > 0) return { value: undefined, flow: false };
  const value = stripComment(inline).trim();
  if (value.startsWith("[")) {
    const list = readFlowList(value);
    return { value: list, flow: list !== undefined };
  }
  return { value: readScalar(inline), flow: false };
}

function readFlowList(value: string): Scalar[] | undefined {
  if (!value.endsWith("]")) return undefined;
  const inner = value.slice(1, -1).trim();
  if (inner === "") return [];
  const items: Scalar[] = [];
  let current = "";
  let quote: string | null = null;
  for (let index = 0; index < inner.length; index++) {
    const char = inner[index]!;
    if (quote) {
      current += char;
      if (char === "\\" && quote === '"') {
        current += inner[++index] ?? "";
      } else if (char === quote) {
        quote = null;
      }
    } else if (char === '"' || char === "'") {
      quote = char;
      current += char;
    } else if (char === ",") {
      const item = readScalar(current);
      if (item === undefined) return undefined;
      items.push(item);
      current = "";
    } else if ("[]{}".includes(char)) {
      return undefined;
    } else {
      current += char;
    }
  }
  if (quote) return undefined;
  const last = readScalar(current);
  if (last === undefined) return undefined;
  items.push(last);
  return items;
}

interface Line {
  text: string;
  from: number;
  /** After its line break. */
  to: number;
}

function splitLines(text: string): Line[] {
  const lines: Line[] = [];
  let from = 0;
  while (from < text.length) {
    const end = text.indexOf("\n", from);
    const to = end < 0 ? text.length : end + 1;
    lines.push({ text: text.slice(from, end < 0 ? text.length : end).replace(/\r$/, ""), from, to });
    from = to;
  }
  return lines;
}

/** The replacement of `from..to` by `insert`, without the text both share at either end. */
function narrow(text: string, from: number, to: number, insert: string): TextChange {
  const old = text.slice(from, to);
  let start = 0;
  while (start < old.length && start < insert.length && old[start] === insert[start]) start++;
  let end = 0;
  while (
    end < old.length - start &&
    end < insert.length - start &&
    old[old.length - 1 - end] === insert[insert.length - 1 - end]
  ) {
    end++;
  }
  return { from: from + start, to: to - end, insert: insert.slice(start, insert.length - end) };
}

/** What a form control edits a value as, when the server names no type. */
export function inferredType(value: PropertyValue | undefined): string {
  if (value === undefined) return "object";
  if (Array.isArray(value)) return "list";
  if (typeof value === "boolean") return "checkbox";
  if (typeof value === "number") return "number";
  if (typeof value === "string" && /^\d{4}-\d{2}-\d{2}$/.test(value)) return "date";
  if (typeof value === "string" && /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}/.test(value)) return "datetime";
  return "text";
}
