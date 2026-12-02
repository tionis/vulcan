//! Drawing a [`BasesChart`]: a static SVG for HTML output and a Unicode
//! text chart for Markdown, the CLI, and the TUI. No script and no chart
//! library: pages stay static and portable.

use crate::bases_charts::{
    value_text_number, BasesChart, BasesChartMeasure, BasesChartSeries, ChartKind, ChartLayout,
};
use std::fmt::Write as _;

const WIDTH: f64 = 640.0;
const HEIGHT: f64 = 320.0;
const LEFT: f64 = 56.0;
const RIGHT: f64 = 16.0;
const TOP: f64 = 16.0;
const BOTTOM: f64 = 72.0;

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn number(value: f64) -> String {
    value_text_number(value)
}

/// One `<figure>` per measure (a radar overlays every measure in one).
#[must_use]
pub fn render_chart_svg(chart: &BasesChart) -> String {
    render_chart_svg_linked(chart, &|_| None)
}

/// [`render_chart_svg`], with marks that stand for one note linked to it:
/// `href` gives a note path's URL, or `None` to leave it unlinked. Every
/// mark's tooltip names the notes behind it.
#[must_use]
pub fn render_chart_svg_linked(
    chart: &BasesChart,
    href: &dyn Fn(&str) -> Option<String>,
) -> String {
    let links = Links { href };
    let mut out = String::new();
    if chart.kind == ChartKind::Radar {
        out.push_str(&figure(chart, None, &radar_svg(chart)));
        return out;
    }
    for measure in &chart.measures {
        let body = match chart.kind {
            ChartKind::Bar => bar_svg(chart, measure, &links),
            ChartKind::Line | ChartKind::Area => line_svg(chart, measure, &links),
            ChartKind::Pie => pie_svg(chart, measure, &links),
            ChartKind::Scatter => scatter_svg(chart, measure, &links),
            ChartKind::Radar => String::new(),
        };
        out.push_str(&figure(chart, Some(measure), &body));
    }
    out
}

/// Tooltips that name a mark's notes, and links for one-note marks.
struct Links<'a> {
    href: &'a dyn Fn(&str) -> Option<String>,
}

impl Links<'_> {
    /// A mark with its tooltip, linked when it stands for exactly one note.
    fn mark(&self, element: &str, attributes: &str, label: &str, paths: &[String]) -> String {
        const SHOWN: usize = 5;
        let mut title = label.to_string();
        if !paths.is_empty() {
            let names: Vec<&str> = paths
                .iter()
                .take(SHOWN)
                .map(|path| {
                    let name = path.rsplit('/').next().unwrap_or(path);
                    name.strip_suffix(".md").unwrap_or(name)
                })
                .collect();
            title.push('\n');
            title.push_str(&names.join(", "));
            if paths.len() > SHOWN {
                let _ = write!(title, " (+{} more)", paths.len() - SHOWN);
            }
        }
        let mark = format!(
            "<{element} {attributes}><title>{}</title></{element}>",
            escape(&title)
        );
        match paths {
            [only] => (self.href)(only).map_or(mark.clone(), |href| {
                format!("<a href=\"{}\">{mark}</a>", escape(&href))
            }),
            _ => mark,
        }
    }
}

fn figure(chart: &BasesChart, measure: Option<&BasesChartMeasure>, body: &str) -> String {
    let caption = measure.map_or_else(
        || {
            chart
                .measures
                .iter()
                .map(|measure| measure.display_name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        },
        |measure| {
            if chart.x.display_name.is_empty() {
                measure.display_name.clone()
            } else {
                format!("{} by {}", measure.display_name, chart.x.display_name)
            }
        },
    );
    let series: Vec<String> = match measure {
        Some(measure) => measure
            .series
            .iter()
            .map(|series| series.name.clone())
            .collect(),
        None => radar_polygon_names(chart),
    };
    // The legend is drawn inside the SVG so a page needs no stylesheet.
    let mut legend = String::new();
    if series.len() > 1 && chart.kind != ChartKind::Pie {
        let mut x = LEFT;
        for (index, name) in series.iter().enumerate() {
            let text: String = name.chars().take(24).collect();
            #[allow(clippy::cast_precision_loss)]
            let width = 22.0 + 6.5 * text.chars().count() as f64;
            if x + width > WIDTH {
                break;
            }
            let _ = write!(
                legend,
                "<rect x=\"{x:.1}\" y=\"{:.1}\" width=\"10\" height=\"10\" fill=\"{}\"/><text x=\"{:.1}\" y=\"{:.1}\" fill=\"#333\">{}</text>",
                HEIGHT - 18.0,
                chart.series_color(index, name),
                x + 14.0,
                HEIGHT - 9.0,
                escape(&text)
            );
            x += width;
        }
    }
    format!(
        "<figure class=\"bases-chart bases-chart-{kind}\"><svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {WIDTH} {HEIGHT}\" role=\"img\" aria-label=\"{label}\" font-family=\"sans-serif\" font-size=\"11\">{body}{legend}</svg><figcaption>{caption}</figcaption></figure>",
        kind = format!("{:?}", chart.kind).to_ascii_lowercase(),
        label = escape(&caption),
        caption = escape(&caption),
    )
}

/// The y range: the overrides, else 0 to the largest value (or the
/// smallest, when negative).
fn y_range(chart: &BasesChart, values: impl Iterator<Item = f64>) -> (f64, f64) {
    let (mut low, mut high) = (0.0_f64, 0.0_f64);
    for value in values {
        low = low.min(value);
        high = high.max(value);
    }
    let low = chart.y_min.unwrap_or(low);
    let mut high = chart.y_max.unwrap_or(high);
    if high <= low {
        high = low + 1.0;
    }
    (low, high)
}

struct Plot {
    low: f64,
    high: f64,
}

impl Plot {
    fn y(&self, value: f64) -> f64 {
        let height = HEIGHT - TOP - BOTTOM;
        let clamped = value.clamp(self.low, self.high);
        TOP + height - (clamped - self.low) / (self.high - self.low) * height
    }

    fn axes(&self, out: &mut String) {
        let height = HEIGHT - TOP - BOTTOM;
        for step in 0..=4 {
            let value = self.low + (self.high - self.low) * f64::from(step) / 4.0;
            let y = TOP + height - height * f64::from(step) / 4.0;
            let _ = write!(
                out,
                "<line x1=\"{LEFT}\" x2=\"{}\" y1=\"{y:.1}\" y2=\"{y:.1}\" stroke=\"#ddd\"/><text x=\"{}\" y=\"{:.1}\" text-anchor=\"end\" fill=\"#555\">{}</text>",
                WIDTH - RIGHT,
                LEFT - 6.0,
                y + 4.0,
                escape(&number(value))
            );
        }
    }
}

fn category_labels(out: &mut String, categories: &[String], slot: f64) {
    let step = (categories.len() / 24).max(1);
    for (index, label) in categories.iter().enumerate().step_by(step) {
        #[allow(clippy::cast_precision_loss)]
        let x = LEFT + slot * (index as f64 + 0.5);
        let y = HEIGHT - BOTTOM + 14.0;
        let text: String = label.chars().take(18).collect();
        let _ = write!(
            out,
            "<text x=\"{x:.1}\" y=\"{y:.1}\" text-anchor=\"end\" transform=\"rotate(-35 {x:.1} {y:.1})\" fill=\"#333\">{}</text>",
            escape(&text)
        );
    }
}

fn slot_width(categories: usize) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let count = categories.max(1) as f64;
    (WIDTH - LEFT - RIGHT) / count
}

/// Each category's values, made percentages of the category total when the
/// layout asks.
fn layout_values(chart: &BasesChart, measure: &BasesChartMeasure) -> Vec<Vec<Option<f64>>> {
    let mut values: Vec<Vec<Option<f64>>> = measure
        .series
        .iter()
        .map(|series| series.values.clone())
        .collect();
    if chart.layout == ChartLayout::Percent {
        for category in 0..measure.categories.len() {
            let total: f64 = values
                .iter()
                .filter_map(|series| series[category])
                .map(f64::abs)
                .sum();
            for series in &mut values {
                if let Some(value) = series[category].as_mut() {
                    *value = if total == 0.0 {
                        0.0
                    } else {
                        *value / total * 100.0
                    };
                }
            }
        }
    }
    values
}

fn stacked(chart: &BasesChart) -> bool {
    matches!(chart.layout, ChartLayout::Stacked | ChartLayout::Percent)
}

/// Horizontal bars: room for category labels on the left and value labels
/// below.
const BAR_LABELS: f64 = 140.0;
const BAR_BOTTOM: f64 = 40.0;

/// Where a value falls along a bar chart's value axis, in either
/// orientation.
struct ValueAxis {
    low: f64,
    high: f64,
    horizontal: bool,
}

impl ValueAxis {
    fn position(&self, value: f64) -> f64 {
        if !self.horizontal {
            return Plot {
                low: self.low,
                high: self.high,
            }
            .y(value);
        }
        let clamped = value.clamp(self.low, self.high);
        BAR_LABELS + (clamped - self.low) / (self.high - self.low) * (WIDTH - RIGHT - BAR_LABELS)
    }

    fn draw(&self, out: &mut String) {
        if !self.horizontal {
            Plot {
                low: self.low,
                high: self.high,
            }
            .axes(out);
            return;
        }
        for step in 0..=4 {
            let value = self.low + (self.high - self.low) * f64::from(step) / 4.0;
            let x = self.position(value);
            let _ = write!(
                out,
                "<line x1=\"{x:.1}\" x2=\"{x:.1}\" y1=\"{TOP}\" y2=\"{:.1}\" stroke=\"#ddd\"/><text x=\"{x:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#555\">{}</text>",
                HEIGHT - BAR_BOTTOM,
                HEIGHT - BAR_BOTTOM + 14.0,
                escape(&number(value))
            );
        }
    }
}

#[allow(clippy::too_many_lines)] // both orientations share the bar geometry
fn bar_svg(chart: &BasesChart, measure: &BasesChartMeasure, links: &Links) -> String {
    let values = layout_values(chart, measure);
    let categories = measure.categories.len();
    let totals = (0..categories).flat_map(|category| {
        if stacked(chart) {
            let positive: f64 = values
                .iter()
                .filter_map(|s| s[category])
                .filter(|v| *v > 0.0)
                .sum();
            let negative: f64 = values
                .iter()
                .filter_map(|s| s[category])
                .filter(|v| *v < 0.0)
                .sum();
            vec![positive, negative]
        } else {
            values.iter().filter_map(|s| s[category]).collect()
        }
    });
    let (low, high) = if chart.layout == ChartLayout::Percent {
        (0.0, 100.0)
    } else {
        y_range(chart, totals.collect::<Vec<_>>().into_iter())
    };
    let axis = ValueAxis {
        low,
        high,
        horizontal: chart.horizontal,
    };
    let mut out = String::new();
    axis.draw(&mut out);
    #[allow(clippy::cast_precision_loss)]
    let slot = if chart.horizontal {
        (HEIGHT - TOP - BAR_BOTTOM) / categories.max(1) as f64
    } else {
        slot_width(categories)
    };
    let origin = if chart.horizontal { TOP } else { LEFT };
    #[allow(clippy::cast_precision_loss)]
    let series_count = values.len().max(1) as f64;
    for category in 0..categories {
        #[allow(clippy::cast_precision_loss)]
        let start = origin + slot * category as f64 + slot * 0.1;
        let inner = slot * 0.8;
        let (mut up, mut down) = (0.0_f64, 0.0_f64);
        for (index, series) in values.iter().enumerate() {
            let Some(value) = series[category] else {
                continue;
            };
            let (offset, thickness, from, to) = if stacked(chart) {
                let base = if value >= 0.0 { up } else { down };
                let top = base + value;
                if value >= 0.0 {
                    up = top;
                } else {
                    down = top;
                }
                (start, inner, base, top)
            } else {
                #[allow(clippy::cast_precision_loss)]
                let thickness = inner / series_count;
                #[allow(clippy::cast_precision_loss)]
                let offset = start + thickness * index as f64;
                (offset, thickness, 0.0_f64.max(low), value)
            };
            let (p1, p2) = (axis.position(from), axis.position(to));
            let (x, y, width, height) = if chart.horizontal {
                (
                    p1.min(p2),
                    offset,
                    (p1 - p2).abs().max(0.5),
                    (thickness - 1.0).max(1.0),
                )
            } else {
                (
                    offset,
                    p1.min(p2),
                    (thickness - 1.0).max(1.0),
                    (p1 - p2).abs().max(0.5),
                )
            };
            let series_entry = &measure.series[index];
            let label = format!(
                "{} · {}: {}",
                series_entry.name,
                measure.categories[category],
                number(value)
            );
            out.push_str(&links.mark(
                "rect",
                &format!(
                    "x=\"{x:.1}\" y=\"{y:.1}\" width=\"{width:.1}\" height=\"{height:.1}\" fill=\"{}\"",
                    chart.series_color(index, &series_entry.name)
                ),
                &label,
                series_entry.paths.get(category).map_or(&[][..], Vec::as_slice),
            ));
        }
    }
    if chart.horizontal {
        let step = (categories / 24).max(1);
        for (index, label) in measure.categories.iter().enumerate().step_by(step) {
            #[allow(clippy::cast_precision_loss)]
            let y = TOP + slot * (index as f64 + 0.5) + 4.0;
            let text: String = label.chars().take(22).collect();
            let _ = write!(
                out,
                "<text x=\"{:.1}\" y=\"{y:.1}\" text-anchor=\"end\" fill=\"#333\">{}</text>",
                BAR_LABELS - 6.0,
                escape(&text)
            );
        }
    } else {
        category_labels(&mut out, &measure.categories, slot);
    }
    out
}

fn line_svg(chart: &BasesChart, measure: &BasesChartMeasure, links: &Links) -> String {
    let area = chart.kind == ChartKind::Area;
    let categories = measure.categories.len();
    // Areas stack; lines do not.
    let mut cumulative = vec![0.0_f64; categories];
    let mut layers = Vec::new();
    for series in &measure.series {
        let mut layer = Vec::with_capacity(categories);
        for (category, value) in series.values.iter().enumerate() {
            layer.push(value.map(|value| {
                if area {
                    let base = cumulative[category];
                    cumulative[category] += value;
                    (base, base + value)
                } else {
                    (0.0, value)
                }
            }));
        }
        layers.push(layer);
    }
    let (low, high) = y_range(
        chart,
        layers.iter().flatten().flatten().map(|(_, top)| *top),
    );
    let plot = Plot { low, high };
    let mut out = String::new();
    plot.axes(&mut out);
    let slot = slot_width(categories);
    #[allow(clippy::cast_precision_loss)]
    let x_at = |category: usize| LEFT + slot * (category as f64 + 0.5);
    for (index, layer) in layers.iter().enumerate().rev() {
        // A gap (null) breaks the line into runs.
        let mut runs: Vec<Vec<(usize, f64, f64)>> = vec![Vec::new()];
        for (category, point) in layer.iter().enumerate() {
            match point {
                Some((base, top)) => runs.last_mut().unwrap().push((category, *base, *top)),
                None => runs.push(Vec::new()),
            }
        }
        for run in runs.iter().filter(|run| !run.is_empty()) {
            let top: Vec<String> = run
                .iter()
                .map(|(category, _, top)| format!("{:.1},{:.1}", x_at(*category), plot.y(*top)))
                .collect();
            if area {
                let bottom: Vec<String> = run
                    .iter()
                    .rev()
                    .map(|(category, base, _)| {
                        format!("{:.1},{:.1}", x_at(*category), plot.y(*base))
                    })
                    .collect();
                let _ = write!(
                    out,
                    "<polygon points=\"{} {}\" fill=\"{}\" fill-opacity=\"0.55\" stroke=\"{}\"/>",
                    top.join(" "),
                    bottom.join(" "),
                    chart.series_color(index, &measure.series[index].name),
                    chart.series_color(index, &measure.series[index].name)
                );
            } else {
                let _ = write!(
                    out,
                    "<polyline points=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"2\"/>",
                    top.join(" "),
                    chart.series_color(index, &measure.series[index].name)
                );
            }
            for (category, _, top) in run {
                let series = &measure.series[index];
                out.push_str(&links.mark(
                    "circle",
                    &format!(
                        "cx=\"{:.1}\" cy=\"{:.1}\" r=\"2.5\" fill=\"{}\"",
                        x_at(*category),
                        plot.y(*top),
                        chart.series_color(index, &series.name),
                    ),
                    &format!(
                        "{} · {}: {}",
                        series.name,
                        measure.categories[*category],
                        number(
                            top - if area {
                                run_base(*category, layer)
                            } else {
                                0.0
                            }
                        )
                    ),
                    series.paths.get(*category).map_or(&[][..], Vec::as_slice),
                ));
            }
        }
    }
    category_labels(&mut out, &measure.categories, slot);
    out
}

fn run_base(category: usize, layer: &[Option<(f64, f64)>]) -> f64 {
    layer[category].map_or(0.0, |(base, _)| base)
}

/// Pie slices: one per category and series, named `<series> · <x>` when the
/// chart is grouped.
fn pie_slices(measure: &BasesChartMeasure) -> Vec<(String, f64, &[String])> {
    let grouped = measure.series.len() > 1
        || measure.series.first().is_some_and(|series| {
            series.name != "All files" && series.name != measure.display_name
        });
    let mut slices = Vec::new();
    for series in &measure.series {
        for (index, (category, value)) in measure.categories.iter().zip(&series.values).enumerate()
        {
            let Some(value) = value.filter(|value| *value > 0.0) else {
                continue;
            };
            let name = if grouped {
                format!("{} · {category}", series.name)
            } else {
                category.clone()
            };
            let paths = series.paths.get(index).map_or(&[][..], Vec::as_slice);
            slices.push((name, value, paths));
        }
    }
    slices
}

fn pie_svg(chart: &BasesChart, measure: &BasesChartMeasure, links: &Links) -> String {
    let slices = pie_slices(measure);
    let total: f64 = slices.iter().map(|(_, value, _)| value).sum();
    let mut out = String::new();
    if total <= 0.0 {
        return out;
    }
    let (cx, cy, radius) = (HEIGHT / 2.0, HEIGHT / 2.0, HEIGHT / 2.0 - 16.0);
    let mut angle = -std::f64::consts::FRAC_PI_2;
    for (index, (name, value, paths)) in slices.iter().enumerate() {
        let share = value / total;
        let label = if chart.show_percentages {
            format!("{name}: {:.1}%", share * 100.0)
        } else {
            format!("{name}: {}", number(*value))
        };
        if (share - 1.0).abs() < f64::EPSILON {
            out.push_str(&links.mark(
                "circle",
                &format!(
                    "cx=\"{cx}\" cy=\"{cy}\" r=\"{radius}\" fill=\"{}\"",
                    chart.series_color(index, name)
                ),
                &label,
                paths,
            ));
        } else {
            let end = angle + share * std::f64::consts::TAU;
            let large = i32::from(share > 0.5);
            out.push_str(&links.mark(
                "path",
                &format!(
                    "d=\"M{cx},{cy} L{:.2},{:.2} A{radius},{radius} 0 {large} 1 {:.2},{:.2} Z\" fill=\"{}\" stroke=\"#fff\" stroke-width=\"2\"",
                    cx + radius * angle.cos(),
                    cy + radius * angle.sin(),
                    cx + radius * end.cos(),
                    cy + radius * end.sin(),
                    chart.series_color(index, name)
                ),
                &label,
                paths,
            ));
            angle = end;
        }
        #[allow(clippy::cast_precision_loss)]
        let y = 24.0 + 18.0 * index as f64;
        if y < HEIGHT - 8.0 {
            let _ = write!(
                out,
                "<rect x=\"{}\" y=\"{:.1}\" width=\"10\" height=\"10\" fill=\"{}\"/><text x=\"{}\" y=\"{:.1}\" fill=\"#333\">{}</text>",
                HEIGHT + 16.0,
                y - 9.0,
                chart.series_color(index, name),
                HEIGHT + 32.0,
                y,
                escape(&label)
            );
        }
    }
    out
}

fn scatter_svg(chart: &BasesChart, measure: &BasesChartMeasure, links: &Links) -> String {
    let points: Vec<(usize, f64, f64, Option<&str>, &str)> = measure
        .series
        .iter()
        .enumerate()
        .flat_map(|(index, series)| {
            series.points.iter().map(move |point| {
                (
                    index,
                    point.x,
                    point.y,
                    point.label.as_deref(),
                    point.path.as_str(),
                )
            })
        })
        .collect();
    if points.is_empty() {
        // An aggregated scatter has categories instead of points.
        return line_points_only(chart, measure);
    }
    let (x_low, x_high) = points
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), point| {
            (low.min(point.1), high.max(point.1))
        });
    let x_span = if x_high > x_low { x_high - x_low } else { 1.0 };
    let (low, high) = y_range(chart, points.iter().map(|point| point.2));
    let plot = Plot { low, high };
    let mut out = String::new();
    plot.axes(&mut out);
    let width = WIDTH - LEFT - RIGHT;
    for (index, x, y, label, path) in &points {
        let px = LEFT + (x - x_low) / x_span * width * 0.96 + width * 0.02;
        let title = label.map_or_else(
            || format!("{}, {}", number(*x), number(*y)),
            |label| format!("{label}: {}, {}", number(*x), number(*y)),
        );
        let paths = if path.is_empty() {
            Vec::new()
        } else {
            vec![(*path).to_string()]
        };
        out.push_str(&links.mark(
            "circle",
            &format!(
                "cx=\"{px:.1}\" cy=\"{:.1}\" r=\"4\" fill=\"{}\" fill-opacity=\"0.8\"",
                plot.y(*y),
                chart.series_color(*index, &measure.series[*index].name),
            ),
            &title,
            &paths,
        ));
    }
    for step in 0..=4 {
        let value = x_low + x_span * f64::from(step) / 4.0;
        let px = LEFT + width * 0.02 + width * 0.96 * f64::from(step) / 4.0;
        let _ = write!(
            out,
            "<text x=\"{px:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#555\">{}</text>",
            HEIGHT - BOTTOM + 16.0,
            escape(&number(value))
        );
    }
    out
}

fn line_points_only(chart: &BasesChart, measure: &BasesChartMeasure) -> String {
    let (low, high) = y_range(
        chart,
        measure
            .series
            .iter()
            .flat_map(|s| s.values.iter().flatten().copied()),
    );
    let plot = Plot { low, high };
    let mut out = String::new();
    plot.axes(&mut out);
    let slot = slot_width(measure.categories.len());
    for (index, series) in measure.series.iter().enumerate() {
        for (category, value) in series.values.iter().enumerate() {
            let Some(value) = value else { continue };
            #[allow(clippy::cast_precision_loss)]
            let x = LEFT + slot * (category as f64 + 0.5);
            let _ = write!(
                out,
                "<circle cx=\"{x:.1}\" cy=\"{:.1}\" r=\"4\" fill=\"{}\"/>",
                plot.y(*value),
                chart.series_color(index, &series.name)
            );
        }
    }
    category_labels(&mut out, &measure.categories, slot);
    out
}

#[allow(clippy::too_many_lines)] // one drawing pass
fn radar_svg(chart: &BasesChart) -> String {
    // Spokes: categories in first-appearance order across measures, kept
    // when some polygon has a finite value there.
    let mut spokes: Vec<String> = Vec::new();
    for measure in &chart.measures {
        for (category, label) in measure.categories.iter().enumerate() {
            if !spokes.contains(label)
                && measure
                    .series
                    .iter()
                    .any(|series| series.values.get(category).copied().flatten().is_some())
            {
                spokes.push(label.clone());
            }
        }
    }
    let mut out = String::new();
    if spokes.len() < 3 && spokes.is_empty() {
        return out;
    }
    let spokes_ref = &spokes;
    let polygons: Vec<(String, Vec<f64>)> = chart
        .measures
        .iter()
        .flat_map(|measure| {
            measure
                .series
                .iter()
                .map(move |series| spoke_values(measure, series, spokes_ref))
        })
        .zip(radar_polygon_names(chart))
        .map(|(values, name)| (name, values))
        .collect();
    let shared_max = polygons
        .iter()
        .flat_map(|(_, values)| values.iter().copied())
        .fold(0.0_f64, f64::max)
        .max(f64::MIN_POSITIVE);
    let per_spoke_max: Vec<f64> = (0..spokes.len())
        .map(|spoke| {
            polygons
                .iter()
                .map(|(_, values)| values[spoke])
                .fold(0.0_f64, f64::max)
                .max(f64::MIN_POSITIVE)
        })
        .collect();
    let by_category = chart.radar_scale.as_deref() == Some("category");
    let (cx, cy, radius) = (WIDTH / 2.0, HEIGHT / 2.0, HEIGHT / 2.0 - 28.0);
    #[allow(clippy::cast_precision_loss)]
    let point = |spoke: usize, fraction: f64| {
        let angle = -std::f64::consts::FRAC_PI_2
            + std::f64::consts::TAU * spoke as f64 / spokes.len() as f64;
        (
            cx + radius * fraction * angle.cos(),
            cy + radius * fraction * angle.sin(),
        )
    };
    for ring in 1..=4 {
        let ring_points: Vec<String> = (0..spokes.len())
            .map(|spoke| {
                let (x, y) = point(spoke, f64::from(ring) / 4.0);
                format!("{x:.1},{y:.1}")
            })
            .collect();
        let _ = write!(
            out,
            "<polygon points=\"{}\" fill=\"none\" stroke=\"#ddd\"/>",
            ring_points.join(" ")
        );
    }
    for (spoke, label) in spokes.iter().enumerate() {
        let (x, y) = point(spoke, 1.0);
        let (lx, ly) = point(spoke, 1.12);
        let _ = write!(
            out,
            "<line x1=\"{cx}\" y1=\"{cy}\" x2=\"{x:.1}\" y2=\"{y:.1}\" stroke=\"#ddd\"/><text x=\"{lx:.1}\" y=\"{ly:.1}\" text-anchor=\"middle\" fill=\"#333\">{}</text>",
            escape(label)
        );
    }
    for (index, (name, values)) in polygons.iter().enumerate() {
        let shape: Vec<String> = values
            .iter()
            .enumerate()
            .map(|(spoke, value)| {
                let max = if by_category {
                    per_spoke_max[spoke]
                } else {
                    shared_max
                };
                let (x, y) = point(spoke, (value / max).clamp(0.0, 1.0));
                format!("{x:.1},{y:.1}")
            })
            .collect();
        let _ = write!(
            out,
            "<polygon points=\"{}\" fill=\"{}\" fill-opacity=\"0.25\" stroke=\"{}\" stroke-width=\"2\"><title>{}</title></polygon>",
            shape.join(" "),
            chart.series_color(index, name),
            chart.series_color(index, name),
            escape(name)
        );
    }
    out
}

/// One polygon per measure and series: `<measure> · <series>` when there are
/// several measures and the chart is grouped.
fn radar_polygon_names(chart: &BasesChart) -> Vec<String> {
    chart
        .measures
        .iter()
        .flat_map(|measure| {
            measure.series.iter().map(move |series| {
                if chart.measures.len() > 1 && series.name != "All files" {
                    format!("{} · {}", measure.display_name, series.name)
                } else if chart.measures.len() > 1 {
                    measure.display_name.clone()
                } else {
                    series.name.clone()
                }
            })
        })
        .collect()
}

fn spoke_values(
    measure: &BasesChartMeasure,
    series: &BasesChartSeries,
    spokes: &[String],
) -> Vec<f64> {
    spokes
        .iter()
        .map(|spoke| {
            measure
                .categories
                .iter()
                .position(|category| category == spoke)
                .and_then(|index| series.values.get(index).copied().flatten())
                .unwrap_or(0.0)
        })
        .collect()
}

/// A text chart: per category, one Unicode bar per series.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn render_chart_text(chart: &BasesChart) -> String {
    const BAR: usize = 30;
    let mut out = String::new();
    for measure in &chart.measures {
        let aggregation = format!("{:?}", measure.aggregation).to_ascii_lowercase();
        if chart.x.display_name.is_empty() {
            let _ = writeln!(out, "{} ({aggregation})", measure.display_name);
        } else {
            let _ = writeln!(
                out,
                "{} by {} ({aggregation})",
                measure.display_name, chart.x.display_name
            );
        }
        let points: Vec<_> = measure
            .series
            .iter()
            .flat_map(|s| s.points.iter().map(move |p| (s, p)))
            .collect();
        if !points.is_empty() {
            for line in scatter_plot(chart, &points) {
                let _ = writeln!(out, "  {line}");
            }
            for (series, point) in points {
                let label = point.label.as_deref().unwrap_or(&point.path);
                let _ = writeln!(
                    out,
                    "  {label}: {} = {}, {} = {}{}",
                    chart.x.display_name,
                    number(point.x),
                    measure.display_name,
                    number(point.y),
                    if measure.series.len() > 1 {
                        format!(" ({})", series.name)
                    } else {
                        String::new()
                    }
                );
            }
            continue;
        }
        let values = layout_values(chart, measure);
        let max = values
            .iter()
            .flatten()
            .flatten()
            .map(|value| value.abs())
            .fold(0.0_f64, f64::max);
        let total: f64 = values.iter().flatten().flatten().sum();
        let label_width = measure
            .categories
            .iter()
            .map(|label| label.chars().count())
            .max()
            .unwrap_or(0)
            .min(24);
        let series_width = measure
            .series
            .iter()
            .map(|series| series.name.chars().count())
            .max()
            .unwrap_or(0)
            .min(20);
        let grouped = measure.series.len() > 1;
        if matches!(chart.kind, ChartKind::Line | ChartKind::Area) {
            write_trend(&mut out, chart, measure, &values, series_width);
        }
        for (category, label) in measure.categories.iter().enumerate() {
            let label: String = label.chars().take(label_width).collect();
            for (index, series) in measure.series.iter().enumerate() {
                let value = values[index][category];
                let shown_label = if index == 0 { label.as_str() } else { "" };
                let series_name = if grouped {
                    format!(
                        " {:<series_width$}",
                        series.name.chars().take(series_width).collect::<String>()
                    )
                } else {
                    String::new()
                };
                let bar =
                    value.map_or_else(String::new, |value| unicode_bar(value.abs(), max, BAR));
                let value_text = value.map_or_else(
                    || "–".to_string(),
                    |value| {
                        if chart.kind == ChartKind::Pie && total > 0.0 {
                            format!("{} ({:.1}%)", number(value), value / total * 100.0)
                        } else if chart.layout == ChartLayout::Percent {
                            format!("{value:.1}%")
                        } else {
                            number(value)
                        }
                    },
                );
                let _ = writeln!(
                    out,
                    "  {shown_label:<label_width$}{series_name} │{bar} {value_text}"
                );
            }
        }
    }
    out
}

/// A line or area chart's trend, one sparkline per series, written before
/// its values.
fn write_trend(
    out: &mut String,
    chart: &BasesChart,
    measure: &BasesChartMeasure,
    values: &[Vec<Option<f64>>],
    series_width: usize,
) {
    let grouped = measure.series.len() > 1;
    for (index, series) in measure.series.iter().enumerate() {
        let name = if grouped {
            format!(
                "{:<series_width$} ",
                series.name.chars().take(series_width).collect::<String>()
            )
        } else {
            String::new()
        };
        let _ = writeln!(out, "  {name}{}", sparkline(&values[index], chart.y_min));
    }
}

/// One block character per value, scaled between the lowest value (or the
/// chart's minimum) and the highest; a gap where a value is missing.
fn sparkline(values: &[Option<f64>], y_min: Option<f64>) -> String {
    const LEVELS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let present = values.iter().flatten().copied();
    let low = y_min.unwrap_or_else(|| present.clone().fold(f64::INFINITY, f64::min));
    let high = present.fold(f64::NEG_INFINITY, f64::max);
    values
        .iter()
        .map(|value| match value {
            None => ' ',
            Some(value) if high <= low => LEVELS[if *value > low { 7 } else { 0 }],
            Some(value) => {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let level = (((value - low) / (high - low)) * 7.0)
                    .round()
                    .clamp(0.0, 7.0) as usize;
                LEVELS[level]
            }
        })
        .collect()
}

/// A character grid of scatter points: `•` for one point, `◆` where several
/// share a cell, with the value range on each axis.
fn scatter_plot(
    chart: &BasesChart,
    points: &[(&BasesChartSeries, &crate::bases_charts::BasesChartPoint)],
) -> Vec<String> {
    const WIDTH: usize = 48;
    const HEIGHT: usize = 12;
    let (x_low, x_high) = range(points.iter().map(|(_, point)| point.x));
    let (y_low, y_high) = range(points.iter().map(|(_, point)| point.y));
    let y_low = chart.y_min.unwrap_or(y_low).min(y_low);
    let y_high = chart.y_max.unwrap_or(y_high).max(y_high);
    let mut grid = vec![vec![' '; WIDTH]; HEIGHT];
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    let cell = |value: f64, low: f64, high: f64, cells: usize| -> usize {
        if high <= low {
            return cells / 2;
        }
        (((value - low) / (high - low)) * (cells - 1) as f64).round() as usize
    };
    for (_, point) in points {
        let column = cell(point.x, x_low, x_high, WIDTH);
        let row = HEIGHT - 1 - cell(point.y, y_low, y_high, HEIGHT);
        let slot = &mut grid[row][column];
        *slot = if *slot == ' ' { '•' } else { '◆' };
    }
    let high_label = number(y_high);
    let low_label = number(y_low);
    let width = high_label.chars().count().max(low_label.chars().count());
    let mut lines = Vec::with_capacity(HEIGHT + 2);
    for (index, row) in grid.into_iter().enumerate() {
        let label = match index {
            0 => high_label.as_str(),
            i if i == HEIGHT - 1 => low_label.as_str(),
            _ => "",
        };
        lines.push(format!(
            "{label:>width$} │{}",
            row.into_iter().collect::<String>()
        ));
    }
    lines.push(format!("{:>width$} └{}", "", "─".repeat(WIDTH)));
    let low_x = number(x_low);
    let high_x = number(x_high);
    let gap = WIDTH.saturating_sub(low_x.chars().count() + high_x.chars().count());
    lines.push(format!(
        "{:>width$}  {low_x}{}{high_x}",
        "",
        " ".repeat(gap)
    ));
    lines
}

fn range(values: impl Iterator<Item = f64>) -> (f64, f64) {
    values.fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
        (low.min(value), high.max(value))
    })
}

fn unicode_bar(value: f64, max: f64, width: usize) -> String {
    const PARTS: [char; 8] = ['▏', '▎', '▍', '▌', '▋', '▊', '▉', '█'];
    if max <= 0.0 {
        return String::new();
    }
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    let eighths = ((value / max) * (width * 8) as f64).round() as usize;
    let mut bar = "█".repeat(eighths / 8);
    if !eighths.is_multiple_of(8) {
        bar.push(PARTS[eighths % 8 - 1]);
    }
    bar
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bases_charts::{BasesChartX, ChartAggregation, ChartAxis};

    fn sample(kind: ChartKind, layout: ChartLayout) -> BasesChart {
        BasesChart {
            kind,
            x: BasesChartX {
                property: "note.month".to_string(),
                display_name: "Month".to_string(),
                axis: ChartAxis::Category,
                date_unit: None,
            },
            layout,
            y_min: Some(0.0),
            y_max: None,
            show_percentages: false,
            radar_scale: None,
            palette: Vec::new(),
            series_colors: std::collections::BTreeMap::new(),
            horizontal: false,
            measures: vec![BasesChartMeasure {
                property: "file.name".to_string(),
                display_name: "Tasks".to_string(),
                aggregation: ChartAggregation::Count,
                categories: vec![
                    "2026-09".to_string(),
                    "2026-10".to_string(),
                    "<b>".to_string(),
                ],
                series: vec![
                    BasesChartSeries {
                        name: "done".to_string(),
                        values: vec![Some(2.0), None, Some(4.0)],
                        points: Vec::new(),
                        paths: Vec::new(),
                    },
                    BasesChartSeries {
                        name: "open".to_string(),
                        values: vec![Some(2.0), Some(1.0), None],
                        points: Vec::new(),
                        paths: Vec::new(),
                    },
                ],
            }],
        }
    }

    #[test]
    fn every_kind_renders_escaped_static_svg() {
        for kind in [
            ChartKind::Bar,
            ChartKind::Line,
            ChartKind::Area,
            ChartKind::Pie,
            ChartKind::Radar,
            ChartKind::Scatter,
        ] {
            let svg = render_chart_svg(&sample(kind, ChartLayout::Grouped));
            assert!(
                svg.starts_with("<figure class=\"bases-chart"),
                "{kind:?}: {svg}"
            );
            assert!(
                svg.contains("<svg xmlns=\"http://www.w3.org/2000/svg\""),
                "{kind:?}"
            );
            assert!(!svg.contains("<b>"), "{kind:?}: labels are escaped");
            assert!(!svg.contains("<script"), "{kind:?}");
            assert!(!svg.contains("NaN"), "{kind:?}: {svg}");
        }
    }

    #[test]
    fn marks_name_their_notes_and_link_one_note_marks() {
        let mut chart = sample(ChartKind::Bar, ChartLayout::Grouped);
        chart.measures[0].series[0].paths = vec![
            vec!["Tasks/a.md".to_string()],
            Vec::new(),
            (1..=7).map(|n| format!("Tasks/t{n}.md")).collect(),
        ];
        let svg = render_chart_svg_linked(&chart, &|path| {
            Some(format!("/notes/{}", path.trim_end_matches(".md")))
        });
        assert!(svg.contains("<a href=\"/notes/Tasks/a\"><rect"), "{svg}");
        assert!(svg.contains("done · 2026-09: 2\na</title>"), "{svg}");
        assert!(
            svg.contains("t1, t2, t3, t4, t5 (+2 more)</title>"),
            "{svg}"
        );
        assert_eq!(
            svg.matches("<a href").count(),
            1,
            "only one-note marks link"
        );
        assert!(!render_chart_svg(&chart).contains("<a href"));
    }

    #[test]
    fn palettes_named_colors_and_horizontal_bars_are_drawn() {
        let mut chart = sample(ChartKind::Bar, ChartLayout::Grouped);
        chart.palette = vec!["#111111".to_string(), "#222222".to_string()];
        chart
            .series_colors
            .insert("open".to_string(), "#abcdef".to_string());
        chart.horizontal = true;
        let svg = render_chart_svg(&chart);
        assert!(svg.contains("fill=\"#111111\""), "done takes the palette");
        assert!(
            svg.contains("fill=\"#abcdef\""),
            "open takes its own colour"
        );
        assert!(!svg.contains("#4e79a7"), "the default palette is unused");
        // Category labels sit left of the bars, right-aligned.
        assert!(svg.contains("<text x=\"134.0\""), "{svg}");
        assert!(svg.contains(">2026-09</text>"), "{svg}");
    }

    #[test]
    fn bars_draw_one_rect_per_value_and_percent_fills_the_axis() {
        let svg = render_chart_svg(&sample(ChartKind::Bar, ChartLayout::Grouped));
        assert_eq!(
            svg.matches("</rect>").count(),
            4,
            "one titled bar per value"
        );
        assert!(svg.contains(">open</text>"), "the legend names each series");
        let text = render_chart_text(&sample(ChartKind::Bar, ChartLayout::Percent));
        assert!(text.contains("50.0%"), "{text}");
        assert!(text.contains("100.0%"), "{text}");
    }

    #[test]
    fn text_chart_lists_categories_with_bars() {
        let text = render_chart_text(&sample(ChartKind::Bar, ChartLayout::Grouped));
        assert!(text.starts_with("Tasks by Month (count)\n"), "{text}");
        assert!(text.contains("2026-09 done │"), "{text}");
        assert!(text.contains("█"), "{text}");
        assert!(text.contains("│ –"), "a gap shows a dash: {text}");
        let pie = render_chart_text(&sample(ChartKind::Pie, ChartLayout::Grouped));
        assert!(pie.contains("(44.4%)"), "{pie}");
    }

    #[test]
    fn unicode_bars_scale_to_width() {
        assert_eq!(unicode_bar(10.0, 10.0, 4), "████");
        assert_eq!(unicode_bar(5.0, 10.0, 4), "██");
        assert_eq!(unicode_bar(1.0, 10.0, 4), "▍");
        assert_eq!(unicode_bar(1.0, 0.0, 4), "");
    }

    #[test]
    fn sparklines_scale_between_the_minimum_and_the_highest_value() {
        assert_eq!(
            sparkline(&[Some(0.0), Some(7.0), None, Some(3.5)], Some(0.0)),
            "▁█ ▅"
        );
        assert_eq!(sparkline(&[Some(4.0), Some(4.0)], None), "▁▁");
    }

    #[test]
    fn line_charts_draw_a_trend_before_their_values() {
        let text = render_chart_text(&sample(ChartKind::Line, ChartLayout::Grouped));
        let lines: Vec<&str> = text.lines().collect();
        // One sparkline per series, then a row per category and series.
        assert_eq!(lines[1], "  done ▅ █", "{text}");
        assert_eq!(lines[2], "  open █▅ ", "{text}");
        assert!(text.contains("2026-09"), "{text}");
    }

    #[test]
    fn scatter_points_are_plotted_on_a_grid() {
        let mut chart = sample(ChartKind::Scatter, ChartLayout::Grouped);
        chart.measures[0].series.truncate(1);
        chart.measures[0].series[0].points = vec![
            crate::bases_charts::BasesChartPoint {
                x: 1.0,
                y: 0.0,
                label: None,
                path: "a.md".into(),
            },
            crate::bases_charts::BasesChartPoint {
                x: 9.0,
                y: 10.0,
                label: Some("B".into()),
                path: "b.md".into(),
            },
        ];
        let text = render_chart_text(&chart);
        let lines: Vec<&str> = text.lines().collect();
        assert!(
            lines[1].starts_with("  10 │") && lines[1].ends_with('•'),
            "{text}"
        );
        assert!(lines[12].starts_with("   0 │•"), "{text}");
        assert!(text.contains("  B: Month = 9, Tasks = 10"), "{text}");
    }
}
