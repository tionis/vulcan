# Bases plugin view types

Obsidian plugins add their own Bases view types: Bases Chart Views
(`chart-bar`, `chart-line`, `chart-area`, `chart-pie`, `chart-radar`,
`chart-scatter`, `chart-ai`), TaskNotes (`tasknotesTaskList`,
`tasknotesKanban`, `tasknotesCalendar`, `tasknotesMiniCalendar`),
calendar-bases (`calendar`), canvas-bases (`canvas-bases`), and others. Each
stores its options as extra keys on the view. This contract says how Vulcan
reads, edits, and presents such views.

## 1. Evaluation never drops a view

- A view whose type Vulcan has no renderer for is evaluated like a table:
  filters, `sort`, `limit`, `groupBy`, and formulas apply as usual. The
  evaluated view keeps `view_type` as written and sets
  `rendered_as: "table"`.
- One diagnostic with severity `info` says so (`view type ``x`` is not built
  into Vulcan; its rows are shown as a table`). Diagnostics carry a
  `severity` of `info` or `warning`; info notes are left out of rendered
  pages and embeds.
- Every view key Vulcan does not interpret is returned unchanged in
  `plugin_config`. On a `table` view an unknown key is still reported as a
  warning, since there it is most likely a typo; on any other type the
  plugin owns its keys and they are not reported.
- Interpreted keys: `name`, `type`, `filters`, `sort`, `limit`, `formulas`,
  `order`, `groupBy`. A view's `filters` may also be a single expression
  string.
- A view whose type has an adapter (§3) carries the adapter's output
  instead, for charts `rendered_as: "chart"` and `chart`, with no info
  note.

## 2. Edits keep what they do not touch

`bases view-add`, `view-edit`, `view-rename`, and `view-delete` edit the
YAML tree of the file in place and change only the keys the edit names.
Plugin keys, quoted keys such as `"aggregate:note.grade"`, other views,
top-level `formulas` and `properties` (including fields Vulcan does not
read), and key order are written back as read. Comments and quoting style are
not kept, as with Obsidian's own writes. Rewritten keys use Obsidian's forms:
`filters: {and: [...]}`, `sort: [{property, direction: ASC|DESC}]`,
`groupBy: {property, direction}`.

Plugin options are written with `--set key=value` on `view-add` and
`view-edit` (the value is read as YAML, so `y=[file.name]` is a list) and
removed with `--unset key`; `--type` sets the view type. They refuse the keys
Vulcan interprets, which have their own options.

`bases create` reads only the chosen view's filters, so it works the same
whichever type the view has.

## 3. View-type adapters

An adapter is hand-written Rust in `vulcan-core` that interprets one plugin
family's view keys. Vulcan does not read plugin JavaScript, and there are no
declarative mapping files: the families differ in semantics more than in key
names, and a wrong mapping would give confidently wrong numbers. A family
without an adapter gets the table fallback of §1.

Adapters:

| View types | Adapter | Output |
|---|---|---|
| `chart-bar`, `chart-line`, `chart-area`, `chart-pie`, `chart-radar`, `chart-scatter` | Bases Chart Views 1.3.x | `chart` |
| `tasknotesTaskList`, `tasknotesKanban` | built in (TaskNotes) | rows |

`chart-ai` stores a raw ECharts option (`echarts-option`) and no query
semantics; it stays a table.

## 4. Chart semantics (Bases Chart Views 1.3.1)

Read from the plugin source at tag 1.3.1 (`src/dataCharts/`,
`src/utils/utils.ts`).

### Keys

- `x`: one property id (`note.*`, `file.*`, `formula.*`). Without it the chart
  is empty.
- `y`: a list of property ids; non-ids and duplicates are dropped. When `y`
  is not a list, the view's `order` columns are the measures (legacy charts).
  Each measure is its own chart, except radar, which overlays them.
- `aggregate:<property id>`: `None|Sum|Average|Count|Min|Max`. When absent
  or invalid: `Sum`, except scatter: `None`.
- `x-date-grouping: {property, unit}`, unit `exact|day|week|month|year`. It
  applies only when `property` equals `x` and X is a date axis; otherwise it
  is ignored (a stale grouping is common).
- `x-date-gaps: {property, enabled}`: fill empty date buckets (bar, line,
  area, scatter) with gaps (null), when `property` equals `x`. At most 10,000
  periods.
- `min-y-override`, `max-y-override`: strings read as numbers; empty is unset.
- bar: `bar-layout` `grouped` (default) | `stacked` | `percent`;
  `show-percentages` formats labels only.
- pie: `ignore-null` (default true) drops slices named `''`, `null`,
  `undefined`; `show-percentages`.
- line: `null-handling` `"Leave gap"` (default) | `"Fill with 0"`.
- area: always stacked.
- scatter: `label-property`.
- radar: `radar-scale` `shared` (default) | `category`; `show-fill`.
- Presentation only, kept but not interpreted: `color-palette`,
  `group-colors`, `sync-y-axes`, `show-labels`, `show-fill`.

### Data

- **Rows** are the view's evaluated rows in their sorted order.
- **X values**: a list explodes into one X per element (an entry counts once
  per element; with date grouping, once per bucket). A null or unparseable X
  drops the entry. `file.folder == ""` is `/`. Labels are the value's text:
  numbers in their shortest form, wikilinks as their link text.
- **X order**: first appearance across the sorted rows. Date-bucket labels
  sort as strings, descending when the view sorts X descending.
- **Axis**: date-grouped X is a category axis. Otherwise `file.ctime` and
  `file.mtime` give a time axis, `file.size` a value axis, other `file.*` a
  category axis; for `note.*` the `.obsidian/types.json` type decides:
  `datetime` is time, `number` is value, anything else (including `date`)
  category.
- **Dates**: strict ISO `YYYY-MM-DD[THH:MM[:SS[.fff]][zone]]`; numbers only for
  `file.ctime`/`file.mtime` (milliseconds). A date without a zone keeps its
  calendar day; a zoned one is converted to the vault time zone. Buckets:
  day `YYYY-MM-DD`, week the Monday `YYYY-MM-DD`, month `YYYY-MM`, year
  `YYYY`.
- **Measures**: `Count` counts entries whose value is not null, of any type.
  The others take numbers (or strings that parse as numbers) and drop
  anything else before bucketing; `Average` divides by the count of numeric
  values. `None`, outside scatter, keeps a single value and sums several.
- **Series** come only from the view's `groupBy`, in group order. Labels are
  the group value's text, `(Empty)` for an empty one, `All files` when the
  view is not grouped; a repeated label gets ` (2)`.
- `percent` bars show each value as a share of the X total across series
  (0 when the total is 0). `chart` keeps the raw values so the numbers stay
  readable; renderers compute the shares.
- Pie: X is the slice, the measure its value; grouped slices are named
  `<group> · <x>`.
- Scatter: every row is a point (numeric or time X), labelled by
  `label-property`.
- Radar: X values are the spokes, keeping those with a finite value; each
  measure and series pair is one polygon.

### Output

`BasesEvaluatedView.chart` (JSON `chart`):

```json
{
  "kind": "bar",
  "x": {"property": "note.completedDate", "display_name": "Completed",
        "axis": "category", "date_unit": "month"},
  "layout": "grouped",
  "y_min": 0, "y_max": null,
  "measures": [{
    "property": "file.name", "display_name": "Tasks", "aggregation": "count",
    "categories": ["2026-09", "2026-10"],
    "series": [{"name": "All files", "values": [12, 30]}]
  }]
}
```

Values line up with `categories`; a gap is `null`. Scatter series carry
`points` (`{x, y, label, path}`) instead. Chart problems (no `x`, a bad
override) are `warning` diagnostics on the view; the rows are still returned.

## 5. Rendering

- HTML (`note get --mode html`, embedded `![[x.base#View]]`, static sites
  and exports): a server-side SVG written by Vulcan (bar, stacked and
  percent bar, line, area, pie, scatter, radar). No chart library is
  vendored and no script runs, so pages stay static and portable.
- Markdown, the CLI, and the TUI: a text chart with Unicode bars per category
  and series, followed by the table of rows.
