// The search grammar as the palette sees it (docs/specs/wiki-shell.md §6):
// a tokenizer that mirrors vulcan-core/src/search/parse.rs closely enough
// to tell plain text from a query, name the operators in use, and find what
// the caret is completing. The server parses for real; this never decides
// what matches.

/** Operator prefixes the grammar knows, mapped to the names the API uses. */
const PREFIXES: Record<string, string> = {
  path: "path",
  file: "file",
  tag: "tag",
  has: "has",
  property: "has",
  content: "content",
  "match-case": "match-case",
  "ignore-case": "ignore-case",
  line: "line",
  block: "block",
  section: "section",
  task: "task",
  "task-todo": "task-todo",
  "task-done": "task-done",
};

export type TokenKind = "word" | "phrase" | "operator" | "bracket" | "regex" | "not" | "open" | "close" | "or";

export interface Token {
  kind: TokenKind;
  /** The token's text as typed (for an operator, the prefix with `:`). */
  text: string;
  /** For an operator, its name; for a bracket, its contents. */
  value: string;
  /** Character offsets (UTF-16, as JavaScript strings index). */
  start: number;
  end: number;
  /** Whether a quote, bracket or regex was left open. */
  open?: boolean;
}

/**
 * Where a regex starting at `from` ends: the index of an unescaped `/`
 * followed by whitespace, `)` or the end; `null` when there is none, and
 * the `/` starts plain text (`/usr/bin`).
 */
function regexEnd(query: string, from: number): number | null {
  let escaped = false;
  for (let index = from; index < query.length; index++) {
    const next = query[index + 1];
    if (query[index] === "/" && !escaped && (next === undefined || /[\s)]/.test(next))) return index;
    escaped = query[index] === "\\" && !escaped;
  }
  return null;
}

/** Splits `query` into tokens, leniently, as the server's lexer does. */
export function tokenize(query: string): Token[] {
  const tokens: Token[] = [];
  let index = 0;
  let valueNext = false;
  const space = (char: string | undefined) => char === undefined || /\s/.test(char);
  while (index < query.length) {
    const char = query[index] ?? "";
    if (/\s/.test(char)) {
      index++;
      continue;
    }
    const start = index;
    const afterOperator = valueNext;
    valueNext = false;
    if (char === "(" || char === ")") {
      index++;
      tokens.push({ kind: char === "(" ? "open" : "close", text: char, value: char, start, end: index });
    } else if (char === "-" && !afterOperator && (index + 1 >= query.length || !space(query[index + 1]))) {
      index++;
      tokens.push({ kind: "not", text: "-", value: "-", start, end: index });
    } else if (char === '"' || (char === "[" && !afterOperator)) {
      const close = char === '"' ? '"' : "]";
      const found = query.indexOf(close, index + 1);
      const end = found < 0 ? query.length : found + 1;
      const value = query.slice(index + 1, found < 0 ? query.length : found);
      tokens.push({ kind: char === '"' ? "phrase" : "bracket", text: query.slice(start, end), value, start, end, open: found < 0 });
      index = end;
    } else if (char === "/" && regexEnd(query, index + 1) !== null) {
      const end = regexEnd(query, index + 1) ?? query.length;
      tokens.push({ kind: "regex", text: query.slice(start, end + 1), value: query.slice(index + 1, end), start, end: end + 1 });
      index = end + 1;
    } else {
      let end = index;
      while (end < query.length && !/[\s()]/.test(query[end] ?? " ")) end++;
      const word = query.slice(index, end);
      const colon = word.indexOf(":");
      const prefix = colon > 0 ? word.slice(0, colon).toLowerCase() : "";
      if (!afterOperator && colon > 0 && prefix in PREFIXES) {
        index += colon + 1;
        tokens.push({ kind: "operator", text: word.slice(0, colon + 1), value: PREFIXES[prefix] ?? prefix, start, end: index });
        valueNext = true;
      } else {
        index = end;
        // Only uppercase `OR` is the operator, as in Obsidian.
        const kind = word === "OR" ? "or" : "word";
        tokens.push({ kind, text: word, value: word, start, end });
      }
    }
  }
  return tokens;
}

/**
 * The operators `query` uses, sorted, named as the server's parser names
 * them (`term`, `phrase`, `exclude`, `or`, `path`, `property-value`, …).
 */
export function operatorsUsed(query: string): string[] {
  const used = new Set<string>();
  const tokens = tokenize(query);
  const filters = ["path", "file", "tag", "has"];
  // Whether each open group is a filter's value (`path:(a OR b)`).
  const groups: boolean[] = [];
  tokens.forEach((token, index) => {
    const previous = tokens[index - 1];
    const operator = previous?.kind === "operator" && previous.end === token.start ? previous.value : null;
    const inFilter = (operator !== null && filters.includes(operator)) || (groups.at(-1) ?? false);
    switch (token.kind) {
      case "word":
        if (!inFilter) used.add("term");
        break;
      case "phrase":
        if (!inFilter) used.add("phrase");
        break;
      case "operator":
        used.add(token.value);
        break;
      case "bracket":
        used.add(token.value.includes(":") ? "property-value" : "property");
        break;
      case "regex":
        if (!inFilter) used.add("regex");
        break;
      case "not":
        used.add("exclude");
        break;
      case "or":
        used.add("or");
        break;
      case "open":
        groups.push(inFilter);
        break;
      case "close":
        groups.pop();
        break;
    }
  });
  return [...used].sort();
}

/** Whether `query` is more than plain words: operators, groups, exclusions. */
export function isQueryMode(query: string): boolean {
  return tokenize(query).some((token) => token.kind !== "word");
}

/** What the caret completes, and the text it would replace. */
export interface Completion {
  kind: "tag" | "folder" | "file" | "property" | "value" | "operator";
  prefix: string;
  /** For `value`, the property key. */
  key?: string;
  start: number;
  end: number;
}

/** The completion the caret at `caret` asks for, if any. */
export function completionAt(query: string, caret: number): Completion | null {
  const tokens = tokenize(query);
  const index = tokens.findIndex((token) => token.start < caret && caret <= token.end);
  const token = tokens[index];
  if (index < 0 || token === undefined) return null;
  const previous = tokens[index - 1];
  // `tag:|` (nothing typed yet) or `tag:pro|`.
  const valueOf = (operator: Token, start: number, raw: string): Completion | null => {
    const kind = ({ path: "folder", tag: "tag", file: "file", has: "property" } as Record<string, Completion["kind"]>)[operator.value];
    if (!kind) return null;
    const prefix = raw.replace(/^"/, "").replace(/"$/, "");
    return { kind, prefix: kind === "tag" ? prefix.replace(/^#/, "") : prefix, start, end: caret };
  };
  if (token.kind === "operator" && caret === token.end) return valueOf(token, token.end, "");
  if ((token.kind === "word" || token.kind === "phrase") && previous?.kind === "operator" && previous.end === token.start) {
    return valueOf(previous, token.start, query.slice(token.start, caret));
  }
  if (token.kind === "bracket") {
    const inner = query.slice(token.start + 1, caret);
    const colon = inner.indexOf(":");
    if (colon < 0) return { kind: "property", prefix: inner.trim(), start: token.start + 1, end: caret };
    return {
      kind: "value",
      key: inner.slice(0, colon).trim(),
      prefix: inner.slice(colon + 1).trimStart().replace(/^"/, ""),
      start: token.start + 1 + colon + 1,
      end: caret,
    };
  }
  // A bare word that could become an operator: `ta|` offers `tag:`.
  if (token.kind === "word" && !token.text.includes(":") && /^[a-z-]+$/i.test(token.text)) {
    return { kind: "operator", prefix: query.slice(token.start, caret).toLowerCase(), start: token.start, end: caret };
  }
  return null;
}

/** `query` with `completion`'s text replaced by `value`, and the new caret. */
export function applyCompletion(query: string, completion: Completion, value: string): { query: string; caret: number } {
  let text = value;
  if (completion.kind === "tag") text = value.replace(/^#/, "");
  if (completion.kind === "folder" || completion.kind === "file" || completion.kind === "value") {
    if (/[\s()]/.test(text)) text = `"${text}"`;
  }
  let after = query.slice(completion.end);
  // Inside a bracket, close it after a property value or keep a key open for `:`.
  if (completion.kind === "value" && !after.startsWith("]")) text += "]";
  if (completion.kind === "property" && query[completion.start - 1] === "[" && !after.startsWith("]") && !after.startsWith(":")) text += "]";
  const needsSpace = completion.kind !== "operator" && completion.kind !== "property" && !after.startsWith(" ") && !after.startsWith(")");
  if (needsSpace) text += " ";
  if (completion.kind === "operator") after = after.replace(/^\S*/, "");
  const next = query.slice(0, completion.start) + text + after;
  return { query: next, caret: completion.start + text.length };
}

/**
 * `query` with the word being typed (the last, unquoted, right at the end)
 * marked as a prefix (`rel` becomes `rel*`), so results appear before the
 * word is complete. Anything else is left as it is.
 */
export function prefixLast(query: string): string {
  if (query === "" || /\s$/.test(query)) return query;
  const tokens = tokenize(query);
  const last = tokens.at(-1);
  if (last?.kind !== "word" || last.end !== query.length || last.text.endsWith("*")) return query;
  // An operator's value (`tag:pro`) is not text.
  if (tokens.at(-2)?.kind === "operator" && tokens.at(-2)?.end === last.start) return query;
  if (last.text.includes(":") || last.text.length < 2) return query;
  return `${query}*`;
}
