#!/usr/bin/env python3
"""Regenerate vulcan-core/src/expression/dataview_reference/cases.rs.

Extracts the expression tests from Dataview's own suite
(references/obsidian-dataview/src/test/function/*.test.ts): each
`parseEval`, `expectEvals`, and `check` call becomes a case of the
expression and its expected value, written as a Vulcan expression. Tests
that call Dataview's functions directly are ported by hand below.

Usage: python3 scripts/generate_dataview_reference_cases.py
"""
import json, pathlib, re, sys

REPO = pathlib.Path(__file__).resolve().parent.parent
ROOT = REPO / "references/obsidian-dataview/src/test"
OUT = REPO / "vulcan-core/src/expression/dataview_reference/cases.rs"


def read_string(src, i):
    q = src[i]
    assert q in "'\"`", src[i:i+40]
    j = i + 1
    out = []
    while src[j] != q:
        if src[j] == "\\":
            nxt = src[j+1]
            out.append({"n": "\n", "t": "\t", "\\": "\\", "'": "'", '"': '"', "`": "`"}.get(nxt, "\\" + nxt))
            j += 2
            continue
        out.append(src[j]); j += 1
    return "".join(out), j + 1

def read_balanced(src, i):
    """From i, read until the unmatched closing paren; return text and index of that paren."""
    depth = 0; j = i
    while True:
        c = src[j]
        if c in "'\"`":
            _, j = read_string(src, j); continue
        if c in "([{": depth += 1
        elif c in ")]}":
            if depth == 0: return src[i:j], j
            depth -= 1
        elif c == "," and depth == 0:
            return src[i:j], j
        j += 1

def dql_string(s):
    return json.dumps(s, ensure_ascii=False)

class Unsupported(Exception): pass

def to_dql(js):
    js = js.strip()
    if js.startswith("parseEval("):
        inner, _ = read_string(js, len("parseEval("))
        return inner
    if js in ("true", "false", "null"):
        return js
    if js == "undefined":
        return "null"
    if re.fullmatch(r"-?\d+(\.\d+)?(e-?\d+)?", js):
        return js
    if js[0] in "'\"`":
        s, end = read_string(js, 0)
        if js[end:].strip(): raise Unsupported(js)
        return dql_string(s)
    if js.startswith("[") and js.endswith("]"):
        items = split_top(js[1:-1])
        return "list(" + ", ".join(to_dql(x) for x in items) + ")"
    if js.startswith("{") and js.endswith("}"):
        parts = []
        for item in split_top(js[1:-1]):
            k, v = item.split(":", 1)
            k = k.strip().strip("'\"")
            parts += [dql_string(k), to_dql(v)]
        return "object(" + ", ".join(parts) + ")"
    m = re.fullmatch(r"DateTime\.fromObject\(\{(.*)\}\)", js, re.S)
    if m:
        f = {k.strip(): int(v) for k, v in (p.split(":") for p in split_top(m.group(1)))}
        text = f"{f.get('year',1970):04d}-{f.get('month',1):02d}-{f.get('day',1):02d}"
        if any(k in f for k in ("hour", "minute", "second")):
            text += f"T{f.get('hour',0):02d}:{f.get('minute',0):02d}:{f.get('second',0):02d}"
        return f"date({dql_string(text)})"
    m = re.fullmatch(r"Duration\.fromObject\(\{(.*)\}\)", js, re.S)
    if m:
        parts = [p.split(":") for p in split_top(m.group(1))]
        return "dur(" + dql_string(", ".join(f"{v.strip()} {k.strip()}" for k, v in parts)) + ")"
    m = re.fullmatch(r"Link\.file\((['\"`].*['\"`])\)", js)
    if m:
        s, _ = read_string(m.group(1), 0)
        return f"link({dql_string(s)})"
    raise Unsupported(js)

def split_top(text):
    items, depth, cur, j = [], 0, "", 0
    while j < len(text):
        c = text[j]
        if c in "'\"`":
            _, k = read_string(text, j); cur += text[j:k]; j = k; continue
        if c in "([{": depth += 1
        if c in ")]}": depth -= 1
        if c == "," and depth == 0:
            items.append(cur); cur = ""; j += 1; continue
        cur += c; j += 1
    if cur.strip(): items.append(cur)
    return [i.strip() for i in items if i.strip()]

cases, skipped = [], []
for path in sorted((ROOT / "function").glob("*.test.ts")):
    src = path.read_text()
    tests = [(m.start(), m.group(2)) for m in re.finditer(r"(test|it)\((['\"`].*?['\"`])", src)]
    def test_name(pos):
        name = None
        for start, n in tests:
            if start <= pos: name = n
        return read_string(name, 0)[0] if name else "?"
    for m in re.finditer(r"expect\(parseEval\(|expectEvals\(|(?<![\w.])check\(", src):
        i = m.end()
        try:
            if src[i] not in "'\"`":
                continue
            expr, i = read_string(src, i)
            if m.group(0) == "check(" and re.match(r"\s*\)\s*\.\s*toEqual\(", src[i:]):
                k = re.match(r"\s*\)\s*\.\s*toEqual\(\s*", src[i:])
                expected_js, _ = read_balanced(src, i + k.end())
            elif m.group(0) == "check(":
                k = re.match(r"\s*,\s*", src[i:])
                if not k: raise Unsupported(src[i:i+40])
                expected_js, _ = read_balanced(src, i + k.end())
            elif m.group(0).startswith("expect("):
                rest = src[i:]
                k = re.match(r"\s*\)\)\s*\.\s*(toEqual|toBe|toStrictEqual)\(\s*", rest)
                if not k: raise Unsupported(rest[:60])
                expected_js, _ = read_balanced(src, i + k.end())
            else:
                k = re.match(r"\s*,\s*", src[i:])
                expected_js, _ = read_balanced(src, i + k.end())
            cases.append({"file": path.stem, "test": test_name(m.start()), "expr": expr, "expected": to_dql(expected_js)})
        except (Unsupported, AssertionError, AttributeError) as e:
            skipped.append({"file": path.stem, "test": test_name(m.start()), "at": src[m.start():m.start()+120].replace("\n", " ")})

cases = [(c["file"].replace(".test", ""), c["test"], c["expr"], c["expected"]) for c in cases]
for s in skipped:
    print("skipped (port by hand):", s["file"], s["at"][:100], file=sys.stderr)
# Ported by hand: tests that call DefaultFunctions or build ASTs directly.
manual = [
    ("functions", "Evaluate length(array)", "length(list(1, 2))", "2"),
    ("functions", "Evaluate length(array)", "length(list())", "0"),
    ("functions", "Evaluate length(string)", 'length("hello")', "5"),
    ("functions", "Evaluate length(string)", 'length("no")', "2"),
    ("functions", "Evaluate length(string)", 'length("")', "0"),
    ("functions", "Evaluate hash()", 'hash("2024-03-17", "")', "3259376374957153"),
    ("functions", "Evaluate hash()", 'hash("2024-03-17", 2)', "271608741894590"),
    ("functions", "Evaluate hash()", 'hash("2024-03-17", "Home")', "3041844187830523"),
    ("functions", "Evaluate hash()", 'hash("2024-03-17", "note a1", 21)', "1143088188331616"),
    ("functions", "Evaluate nonnull()", "nonnull(null, null, 1)", "list(1)"),
    ("functions", "Evaluate nonnull()", 'nonnull("yes")', 'list("yes")'),
    ("functions", "Evaluate date()", 'date(null, "MM/dd/yyyy")', "null"),
    ("functions", "Evaluate date()", 'date("946778645012","x")', 'date("2000-01-02T02:04:05.012Z")'),
    ("functions", "Evaluate date()", 'date("946778645","X")', 'date("2000-01-02T02:04:05Z")'),
    ("meta", "Evaluate meta(link).display", "meta([[2021-11-01]]).display", "null"),
    ("meta", "Evaluate meta(link).subpath", "meta([[My Project]]).subpath", "null"),
    ("eval", "Evaluate simple numeric operations", "2 + 4", "6"),
    ("eval", "Evaluate simple numeric operations", "2 - 4", "-2"),
    ("eval", "Evaluate simple numeric operations", "2 * 4", "8"),
    ("eval", "Evaluate simple numeric operations", "8 / 4", "2"),
    ("eval", "Evaluate numeric comparisons", "8 < 4", "false"),
    ("eval", "Evaluate numeric comparisons", "-2 = -2", "true"),
    ("eval", "Evaluate numeric comparisons", "-2 >= -8", "true"),
    ("eval", "Evaluate simple string operations", '"a" + "b"', '"ab"'),
    ("eval", "Evaluate simple string operations", '"a" + 12', '"a12"'),
    ("eval", "Evaluate simple string operations", '"a" * 6', '"aaaaaa"'),
    ("eval", "Evaluate string comparisons", '"abc" < "abd"', "true"),
    ("eval", "Evaluate string comparisons", '"xyz" = "xyz"', "true"),
    ("eval", "Evaluate date subtraction", "(date(2021-05-04) - date(1997-05-17)).years", "23"),
]
def rs(s):
    return "r##\"" + s + "\"##" if '"' in s or "\\" in s else json.dumps(s)
out = ["// Generated by scripts/generate_dataview_reference_cases.py from Dataview's",
       "// src/test/function/*.test.ts; do not edit by hand.",
       "pub(super) const CASES: &[(&str, &str, &str, &str)] = &["]
for f, t, e, x in cases + manual:
    out.append(f"    ({rs(f)}, {rs(t)}, {rs(e)}, {rs(x)}),")
out.append("];")
OUT.write_text("\n".join(out) + "\n")
