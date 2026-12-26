// Completion in the co-editing editor (roadmap 14.1): CodeMirror's
// autocompletion over the wiki API's `editor/complete`, which answers from
// the services `vulcan lsp` uses, under the reader's profile, for the
// editor's current text. The server filters and ranks; this side only
// decides when asking is worth a request and maps the answer.

import {
  autocompletion,
  type Completion,
  type CompletionContext,
  type CompletionResult,
} from "@codemirror/autocomplete";
import type { Text } from "@codemirror/state";
import type { Extension } from "@codemirror/state";

export interface CompletionRequest {
  text: string;
  /** Zero-based. */
  line: number;
  /** Zero-based, in UTF-16 code units. */
  character: number;
}

export interface Position {
  line: number;
  character: number;
}

export interface CompletionAnswer {
  range?: { start: Position; end: Position };
  items: { label: string; kind: string; insert: string; filter?: string | null; detail?: string | null }[];
  incomplete: boolean;
}

export type Complete = (request: CompletionRequest) => Promise<CompletionAnswer>;

/**
 * Whether the text before the cursor on its line is something the server
 * completes: a link target, heading or block (`[[…`), a tag (`#…` after a
 * space or at the line's start), an inline field (`[key…`), or anything in
 * the frontmatter (keys and values).
 */
export function wantsCompletion(before: string, inFrontmatter: boolean): boolean {
  if (inFrontmatter) return true;
  if (/\[\[[^\]\n]*$/.test(before)) return true;
  if (/(^|\s)#[^\s#]*$/u.test(before) && !/^\s{0,3}#+$/.test(before)) return true;
  if (/(^|[\s(])\[[\p{L}\p{N}_-]+$/u.test(before)) return true;
  return false;
}

/** Whether line `number` (one-based) of `doc` is inside the frontmatter block at its start. */
export function inFrontmatter(doc: Text, number: number): boolean {
  if (number <= 1 || doc.lines < 2 || doc.line(1).text.trimEnd() !== "---") return false;
  for (let index = 2; index <= Math.min(doc.lines, number); index++) {
    const text = doc.line(index).text.trimEnd();
    if (text === "---" || text === "...") return false;
  }
  return true;
}

/** The offset of a server position in `doc`, clamped to the document. */
export function offsetOf(doc: Text, position: Position): number {
  const number = Math.min(Math.max(position.line + 1, 1), doc.lines);
  const line = doc.line(number);
  return Math.min(line.from + Math.max(position.character, 0), line.to);
}

/** CodeMirror's icon type for a server kind. */
export function completionType(kind: string): string {
  switch (kind) {
    case "note":
    case "alias":
      return "text";
    case "attachment":
      return "constant";
    case "heading":
      return "namespace";
    case "block":
      return "type";
    case "tag":
      return "keyword";
    case "property":
      return "property";
    case "value":
      return "enum";
    default:
      return "text";
  }
}

/** The completion source over `complete`. */
export function completionSource(complete: Complete) {
  return async (context: CompletionContext): Promise<CompletionResult | null> => {
    const { state, pos } = context;
    const line = state.doc.lineAt(pos);
    const before = line.text.slice(0, pos - line.from);
    if (!context.explicit && !wantsCompletion(before, inFrontmatter(state.doc, line.number))) return null;
    let answer: CompletionAnswer;
    try {
      answer = await complete({ text: state.doc.toString(), line: line.number - 1, character: pos - line.from });
    } catch {
      return null;
    }
    if (context.aborted || !answer.range || answer.items.length === 0) return null;
    const options: Completion[] = answer.items.map((item) => ({
      label: item.label,
      apply: item.insert,
      type: completionType(item.kind),
      ...(item.detail ? { detail: item.detail } : {}),
    }));
    return {
      from: offsetOf(state.doc, answer.range.start),
      to: offsetOf(state.doc, answer.range.end),
      options,
      // The server matched and ranked: show its order, and ask again as the text changes.
      filter: false,
    };
  };
}

/** The editor extension: autocompletion from the server only. */
export function assistCompletion(complete: Complete): Extension {
  return autocompletion({ override: [completionSource(complete)], activateOnTypingDelay: 150 });
}
