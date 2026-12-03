//! Drawing a [`BasesChart`]: a Unicode text chart for Markdown, the CLI,
//! and the TUI. The static SVG for HTML output is in
//! [`crate::bases_chart_svg`] and re-exported here.

use crate::bases_charts::{
    value_text_number, BasesChart, BasesChartMeasure, BasesChartSeries, ChartKind, ChartLayout,
};
use std::fmt::Write as _;

pub use crate::bases_chart_svg::{render_chart_svg, render_chart_svg_linked};

fn number(value: f64) -> String {
    value_text_number(value)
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
                .filter_map(|series| series.get(category).copied().flatten())
                .map(f64::abs)
                .sum();
            for series in &mut values {
                if let Some(value) = series.get_mut(category).and_then(Option::as_mut) {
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

/// A text chart: per category, one Unicode bar per series.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn render_chart_text(chart: &BasesChart) -> String {
    const BAR: usize = 30;
    if !chart.panels.is_empty() {
        let panels = chart
            .panels
            .iter()
            .map(render_chart_text)
            .collect::<Vec<_>>()
            .join("\n");
        return match &chart.title {
            Some(title) => format!("{title}\n{panels}"),
            None => panels,
        };
    }
    let mut out = String::new();
    if let Some(title) = &chart.title {
        let _ = writeln!(out, "{title}");
    }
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
        if chart.kind == ChartKind::Heatmap {
            write_heatmap(&mut out, measure);
            continue;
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

/// A heatmap as shaded cells: a row per series, a column per category,
/// then each non-empty cell's value.
fn write_heatmap(out: &mut String, measure: &BasesChartMeasure) {
    const SHADES: [char; 5] = ['·', '░', '▒', '▓', '█'];
    let max = measure
        .series
        .iter()
        .flat_map(|series| series.values.iter().flatten())
        .fold(0.0_f64, |max, value| max.max(value.abs()));
    let width = measure
        .series
        .iter()
        .map(|series| series.name.chars().count())
        .max()
        .unwrap_or(0)
        .min(20);
    for series in &measure.series {
        let cells: String = series
            .values
            .iter()
            .map(|value| match value {
                None => ' ',
                Some(value) => {
                    let share = if max > 0.0 { value.abs() / max } else { 0.0 };
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let level = (share * 4.0).round() as usize;
                    SHADES[level.min(4)]
                }
            })
            .collect();
        let name: String = series.name.chars().take(width).collect();
        let _ = writeln!(out, "  {name:<width$} │{cells}");
    }
    if let (Some(first), Some(last)) = (measure.categories.first(), measure.categories.last()) {
        let _ = writeln!(out, "  {:width$}  {first} … {last}", "");
    }
    // Each value when there are few; otherwise the largest.
    let cells: Vec<(&str, &str, f64)> = measure
        .series
        .iter()
        .flat_map(|series| {
            measure
                .categories
                .iter()
                .zip(&series.values)
                .filter_map(|(category, value)| {
                    value.map(|value| (series.name.as_str(), category.as_str(), value))
                })
        })
        .collect();
    if cells.len() <= HEATMAP_CELLS_LISTED {
        for (row, category, value) in cells {
            let _ = writeln!(out, "  {row} · {category}: {}", number(value));
        }
    } else if let Some((row, category, value)) = cells
        .into_iter()
        .max_by(|left, right| left.2.total_cmp(&right.2))
    {
        let _ = writeln!(out, "  largest: {row} · {category}: {}", number(value));
    }
}

/// A heatmap's text chart lists every cell up to this many.
const HEATMAP_CELLS_LISTED: usize = 24;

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
pub(crate) mod tests {
    use super::*;
    use crate::bases_charts::{BasesChartX, ChartAggregation, ChartAxis};

    pub(crate) fn sample(kind: ChartKind, layout: ChartLayout) -> BasesChart {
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
            dark_palette: Vec::new(),
            dark_series_colors: std::collections::BTreeMap::new(),
            style: crate::bases_charts::ChartStyle::default(),
            title: None,
            y_title: None,
            panels: Vec::new(),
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
                        kind: None,
                    },
                    BasesChartSeries {
                        name: "open".to_string(),
                        values: vec![Some(2.0), Some(1.0), None],
                        points: Vec::new(),
                        paths: Vec::new(),
                        kind: None,
                    },
                ],
            }],
        }
    }

    #[test]
    fn heatmaps_and_panels_draw_as_text() {
        let mut heatmap = sample(ChartKind::Heatmap, ChartLayout::Grouped);
        heatmap.title = Some("Calendar".to_string());
        let text = render_chart_text(&heatmap);
        assert!(text.starts_with("Calendar\n"), "{text}");
        assert!(text.contains("done │▒ █"), "{text}");
        assert!(text.contains("open │▒░ "), "{text}");
        assert!(text.contains("2026-09 … <b>"), "{text}");
        assert!(text.contains("open · 2026-10: 1"), "{text}");

        let mut first = sample(ChartKind::Bar, ChartLayout::Grouped);
        first.title = Some("Alpha".to_string());
        let mut second = first.clone();
        second.title = Some("Beta".to_string());
        let mut panels = first.clone();
        panels.measures.clear();
        panels.title = None;
        panels.panels = vec![first, second];
        let text = render_chart_text(&panels);
        assert!(text.starts_with("Alpha\n"), "{text}");
        assert!(text.contains("\nBeta\n"), "{text}");
    }

    #[test]
    fn percent_text_charts_give_shares() {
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
