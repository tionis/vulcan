//! Agate's Vega-Lite specs, read into [`ChartSpec`]s.
//!
//! The subset Vulcan computes over a base's rows:
//!
//! - unit specs and layers with one data mark (`bar`, `line`, `area`, `arc`,
//!   `point`, `circle`, `square`, `tick`, `rect`), plus `rule` layers at a
//!   constant (reference lines) and `text` layers (value labels);
//! - `x`/`y` (or `theta`/`color`) fields of the base, `count`, `sum`,
//!   `mean`, `min`, and `max` aggregates, time units, `bin`, a `color`
//!   series, `stack`, a measure `scale.domain`, and `sort`;
//! - `filter` (expressions over `datum` and field predicates), and the
//!   `aggregate`, `timeUnit`, and `bin` transforms when the encoding reads
//!   what they derive;
//! - `facet` (and the `row`, `column`, and `facet` channels) as one panel per
//!   value, and `concat`, `hconcat`, `vconcat`, and `repeat` as several
//!   charts.
//!
//! Anything else is refused with what it uses, and the view shows as a table.

use crate::bases_charts::{
    CategoryOrder, ChartAggregation, ChartAxis, ChartBin, ChartCurve, ChartDateUnit, ChartKind,
    ChartLayout, ChartSpec, FilterOp, LineDash, MeasureSpec, ReferenceLine, RowFilter,
    SeriesSource,
};
use serde_json::{Map, Value};
use std::collections::HashMap;

/// Agate's default (`auto` theme) category colours with Obsidian's default
/// theme, light.
const AGATE_PALETTE: [&str; 8] = [
    "#705fc3", "#d87429", "#019391", "#ca5558", "#b98e06", "#c35483", "#2f70c7", "#2c9849",
];

/// The same, dark.
const AGATE_DARK_PALETTE: [&str; 8] = [
    "#9084dd", "#ea9258", "#0bb5b2", "#e47b7b", "#e2b850", "#dd7aa1", "#5b93e0", "#5fb470",
];

fn strings(colors: &[&str]) -> Vec<String> {
    colors.iter().map(|color| (*color).to_string()).collect()
}

/// A field a transform derives: the base field it stands for and what was
/// done to it.
#[derive(Debug, Clone, Default)]
struct Derived {
    field: String,
    aggregate: Option<String>,
    time_unit: Option<String>,
    bin: Option<Value>,
}

/// What a spec inherits from the specs around it: filters and derived
/// fields.
#[derive(Debug, Clone, Default)]
struct Scope {
    filters: Vec<RowFilter>,
    derived: HashMap<String, Derived>,
}

impl Scope {
    fn with_transforms(&self, spec: &Map<String, Value>) -> Result<Self, String> {
        let mut scope = self.clone();
        let Some(steps) = spec.get("transform") else {
            return Ok(scope);
        };
        let steps = steps
            .as_array()
            .ok_or_else(|| "a `transform` that is not a list".to_string())?;
        for step in steps {
            let step = step
                .as_object()
                .ok_or_else(|| "a transform that is not a mapping".to_string())?;
            if let Some(filter) = step.get("filter") {
                let filter = read_filter(filter, &scope)?;
                scope.filters.push(filter);
            } else if let Some(unit) = step.get("timeUnit") {
                let unit = time_unit_name(unit).ok_or("a `timeUnit` transform without a unit")?;
                let (field, name) = derive_names(step, &scope)?;
                scope.derived.insert(
                    name,
                    Derived {
                        time_unit: Some(unit.to_string()),
                        ..field
                    },
                );
            } else if let Some(bin) = step.get("bin") {
                let (field, name) = derive_names(step, &scope)?;
                scope.derived.insert(
                    name,
                    Derived {
                        bin: Some(bin.clone()),
                        ..field
                    },
                );
            } else if let Some(Value::Array(aggregates)) = step.get("aggregate") {
                for aggregate in aggregates {
                    let op = aggregate
                        .get("op")
                        .and_then(Value::as_str)
                        .ok_or("an `aggregate` transform without an `op`")?;
                    let name = aggregate
                        .get("as")
                        .and_then(Value::as_str)
                        .ok_or("an `aggregate` transform without `as`")?;
                    let field = match aggregate.get("field").and_then(Value::as_str) {
                        Some(field) => scope.resolve(field)?,
                        None => Derived {
                            field: "file.name".to_string(),
                            ..Derived::default()
                        },
                    };
                    scope.derived.insert(
                        name.to_string(),
                        Derived {
                            aggregate: Some(op.to_string()),
                            ..field
                        },
                    );
                }
            } else {
                const TRANSFORMS: [&str; 15] = [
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
                    "sample",
                    "stack",
                    "window",
                ];
                let kind = TRANSFORMS
                    .iter()
                    .find(|name| step.contains_key(**name))
                    .copied()
                    .unwrap_or("unknown");
                return Err(format!("a `{kind}` transform"));
            }
        }
        Ok(scope)
    }

    /// A field name as the base field it stands for.
    fn resolve(&self, field: &str) -> Result<Derived, String> {
        if let Some(derived) = self.derived.get(field) {
            return Ok(derived.clone());
        }
        Ok(Derived {
            field: base_field(field)?,
            ..Derived::default()
        })
    }
}

/// A `timeUnit` or `bin` transform's field and the name it derives.
fn derive_names(step: &Map<String, Value>, scope: &Scope) -> Result<(Derived, String), String> {
    let field = step
        .get("field")
        .and_then(Value::as_str)
        .ok_or("a transform without a `field`")?;
    let name = match step.get("as") {
        Some(Value::String(name)) => name.clone(),
        Some(Value::Array(names)) => names
            .first()
            .and_then(Value::as_str)
            .ok_or("a transform without `as`")?
            .to_string(),
        _ => return Err("a transform without `as`".to_string()),
    };
    Ok((scope.resolve(field)?, name))
}

/// A field of the base: `note.…`, `file.…`, `formula.…`, or `group`.
fn base_field(field: &str) -> Result<String, String> {
    if field == "group"
        || ["file.", "note.", "formula."]
            .iter()
            .any(|prefix| field.starts_with(prefix))
    {
        Ok(field.to_string())
    } else {
        Err(format!("the field `{field}`, which is not a base property"))
    }
}

fn time_unit_name(unit: &Value) -> Option<&str> {
    match unit {
        Value::String(unit) => Some(unit),
        Value::Object(unit) => unit.get("unit").and_then(Value::as_str),
        _ => None,
    }
}

/// A Vega-Lite time unit as Vulcan's date buckets.
fn date_unit(unit: &str) -> Result<ChartDateUnit, String> {
    let bare = unit.strip_prefix("utc").unwrap_or(unit);
    match bare {
        "yearmonthdate" => Ok(ChartDateUnit::Day),
        "yearweek" => Ok(ChartDateUnit::SundayWeek),
        "yearmonth" => Ok(ChartDateUnit::Month),
        "year" => Ok(ChartDateUnit::Year),
        "yearquarter" => Ok(ChartDateUnit::Quarter),
        "month" => Ok(ChartDateUnit::MonthOfYear),
        "day" => Ok(ChartDateUnit::Weekday),
        "date" => Ok(ChartDateUnit::DayOfMonth),
        _ => Err(format!("the time unit `{unit}`")),
    }
}

/// A Vega-Lite encoding channel, with what a transform derived its field
/// from.
struct Channel<'a> {
    map: &'a Map<String, Value>,
    derived: Option<Derived>,
}

impl<'a> Channel<'a> {
    fn new(map: &'a Map<String, Value>, scope: &Scope) -> Self {
        let derived = map
            .get("field")
            .and_then(Value::as_str)
            .and_then(|field| scope.derived.get(field))
            .cloned();
        Self { map, derived }
    }

    fn field(&self) -> Result<Option<String>, String> {
        if let Some(derived) = &self.derived {
            return Ok(Some(derived.field.clone()));
        }
        match self.map.get("field") {
            None => Ok(None),
            Some(Value::String(field)) => base_field(field).map(Some),
            Some(Value::Object(field)) if field.contains_key("repeat") => {
                Err("a `repeat` field outside `repeat`".to_string())
            }
            Some(_) => Err("a field that is not a name".to_string()),
        }
    }

    fn kind(&self) -> Option<&str> {
        self.map.get("type").and_then(Value::as_str)
    }

    fn aggregate(&self) -> Option<&str> {
        self.map
            .get("aggregate")
            .and_then(Value::as_str)
            .or_else(|| self.derived.as_ref()?.aggregate.as_deref())
    }

    fn time_unit(&self) -> Option<&str> {
        self.map
            .get("timeUnit")
            .and_then(time_unit_name)
            .or_else(|| self.derived.as_ref()?.time_unit.as_deref())
    }

    fn bin(&self) -> Option<ChartBin> {
        let bin = self
            .map
            .get("bin")
            .or_else(|| self.derived.as_ref()?.bin.as_ref())?;
        let read = |bin: &Map<String, Value>| ChartBin {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            max_bins: bin
                .get("maxbins")
                .and_then(Value::as_f64)
                .map_or(10, |bins| bins.max(1.0) as usize),
            step: bin.get("step").and_then(Value::as_f64),
        };
        match bin {
            Value::Bool(true) => Some(read(&Map::new())),
            Value::Object(bin) => Some(read(bin)),
            // `"binned"` data is already binned: read it as it is.
            _ => None,
        }
    }

    fn title(&self) -> Option<String> {
        match self.map.get("title") {
            Some(Value::String(title)) => Some(title.clone()),
            _ => None,
        }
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

fn spec_title(spec: &Map<String, Value>) -> Option<String> {
    let text = match spec.get("title")? {
        Value::String(title) => return Some(title.clone()),
        Value::Object(title) => title.get("text")?,
        _ => return None,
    };
    match text {
        Value::String(text) => Some(text.clone()),
        Value::Array(lines) => Some(
            lines
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => None,
    }
}

/// Read a Vega-Lite spec into the charts it draws: one, or several for
/// `concat` and `repeat`.
pub(crate) fn vega_lite_specs(spec: &Value) -> Result<Vec<ChartSpec>, String> {
    let mut specs = Vec::new();
    collect_specs(spec, &Scope::default(), &mut specs)?;
    if specs.is_empty() {
        return Err("no chart".to_string());
    }
    Ok(specs)
}

fn collect_specs(spec: &Value, parent: &Scope, out: &mut Vec<ChartSpec>) -> Result<(), String> {
    let map = spec
        .as_object()
        .ok_or_else(|| "a value that is not a mapping".to_string())?;
    let schema = map.get("$schema").and_then(Value::as_str).unwrap_or("");
    if schema.contains("/schema/vega/")
        || ["marks", "scales", "signals", "axes"]
            .iter()
            .any(|key| map.contains_key(*key))
    {
        return Err("Vega rather than Vega-Lite".to_string());
    }
    let scope = parent.with_transforms(map)?;
    let title = spec_title(map);
    let first = out.len();

    for key in ["concat", "hconcat", "vconcat"] {
        if let Some(children) = map.get(key) {
            let children = children
                .as_array()
                .ok_or_else(|| format!("a `{key}` that is not a list"))?;
            for child in children {
                collect_specs(child, &scope, out)?;
            }
            return Ok(());
        }
    }

    if let Some(repeat) = map.get("repeat") {
        let child = map.get("spec").ok_or("a `repeat` without a `spec`")?;
        let names = |value: Option<&Value>| -> Vec<Option<String>> {
            match value.and_then(Value::as_array) {
                Some(fields) => fields
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|field| Some(field.to_string()))
                    .collect(),
                None => vec![None],
            }
        };
        let combinations: Vec<Vec<(&str, String)>> = match repeat {
            Value::Array(_) => names(Some(repeat))
                .into_iter()
                .flatten()
                .map(|field| vec![("repeat", field)])
                .collect(),
            Value::Object(repeat) => {
                if repeat.contains_key("layer") {
                    return Err("a layer `repeat`".to_string());
                }
                let rows = names(repeat.get("row"));
                let columns = names(repeat.get("column"));
                rows.iter()
                    .flat_map(|row| {
                        columns.iter().map(move |column| {
                            let mut fields = Vec::new();
                            fields.extend(row.clone().map(|field| ("row", field)));
                            fields.extend(column.clone().map(|field| ("column", field)));
                            fields
                        })
                    })
                    .filter(|fields| !fields.is_empty())
                    .collect()
            }
            _ => return Err("a `repeat` that is neither a list nor a mapping".to_string()),
        };
        for fields in combinations {
            let before = out.len();
            collect_specs(&substitute_repeat(child, &fields), &scope, out)?;
            let label = fields
                .iter()
                .map(|(_, field)| field_label(field))
                .collect::<Vec<_>>()
                .join(" × ");
            for spec in &mut out[before..] {
                spec.title.get_or_insert_with(|| label.clone());
            }
        }
        return Ok(());
    }

    if let Some(facet) = map.get("facet") {
        let child = map.get("spec").ok_or("a `facet` without a `spec`")?;
        let field = facet_field(facet)?;
        collect_specs(child, &scope, out)?;
        for spec in &mut out[first..] {
            spec.facet = Some(field.clone());
            spec.title = spec.title.take().or_else(|| title.clone());
        }
        return Ok(());
    }

    let mut chart = unit_spec(map, &scope)?;
    chart.title = title;
    out.push(chart);
    Ok(())
}

/// A `facet` mapping's field: `field`, or one of `row`/`column`.
fn facet_field(facet: &Value) -> Result<String, String> {
    let field = |value: &Value| value.get("field").and_then(Value::as_str).map(base_field);
    if let Some(field) = field(facet) {
        return field;
    }
    match (facet.get("row"), facet.get("column")) {
        (Some(_), Some(_)) => Err("a `facet` by both `row` and `column`".to_string()),
        (Some(one), None) | (None, Some(one)) => {
            field(one).unwrap_or_else(|| Err("a `facet` without a field".to_string()))
        }
        (None, None) => Err("a `facet` without a field".to_string()),
    }
}

/// `note.my rating` as `my rating`.
fn field_label(field: &str) -> String {
    field
        .split_once('.')
        .map_or(field, |(_, name)| name)
        .to_string()
}

/// The spec with each `{"repeat": "row"}` field replaced by its field.
fn substitute_repeat(spec: &Value, fields: &[(&str, String)]) -> Value {
    match spec {
        Value::Object(map) => {
            if let Some(Value::String(key)) = map.get("repeat") {
                if map.len() == 1 {
                    if let Some((_, field)) = fields.iter().find(|(name, _)| name == key) {
                        return Value::String(field.clone());
                    }
                }
            }
            Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), substitute_repeat(value, fields)))
                    .collect(),
            )
        }
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|value| substitute_repeat(value, fields))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The colour of a heatmap's fullest cell, from a Vega colour scheme.
fn scheme_color(scheme: Option<&str>) -> Option<&'static str> {
    let scheme = scheme?;
    let color = match scheme.trim_end_matches(|c: char| c.is_ascii_digit() || c == '-') {
        "greens" | "yellowgreen" | "bluegreen" => "#00441b",
        "blues" | "purpleblue" | "greenblue" => "#08306b",
        "oranges" | "yelloworangebrown" | "yelloworangered" => "#7f2704",
        "reds" | "orangered" | "purplered" | "redpurple" => "#67000d",
        "purples" | "bluepurple" => "#3f007d",
        "greys" => "#000000",
        "viridis" | "plasma" | "magma" | "inferno" | "cividis" | "turbo" => "#440154",
        _ => return None,
    };
    Some(color)
}

/// One unit spec, or a layer of them, as a chart.
#[allow(clippy::too_many_lines)] // one pass over the encoding
fn unit_spec(spec: &Map<String, Value>, scope: &Scope) -> Result<ChartSpec, String> {
    const DATA_MARKS: [&str; 9] = [
        "bar", "line", "area", "arc", "point", "circle", "square", "tick", "rect",
    ];
    let top_encoding = spec.get("encoding").and_then(Value::as_object);
    let mut scope = scope.clone();
    let mut decorations: Vec<&Map<String, Value>> = Vec::new();
    let (mark, layer_encoding) = match spec.get("layer").and_then(Value::as_array) {
        Some(layers) => {
            let layer = layers
                .iter()
                .find(|layer| {
                    mark_type(layer.get("mark"))
                        .is_some_and(|mark| DATA_MARKS.contains(&mark.as_str()))
                })
                .or_else(|| layers.first())
                .ok_or_else(|| "an empty `layer`".to_string())?;
            if layer.get("layer").is_some() {
                return Err("a nested `layer`".to_string());
            }
            if let Some(layer) = layer.as_object() {
                scope = scope.with_transforms(layer)?;
            }
            decorations.extend(
                layers
                    .iter()
                    .filter(|other| !std::ptr::eq(*other, layer))
                    .filter_map(Value::as_object),
            );
            (
                layer.get("mark"),
                layer.get("encoding").and_then(Value::as_object),
            )
        }
        None => (spec.get("mark"), None),
    };
    let mut encoding = top_encoding.cloned().unwrap_or_default();
    if let Some(layer) = layer_encoding {
        encoding.extend(layer.clone());
    }
    let mark_name = mark_type(mark).ok_or_else(|| "no `mark`".to_string())?;
    let mark_options = mark.and_then(Value::as_object);
    let kind = match mark_name.as_str() {
        "bar" => ChartKind::Bar,
        "line" => ChartKind::Line,
        "area" => ChartKind::Area,
        "arc" => ChartKind::Pie,
        "point" | "circle" | "square" | "tick" => ChartKind::Scatter,
        "rect" => ChartKind::Heatmap,
        other => return Err(format!("a `{other}` mark")),
    };
    let channel = |key: &str| {
        encoding
            .get(key)
            .and_then(Value::as_object)
            .map(|map| Channel::new(map, &scope))
    };
    let mut facet = None;
    for key in ["facet", "row", "column"] {
        if let Some(channel) = channel(key) {
            if facet.is_some() {
                return Err("a `facet` by both `row` and `column`".to_string());
            }
            facet = Some(
                channel
                    .field()?
                    .ok_or_else(|| format!("a `{key}` channel without a field"))?,
            );
        }
    }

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
    // A category axis's date buckets, from its time unit.
    let unit_of = |channel: &Channel<'_>| channel.time_unit().map(date_unit).transpose();

    let mut chart;
    if kind == ChartKind::Pie {
        let theta = channel("theta").ok_or_else(|| "an arc without `theta`".to_string())?;
        let color = channel("color").ok_or_else(|| "an arc without `color`".to_string())?;
        let x = color
            .field()?
            .ok_or_else(|| "an arc whose `color` has no field".to_string())?;
        chart = ChartSpec::new(kind, x, vec![measure_of(&theta, kind)?]);
        chart.x_title = color.title();
        chart.date_unit = unit_of(&color)?;
        chart.series = SeriesSource::Measure;
        chart.ignore_null = true;
        // A nominal colour scale lists its values in order.
        if chart.date_unit.is_none() {
            chart.category_order = CategoryOrder::Label { descending: false };
        }
        chart.style.donut = mark_options
            .and_then(|mark| mark.get("innerRadius"))
            .and_then(Value::as_f64)
            .is_some_and(|radius| radius > 0.0);
    } else if kind == ChartKind::Heatmap {
        let x = channel("x").ok_or_else(|| "a `rect` without `x`".to_string())?;
        let y = channel("y").ok_or_else(|| "a `rect` without `y`".to_string())?;
        let measure = match channel("color") {
            Some(color) => {
                let mut measure = measure_of(&color, kind)?;
                if color.aggregate().is_none() && color.field()?.is_none() {
                    measure.aggregation = ChartAggregation::Count;
                }
                (measure, color)
            }
            None => return Err("a `rect` without `color`".to_string()),
        };
        let (measure, color) = measure;
        let x_field = x.field()?.ok_or("a `rect` whose `x` has no field")?;
        let y_field = y.field()?.ok_or("a `rect` whose `y` has no field")?;
        chart = ChartSpec::new(kind, x_field, vec![measure]);
        chart.x_title = x.title();
        chart.y_title = y.title().or_else(|| Some(field_label(&y_field)));
        chart.date_unit = unit_of(&x)?;
        chart.series_date_unit = unit_of(&y)?;
        chart.series = SeriesSource::Property(y_field);
        chart.axis = Some(ChartAxis::Category);
        chart.category_order = if chart.date_unit.is_some() {
            CategoryOrder::Natural
        } else {
            CategoryOrder::Label { descending: false }
        };
        let scheme = color
            .map
            .get("scale")
            .and_then(|scale| scale.get("scheme"))
            .and_then(|scheme| match scheme {
                Value::String(name) => Some(name.as_str()),
                Value::Object(scheme) => scheme.get("name").and_then(Value::as_str),
                _ => None,
            });
        if let Some(color) = scheme_color(scheme) {
            chart.palette = vec![color.to_string()];
            chart.dark_palette = vec![color.to_string()];
        }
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
        chart.date_unit = unit_of(category)?;
        chart.bin = category.bin();
        chart.axis = Some(match category.kind() {
            _ if chart.bin.is_some() => ChartAxis::Category,
            Some("quantitative") => ChartAxis::Value,
            Some("temporal") => ChartAxis::Time,
            _ => ChartAxis::Category,
        });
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
            None if category.is_category() && chart.date_unit.is_none() => {
                CategoryOrder::Label { descending: false }
            }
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
        if matches!(kind, ChartKind::Line | ChartKind::Area) {
            read_line_mark(&mut chart, mark_options);
        }
    }
    for layer in decorations {
        read_decoration(&mut chart, layer);
    }
    chart.facet = facet;
    if !scope.filters.is_empty() {
        chart.row_filter = Some(if scope.filters.len() == 1 {
            scope.filters.remove(0)
        } else {
            RowFilter::All(scope.filters)
        });
    }
    chart.explode_lists = false;
    if chart.palette.is_empty() {
        chart.palette = strings(&AGATE_PALETTE);
        chart.dark_palette = strings(&AGATE_DARK_PALETTE);
    }
    Ok(chart)
}

/// A line or area mark's curve, width, and points. Vega-Lite draws no
/// points unless the mark asks.
fn read_line_mark(chart: &mut ChartSpec, mark: Option<&Map<String, Value>>) {
    let option = |key: &str| mark.and_then(|mark| mark.get(key));
    chart.style.curve = match option("interpolate").and_then(Value::as_str) {
        Some("monotone") => ChartCurve::Monotone,
        Some("basis" | "cardinal" | "catmull-rom" | "natural") => ChartCurve::Natural,
        Some("step") => ChartCurve::Step,
        Some("step-before") => ChartCurve::StepBefore,
        Some("step-after") => ChartCurve::StepAfter,
        _ => ChartCurve::Linear,
    };
    chart.style.line_width = option("strokeWidth").and_then(Value::as_f64);
    chart.style.hide_points = match option("point") {
        None | Some(Value::Null | Value::Bool(false)) => true,
        Some(Value::String(point)) => point == "transparent",
        Some(_) => false,
    };
}

/// A layer drawn over the chart's data: a `rule` at a constant is a
/// reference line, a `text` layer writes the values. Others (the points
/// over a line) are left to the chart's own drawing.
fn read_decoration(chart: &mut ChartSpec, layer: &Map<String, Value>) {
    let mark = layer.get("mark");
    match mark_type(mark).as_deref() {
        Some("text") => chart.style.value_labels = true,
        Some("rule") => {
            let encoding = layer.get("encoding");
            let datum = ["y", "x"]
                .iter()
                .find_map(|key| encoding?.get(*key)?.get("datum").and_then(Value::as_f64));
            let Some(value) = datum else { return };
            let option = |key: &str| mark.and_then(|mark| mark.get(key));
            chart.style.reference_lines.push(ReferenceLine {
                value,
                name: None,
                color: option("color")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                dash: match option("strokeDash") {
                    Some(Value::Array(dash)) if !dash.is_empty() => LineDash::Dashed,
                    _ => LineDash::Solid,
                },
                width: option("strokeWidth").and_then(Value::as_f64).unwrap_or(1.0),
            });
        }
        _ => {}
    }
}

// ── Filters ──────────────────────────────────────────────────────────────────

/// A Vega-Lite filter: an expression over `datum`, or a field predicate.
fn read_filter(filter: &Value, scope: &Scope) -> Result<RowFilter, String> {
    match filter {
        Value::String(text) => FilterParser::new(text)
            .and_then(|mut parser| parser.parse())
            .map_err(|()| format!("the filter `{text}`")),
        Value::Bool(value) => Ok(RowFilter::Constant(*value)),
        Value::Object(predicate) => {
            let list = |key: &str| -> Option<Result<Vec<RowFilter>, String>> {
                predicate.get(key).map(|items| {
                    items
                        .as_array()
                        .ok_or_else(|| format!("a filter `{key}` that is not a list"))?
                        .iter()
                        .map(|item| read_filter(item, scope))
                        .collect()
                })
            };
            if let Some(filters) = list("and") {
                return filters.map(RowFilter::All);
            }
            if let Some(filters) = list("or") {
                return filters.map(RowFilter::Any);
            }
            if let Some(filter) = predicate.get("not") {
                return Ok(RowFilter::Not(Box::new(read_filter(filter, scope)?)));
            }
            if predicate.contains_key("param") || predicate.contains_key("timeUnit") {
                return Err(format!("the filter `{filter}`"));
            }
            let field = predicate
                .get("field")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("the filter `{filter}`"))?;
            let property = scope.resolve(field)?.field;
            let compare = |op, value: &Value| RowFilter::Compare {
                property: property.clone(),
                op,
                value: value.clone(),
            };
            for (key, op) in [
                ("equal", FilterOp::Eq),
                ("lt", FilterOp::Lt),
                ("lte", FilterOp::Le),
                ("gt", FilterOp::Gt),
                ("gte", FilterOp::Ge),
            ] {
                if let Some(value) = predicate.get(key) {
                    return Ok(compare(op, value));
                }
            }
            if let Some(Value::Array(values)) = predicate.get("oneOf") {
                return Ok(RowFilter::OneOf {
                    property,
                    values: values.clone(),
                });
            }
            if let Some(Value::Array(range)) = predicate.get("range") {
                return Ok(RowFilter::Range {
                    property,
                    low: range.first().and_then(Value::as_f64),
                    high: range.get(1).and_then(Value::as_f64),
                });
            }
            if let Some(Value::Bool(valid)) = predicate.get("valid") {
                let test = RowFilter::Valid(property);
                return Ok(if *valid {
                    test
                } else {
                    RowFilter::Not(Box::new(test))
                });
            }
            Err(format!("the filter `{filter}`"))
        }
        _ => Err(format!("the filter `{filter}`")),
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Name(String),
    Text(String),
    Number(f64),
    Symbol(&'static str),
}

/// An operand of a comparison.
enum Operand {
    Field(String),
    Literal(Value),
    Test(RowFilter),
}

/// A parser for the filter expressions people write in Agate specs:
/// comparisons of `datum` fields with literals, `isValid(…)`, `!`, `&&`,
/// `||`, and parentheses.
struct FilterParser {
    tokens: Vec<Token>,
    position: usize,
}

impl FilterParser {
    fn new(text: &str) -> Result<Self, ()> {
        const SYMBOLS: [&str; 16] = [
            "===", "!==", "==", "!=", "<=", ">=", "&&", "||", "<", ">", "!", "(", ")", "[", "]",
            ".",
        ];
        let mut tokens = Vec::new();
        let chars: Vec<char> = text.chars().collect();
        let mut index = 0;
        while index < chars.len() {
            let c = chars[index];
            if c.is_whitespace() {
                index += 1;
            } else if c == '"' || c == '\'' {
                let mut value = String::new();
                index += 1;
                loop {
                    let next = *chars.get(index).ok_or(())?;
                    index += 1;
                    match next {
                        '\\' => {
                            value.push(*chars.get(index).ok_or(())?);
                            index += 1;
                        }
                        quote if quote == c => break,
                        other => value.push(other),
                    }
                }
                tokens.push(Token::Text(value));
            } else if c.is_ascii_digit()
                || (c == '-' && chars.get(index + 1).is_some_and(char::is_ascii_digit))
            {
                let start = index;
                index += 1;
                while chars
                    .get(index)
                    .is_some_and(|c| c.is_ascii_digit() || *c == '.')
                {
                    index += 1;
                }
                let number: String = chars[start..index].iter().collect();
                tokens.push(Token::Number(number.parse().map_err(|_| ())?));
            } else if c.is_alphabetic() || c == '_' || c == '$' {
                let start = index;
                while chars
                    .get(index)
                    .is_some_and(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
                {
                    index += 1;
                }
                tokens.push(Token::Name(chars[start..index].iter().collect()));
            } else {
                let rest: String = chars[index..chars.len().min(index + 3)].iter().collect();
                let symbol = SYMBOLS
                    .iter()
                    .find(|symbol| rest.starts_with(**symbol))
                    .ok_or(())?;
                tokens.push(Token::Symbol(symbol));
                index += symbol.len();
            }
        }
        Ok(Self {
            tokens,
            position: 0,
        })
    }

    fn parse(&mut self) -> Result<RowFilter, ()> {
        let filter = self.or()?;
        if self.position == self.tokens.len() {
            Ok(filter)
        } else {
            Err(())
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.position)
    }

    fn eat(&mut self, symbol: &str) -> bool {
        if matches!(self.peek(), Some(Token::Symbol(found)) if *found == symbol) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn or(&mut self) -> Result<RowFilter, ()> {
        let mut filters = vec![self.and()?];
        while self.eat("||") {
            filters.push(self.and()?);
        }
        Ok(if filters.len() == 1 {
            filters.remove(0)
        } else {
            RowFilter::Any(filters)
        })
    }

    fn and(&mut self) -> Result<RowFilter, ()> {
        let mut filters = vec![self.unary()?];
        while self.eat("&&") {
            filters.push(self.unary()?);
        }
        Ok(if filters.len() == 1 {
            filters.remove(0)
        } else {
            RowFilter::All(filters)
        })
    }

    fn unary(&mut self) -> Result<RowFilter, ()> {
        if self.eat("!") {
            return Ok(RowFilter::Not(Box::new(self.unary()?)));
        }
        let left = self.operand()?;
        let op = [
            ("===", FilterOp::Eq),
            ("==", FilterOp::Eq),
            ("!==", FilterOp::Ne),
            ("!=", FilterOp::Ne),
            ("<=", FilterOp::Le),
            (">=", FilterOp::Ge),
            ("<", FilterOp::Lt),
            (">", FilterOp::Gt),
        ]
        .into_iter()
        .find(|(symbol, _)| self.eat(symbol))
        .map(|(_, op)| op);
        let Some(op) = op else {
            return Ok(match left {
                Operand::Test(filter) => filter,
                Operand::Literal(value) => RowFilter::Constant(truthy(&value)),
                // A bare field passes when it holds a truthy value.
                Operand::Field(property) => RowFilter::All(vec![
                    RowFilter::Valid(property.clone()),
                    RowFilter::Compare {
                        property: property.clone(),
                        op: FilterOp::Ne,
                        value: Value::String(String::new()),
                    },
                    RowFilter::Compare {
                        property: property.clone(),
                        op: FilterOp::Ne,
                        value: Value::Bool(false),
                    },
                    RowFilter::Compare {
                        property,
                        op: FilterOp::Ne,
                        value: Value::from(0),
                    },
                ]),
            });
        };
        let right = self.operand()?;
        let flipped = |op| match op {
            FilterOp::Lt => FilterOp::Gt,
            FilterOp::Le => FilterOp::Ge,
            FilterOp::Gt => FilterOp::Lt,
            FilterOp::Ge => FilterOp::Le,
            other => other,
        };
        match (left, right) {
            (Operand::Field(property), Operand::Literal(value)) => Ok(RowFilter::Compare {
                property,
                op,
                value,
            }),
            (Operand::Literal(value), Operand::Field(property)) => Ok(RowFilter::Compare {
                property,
                op: flipped(op),
                value,
            }),
            _ => Err(()),
        }
    }

    fn operand(&mut self) -> Result<Operand, ()> {
        let token = self.peek().cloned().ok_or(())?;
        self.position += 1;
        match token {
            Token::Symbol("(") => {
                let filter = self.or()?;
                if !self.eat(")") {
                    return Err(());
                }
                Ok(Operand::Test(filter))
            }
            Token::Text(text) => Ok(Operand::Literal(Value::String(text))),
            Token::Number(number) => Ok(Operand::Literal(Value::from(number))),
            Token::Name(name) => match name.as_str() {
                "true" => Ok(Operand::Literal(Value::Bool(true))),
                "false" => Ok(Operand::Literal(Value::Bool(false))),
                "null" => Ok(Operand::Literal(Value::Null)),
                "datum" => self.datum_path().map(Operand::Field),
                "isValid" => {
                    if !self.eat("(") {
                        return Err(());
                    }
                    let Operand::Field(property) = self.operand()? else {
                        return Err(());
                    };
                    if !self.eat(")") {
                        return Err(());
                    }
                    Ok(Operand::Test(RowFilter::Valid(property)))
                }
                _ => Err(()),
            },
            Token::Symbol(_) => Err(()),
        }
    }

    /// `datum.note.status`, `datum["note"]["my status"]`, or
    /// `datum['note.status']`, as `note.status`.
    fn datum_path(&mut self) -> Result<String, ()> {
        let mut parts = Vec::new();
        loop {
            if self.eat(".") {
                match self.peek().cloned() {
                    Some(Token::Name(name)) => {
                        self.position += 1;
                        parts.push(name);
                    }
                    _ => return Err(()),
                }
            } else if self.eat("[") {
                match self.peek().cloned() {
                    Some(Token::Text(name)) => {
                        self.position += 1;
                        parts.push(name);
                    }
                    _ => return Err(()),
                }
                if !self.eat("]") {
                    return Err(());
                }
            } else {
                break;
            }
        }
        if parts.is_empty() {
            return Err(());
        }
        base_field(&parts.join(".")).map_err(|_| ())
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[allow(clippy::needless_pass_by_value)] // called with `json!` literals
    fn one(spec: Value) -> ChartSpec {
        let mut specs = vega_lite_specs(&spec).expect("readable spec");
        assert_eq!(specs.len(), 1);
        specs.remove(0)
    }

    #[test]
    fn vega_lite_bars_lines_pies_and_points_read_into_specs() {
        // Agate's "bars" recipe: categories down the side, counted.
        let spec = one(json!({
            "mark": {"type": "bar", "tooltip": true},
            "encoding": {
                "y": {"field": "note.status", "type": "nominal", "sort": "-x"},
                "x": {"aggregate": "count", "title": "Notes"},
                "color": {"field": "note.priority", "type": "nominal"}
            }
        }));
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

        let line = one(json!({"layer": [
            {"mark": {"type": "line", "interpolate": "monotone"}, "encoding": {
                "x": {"field": "note.date", "type": "temporal", "timeUnit": "yearmonth"},
                "y": {"field": "note.value", "type": "quantitative", "aggregate": "mean"}}},
            {"mark": "circle"}
        ]}));
        assert_eq!(line.kind, ChartKind::Line);
        assert_eq!(line.date_unit, Some(ChartDateUnit::Month));
        assert_eq!(line.measures[0].aggregation, ChartAggregation::Average);
        assert_eq!(line.style.curve, ChartCurve::Monotone);
        assert!(line.style.hide_points);

        let pie = one(
            json!({"mark": {"type": "arc", "innerRadius": 40}, "encoding": {
            "theta": {"aggregate": "count"}, "color": {"field": "note.status"}}}),
        );
        assert_eq!((pie.kind, pie.x.as_str()), (ChartKind::Pie, "note.status"));
        assert!(pie.style.donut);

        let points = one(json!({"mark": "tick", "encoding": {
            "x": {"field": "note.pages", "type": "quantitative"},
            "y": {"field": "note.rating", "type": "quantitative"}}}));
        assert_eq!(points.kind, ChartKind::Scatter);
        assert_eq!(points.measures[0].aggregation, ChartAggregation::None);

        for (spec, reason) in [
            (json!({"marks": []}), "Vega rather than Vega-Lite"),
            (json!({"mark": "geoshape"}), "a `geoshape` mark"),
            (
                json!({"mark": "bar", "transform": [{"calculate": "1", "as": "x"}]}),
                "a `calculate` transform",
            ),
            (
                json!({"mark": "bar", "encoding": {"x": {"field": "rating"}, "y": {"aggregate": "count"}}}),
                "the field `rating`, which is not a base property",
            ),
            (
                json!({"mark": "bar", "transform": [{"filter": "year(datum.note.date) > 2020"}]}),
                "the filter `year(datum.note.date) > 2020`",
            ),
            (
                json!({"mark": "bar", "encoding": {"x": {"field": "note.d", "timeUnit": "hours"},
                    "y": {"aggregate": "count"}}}),
                "the time unit `hours`",
            ),
        ] {
            assert_eq!(vega_lite_specs(&spec).unwrap_err(), reason);
        }
    }

    #[test]
    fn agate_recipes_read_with_their_filters_bins_and_time_units() {
        // The "bars" recipe's filter, as Agate fills it in.
        let bars = one(json!({
            "mark": "bar",
            "encoding": {"y": {"field": "note.genre", "type": "nominal"},
                "x": {"aggregate": "count"}},
            "transform": [{"filter": "isValid(datum[\"note\"][\"genre\"]) && datum[\"note\"][\"genre\"] !== ''"}]
        }));
        assert_eq!(
            bars.row_filter,
            Some(RowFilter::All(vec![
                RowFilter::Valid("note.genre".to_string()),
                RowFilter::Compare {
                    property: "note.genre".to_string(),
                    op: FilterOp::Ne,
                    value: json!(""),
                },
            ]))
        );

        // The histogram recipe.
        let histogram = one(json!({"mark": "bar", "encoding": {
            "x": {"field": "note.rating", "type": "quantitative", "bin": {"maxbins": 20}},
            "y": {"aggregate": "count"}}}));
        assert_eq!(
            histogram.bin,
            Some(ChartBin {
                max_bins: 20,
                step: None
            })
        );
        assert_eq!(histogram.axis, Some(ChartAxis::Category));

        // The calendar heatmap recipe: weeks across, weekdays down.
        let calendar = one(json!({
            "mark": {"type": "rect"},
            "encoding": {
                "x": {"field": "note.date", "timeUnit": "yearweek", "type": "ordinal"},
                "y": {"field": "note.date", "timeUnit": "day", "type": "ordinal"},
                "color": {"aggregate": "count", "type": "quantitative",
                    "scale": {"scheme": "greens"}}
            }
        }));
        assert_eq!(calendar.kind, ChartKind::Heatmap);
        assert_eq!(calendar.date_unit, Some(ChartDateUnit::SundayWeek));
        assert_eq!(calendar.series_date_unit, Some(ChartDateUnit::Weekday));
        assert_eq!(
            calendar.series,
            SeriesSource::Property("note.date".to_string())
        );
        assert_eq!(calendar.palette, vec!["#00441b".to_string()]);

        // Derived fields stand for what they were derived from.
        let derived = one(json!({
            "transform": [
                {"timeUnit": "yearmonth", "field": "note.date", "as": "month"},
                {"aggregate": [{"op": "sum", "field": "note.hours", "as": "total"}],
                    "groupby": ["month"]},
                {"filter": {"field": "note.status", "oneOf": ["done", "open"]}}
            ],
            "mark": "line",
            "encoding": {"x": {"field": "month", "type": "temporal"},
                "y": {"field": "total", "type": "quantitative"}}
        }));
        assert_eq!(derived.x, "note.date");
        assert_eq!(derived.date_unit, Some(ChartDateUnit::Month));
        assert_eq!(derived.measures[0].property, "note.hours");
        assert_eq!(derived.measures[0].aggregation, ChartAggregation::Sum);
        assert!(matches!(derived.row_filter, Some(RowFilter::OneOf { .. })));
    }

    #[test]
    fn rule_and_text_layers_decorate_the_chart() {
        let chart = one(json!({"layer": [
            {"mark": "bar", "encoding": {"x": {"field": "note.status", "type": "nominal"},
                "y": {"aggregate": "count"}}},
            {"mark": {"type": "text"}},
            {"mark": {"type": "rule", "color": "red", "strokeDash": [4, 2]},
                "encoding": {"y": {"datum": 3}}}
        ]}));
        assert!(chart.style.value_labels);
        assert_eq!(chart.style.reference_lines.len(), 1);
        let line = &chart.style.reference_lines[0];
        assert_eq!((line.value, line.dash), (3.0, LineDash::Dashed));
        assert_eq!(line.color.as_deref(), Some("red"));
    }

    #[test]
    fn facets_concats_and_repeats_make_several_charts() {
        let facet = one(json!({
            "facet": {"field": "note.project"},
            "spec": {"mark": "bar", "encoding": {"x": {"field": "note.status", "type": "nominal"},
                "y": {"aggregate": "count"}}}
        }));
        assert_eq!(facet.facet.as_deref(), Some("note.project"));
        let channel = one(json!({"mark": "bar", "encoding": {
            "x": {"field": "note.status", "type": "nominal"}, "y": {"aggregate": "count"},
            "column": {"field": "note.owner"}}}));
        assert_eq!(channel.facet.as_deref(), Some("note.owner"));

        let concat = vega_lite_specs(&json!({
            "transform": [{"filter": {"field": "note.done", "equal": true}}],
            "hconcat": [
                {"mark": "bar", "encoding": {"x": {"field": "note.a", "type": "nominal"},
                    "y": {"aggregate": "count"}}, "title": "A"},
                {"mark": "arc", "encoding": {"theta": {"aggregate": "count"},
                    "color": {"field": "note.b"}}}
            ]
        }))
        .expect("concat");
        assert_eq!(concat.len(), 2);
        assert_eq!(concat[0].title.as_deref(), Some("A"));
        assert_eq!(concat[1].kind, ChartKind::Pie);
        assert!(concat.iter().all(|spec| spec.row_filter.is_some()));

        let repeat = vega_lite_specs(&json!({
            "repeat": ["note.pages", "note.rating"],
            "spec": {"mark": "bar", "encoding": {
                "x": {"field": {"repeat": "repeat"}, "type": "quantitative", "bin": true},
                "y": {"aggregate": "count"}}}
        }))
        .expect("repeat");
        let fields: Vec<_> = repeat.iter().map(|spec| spec.x.as_str()).collect();
        assert_eq!(fields, ["note.pages", "note.rating"]);
        assert_eq!(repeat[1].title.as_deref(), Some("rating"));
    }

    #[test]
    fn filter_expressions_parse() {
        let parse = |text: &str| FilterParser::new(text).and_then(|mut parser| parser.parse());
        assert_eq!(
            parse("datum.note.rating >= 4 || !(datum['note.done'])"),
            Ok(RowFilter::Any(vec![
                RowFilter::Compare {
                    property: "note.rating".to_string(),
                    op: FilterOp::Ge,
                    value: json!(4.0),
                },
                RowFilter::Not(Box::new(RowFilter::All(vec![
                    RowFilter::Valid("note.done".to_string()),
                    RowFilter::Compare {
                        property: "note.done".to_string(),
                        op: FilterOp::Ne,
                        value: json!(""),
                    },
                    RowFilter::Compare {
                        property: "note.done".to_string(),
                        op: FilterOp::Ne,
                        value: json!(false),
                    },
                    RowFilter::Compare {
                        property: "note.done".to_string(),
                        op: FilterOp::Ne,
                        value: json!(0),
                    },
                ]))),
            ]))
        );
        assert_eq!(
            parse("3 < datum.note.n"),
            Ok(RowFilter::Compare {
                property: "note.n".to_string(),
                op: FilterOp::Gt,
                value: json!(3.0),
            })
        );
        assert!(parse("datum.note.a == datum.note.b").is_err());
        assert!(parse("datum.rating > 1").is_err());
        assert!(parse("datum.note.a ==").is_err());
    }
}
