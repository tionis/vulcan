# Knap: the semantics Vulcan must match (roadmap KNP.1)

Status: KNP.1 record, 2027-01-01. It pins the upstream language, describes the conformance harness,
states the semantics the native renderer (KNP.2) and filters (KNP.3) must reproduce, pins the Web
Clipper template fields KNP.5 imports, and audits the names of the surfaces KNP.4 and KNP.5 add.
The track itself is in [`docs/ROADMAP.md`](../ROADMAP.md), section "KNP: Knap data-to-Markdown
templates".

Knap is the MIT-licensed template language of Obsidian Web Clipper and Obsidian Importer. Vulcan
implements it natively in `vulcan-core` (`vulcan_core::knap`), synchronously, without the npm
package or the embedded JavaScript engine.

## 1. The pin

| What | Pin |
|---|---|
| Language | `obsidianmd/knap` commit `0160089887642f27579de868ee75eb43fdf40cc8` (2026-10-02): package 0.6.0 plus the six commits that added the portable fixtures; no later tag yet. MIT, © 2026 Obsidian. |
| Fixtures | `compat/fixtures/render.json` at that commit, format version 1, preset `standard`, 188 cases, vendored byte for byte as `vulcan-core/src/knap/fixtures/render.json`. Provenance, licence text, and checksums: `fixtures/PROVENANCE.md`. |
| Web Clipper | `obsidianmd/obsidian-clipper` commit `048e5ba7d392b580818da71da97f0eb82d1e9207` (2026-11-29), for the template export format and variable names in §5 only. Nothing of it is vendored. |

Evidence for the statements below: upstream's source at the pinned commit (`src/tokenizer.ts`,
`src/parser.ts`, `src/renderer.ts`, `src/engine.ts`, `src/limits.ts`, `src/filters/`), its
documentation (`website/src/content/docs/`), and probes of the built package at that commit.
Upstream's own runner passed all 188 fixtures there. The project is young; a re-pin is a deliberate
review that re-reads this note, copies the fixtures again, and updates the checksums the harness
checks (`RENDER_JSON_BLAKE3`, `vulcan_core::knap::REVIEWED_COMMIT`).

## 2. The conformance harness

`vulcan-core/src/knap/conformance.rs` (test-only) follows upstream's fixture README:

- Reject any format version but 1 and any preset but `standard`; IDs are unique.
- Render each case with the standard filters, default options and limits, fresh variables, and no
  resolver. Compare `output` exactly (no Unicode or line-ending normalization), the ordered list
  of error codes, and the ordered list of warning `{code, filter}` pairs. Messages and positions
  are not compared in format 1.
- Every case either runs or is listed in `fixtures/skips.toml` with a reason. The harness reports
  passes, failures, and skips separately and fails on a case that is neither skipped nor passing,
  on a skip that names no case, and on a skipped case that passes (a stale skip, so the list only
  shrinks honestly).

Since KNP.2 the harness renders every case with `vulcan_core::knap::Engine::default()` in UTC
(§4.14). Since KNP.3 180 cases pass; the eight left in the skip list need the HTML cleanup filters
deferred to KNP.5, which fail with `UNSUPPORTED_FILTER` until then (§4.12).

`fixtures/vulcan.json` holds Vulcan's own cases in the same format, for semantics the portable
corpus does not pin: object identity (§4.5), loose and relational comparison, truthiness, `set` and
loop scoping, comments, whitespace control, parse-error recovery, the depth limit, the order of
diagnostics, and since KNP.3 the edge cases of every filter (argument forms, JSON and typed
inputs, invalid parameters, regular expressions, Unicode, and dates in named zones). Their inputs
are Vulcan's; their expected results are upstream's, computed by its engine at the pin
(`fixtures/regenerate-vulcan.mts`, which sets `TZ` from a case's optional `time_zone`), and all of
them must pass.

Variable objects must reach the renderer in file order: filters that iterate or serialize objects
(`yaml`, `table`, `object`, `template`, JSON output) emit keys in insertion order. The workspace's
`serde_json` does not enable `preserve_order`, and enabling it would change key order in every
JSON report Vulcan writes, so `knap::Value` has its own `Deserialize` (an `IndexMap` per object,
`Value::from_json`) and the harness reads `variables` through it, not through `serde_json::Value`.

## 3. Values

Knap values are JSON values plus JavaScript's `undefined`, which Vulcan must model separately from
`null`: a missing variable, a missing property, or member access on `null` is `undefined`. Both
render as the empty string, but `undefined` also decides the filter-argument fallback (§4.8).

- **Numbers** are IEEE doubles. Output uses JavaScript's `Number.prototype.toString`: `1.0` prints
  `1`, `0.1 + 0.2` prints `0.30000000000000004`, `1e21` prints `1e+21`. Number literals are an
  optional `-`, digits, and an optional fraction; there is no exponent syntax and no arithmetic in
  expressions (`{{ 1 + 2 }}` is a parse error; `calc` is a filter).
- **Strings** follow JavaScript: lengths, indexes, and source columns count UTF-16 code units.
  One known divergence: Rust strings cannot hold a lone surrogate, so an index that lands in the
  middle of a surrogate pair (`{{ s[1] }}` with `s = "😀"`) yields U+FFFD where JavaScript yields
  the lone surrogate `\ude00`.
- **Objects** keep insertion order and are compared by identity (§4.5).
- **Property access** reads own data properties only. Arrays and strings expose their indexes and
  `length` (`{{ tags.length }}`, `{{ title[0] }}`); nothing else from a prototype.

**Stringification** (what `{{ }}` prints and what a filter receives as its text input):
`undefined` and `null` → empty; an array of exactly one non-object element → that element;
any other array or object → compact `JSON.stringify`; booleans → `true`/`false`; numbers as above.

**Serialized collections.** Because filters pass text to each other, a string that starts with
`[` or `{` and parses as a JSON array or object counts as that collection for collection filters
and for `for` loops (`{% for x in s %}` iterates `s = "[1,2]"`). A filter still sees the typed
value when one is available (upstream's `rawValue`). Vulcan's typed filters must produce the same
observable result for both forms.

## 4. Language semantics

### 4.1 Delimiters and tokens

- `{{ expression }}` prints; `{% tag %}` is logic; `{# … #}` is a comment. Whitespace inside
  delimiters is optional.
- Identifiers start with an ASCII letter, `_`, or `@`, and continue with letters, digits, `_`, `@`,
  `-`, and `.` (so `kebab-name` and `author.name` are one token). Non-ASCII letters are a parse
  error (`{{ héllo }}`).
- Keywords, case-insensitive: `if elseif else endif for in endfor set and or not contains true
  false null`.
- String literals use `"` or `'`. Escapes: `\n`, `\t`, `\r`; any other escaped character stands
  for itself. A string that looks like a regular expression (`/…/flags`) keeps its backslashes
  except before quotes and backslashes, so `\d` reaches the regex intact.
- `{{ First name | trim }}`: in a print tag, a leading run of plain identifiers joins with single
  spaces into one variable name. Only print tags do this.
- An identifier followed directly by `:` in expression position absorbs the following
  identifiers, dots, colons, brackets, numbers, strings, and `*` into one prefixed variable name:
  `schema:@Article.author[*].name`, `meta:property:og:title` (the tokenizer also reads a whole CSS
  selector after `selector:` and `selectorHtml:`). Such names mean nothing without a host that
  defines them (§5) and otherwise render empty.

### 4.2 Variable resolution

For a name, in order: the key wrapped as `{{name}}` (how Web Clipper stores its variables), the
plain key, then, for a dotted name, the path segment by segment (each segment again trying the
wrapped key first; `a[0]` and `a["key"]` segments index). `a.b` therefore resolves a literal key
`"a.b"` before the path. Postfix `.name` and `[expr]` after any primary work on its value; `[expr]`
evaluates the expression (`timestamps[loop.index0]`).

### 4.3 Undefined variables

An undefined variable, property, or index renders as the empty string and is **not** a
diagnostic. Upstream's `validateVariables` is editor tooling that render never runs. Vulcan's
render result must match (the fixtures depend on it); a separate check command may report unknown
variables as lint, outside the render's `errors`.

### 4.4 Truthiness

False: `undefined`, `null`, `false`, `0` (and `-0`), `""`, and the empty array. Everything else is
true, including `"0"`, `"false"`, the empty object, and `NaN` (upstream compares `=== 0`). This is
neither Rust's nor Dataview's notion; keep it in the Knap evaluator (KNP.2, bullet 3).

### 4.5 Operators and precedence

From loosest to tightest:

1. `??`, left-associative.
2. The filter pipe `|`, left to right.
3. `or` / `||`.
4. `and` / `&&`.
5. `not` / `!`, prefix.
6. One comparison: `== != > < >= <= contains`. Comparisons do not chain (`a == b == c` is a parse
   error), and `not a == b` is `not (a == b)`.
7. Postfix `.name` and `[expr]`.
8. Primaries: literals, identifiers, and `( … )`. Parentheses hold an `or`-level expression only,
   so `(a | upper)` and `(a ?? b)` are parse errors.

Semantics:

- **`??` is a truthiness fallback, not nullish coalescing**: it returns the left value when it is
  truthy and otherwise evaluates and returns the right (`0 ?? 5` is `5`). Because it binds
  loosest, filters run first: `{{ title | upper ?? "UNTITLED" }}`.
- **`and`, `or`, `not` return booleans**, never an operand (unlike JavaScript); both sides of
  `and`/`or` are evaluated.
- **`==` and `!=` are JavaScript loose equality**: `"1" == 1`, `null == undefined`, and
  `[1] == "1"` are true. Two objects or arrays are equal only if they are the same value: a
  variable equals itself, but two separately supplied equal objects do not. Vulcan keeps this with
  shared references (`Arc` pointer equality): a value read through the same binding, including a
  loop item and the array element it came from, or a `set` copy and its source, is identical to
  itself, while two equal objects decoded separately from JSON are not (`vulcan/identity/*` in
  `fixtures/vulcan.json`).
- **Ordered comparisons are JavaScript relational comparisons**: two strings compare by UTF-16 code
  units; otherwise both sides convert to numbers (arrays through their string form), and any
  comparison with `NaN` is false (`"10" > 2` is true).
- **`contains`** is false when either side is `undefined` or `null`. On an array it tests whether
  any element matches, comparing two strings case-insensitively and anything else with loose
  equality. On a string it is a case-insensitive substring test of the right side's string form
  (`"v2" contains 2`). On an object or other value it is false. Case folding is JavaScript's
  `toLowerCase` (full Unicode lowercase mapping).

### 4.6 Conditions

`{% if expr %} … {% elseif expr %} … {% else %} … {% endif %}` renders the first branch whose
condition is truthy.

### 4.7 Loops and the `loop` values

`{% for name in expr %} … {% endfor %}`:

- An `undefined` or `null` iterable renders nothing, silently. A string that parses as a JSON
  array is iterated. Any other non-array (objects included) is a `RENDER_ERROR` and the loop
  renders nothing.
- Each iteration renders in a fresh copy of the enclosing variables with `name` bound to the item,
  `name_index` bound to its 0-based index (the legacy `item_index` form, named after the iterator),
  and `loop` = `{index, index0, first, last, length}` (`index` 1-based). An inner loop's `loop`
  shadows the outer one; there is no parent access. After the loop, the previous values of `name`,
  `name_index`, and `loop` (including a host variable called `loop`) are visible again. An
  iterator named `loop` loses to the loop object, because upstream binds `loop` after the
  iterator: `{% for loop in items %}{{ loop }}` prints the loop values, while `loop_index` still
  counts (`vulcan/loops/iterator-named-loop` in `fixtures/vulcan.json`).
- Iteration output: drop each iteration's leading spaces/tabs and one line break (the opening
  tag's), drop iterations that rendered empty (they create no separator), end every kept iteration
  but the last with a line break if it lacks one, and remove the last one's trailing spaces/tabs
  and one line break. Extra blank lines inside the body survive.

### 4.8 Filters and their argument syntax

`value | name`, `value | name:args`, chained left to right. Argument forms:

- `name:arg` and comma-separated `name:a,b`; `name:(a, b)` with parentheses.
- A quoted string followed by `:` and more quoted strings is one argument: `replace:"old":"new"`.
  Inside parentheses each comma-separated pair is one argument: `replace:("a":"b","c":"d")`.
- Unquoted forms kept as literal text: `split:/`, `split:*`, bracket classes `split:[0-9]`,
  colon ranges `slice:7:10`, `nth:2n`, `nth:n+3`, and arrow expressions `map:item => item.name`
  (taken up to the next `|` or closing delimiter, with string quotes preserved).
- A backslash starts an escaped argument (`join:\n`, `\"`, `\,`, `\|`), read up to the next `|`,
  `%`, `}`, or `)`.
- An unquoted identifier argument is evaluated as a variable first; if it is `undefined` it stands
  for its own text. So `date:YYYY-MM-DD` and `callout:info` work, and `date:fmt` uses the variable
  `fmt` when one exists.

Upstream then re-serializes the evaluated arguments into one parameter string (joined by `,`,
strings quoted unless already quoted, arrow-shaped, or matching `[\w.:+\-*/]+`), and filters parse
that string. Vulcan's filters take typed arguments, but where the serialized form is observable
(an argument value containing a comma or quote) they must agree with upstream. Filter semantics
themselves are KNP.3: each is a port of its upstream source, reading the parameter string with
upstream's own helpers (`knap/filters/params.rs`), so quoting and splitting agree even where they
are surprising. Filters that upstream makes return JSON text (`split`, `map` with an arrow,
`wikilink`, `merge`, …) return the same text, and the next filter or loop reads it back (§3).
Known divergences: strings split or reversed by UTF-16 code unit in JavaScript work by character
(a Rust string cannot hold half a surrogate pair), and `sort` treats two missing values, or a
`NaN` difference, as equal, where JavaScript's comparator is inconsistent and its result depends
on the sort algorithm. `sort` serializes objects on every comparison, as upstream's does, without
charging for it; the work is bounded by the entry count `max_operations` allows (measured in
review).

Regular expressions (`replace:"/…/flags":"…"`, `split:/…/`) are JavaScript regexes. KNP.3 runs
them (`knap/filters/regex.rs`) on the `regex` crate, in linear time, when a pattern has neither
look-around nor backreferences, and otherwise on `fancy-regex`, which has them. Patterns are
translated where the dialects differ: `\d`, `\w`, and `\b` are ASCII, `.` excludes every line
terminator, `[]` and `[^]` keep their JavaScript meaning, and `\/` and `\0` are JavaScript escapes.
An invalid pattern is upstream's `INVALID_FILTER_INPUT` warning; a valid one Vulcan cannot run
(the sticky flag `y`, `\c` escapes, look-behind of variable length, whose work fancy-regex's limit
does not count) fails with `FILTER_ERROR`, never a literal match. On the backtracking engine a
limit turns a catastrophic pattern into `FILTER_ERROR` instead of a hung render. fancy-regex also
does work at every start position that this limit does not count (a look-around body or a `.*`
handed to the `regex` crate), so any unanchored search on it can be quadratic in the text. A
pattern that needs it (look-around of any kind, backreferences) therefore searches at most
32 KiB of text, a constant; on a larger text the filter fails with `FILTER_ERROR`, "a pattern with
look-around or backreferences runs on at most 32 KiB of text". This is a divergence from upstream,
whose JavaScript engine searches any length. Within the limit each search is charged for the
quadratic work it may have done (positions tried times bytes remaining, at 1/64 of the rate of
linear work, at most n²/16384 operations over a whole `replace`), so a loop cannot repeat a
search for longer than the operation budget allows; when that charge exhausts the budget, the
`LIMIT_EXCEEDED` error names the pattern kind and the text's size and says to raise
`[data_templates] max_operations` or shorten the text. Patterns the `regex` crate runs, `\b`
included, have neither limit. The built-in patterns are all written for the linear engine except
`number_format`'s thousands separator, which only sees the digits of one number. Replacement
patterns (`$1`, `$&`, `$<name>`, `` $` ``, `$'`) expand as JavaScript's `GetSubstitution`.
Upstream's `allowRegex: false` (literal `split`, no regex `replace`) is the mode for untrusted
templates.

**Unknown filters** pass the value's text form (§3) through *and* add an `UNKNOWN_FILTER` error:
the output still renders. Vulcan's "never silent passthrough" rule is met because the error is always
reported; a caller that requires success checks `errors`.

### 4.9 `set` and scope

`{% set name = expr %}` evaluates the full expression (filters and `??` included) and writes `name`
into the current scope. The name is one identifier token, so `set a.b = 1` defines the key `"a.b"`.
Scope: at the top level and inside `if` branches, an assignment is visible to everything after it;
inside a `for` body it lasts for the rest of that iteration only and is gone in the next iteration
and after the loop. Upstream writes top-level assignments into the caller's variables object;
Vulcan renders on its own copy, which the fixtures (fresh variables per case) cannot tell apart.

### 4.10 Comments

`{# … #}` may span lines, ends at the first `#}`, and does not nest; an unclosed comment is a
`PARSE_ERROR`. The comment is removed and nothing else: surrounding spaces and line breaks stay (a
comment alone on a line leaves the line blank), and the text on both sides is joined before
whitespace control applies. Expressions inside are not evaluated. An Obsidian `%% … %%` comment in
the output comes from the `comment` filter.

### 4.11 Whitespace

- Print tags preserve the whitespace around them.
- The opening tag of an `if`, `for`, or `set` removes the leading spaces/tabs and one line break
  of the next output after it: the block's own output when it is not empty (the chosen branch, or
  the joined loop iterations), otherwise the next text, or the next non-empty print or block output.
  A false `if` without an `else`, an empty loop, or a `set` therefore swallows the line break after
  it, while a block that renders something leaves the text after its closing tag untouched. `-%}`
  means the same as `%}`.
- Closing and branch tags (`elseif`, `else`, `endif`, `endfor`) trim nothing after them. A
  standalone `elseif`, `else`, or `endif` (followed by a line break or the end of input) instead
  removes the line break and trailing spaces/tabs before it in its branch, so an `if` written one
  tag per line leaves no blank lines. Loops get the same effect from the iteration rules of §4.7.
- `{{-`, `-}}`, and `{%-` are **not** supported: upstream reports `Unexpected character '-'` as a
  `PARSE_ERROR`. Vulcan matches rather than adding Jinja-style trimming.
- Default rendering does not trim the output (`trimOutput` is off unless a host asks). Trimming
  regexes accept `\r\n` as a line break.

### 4.12 Errors, warnings, and their order

Error codes: `PARSE_ERROR`, `UNKNOWN_FILTER`, `INVALID_FILTER_ARGUMENTS`, `RESOLVE_ERROR`,
`FILTER_ERROR`, `LIMIT_EXCEEDED`, `RENDER_ERROR`. Warning codes: `INVALID_FILTER_INPUT`,
`FILTER_WARNING`, each with the reporting filter's name.

- **Parse errors** stop everything: the output is empty and the result lists every parse error.
  The parser recovers to report several (an unclosed tag, a stray `endif`).
- Otherwise the result lists **validation errors first**, then **render errors** in evaluation
  order. Validation reports `UNKNOWN_FILTER` and `INVALID_FILTER_ARGUMENTS` for literal arguments
  before rendering, walking each chain from its outermost filter inward (`x | a | b` reports `b`
  before `a`). Arguments that depend on variables are validated when the filter runs and fail as
  render errors.
- A failing `{{ }}`, `if`, `for`, or `set` contributes nothing and rendering continues.
- `FILTER_ERROR`: a filter failed. `RESOLVE_ERROR`: a host resolver failed (Vulcan defines none
  before KNP.5). `LIMIT_EXCEEDED`: the output becomes empty and the error is appended to those
  already collected.
- Warnings keep non-fatal filter fallbacks (`calc` on non-numbers returns the input) and are
  deduplicated per render by code, filter, line, column, and message.
- Positions are 1-based lines and columns, columns in UTF-16 code units; filter diagnostics point at
  the filter name. Format 1 does not compare positions or messages. Vulcan's JSON reports keep line
  and column with the same meaning so messages can be checked against upstream's tools, and keep
  upstream's codes verbatim (§6).

Vulcan adds one code before KNP.5: the HTML cleanup filters of the standard preset (`strip_tags`,
`remove_tags`, `replace_tags`, `strip_attr`, `remove_attr`) fail with `UNSUPPORTED_FILTER` instead
of being treated as unknown, so templates that use them never render with markup left in
(roadmap KNP.3, bullet 3). `html_to_json` and `remove_html` are not in the standard preset (they
need a DOM) and stay unknown filters until KNP.5 registers them.

### 4.13 Limits

Upstream's defaults: 1,000,000 template characters, 5,000,000 output characters, 5,000,000
characters per value, 100,000 operations, nesting depth 100 (at most 256). Exceeding one yields
`LIMIT_EXCEEDED` with empty output. Accounting is outside the portable corpus; Vulcan
(`knap::Limits`) uses the same defaults and code and counts operations where upstream does (a step
per node, expression, loop iteration, and value entry checked), so the same `max_operations` stops
the same templates (checked in `knap/tests.rs`). Lengths count UTF-16 code units. Loop iterations
are bounded by `max_operations` and the joined loop output by `max_output_length`. The `template`
filter needs no recursion bound of its own: upstream's substitutes `${path}` in a string and never
renders a nested template, so KNP.3 bounds it like any filter, through `FilterContext::check_value`
(`max_value_length`, `max_depth`). Every filter is charged for reading its input and for the
result it builds, and charges a step per match, entry, and comparison; strings a filter builds
from parts grow through a builder checked against `max_value_length` as they grow, so a wide
pretty table, a deep blockquote, or a replacement that multiplies its input fails at the limit
instead of past it (`knap/hostile.rs`). Limits are configurable per vault (§6) and never unbounded.

Invalid limits (below 1, above JavaScript's safe integers, or `max_depth` above 256) behave as
upstream's do: upstream's `parse` catches its own `resolveLimits` error, so `render` returns an
empty output with one `LIMIT_EXCEEDED` error ("Invalid maxDepth limit") rather than throwing, and
Vulcan's render does the same. Configuration is the better place to catch them: KNP.4's
`[data_templates]` section should reject such values as configuration errors, so a render never
sees them.

Vulcan bounds two costs upstream leaves to its host, because a daemon renders untrusted
templates and data on small worker stacks:

- **Parsing.** Left-deep chains (`??`, `|`, `or`, `and`, `.name`, `[expr]`) nest without
  recursing; the parser stops a chain once it is longer than `max_depth`, which would fail the
  depth check anyway, and expression trees drop iteratively. Joining `{{ First name }}` is one pass
  over the tokens, not a rewrite of the token array per tag. The output length is tracked as it
  grows, not recounted.
- **Work on large strings.** Strings are shared (`Arc<str>`), so reading, assigning, iterating
  over, or passing a string to a filter copies nothing and costs only upstream's steps. Work
  proportional to a string's length charges one operation per 256 bytes on top of them: indexing
  it or reading its `length`, comparing, converting, searching, parsing, or serializing it, and a
  filter's scan of its input and construction of its result. An operator that stringifies or
  scans a collection charges the collection's entries. The size check of a value sums string
  lengths in bytes, which costs nothing, and counts UTF-16 code units (charged) only when that
  sum passes `max_value_length`. Templates over small values count exactly as upstream's do; a
  page read 25 times renders as it does upstream, while a loop that searches a 4 MB page 10,000
  times runs out of operations instead of running for minutes (`knap/hostile.rs`). The remaining
  divergence: a template that does length-proportional work on a large string many times, such
  as comparing a 1 MB page in a loop of 400 iterations, fails with `LIMIT_EXCEEDED` where
  upstream renders it.

### 4.14 Date filters

`date`, `date_modify`, and `duration` are upstream's filters over dayjs 1.11 (with the
`customParseFormat`, `advancedFormat`, `isoWeek`, `weekOfYear`, and `duration` plugins) on V8's
`Date`. Vulcan ports that stack (`knap/filters/date.rs`) rather than mapping it onto Vulcan's
Dataview or Templater date formats, whose tokens and parsing differ.

- **Time zone.** Local time is the render's zone, `Engine::with_time_zone` (the system zone by
  default; the conformance harness renders in UTC unless a `vulcan.json` case names a
  `time_zone`). Conversions go through jiff: a local time in a DST gap moves forward by the gap
  and an ambiguous one takes the earlier instant, as V8 resolves them. `now` and the fields a
  strict input format leaves out read `Engine::with_now` (the render's start by default).
- **Parsing.** A string dayjs reads itself (`YYYY[-/]M[-/]D[T ]h:m:s.ms`, no trailing `Z`) is
  local time, with the `Date` constructor's overflow (`2024-00-10` is 2023-12-10, day `00` the
  previous month's last) and years 0–99 as 1900–1999. Anything else is `new Date(string)`, a port
  of V8's date parser: the specification's ISO form (date-only UTC, offsets, `24:00`, extended
  years) and V8's legacy rules (`12/01/2024`, `Dec 1, 2024 10:30 PM`,
  `Sun, 01 Dec 2024 10:00:00 GMT`, `June 5` in 2001). An input format parses strictly: fields are
  read as dayjs reads them and the result must format back to the input; `L`-style localized
  tokens make it invalid, as the English locale has no formats.
- **Formatting.** dayjs's two passes: `advancedFormat` (`Q`, `Do`, `w`, `W`, `GGGG`, `k`, `X`,
  `x`), then the core tokens, English names, offsets rounded to a quarter hour as `utcOffset()`
  rounds them. `gggg`, `z`, and `zzz` fail with `FILTER_ERROR`, as upstream's plugins that would
  define them are not loaded.
- **Arithmetic.** `date_modify` adds months and years by local field (clamping the day), days
  and weeks by local date, and hours, minutes, and seconds in elapsed time, then formats
  `YYYY-MM-DD`. Units dayjs does not know (`quarter`, `D`, `ms`, misspellings) add milliseconds,
  as upstream's do. `duration` reads ISO 8601 durations (a year is 365 days, a month 30) or whole
  seconds and formats whole hours, minutes, and seconds, negative parts keeping their sign.

Fixtures in `vulcan.json` cover every token in UTC, half-hour, 45-minute, and DST zones, ISO
week 53, DST gaps and folds (New York, Lord Howe), strict formats, invalid input, and the legacy
forms. Known divergences: V8's parser is ported, its locale is not (English only, as upstream
runs); offsets before 1900 keep their seconds, where V8 drops them; dates beyond jiff's range
(years beyond ±9999) are `Invalid Date`, where JavaScript allows ±275760. The conformance harness
fixes the clock as well as the zone, so no case depends on the day it runs.

## 5. Web Clipper template fields (for KNP.5)

A Web Clipper template export (`<name>-clipper.json`, tab-indented JSON) has these fields, in
this order:

| Field | Meaning | Notes |
|---|---|---|
| `schemaVersion` | `"0.1.0"` | The only version at the pin. |
| `name` | template name | required |
| `behavior` | `create`, `append-specific`, `append-daily`, `prepend-specific`, `prepend-daily`, or `overwrite` | required |
| `noteContentFormat` | the body template (Knap) | required |
| `properties` | array of `{name, value, type}`; `value` is a Knap template; `type` is `text`, `multitext`, `number`, `checkbox`, `date`, or `datetime` (absent means `text`) | required |
| `triggers` | array of strings: a URL prefix, a `/regex/`, or `schema:@Type`, `schema:@Type.key`, `schema:@Type.key=value` | optional |
| `noteNameFormat` | the note name template (Knap) | required unless `behavior` is a daily one, where it is omitted |
| `path` | destination folder | required unless `behavior` is a daily one, where it is omitted |
| `context` | the interpreter's context template | optional; present only when set |

Web Clipper's own import validation requires `name`, `behavior`, `properties`, and
`noteContentFormat`, plus `noteNameFormat` and `path` for non-daily behaviors. The stored template's
`id` and `vault` are never exported.

Variables a clip supplies (stored under `{{name}}`-wrapped keys, which is why §4.2 tries them
first): `author`, `content`, `contentHtml`, `date`, `time`, `description`, `domain`, `favicon`,
`fullHtml`, `highlights`, `image`, `language`, `noteName`, `published`, `selection`,
`selectionHtml`, `site`, `title`, `url`, `words`; `meta:name:<name>` and `meta:property:<property>`
from `<meta>` tags; `schema:…` paths into schema.org data; `selector:…` and `selectorHtml:…` CSS
selector queries; and interpreter prompt variables written as a quoted prompt (`{{"…"}}`). A
headless clip can supply the metadata and content variables from a fetched page, can evaluate
`schema:`, `meta:`, and (over the fetched HTML) `selector:` variables, and reports prompt variables,
`selection`/`selectionHtml`, `highlights`, and browser-only behaviors as diagnostics (KNP.5,
bullet 1).

## 6. Surface audit

The OBS rule applies (`docs/design/obsidian-plugins.md`): commands, configuration, JSON, daemon
routes, MCP tools, and skills use Vulcan capability names. "Knap" names the language, where a
user must know which language a template is written in; "Web Clipper" appears only where its
format is selected and in provenance and diagnostics.

**Accepted (Eric, 2027-01-01):** the names below. The capability is **data templates**: a template that renders data it is given into Markdown. It
is distinct from note templates (`vulcan template`, Templater semantics, vault context) and from
capture formats (QuickAdd).

| Surface | Proposal | Why |
|---|---|---|
| Rust | `vulcan_core::knap` for the language (tokenizer, parser, evaluator, filters); reusable render-and-write workflows in `vulcan-app` under a `data_templates` module. | A language module is named for its language, like `dql`; the workflow is a capability. |
| CLI, render (KNP.4) | `vulcan data-template render <TEMPLATE> [--data FILE\|-]`, printing Markdown; `--output json` gives the report below. `vulcan data-template check <TEMPLATE>` parses and validates filters, and may report unknown variables as lint. | `vulcan render` already renders Markdown in the terminal; `vulcan template` is Templater's surface, and Knap is not a third note-template system. |
| CLI, note creation (KNP.4) | `vulcan note create <PATH> --data-template <TEMPLATE> --data FILE\|-`, beside the existing `--template`, through the existing create workflow (`--dry-run`, `--no-commit`, permissions). | Creation stays in one workflow. |
| CLI, import (KNP.5) | `vulcan data-template import --format web-clipper <FILE>…`, writing vault-local data templates and reporting unsupported fields. | The plugin name selects a format, like `--format waypoint`. |
| CLI, clip (KNP.5) | `vulcan web clip <URL> --data-template <NAME>` (the `net` permission), then the inbox or note-create workflow. | `web` owns explicit network commands. |
| Config | `[data_templates]`: `folder` (where named templates live), `max_output_length`, `max_operations`, `max_depth`, `allow_regex` (default `true`, as upstream). No `[knap]` or `[web_clipper]` section. | Capability names; the limits are §4.13's. |
| Template files | A data template is any file; `.knap.md` and `.knap` (upstream's editor grammars) are the conventional extensions. | Open question below. |
| JSON report | `{"language": "knap", "language_commit": "<pin>", "output": "…", "errors": [{"code", "message", "line", "column"}], "warnings": [{"code", "filter", "message", "line", "column"}]}`; codes are upstream's, verbatim, plus `UNSUPPORTED_FILTER` and, in KNP.5, `UNSUPPORTED_VARIABLE`. Imported templates record `imported_from: "web-clipper"` as provenance. | Codes match upstream's documentation and the fixtures directly. |
| `vulcan run`, MCP (KNP.4) | Only for a concrete workflow: a pure render function in the JS API at the `strict` tier (it reads nothing), and an MCP tool `data_template_render` only if an agent workflow needs it. Same limits and report. | ROADMAP KNP.4, bullet 2. |
| Skills | Extend `templates-and-capture` (render, note creation, import) and `web-research` (clip); no new skill. | A separate skill would not have a discriminating trigger. |
| Routes (KNP.6) | A route names a data template for body and frontmatter (`data_template = "…"`); connectors document their data object. | Capability name in route config. |

Open questions for the reviewer:

1. **Indexing template files.** A `.knap.md` file in the vault is indexed as a note, and its
   `{{ }}` and `{% %}` text becomes noise in search, links, and tasks. KNP.4 should either skip
   `*.knap.md` and the `[data_templates] folder` in the scan (as diagnostics-free template files),
   or decide that they stay ordinary notes like Templater's templates do today.
2. **String lengths.** Matching upstream means UTF-16 code units for `length`, `slice`, `truncate`,
   and columns. Recommended for compatibility; the alternative (Unicode scalar values) would fail
   any future fixture with astral characters.
3. **Object identity in `==`.** Recommended as in §4.5; a structural comparison would be simpler
   but disagrees with upstream for two equal objects.

**Decided by the reviewer (KNP.1 review, confirmed in the KNP.4 review, 2027-01-02):**

1. **Indexing template files:** deferred to KNP.4 in the KNP.1 review; the KNP.4 review accepted
   the broader rule: skip them. Discovery leaves out `*.knap.md` and `*.knap` anywhere in the
   vault, and every file in the `[data_templates] folder`
   (`vulcan_core::data_templates::is_data_template_path`), so they never reach search, links,
   tasks, or diagnostics. Commands read them by path or by name.
2. **String lengths:** UTF-16 code units (yes), as KNP.2 implements.
3. **Object identity in `==`:** identity, as in §4.5 (yes), as KNP.2 implements.

The surfaces as built:

- `vulcan data-template render|check` and `note create --data-template --data` as the table
  names them. The render and check reports add `template`, the path the command read, to the
  report above. `note create` also gained `--dry-run`, for every kind of creation, which the
  creation workflow did not have.
- `[data_templates]` as named; invalid limits are configuration diagnostics (and `config set`
  refuses them), so a render never meets them.
- `vulcan run`: `vulcan.dataTemplate.render(template, data)` in the `vulcan` namespace, at every
  tier, under the vault's limits, returning the report.
- **MCP: no `data_template_render` tool.** No agent workflow needs one yet: an agent over MCP
  renders nothing a script could not, the tool would only echo its arguments back as Markdown,
  and creating a note from data already works with `note_create` and content the agent composed.
  KNP.5 (clip) and KNP.6 (routes) render inside their own workflows and do not need it either.
  Add it when a workflow appears that needs the server's limits and diagnostics over MCP.
