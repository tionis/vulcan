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
| `chart-bar`, `chart-line`, `chart-area`, `chart-pie`, `chart-radar`, `chart-scatter` | Bases Chart Views 1.3.x (§4) | `chart` |
| `chart-ai` | Bases Chart Views 1.3.x, stored ECharts option (§4.1) | `chart` |
| `chart` | Charts for Bases 0.9.x (§4.2) | `chart` |
| `agate` | Agate 0.7.x, Vega-Lite subset (§4.3) | `chart` |
| `tasknotesTaskList`, `tasknotesKanban` | built in (TaskNotes) | rows |

Every chart adapter reads its plugin's keys into one chart description that
is computed the same way (§4 Data). When a view's chart uses something Vulcan
cannot draw, the view is shown as a table (`rendered_as: "table"`) with an
`info` diagnostic naming what it uses.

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
- `color-palette`: `auto` (default; unknown names too), `colorful`, `earth`,
  `coastal`, and the sequential `gray`, `blue`, `green`, `yellow`, `purple`,
  `teal`, `orange`, `pink`, `red`; eight colours each, the plugin's light
  variants, taken in series order (an ungrouped pie by slice). They come
  back as `chart.palette`.
- `group-colors: {version: 1, overrides: {<key>: {type, value}}}`: a colour
  per group, keyed by the plugin's encoded group value (`["String","Work"]`,
  `["Null"]` for no value). `preset` takes that palette's first colour,
  `custom` a hex colour. They come back as `chart.series_colors` by series
  name and win over the palette.
- Presentation only, kept but not interpreted: `sync-y-axes`,
  `show-labels`, `show-fill`.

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

Values line up with `categories`; a gap is `null`. Each series also carries
`paths`, the notes behind each value, lined up the same way. Scatter series
carry `points` (`{x, y, label, path}`) instead. `palette`, `series_colors`
(by series name), and `horizontal` (bars drawn left to right) appear when
set. Chart problems (no `x`, a bad override) are `warning` diagnostics on the
view; the rows are still returned.

### 4.1 `chart-ai` (stored ECharts option)

The view's `echarts-option` mapping is drawn as stored, as the plugin draws
it: the base's rows are not used. Read: `series` of one type, `bar`, `line`
(`areaStyle` makes it an area), `pie`, or `scatter`; categories from the
category axis's `data` (a `yAxis` of type `category` makes bars horizontal);
values as numbers, `{value}` objects, or `null`; pie slices `{name, value}`;
scatter points `[x, y]`; `stack` on any series stacks; the value axis's
`name`, `min`, and `max`; `color` (a list) as the palette and a series' or
slice's `itemStyle.color`. A `dataset`, series of mixed types, or other
series types are not drawn (table and `info`). A view without
`echarts-option` warns and shows no chart.

### 4.2 Charts for Bases 0.9.x (`chart`)

Read from the plugin source at 0.9.2 (`src/ui/chart/`).

- `xAxis`: X, default `file.name`; a bare name means `note.<name>`. X is
  always a category axis, labelled with the value's whole text (lists are
  not exploded). A row without an X value takes its file name.
- Measures: every `order` column (bare names mean `note.<name>`), each its
  own chart; `y` is not used, nor is the view's `groupBy`.
- Numbers are read as the plugin reads them: a number as is, anything else
  from the characters `0-9 . -` in its text, as `parseFloat` (`5 kg` is 5,
  `$1,234` is 1234, `2026-05-16` is 2026); booleans and nulls have none.
- `aggregation`: `none` (default) gives one category per row in row order,
  repeated labels kept; `sum` gives one category per distinct label in
  first-appearance order. Every row's label is a category; a category with
  no number is a gap.
- `seriesBy` (only with `sum`): series by that property's value, `No value`
  when empty. Without it each chart has one series named after its measure.
- `chartType`: `bar` (default) or `line`; `line` with `lineArea` `fill` or
  `gradient` is an area chart. Bars are always grouped.
- `yMin` (missing or unreadable: 0) and `yMax` (missing: the data).
- `colors`: CSS colours in series order; `var(--color-red)` and the other
  Obsidian theme colours as the default light theme draws them. Without it,
  one series takes the accent colour and several the theme's red, orange,
  yellow, green, cyan, blue, purple, pink.
- Presentation only, kept but not interpreted: `barWidth`, `lineSmooth`,
  `lineWidth`, `showPoints`, `connectZeros`, `showLabels`, grid line, axis
  label, legend, and reference line options.

### 4.3 Agate 0.7.x (`agate`, Vega-Lite)

Read from the plugin source at 0.7.2. The view holds a Vega-Lite spec: the
file `specFile` names (a vault path, else the one indexed file of that name;
the caller's read permission applies, and an unreadable file is a `warning`)
or `spec`, as JSON or YAML text or as a mapping. Fields name base properties
as Agate's rows nest them (`note.status`, `file.name`, `formula.x`; `group`
is the view's group).

Read: one `mark` (`bar`, `line`, `area`, `arc`, `point`, `circle`, `square`),
or a `layer` whose first bar, line, area, or arc layer is the chart (points
over a line are decoration); `x` and `y`, with the category on `y` when the
other is aggregated or quantitative (horizontal bars); `arc` takes `theta` as
the measure and `color` as the category; axis types `nominal`/`ordinal`
(category), `quantitative` (value), `temporal` (time) with `timeUnit`
`yearmonthdate`, `yearweek`, `yearmonth`, `year` as date buckets; aggregates
`count` (of rows when it has no field), `sum`, `mean`/`average`, `min`,
`max` (none: points for a scatter, a sum per category otherwise); a `color`
field as series; bars with a colour stack unless `stack` is `null`/`false`
or an `xOffset` groups them, and `stack: "normalize"` is a percent layout;
a measure `scale.domain` as the Y range; `sort` (`-x`/`-y` by value
descending, `x`/`y` ascending, `ascending`/`descending` by label, `null` row
order; nominal axes default to label order); encoding `title`s; `filter`
transforms are ignored. Lists read as one label. Colours are Agate's default
theme palette. Anything else (full Vega, `facet`/`repeat`/`concat`, other
transforms, other marks or time units, fields that are not base properties)
is not drawn (table and `info`).

## 5. Rendering

- HTML (`note get --mode html`, embedded `![[x.base#View]]`, static sites
  and exports): a server-side SVG written by Vulcan (bar, stacked and
  percent bar, horizontal bar, line, area, pie, scatter, radar) in the
  chart's palette. Every mark's tooltip gives its value and names the notes
  behind it (five, then a count); a mark that stands for one note links to
  it where the page knows the note's URL (static sites). The plugins open a
  list of the notes on click instead, which a static page cannot. No chart
  library is vendored and no script runs, so pages stay static and portable.
- Markdown, the CLI, and the TUI: a text chart with Unicode bars per category
  and series (line and area charts first show a sparkline per series;
  scatter charts plot their points on a character grid), followed by the
  table of rows.
