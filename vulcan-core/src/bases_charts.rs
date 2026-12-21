//! Chart data for Bases chart views.
//!
//! Chart plugins store a chart as extra keys on a Bases view. Each plugin's
//! keys are read into one [`ChartSpec`]: Bases Chart Views (`chart-bar`,
//! `chart-line`, ...: `x`, `y`, `aggregate:<property>`, `x-date-grouping`)
//! here, and Charts for Bases (`chart`), Agate (`agate`), and the stored
//! `ECharts` option of `chart-ai` in [`crate::bases_chart_plugins`]. The spec
//! is computed over a view's evaluated rows the way the plugin does and
//! returns the aggregated series, so callers can read or draw the chart
//! without redoing the arithmetic. `docs/specs/bases-plugin-views.md` is the
//! contract.

use crate::bases::{BasesDiagnostic, BasesDiagnosticSeverity, BasesRow};
use crate::bases_chart_plugins::{ChartPlan, ChartPlugin};
use crate::expression::value::DataviewTimeZone;
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};

/// The most date buckets gap filling creates, as in the plugin.
const MAX_DATE_PERIODS: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartKind {
    Bar,
    Line,
    Area,
    Pie,
    Radar,
    Scatter,
    /// A grid of cells, one per category and series, shaded by value.
    Heatmap,
}

impl ChartKind {
    /// The chart kind a Bases Chart Views view type names; `None` for other
    /// view types, including `chart-ai`, which carries no query semantics.
    #[must_use]
    pub fn from_view_type(view_type: &str) -> Option<Self> {
        match view_type.to_ascii_lowercase().as_str() {
            "chart-bar" => Some(Self::Bar),
            "chart-line" => Some(Self::Line),
            "chart-area" => Some(Self::Area),
            "chart-pie" => Some(Self::Pie),
            "chart-radar" => Some(Self::Radar),
            "chart-scatter" => Some(Self::Scatter),
            _ => None,
        }
    }

    fn default_aggregation(self) -> ChartAggregation {
        if self == Self::Scatter {
            ChartAggregation::None
        } else {
            ChartAggregation::Sum
        }
    }

    fn fills_date_gaps(self) -> bool {
        matches!(self, Self::Bar | Self::Line | Self::Area | Self::Scatter)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartAggregation {
    None,
    Sum,
    Average,
    Count,
    Min,
    Max,
}

impl ChartAggregation {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "sum" => Some(Self::Sum),
            "average" => Some(Self::Average),
            "count" => Some(Self::Count),
            "min" => Some(Self::Min),
            "max" => Some(Self::Max),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartAxis {
    Category,
    Value,
    Time,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartDateUnit {
    Day,
    Week,
    Month,
    Year,
    /// `2026-Q1`.
    Quarter,
    /// Weeks from Sunday (Vega-Lite's `yearweek`), named by their Sunday.
    SundayWeek,
    /// The month whatever the year: `Jan` to `Dec`.
    MonthOfYear,
    /// The day of the week: `Sun` to `Sat`.
    Weekday,
    /// The day of the month: `1` to `31`.
    DayOfMonth,
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

impl ChartDateUnit {
    /// A part of the date that repeats (a weekday), not a stretch of time.
    fn is_part(self) -> bool {
        matches!(self, Self::MonthOfYear | Self::Weekday | Self::DayOfMonth)
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "day" => Some(Self::Day),
            "week" => Some(Self::Week),
            "month" => Some(Self::Month),
            "year" => Some(Self::Year),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartLayout {
    Grouped,
    Stacked,
    Percent,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BasesChart {
    pub kind: ChartKind,
    pub x: BasesChartX,
    /// Bars: grouped, stacked, or percent (values stay raw; a renderer
    /// divides by the category total). Areas are always stacked.
    pub layout: ChartLayout,
    pub y_min: Option<f64>,
    pub y_max: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub show_percentages: bool,
    /// Radar: whether every spoke shares one maximum (`shared`) or scales
    /// alone (`category`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radar_scale: Option<String>,
    /// One chart per measure; a radar overlays them.
    pub measures: Vec<BasesChartMeasure>,
    /// The colours series take in order (pie slices, when a pie has one
    /// series); empty for the renderer's default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub palette: Vec<String>,
    /// Colours set for particular series (or pie slices) by name, which win
    /// over the palette.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub series_colors: BTreeMap<String, String>,
    /// Bars drawn left to right, categories down the side.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub horizontal: bool,
    /// The palette's colours for dark backgrounds, lined up with
    /// `palette`; empty when they are the same.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dark_palette: Vec<String>,
    /// `series_colors` for dark backgrounds, where they differ.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dark_series_colors: BTreeMap<String, String>,
    /// How the chart is drawn, as the view sets it.
    #[serde(default, skip_serializing_if = "ChartStyle::is_default")]
    pub style: ChartStyle,
    /// The chart's own title, which the view sets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A heatmap's row axis (its series), named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y_title: Option<String>,
    /// Several charts drawn one after another (Vega-Lite `facet`, `concat`,
    /// `repeat`): this chart then has no measures of its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub panels: Vec<BasesChart>,
}

impl BasesChart {
    /// The colour of the series (or pie slice) at `index` named `name` on a
    /// dark background, when it differs from [`Self::series_color`].
    #[must_use]
    pub fn dark_series_color(&self, index: usize, name: &str) -> Option<&str> {
        let dark = if let Some(color) = self.dark_series_colors.get(name) {
            color.as_str()
        } else if self.series_colors.contains_key(name) || self.dark_palette.is_empty() {
            return None;
        } else {
            &self.dark_palette[index % self.dark_palette.len()]
        };
        (dark != self.series_color(index, name)).then_some(dark)
    }

    /// The colour of the series (or pie slice) at `index` named `name`.
    #[must_use]
    pub fn series_color(&self, index: usize, name: &str) -> &str {
        if let Some(color) = self.series_colors.get(name) {
            return color;
        }
        if self.palette.is_empty() {
            DEFAULT_PALETTE[index % DEFAULT_PALETTE.len()]
        } else {
            &self.palette[index % self.palette.len()]
        }
    }
}

/// How a chart is drawn: the plugins' presentation settings that Vulcan
/// draws. Every field's default is the plain chart.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct ChartStyle {
    /// Values written on bars, points, and pie slices.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub value_labels: bool,
    /// A pie drawn as a ring.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub donut: bool,
    /// Bar thickness as a share of its category's room (0.05 to 1); unset
    /// is 0.8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bar_width: Option<f64>,
    #[serde(default, skip_serializing_if = "ChartCurve::is_linear")]
    pub curve: ChartCurve,
    /// Line thickness in pixels; unset is 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_width: Option<f64>,
    /// Lines and areas: no dot at each value.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_points: bool,
    /// Lines: a zero breaks the line, as a gap does (Charts for Bases).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zero_breaks_line: bool,
    /// Areas: fill opacity; unset is 0.55.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_opacity: Option<f64>,
    /// Areas: the fill fades towards the baseline.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub area_gradient: bool,
    /// Radar: outlines only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_radar_fill: bool,
    #[serde(default, skip_serializing_if = "ChartLegend::is_auto")]
    pub legend: ChartLegend,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_x_labels: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_y_labels: bool,
    /// X labels turned by this many degrees (negative: counter-clockwise);
    /// unset turns long or crowded labels by -35.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotate_x_labels: Option<f64>,
    /// Lines across the plot at the value-axis ticks; unset is thin solid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_grid: Option<GridLine>,
    /// Lines along the plot at each category; unset is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category_grid: Option<GridLine>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reference_lines: Vec<ReferenceLine>,
    /// Every measure's chart shares one value range.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sync_y: bool,
}

impl ChartStyle {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// How a line passes through its values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartCurve {
    #[default]
    Linear,
    /// Smooth, never overshooting a value.
    Monotone,
    /// Smooth through every value (a natural cubic spline).
    Natural,
    /// Smooth, level at each value.
    Bump,
    /// Steps halfway between values.
    Step,
    /// Steps at each value, before it.
    StepBefore,
    /// Steps at each value, after it.
    StepAfter,
}

impl ChartCurve {
    #[must_use]
    pub fn is_linear(&self) -> bool {
        *self == Self::Linear
    }
}

/// Where a chart's legend goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartLegend {
    /// Below the chart when it has several series.
    #[default]
    Auto,
    Hidden,
    Top,
    Bottom,
    Left,
    Right,
}

impl ChartLegend {
    #[must_use]
    pub fn is_auto(&self) -> bool {
        *self == Self::Auto
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineDash {
    #[default]
    Solid,
    Dashed,
    Dotted,
}

impl LineDash {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text {
            "solid" => Some(Self::Solid),
            "dashed" => Some(Self::Dashed),
            "dotted" => Some(Self::Dotted),
            _ => None,
        }
    }
}

/// A grid line's look; a hidden grid is `width: 0`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct GridLine {
    pub width: f64,
    pub dash: LineDash,
}

/// A line drawn across the plot at a value.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReferenceLine {
    pub value: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Unset is the theme's error red.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    pub dash: LineDash,
    pub width: f64,
}

/// Series colours when a chart sets none.
pub const DEFAULT_PALETTE: [&str; 10] = [
    "#4e79a7", "#f28e2b", "#e15759", "#76b7b2", "#59a14f", "#edc948", "#b07aa1", "#ff9da7",
    "#9c755f", "#bab0ac",
];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BasesChartX {
    pub property: String,
    pub display_name: String,
    pub axis: ChartAxis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_unit: Option<ChartDateUnit>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BasesChartMeasure {
    pub property: String,
    pub display_name: String,
    pub aggregation: ChartAggregation,
    /// X labels, in chart order.
    pub categories: Vec<String>,
    pub series: Vec<BasesChartSeries>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct BasesChartSeries {
    pub name: String,
    /// One value per category; `None` where the series has no value.
    pub values: Vec<Option<f64>>,
    /// Scatter without aggregation: every row's point.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<BasesChartPoint>,
    /// The notes behind each value, lined up with `values`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<Vec<String>>,
    /// Drawn as this kind over the chart's own (a line over bars).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ChartKind>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BasesChartPoint {
    pub x: f64,
    pub y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub path: String,
}

/// What a chart needs from the view it belongs to.
pub struct ChartViewContext<'a> {
    pub plugin: ChartPlugin,
    pub view_name: Option<&'a str>,
    pub plugin_config: &'a Map<String, Value>,
    /// A spec the view names in another file (Agate's `specFile`), read.
    pub chart_source: Option<&'a Value>,
    /// The view's `order` columns: the measures of a chart without `y`.
    pub columns: &'a [String],
    pub group_by: Option<&'a str>,
    pub sort_by: Option<&'a str>,
    pub sort_descending: bool,
    pub display_name: &'a dyn Fn(&str) -> String,
    /// Obsidian property types from `.obsidian/types.json`.
    pub property_types: &'a BTreeMap<String, String>,
    pub time_zone: DataviewTimeZone,
}

/// The property ids a chart reads from each row, besides its group: rows
/// carry them in `cells`.
#[must_use]
pub fn chart_value_keys(
    plugin: ChartPlugin,
    plugin_config: &Map<String, Value>,
    columns: &[String],
    chart_source: Option<&Value>,
) -> Vec<String> {
    let mut keys = match crate::bases_chart_plugins::plan_chart(
        plugin,
        plugin_config,
        columns,
        chart_source,
        &mut |_, _| {},
    ) {
        Some(ChartPlan::Rows(spec)) => spec.value_keys(),
        Some(ChartPlan::Panels(specs)) => specs.iter().flat_map(ChartSpec::value_keys).collect(),
        _ => return Vec::new(),
    };
    let mut seen = std::collections::HashSet::new();
    keys.retain(|key| seen.insert(key.clone()));
    keys
}

pub(crate) fn config_property(config: &Map<String, Value>, key: &str) -> Option<String> {
    config
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn is_property_id(value: &str) -> bool {
    ["file.", "note.", "formula."]
        .iter()
        .any(|prefix| value.len() > prefix.len() && value.starts_with(prefix))
}

fn measure_properties(config: &Map<String, Value>, columns: &[String]) -> Vec<String> {
    let candidates: Vec<String> = match config.get("y") {
        Some(Value::Array(values)) => values
            .iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect(),
        _ => columns.to_vec(),
    };
    let mut measures = Vec::new();
    for candidate in candidates {
        if is_property_id(&candidate) && !measures.contains(&candidate) {
            measures.push(candidate);
        }
    }
    measures
}

fn same_property(left: &str, right: &str) -> bool {
    fn bare(key: &str) -> &str {
        key.strip_prefix("note.").unwrap_or(key)
    }
    bare(left) == bare(right)
}

fn optional_number(config: &Map<String, Value>, key: &str) -> Result<Option<f64>, String> {
    let text = match config.get(key) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Number(number)) => return Ok(number.as_f64()),
        Some(Value::String(text)) => text.trim(),
        Some(other) => return Err(format!("`{key}` must be a number, found {other}")),
    };
    if text.is_empty() {
        return Ok(None);
    }
    text.parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map(Some)
        .ok_or_else(|| format!("`{key}` must be a number, found `{text}`"))
}

pub(crate) fn config_bool(config: &Map<String, Value>, key: &str, default: bool) -> bool {
    config.get(key).and_then(Value::as_bool).unwrap_or(default)
}

/// The grouping block (`x-date-grouping`, `x-date-gaps`) when it names `x`.
fn date_block<'a>(
    config: &'a Map<String, Value>,
    key: &str,
    x: &str,
) -> Option<&'a Map<String, Value>> {
    let block = config.get(key)?.as_object()?;
    let property = block.get("property")?.as_str()?;
    same_property(property, x).then_some(block)
}

/// One measure: the property whose values a chart shows and how a
/// category's values combine.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MeasureSpec {
    pub property: String,
    pub aggregation: ChartAggregation,
    /// A title the plugin gives the measure instead of the property's name.
    pub title: Option<String>,
}

/// Where a chart's series come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SeriesSource {
    /// The view's `groupBy` groups, or one series without one.
    GroupBy,
    /// The values of a property (Charts for Bases `seriesBy`, a Vega-Lite
    /// `color` field).
    Property(String),
    /// One series, named after its measure.
    Measure,
}

/// The order of a chart's categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CategoryOrder {
    /// Row order, sorted on a value or time axis or by date bucket.
    Natural,
    /// By label.
    Label { descending: bool },
    /// By the category's total value.
    Value { descending: bool },
}

/// A chart as a plugin describes it, before it is computed over rows.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ChartSpec {
    pub kind: ChartKind,
    pub x: String,
    pub x_title: Option<String>,
    pub measures: Vec<MeasureSpec>,
    pub y_min: Option<f64>,
    pub y_max: Option<f64>,
    /// Date buckets, used when the X values are dates.
    pub date_unit: Option<ChartDateUnit>,
    /// The X axis, when the plugin fixes it; otherwise it follows the
    /// property's type.
    pub axis: Option<ChartAxis>,
    pub fill_gaps: bool,
    pub layout: ChartLayout,
    pub fill_zero: bool,
    pub label_property: Option<String>,
    pub ignore_null: bool,
    pub show_percentages: bool,
    pub radar_scale: Option<String>,
    pub series: SeriesSource,
    /// One category per row, repeated labels kept (Charts for Bases without
    /// aggregation).
    pub per_row_categories: bool,
    /// Every row's X label is a category, even where the measure has no
    /// value.
    pub keep_empty_categories: bool,
    /// A list X value counts in each element's category rather than as one
    /// label.
    pub explode_lists: bool,
    /// Numbers are read from the digits in any value, as Charts for Bases
    /// reads them (`5 kg` is 5).
    pub loose_numbers: bool,
    /// A row without an X value takes its file name.
    pub missing_x_is_file_name: bool,
    pub horizontal: bool,
    pub category_order: CategoryOrder,
    pub palette: Vec<String>,
    pub series_colors: BTreeMap<String, String>,
    pub dark_palette: Vec<String>,
    pub dark_series_colors: BTreeMap<String, String>,
    pub style: ChartStyle,
    pub title: Option<String>,
    pub y_title: Option<String>,
    /// Series property values bucketed by this date unit (a heatmap's rows).
    pub series_date_unit: Option<ChartDateUnit>,
    /// X numbers counted in equal ranges (a histogram).
    pub bin: Option<ChartBin>,
    /// Only rows that pass count.
    pub row_filter: Option<RowFilter>,
    /// One panel per value of this property, each over its rows.
    pub facet: Option<String>,
}

/// How X numbers are binned.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ChartBin {
    /// At most this many bins, at a round width; Vega-Lite's default is 10.
    pub max_bins: usize,
    /// A fixed bin width instead.
    pub step: Option<f64>,
}

/// A test on a row's values (a Vega-Lite filter).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RowFilter {
    All(Vec<RowFilter>),
    Any(Vec<RowFilter>),
    Not(Box<RowFilter>),
    /// The property has a value: not missing, null, or NaN.
    Valid(String),
    Compare {
        property: String,
        op: FilterOp,
        value: Value,
    },
    OneOf {
        property: String,
        values: Vec<Value>,
    },
    Range {
        property: String,
        low: Option<f64>,
        high: Option<f64>,
    },
    /// A constant (`true`).
    Constant(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FilterOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl RowFilter {
    fn passes(&self, row: &BasesRow) -> bool {
        match self {
            Self::All(filters) => filters.iter().all(|filter| filter.passes(row)),
            Self::Any(filters) => filters.iter().any(|filter| filter.passes(row)),
            Self::Not(filter) => !filter.passes(row),
            Self::Valid(property) => match row_value(row, property) {
                Value::Null => false,
                Value::Number(number) => number.as_f64().is_some_and(|number| !number.is_nan()),
                _ => true,
            },
            Self::Compare {
                property,
                op,
                value,
            } => compare_values(&row_value(row, property), *op, value),
            Self::OneOf { property, values } => {
                let value = row_value(row, property);
                values
                    .iter()
                    .any(|candidate| compare_values(&value, FilterOp::Eq, candidate))
            }
            Self::Range {
                property,
                low,
                high,
            } => as_number(&row_value(row, property)).is_some_and(|number| {
                low.is_none_or(|low| number >= low) && high.is_none_or(|high| number <= high)
            }),
            Self::Constant(value) => *value,
        }
    }

    /// The properties the filter reads.
    fn properties<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Self::All(filters) | Self::Any(filters) => {
                for filter in filters {
                    filter.properties(out);
                }
            }
            Self::Not(filter) => filter.properties(out),
            Self::Valid(property)
            | Self::Compare { property, .. }
            | Self::OneOf { property, .. }
            | Self::Range { property, .. } => out.push(property),
            Self::Constant(_) => {}
        }
    }
}

/// JavaScript's comparison, for the values notes hold: numbers (and
/// number strings against numbers) by value, everything else by its text;
/// null equals only null and orders nowhere.
fn compare_values(left: &Value, op: FilterOp, right: &Value) -> bool {
    use std::cmp::Ordering;
    let ordering = match (left, right) {
        (Value::Null, Value::Null) => Some(Ordering::Equal),
        (Value::Null, _) | (_, Value::Null) => None,
        (Value::Bool(left), Value::Bool(right)) => Some(left.cmp(right)),
        (Value::Number(_), _) | (_, Value::Number(_)) => {
            match (as_number(left), as_number(right)) {
                (Some(left), Some(right)) => left.partial_cmp(&right),
                _ => None,
            }
        }
        _ => Some(value_text(left).cmp(&value_text(right))),
    };
    match (op, ordering) {
        (FilterOp::Ne, ordering) => ordering != Some(Ordering::Equal),
        (_, None) => false,
        (FilterOp::Eq, Some(ordering)) => ordering == Ordering::Equal,
        (FilterOp::Lt, Some(ordering)) => ordering == Ordering::Less,
        (FilterOp::Le, Some(ordering)) => ordering != Ordering::Greater,
        (FilterOp::Gt, Some(ordering)) => ordering == Ordering::Greater,
        (FilterOp::Ge, Some(ordering)) => ordering != Ordering::Less,
    }
}

impl ChartSpec {
    /// A spec with Bases Chart Views' defaults for everything but its kind,
    /// X, and measures.
    pub(crate) fn new(kind: ChartKind, x: String, measures: Vec<MeasureSpec>) -> Self {
        Self {
            kind,
            x,
            x_title: None,
            measures,
            y_min: None,
            y_max: None,
            date_unit: None,
            axis: None,
            fill_gaps: false,
            layout: ChartLayout::Grouped,
            fill_zero: false,
            label_property: None,
            ignore_null: false,
            show_percentages: false,
            radar_scale: None,
            series: SeriesSource::GroupBy,
            per_row_categories: false,
            keep_empty_categories: false,
            explode_lists: true,
            loose_numbers: false,
            missing_x_is_file_name: false,
            horizontal: false,
            category_order: CategoryOrder::Natural,
            palette: Vec::new(),
            series_colors: BTreeMap::new(),
            dark_palette: Vec::new(),
            dark_series_colors: BTreeMap::new(),
            style: ChartStyle::default(),
            title: None,
            y_title: None,
            series_date_unit: None,
            bin: None,
            row_filter: None,
            facet: None,
        }
    }

    /// The property ids the spec reads from each row, besides its group.
    pub(crate) fn value_keys(&self) -> Vec<String> {
        let mut keys = vec![self.x.clone()];
        keys.extend(self.measures.iter().map(|measure| measure.property.clone()));
        keys.extend(self.label_property.clone());
        if let SeriesSource::Property(property) = &self.series {
            keys.push(property.clone());
        }
        keys.extend(self.facet.clone());
        if let Some(filter) = &self.row_filter {
            let mut properties = Vec::new();
            filter.properties(&mut properties);
            keys.extend(properties.into_iter().map(ToOwned::to_owned));
        }
        keys
    }
}

/// Read a Bases Chart Views view (`chart-bar`, ...) into a spec.
pub(crate) fn chart_views_spec(
    kind: ChartKind,
    config: &Map<String, Value>,
    columns: &[String],
    warn: &mut dyn FnMut(&str, String),
) -> Option<ChartSpec> {
    let Some(x) = config_property(config, "x") else {
        warn(
            "x",
            "chart view has no `x` property; it shows no chart".to_string(),
        );
        return None;
    };
    let measures = measure_properties(config, columns)
        .into_iter()
        .map(|property| MeasureSpec {
            aggregation: config
                .get(&format!("aggregate:{property}"))
                .and_then(Value::as_str)
                .and_then(ChartAggregation::parse)
                .unwrap_or_else(|| kind.default_aggregation()),
            property,
            title: None,
        })
        .collect();
    let mut spec = ChartSpec::new(kind, x, measures);
    for (slot, key) in [
        (&mut spec.y_min, "min-y-override"),
        (&mut spec.y_max, "max-y-override"),
    ] {
        match optional_number(config, key) {
            Ok(value) => *slot = value,
            Err(message) => warn(key, message),
        }
    }
    spec.date_unit = date_block(config, "x-date-grouping", &spec.x)
        .and_then(|block| block.get("unit")?.as_str())
        .and_then(ChartDateUnit::parse);
    spec.fill_gaps = date_block(config, "x-date-gaps", &spec.x)
        .and_then(|block| block.get("enabled")?.as_bool())
        .unwrap_or(false);
    spec.layout = match kind {
        ChartKind::Area => ChartLayout::Stacked,
        ChartKind::Bar => match config.get("bar-layout").and_then(Value::as_str) {
            Some("stacked") => ChartLayout::Stacked,
            Some("percent") => ChartLayout::Percent,
            _ => ChartLayout::Grouped,
        },
        _ => ChartLayout::Grouped,
    };
    spec.fill_zero = kind == ChartKind::Line
        && config
            .get("null-handling")
            .and_then(Value::as_str)
            .is_some_and(|value| value.eq_ignore_ascii_case("Fill with 0"));
    spec.label_property = config_property(config, "label-property");
    spec.ignore_null = kind == ChartKind::Pie && config_bool(config, "ignore-null", true);
    spec.show_percentages = matches!(kind, ChartKind::Bar | ChartKind::Pie)
        && config_bool(config, "show-percentages", false);
    spec.radar_scale = (kind == ChartKind::Radar).then(|| {
        config
            .get("radar-scale")
            .and_then(Value::as_str)
            .unwrap_or("shared")
            .to_string()
    });
    (spec.palette, spec.dark_palette) = crate::bases_chart_plugins::chart_views_palette(
        config.get("color-palette").and_then(Value::as_str),
    );
    (spec.series_colors, spec.dark_series_colors) =
        crate::bases_chart_plugins::chart_views_group_colors(config.get("group-colors"));
    // As the plugin draws: values on bars and slices, pies as rings, filled
    // radars; each measure's chart has its own range unless synced.
    spec.style.value_labels =
        matches!(kind, ChartKind::Bar | ChartKind::Pie) && config_bool(config, "show-labels", true);
    spec.style.donut = kind == ChartKind::Pie;
    spec.style.hide_radar_fill =
        kind == ChartKind::Radar && !config_bool(config, "show-fill", true);
    spec.style.sync_y = config_bool(config, "sync-y-axes", false);
    Some(spec)
}

/// Build the chart for one view over its evaluated, sorted rows.
#[must_use]
pub fn build_chart(
    context: &ChartViewContext<'_>,
    rows: &[BasesRow],
    diagnostics: &mut Vec<BasesDiagnostic>,
) -> Option<BasesChart> {
    let view_name = context.view_name;
    let mut warn = |field: &str, message: String| {
        diagnostics.push(BasesDiagnostic {
            severity: BasesDiagnosticSeverity::Warning,
            path: Some(view_name.map_or_else(
                || format!("views.{field}"),
                |name| format!("views.{name}.{field}"),
            )),
            message,
        });
    };
    let plan = crate::bases_chart_plugins::plan_chart(
        context.plugin,
        context.plugin_config,
        context.columns,
        context.chart_source,
        &mut warn,
    )?;
    match plan {
        ChartPlan::Fixed(chart) => Some(*chart),
        ChartPlan::Rows(spec) => Some(compute_panels(context, &spec, rows, &mut warn)),
        ChartPlan::Panels(specs) => {
            let mut panels: Vec<BasesChart> = specs
                .iter()
                .map(|spec| compute_panels(context, spec, rows, &mut warn))
                .collect();
            let mut chart = panels.first().cloned()?;
            chart.measures.clear();
            chart.title = None;
            chart.panels = std::mem::take(&mut panels);
            Some(chart)
        }
        ChartPlan::Unsupported(reason) => {
            diagnostics.push(BasesDiagnostic {
                severity: BasesDiagnosticSeverity::Info,
                path: Some(view_name.map_or_else(
                    || "views.type".to_string(),
                    |name| format!("views.{name}.type"),
                )),
                message: format!(
                    "the chart is not drawn because {reason}; its rows are shown as a table"
                ),
            });
            None
        }
    }
}

/// A spec's chart, filtered, and split into one panel per facet value.
fn compute_panels(
    context: &ChartViewContext<'_>,
    spec: &ChartSpec,
    rows: &[BasesRow],
    warn: &mut dyn FnMut(&str, String),
) -> BasesChart {
    let filtered: Vec<BasesRow>;
    let rows = match &spec.row_filter {
        Some(filter) => {
            filtered = rows
                .iter()
                .filter(|row| filter.passes(row))
                .cloned()
                .collect();
            filtered.as_slice()
        }
        None => rows,
    };
    let Some(facet) = &spec.facet else {
        return compute_chart(context, spec, rows, warn);
    };
    let mut groups = BTreeMap::<String, Vec<BasesRow>>::new();
    for row in rows {
        let text = value_text(&row_value(row, facet));
        groups.entry(text).or_default().push(row.clone());
    }
    let mut chart = compute_chart(context, spec, rows, warn);
    chart.measures.clear();
    chart.panels = groups
        .into_iter()
        .map(|(value, rows)| {
            let mut panel = compute_chart(context, spec, &rows, warn);
            panel.title = Some(if value.is_empty() {
                "No value".to_string()
            } else {
                value
            });
            panel
        })
        .collect();
    chart
}

fn compute_chart(
    context: &ChartViewContext<'_>,
    spec: &ChartSpec,
    rows: &[BasesRow],
    warn: &mut dyn FnMut(&str, String),
) -> BasesChart {
    let x = spec.x.as_str();
    let kind = spec.kind;
    let date_axis = is_date_axis(
        x,
        context.property_types,
        rows.iter().map(|row| row_value(row, x)),
    );
    let date_unit = spec.date_unit.filter(|_| date_axis);
    let bins = spec.bin.and_then(|bin| chart_bins(bin, rows, x));
    let axis = if date_unit.is_some() || bins.is_some() {
        ChartAxis::Category
    } else {
        spec.axis
            .unwrap_or_else(|| base_axis(x, context.property_types))
    };
    let fill_gaps =
        date_unit.is_some_and(|unit| !unit.is_part()) && kind.fills_date_gaps() && spec.fill_gaps;
    let x_descending = context.sort_descending
        && context
            .sort_by
            .is_some_and(|sort_by| same_property(sort_by, x));
    let (row_series, series_names) = chart_series(context, spec, rows);

    let mut measures = Vec::new();
    for measure in &spec.measures {
        let property = measure.property.as_str();
        let display_name = measure
            .title
            .clone()
            .unwrap_or_else(|| (context.display_name)(property));
        if kind == ChartKind::Scatter && measure.aggregation == ChartAggregation::None {
            let mut scatter =
                scatter_measure(context, spec, rows, &row_series, &series_names, property);
            scatter.display_name = display_name;
            measures.push(scatter);
            continue;
        }
        let (categories, mut series) = category_measure(
            &CategoryPlan {
                x,
                date_unit,
                axis,
                fill_gaps,
                fill_zero: spec.fill_zero,
                x_descending,
                ignore_null: spec.ignore_null,
                time_zone: context.time_zone,
                bins,
                spec,
            },
            rows,
            &row_series,
            &series_names,
            property,
            measure.aggregation,
            &mut |message| warn("x-date-gaps", message),
        );
        if spec.series == SeriesSource::Measure {
            for series in &mut series {
                series.name.clone_from(&display_name);
            }
        }
        measures.push(BasesChartMeasure {
            display_name,
            property: property.to_string(),
            aggregation: measure.aggregation,
            categories,
            series,
        });
    }

    BasesChart {
        kind,
        x: BasesChartX {
            display_name: spec
                .x_title
                .clone()
                .unwrap_or_else(|| (context.display_name)(x)),
            property: x.to_string(),
            axis,
            date_unit,
        },
        layout: spec.layout,
        y_min: spec.y_min,
        y_max: spec.y_max,
        show_percentages: spec.show_percentages,
        radar_scale: spec.radar_scale.clone(),
        measures,
        palette: spec.palette.clone(),
        series_colors: spec.series_colors.clone(),
        horizontal: spec.horizontal,
        dark_palette: spec.dark_palette.clone(),
        dark_series_colors: spec.dark_series_colors.clone(),
        style: spec.style.clone(),
        title: spec.title.clone(),
        y_title: spec.y_title.clone(),
        panels: Vec::new(),
    }
}

/// Equal X ranges over the rows' numbers: the first's start, the width,
/// and how many.
#[derive(Debug, Clone, Copy)]
struct Bins {
    start: f64,
    step: f64,
    count: usize,
}

impl Bins {
    fn index(&self, number: f64) -> usize {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let index = ((number - self.start) / self.step).floor().max(0.0) as usize;
        index.min(self.count - 1)
    }

    #[allow(clippy::cast_precision_loss)]
    fn label(&self, index: usize) -> String {
        let low = self.start + self.step * index as f64;
        format!(
            "{}–{}",
            value_text_number(low),
            value_text_number(low + self.step)
        )
    }
}

/// Vega-Lite's binning: a round width (1, 2, or 5 times a power of ten)
/// giving at most `max_bins` bins, starting at a multiple of it.
fn chart_bins(bin: ChartBin, rows: &[BasesRow], x: &str) -> Option<Bins> {
    let (low, high) = rows
        .iter()
        .filter_map(|row| as_number(&row_value(row, x)))
        .fold(None, |range: Option<(f64, f64)>, number| {
            Some(range.map_or((number, number), |(low, high)| {
                (low.min(number), high.max(number))
            }))
        })?;
    let step = bin.step.filter(|step| *step > 0.0).unwrap_or_else(|| {
        #[allow(clippy::cast_precision_loss)]
        let raw = ((high - low) / bin.max_bins.max(1) as f64).max(f64::EPSILON);
        let power = 10_f64.powf(raw.log10().floor());
        [1.0, 2.0, 5.0, 10.0]
            .into_iter()
            .map(|factor| factor * power)
            .find(|step| *step >= raw)
            .unwrap_or(10.0 * power)
    });
    let start = (low / step).floor() * step;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let count = (((high - start) / step).floor() as usize + 1).min(MAX_DATE_PERIODS);
    Some(Bins { start, step, count })
}

/// What a category chart's X needs, shared by its measures.
#[allow(clippy::struct_excessive_bools)]
struct CategoryPlan<'a> {
    spec: &'a ChartSpec,
    x: &'a str,
    date_unit: Option<ChartDateUnit>,
    axis: ChartAxis,
    fill_gaps: bool,
    fill_zero: bool,
    x_descending: bool,
    ignore_null: bool,
    time_zone: DataviewTimeZone,
    bins: Option<Bins>,
}

/// Each row's series and the series names, in row order: the view's
/// groups, a property's values, or one series.
fn chart_series(
    context: &ChartViewContext<'_>,
    spec: &ChartSpec,
    rows: &[BasesRow],
) -> (Vec<usize>, Vec<String>) {
    let mut series_names = Vec::<String>::new();
    let mut series_index = HashMap::<String, usize>::new();
    let mut row_series = Vec::with_capacity(rows.len());
    for row in rows {
        let (key, name) = match (&spec.series, context.group_by) {
            (SeriesSource::GroupBy, Some(_)) => (
                group_key(row.group_value.as_ref()),
                group_label(row.group_value.as_ref()),
            ),
            (SeriesSource::Property(property), _) => {
                let value = row_value(row, property);
                let text = match spec.series_date_unit {
                    Some(unit) => whole_x_label(&value, property, Some(unit), context.time_zone)
                        .pop()
                        .unwrap_or_default(),
                    None => value_text(&value),
                };
                let name = if text.is_empty() {
                    "No value".to_string()
                } else {
                    text.clone()
                };
                (text, name)
            }
            _ => ("\u{0}all".to_string(), "All files".to_string()),
        };
        let index = *series_index.entry(key).or_insert_with(|| {
            series_names.push(name);
            series_names.len() - 1
        });
        row_series.push(index);
    }
    if let Some(unit) = spec.series_date_unit {
        // Date buckets in time order, `No value` last.
        let mut order: Vec<usize> = (0..series_names.len()).collect();
        order.sort_by_key(|index| {
            let name = &series_names[*index];
            (name == "No value", bucket_sort_key(name, unit))
        });
        let mut position = vec![0; order.len()];
        for (new, old) in order.iter().enumerate() {
            position[*old] = new;
        }
        for series in &mut row_series {
            *series = position[*series];
        }
        series_names = order
            .into_iter()
            .map(|index| series_names[index].clone())
            .collect();
    }
    dedupe_labels(&mut series_names);
    (row_series, series_names)
}

/// One measure's categories and series values.
#[allow(clippy::too_many_lines)] // one pass over the rows, then the buckets
fn category_measure(
    plan: &CategoryPlan<'_>,
    rows: &[BasesRow],
    row_series: &[usize],
    series_names: &[String],
    property: &str,
    aggregation: ChartAggregation,
    warn: &mut dyn FnMut(String),
) -> (Vec<String>, Vec<BasesChartSeries>) {
    let spec = plan.spec;
    let mut categories = Vec::<String>::new();
    let mut category_index = HashMap::<String, usize>::new();
    let mut buckets = HashMap::<(usize, usize), Bucket>::new();
    if let Some(bins) = plan.bins {
        // Every bin is a category, empty ones too.
        for index in 0..bins.count {
            let label = bins.label(index);
            category_index.insert(label.clone(), index);
            categories.push(label);
        }
    }
    for (row_index, (row, series)) in rows.iter().zip(row_series).enumerate() {
        let raw = row_value(row, property);
        let number = if spec.loose_numbers {
            loose_number(&raw)
        } else {
            as_number(&raw)
        };
        let include =
            number.is_some() || (aggregation == ChartAggregation::Count && !raw.is_null());
        if !include && !spec.keep_empty_categories {
            continue;
        }
        let x_value = row_value(row, plan.x);
        let mut labels = if let Some(bins) = plan.bins {
            as_number(&x_value)
                .map(|number| bins.label(bins.index(number)))
                .into_iter()
                .collect()
        } else if spec.explode_lists {
            x_labels(&x_value, plan.x, plan.date_unit, plan.time_zone)
        } else {
            whole_x_label(&x_value, plan.x, plan.date_unit, plan.time_zone)
        };
        if labels.is_empty() && spec.missing_x_is_file_name {
            labels.push(row.file_name.clone());
        }
        labels.dedup();
        if plan.date_unit.is_some() {
            labels.sort();
            labels.dedup();
        }
        for label in labels {
            if plan.ignore_null && matches!(label.as_str(), "" | "null" | "undefined") {
                continue;
            }
            let key = if spec.per_row_categories {
                format!("{row_index}\u{0}{label}")
            } else {
                label.clone()
            };
            let category = *category_index.entry(key).or_insert_with(|| {
                categories.push(label);
                categories.len() - 1
            });
            if include {
                let bucket = buckets.entry((category, *series)).or_default();
                bucket.add(number);
                bucket.paths.push(row.document_path.clone());
            }
        }
    }

    let mut order: Vec<usize> = (0..categories.len()).collect();
    match spec.category_order {
        CategoryOrder::Natural if plan.bins.is_some() => {}
        CategoryOrder::Natural if plan.date_unit.is_some() => {
            let unit = plan.date_unit.unwrap_or(ChartDateUnit::Day);
            order.sort_by_key(|index| bucket_sort_key(&categories[*index], unit));
            if plan.x_descending {
                order.reverse();
            }
        }
        CategoryOrder::Natural if plan.axis != ChartAxis::Category => {
            order.sort_by(|left, right| {
                axis_sort_key(&categories[*left])
                    .partial_cmp(&axis_sort_key(&categories[*right]))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| categories[*left].cmp(&categories[*right]))
            });
        }
        CategoryOrder::Natural => {}
        CategoryOrder::Label { descending } => {
            order.sort_by(|left, right| categories[*left].cmp(&categories[*right]));
            if descending {
                order.reverse();
            }
        }
        CategoryOrder::Value { descending } => {
            let total = |category: usize| -> f64 {
                (0..series_names.len())
                    .filter_map(|series| buckets.get(&(category, series)))
                    .map(|bucket| bucket.value(aggregation))
                    .sum()
            };
            order.sort_by(|left, right| {
                let ordering = total(*left)
                    .partial_cmp(&total(*right))
                    .unwrap_or(std::cmp::Ordering::Equal);
                if descending {
                    ordering.reverse()
                } else {
                    ordering
                }
            });
        }
    }
    let mut ordered_categories: Vec<String> = order
        .iter()
        .map(|index| categories[*index].clone())
        .collect();
    let mut series: Vec<BasesChartSeries> = series_names
        .iter()
        .enumerate()
        .map(|(series_index, name)| {
            let bucket = |category: &usize| buckets.get(&(*category, series_index));
            BasesChartSeries {
                name: name.clone(),
                values: order
                    .iter()
                    .map(|category| bucket(category).map(|bucket| bucket.value(aggregation)))
                    .collect(),
                points: Vec::new(),
                paths: order
                    .iter()
                    .map(|category| bucket(category).map_or_default(|bucket| bucket.paths.clone()))
                    .collect(),
                kind: None,
            }
        })
        .collect();

    if plan.fill_gaps {
        if let Some(unit) = plan.date_unit {
            match fill_date_gaps(&ordered_categories, unit, plan.x_descending) {
                Ok(Some(filled)) => {
                    for series in &mut series {
                        let by_label: HashMap<&str, (Option<f64>, Vec<String>)> =
                            ordered_categories
                                .iter()
                                .map(String::as_str)
                                .zip(series.values.iter().copied().zip(series.paths.drain(..)))
                                .collect();
                        let (values, paths) = filled
                            .iter()
                            .map(|label| {
                                by_label
                                    .get(label.as_str())
                                    .cloned()
                                    .unwrap_or((None, Vec::new()))
                            })
                            .unzip();
                        series.values = values;
                        series.paths = paths;
                    }
                    ordered_categories = filled;
                }
                Ok(None) => {}
                Err(message) => warn(message),
            }
        }
    }
    if plan.fill_zero {
        for series in &mut series {
            for value in &mut series.values {
                value.get_or_insert(0.0);
            }
        }
    }
    // A series that has no value anywhere (a group whose rows lack
    // this measure) is left out.
    series.retain(|series| series.values.iter().any(Option::is_some));

    (ordered_categories, series)
}

fn scatter_measure(
    context: &ChartViewContext<'_>,
    spec: &ChartSpec,
    rows: &[BasesRow],
    row_series: &[usize],
    series_names: &[String],
    property: &str,
) -> BasesChartMeasure {
    let x = spec.x.as_str();
    let mut series: Vec<BasesChartSeries> = series_names
        .iter()
        .map(|name| BasesChartSeries {
            name: name.clone(),
            values: Vec::new(),
            points: Vec::new(),
            paths: Vec::new(),
            kind: None,
        })
        .collect();
    let number = |value: &Value| {
        if spec.loose_numbers {
            loose_number(value)
        } else {
            as_number(value)
        }
    };
    for (row, series_index) in rows.iter().zip(row_series) {
        let Some(y) = number(&row_value(row, property)) else {
            continue;
        };
        let x_value = row_value(row, x);
        let Some(x_number) =
            number(&x_value).or_else(|| date_timestamp_ms(&x_value, x, context.time_zone))
        else {
            continue;
        };
        let label = spec
            .label_property
            .as_deref()
            .map(|key| row_value(row, key))
            .filter(|value| !value.is_null())
            .map(|value| value_text(&value));
        series[*series_index].points.push(BasesChartPoint {
            x: x_number,
            y,
            label,
            path: row.document_path.clone(),
        });
    }
    series.retain(|series| !series.points.is_empty());
    BasesChartMeasure {
        property: property.to_string(),
        display_name: (context.display_name)(property),
        aggregation: ChartAggregation::None,
        categories: Vec::new(),
        series,
    }
}

#[derive(Default)]
struct Bucket {
    count: usize,
    numbers: Vec<f64>,
    paths: Vec<String>,
}

impl Bucket {
    fn add(&mut self, number: Option<f64>) {
        self.count += 1;
        if let Some(number) = number {
            self.numbers.push(number);
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn value(&self, aggregation: ChartAggregation) -> f64 {
        let sum = || self.numbers.iter().sum::<f64>();
        match aggregation {
            ChartAggregation::Count => self.count as f64,
            ChartAggregation::Sum | ChartAggregation::None => sum(),
            ChartAggregation::Average => {
                if self.numbers.is_empty() {
                    0.0
                } else {
                    sum() / self.numbers.len() as f64
                }
            }
            ChartAggregation::Min => self.numbers.iter().copied().fold(f64::INFINITY, f64::min),
            ChartAggregation::Max => self
                .numbers
                .iter()
                .copied()
                .fold(f64::NEG_INFINITY, f64::max),
        }
    }
}

/// A row's value for a property id: its cell, which the evaluator fills for
/// every key the chart reads.
fn row_value(row: &BasesRow, key: &str) -> Value {
    if let Some(value) = row.cells.get(key) {
        return value.clone();
    }
    if let Some(name) = key.strip_prefix("formula.") {
        if let Some(value) = row.formulas.get(name) {
            return value.clone();
        }
    }
    match key {
        "file.name" => Value::String(row.file_name.clone()),
        "file.path" => Value::String(row.document_path.clone()),
        _ => row
            .properties
            .get(key.strip_prefix("note.").unwrap_or(key))
            .cloned()
            .unwrap_or(Value::Null),
    }
}

/// A number, or a string holding one; anything else is not a measure value.
fn as_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                None
            } else {
                text.parse::<f64>().ok().filter(|number| number.is_finite())
            }
        }
        _ => None,
    }
}

/// A number read as Charts for Bases reads one: a number as is, anything
/// else from the characters `0-9 . -` in its text, as `parseFloat` reads
/// them (`5 kg` is 5, `$1,234` is 1234, `2026-05-16` is 2026).
fn loose_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64().filter(|number| number.is_finite()),
        Value::Null | Value::Bool(_) => None,
        other => {
            let digits: String = value_text(other)
                .chars()
                .filter(|character| character.is_ascii_digit() || matches!(character, '.' | '-'))
                .collect();
            float_prefix(&digits)
        }
    }
}

/// The longest leading `-?digits[.digits]` of `text` as a number.
fn float_prefix(text: &str) -> Option<f64> {
    let bytes = text.as_bytes();
    let mut end = usize::from(bytes.first() == Some(&b'-'));
    let digits_start = end;
    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
        end += 1;
    }
    let mut digits = end - digits_start;
    if bytes.get(end) == Some(&b'.') {
        let mut fraction = end + 1;
        while bytes.get(fraction).is_some_and(u8::is_ascii_digit) {
            fraction += 1;
        }
        digits += fraction - end - 1;
        if fraction > end + 1 {
            end = fraction;
        }
    }
    if digits == 0 {
        return None;
    }
    text[..end]
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())
}

/// A value's single X label: lists read as one joined label.
fn whole_x_label(
    value: &Value,
    key: &str,
    unit: Option<ChartDateUnit>,
    time_zone: DataviewTimeZone,
) -> Vec<String> {
    match (value, unit) {
        (Value::Null, _) => Vec::new(),
        (_, Some(unit)) => date_of(value, key, time_zone)
            .map(|date| bucket_label(date, unit))
            .into_iter()
            .collect(),
        _ => vec![value_text(value)],
    }
}

/// The text a value shows as: numbers in their shortest form, wikilinks as
/// their link text.
#[must_use]
pub fn value_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => link_text(text).unwrap_or_else(|| text.clone()),
        Value::Number(number) => number
            .as_f64()
            .map_or_else(|| number.to_string(), value_text_number),
        Value::Bool(flag) => flag.to_string(),
        Value::Array(values) => values.iter().map(value_text).collect::<Vec<_>>().join(", "),
        Value::Object(_) => value.to_string(),
    }
}

/// A number in its shortest form: `3`, `1.65`.
#[must_use]
pub fn value_text_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value:.0}")
    } else {
        let rounded = (value * 1e6).round() / 1e6;
        rounded.to_string()
    }
}

/// `[[Folder/Note|Alias]]` reads as `Alias`, `[[Folder/Note#Part]]` as `Note`.
fn link_text(text: &str) -> Option<String> {
    let inner = text.trim().strip_prefix("[[")?.strip_suffix("]]")?;
    if let Some((_, alias)) = inner.split_once('|') {
        return Some(alias.trim().to_string());
    }
    let target = inner.split('#').next().unwrap_or(inner);
    let name = target.rsplit('/').next().unwrap_or(target);
    Some(name.strip_suffix(".md").unwrap_or(name).trim().to_string())
}

fn group_key(value: Option<&Value>) -> String {
    value.map_or_else(|| "\u{0}none".to_string(), Value::to_string)
}

fn group_label(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "(No value)".to_string(),
        Some(value) => {
            let text = value_text(value);
            if text.is_empty() {
                "(Empty)".to_string()
            } else {
                text
            }
        }
    }
}

fn dedupe_labels(labels: &mut [String]) {
    let mut seen = HashMap::<String, usize>::new();
    for label in labels.iter_mut() {
        let count = seen.entry(label.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            *label = format!("{label} ({count})");
        }
    }
}

/// The X categories one value contributes: one per list element, none for a
/// null.
fn x_labels(
    value: &Value,
    key: &str,
    unit: Option<ChartDateUnit>,
    time_zone: DataviewTimeZone,
) -> Vec<String> {
    let elements: Vec<&Value> = match value {
        Value::Null => return Vec::new(),
        Value::Array(values) => values.iter().filter(|value| !value.is_null()).collect(),
        other => vec![other],
    };
    elements
        .into_iter()
        .filter_map(|element| {
            if let Some(unit) = unit {
                return date_of(element, key, time_zone).map(|date| bucket_label(date, unit));
            }
            let text = value_text(element);
            if key == "file.folder" && text.is_empty() {
                Some("/".to_string())
            } else {
                Some(text)
            }
        })
        .collect()
}

fn base_axis(x: &str, property_types: &BTreeMap<String, String>) -> ChartAxis {
    match x {
        "file.ctime" | "file.mtime" => ChartAxis::Time,
        "file.size" => ChartAxis::Value,
        _ if x.starts_with("file.") || x.starts_with("formula.") => ChartAxis::Category,
        _ => {
            let name = x.strip_prefix("note.").unwrap_or(x);
            match property_types
                .get(name)
                .map(|kind| kind.to_ascii_lowercase())
            {
                Some(kind) if kind == "datetime" => ChartAxis::Time,
                Some(kind) if kind == "number" => ChartAxis::Value,
                _ => ChartAxis::Category,
            }
        }
    }
}

fn axis_sort_key(label: &str) -> f64 {
    label.parse::<f64>().unwrap_or_else(|_| {
        iso_date_parts(label).map_or(f64::INFINITY, |(date, _)| {
            #[allow(clippy::cast_precision_loss)]
            f64::from(
                date.since(jiff::civil::date(1970, 1, 1))
                    .map_or(0, |span| span.get_days()),
            )
        })
    })
}

fn is_date_axis<'a>(
    x: &str,
    property_types: &BTreeMap<String, String>,
    mut values: impl Iterator<Item = Value> + 'a,
) -> bool {
    if matches!(x, "file.ctime" | "file.mtime") {
        return true;
    }
    let name = x.strip_prefix("note.").unwrap_or(x);
    if property_types
        .get(name)
        .is_some_and(|kind| matches!(kind.to_ascii_lowercase().as_str(), "date" | "datetime"))
    {
        return true;
    }
    values.any(|value| match value {
        Value::String(text) => iso_date_parts(&text).is_some(),
        Value::Array(values) => values
            .iter()
            .any(|value| value.as_str().and_then(iso_date_parts).is_some()),
        _ => false,
    })
}

/// A strict ISO date `YYYY-MM-DD[THH:MM[:SS[.fff]][zone]]`: the calendar
/// date and, when the value carries a zone, its UTC timestamp.
fn iso_date_parts(text: &str) -> Option<(jiff::civil::Date, Option<jiff::Timestamp>)> {
    let text = text.trim();
    let date_text = text.get(..10)?;
    let bytes = date_text.as_bytes();
    if !(bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit()))
    {
        return None;
    }
    let date: jiff::civil::Date = date_text.parse().ok()?;
    let rest = &text[10..];
    if rest.is_empty() {
        return Some((date, None));
    }
    let time = rest.strip_prefix('T')?;
    let zoned = time.ends_with('Z') || time.get(5..).is_some_and(|tail| tail.contains(['+', '-']));
    if zoned {
        let timestamp: jiff::Timestamp = text.parse().ok()?;
        return Some((date, Some(timestamp)));
    }
    let _: jiff::civil::DateTime = text.parse().ok()?;
    Some((date, None))
}

fn date_of(value: &Value, key: &str, time_zone: DataviewTimeZone) -> Option<jiff::civil::Date> {
    match value {
        Value::String(text) => {
            let (date, timestamp) = iso_date_parts(text)?;
            Some(match timestamp {
                Some(timestamp) => local_date(timestamp.as_millisecond(), time_zone)?,
                None => date,
            })
        }
        Value::Number(number) if matches!(key, "file.ctime" | "file.mtime") =>
        {
            #[allow(clippy::cast_possible_truncation)]
            local_date(number.as_f64()? as i64, time_zone)
        }
        _ => None,
    }
}

fn local_date(timestamp_ms: i64, time_zone: DataviewTimeZone) -> Option<jiff::civil::Date> {
    let local = time_zone.localize_utc_ms(timestamp_ms);
    let timestamp = jiff::Timestamp::from_millisecond(local).ok()?;
    Some(timestamp.to_zoned(jiff::tz::TimeZone::UTC).date())
}

fn date_timestamp_ms(value: &Value, key: &str, time_zone: DataviewTimeZone) -> Option<f64> {
    if let Value::String(text) = value {
        let (date, timestamp) = iso_date_parts(text)?;
        #[allow(clippy::cast_precision_loss)]
        return Some(match timestamp {
            Some(timestamp) => timestamp.as_millisecond() as f64,
            None => date
                .to_zoned(jiff::tz::TimeZone::UTC)
                .ok()?
                .timestamp()
                .as_millisecond() as f64,
        });
    }
    let _ = time_zone;
    match value {
        Value::Number(number) if matches!(key, "file.ctime" | "file.mtime") => number.as_f64(),
        _ => None,
    }
}

fn bucket_label(date: jiff::civil::Date, unit: ChartDateUnit) -> String {
    match unit {
        ChartDateUnit::Day => date.strftime("%Y-%m-%d").to_string(),
        ChartDateUnit::Week => {
            let offset = i64::from(date.weekday().to_monday_zero_offset());
            let monday = date
                .checked_sub(jiff::Span::new().days(offset))
                .unwrap_or(date);
            monday.strftime("%Y-%m-%d").to_string()
        }
        ChartDateUnit::Month => date.strftime("%Y-%m").to_string(),
        ChartDateUnit::Year => date.strftime("%Y").to_string(),
        ChartDateUnit::Quarter => format!("{}-Q{}", date.year(), (date.month() - 1) / 3 + 1),
        ChartDateUnit::SundayWeek => {
            let offset = i64::from(date.weekday().to_sunday_zero_offset());
            date.checked_sub(jiff::Span::new().days(offset))
                .unwrap_or(date)
                .strftime("%Y-%m-%d")
                .to_string()
        }
        ChartDateUnit::MonthOfYear => {
            MONTHS[usize::try_from(date.month() - 1).unwrap_or(0)].to_string()
        }
        ChartDateUnit::Weekday => {
            WEEKDAYS[usize::from(date.weekday().to_sunday_zero_offset().unsigned_abs())].to_string()
        }
        ChartDateUnit::DayOfMonth => date.day().to_string(),
    }
}

/// A bucket label's place in time order: parts of the date (weekdays,
/// months, days of the month) in their calendar order.
fn bucket_sort_key(label: &str, unit: ChartDateUnit) -> String {
    let position = match unit {
        ChartDateUnit::Weekday => WEEKDAYS.iter().position(|day| *day == label),
        ChartDateUnit::MonthOfYear => MONTHS.iter().position(|month| *month == label),
        ChartDateUnit::DayOfMonth => label.parse().ok(),
        _ => return label.to_string(),
    };
    position.map_or_else(|| format!("~{label}"), |position| format!("{position:04}"))
}

fn bucket_start(label: &str, unit: ChartDateUnit) -> Option<jiff::civil::Date> {
    let full = match unit {
        ChartDateUnit::Day | ChartDateUnit::Week | ChartDateUnit::SundayWeek => label.to_string(),
        ChartDateUnit::Month => format!("{label}-01"),
        ChartDateUnit::Year => format!("{label}-01-01"),
        ChartDateUnit::Quarter => {
            let (year, quarter) = label.split_once("-Q")?;
            let month = (quarter.parse::<u8>().ok()?.checked_sub(1)?) * 3 + 1;
            format!("{year}-{month:02}-01")
        }
        _ => return None,
    };
    full.parse().ok()
}

fn next_bucket(date: jiff::civil::Date, unit: ChartDateUnit) -> Option<jiff::civil::Date> {
    let span = match unit {
        ChartDateUnit::Day => jiff::Span::new().days(1),
        ChartDateUnit::Week | ChartDateUnit::SundayWeek => jiff::Span::new().weeks(1),
        ChartDateUnit::Month => jiff::Span::new().months(1),
        ChartDateUnit::Year => jiff::Span::new().years(1),
        ChartDateUnit::Quarter => jiff::Span::new().months(3),
        _ => return None,
    };
    date.checked_add(span).ok()
}

/// Every bucket from the first category to the last; `None` when there is
/// nothing to fill.
fn fill_date_gaps(
    categories: &[String],
    unit: ChartDateUnit,
    descending: bool,
) -> Result<Option<Vec<String>>, String> {
    let mut starts: Vec<jiff::civil::Date> = categories
        .iter()
        .filter_map(|label| bucket_start(label, unit))
        .collect();
    starts.sort();
    let (Some(first), Some(last)) = (starts.first().copied(), starts.last().copied()) else {
        return Ok(None);
    };
    let mut filled = Vec::new();
    let mut current = first;
    while current <= last {
        if filled.len() >= MAX_DATE_PERIODS {
            return Err(format!(
                "the date range exceeds {MAX_DATE_PERIODS} periods; gaps are not filled"
            ));
        }
        filled.push(bucket_label(current, unit));
        let Some(next) = next_bucket(current, unit) else {
            break;
        };
        current = next;
    }
    if descending {
        filled.reverse();
    }
    Ok(Some(filled))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(path: &str, cells: Value, group: Option<Value>) -> BasesRow {
        BasesRow {
            document_path: path.to_string(),
            file_name: path.trim_end_matches(".md").to_string(),
            file_ext: "md".to_string(),
            file_mtime: 0,
            properties: json!({}),
            formulas: BTreeMap::new(),
            cells: match cells {
                Value::Object(cells) => cells.into_iter().collect(),
                other => panic!("cells must be an object: {other}"),
            },
            group_value: group,
            wb: None,
        }
    }

    fn chart(
        kind: ChartKind,
        config: Value,
        group_by: Option<&str>,
        rows: &[BasesRow],
    ) -> (Option<BasesChart>, Vec<BasesDiagnostic>) {
        let Value::Object(config) = config else {
            panic!("config must be an object");
        };
        let types = BTreeMap::new();
        let display = |key: &str| key.to_string();
        let context = ChartViewContext {
            plugin: ChartPlugin::ChartViews(kind),
            view_name: Some("v"),
            plugin_config: &config,
            chart_source: None,
            columns: &[],
            group_by,
            sort_by: None,
            sort_descending: false,
            display_name: &display,
            property_types: &types,
            time_zone: DataviewTimeZone::FixedOffsetMinutes(0),
        };
        let mut diagnostics = Vec::new();
        let chart = build_chart(&context, rows, &mut diagnostics);
        (chart, diagnostics)
    }

    #[allow(clippy::needless_pass_by_value)] // called with `json!` literals
    fn agate(spec: Value, rows: &[BasesRow]) -> BasesChart {
        let config = json!({"spec": spec});
        let Value::Object(config) = config else {
            unreachable!()
        };
        let types = BTreeMap::new();
        let display = |key: &str| key.to_string();
        let context = ChartViewContext {
            plugin: ChartPlugin::Agate,
            view_name: Some("v"),
            plugin_config: &config,
            chart_source: None,
            columns: &[],
            group_by: None,
            sort_by: None,
            sort_descending: false,
            display_name: &display,
            property_types: &types,
            time_zone: DataviewTimeZone::FixedOffsetMinutes(0),
        };
        let mut diagnostics = Vec::new();
        let chart = build_chart(&context, rows, &mut diagnostics);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        chart.expect("a chart")
    }

    fn agate_rows() -> Vec<BasesRow> {
        vec![
            row(
                "a.md",
                json!({"note.date": "2026-11-30", "note.rating": 1, "note.status": "done",
                    "note.project": "A"}),
                None,
            ),
            row(
                "b.md",
                json!({"note.date": "2026-12-01", "note.rating": 3.5, "note.status": "open",
                    "note.project": "B"}),
                None,
            ),
            row(
                "c.md",
                json!({"note.date": "2026-12-06", "note.rating": 7, "note.status": "done",
                    "note.project": "A"}),
                None,
            ),
            row(
                "d.md",
                json!({"note.date": null, "note.rating": null, "note.status": "",
                    "note.project": "A"}),
                None,
            ),
        ]
    }

    #[test]
    fn agate_filters_bins_and_heatmaps_are_computed() {
        let rows = agate_rows();
        let bars = agate(
            json!({
                "mark": "bar",
                "encoding": {"x": {"field": "note.status", "type": "nominal"},
                    "y": {"aggregate": "count"}},
                "transform": [{"filter": "isValid(datum.note.status) && datum.note.status !== ''"}]
            }),
            &rows,
        );
        assert_eq!(bars.measures[0].categories, ["done", "open"]);
        assert_eq!(bars.measures[0].series[0].values, [Some(2.0), Some(1.0)]);

        let histogram = agate(
            json!({"mark": "bar", "encoding": {
                "x": {"field": "note.rating", "type": "quantitative", "bin": {"maxbins": 3}},
                "y": {"aggregate": "count"}}}),
            &rows,
        );
        let measure = &histogram.measures[0];
        assert_eq!(measure.categories, ["0–2", "2–4", "4–6", "6–8"]);
        assert_eq!(
            measure.series[0].values,
            [Some(1.0), Some(1.0), None, Some(1.0)]
        );
        assert_eq!(measure.series[0].paths[3], ["c.md"]);

        let calendar = agate(
            json!({
                "transform": [{"filter": "isValid(datum[\"note\"][\"date\"])"}],
                "mark": "rect",
                "encoding": {
                    "x": {"field": "note.date", "timeUnit": "yearweek", "type": "ordinal"},
                    "y": {"field": "note.date", "timeUnit": "day", "type": "ordinal"},
                    "color": {"aggregate": "count", "type": "quantitative"}
                }
            }),
            &rows,
        );
        assert_eq!(calendar.kind, ChartKind::Heatmap);
        let measure = &calendar.measures[0];
        // Weeks start on Sunday, as in Vega-Lite.
        assert_eq!(measure.categories, ["2026-11-29", "2026-12-06"]);
        let days: Vec<&str> = measure.series.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(days, ["Sun", "Mon", "Tue"]);
        assert_eq!(measure.series[0].values, [None, Some(1.0)]);
        assert_eq!(measure.series[1].values, [Some(1.0), None]);
    }

    #[test]
    fn agate_facets_and_concats_make_panels() {
        let rows = agate_rows();
        let faceted = agate(
            json!({
                "facet": {"field": "note.project"},
                "spec": {"mark": "bar", "encoding": {
                    "x": {"field": "note.status", "type": "nominal"},
                    "y": {"aggregate": "count"}}},
                "transform": [{"filter": {"field": "note.status", "oneOf": ["done", "open"]}}]
            }),
            &rows,
        );
        assert!(faceted.measures.is_empty());
        let titles: Vec<_> = faceted
            .panels
            .iter()
            .map(|panel| panel.title.as_deref().unwrap_or(""))
            .collect();
        assert_eq!(titles, ["A", "B"]);
        assert_eq!(faceted.panels[0].measures[0].categories, ["done"]);
        assert_eq!(faceted.panels[0].measures[0].series[0].values, [Some(2.0)]);

        let concat = agate(
            json!({"vconcat": [
                {"mark": "bar", "encoding": {"x": {"field": "note.project", "type": "nominal"},
                    "y": {"aggregate": "count"}}},
                {"mark": "line", "encoding": {
                    "x": {"field": "note.date", "type": "temporal", "timeUnit": "yearmonth"},
                    "y": {"field": "note.rating", "aggregate": "sum"}}}
            ]}),
            &rows,
        );
        assert_eq!(concat.panels.len(), 2);
        assert_eq!(concat.panels[1].kind, ChartKind::Line);
        assert_eq!(
            concat.panels[1].measures[0].categories,
            ["2026-11", "2026-12"]
        );

        let config = json!({"spec": {
            "facet": {"field": "note.project"},
            "spec": {"mark": "bar", "encoding": {"x": {"field": "note.status", "type": "nominal"},
                "y": {"aggregate": "count"}}},
            "transform": [{"filter": "datum.note.rating > 2"}]}});
        let Value::Object(config) = config else {
            unreachable!()
        };
        let keys = chart_value_keys(ChartPlugin::Agate, &config, &[], None);
        for key in ["note.status", "note.project", "note.rating"] {
            assert!(keys.iter().any(|k| k == key), "{key} in {keys:?}");
        }
    }

    #[test]
    fn date_parts_and_quarters_bucket_in_calendar_order() {
        let date = jiff::civil::date(2026, 12, 6);
        assert_eq!(bucket_label(date, ChartDateUnit::Weekday), "Sun");
        assert_eq!(bucket_label(date, ChartDateUnit::MonthOfYear), "Dec");
        assert_eq!(bucket_label(date, ChartDateUnit::DayOfMonth), "6");
        assert_eq!(bucket_label(date, ChartDateUnit::Quarter), "2026-Q4");
        assert_eq!(bucket_label(date, ChartDateUnit::SundayWeek), "2026-12-06");
        assert_eq!(
            bucket_label(jiff::civil::date(2026, 12, 5), ChartDateUnit::SundayWeek),
            "2026-11-29"
        );
        assert_eq!(
            bucket_start("2026-Q4", ChartDateUnit::Quarter),
            Some(jiff::civil::date(2026, 10, 1))
        );
        let mut months = vec!["Oct", "Feb", "Dec"];
        months.sort_by_key(|label| bucket_sort_key(label, ChartDateUnit::MonthOfYear));
        assert_eq!(months, ["Feb", "Oct", "Dec"]);
        let mut days = vec!["10", "9", "1"];
        days.sort_by_key(|label| bucket_sort_key(label, ChartDateUnit::DayOfMonth));
        assert_eq!(days, ["1", "9", "10"]);
    }

    #[test]
    fn row_filters_compare_like_javascript() {
        let filter = |op, value: Value| RowFilter::Compare {
            property: "note.n".to_string(),
            op,
            value,
        };
        let with = |value: Value| row("a.md", json!({ "note.n": value }), None);
        assert!(filter(FilterOp::Gt, json!(2)).passes(&with(json!(3))));
        assert!(filter(FilterOp::Gt, json!(2)).passes(&with(json!("3"))));
        assert!(!filter(FilterOp::Gt, json!(2)).passes(&with(Value::Null)));
        assert!(filter(FilterOp::Ne, json!("")).passes(&with(Value::Null)));
        assert!(filter(FilterOp::Eq, json!("done")).passes(&with(json!("done"))));
        assert!(!RowFilter::Valid("note.n".to_string()).passes(&with(Value::Null)));
        let range = RowFilter::Range {
            property: "note.n".to_string(),
            low: Some(1.0),
            high: None,
        };
        assert!(range.passes(&with(json!(5))));
        assert!(!range.passes(&with(json!(0))));
    }

    #[test]
    fn counts_completed_tasks_per_month() {
        let rows = [
            row(
                "a.md",
                json!({"note.done": "2026-09-03", "file.name": "a"}),
                None,
            ),
            row(
                "b.md",
                json!({"note.done": "2026-09-28T10:00", "file.name": "b"}),
                None,
            ),
            row(
                "c.md",
                json!({"note.done": "2026-11-01", "file.name": "c"}),
                None,
            ),
            row("d.md", json!({"note.done": null, "file.name": "d"}), None),
            row("e.md", json!({"note.done": "soon", "file.name": "e"}), None),
        ];
        let config = json!({
            "x": "note.done",
            "y": ["file.name"],
            "aggregate:file.name": "Count",
            "x-date-grouping": {"property": "note.done", "unit": "month"},
            "min-y-override": "0",
        });
        let (chart, diagnostics) = chart(ChartKind::Bar, config.clone(), None, &rows);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let chart = chart.unwrap();
        assert_eq!(chart.x.date_unit, Some(ChartDateUnit::Month));
        assert_eq!(chart.y_min, Some(0.0));
        let measure = &chart.measures[0];
        assert_eq!(measure.aggregation, ChartAggregation::Count);
        assert_eq!(measure.categories, ["2026-09", "2026-11"]);
        assert_eq!(measure.series[0].name, "All files");
        assert_eq!(measure.series[0].values, [Some(2.0), Some(1.0)]);

        let mut gaps = config;
        gaps["x-date-gaps"] = json!({"property": "note.done", "enabled": true});
        let chart = chart_with(ChartKind::Bar, gaps, &rows);
        let measure = &chart.measures[0];
        assert_eq!(measure.categories, ["2026-09", "2026-10", "2026-11"]);
        assert_eq!(measure.series[0].values, [Some(2.0), None, Some(1.0)]);
    }

    fn chart_with(kind: ChartKind, config: Value, rows: &[BasesRow]) -> BasesChart {
        chart(kind, config, None, rows).0.unwrap()
    }

    #[test]
    fn weeks_start_on_monday_and_stale_groupings_are_ignored() {
        let rows = [
            row("a.md", json!({"note.done": "2026-12-02"}), None),
            row("b.md", json!({"note.done": "2026-12-06"}), None),
            row("c.md", json!({"note.done": "2026-12-07"}), None),
        ];
        let config = json!({
            "x": "note.done",
            "y": ["note.done"],
            "aggregate:note.done": "Count",
            "x-date-grouping": {"property": "note.done", "unit": "week"},
        });
        let chart = chart_with(ChartKind::Line, config, &rows);
        assert_eq!(chart.measures[0].categories, ["2026-11-30", "2026-12-07"]);
        assert_eq!(chart.measures[0].series[0].values, [Some(2.0), Some(1.0)]);

        // The grouping names another property: X stays exact.
        let config = json!({
            "x": "note.done",
            "y": ["note.done"],
            "aggregate:note.done": "Count",
            "x-date-grouping": {"property": "note.other", "unit": "week"},
        });
        let chart = chart_with(ChartKind::Line, config, &rows);
        assert_eq!(chart.x.date_unit, None);
        assert_eq!(chart.measures[0].categories.len(), 3);
    }

    #[test]
    fn list_values_explode_and_links_read_as_their_text() {
        let rows = [
            row(
                "a.md",
                json!({"note.projects": ["[[Projects/Alpha]]", "[[Beta|B]]"], "file.name": "a"}),
                None,
            ),
            row(
                "b.md",
                json!({"note.projects": ["[[Projects/Alpha]]"], "file.name": "b"}),
                None,
            ),
            row("c.md", json!({"note.projects": [], "file.name": "c"}), None),
        ];
        let config =
            json!({"x": "note.projects", "y": ["file.name"], "aggregate:file.name": "Count"});
        let chart = chart_with(ChartKind::Bar, config, &rows);
        assert_eq!(chart.measures[0].categories, ["Alpha", "B"]);
        assert_eq!(chart.measures[0].series[0].values, [Some(2.0), Some(1.0)]);
    }

    #[test]
    fn aggregations_follow_the_plugin() {
        let rows = [
            row(
                "a.md",
                json!({"note.m": "A", "note.grade": 1.3}),
                Some(json!("done")),
            ),
            row(
                "b.md",
                json!({"note.m": "A", "note.grade": "2.0"}),
                Some(json!("done")),
            ),
            row(
                "c.md",
                json!({"note.m": "A", "note.grade": "n/a"}),
                Some(json!("open")),
            ),
            row(
                "d.md",
                json!({"note.m": "B", "note.grade": 3}),
                Some(json!(null)),
            ),
        ];
        let values = |aggregation: &str| {
            let config =
                json!({"x": "note.m", "y": ["note.grade"], "aggregate:note.grade": aggregation});
            let chart = chart(ChartKind::Bar, config, Some("note.state"), &rows)
                .0
                .unwrap();
            chart.measures[0]
                .series
                .iter()
                .map(|series| (series.name.clone(), series.values.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            values("Average"),
            [
                ("done".to_string(), vec![Some(1.65), None]),
                ("(No value)".to_string(), vec![None, Some(3.0)]),
            ]
        );
        // Count counts any non-null value, numeric or not.
        assert_eq!(
            values("Count"),
            [
                ("done".to_string(), vec![Some(2.0), None]),
                ("open".to_string(), vec![Some(1.0), None]),
                ("(No value)".to_string(), vec![None, Some(1.0)]),
            ]
        );
        assert_eq!(values("Max")[0].1, vec![Some(2.0), None]);
        // Absent aggregation sums.
        let config = json!({"x": "note.m", "y": ["note.grade"]});
        let chart = chart_with(ChartKind::Bar, config, &rows);
        assert_eq!(chart.measures[0].aggregation, ChartAggregation::Sum);
        assert_eq!(chart.measures[0].series[0].values, [Some(3.3), Some(3.0)]);
    }

    #[test]
    fn scatter_keeps_every_point_and_bad_overrides_warn() {
        let rows = [
            row(
                "a.md",
                json!({"note.effort": 3, "note.impact": 40, "note.name": "A"}),
                None,
            ),
            row("b.md", json!({"note.effort": "8", "note.impact": 90}), None),
            row(
                "c.md",
                json!({"note.effort": null, "note.impact": 10}),
                None,
            ),
        ];
        let config = json!({
            "x": "note.effort",
            "y": ["note.impact"],
            "label-property": "note.name",
            "max-y-override": "lots",
        });
        let (chart, diagnostics) = chart(ChartKind::Scatter, config, None, &rows);
        let chart = chart.unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].message.contains("max-y-override"));
        let points = &chart.measures[0].series[0].points;
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].label.as_deref(), Some("A"));
        assert!((points[1].x - 8.0).abs() < f64::EPSILON);
    }

    #[test]
    fn y_falls_back_to_order_and_missing_x_warns() {
        let (chart, diagnostics) = chart(ChartKind::Pie, json!({"y": ["note.a"]}), None, &[]);
        assert!(chart.is_none());
        assert!(diagnostics[0].message.contains("no `x`"));
        assert_eq!(
            measure_properties(
                json!({"y": "nope"}).as_object().unwrap(),
                &[
                    "file.name".to_string(),
                    "status".to_string(),
                    "file.name".to_string()
                ]
            ),
            ["file.name"]
        );
    }

    #[test]
    fn duplicate_series_labels_are_numbered() {
        let mut labels = vec!["a".to_string(), "b".to_string(), "a".to_string()];
        dedupe_labels(&mut labels);
        assert_eq!(labels, ["a", "b", "a (2)"]);
    }

    #[test]
    fn chart_views_draw_values_rings_and_dark_colors_by_default() {
        let read = |kind: ChartKind, config: serde_json::Value| {
            let Value::Object(config) = config else {
                unreachable!()
            };
            chart_views_spec(kind, &config, &[], &mut |_, _| {}).expect("spec")
        };
        let bar = read(
            ChartKind::Bar,
            serde_json::json!({"x": "note.a", "y": ["note.b"]}),
        );
        assert!(
            bar.style.value_labels,
            "bar values are shown unless turned off"
        );
        assert!(!bar.style.donut && !bar.style.sync_y);
        assert_eq!(bar.dark_palette[0], "#8BA9C3");
        let pie = read(
            ChartKind::Pie,
            serde_json::json!({"x": "note.a", "show-labels": false}),
        );
        assert!(pie.style.donut && !pie.style.value_labels);
        let radar = read(
            ChartKind::Radar,
            serde_json::json!({"x": "note.a", "show-fill": false, "sync-y-axes": true}),
        );
        assert!(radar.style.hide_radar_fill && radar.style.sync_y);
        let line = read(ChartKind::Line, serde_json::json!({"x": "note.a"}));
        assert!(!line.style.value_labels);
    }

    #[test]
    fn iso_dates_are_strict() {
        assert!(iso_date_parts("2026-12-02").is_some());
        assert!(iso_date_parts("2026-12-02T10:30").is_some());
        assert!(iso_date_parts("2026-12-02T23:30:00-05:00")
            .unwrap()
            .1
            .is_some());
        assert!(iso_date_parts("2026-1-2").is_none());
        assert!(iso_date_parts("December 2").is_none());
        let late = json!("2026-12-02T23:30:00-05:00");
        assert_eq!(
            date_of(&late, "note.d", DataviewTimeZone::FixedOffsetMinutes(0)),
            Some(jiff::civil::date(2026, 12, 3))
        );
    }
}
