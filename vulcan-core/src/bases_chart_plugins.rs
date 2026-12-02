//! Chart plugins' saved views, read into one [`ChartSpec`].
//!
//! - Bases Chart Views 1.3.1 (`chart-bar`, `chart-line`, `chart-area`,
//!   `chart-pie`, `chart-radar`, `chart-scatter`): see
//!   [`crate::bases_charts::chart_views_spec`]; its palettes and per-group
//!   colours are here. Its `chart-ai` views store a raw `ECharts` option,
//!   drawn as stored ([`echarts_chart`]).
//! - Charts for Bases 0.9.2 (`chart`): bar and line charts whose measures are
//!   the view's columns ([`charts_for_bases_spec`]).
//! - Agate 0.7.2 (`agate`): a Vega-Lite spec, inline or in a file; the common
//!   single-mark subset is read ([`vega_lite_spec`]).
//!
//! `docs/specs/bases-plugin-views.md` is the contract.

use crate::bases_charts::{
    chart_views_spec, value_text, BasesChart, BasesChartMeasure, BasesChartPoint, BasesChartSeries,
    BasesChartX, CategoryOrder, ChartAggregation, ChartAxis, ChartCurve, ChartDateUnit, ChartKind,
    ChartLayout, ChartLegend, ChartSpec, ChartStyle, GridLine, LineDash, MeasureSpec,
    ReferenceLine, SeriesSource,
};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// The chart plugin a view type belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChartPlugin {
    /// Bases Chart Views' data charts.
    ChartViews(ChartKind),
    /// Bases Chart Views' `chart-ai`: a stored `ECharts` option.
    EchartsOption,
    /// Charts for Bases' `chart`.
    ChartsForBases,
    /// Agate's `agate`.
    Agate,
}

impl ChartPlugin {
    /// The chart plugin whose view type this is; `None` for other types.
    #[must_use]
    pub fn from_view_type(view_type: &str) -> Option<Self> {
        if let Some(kind) = ChartKind::from_view_type(view_type) {
            return Some(Self::ChartViews(kind));
        }
        match view_type {
            "chart-ai" => Some(Self::EchartsOption),
            "chart" => Some(Self::ChartsForBases),
            "agate" => Some(Self::Agate),
            _ => None,
        }
    }
}

/// How a view's chart is made.
pub(crate) enum ChartPlan {
    /// Computed over the view's rows.
    Rows(Box<ChartSpec>),
    /// Stored whole in the view (`chart-ai`).
    Fixed(Box<BasesChart>),
    /// The view's chart uses something Vulcan cannot draw; the reason.
    Unsupported(String),
}

/// Read a chart view's keys. `warn` reports a key that is wrong (with the
/// key); `None` means the view has no chart.
pub(crate) fn plan_chart(
    plugin: ChartPlugin,
    config: &Map<String, Value>,
    columns: &[String],
    chart_source: Option<&Value>,
    warn: &mut dyn FnMut(&str, String),
) -> Option<ChartPlan> {
    match plugin {
        ChartPlugin::ChartViews(kind) => chart_views_spec(kind, config, columns, warn)
            .map(|spec| ChartPlan::Rows(Box::new(spec))),
        ChartPlugin::ChartsForBases => Some(ChartPlan::Rows(Box::new(charts_for_bases_spec(
            config, columns,
        )))),
        ChartPlugin::EchartsOption => match config.get("echarts-option") {
            None | Some(Value::Null) => {
                warn(
                    "echarts-option",
                    "chart-ai view has no `echarts-option`; it shows no chart".to_string(),
                );
                None
            }
            Some(option) => Some(match echarts_chart(option) {
                Ok(chart) => ChartPlan::Fixed(Box::new(chart)),
                Err(reason) => ChartPlan::Unsupported(format!("its ECharts option uses {reason}")),
            }),
        },
        ChartPlugin::Agate => {
            let spec = match agate_spec_value(config, chart_source) {
                Ok(Some(spec)) => spec,
                Ok(None) => {
                    warn(
                        "spec",
                        "Agate view has no `spec` or readable `specFile`; it shows no chart"
                            .to_string(),
                    );
                    return None;
                }
                Err(message) => {
                    warn("spec", message);
                    return None;
                }
            };
            Some(match vega_lite_spec(&spec) {
                Ok(spec) => ChartPlan::Rows(Box::new(spec)),
                Err(reason) => ChartPlan::Unsupported(format!("its Vega-Lite spec uses {reason}")),
            })
        }
    }
}

// ── Bases Chart Views: palettes ──────────────────────────────────────────────

/// Bases Chart Views' palettes in the plugin's order: light, then dark.
#[rustfmt::skip]
const CHART_VIEWS_PALETTES: [(&str, [&str; 8], [&str; 8]); 13] = [
    ("auto", ["#6B8EAD", "#88A28A", "#C0A269", "#BA8774", "#9C8AA5", "#74A29E", "#B68D9B", "#9B958B"],
        ["#8BA9C3", "#A0B69E", "#CCB47E", "#CC9A87", "#B2A0BB", "#91B8B3", "#C5A1AE", "#ADA79D"]),
    ("colorful", ["#5785B1", "#6D9875", "#B99A4F", "#C27A62", "#A17FB1", "#5A9F9A", "#BF829A", "#BD6E69"],
        ["#88B0D2", "#9BBDA0", "#D0B575", "#D6A08A", "#BCA0C9", "#8DBFB9", "#D1A2B4", "#D59B96"]),
    ("earth", ["#B37660", "#858B5E", "#B19550", "#8C7060", "#7B987C", "#A36B58", "#9C8C79", "#9A7C85"],
        ["#CEA08B", "#AFB184", "#CEB77D", "#B49B88", "#A3B8A0", "#C6937D", "#BDB09C", "#BCA0A7"]),
    ("coastal", ["#476C89", "#5D9795", "#B2A078", "#7197B6", "#7F9F8E", "#7D889D", "#B68E7C", "#8A9DA8"],
        ["#83A5C0", "#8CBAB6", "#CFBF99", "#9AB8D0", "#A2BDAC", "#A2AEC2", "#CFAD98", "#ADBFC9"]),
    ("gray", ["#70706D", "#7E7E7B", "#8D8D89", "#9B9B97", "#A9A9A6", "#B7B7B4", "#C6C6C2", "#D4D4D0"],
        ["#ACACAC", "#A3A3A3", "#9A9A9A", "#919191", "#888888", "#808080", "#777777", "#6E6E6E"]),
    ("blue", ["#5E86AC", "#6D92B4", "#7D9DBC", "#8CA9C4", "#9CB5CD", "#ABC1D5", "#BBCCDD", "#CAD8E5"],
        ["#90AFC8", "#84A6C2", "#789EBD", "#6C95B7", "#608CB1", "#5484AB", "#4E7B9F", "#487193"]),
    ("green", ["#5E9673", "#6DA080", "#7CAA8D", "#8BB49A", "#99BFA7", "#A8C9B4", "#B7D3C1", "#C6DDCE"],
        ["#97C1A8", "#8CBA9F", "#81B395", "#76AD8C", "#6BA682", "#609F79", "#599471", "#528968"]),
    ("yellow", ["#C4A351", "#C9AB5F", "#CEB46E", "#D3BC7C", "#D9C48B", "#DECC99", "#E3D5A8", "#E8DDB6"],
        ["#D4BD84", "#CFB677", "#CBAF6A", "#C6A85D", "#C1A150", "#BD9A42", "#AF8F3E", "#A28439"]),
    ("purple", ["#9B7DB4", "#A489BB", "#AE95C3", "#B7A1CA", "#C1ACD1", "#CAB8D8", "#D4C4E0", "#DDD0E7"],
        ["#BCA8CB", "#B49DC4", "#AB92BD", "#A387B7", "#9A7BB0", "#9270A9", "#8965A3", "#805C9A"]),
    ("teal", ["#5E9C9B", "#6DA5A4", "#7BAFAD", "#8AB8B6", "#98C2C0", "#A7CBC9", "#B5D5D2", "#C4DEDB"],
        ["#93C5C4", "#88BFBE", "#7CB8B7", "#70B2B1", "#65ACAB", "#59A6A4", "#539A99", "#4D8F8D"]),
    ("orange", ["#CA8B60", "#CF956D", "#D39E7A", "#D8A887", "#DCB293", "#E1BCA0", "#E5C5AD", "#EACFBA"],
        ["#CDA58B", "#C89C7E", "#C39272", "#BD8965", "#B87F59", "#B2754D", "#A66D47", "#9A6542"]),
    ("pink", ["#BA7F9B", "#C08AA4", "#C796AD", "#CDA1B6", "#D3ACBF", "#D9B7C8", "#E0C3D1", "#E6CEDA"],
        ["#CAA1B4", "#C496AB", "#BD8AA1", "#B77F98", "#B1748F", "#AA6886", "#A45D7D", "#995674"]),
    ("red", ["#C17B73", "#C7867F", "#CC928B", "#D29D97", "#D7A9A3", "#DDB4AF", "#E2C0BB", "#E8CBC7"],
        ["#D29F9B", "#CC948E", "#C78882", "#C17C76", "#BC7069", "#B6655D", "#B15951", "#A5524A"]),
];

/// The light and dark colours of a `color-palette`; an unknown or missing
/// one is `auto`.
pub(crate) fn chart_views_palette(name: Option<&str>) -> (Vec<String>, Vec<String>) {
    let (_, light, dark) = CHART_VIEWS_PALETTES
        .iter()
        .find(|(id, _, _)| Some(*id) == name)
        .unwrap_or(&CHART_VIEWS_PALETTES[0]);
    (strings(light), strings(dark))
}

fn strings(colors: &[&str]) -> Vec<String> {
    colors.iter().map(|color| (*color).to_string()).collect()
}

/// `group-colors` overrides by series name. Keys are the plugin's encoded
/// group values (`["String","Work"]`, `["Null"]`); a value is a palette
/// (its first colour, light and dark) or a custom `#RRGGBB` (both).
pub(crate) fn chart_views_group_colors(
    value: Option<&Value>,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut colors = BTreeMap::new();
    let mut dark_colors = BTreeMap::new();
    let Some(overrides) = value
        .and_then(|value| value.get("overrides"))
        .and_then(Value::as_object)
    else {
        return (colors, dark_colors);
    };
    for (key, color) in overrides {
        let Some(name) = group_color_name(key) else {
            continue;
        };
        let color = match (
            color.get("type").and_then(Value::as_str),
            color.get("value").and_then(Value::as_str),
        ) {
            (Some("preset"), Some(palette)) => CHART_VIEWS_PALETTES
                .iter()
                .find(|(id, _, _)| *id == palette)
                .map(|(_, light, dark)| (light[0].to_string(), Some(dark[0].to_string()))),
            (Some("custom"), Some(hex)) => safe_color(hex).map(|color| (color, None)),
            _ => None,
        };
        if let Some((color, dark)) = color {
            if let Some(dark) = dark {
                dark_colors.insert(name.clone(), dark);
            }
            colors.insert(name, color);
        }
    }
    (colors, dark_colors)
}

/// The series name a `group-colors` key stands for.
fn group_color_name(key: &str) -> Option<String> {
    let parts: Vec<Value> = serde_json::from_str(key).ok()?;
    match parts.as_slice() {
        [Value::String(kind)] if kind == "Null" => Some("(No value)".to_string()),
        [_, value] => {
            let text = value_text(value);
            Some(if text.is_empty() {
                "(Empty)".to_string()
            } else {
                text
            })
        }
        _ => None,
    }
}

// ── Charts for Bases ─────────────────────────────────────────────────────────

/// Obsidian's default (light) theme colours, for the CSS variables Charts for
/// Bases colours with.
const OBSIDIAN_COLORS: [(&str, &str, &str); 10] = [
    ("--color-red", "#e93147", "#fb464c"),
    ("--color-orange", "#ec7500", "#e9973f"),
    ("--color-yellow", "#e0ac00", "#e0de71"),
    ("--color-green", "#08b94e", "#44cf6e"),
    ("--color-cyan", "#00bfbc", "#53dfdd"),
    ("--color-blue", "#086ddd", "#027aff"),
    ("--color-purple", "#7852ee", "#a882ff"),
    ("--color-pink", "#d53984", "#fa99cd"),
    ("--interactive-accent", "#8a5cf5", "#8a5cf5"),
    ("--text-error", "#e93147", "#fb464c"),
];

/// A property id from a Charts for Bases key, which may omit `note.`.
fn property_id(key: &str) -> String {
    let key = key.trim();
    if ["file.", "note.", "formula."]
        .iter()
        .any(|prefix| key.starts_with(prefix))
    {
        key.to_string()
    } else {
        format!("note.{key}")
    }
}

/// Read a Charts for Bases `chart` view: X is `xAxis` (default `file.name`),
/// every column is a measure, `aggregation` is `none` (a category per row)
/// or `sum` (a category per X label), and `seriesBy` splits sums into
/// series. The view's `groupBy` is not used.
pub(crate) fn charts_for_bases_spec(config: &Map<String, Value>, columns: &[String]) -> ChartSpec {
    let text = |key: &str| {
        config
            .get(key)
            .map(|value| match value {
                Value::String(text) => text.trim().to_string(),
                Value::Null => String::new(),
                other => other.to_string(),
            })
            .filter(|text| !text.is_empty())
    };
    let kind = match (text("chartType").as_deref(), text("lineArea").as_deref()) {
        (None | Some("bar"), _) => ChartKind::Bar,
        (_, Some("fill" | "gradient")) => ChartKind::Area,
        _ => ChartKind::Line,
    };
    let sum = text("aggregation").as_deref() == Some("sum");
    let aggregation = if sum {
        ChartAggregation::Sum
    } else {
        ChartAggregation::None
    };
    let x = property_id(text("xAxis").as_deref().unwrap_or("file.name"));
    let mut measures = Vec::<MeasureSpec>::new();
    for column in columns {
        let property = property_id(column);
        if !measures.iter().any(|measure| measure.property == property) {
            measures.push(MeasureSpec {
                property,
                aggregation,
                title: None,
            });
        }
    }
    let mut spec = ChartSpec::new(kind, x, measures);
    // A missing or unreadable minimum is 0, as in the plugin.
    spec.y_min = Some(
        text("yMin")
            .and_then(|value| value.parse::<f64>().ok())
            .unwrap_or(0.0),
    );
    spec.y_max = text("yMax").and_then(|value| value.parse::<f64>().ok());
    spec.axis = Some(ChartAxis::Category);
    spec.series = match text("seriesBy") {
        Some(series_by) if sum => SeriesSource::Property(property_id(&series_by)),
        _ => SeriesSource::Measure,
    };
    spec.per_row_categories = !sum;
    spec.keep_empty_categories = true;
    spec.explode_lists = false;
    spec.loose_numbers = true;
    spec.missing_x_is_file_name = true;
    let colors: Vec<(String, String)> =
        config
            .get("colors")
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |colors| {
                colors
                    .iter()
                    .filter_map(Value::as_str)
                    .filter_map(css_color)
                    .collect()
            });
    let colors = if colors.is_empty() {
        let accent = matches!(spec.series, SeriesSource::Measure) && spec.measures.len() <= 1;
        let names: &[&str] = if accent {
            &["--interactive-accent"]
        } else {
            &[
                "--color-red",
                "--color-orange",
                "--color-yellow",
                "--color-green",
                "--color-cyan",
                "--color-blue",
                "--color-purple",
                "--color-pink",
            ]
        };
        names
            .iter()
            .filter_map(|name| obsidian_color(name))
            .collect()
    } else {
        colors
    };
    (spec.palette, spec.dark_palette) = colors.into_iter().unzip();
    charts_for_bases_style(&mut spec.style, kind, &text, config);
    spec
}

/// Charts for Bases' presentation settings, with its defaults.
fn charts_for_bases_style(
    style: &mut ChartStyle,
    kind: ChartKind,
    text: &dyn Fn(&str) -> Option<String>,
    config: &Map<String, Value>,
) {
    let flag = |key: &str, default: bool| crate::bases_charts::config_bool(config, key, default);
    let number = |key: &str| text(key).and_then(|value| value.parse::<f64>().ok());
    let dash = |key: &str, default: LineDash| {
        text(key)
            .as_deref()
            .and_then(LineDash::parse)
            .unwrap_or(default)
    };
    style.value_labels = flag("showLabels", false);
    if kind == ChartKind::Bar {
        style.bar_width = Some(number("barWidth").unwrap_or(50.0).clamp(5.0, 95.0) / 100.0);
    } else {
        style.curve = match text("lineSmooth").as_deref() {
            Some("bump") => ChartCurve::Bump,
            Some("natural") => ChartCurve::Natural,
            Some("monotone") => ChartCurve::Monotone,
            Some("step") => ChartCurve::Step,
            Some("stepbefore") => ChartCurve::StepBefore,
            Some("stepafter") => ChartCurve::StepAfter,
            _ => ChartCurve::Linear,
        };
        style.line_width = Some(number("lineWidth").unwrap_or(1.0));
        style.hide_points = !flag("showPoints", false);
        style.zero_breaks_line = !flag("connectZeros", false);
        if kind == ChartKind::Area {
            style.area_opacity = Some(0.25);
            style.area_gradient = text("lineArea").as_deref() == Some("gradient");
        }
    }
    style.legend = if flag("showLegend", false) {
        match text("legendPosition")
            .as_deref()
            .and_then(|position| position.split('-').next())
        {
            Some("top") => ChartLegend::Top,
            Some("left") => ChartLegend::Left,
            Some("right") => ChartLegend::Right,
            _ => ChartLegend::Bottom,
        }
    } else {
        ChartLegend::Hidden
    };
    style.hide_x_labels = !flag("showXLabels", true);
    style.hide_y_labels = !flag("showYLabels", true);
    style.rotate_x_labels = Some(number("rotateXLabels").unwrap_or(0.0).clamp(-90.0, 90.0));
    let grid = |show: &str, default: bool, width: &str, line: &str| {
        Some(GridLine {
            width: if flag(show, default) {
                number(width).unwrap_or(1.0)
            } else {
                0.0
            },
            dash: dash(line, LineDash::Solid),
        })
    };
    style.value_grid = grid("showYLine", true, "yLineWidth", "yLineStyle");
    style.category_grid = grid("showXLine", false, "xLineWidth", "xLineStyle");
    if let Some(value) = number("referenceLineValue") {
        style.reference_lines.push(ReferenceLine {
            value,
            name: text("referenceLineName"),
            color: text("referenceLineColor")
                .as_deref()
                .and_then(css_color)
                .map(|(light, _)| light),
            dash: dash("referenceLineStyle", LineDash::Dashed),
            width: number("referenceLineWidth").unwrap_or(1.0),
        });
    }
}

/// An Obsidian theme colour, light and dark.
fn obsidian_color(name: &str) -> Option<(String, String)> {
    OBSIDIAN_COLORS
        .iter()
        .find(|(variable, _, _)| *variable == name)
        .map(|(_, light, dark)| ((*light).to_string(), (*dark).to_string()))
}

/// A CSS colour for SVG, light and dark: `var(--color-x)` as Obsidian's
/// default theme draws it, other colours (the same in both) when they are
/// safe to write into an attribute.
fn css_color(text: &str) -> Option<(String, String)> {
    let text = text.trim();
    if let Some(variable) = text
        .strip_prefix("var(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let name = variable.split(',').next().unwrap_or(variable).trim();
        return obsidian_color(name);
    }
    safe_color(text).map(|color| (color.clone(), color))
}

/// A colour that is a hex code, a functional colour (`rgb(...)`), or a name;
/// anything else is refused so it cannot break out of an attribute.
fn safe_color(text: &str) -> Option<String> {
    let text = text.trim();
    let hex = text.strip_prefix('#').is_some_and(|digits| {
        matches!(digits.len(), 3 | 4 | 6 | 8) && digits.chars().all(|c| c.is_ascii_hexdigit())
    });
    let functional = ["rgb(", "rgba(", "hsl(", "hsla("]
        .iter()
        .any(|prefix| text.starts_with(prefix))
        && text.ends_with(')')
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " ,.%()/".contains(c));
    let named =
        !text.is_empty() && text.len() <= 32 && text.chars().all(|c| c.is_ascii_alphabetic());
    (hex || functional || named).then(|| text.to_string())
}

// ── chart-ai: a stored ECharts option ────────────────────────────────────────

/// `ECharts`' default series colours.
const ECHARTS_PALETTE: [&str; 9] = [
    "#5470c6", "#91cc75", "#fac858", "#ee6666", "#73c0de", "#3ba272", "#fc8452", "#9a60b4",
    "#ea7ccc",
];

/// One `ECharts` series read into Vulcan's terms.
struct EchartsSeries<'a> {
    entry: &'a Map<String, Value>,
    kind: ChartKind,
    name: String,
}

/// A `dataset`'s rows as columns by dimension name, in order.
struct EchartsDataset {
    dimensions: Vec<String>,
    rows: Vec<Vec<Value>>,
}

impl EchartsDataset {
    fn read(option: &Map<String, Value>) -> Result<Option<Self>, String> {
        let dataset = match option.get("dataset") {
            None => return Ok(None),
            Some(Value::Array(datasets)) => datasets
                .first()
                .and_then(Value::as_object)
                .ok_or_else(|| "an empty `dataset` list".to_string())?,
            Some(Value::Object(dataset)) => dataset,
            Some(_) => return Err("a `dataset` that is not a mapping".to_string()),
        };
        if dataset.contains_key("transform") || dataset.contains_key("fromDatasetIndex") {
            return Err("a `dataset` transform".to_string());
        }
        let source = dataset
            .get("source")
            .ok_or_else(|| "a `dataset` without `source`".to_string())?;
        let mut dimensions: Vec<String> = dataset
            .get("dimensions")
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |dimensions| {
                dimensions
                    .iter()
                    .map(|dimension| value_text(dimension.get("name").unwrap_or(dimension)))
                    .collect()
            });
        let mut rows = Vec::new();
        match source {
            Value::Array(items) if items.iter().all(Value::is_object) => {
                for item in items.iter().filter_map(Value::as_object) {
                    for key in item.keys() {
                        if !dimensions.contains(key) {
                            dimensions.push(key.clone());
                        }
                    }
                }
                for item in items.iter().filter_map(Value::as_object) {
                    rows.push(
                        dimensions
                            .iter()
                            .map(|key| item.get(key).cloned().unwrap_or(Value::Null))
                            .collect(),
                    );
                }
            }
            Value::Array(items) => {
                let mut items = items.iter().filter_map(Value::as_array);
                if dimensions.is_empty() {
                    // ECharts takes a first row of text as the header.
                    let header = items
                        .next()
                        .ok_or_else(|| "an empty `dataset`".to_string())?;
                    dimensions = header.iter().map(value_text).collect();
                }
                rows = items.cloned().collect();
            }
            Value::Object(columns) => {
                dimensions = columns.keys().cloned().collect();
                let length = columns
                    .values()
                    .filter_map(Value::as_array)
                    .map(Vec::len)
                    .max()
                    .unwrap_or(0);
                for index in 0..length {
                    rows.push(
                        columns
                            .values()
                            .map(|column| {
                                column
                                    .as_array()
                                    .and_then(|column| column.get(index))
                                    .cloned()
                                    .unwrap_or(Value::Null)
                            })
                            .collect(),
                    );
                }
            }
            _ => return Err("a `dataset` source that is not a table".to_string()),
        }
        Ok(Some(Self { dimensions, rows }))
    }

    fn column(&self, dimension: &Value) -> Option<usize> {
        match dimension {
            Value::Number(index) => index
                .as_u64()
                .and_then(|index| usize::try_from(index).ok())
                .filter(|index| *index < self.dimensions.len()),
            Value::String(name) => self.dimensions.iter().position(|d| d == name),
            Value::Array(items) => items.first().and_then(|first| self.column(first)),
            _ => None,
        }
    }

    fn cell(&self, row: usize, column: usize) -> &Value {
        self.rows
            .get(row)
            .and_then(|row| row.get(column))
            .unwrap_or(&Value::Null)
    }
}

fn echarts_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        Value::Object(item) => item.get("value").and_then(echarts_number),
        _ => None,
    }
}

fn echarts_color(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).and_then(safe_color)
}

/// Draw a `chart-ai` view's `echarts-option` as stored: bar, line, area,
/// pie, scatter, and radar series over a category axis, `[x, y]` points,
/// or a `dataset`; a bar chart may carry line series. Rows are not used,
/// as in the plugin.
#[allow(clippy::too_many_lines)] // one pass over the option
pub(crate) fn echarts_chart(option: &Value) -> Result<BasesChart, String> {
    let option = option
        .as_object()
        .ok_or_else(|| "a value that is not a mapping".to_string())?;
    let dataset = EchartsDataset::read(option)?;
    let entries: Vec<&Map<String, Value>> = match option.get("series") {
        Some(Value::Array(series)) => series.iter().filter_map(Value::as_object).collect(),
        Some(Value::Object(series)) => vec![series],
        _ => Vec::new(),
    };
    if entries.is_empty() {
        return Err("no `series`".to_string());
    }
    let mut series_list = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let kind = match entry.get("type").and_then(Value::as_str).unwrap_or("line") {
            "bar" => ChartKind::Bar,
            "line" if entry.contains_key("areaStyle") => ChartKind::Area,
            "line" => ChartKind::Line,
            "pie" => ChartKind::Pie,
            "scatter" | "effectScatter" => ChartKind::Scatter,
            "radar" => ChartKind::Radar,
            other => return Err(format!("`{other}` series")),
        };
        let name = entry.get("name").map(value_text).filter(|n| !n.is_empty());
        let name = name.unwrap_or_else(|| {
            dataset
                .as_ref()
                .and_then(|dataset| {
                    let y = entry.get("encode").and_then(|encode| encode.get("y"))?;
                    dataset
                        .column(y)
                        .map(|column| dataset.dimensions[column].clone())
                })
                .or_else(|| {
                    dataset
                        .as_ref()
                        .and_then(|dataset| dataset.dimensions.get(index + 1).cloned())
                })
                .unwrap_or_else(|| format!("Series {}", index + 1))
        });
        series_list.push(EchartsSeries { entry, kind, name });
    }
    // One chart kind, except lines (and areas) over bars.
    let kind = series_list[0].kind;
    let base_kind = if series_list.iter().any(|s| s.kind == ChartKind::Bar)
        && series_list
            .iter()
            .all(|s| matches!(s.kind, ChartKind::Bar | ChartKind::Line | ChartKind::Area))
    {
        ChartKind::Bar
    } else {
        kind
    };
    if let Some(other) = series_list.iter().find(|series| {
        series.kind != base_kind
            && !(base_kind == ChartKind::Bar
                && matches!(series.kind, ChartKind::Line | ChartKind::Area))
    }) {
        return Err(format!(
            "both `{}` and `{}` series",
            format!("{base_kind:?}").to_ascii_lowercase(),
            format!("{:?}", other.kind).to_ascii_lowercase()
        ));
    }
    let kind = base_kind;

    let axis = |key: &str| match option.get(key) {
        Some(Value::Array(axes)) => axes.first().and_then(Value::as_object).cloned(),
        Some(Value::Object(axis)) => Some(axis.clone()),
        _ => None,
    };
    let x_axis = axis("xAxis").unwrap_or_default();
    let y_axis = axis("yAxis").unwrap_or_default();
    let is_category = |axis: &Map<String, Value>| {
        axis.get("type").and_then(Value::as_str) == Some("category") || axis.contains_key("data")
    };
    let horizontal = kind == ChartKind::Bar && is_category(&y_axis) && !is_category(&x_axis);
    let (category_axis, value_axis) = if horizontal {
        (&y_axis, &x_axis)
    } else {
        (&x_axis, &y_axis)
    };
    let axis_name = |axis: &Map<String, Value>| axis.get("name").map_or_default(value_text);

    let mut categories: Vec<String> = category_axis
        .get("data")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |data| {
            data.iter()
                .map(|item| value_text(item.get("value").unwrap_or(item)))
                .collect()
        });
    // Radar spokes come from its indicators.
    let mut radar_max: Vec<Option<f64>> = Vec::new();
    if kind == ChartKind::Radar {
        let radar = match option.get("radar") {
            Some(Value::Array(radars)) => radars.first(),
            other => other,
        };
        for indicator in radar
            .and_then(|radar| radar.get("indicator"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            categories.push(indicator.get("name").map_or_default(value_text));
            radar_max.push(indicator.get("max").and_then(Value::as_f64));
        }
        if categories.len() < 3 {
            return Err("a radar with fewer than three indicators".to_string());
        }
    }
    // With a dataset, the category column is the first unless encoded.
    let category_column = dataset.as_ref().map(|dataset| {
        series_list
            .iter()
            .find_map(|series| {
                let encode = series.entry.get("encode")?;
                let key = match (kind, horizontal) {
                    (ChartKind::Pie, _) => "itemName",
                    (_, true) => "y",
                    _ => "x",
                };
                dataset.column(encode.get(key)?)
            })
            .unwrap_or(0)
    });
    if let (Some(dataset), Some(column)) = (&dataset, category_column) {
        if categories.is_empty() && kind != ChartKind::Radar {
            categories = (0..dataset.rows.len())
                .map(|row| value_text(dataset.cell(row, column)))
                .collect();
        }
    }

    let (mut palette, mut dark_palette) = (strings(&ECHARTS_PALETTE), Vec::new());
    if let Some(colors) = option.get("color").and_then(Value::as_array) {
        let colors: Vec<String> = colors
            .iter()
            .filter_map(|color| echarts_color(Some(color)))
            .collect();
        if !colors.is_empty() {
            palette = colors;
            dark_palette.clear();
        }
    }
    let mut series_colors = BTreeMap::new();
    let mut style = ChartStyle::default();
    let mut series = Vec::new();
    for (index, item) in series_list.iter().enumerate() {
        let entry = item.entry;
        if let Some(color) = echarts_color(
            entry
                .get("itemStyle")
                .and_then(|style| style.get("color"))
                .or_else(|| entry.get("color")),
        ) {
            series_colors.insert(item.name.clone(), color);
        }
        echarts_series_style(&mut style, item);
        let mut values = Vec::new();
        let mut points = Vec::new();
        if let (Some(dataset), Some(category_column)) = (&dataset, category_column) {
            let encode = entry.get("encode");
            let value_key = match (kind, horizontal) {
                (ChartKind::Pie, _) => "value",
                (_, true) => "x",
                _ => "y",
            };
            let column = encode
                .and_then(|encode| encode.get(value_key))
                .and_then(|dimension| dataset.column(dimension))
                .unwrap_or(index + 1 + usize::from(category_column > index));
            if column >= dataset.dimensions.len() {
                return Err(format!("series `{}` without a dataset column", item.name));
            }
            for row in 0..dataset.rows.len() {
                if kind == ChartKind::Scatter {
                    if let (Some(x), Some(y)) = (
                        echarts_number(dataset.cell(row, category_column)),
                        echarts_number(dataset.cell(row, column)),
                    ) {
                        points.push(BasesChartPoint {
                            x,
                            y,
                            label: None,
                            path: String::new(),
                        });
                    }
                } else {
                    values.push(echarts_number(dataset.cell(row, column)));
                }
            }
        } else {
            let data = entry
                .get("data")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if kind == ChartKind::Radar {
                // Each data item is a polygon.
                for (position, polygon) in data.iter().enumerate() {
                    let name = polygon
                        .get("name")
                        .map(value_text)
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| format!("{} {}", item.name, position + 1));
                    let mut values: Vec<Option<f64>> = polygon
                        .get("value")
                        .unwrap_or(polygon)
                        .as_array()
                        .map_or_else(Vec::new, |values| {
                            values.iter().map(echarts_number).collect()
                        });
                    values.resize(categories.len(), None);
                    if let Some(color) = echarts_color(
                        polygon
                            .get("itemStyle")
                            .and_then(|style| style.get("color")),
                    ) {
                        series_colors.insert(name.clone(), color);
                    }
                    series.push(BasesChartSeries {
                        name,
                        values,
                        ..BasesChartSeries::default()
                    });
                }
                continue;
            }
            for (position, datum) in data.iter().enumerate() {
                match (kind, datum) {
                    (ChartKind::Scatter, Value::Array(pair)) if pair.len() >= 2 => {
                        if let (Some(x), Some(y)) =
                            (echarts_number(&pair[0]), echarts_number(&pair[1]))
                        {
                            points.push(BasesChartPoint {
                                x,
                                y,
                                label: None,
                                path: String::new(),
                            });
                        }
                    }
                    (ChartKind::Scatter, Value::Object(point)) => {
                        if let Some(Value::Array(pair)) = point.get("value") {
                            if let (Some(x), Some(y)) = (
                                pair.first().and_then(echarts_number),
                                pair.get(1).and_then(echarts_number),
                            ) {
                                points.push(BasesChartPoint {
                                    x,
                                    y,
                                    label: point.get("name").map(value_text),
                                    path: String::new(),
                                });
                            }
                        }
                    }
                    (ChartKind::Pie, Value::Object(slice)) => {
                        let label = slice.get("name").map_or_default(value_text);
                        if index == 0 && categories.len() <= position {
                            categories.push(label.clone());
                        }
                        if let Some(color) = echarts_color(
                            slice.get("itemStyle").and_then(|style| style.get("color")),
                        ) {
                            series_colors.insert(label, color);
                        }
                        values.push(slice.get("value").and_then(echarts_number));
                    }
                    (_, Value::Array(pair)) if pair.len() >= 2 => {
                        // `[category, value]` on a category axis.
                        let label = value_text(&pair[0]);
                        let position = categories
                            .iter()
                            .position(|category| *category == label)
                            .unwrap_or_else(|| {
                                categories.push(label);
                                categories.len() - 1
                            });
                        values.resize(values.len().max(position + 1), None);
                        values[position] = echarts_number(&pair[1]);
                    }
                    (_, Value::Array(_)) => {
                        return Err("data written as lists of one value".to_string());
                    }
                    (_, datum) => values.push(echarts_number(datum)),
                }
            }
        }
        if kind != ChartKind::Scatter {
            if categories.is_empty() {
                categories = (1..=values.len()).map(|n| n.to_string()).collect();
            }
            values.resize(categories.len(), None);
        }
        series.push(BasesChartSeries {
            name: item.name.clone(),
            values,
            points,
            paths: Vec::new(),
            kind: (item.kind != kind).then_some(item.kind),
        });
        if kind == ChartKind::Pie {
            // A pie draws its first series.
            break;
        }
    }
    for series in &mut series {
        if kind != ChartKind::Scatter {
            series.values.resize(categories.len(), None);
        }
    }
    let stacked = series_list
        .iter()
        .any(|series| series.entry.contains_key("stack"));
    if option
        .get("legend")
        .and_then(|legend| legend.get("show"))
        .and_then(Value::as_bool)
        == Some(false)
    {
        style.legend = ChartLegend::Hidden;
    }
    let bound = |key: &str| value_axis.get(key).and_then(Value::as_f64);
    let value_name = axis_name(value_axis);
    let radar_scale = (kind == ChartKind::Radar).then(|| {
        if radar_max.iter().any(Option::is_some) {
            "category".to_string()
        } else {
            "shared".to_string()
        }
    });
    Ok(BasesChart {
        kind,
        x: BasesChartX {
            property: "echarts-option".to_string(),
            display_name: axis_name(category_axis),
            axis: if kind == ChartKind::Scatter {
                ChartAxis::Value
            } else {
                ChartAxis::Category
            },
            date_unit: None,
        },
        layout: if stacked {
            ChartLayout::Stacked
        } else {
            ChartLayout::Grouped
        },
        y_min: bound("min"),
        y_max: bound("max"),
        show_percentages: false,
        radar_scale,
        measures: vec![BasesChartMeasure {
            property: "echarts-option".to_string(),
            display_name: if value_name.is_empty() {
                "Value".to_string()
            } else {
                value_name
            },
            aggregation: ChartAggregation::None,
            categories: if kind == ChartKind::Scatter {
                Vec::new()
            } else {
                categories
            },
            series,
        }],
        palette,
        series_colors,
        horizontal,
        dark_palette,
        dark_series_colors: BTreeMap::new(),
        style,
    })
}

/// The presentation one `ECharts` series asks for.
fn echarts_series_style(style: &mut ChartStyle, series: &EchartsSeries<'_>) {
    let entry = series.entry;
    if entry
        .get("label")
        .and_then(|label| label.get("show"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        style.value_labels = true;
    }
    if let Some(Value::Bool(true) | Value::Number(_)) = entry.get("smooth") {
        style.curve = ChartCurve::Monotone;
    }
    match entry.get("step") {
        Some(Value::String(step)) if step == "start" => style.curve = ChartCurve::StepBefore,
        Some(Value::String(step)) if step == "end" => style.curve = ChartCurve::StepAfter,
        Some(Value::String(_) | Value::Bool(true)) => style.curve = ChartCurve::Step,
        _ => {}
    }
    if entry.get("showSymbol").and_then(Value::as_bool) == Some(false) {
        style.hide_points = true;
    }
    if let Some(width) = entry
        .get("lineStyle")
        .and_then(|line| line.get("width"))
        .and_then(Value::as_f64)
    {
        style.line_width = Some(width);
    }
    if let Some(opacity) = entry
        .get("areaStyle")
        .and_then(|area| area.get("opacity"))
        .and_then(Value::as_f64)
    {
        style.area_opacity = Some(opacity);
    }
    if let Some(Value::Array(radius)) = entry.get("radius") {
        let inner = radius.first().map_or_default(value_text);
        if !inner.is_empty() && inner != "0" && inner != "0%" {
            style.donut = true;
        }
    }
    if let Some(width) = entry.get("barWidth").and_then(|width| match width {
        Value::String(text) => text.strip_suffix('%')?.trim().parse::<f64>().ok(),
        _ => None,
    }) {
        style.bar_width = Some((width / 100.0).clamp(0.05, 1.0));
    }
    // `markLine` values across the plot (`yAxis`, or an average).
    for line in entry
        .get("markLine")
        .and_then(|mark| mark.get("data"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let line = match line {
            Value::Array(ends) => ends.first().unwrap_or(line),
            _ => line,
        };
        let value = line
            .get("yAxis")
            .or_else(|| line.get("xAxis"))
            .and_then(echarts_number);
        let Some(value) = value else { continue };
        style.reference_lines.push(ReferenceLine {
            value,
            name: line
                .get("name")
                .map(value_text)
                .filter(|name| !name.is_empty()),
            color: echarts_color(line.get("lineStyle").and_then(|style| style.get("color"))),
            dash: line
                .get("lineStyle")
                .and_then(|style| style.get("type"))
                .and_then(Value::as_str)
                .and_then(LineDash::parse)
                .unwrap_or(LineDash::Dashed),
            width: line
                .get("lineStyle")
                .and_then(|style| style.get("width"))
                .and_then(Value::as_f64)
                .unwrap_or(1.0),
        });
    }
}

// ── Agate: Vega-Lite ─────────────────────────────────────────────────────────

/// Agate's default (`auto` theme) category colours with Obsidian's default
/// theme, light.
const AGATE_PALETTE: [&str; 8] = [
    "#705fc3", "#d87429", "#019391", "#ca5558", "#b98e06", "#c35483", "#2f70c7", "#2c9849",
];

/// The same, dark.
const AGATE_DARK_PALETTE: [&str; 8] = [
    "#9084dd", "#ea9258", "#0bb5b2", "#e47b7b", "#e2b850", "#dd7aa1", "#5b93e0", "#5fb470",
];

/// The spec file an Agate view names, to be read by the caller.
pub(crate) fn agate_spec_file(config: &Map<String, Value>) -> Option<&str> {
    config
        .get("specFile")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
}

/// An Agate view's spec: the read `specFile` first, else `spec` as JSON or
/// YAML text or as a mapping.
fn agate_spec_value(
    config: &Map<String, Value>,
    chart_source: Option<&Value>,
) -> Result<Option<Value>, String> {
    if let Some(spec) = chart_source {
        return Ok(Some(spec.clone()));
    }
    if let Some(path) = agate_spec_file(config) {
        return Err(format!("Agate spec file `{path}` could not be read"));
    }
    match config.get("spec") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => parse_spec_text(text).map(Some),
        Some(spec) => Ok(Some(spec.clone())),
    }
}

/// A spec written as JSON or YAML.
pub(crate) fn parse_spec_text(text: &str) -> Result<Value, String> {
    if text.trim().is_empty() {
        return Err("Agate `spec` is empty".to_string());
    }
    serde_json::from_str::<Value>(text).or_else(|_| {
        yaml_serde::from_str::<Value>(text)
            .map_err(|error| format!("Agate spec is neither JSON nor YAML: {error}"))
    })
}

/// A Vega-Lite encoding channel.
struct Channel<'a> {
    map: &'a Map<String, Value>,
}

impl Channel<'_> {
    fn field(&self) -> Result<Option<String>, String> {
        match self.map.get("field") {
            None => Ok(None),
            Some(Value::String(field)) => {
                if field == "group"
                    || ["file.", "note.", "formula."]
                        .iter()
                        .any(|prefix| field.starts_with(prefix))
                {
                    Ok(Some(field.clone()))
                } else {
                    Err(format!("the field `{field}`, which is not a base property"))
                }
            }
            Some(_) => Err("a field that is not a name".to_string()),
        }
    }

    fn kind(&self) -> Option<&str> {
        self.map.get("type").and_then(Value::as_str)
    }

    fn aggregate(&self) -> Option<&str> {
        self.map.get("aggregate").and_then(Value::as_str)
    }

    fn title(&self) -> Option<String> {
        self.map
            .get("title")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    }

    fn is_category(&self) -> bool {
        matches!(self.kind(), Some("nominal" | "ordinal"))
    }
}

fn mark_type(mark: Option<&Value>) -> Option<String> {
    match mark? {
        Value::String(mark) => Some(mark.clone()),
        Value::Object(mark) => mark
            .get("type")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        _ => None,
    }
}

/// Read the common single-mark Vega-Lite subset into a spec: a `bar`,
/// `line`, `area`, `arc`, or `point` mark (or layers of one mark plus
/// decoration), with `x`/`y` (or `theta`/`color`) fields of the base,
/// `count`/`sum`/`mean`/`min`/`max` aggregates, year-based time units, a
/// `color` series, `stack`, a measure `scale.domain`, and `sort`. Anything
/// else is refused with what it uses.
#[allow(clippy::too_many_lines)] // one pass over the encoding
pub(crate) fn vega_lite_spec(spec: &Value) -> Result<ChartSpec, String> {
    let spec = spec
        .as_object()
        .ok_or_else(|| "a value that is not a mapping".to_string())?;
    let schema = spec.get("$schema").and_then(Value::as_str).unwrap_or("");
    if schema.contains("/schema/vega/")
        || ["marks", "scales", "signals", "axes"]
            .iter()
            .any(|key| spec.contains_key(*key))
    {
        return Err("Vega rather than Vega-Lite".to_string());
    }
    for key in ["facet", "repeat", "concat", "hconcat", "vconcat"] {
        if spec.contains_key(key) {
            return Err(format!("`{key}`"));
        }
    }
    if let Some(steps) = spec.get("transform").and_then(Value::as_array) {
        for step in steps {
            const TRANSFORMS: [&str; 19] = [
                "filter",
                "aggregate",
                "bin",
                "calculate",
                "density",
                "extent",
                "flatten",
                "fold",
                "impute",
                "joinaggregate",
                "loess",
                "lookup",
                "pivot",
                "quantile",
                "regression",
                "timeUnit",
                "sample",
                "stack",
                "window",
            ];
            let kind = step
                .as_object()
                .and_then(|step| TRANSFORMS.iter().find(|name| step.contains_key(**name)))
                .copied()
                .unwrap_or("unknown");
            if kind != "filter" {
                return Err(format!("a `{kind}` transform"));
            }
        }
    }
    let top_encoding = spec.get("encoding").and_then(Value::as_object);
    let (mark, layer_encoding) = match spec.get("layer").and_then(Value::as_array) {
        Some(layers) => {
            let layer = layers
                .iter()
                .find(|layer| {
                    matches!(
                        mark_type(layer.get("mark")).as_deref(),
                        Some("bar" | "line" | "area" | "arc")
                    )
                })
                .or_else(|| layers.first())
                .ok_or_else(|| "an empty `layer`".to_string())?;
            (
                mark_type(layer.get("mark")),
                layer.get("encoding").and_then(Value::as_object),
            )
        }
        None => (mark_type(spec.get("mark")), None),
    };
    let mut encoding = top_encoding.cloned().unwrap_or_default();
    if let Some(layer) = layer_encoding {
        encoding.extend(layer.clone());
    }
    let mark = mark.ok_or_else(|| "no `mark`".to_string())?;
    let kind = match mark.as_str() {
        "bar" => ChartKind::Bar,
        "line" => ChartKind::Line,
        "area" => ChartKind::Area,
        "arc" => ChartKind::Pie,
        "point" | "circle" | "square" => ChartKind::Scatter,
        other => return Err(format!("a `{other}` mark")),
    };
    for key in ["row", "column", "facet"] {
        if encoding.contains_key(key) {
            return Err(format!("a `{key}` channel"));
        }
    }
    let channel = |key: &str| {
        encoding
            .get(key)
            .and_then(Value::as_object)
            .map(|map| Channel { map })
    };

    let measure_of = |channel: &Channel<'_>, kind: ChartKind| -> Result<MeasureSpec, String> {
        let field = channel.field()?;
        let aggregation = match channel.aggregate() {
            Some("count") => ChartAggregation::Count,
            Some("sum") => ChartAggregation::Sum,
            Some("mean" | "average") => ChartAggregation::Average,
            Some("min") => ChartAggregation::Min,
            Some("max") => ChartAggregation::Max,
            Some(other) => return Err(format!("the `{other}` aggregate")),
            None if kind == ChartKind::Scatter => ChartAggregation::None,
            None => ChartAggregation::Sum,
        };
        let title = channel.title().or_else(|| {
            (aggregation == ChartAggregation::Count && field.is_none())
                .then(|| "Count of Records".to_string())
        });
        let property = match field {
            Some(field) => field,
            None if aggregation == ChartAggregation::Count => "file.name".to_string(),
            None => return Err("a measure without a field".to_string()),
        };
        Ok(MeasureSpec {
            property,
            aggregation,
            title,
        })
    };

    let mut chart;
    if kind == ChartKind::Pie {
        let theta = channel("theta").ok_or_else(|| "an arc without `theta`".to_string())?;
        let color = channel("color").ok_or_else(|| "an arc without `color`".to_string())?;
        let x = color
            .field()?
            .ok_or_else(|| "an arc whose `color` has no field".to_string())?;
        chart = ChartSpec::new(kind, x, vec![measure_of(&theta, kind)?]);
        chart.x_title = color.title();
        chart.series = SeriesSource::Measure;
        chart.ignore_null = true;
    } else {
        let x = channel("x").ok_or_else(|| "no `x` channel".to_string())?;
        let y = channel("y").ok_or_else(|| "no `y` channel".to_string())?;
        let horizontal = kind != ChartKind::Scatter
            && (x.aggregate().is_some() || (y.is_category() && x.kind() == Some("quantitative")));
        let (category, measure) = if horizontal { (&y, &x) } else { (&x, &y) };
        let x_property = category
            .field()?
            .ok_or_else(|| "an axis without a field".to_string())?;
        chart = ChartSpec::new(kind, x_property, vec![measure_of(measure, kind)?]);
        chart.horizontal = horizontal;
        chart.x_title = category.title();
        match category.kind() {
            Some("quantitative") => chart.axis = Some(ChartAxis::Value),
            Some("temporal") => {
                chart.axis = Some(ChartAxis::Time);
                let unit = match category.map.get("timeUnit") {
                    Some(Value::String(unit)) => Some(unit.as_str()),
                    Some(Value::Object(unit)) => unit.get("unit").and_then(Value::as_str),
                    _ => None,
                };
                chart.date_unit = match unit {
                    None => None,
                    Some("yearmonthdate") => Some(ChartDateUnit::Day),
                    Some("yearweek") => Some(ChartDateUnit::Week),
                    Some("yearmonth") => Some(ChartDateUnit::Month),
                    Some("year") => Some(ChartDateUnit::Year),
                    Some(other) => return Err(format!("the time unit `{other}`")),
                };
            }
            _ => chart.axis = Some(ChartAxis::Category),
        }
        let measure_key = if horizontal { "x" } else { "y" };
        chart.category_order = match category.map.get("sort") {
            Some(Value::String(sort)) => match sort.as_str() {
                "ascending" => CategoryOrder::Label { descending: false },
                "descending" => CategoryOrder::Label { descending: true },
                sort if sort.strip_prefix('-') == Some(measure_key) => {
                    CategoryOrder::Value { descending: true }
                }
                sort if sort == measure_key => CategoryOrder::Value { descending: false },
                _ => CategoryOrder::Natural,
            },
            Some(Value::Object(sort)) => CategoryOrder::Value {
                descending: sort.get("order").and_then(Value::as_str) == Some("descending"),
            },
            None if category.is_category() => CategoryOrder::Label { descending: false },
            // `sort: null` keeps row order; so does anything unreadable.
            Some(_) | None => CategoryOrder::Natural,
        };
        if let Some(domain) = measure
            .map
            .get("scale")
            .and_then(|scale| scale.get("domain"))
            .and_then(Value::as_array)
        {
            chart.y_min = domain.first().and_then(Value::as_f64);
            chart.y_max = domain.get(1).and_then(Value::as_f64);
        }
        let color_field = match channel("color") {
            Some(color) => color.field()?,
            None => None,
        };
        chart.series = match color_field.as_deref() {
            Some("group") => SeriesSource::GroupBy,
            Some(field) => SeriesSource::Property(field.to_string()),
            None => SeriesSource::Measure,
        };
        chart.layout = match kind {
            ChartKind::Area => ChartLayout::Stacked,
            ChartKind::Bar if color_field.is_some() => {
                let offset = encoding.contains_key("xOffset") || encoding.contains_key("yOffset");
                match measure.map.get("stack") {
                    _ if offset => ChartLayout::Grouped,
                    Some(Value::Null | Value::Bool(false)) => ChartLayout::Grouped,
                    Some(Value::String(stack)) if stack == "normalize" => ChartLayout::Percent,
                    _ => ChartLayout::Stacked,
                }
            }
            _ => ChartLayout::Grouped,
        };
    }
    chart.explode_lists = false;
    chart.palette = strings(&AGATE_PALETTE);
    chart.dark_palette = strings(&AGATE_DARK_PALETTE);
    Ok(chart)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn view_types_name_their_plugin() {
        assert_eq!(
            ChartPlugin::from_view_type("chart-pie"),
            Some(ChartPlugin::ChartViews(ChartKind::Pie))
        );
        assert_eq!(
            ChartPlugin::from_view_type("chart"),
            Some(ChartPlugin::ChartsForBases)
        );
        assert_eq!(
            ChartPlugin::from_view_type("agate"),
            Some(ChartPlugin::Agate)
        );
        assert_eq!(
            ChartPlugin::from_view_type("chart-ai"),
            Some(ChartPlugin::EchartsOption)
        );
        assert_eq!(ChartPlugin::from_view_type("table"), None);
    }

    #[test]
    fn palettes_and_group_colors_follow_the_plugin() {
        let (light, dark) = chart_views_palette(Some("earth"));
        assert_eq!(
            (light[0].as_str(), dark[0].as_str()),
            ("#B37660", "#CEA08B")
        );
        assert_eq!(chart_views_palette(Some("nope")).0[0], "#6B8EAD");
        let (colors, dark) = chart_views_group_colors(Some(&json!({
            "version": 1,
            "overrides": {
                "[\"String\",\"Work\"]": {"type": "preset", "value": "red"},
                "[\"Null\"]": {"type": "custom", "value": "#123ABC"},
                "[\"String\",\"Bad\"]": {"type": "custom", "value": "red\" onload=\"x"},
            }
        })));
        assert_eq!(colors["Work"], "#C17B73");
        assert_eq!(colors["(No value)"], "#123ABC");
        assert!(!colors.contains_key("Bad"));
        // A preset has a dark colour; a custom colour is the same in both.
        assert_eq!(dark["Work"], "#D29F9B");
        assert!(!dark.contains_key("(No value)"));
    }

    #[test]
    fn charts_for_bases_options_read_into_a_spec() {
        let Value::Object(config) = json!({
            "chartType": "line",
            "lineArea": "fill",
            "aggregation": "sum",
            "seriesBy": "region",
            "xAxis": "quarter",
            "yMax": "100",
            "colors": ["var(--color-blue)", "#ff0000", "url(x)"],
        }) else {
            unreachable!()
        };
        let spec =
            charts_for_bases_spec(&config, &["revenue".to_string(), "file.name".to_string()]);
        assert_eq!(spec.kind, ChartKind::Area);
        assert_eq!(spec.x, "note.quarter");
        assert_eq!(spec.measures[0].property, "note.revenue");
        assert_eq!(spec.measures[1].property, "file.name");
        assert_eq!(spec.measures[0].aggregation, ChartAggregation::Sum);
        assert_eq!(
            spec.series,
            SeriesSource::Property("note.region".to_string())
        );
        assert_eq!((spec.y_min, spec.y_max), (Some(0.0), Some(100.0)));
        assert_eq!(spec.palette, ["#086ddd", "#ff0000"]);
        assert!(!spec.per_row_categories && spec.loose_numbers);

        let spec = charts_for_bases_spec(&Map::new(), &["n".to_string()]);
        assert_eq!(spec.kind, ChartKind::Bar);
        assert_eq!(spec.x, "file.name");
        assert!(spec.per_row_categories);
        assert_eq!(spec.series, SeriesSource::Measure);
        assert_eq!(spec.palette, ["#8a5cf5"]);
        // The plugin's look by default: half-width bars, no legend, no
        // values, a thin solid value grid and no category grid.
        assert_eq!(spec.style.bar_width, Some(0.5));
        assert_eq!(spec.style.legend, ChartLegend::Hidden);
        assert!(!spec.style.value_labels);
        assert_eq!(spec.style.value_grid.map(|grid| grid.width), Some(1.0));
        assert_eq!(spec.style.category_grid.map(|grid| grid.width), Some(0.0));
        assert_eq!(spec.style.rotate_x_labels, Some(0.0));
    }

    #[test]
    fn charts_for_bases_presentation_options_are_read() {
        let Value::Object(config) = json!({
            "chartType": "line",
            "lineArea": "gradient",
            "lineSmooth": "monotone",
            "lineWidth": 2.5,
            "showPoints": true,
            "connectZeros": true,
            "showLabels": true,
            "showLegend": true,
            "legendPosition": "right-start",
            "showXLabels": false,
            "rotateXLabels": -45,
            "showXLine": true,
            "xLineStyle": "dotted",
            "showYLine": false,
            "referenceLineValue": "50",
            "referenceLineName": "Target",
            "referenceLineColor": "var(--color-green)",
            "referenceLineStyle": "solid",
            "colors": ["var(--color-red)"],
        }) else {
            unreachable!()
        };
        let spec = charts_for_bases_spec(&config, &["n".to_string()]);
        let style = &spec.style;
        assert_eq!(spec.kind, ChartKind::Area);
        assert_eq!(
            spec.layout,
            ChartLayout::Grouped,
            "areas overlap, unstacked"
        );
        assert!(style.area_gradient);
        assert_eq!(style.area_opacity, Some(0.25));
        assert_eq!(style.curve, ChartCurve::Monotone);
        assert_eq!(style.line_width, Some(2.5));
        assert!(!style.hide_points && !style.zero_breaks_line && style.value_labels);
        assert_eq!(style.legend, ChartLegend::Right);
        assert!(style.hide_x_labels);
        assert_eq!(style.rotate_x_labels, Some(-45.0));
        assert_eq!(style.category_grid.unwrap().dash, LineDash::Dotted);
        assert_eq!(style.value_grid.unwrap().width, 0.0);
        let line = &style.reference_lines[0];
        assert_eq!((line.value, line.name.as_deref()), (50.0, Some("Target")));
        assert_eq!(line.color.as_deref(), Some("#08b94e"));
        assert_eq!(line.dash, LineDash::Solid);
        assert_eq!(
            (spec.palette[0].as_str(), spec.dark_palette[0].as_str()),
            ("#e93147", "#fb464c")
        );
    }

    #[test]
    fn echarts_options_are_drawn_as_stored() {
        let chart = echarts_chart(&json!({
            "xAxis": {"type": "category", "data": ["Mon", "Tue", "Wed"]},
            "yAxis": {"type": "value", "name": "Hours", "min": 0},
            "series": [{"type": "bar", "name": "Work", "data": [3, {"value": 4}, null],
                        "itemStyle": {"color": "#5470c6"}}],
        }))
        .expect("bar option");
        assert_eq!(chart.kind, ChartKind::Bar);
        assert_eq!(chart.measures[0].display_name, "Hours");
        assert_eq!(chart.measures[0].categories, ["Mon", "Tue", "Wed"]);
        assert_eq!(
            chart.measures[0].series[0].values,
            [Some(3.0), Some(4.0), None]
        );
        assert_eq!(chart.series_colors["Work"], "#5470c6");
        assert_eq!(chart.y_min, Some(0.0));

        let pie = echarts_chart(&json!({"series": {"type": "pie", "data": [
            {"name": "A", "value": 2}, {"name": "B", "value": 6}]}}))
        .expect("pie option");
        assert_eq!(pie.measures[0].categories, ["A", "B"]);
        assert_eq!(pie.measures[0].series[0].values, [Some(2.0), Some(6.0)]);

        let error = echarts_chart(&json!({"series": [{"type": "sankey"}]})).unwrap_err();
        assert_eq!(error, "`sankey` series");
        assert!(echarts_chart(&json!({"dataset": {}, "series": []})).is_err());
        let error = echarts_chart(&json!({"series": [{"type": "pie"}, {"type": "bar"}]}));
        assert_eq!(error.unwrap_err(), "both `pie` and `bar` series");
    }

    #[test]
    fn echarts_datasets_mixed_series_radars_and_styles_are_read() {
        // A dataset with a header row: the first column is the category.
        let chart = echarts_chart(&json!({
            "dataset": {"source": [["day", "Work", "Play"], ["Mon", 3, 1], ["Tue", 4, "2"]]},
            "xAxis": {"type": "category"},
            "series": [
                {"type": "bar", "label": {"show": true}},
                {"type": "line", "smooth": true, "showSymbol": false,
                 "markLine": {"data": [{"yAxis": 3, "name": "Avg"}]}}
            ],
        }))
        .expect("dataset option");
        let measure = &chart.measures[0];
        assert_eq!(measure.categories, ["Mon", "Tue"]);
        assert_eq!(measure.series[0].name, "Work");
        assert_eq!(measure.series[0].values, [Some(3.0), Some(4.0)]);
        assert_eq!(measure.series[1].values, [Some(1.0), Some(2.0)]);
        assert_eq!(
            measure.series[1].kind,
            Some(ChartKind::Line),
            "a line over bars"
        );
        assert_eq!(chart.kind, ChartKind::Bar);
        assert!(chart.style.value_labels && chart.style.hide_points);
        assert_eq!(chart.style.curve, ChartCurve::Monotone);
        assert_eq!(chart.style.reference_lines[0].name.as_deref(), Some("Avg"));
        assert_eq!(chart.palette[0], "#5470c6", "ECharts' own colours");

        // Objects with `encode`, horizontal.
        let chart = echarts_chart(&json!({
            "dataset": {"source": [{"n": "a", "v": 1}, {"n": "b", "v": 5}]},
            "yAxis": {"type": "category"}, "xAxis": {"type": "value"},
            "series": [{"type": "bar", "encode": {"y": "n", "x": "v"}}],
        }))
        .expect("encoded dataset");
        assert!(chart.horizontal);
        assert_eq!(chart.measures[0].categories, ["a", "b"]);
        assert_eq!(chart.measures[0].series[0].values, [Some(1.0), Some(5.0)]);

        let radar = echarts_chart(&json!({
            "radar": {"indicator": [{"name": "A"}, {"name": "B"}, {"name": "C"}]},
            "series": [{"type": "radar", "data": [
                {"name": "Me", "value": [1, 2, 3]}, {"name": "You", "value": [3, 2, 1]}]}],
        }))
        .expect("radar option");
        assert_eq!(radar.kind, ChartKind::Radar);
        assert_eq!(radar.measures[0].categories, ["A", "B", "C"]);
        assert_eq!(radar.measures[0].series[1].name, "You");

        let donut = echarts_chart(&json!({"legend": {"show": false}, "series": [{
            "type": "pie", "radius": ["40%", "70%"], "data": [{"name": "A", "value": 1}]}]}))
        .expect("donut");
        assert!(donut.style.donut);
        assert_eq!(donut.style.legend, ChartLegend::Hidden);
        let error = echarts_chart(&json!({"dataset": {"source": [["a", 1]], "transform": {}},
            "series": [{"type": "bar"}]}));
        assert_eq!(error.unwrap_err(), "a `dataset` transform");
    }

    #[test]
    fn vega_lite_bars_lines_pies_and_points_read_into_specs() {
        // Agate's "bars" recipe: categories down the side, counted.
        let spec = vega_lite_spec(&json!({
            "mark": {"type": "bar", "tooltip": true},
            "encoding": {
                "y": {"field": "note.status", "type": "nominal", "sort": "-x"},
                "x": {"aggregate": "count", "title": "Notes"},
                "color": {"field": "note.priority", "type": "nominal"}
            }
        }))
        .expect("bars");
        assert_eq!(spec.kind, ChartKind::Bar);
        assert!(spec.horizontal);
        assert_eq!(spec.x, "note.status");
        assert_eq!(spec.measures[0].aggregation, ChartAggregation::Count);
        assert_eq!(spec.measures[0].title.as_deref(), Some("Notes"));
        assert_eq!(
            spec.category_order,
            CategoryOrder::Value { descending: true }
        );
        assert_eq!(
            spec.series,
            SeriesSource::Property("note.priority".to_string())
        );
        assert_eq!(spec.layout, ChartLayout::Stacked);

        let line = vega_lite_spec(&json!({"layer": [
            {"mark": {"type": "line"}, "encoding": {
                "x": {"field": "note.date", "type": "temporal", "timeUnit": "yearmonth"},
                "y": {"field": "note.value", "type": "quantitative", "aggregate": "mean"}}},
            {"mark": "circle"}
        ]}))
        .expect("line");
        assert_eq!(line.kind, ChartKind::Line);
        assert_eq!(line.date_unit, Some(ChartDateUnit::Month));
        assert_eq!(line.measures[0].aggregation, ChartAggregation::Average);

        let pie = vega_lite_spec(&json!({"mark": "arc", "encoding": {
            "theta": {"aggregate": "count"}, "color": {"field": "note.status"}}}))
        .expect("pie");
        assert_eq!((pie.kind, pie.x.as_str()), (ChartKind::Pie, "note.status"));

        let points = vega_lite_spec(&json!({"mark": "point", "encoding": {
            "x": {"field": "note.pages", "type": "quantitative"},
            "y": {"field": "note.rating", "type": "quantitative"}}}))
        .expect("points");
        assert_eq!(points.kind, ChartKind::Scatter);
        assert_eq!(points.measures[0].aggregation, ChartAggregation::None);

        for (spec, reason) in [
            (json!({"marks": []}), "Vega rather than Vega-Lite"),
            (json!({"mark": "rect"}), "a `rect` mark"),
            (
                json!({"mark": "bar", "transform": [{"calculate": "1", "as": "x"}]}),
                "a `calculate` transform",
            ),
            (
                json!({"mark": "bar", "encoding": {"x": {"field": "rating"}, "y": {"aggregate": "count"}}}),
                "the field `rating`, which is not a base property",
            ),
        ] {
            assert_eq!(vega_lite_spec(&spec).unwrap_err(), reason);
        }
    }
}
