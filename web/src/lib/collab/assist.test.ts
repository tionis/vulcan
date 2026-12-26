import { CompletionContext } from "@codemirror/autocomplete";
import { EditorState, Text } from "@codemirror/state";
import { describe, expect, it, vi } from "vitest";
import { completionSource, completionType, inFrontmatter, offsetOf, wantsCompletion, type CompletionAnswer } from "./assist";

describe("wantsCompletion", () => {
  it("asks inside links, tags, inline fields and the frontmatter", () => {
    expect(wantsCompletion("See [[", false)).toBe(true);
    expect(wantsCompletion("See [[Note#Head", false)).toBe(true);
    expect(wantsCompletion("See [[Done]] and", false)).toBe(false);
    expect(wantsCompletion("Tagged #pro", false)).toBe(true);
    expect(wantsCompletion("#pro", false)).toBe(true);
    expect(wantsCompletion("##", false)).toBe(false);
    expect(wantsCompletion("issue#4", false)).toBe(false);
    expect(wantsCompletion("- [ ] Task [sta", false)).toBe(true);
    expect(wantsCompletion("plain words", false)).toBe(false);
    expect(wantsCompletion("status: op", true)).toBe(true);
  });
});

describe("positions", () => {
  const doc = Text.of(["---", "a: 1", "---", "🙂 [[x"]);

  it("tells frontmatter lines", () => {
    expect(inFrontmatter(doc, 1)).toBe(false);
    expect(inFrontmatter(doc, 2)).toBe(true);
    expect(inFrontmatter(doc, 3)).toBe(false);
    expect(inFrontmatter(doc, 4)).toBe(false);
    expect(inFrontmatter(Text.of(["# T", "a: 1"]), 2)).toBe(false);
  });

  it("maps UTF-16 positions to offsets and clamps", () => {
    expect(offsetOf(doc, { line: 3, character: 5 })).toBe(doc.line(4).from + 5);
    expect(offsetOf(doc, { line: 3, character: 99 })).toBe(doc.length);
    expect(offsetOf(doc, { line: 99, character: 0 })).toBe(doc.line(4).from);
  });

  it("names an icon per kind", () => {
    expect(completionType("tag")).toBe("keyword");
    expect(completionType("heading")).toBe("namespace");
    expect(completionType("unknown")).toBe("text");
  });
});

describe("completionSource", () => {
  const answer: CompletionAnswer = {
    range: { start: { line: 0, character: 6 }, end: { line: 0, character: 8 } },
    items: [
      { label: "Beta", kind: "note", insert: "Beta", detail: "Projects/Beta.md" },
      { label: "B", kind: "alias", insert: "Beta|B", filter: "B" },
    ],
    incomplete: false,
  };

  it("sends the text and cursor and maps the answer", async () => {
    const complete = vi.fn(async () => answer);
    const state = EditorState.create({ doc: "See [[Be" });
    const result = await completionSource(complete)(new CompletionContext(state, 8, false));
    expect(complete).toHaveBeenCalledWith({ text: "See [[Be", line: 0, character: 8 });
    expect(result).toMatchObject({ from: 6, to: 8, filter: false });
    expect(result!.options).toEqual([
      { label: "Beta", apply: "Beta", type: "text", detail: "Projects/Beta.md" },
      { label: "B", apply: "Beta|B", type: "text" },
    ]);
  });

  it("does not ask for plain prose unless asked explicitly", async () => {
    const complete = vi.fn(async () => ({ items: [], incomplete: false }));
    const state = EditorState.create({ doc: "words" });
    expect(await completionSource(complete)(new CompletionContext(state, 5, false))).toBeNull();
    expect(complete).not.toHaveBeenCalled();
    expect(await completionSource(complete)(new CompletionContext(state, 5, true))).toBeNull();
    expect(complete).toHaveBeenCalledOnce();
  });

  it("gives nothing when the request fails", async () => {
    const state = EditorState.create({ doc: "[[" });
    const failing = async (): Promise<CompletionAnswer> => {
      throw new Error("offline");
    };
    expect(await completionSource(failing)(new CompletionContext(state, 2, false))).toBeNull();
  });
});
