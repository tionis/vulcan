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
| `tasknotesCalendar`, `tasknotesMiniCalendar` | TaskNotes 5.1 calendars (§6) | `calendar` |
| `calendar` | Calendar Bases 0.2.x (§6) | `calendar` |
| `canvas-bases` | Canvas Bases 0.1.x (§7) | `canvas` |
| `tasknotesTaskList`, `tasknotesKanban` | built in (TaskNotes) | rows |

Every chart adapter reads its plugin's keys into one chart description that
is computed the same way (§4 Data). When a view's chart uses something Vulcan
cannot draw, the view is shown as a table (`rendered_as: "table"`) with an
`info` diagnostic naming what it uses.

Notes an adapter reads beyond the view's rows (pinned notes, the TaskNotes
tasks that block, depend on, or are subtasks of a card, daily notes with
timeblocks, and occurrence notes) are looked up among every note the caller
may read, whatever the view's filters select. An unguarded evaluation
without a cache has only the rows to look in.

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
- radar: `radar-scale` `shared` (default) | `category`; `show-fill`
  (default true) fills polygons faintly; several measures are told apart by
  solid, dashed, and dotted outlines.
- `color-palette`: `auto` (default; unknown names too), `colorful`, `earth`,
  `coastal`, and the sequential `gray`, `blue`, `green`, `yellow`, `purple`,
  `teal`, `orange`, `pink`, `red`; eight colours each, taken in series
  order (an ungrouped pie by slice). The light variants come back as
  `chart.palette`, the dark ones as `chart.dark_palette`.
- `group-colors: {version: 1, overrides: {<key>: {type, value}}}`: a colour
  per group, keyed by the plugin's encoded group value (`["String","Work"]`,
  `["Null"]` for no value). `preset` takes that palette's first colour
  (light and dark), `custom` a hex colour (both). They come back as
  `chart.series_colors` and `chart.dark_series_colors` by series name and
  win over the palette.
- `show-labels` (bar and pie, default true): values on bars and slices.
  Pies are drawn as rings, as the plugin draws them.
- `sync-y-axes`: every measure's chart shares one value range.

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
it: the base's rows are not used. Read:

- `series` of one type, `bar`, `line` (`areaStyle` makes it an area),
  `pie`, `scatter`/`effectScatter`, or `radar`; or bars with `line` series
  over them (drawn on the same value axis).
- Data from each series' `data` (numbers, `{value}` objects, `null`,
  `[category, value]` pairs; pie slices `{name, value}`; scatter `[x, y]`
  or `{value: [x, y], name}`; radar polygons `{name, value: [...]}` over
  `radar.indicator` names), or from a `dataset`: `source` as rows with a
  header row, as objects, or as columns, with `dimensions` and each series'
  `encode` (`x`/`y`, `itemName`/`value`); without `encode`, the first
  column is the category and series take the next columns in order.
- Categories from the category axis's `data`; a `yAxis` of type `category`
  makes bars horizontal.
- `stack` on any series stacks; the value axis's `name`, `min`, and `max`.
- Colours: `color` (a list) as the palette, else ECharts' default colours;
  a series', slice's, or polygon's `itemStyle.color`.
- Presentation: `label.show` (values), `smooth` (a monotone curve), `step`,
  `showSymbol: false`, `lineStyle.width`, `areaStyle.opacity`, `barWidth`
  as a percentage, a pie `radius` pair with an inner radius (a ring),
  `markLine` values (`yAxis`/`xAxis`, with `name` and `lineStyle`) as
  reference lines, `legend.show: false`.

Other series types, other mixes, dataset transforms, and radar indicator
maxima (radars scale to their data) are not drawn as ECharts would (other
types and transforms: table and `info`). A view without `echarts-option`
warns and shows no chart.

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
- `chartType`: `bar` (default) or `line`; `line` with `lineArea` `fill`
  (opacity 0.25) or `gradient` (fading to the baseline) is an area chart.
  Bars are always grouped and areas overlap; neither stacks.
- `yMin` (missing or unreadable: 0) and `yMax` (missing: the data).
- `colors`: CSS colours in series order; `var(--color-red)` and the other
  Obsidian theme colours as the default theme draws them, light and dark.
  Without it, one series takes the accent colour and several the theme's
  red, orange, yellow, green, cyan, blue, purple, pink.
- Presentation, with the plugin's defaults: `barWidth` (50, percent of the
  category's room), `lineSmooth` (`linear`, `bump`, `natural`, `monotone`,
  `step`, `stepbefore`, `stepafter`), `lineWidth` (1), `showPoints` (off),
  `connectZeros` (off: a zero breaks the line, as a gap does), `showLabels`
  (values, off), `showLegend` (off) and `legendPosition` (its side: top,
  right, bottom, left), `showXLabels`/`showYLabels` (on), `rotateXLabels`
  (0), `showXLine` (off) and `showYLine` (on) with their `…LineWidth` and
  `…LineStyle` (`solid`, `dashed`, `dotted`), and one reference line
  (`referenceLineValue`, `…Name`, `…Color` (default the theme's error
  red), `…Style` (`dashed`), `…Width` (1)). The legend's alignment along
  its side is not kept.

### 4.3 Agate 0.7.x (`agate`, Vega-Lite)

Read from the plugin source at 0.7.2. The view holds a Vega-Lite spec: the
file `specFile` names (a vault path, else the one indexed file of that name;
the caller's read permission applies, and an unreadable file is a `warning`)
or `spec`, as JSON or YAML text or as a mapping. Fields name base properties
as Agate's rows nest them (`note.status`, `file.name`, `formula.x`; `group`
is the view's group).

Read (`vulcan-core/src/bases_chart_vega.rs`):

- Marks: one data mark (`bar`, `line`, `area`, `arc`, `point`, `circle`,
  `square`, `tick` as points, `rect` as a heatmap), or a `layer` whose first
  data-mark layer is the chart. Other layers decorate it: a `rule` at a
  constant (`y`/`x` `datum`) is a reference line (its `color`, `strokeDash`,
  `strokeWidth`), a `text` layer writes the values, and points over a line
  are left to the line.
- Channels: `x` and `y`, with the category on `y` when the other is
  aggregated or quantitative (horizontal bars); `arc` takes `theta` as the
  measure and `color` as the category (labels in order; `innerRadius` makes
  a ring); `rect` takes `x` as the category, `y` as the rows (series), and
  `color` as the measure, shaded from the colour scheme's darkest colour
  (`greens`, `blues`, `oranges`, `reds`, `purples`, `greys`, `viridis` and
  kin) or Agate's first colour. A `color` field on other marks is the series.
- Axis types `nominal`/`ordinal` (category), `quantitative` (value),
  `temporal` (time). A `timeUnit` on any category axis or heatmap row axis
  buckets dates: `yearmonthdate`, `yearweek` (weeks from Sunday, named by
  their Sunday), `yearmonth`, `yearquarter`, `year`, and the repeating parts
  `month` (`Jan`…), `day` (weekday, `Sun`…), `date` (day of the month), in
  calendar order; `utc` prefixes are accepted. `bin` (`true`, `maxbins`,
  `step`) counts numbers in equal ranges labelled `0–2`, at Vega-Lite's round
  widths (1, 2, or 5 times a power of ten), empty bins included.
- Aggregates `count` (of rows when it has no field), `sum`,
  `mean`/`average`, `min`, `max` (none: points for a scatter, a sum per
  category otherwise); bars with a colour stack unless `stack` is
  `null`/`false` or an `xOffset` groups them, and `stack: "normalize"` is a
  percent layout; a measure `scale.domain` as the Y range; `sort` (`-x`/`-y`
  by value descending, `x`/`y` ascending, `ascending`/`descending` by label,
  `null` row order; nominal axes default to label order); encoding and spec
  `title`s. Line and area marks: `interpolate` as the curve, `strokeWidth`,
  and points only when `point` asks.
- Transforms: `filter` keeps the rows that pass, as an expression over
  `datum` (comparisons of fields such as `datum.note.rating` or
  `datum["note"]["my rating"]` with literals, `isValid(…)`, bare fields as
  truthiness tests, `!`, `&&`, `||`, parentheses; JavaScript's comparison,
  with number strings compared as numbers) or a field predicate (`equal`,
  `lt`, `lte`, `gt`, `gte`, `oneOf`, `range`, `valid`, and `and`/`or`/`not`).
  `aggregate`, `timeUnit`, and `bin` transforms name a field the encoding then
  reads: the channel reads the base field with that aggregate, unit, or bin.
  A spec's transforms apply to the specs inside it.
- Several charts: `facet` (or a `row`, `column`, or `facet` channel) draws
  one panel per value of its field, titled with the value, under the spec's
  title; `concat`, `hconcat`, `vconcat`, and `repeat` (a list, or `row` and
  `column` lists, substituted for `{"repeat": …}` fields; each chart titled
  with its field unless it has a title) draw their charts one after another.
  The `chart` then has no measures of its own, and `chart.panels` holds the
  charts.

Lists read as one label. Colours are Agate's default theme palette. Anything
else (full Vega, other marks, transforms, and time units, expressions that
call functions or compare two fields, two-way facets, layer repeats, fields
that are not base properties) is not drawn (table and `info`), with what the
spec uses.

## 5. Rendering

- HTML (`note get --mode html`, embedded `![[x.base#View]]`, static sites
  and exports): a server-side SVG written by Vulcan (bar, stacked and
  percent bar, horizontal bar, line, area, ring and pie, scatter, radar,
  heatmap, and lines over bars; panels one figure each, captioned with
  their titles) with the presentation the view sets (`chart.style`:
  value labels, bar width, curves, line width, points, legend placement,
  axis labels, grid lines, reference lines, synced ranges) and rounded axis
  ticks.
- Colours: the chart's palette. Text, grid lines, and slice borders take
  the page's theme colours where it has them (`--text-normal`/`--text`,
  `--text-muted`/`--muted`, `--background-modifier-border`/`--border-strong`,
  `--background-primary`/`--bg`), and series take their dark colours under
  a dark theme (`html[data-theme=dark]`, as Vulcan's site sets it, or
  Obsidian's `.theme-dark`).
- Notes: every mark's tooltip gives its value and names the notes behind
  it (five, then a count). Where the page knows notes' URLs (static sites),
  a mark that stands for one note links to it, and a mark that stands for
  several links to a list of them under the chart, which CSS `:target`
  shows; elsewhere the list names them without links.
- No chart library is vendored and no script runs, so pages stay static
  and portable.
- Markdown, the CLI, and the TUI: a text chart with Unicode bars per category
  and series (line and area charts first show a sparkline per series;
  scatter charts plot their points on a character grid; heatmaps shade a
  character per cell and list the cells, or the largest when there are
  many; panels follow one another under their titles), followed by the
  table of rows.

## 6. Calendars

Read from the plugin sources: TaskNotes 5.1.1 (with `@tasknotes/model`
0.3.1) and Calendar Bases 0.2.8 (`vulcan-core/src/bases_calendar.rs`). A
calendar view reports `rendered_as: "calendar"` and a `calendar` object:
`layout` (`month`, `days`, `list`, `year`, or `heat`), `focus` (the day the
plugin opens on), `first_day` and `last_day` (the days shown, inclusive),
`week_start` (0 is Sunday), `week_numbers`, `hide_weekends`, `twelve_hour`,
`heat_max`, and `items` in calendar order (by day, all-day and longer
first, then by time and title). Each item has the note's `path`, a `title`,
a `kind` (`scheduled`, `due`, `span`, `recurring`, `time_entry`,
`timeblock`, `property`, `note`), `start` (`YYYY-MM-DD`, or
`YYYY-MM-DDTHH:MM` local time when timed), `end` (all day: the last day,
inclusive, when it spans several; timed: the end time), `all_day`, `color`,
`completed`, `skipped`, `recurring` (`next_scheduled`, `pattern`, or
`recorded`), `overdue`, and `details`. Calendar Bases and the mini calendar
place every row, inside the shown days or not; the TaskNotes calendar is
below.

Dates are `YYYY-MM-DD` (all day), a local `YYYY-MM-DD[T ]HH:MM[:SS]`, an
instant with `Z` or an offset (placed in the vault's time zone), or a file
time (`file.ctime`, `file.mtime`). "Today" is the vault's day by the device
clock (`VULCAN_FIXED_NOW` pins it).

- `calendar` (Calendar Bases): `startDate` (a property id; without it the
  view is a table with a `warning`), optional `endDate` (inclusive), and
  `weekStartDay` (`sunday` … `saturday`, default `monday`). Every item is
  all day on its start's date; the time of day does not place it. A card's
  title is the first of the view's `order` properties that has a value,
  else the file name, and the rest are its `details`. The layout is a
  six-week month grid from the week holding the first of this month.
- `tasknotesCalendar`: every row is a task (the base's filters decide which
  notes); its fields come through the vault's TaskNotes field mapping, and
  its title is the title field, else the file name. View keys are read on
  the view, else under a legacy `config` or `options` mapping. A task's
  entries are those of the plugin's calendar model, `buildCalendarEntries`
  in `@tasknotes/model` 0.3.1, ported in `vulcan-core/src/tasknotes_calendar/`
  and checked against the model's conformance scenarios: the entries that
  fall in the shown days (in the vault's time zone, with the model's
  handling of daylight-saving gaps and repeats), plus, because a static
  page cannot move to other days, the task's own scheduled, due, and span
  dates outside them.
  - `scheduled` items (`showScheduled`, default on) end after
    `timeEstimate` minutes when timed, or span `ceil(estimate / 1440)` days
    when all day; `due` items (`showDue`, on) end half an hour later (by
    midnight) when timed, and a date-only due on the scheduled day is not
    drawn again. `showScheduledToDueSpan` (off) draws a `span` from the
    scheduled to the due date instead: one all-day bar from a date-only
    scheduled day, or the scheduled time on each day for a timed one.
    `showTimeEntries` (off) adds each finished `timeEntries` session.
  - A recurring task (`recurrence` and `scheduled`) with `showRecurring`
    (on) shows its scheduled date as `recurring: next_scheduled` (kind
    `scheduled`), and each other date its rule gives in the shown days as
    `kind: recurring`, `recurring: pattern`, at the time of the rule's
    `DTSTART` (else the scheduled time) when the task is timed. The rule is
    read as rrule.js reads it: its `DTSTART` (else the scheduled date, else
    `dateCreated`) starts the series and is an occurrence only when the rule
    matches it, `COUNT` counts occurrences, a `TZID` is dropped so dates
    stay civil, and multi-line rules may carry `EXDATE` and `RDATE`.
    `complete_instances` and `skipped_instances` mark their dates
    `completed` or `skipped` (`showCompletedRecurringInstances` and
    `showSkippedRecurringInstances`, both on, hide them when off), and an
    instance off the rule is drawn as `recurring: recorded`. An occurrence
    note made from the task (its `recurrence_parent` links to the task and
    its `occurrence_date` names the day, anywhere in the vault) replaces
    that date; `recurrence_original_date` is the series date a moved next
    occurrence stands for. With `showRecurring` off, the task's dates are
    drawn as for any task, with only the recorded instances added.
  - `showOverdueOnToday` (off; the plugin offers it for `listWeek`) copies a
    passed scheduled or due date that is not done onto today, marked
    `overdue`.
  - `showTimeblocks` (on): each timeblock in the `timeblocks` frontmatter of
    the shown days' daily notes (an `id`, `startTime`, and `endTime` as
    `HH:MM`; `title`, `color`, default `#6366f1`, and `description`, as a
    detail), from its start to its end that day; an end of `24:00`, or
    `00:00` after a later start, is the next midnight. The item's `path` is
    the daily note.
  - With `startDateProperty` (and `showPropertyBasedEvents`, on), every row
    whose value is a date also gets a `property` item titled by
    `titleProperty` (else the file name); `endDateProperty` is an exclusive
    end, as the plugin passes it on.
  - Colour: the task's priority colour (its priority, else the default
    priority, from the vault's TaskNotes priorities); `completed` when its
    status is a completed status, or, for an occurrence, when that instance
    is completed.
  - Layout from `calendarView`: `dayGridMonth` (default; whole weeks
    around the month), `timeGridWeek` (the week), `timeGridCustom`
    (`customDayCount` days, 3), `timeGridDay`, `listWeek` (an agenda of
    `listDayCount` days, 7; `showAllDaySlot: false` drops all-day items),
    `multiMonthYear` (the year). It opens on `initialDate`, else the
    `initialDateProperty` date of the first, earliest, or latest row
    (`initialDateStrategy`), else today. `firstDay` ("0"–"6", default 1),
    `weekNumbers`, `showWeekends`, and `timeFormat` ("12"/"24") are read.
  - The plugin-wide calendar defaults are the plugin's (Vulcan does not
    import `calendarViewSettings`), and completed instances stay off the
    overdue copies (`hideCompletedFromOverdue`).
  - Not drawn: ICS, Google, and Microsoft calendars, which need the
    plugin's subscriptions, and the "now" line.
- `tasknotesMiniCalendar`: one day per row from `dateProperty` (default
  `file.ctime`; also `YYYY/MM/DD`, `YYYY.MM.DD`, and the first `YYYY-MM-DD`
  inside text, such as a file name), titled by the task title, else
  `titleProperty`, else the file name. A six-week heat grid of this month
  with ISO week numbers and Monday first (the plugin's default week start);
  a day's dot is opacity 0.65 up to a sixth of `heatMapMaxCount` (default
  6), 0.8 up to half, 0.9 below it, and 1 at it.

Drawn: HTML is a table per month (or a column per day, an agenda by day,
twelve small heat months for a year), with each item's time, title (linked
to its note where the page knows notes' URLs), details, priority colour as
its edge, dotted edges for due items, completed items struck through,
dashed and faded edges for pattern occurrences, skipped occurrences faded
and in italics, timeblocks tinted with their colour, and overdue copies in
the error colour; a
heat grid lists each day's notes below it, as the plugin does for a picked
day; items outside the shown days follow in a collapsed list. No script
runs. The text form is a month grid marking days with one item (`•`) or
several (`◆`), then each shown day's items, then how many fall outside.

## 7. Canvas boards

Read from Canvas Bases 0.1.5 (`vulcan-core/src/bases_canvas.rs`). A
`canvas-bases` view reports `rendered_as: "canvas"` and a `canvas` object:
`nodes` (frames first, then cards) and `edges`. A node has the plugin's
`id`, a `kind` (`file`, `group`, `text`), the note's `path` for a card, a
`title` (the file name without `.md`, a frame's label, a text card's text),
`x`, `y`, `width`, `height`, a `color`, the card's `properties`, a frame's
`count`, and `stored` when its geometry came from the view; `pinned` marks
a pinned card, `zone` and `zone_color` an assignment zone's frame, and
`task` a TaskNotes card (`badges`, each with `kind`, `label`, `value`,
`color`, and `tone`; `status_color`; and `completed`, `archived`,
`blocked`, `blocking`, `tracking`). An edge has `from`, `to` (node ids),
and a `label` (the property it came from, or `blocks` and `subtask`).

- Cards: one per row, `canvasBasesNodeWidth` × `canvasBasesNodeHeight`
  (320 × 160; 160–520 and 80–320). Their properties are the view's `order`
  columns except `file.name`, `file.basename`, `file.fullname`, and
  `file.path`, with display names; an empty one reads `Empty`.
- Ids: `canvas-bases-file-` plus FNV-1a 32-bit over the path's UTF-16 code
  units in base 36; frames hash `<view name>:<group label>` (the view name
  defaults to `Canvas Bases`), manual frames their id, text cards theirs.
- Stored geometry: `canvasBasesNodePositions` maps node ids to `x`, `y`
  (at least 0), `width`, `height` (at least 48), and `color` (`1`–`6`: red,
  orange, yellow, green, cyan, purple as the plugin's fallbacks
  `#e93147 #ec7500 #e0ac00 #08b94e #00bfbc #8b5cf6`, or `#rrggbb`). It wins
  over the layout node by node.
- Layout (`canvasBasesLayout`): grouped `columns` (default) puts one frame
  per group side by side (`x = i · (width + 36 + 48)`), cards stacked
  inside at padding 18 below a 42 header with 16 gaps; grouped `rows`
  stacks frames, up to four cards a row (stepping by a four-column frame's
  height, as the plugin does); `grid`, or no `groupBy`, draws no frames and
  places cards in one column (`columns`), up to four (`rows`), or up to
  `min(4, ceil(√n))` (`grid`). Groups are labelled with their value,
  `Empty` without one. Below the board at its left edge, 48 down: manual
  frames (`max(320, width + 36)` wide, `42 + 36 + height + 16` high, 48
  apart), the pinned cards stacked in the first of them (16 apart, at its
  padding below its header), then `canvasBasesTextCards` (at least
  220 × 120, 16 apart) below everything. A manual frame counts the cards
  whose centres are inside it.
- Pinned notes: `canvasBasesManualNotePaths` (a list, or text split on
  commas and newlines; trimmed, repeats dropped) adds a card without
  properties for each readable Markdown note not among the rows. The
  frames are `canvasBasesManualGroups` (id trimmed and unique, label
  trimmed or `Pinned notes`) or, when that is not a list and notes are
  pinned, one `pinned` frame labelled `Pinned notes`.
- Zones (`canvasBasesZones`): a `bases` zone (the default origin) whose
  property (`note.` added to a bare name) and value match the view's
  `groupBy` and a group's value marks that frame; a `custom` zone with an
  `id` adds a manual frame (or relabels the one with its id) labelled with
  its `label` or `Zone`. A zone that sets a property needs one and a
  value; `color` is `#rrggbb`, lower-cased. Zones are tinted with their
  colour, or the accent colour, and carry a `Zone` badge.
- TaskNotes (`canvasBasesTaskNotesMode`: `auto` default, `off`): a card
  whose note is a TaskNotes task (the vault's identification settings)
  takes the task's title and, with `canvasBasesTaskNotesShowBadges` (on
  by default), badges in the plugin's order for the task properties the
  view shows, matched to the field mapping without `note.`, case, or
  punctuation: status and priority (label and colour from the configured
  catalogue), then Tracking (always, while a time entry runs), Due (red
  when before today), Scheduled, Repeats, Blocked (`blockedBy` names an
  incomplete note), Blocking, Subtasks, Estimate, and Tracked (finished
  entries, `1h 30m`); those columns' plain properties are dropped. A
  completed task's title is struck through and a tracked card outlined
  green. `canvasBasesTaskNotesRelationships` (`none`, `dependencies`
  default, `all`) adds `blocks` edges from each dependency to the task it
  blocks and, with `all`, `subtask` edges from a task to the tasks its
  `projects` name, between visible cards, after the link edges and without
  repeating them.
- Edges (`canvasBasesEdgeMode`: `none` default, `wikilinks`, `properties`,
  `all`): `wikilinks` from the resolved links and embeds in the note's
  body (wikilinks, Markdown links, and inline fields, as Obsidian's `links`
  and `embeds` list them; not frontmatter links, which `file.links` does
  include), `properties` from the values of `canvasBasesEdgeProperties`
  (comma-separated; wikilinks in text or lists, or bare note names),
  labelled with the property, whose target is a card by path or by unique
  file name. One edge per source, target, and label; self-links are
  dropped. Pinned cards take part in both directions.
- Not drawn: the body editor, task actions, and the viewport.

Drawn: an SVG board with frames (label, card count, and a zone's tint and
badge), cards (title, a `Pinned` badge, path, task badges as pills, and as
many properties as fit, linked to the note where the page knows its
URL), text cards, and arrows between the facing sides' midpoints (left and
right when the cards are further apart across than down), parallel arrows
spread apart, labels where an arrow has room and in every arrow's tooltip,
following the page's theme colours. The text form lists each frame's cards
(`[pinned]`, `[done]`, and task badges in brackets; zones `[zone]`) with
their properties, then the cards outside frames and text cards, then
the links.

