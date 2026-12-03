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
    BasesChartX, CategoryOrder, ChartAggregation, ChartAxis, ChartDateUnit, ChartKind, ChartLayout,
    ChartSpec, MeasureSpec, SeriesSource,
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

/// Bases Chart Views' palettes, light variants, in the plugin's order.
const CHART_VIEWS_PALETTES: [(&str, [&str; 8]); 13] = [
    (
        "auto",
        [
            "#6B8EAD", "#88A28A", "#C0A269", "#BA8774", "#9C8AA5", "#74A29E", "#B68D9B", "#9B958B",
        ],
    ),
    (
        "colorful",
        [
            "#5785B1", "#6D9875", "#B99A4F", "#C27A62", "#A17FB1", "#5A9F9A", "#BF829A", "#BD6E69",
        ],
    ),
    (
        "earth",
        [
            "#B37660", "#858B5E", "#B19550", "#8C7060", "#7B987C", "#A36B58", "#9C8C79", "#9A7C85",
        ],
    ),
    (
        "coastal",
        [
            "#476C89", "#5D9795", "#B2A078", "#7197B6", "#7F9F8E", "#7D889D", "#B68E7C", "#8A9DA8",
        ],
    ),
    (
        "gray",
        [
            "#70706D", "#7E7E7B", "#8D8D89", "#9B9B97", "#A9A9A6", "#B7B7B4", "#C6C6C2", "#D4D4D0",
        ],
    ),
    (
        "blue",
        [
            "#5E86AC", "#6D92B4", "#7D9DBC", "#8CA9C4", "#9CB5CD", "#ABC1D5", "#BBCCDD", "#CAD8E5",
        ],
    ),
    (
        "green",
        [
            "#5E9673", "#6DA080", "#7CAA8D", "#8BB49A", "#99BFA7", "#A8C9B4", "#B7D3C1", "#C6DDCE",
        ],
    ),
    (
        "yellow",
        [
            "#C4A351", "#C9AB5F", "#CEB46E", "#D3BC7C", "#D9C48B", "#DECC99", "#E3D5A8", "#E8DDB6",
        ],
    ),
    (
        "purple",
        [
            "#9B7DB4", "#A489BB", "#AE95C3", "#B7A1CA", "#C1ACD1", "#CAB8D8", "#D4C4E0", "#DDD0E7",
        ],
    ),
    (
        "teal",
        [
            "#5E9C9B", "#6DA5A4", "#7BAFAD", "#8AB8B6", "#98C2C0", "#A7CBC9", "#B5D5D2", "#C4DEDB",
        ],
    ),
    (
        "orange",
        [
            "#CA8B60", "#CF956D", "#D39E7A", "#D8A887", "#DCB293", "#E1BCA0", "#E5C5AD", "#EACFBA",
        ],
    ),
    (
        "pink",
        [
            "#BA7F9B", "#C08AA4", "#C796AD", "#CDA1B6", "#D3ACBF", "#D9B7C8", "#E0C3D1", "#E6CEDA",
        ],
    ),
    (
        "red",
        [
            "#C17B73", "#C7867F", "#CC928B", "#D29D97", "#D7A9A3", "#DDB4AF", "#E2C0BB", "#E8CBC7",
        ],
    ),
];

/// The colours of a `color-palette`; an unknown or missing one is `auto`.
pub(crate) fn chart_views_palette(name: Option<&str>) -> Vec<String> {
    let colors = CHART_VIEWS_PALETTES
        .iter()
        .find(|(id, _)| Some(*id) == name)
        .unwrap_or(&CHART_VIEWS_PALETTES[0])
        .1;
    colors.iter().map(|color| (*color).to_string()).collect()
}

/// `group-colors` overrides by series name. Keys are the plugin's encoded
/// group values (`["String","Work"]`, `["Null"]`); a value is a palette
/// (its first colour) or a custom `#RRGGBB`.
pub(crate) fn chart_views_group_colors(value: Option<&Value>) -> BTreeMap<String, String> {
    let mut colors = BTreeMap::new();
    let Some(overrides) = value
        .and_then(|value| value.get("overrides"))
        .and_then(Value::as_object)
    else {
        return colors;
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
                .find(|(id, _)| *id == palette)
                .map(|(_, colors)| colors[0].to_string()),
            (Some("custom"), Some(hex)) => safe_color(hex),
            _ => None,
        };
        if let Some(color) = color {
            colors.insert(name, color);
        }
    }
    colors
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
const OBSIDIAN_COLORS: [(&str, &str); 9] = [
    ("--color-red", "#e93147"),
    ("--color-orange", "#ec7500"),
    ("--color-yellow", "#e0ac00"),
    ("--color-green", "#08b94e"),
    ("--color-cyan", "#00bfbc"),
    ("--color-blue", "#086ddd"),
    ("--color-purple", "#7852ee"),
    ("--color-pink", "#d53984"),
    ("--interactive-accent", "#8a5cf5"),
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
    let colors: Vec<String> =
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
    spec.palette = if colors.is_empty() {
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
    spec
}

fn obsidian_color(name: &str) -> Option<String> {
    OBSIDIAN_COLORS
        .iter()
        .find(|(variable, _)| *variable == name)
        .map(|(_, color)| (*color).to_string())
}

/// A CSS colour for SVG: `var(--color-x)` as Obsidian's default theme draws
/// it, other colours when they are safe to write into an attribute.
fn css_color(text: &str) -> Option<String> {
    let text = text.trim();
    if let Some(variable) = text
        .strip_prefix("var(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let name = variable.split(',').next().unwrap_or(variable).trim();
        return obsidian_color(name);
    }
    safe_color(text)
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

/// Draw a `chart-ai` view's `echarts-option` as stored: bar, line, area,
/// pie, and scatter series over a category axis (or `[x, y]` points).
/// Rows are not used, as in the plugin.
#[allow(clippy::too_many_lines)] // one pass over the option
pub(crate) fn echarts_chart(option: &Value) -> Result<BasesChart, String> {
    let option = option
        .as_object()
        .ok_or_else(|| "a value that is not a mapping".to_string())?;
    if option.contains_key("dataset") {
        return Err("a `dataset`".to_string());
    }
    let series_list: Vec<&Map<String, Value>> = match option.get("series") {
        Some(Value::Array(series)) => series.iter().filter_map(Value::as_object).collect(),
        Some(Value::Object(series)) => vec![series],
        _ => Vec::new(),
    };
    let first = series_list
        .first()
        .ok_or_else(|| "no `series`".to_string())?;
    let series_type = |series: &Map<String, Value>| {
        series
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("line")
            .to_string()
    };
    let first_type = series_type(first);
    if let Some(other) = series_list
        .iter()
        .map(|series| series_type(series))
        .find(|other| *other != first_type)
    {
        return Err(format!("both `{first_type}` and `{other}` series"));
    }
    let kind = match first_type.as_str() {
        "bar" => ChartKind::Bar,
        "line" if first.contains_key("areaStyle") => ChartKind::Area,
        "line" => ChartKind::Line,
        "pie" => ChartKind::Pie,
        "scatter" => ChartKind::Scatter,
        other => return Err(format!("`{other}` series")),
    };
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
    let axis_name = |axis: &Map<String, Value>| {
        axis.get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let mut categories: Vec<String> = category_axis
        .get("data")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |data| {
            data.iter()
                .map(|item| value_text(item.get("value").unwrap_or(item)))
                .collect()
        });

    let palette: Vec<String> =
        option
            .get("color")
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |colors| {
                colors
                    .iter()
                    .filter_map(Value::as_str)
                    .filter_map(safe_color)
                    .collect()
            });
    let mut series_colors = BTreeMap::new();
    let mut series = Vec::new();
    for (index, entry) in series_list.iter().enumerate() {
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .map_or_else(|| format!("Series {}", index + 1), ToOwned::to_owned);
        if let Some(color) = entry
            .get("itemStyle")
            .and_then(|style| style.get("color"))
            .and_then(Value::as_str)
            .and_then(safe_color)
        {
            series_colors.insert(name.clone(), color);
        }
        let data = entry
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut values = Vec::new();
        let mut points = Vec::new();
        for (position, item) in data.iter().enumerate() {
            match (kind, item) {
                (ChartKind::Scatter, Value::Array(pair)) if pair.len() >= 2 => {
                    if let (Some(x), Some(y)) = (pair[0].as_f64(), pair[1].as_f64()) {
                        points.push(BasesChartPoint {
                            x,
                            y,
                            label: None,
                            path: String::new(),
                        });
                    }
                }
                (ChartKind::Pie, Value::Object(slice)) => {
                    let label = slice.get("name").map_or_default(value_text);
                    if index == 0 && categories.len() <= position {
                        categories.push(label.clone());
                    }
                    if let Some(color) = slice
                        .get("itemStyle")
                        .and_then(|style| style.get("color"))
                        .and_then(Value::as_str)
                        .and_then(safe_color)
                    {
                        series_colors.insert(label, color);
                    }
                    values.push(slice.get("value").and_then(Value::as_f64));
                }
                (_, Value::Number(number)) => values.push(number.as_f64()),
                (_, Value::Object(item)) => {
                    values.push(item.get("value").and_then(Value::as_f64));
                }
                (_, Value::Null | Value::String(_) | Value::Bool(_)) => values.push(None),
                (_, Value::Array(_)) => {
                    return Err("data written as `[x, y]` pairs outside a scatter".to_string());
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
            name,
            values,
            points,
            paths: Vec::new(),
        });
        if kind == ChartKind::Pie {
            // A pie draws its first series.
            break;
        }
    }
    let stacked = series_list
        .iter()
        .any(|series| series.contains_key("stack"));
    let bound = |key: &str| value_axis.get(key).and_then(Value::as_f64);
    let value_name = axis_name(value_axis);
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
        layout: if stacked || kind == ChartKind::Area {
            ChartLayout::Stacked
        } else {
            ChartLayout::Grouped
        },
        y_min: bound("min"),
        y_max: bound("max"),
        show_percentages: false,
        radar_scale: None,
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
    })
}

// ── Agate: Vega-Lite ─────────────────────────────────────────────────────────

/// Agate's default (`auto` theme) category colours with Obsidian's default
/// theme, light.
const AGATE_PALETTE: [&str; 8] = [
    "#705fc3", "#d87429", "#019391", "#ca5558", "#b98e06", "#c35483", "#2f70c7", "#2c9849",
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
    chart.palette = AGATE_PALETTE
        .iter()
        .map(|color| (*color).to_string())
        .collect();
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
        assert_eq!(chart_views_palette(Some("earth"))[0], "#B37660");
        assert_eq!(chart_views_palette(Some("nope"))[0], "#6B8EAD");
        let colors = chart_views_group_colors(Some(&json!({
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
