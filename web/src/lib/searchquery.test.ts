import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { applyCompletion, completionAt, isQueryMode, operatorsUsed, prefixLast, tokenize } from "./searchquery";

interface Case {
  query: string;
  operators?: string[];
}

// The parse half of the shared conformance corpus: the tokenizer names the
// same operators as the server's parser for every query.
const corpus = JSON.parse(
  readFileSync(new URL("../../../tests/fixtures/search-conformance.json", import.meta.url), "utf8"),
) as { cases: Case[] };

describe("the conformance corpus", () => {
  for (const { query, operators } of corpus.cases) {
    if (!operators) continue;
    it(`names the operators of ${query}`, () => {
      expect(operatorsUsed(query)).toEqual(operators);
    });
  }
});

describe("the tokenizer", () => {
  it("splits operators from their values, slashes and quotes included", () => {
    expect(tokenize('path:"My Notes/x" -tag:a').map((token) => [token.kind, token.value])).toEqual([
      ["operator", "path"],
      ["phrase", "My Notes/x"],
      ["not", "-"],
      ["operator", "tag"],
      ["word", "a"],
    ]);
    expect(tokenize("http://x.org")[0]).toMatchObject({ kind: "word", text: "http://x.org" });
    expect(tokenize('"open phrase')[0]).toMatchObject({ kind: "phrase", open: true });
  });

  it("reads only uppercase OR as the operator, and a path-like slash as text", () => {
    expect(tokenize("cats or dogs").map((token) => token.kind)).toEqual(["word", "word", "word"]);
    expect(tokenize("cats OR dogs")[1]?.kind).toBe("or");
    expect(tokenize("/usr/bin")[0]).toMatchObject({ kind: "word", text: "/usr/bin" });
    expect(tokenize("/s.nc/ x")[0]).toMatchObject({ kind: "regex", value: "s.nc" });
  });

  it("marks the word being typed as a prefix", () => {
    expect(prefixLast("sync rel")).toBe("sync rel*");
    expect(prefixLast("sync rel ")).toBe("sync rel ");
    expect(prefixLast('"rel')).toBe('"rel');
    expect(prefixLast("tag:pro")).toBe("tag:pro");
    expect(prefixLast("a")).toBe("a");
    expect(prefixLast("rel*")).toBe("rel*");
  });

  it("tells plain text from a query", () => {
    expect(isQueryMode("sync engine")).toBe(false);
    expect(isQueryMode("sync tag:x")).toBe(true);
    expect(isQueryMode("-draft")).toBe(true);
    expect(isQueryMode("a OR b")).toBe(true);
  });
});

describe("completion", () => {
  it("finds what the caret completes", () => {
    expect(completionAt("tag:", 4)).toEqual({ kind: "tag", prefix: "", start: 4, end: 4 });
    expect(completionAt("sync tag:#pro", 13)).toEqual({ kind: "tag", prefix: "pro", start: 9, end: 13 });
    expect(completionAt("path:wiki/Ar", 12)).toMatchObject({ kind: "folder", prefix: "wiki/Ar" });
    expect(completionAt("[sta", 4)).toMatchObject({ kind: "property", prefix: "sta", start: 1 });
    expect(completionAt("[status:dr", 10)).toMatchObject({ kind: "value", key: "status", prefix: "dr", start: 8 });
    expect(completionAt("ta", 2)).toMatchObject({ kind: "operator", prefix: "ta" });
    expect(completionAt("plain words", 5)).toMatchObject({ kind: "operator" });
    expect(completionAt("x:y", 3)).toBeNull();
  });

  it("replaces the completed text and places the caret after it", () => {
    const tag = completionAt("sync tag:pro", 12);
    expect(applyCompletion("sync tag:pro", tag!, "project/alpha")).toEqual({ query: "sync tag:project/alpha ", caret: 23 });
    const folder = completionAt("path:My", 7);
    expect(applyCompletion("path:My", folder!, "My Folder").query).toBe('path:"My Folder" ');
    const value = completionAt("[status:d", 9);
    expect(applyCompletion("[status:d", value!, "done").query).toBe("[status:done] ");
    const operator = completionAt("ta", 2);
    expect(applyCompletion("ta", operator!, "tag:")).toEqual({ query: "tag:", caret: 4 });
  });
});
