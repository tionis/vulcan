//! Drawing a [`BasesChart`] as a static SVG for HTML output: no script and
//! no chart library, so pages stay static and portable.
//!
//! Colours follow the page: text and grid lines take the page's theme
//! colours where it defines them (Vulcan's site, Obsidian), and series take
//! their dark colours under a dark theme (`html[data-theme=dark]`,
//! `.theme-dark`). A mark that stands for one note links to it; a mark that
//! stands for several links to a list of them below the chart, shown by
//! CSS `:target`.

use crate::bases_charts::{
    value_text_number, BasesChart, BasesChartMeasure, BasesChartSeries, ChartCurve, ChartKind,
    ChartLayout, ChartLegend, GridLine, LineDash,
};
use std::cell::RefCell;
use std::fmt::Write as _;

const WIDTH: f64 = 640.0;
const HEIGHT: f64 = 320.0;
/// Room for value labels left of the plot.
const VALUE_LABELS: f64 = 56.0;
/// Room for category labels left of horizontal bars.
const BAR_LABELS: f64 = 140.0;
const LEGEND_ROW: f64 = 22.0;
const LEGEND_COLUMN: f64 = 128.0;
/// Notes named in a mark's tooltip before the rest are counted.
const NOTES_SHOWN: usize = 5;

/// Page colours with fallbacks for pages without a theme.
const TEXT: &str = "#333";
const MUTED: &str = "#666";
const GRID: &str = "#ddd";
const ERROR: &str = "#e93147";
const BASE_CSS: &str = concat!(
    ".bases-chart .vt{fill:var(--text-normal,var(--text,#333))}",
    ".bases-chart .vm{fill:var(--text-muted,var(--muted,#666))}",
    ".bases-chart .vg{stroke:var(--background-modifier-border,var(--border-strong,#ddd))}",
    ".bases-chart .vb{stroke:var(--background-primary,var(--bg,#fff))}",
    ".bases-chart .vp{fill:var(--background-primary,var(--bg,#fff))}",
    ".bases-chart-notes>section{display:none}",
    ".bases-chart-notes>section:target{display:block}",
);

/// A note path's URL, or `None` to leave it unlinked.
type NoteHref<'h> = dyn Fn(&str) -> Option<String> + 'h;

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
    render(chart, None)
}

/// [`render_chart_svg`] with notes linked: `href` gives a note path's URL,
/// or `None` to leave it unlinked. A mark that stands for one note links to
/// it; a mark that stands for several links to a list of them under the
/// chart. Every mark's tooltip names its notes either way.
#[must_use]
pub fn render_chart_svg_linked(chart: &BasesChart, href: &NoteHref<'_>) -> String {
    render(chart, Some(href))
}

fn render(chart: &BasesChart, href: Option<&NoteHref<'_>>) -> String {
    render_with_id(chart, href, &chart_id(chart))
}

fn render_with_id(chart: &BasesChart, href: Option<&NoteHref<'_>>, id: &str) -> String {
    if !chart.panels.is_empty() {
        let mut out = String::from("<div class=\"bases-chart-panels\">");
        if let Some(title) = &chart.title {
            let _ = write!(out, "<p class=\"bases-chart-title\">{}</p>", escape(title));
        }
        for (index, panel) in chart.panels.iter().enumerate() {
            out.push_str(&render_with_id(panel, href, &format!("{id}p{index}")));
        }
        out.push_str("</div>");
        return out;
    }
    let range = SharedRange::new(chart);
    let mut out = String::new();
    if chart.kind == ChartKind::Radar {
        let canvas = Canvas::new(chart, None, href, format!("{id}-0"), &range);
        out.push_str(&canvas.figure(&radar_svg(&canvas)));
        return out;
    }
    for (index, measure) in chart.measures.iter().enumerate() {
        let canvas = Canvas::new(chart, Some(measure), href, format!("{id}-{index}"), &range);
        let body = match chart.kind {
            ChartKind::Bar => bar_svg(&canvas, measure),
            ChartKind::Line | ChartKind::Area => line_svg(&canvas, measure),
            ChartKind::Pie => pie_svg(&canvas, measure),
            ChartKind::Scatter => scatter_svg(&canvas, measure),
            ChartKind::Heatmap => heatmap_svg(&canvas, measure),
            ChartKind::Radar => String::new(),
        };
        out.push_str(&canvas.figure(&body));
    }
    out
}

/// A stable id for a chart's elements, from its content.
fn chart_id(chart: &BasesChart) -> String {
    let json = serde_json::to_string(chart).unwrap_or_default();
    let hash = blake3::hash(json.as_bytes()).to_hex();
    format!("vc{}", &hash[..10])
}

// ── Drawing context ──────────────────────────────────────────────────────────

/// One figure being drawn: its chart and measure, plot frame, colours, and
/// the note lists its marks link to.
struct Canvas<'a> {
    chart: &'a BasesChart,
    measure: Option<&'a BasesChartMeasure>,
    href: Option<&'a NoteHref<'a>>,
    id: String,
    frame: Frame,
    range: &'a SharedRange,
    /// Series colours that change under a dark theme: (light, dark).
    dark: RefCell<Vec<(String, String)>>,
    /// The note lists marks link to: (anchor, label, paths).
    lists: RefCell<Vec<(String, String, Vec<String>)>>,
    gradients: RefCell<Vec<String>>,
}

/// The plot area inside the SVG.
#[derive(Debug, Clone, Copy)]
struct Frame {
    left: f64,
    right: f64,
    top: f64,
    bottom: f64,
}

impl Frame {
    fn width(&self) -> f64 {
        WIDTH - self.left - self.right
    }
    fn height(&self) -> f64 {
        HEIGHT - self.top - self.bottom
    }
    fn x_end(&self) -> f64 {
        WIDTH - self.right
    }
    fn y_end(&self) -> f64 {
        HEIGHT - self.bottom
    }
}

impl<'a> Canvas<'a> {
    fn new(
        chart: &'a BasesChart,
        measure: Option<&'a BasesChartMeasure>,
        href: Option<&'a NoteHref<'a>>,
        id: String,
        range: &'a SharedRange,
    ) -> Self {
        let mut canvas = Self {
            chart,
            measure,
            href,
            id,
            frame: Frame {
                left: VALUE_LABELS,
                right: 16.0,
                top: 16.0,
                bottom: 40.0,
            },
            range,
            dark: RefCell::default(),
            lists: RefCell::default(),
            gradients: RefCell::default(),
        };
        canvas.frame = canvas.layout();
        canvas
    }

    /// The plot frame: room for labels and the legend.
    fn layout(&self) -> Frame {
        let style = &self.chart.style;
        let mut frame = self.frame;
        let categories = self.measure.map_or(&[][..], |m| m.categories.as_slice());
        let axes = !matches!(self.chart.kind, ChartKind::Pie | ChartKind::Radar);
        if axes {
            if self.chart.horizontal {
                frame.left = if style.hide_x_labels {
                    16.0
                } else {
                    BAR_LABELS
                };
                frame.bottom = if style.hide_y_labels { 16.0 } else { 32.0 };
            } else {
                frame.left = if style.hide_y_labels {
                    16.0
                } else {
                    VALUE_LABELS
                };
                frame.bottom = if style.hide_x_labels || self.chart.kind == ChartKind::Scatter {
                    if style.hide_x_labels {
                        16.0
                    } else {
                        32.0
                    }
                } else {
                    let rotation = x_label_rotation(self.chart, categories, frame.width());
                    let longest = categories
                        .iter()
                        .map(|label| label.chars().count().min(18))
                        .max()
                        .unwrap_or(0);
                    #[allow(clippy::cast_precision_loss)]
                    let reach = 6.0 * longest as f64 * rotation.to_radians().sin().abs();
                    (24.0 + reach).min(84.0)
                };
            }
        }
        if self.chart.kind == ChartKind::Heatmap {
            let longest = self
                .series_names()
                .iter()
                .map(|name| name.chars().count().min(22))
                .max()
                .unwrap_or(0);
            #[allow(clippy::cast_precision_loss)]
            let labels = 6.5 * longest as f64 + 12.0;
            frame.left = if style.hide_y_labels {
                16.0
            } else {
                labels.clamp(24.0, BAR_LABELS)
            };
        }
        match self.legend() {
            Some(ChartLegend::Top) => frame.top += LEGEND_ROW,
            Some(ChartLegend::Left) => frame.left += LEGEND_COLUMN,
            Some(ChartLegend::Right) => frame.right += LEGEND_COLUMN,
            Some(_) => frame.bottom += LEGEND_ROW,
            None => {}
        }
        frame
    }

    /// Where the legend goes, if the figure has one.
    fn legend(&self) -> Option<ChartLegend> {
        if matches!(self.chart.kind, ChartKind::Pie | ChartKind::Heatmap) {
            // A pie lists its slices beside it instead.
            return None;
        }
        let names = self.series_names();
        match self.chart.style.legend {
            ChartLegend::Hidden => None,
            ChartLegend::Auto if names.len() < 2 => None,
            ChartLegend::Auto => Some(ChartLegend::Bottom),
            _ if names.is_empty() => None,
            other => Some(other),
        }
    }

    fn series_names(&self) -> Vec<String> {
        match self.measure {
            Some(measure) => measure.series.iter().map(|s| s.name.clone()).collect(),
            None => radar_polygon_names(self.chart),
        }
    }

    /// The colour of a series or slice, registering its dark colour.
    /// Returns the attribute value and a class for the dark rule.
    fn color(&self, index: usize, name: &str) -> (String, String) {
        let light = self.chart.series_color(index, name).to_string();
        let class = match self.chart.dark_series_color(index, name) {
            Some(dark) => {
                let mut colors = self.dark.borrow_mut();
                let position = colors
                    .iter()
                    .position(|(l, d)| *l == light && d == dark)
                    .unwrap_or_else(|| {
                        colors.push((light.clone(), dark.to_string()));
                        colors.len() - 1
                    });
                format!(" class=\"c{position}\"")
            }
            None => String::new(),
        };
        (light, class)
    }

    /// `fill="..."` with its dark class.
    fn fill(&self, index: usize, name: &str) -> String {
        let (color, class) = self.color(index, name);
        format!("fill=\"{color}\"{class}")
    }

    /// A mark with its tooltip, which names the notes behind it. With note
    /// links on, a one-note mark links to the note and a several-note mark
    /// to its list under the chart.
    fn mark(&self, element: &str, attributes: &str, label: &str, paths: &[String]) -> String {
        let mut title = label.to_string();
        if !paths.is_empty() {
            let names: Vec<&str> = paths
                .iter()
                .take(NOTES_SHOWN)
                .map(|p| note_name(p))
                .collect();
            title.push('\n');
            title.push_str(&names.join(", "));
            if paths.len() > NOTES_SHOWN {
                let _ = write!(title, " (+{} more)", paths.len() - NOTES_SHOWN);
            }
        }
        let mark = format!(
            "<{element} {attributes}><title>{}</title></{element}>",
            escape(&title)
        );
        let Some(href) = self.href else {
            return mark;
        };
        match paths {
            [] => mark,
            [only] => href(only).map_or(mark.clone(), |url| {
                format!("<a href=\"{}\">{mark}</a>", escape(&url))
            }),
            _ => {
                let mut lists = self.lists.borrow_mut();
                let anchor = format!("{}-n{}", self.id, lists.len());
                lists.push((anchor.clone(), label.to_string(), paths.to_vec()));
                format!("<a href=\"#{anchor}\">{mark}</a>")
            }
        }
    }

    /// A gradient fading `color` to transparent downwards; its id.
    fn gradient(&self, color: &str, class: &str, opacity: f64) -> String {
        let mut gradients = self.gradients.borrow_mut();
        let id = format!("{}-g{}", self.id, gradients.len());
        gradients.push(format!(
            "<linearGradient id=\"{id}\" x1=\"0\" y1=\"0\" x2=\"0\" y2=\"1\"><stop offset=\"0%\" stop-color=\"{color}\"{class} stop-opacity=\"{opacity}\"/><stop offset=\"100%\" stop-color=\"{color}\"{class} stop-opacity=\"0\"/></linearGradient>"
        ));
        id
    }

    fn caption(&self) -> String {
        let caption = self.measure_caption();
        match &self.chart.title {
            Some(title) if caption.is_empty() => title.clone(),
            Some(title) => format!("{title}: {caption}"),
            None => caption,
        }
    }

    fn measure_caption(&self) -> String {
        match self.measure {
            None => self
                .chart
                .measures
                .iter()
                .map(|measure| measure.display_name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            Some(measure) if self.chart.x.display_name.is_empty() => measure.display_name.clone(),
            Some(measure) => format!("{} by {}", measure.display_name, self.chart.x.display_name),
        }
    }

    fn figure(&self, body: &str) -> String {
        let caption = self.caption();
        let legend = self.legend_svg();
        let style = self.style_rules();
        let defs = self.gradients.borrow().concat();
        let defs = if defs.is_empty() {
            String::new()
        } else {
            format!("<defs>{defs}</defs>")
        };
        let mut out = format!(
            "<figure class=\"bases-chart bases-chart-{kind}\" id=\"{id}\"><svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {WIDTH} {HEIGHT}\" role=\"img\" aria-label=\"{label}\" font-family=\"sans-serif\" font-size=\"11\"><style>{style}</style>{defs}{body}{legend}</svg><figcaption>{label}</figcaption>",
            kind = format!("{:?}", self.chart.kind).to_ascii_lowercase(),
            id = self.id,
            label = escape(&caption),
        );
        let lists = self.lists.borrow();
        if !lists.is_empty() {
            out.push_str("<div class=\"bases-chart-notes\">");
            for (anchor, label, paths) in lists.iter() {
                let _ = write!(out, "<section id=\"{anchor}\"><p>{}</p><ul>", escape(label));
                for path in paths {
                    let name = escape(note_name(path));
                    match self.href.and_then(|href| href(path)) {
                        Some(url) => {
                            let _ = write!(out, "<li><a href=\"{}\">{name}</a></li>", escape(&url));
                        }
                        None => {
                            let _ = write!(out, "<li>{name}</li>");
                        }
                    }
                }
                out.push_str("</ul></section>");
            }
            out.push_str("</div>");
        }
        out.push_str("</figure>");
        out
    }

    /// The figure's CSS: page-following text and grid colours, and each
    /// series' dark colour under a dark theme.
    fn style_rules(&self) -> String {
        let mut css = BASE_CSS.to_string();
        for (index, (_, dark)) in self.dark.borrow().iter().enumerate() {
            for theme in ["html[data-theme=dark]", ".theme-dark"] {
                let scope = format!("{theme} #{} .c{index}", self.id);
                let _ = write!(
                    css,
                    "{scope}[fill]:not([fill=none]){{fill:{dark}}}{scope}[stroke]{{stroke:{dark}}}{scope}[stop-color]{{stop-color:{dark}}}"
                );
            }
        }
        css
    }

    fn legend_svg(&self) -> String {
        let Some(position) = self.legend() else {
            return String::new();
        };
        let names = self.series_names();
        let mut out = String::new();
        let vertical = matches!(position, ChartLegend::Left | ChartLegend::Right);
        let (mut x, mut y) = match position {
            ChartLegend::Top => (self.frame.left, 6.0),
            ChartLegend::Left => (8.0, self.frame.top),
            ChartLegend::Right => (WIDTH - LEGEND_COLUMN + 8.0, self.frame.top),
            _ => (self.frame.left, HEIGHT - LEGEND_ROW + 4.0),
        };
        for (index, name) in names.iter().enumerate() {
            let limit = if vertical { 17 } else { 24 };
            let text: String = name.chars().take(limit).collect();
            #[allow(clippy::cast_precision_loss)]
            let width = 22.0 + 6.5 * text.chars().count() as f64;
            if vertical {
                if y + 14.0 > HEIGHT {
                    break;
                }
            } else if x + width > WIDTH {
                break;
            }
            let _ = write!(
                out,
                "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"10\" height=\"10\" {}/><text x=\"{:.1}\" y=\"{:.1}\" fill=\"{TEXT}\" class=\"vt\">{}</text>",
                self.fill(index, name),
                x + 14.0,
                y + 9.0,
                escape(&text)
            );
            if vertical {
                y += 18.0;
            } else {
                x += width;
            }
        }
        out
    }

    /// The value axis for this figure's values (raw extent), with the
    /// view's overrides, synced ranges, and rounded ticks.
    fn value_axis(&self, low: f64, high: f64) -> ValueAxis {
        let (mut low, mut high) = if self.chart.style.sync_y {
            (low.min(self.range.low), high.max(self.range.high))
        } else {
            (low, high)
        };
        low = low.min(0.0);
        high = high.max(0.0);
        if self.chart.layout == ChartLayout::Percent && self.chart.kind == ChartKind::Bar {
            (low, high) = (0.0, 100.0);
        }
        let step = nice_step((high - low).max(f64::MIN_POSITIVE) / 4.0);
        let mut low = self.chart.y_min.unwrap_or((low / step).floor() * step);
        let mut high = self.chart.y_max.unwrap_or((high / step).ceil() * step);
        if high <= low {
            high = low + step.max(1.0);
        }
        if !low.is_finite() || !high.is_finite() {
            (low, high) = (0.0, 1.0);
        }
        let step = if self.chart.y_min.is_some() || self.chart.y_max.is_some() {
            nice_step((high - low) / 4.0)
        } else {
            step
        };
        ValueAxis {
            low,
            high,
            step,
            horizontal: self.chart.horizontal,
            frame: self.frame,
        }
    }

    /// Value grid lines, value labels, and reference lines.
    fn draw_value_axis(&self, out: &mut String, axis: &ValueAxis) {
        let style = &self.chart.style;
        let grid = style.value_grid.unwrap_or(GridLine {
            width: 1.0,
            dash: LineDash::Solid,
        });
        for value in axis.ticks() {
            let p = axis.position(value);
            if grid.width > 0.0 {
                let (x1, x2, y1, y2) = if axis.horizontal {
                    (p, p, self.frame.top, self.frame.y_end())
                } else {
                    (self.frame.left, self.frame.x_end(), p, p)
                };
                let _ = write!(
                    out,
                    "<line x1=\"{x1:.1}\" x2=\"{x2:.1}\" y1=\"{y1:.1}\" y2=\"{y2:.1}\" stroke=\"{GRID}\" class=\"vg\" stroke-width=\"{}\"{}/>",
                    grid.width,
                    dash_attribute(grid.dash)
                );
            }
            if !style.hide_y_labels {
                let text = escape(&self.axis_number(value));
                let _ = if axis.horizontal {
                    write!(
                        out,
                        "<text x=\"{p:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"{MUTED}\" class=\"vm\">{text}</text>",
                        self.frame.y_end() + 14.0,
                    )
                } else {
                    write!(
                        out,
                        "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\" fill=\"{MUTED}\" class=\"vm\">{text}</text>",
                        self.frame.left - 6.0,
                        p + 4.0,
                    )
                };
            }
        }
    }

    fn draw_reference_lines(&self, out: &mut String, axis: &ValueAxis) {
        for line in &self.chart.style.reference_lines {
            if line.value < axis.low || line.value > axis.high {
                continue;
            }
            let p = axis.position(line.value);
            let color = line.color.as_deref().unwrap_or(ERROR);
            let (x1, x2, y1, y2) = if axis.horizontal {
                (p, p, self.frame.top, self.frame.y_end())
            } else {
                (self.frame.left, self.frame.x_end(), p, p)
            };
            let _ = write!(
                out,
                "<line x1=\"{x1:.1}\" x2=\"{x2:.1}\" y1=\"{y1:.1}\" y2=\"{y2:.1}\" stroke=\"{color}\" stroke-width=\"{}\"{}><title>{}</title></line>",
                line.width,
                dash_attribute(line.dash),
                escape(&line.name.as_ref().map_or_else(
                    || number(line.value),
                    |name| format!("{name}: {}", number(line.value))
                ))
            );
            if let Some(name) = &line.name {
                let (x, y) = if axis.horizontal {
                    (p + 4.0, self.frame.top + 10.0)
                } else {
                    (self.frame.left + 4.0, p - 4.0)
                };
                let _ = write!(
                    out,
                    "<text x=\"{x:.1}\" y=\"{y:.1}\" fill=\"{color}\">{}</text>",
                    escape(name)
                );
            }
        }
    }

    fn axis_number(&self, value: f64) -> String {
        if self.chart.kind == ChartKind::Bar
            && (self.chart.layout == ChartLayout::Percent || self.chart.show_percentages)
        {
            format!("{}%", number(value))
        } else {
            compact_number(value)
        }
    }

    /// A value written on a mark.
    fn value_label(&self, value: f64) -> String {
        if self.chart.layout == ChartLayout::Percent && self.chart.kind == ChartKind::Bar
            || self.chart.show_percentages
        {
            format!("{value:.1}%")
        } else {
            compact_number(value)
        }
    }

    /// Category labels along the plot, and category grid lines.
    fn draw_categories(&self, out: &mut String, categories: &[String], slot: f64) {
        let style = &self.chart.style;
        if let Some(grid) = style.category_grid.filter(|grid| grid.width > 0.0) {
            for index in 0..categories.len() {
                #[allow(clippy::cast_precision_loss)]
                let p = slot * (index as f64 + 0.5);
                let (x1, x2, y1, y2) = if self.chart.horizontal {
                    let y = self.frame.top + p;
                    (self.frame.left, self.frame.x_end(), y, y)
                } else {
                    let x = self.frame.left + p;
                    (x, x, self.frame.top, self.frame.y_end())
                };
                let _ = write!(
                    out,
                    "<line x1=\"{x1:.1}\" x2=\"{x2:.1}\" y1=\"{y1:.1}\" y2=\"{y2:.1}\" stroke=\"{GRID}\" class=\"vg\" stroke-width=\"{}\"{}/>",
                    grid.width,
                    dash_attribute(grid.dash)
                );
            }
        }
        if style.hide_x_labels {
            return;
        }
        if self.chart.horizontal {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let step = ((14.0 / slot).ceil() as usize).max(1);
            for (index, label) in categories.iter().enumerate().step_by(step) {
                #[allow(clippy::cast_precision_loss)]
                let y = self.frame.top + slot * (index as f64 + 0.5) + 4.0;
                let text: String = label.chars().take(22).collect();
                let _ = write!(
                    out,
                    "<text x=\"{:.1}\" y=\"{y:.1}\" text-anchor=\"end\" fill=\"{TEXT}\" class=\"vt\">{}</text>",
                    self.frame.left - 6.0,
                    escape(&text)
                );
            }
            return;
        }
        let rotation = x_label_rotation(self.chart, categories, self.frame.width());
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let step = if rotation == 0.0 {
            let longest = categories.iter().map(|l| l.chars().count().min(18)).max();
            #[allow(clippy::cast_precision_loss)]
            let width = 6.5 * longest.unwrap_or(1) as f64 + 6.0;
            ((width / slot).ceil() as usize).max(1)
        } else {
            ((13.0 / slot).ceil() as usize).max(1)
        };
        for (index, label) in categories.iter().enumerate().step_by(step) {
            #[allow(clippy::cast_precision_loss)]
            let x = self.frame.left + slot * (index as f64 + 0.5);
            let y = self.frame.y_end() + 14.0;
            let text: String = label.chars().take(18).collect();
            let (anchor, transform) = if rotation == 0.0 {
                ("middle", String::new())
            } else {
                (
                    if rotation < 0.0 { "end" } else { "start" },
                    format!(" transform=\"rotate({rotation} {x:.1} {y:.1})\""),
                )
            };
            let _ = write!(
                out,
                "<text x=\"{x:.1}\" y=\"{y:.1}\" text-anchor=\"{anchor}\"{transform} fill=\"{TEXT}\" class=\"vt\">{}</text>",
                escape(&text)
            );
        }
    }
}

fn note_name(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".md").unwrap_or(name)
}

fn dash_attribute(dash: LineDash) -> &'static str {
    match dash {
        LineDash::Solid => "",
        LineDash::Dashed => " stroke-dasharray=\"4,4\"",
        LineDash::Dotted => " stroke-dasharray=\"2,2\"",
    }
}

/// How far X labels turn: the view's setting, else -35 when they would
/// not fit level.
fn x_label_rotation(chart: &BasesChart, categories: &[String], width: f64) -> f64 {
    if let Some(rotation) = chart.style.rotate_x_labels {
        return rotation;
    }
    #[allow(clippy::cast_precision_loss)]
    let slot = width / categories.len().max(1) as f64;
    let longest = categories
        .iter()
        .map(|label| label.chars().count().min(18))
        .max()
        .unwrap_or(0);
    #[allow(clippy::cast_precision_loss)]
    let fits = 6.5 * longest as f64 + 6.0 <= slot;
    if fits {
        0.0
    } else {
        -35.0
    }
}

/// A tick step of 1, 2, 2.5, or 5 times a power of ten near `raw`.
fn nice_step(raw: f64) -> f64 {
    if !raw.is_finite() || raw <= 0.0 {
        return 1.0;
    }
    let magnitude = 10_f64.powf(raw.log10().floor());
    let fraction = raw / magnitude;
    let nice = if fraction <= 1.0 {
        1.0
    } else if fraction <= 2.0 {
        2.0
    } else if fraction <= 2.5 {
        2.5
    } else if fraction <= 5.0 {
        5.0
    } else {
        10.0
    };
    nice * magnitude
}

/// Numbers in short form: 1.2K, 3.4M.
fn compact_number(value: f64) -> String {
    let magnitude = value.abs();
    let (scaled, suffix) = if magnitude >= 1e9 {
        (value / 1e9, "B")
    } else if magnitude >= 1e6 {
        (value / 1e6, "M")
    } else if magnitude >= 1e4 {
        (value / 1e3, "K")
    } else {
        return number((value * 100.0).round() / 100.0);
    };
    format!("{}{suffix}", number((scaled * 10.0).round() / 10.0))
}

/// A value axis: where values fall and its ticks.
#[derive(Debug, Clone, Copy)]
struct ValueAxis {
    low: f64,
    high: f64,
    step: f64,
    horizontal: bool,
    frame: Frame,
}

impl ValueAxis {
    fn position(&self, value: f64) -> f64 {
        let fraction = (value.clamp(self.low, self.high) - self.low) / (self.high - self.low);
        if self.horizontal {
            self.frame.left + fraction * self.frame.width()
        } else {
            self.frame.y_end() - fraction * self.frame.height()
        }
    }

    fn ticks(&self) -> Vec<f64> {
        let mut ticks = Vec::new();
        let mut value = (self.low / self.step).ceil() * self.step;
        while value <= self.high + self.step * 1e-9 && ticks.len() < 50 {
            // Avoid -0 and float dust in labels.
            ticks.push(if value.abs() < self.step * 1e-9 {
                0.0
            } else {
                (value / self.step).round() * self.step
            });
            value += self.step;
        }
        ticks
    }
}

/// The value range across every measure, for synced axes.
struct SharedRange {
    low: f64,
    high: f64,
}

impl SharedRange {
    fn new(chart: &BasesChart) -> Self {
        let (mut low, mut high) = (0.0_f64, 0.0_f64);
        for measure in &chart.measures {
            let (l, h) = measure_extent(chart, measure);
            low = low.min(l);
            high = high.max(h);
        }
        Self { low, high }
    }
}

/// A measure's raw value extent as its chart draws it: stacked totals,
/// percentages, line overlays, or points.
fn measure_extent(chart: &BasesChart, measure: &BasesChartMeasure) -> (f64, f64) {
    let (mut low, mut high) = (0.0_f64, 0.0_f64);
    let mut take = |value: f64| {
        if value.is_finite() {
            low = low.min(value);
            high = high.max(value);
        }
    };
    if chart.kind == ChartKind::Scatter {
        for series in &measure.series {
            series.points.iter().for_each(|point| take(point.y));
            series
                .values
                .iter()
                .flatten()
                .for_each(|value| take(*value));
        }
        return (low, high);
    }
    let stack = stacks(chart);
    for category in 0..measure.categories.len() {
        let (mut up, mut down) = (0.0, 0.0);
        for series in &measure.series {
            let Some(value) = series.values.get(category).copied().flatten() else {
                continue;
            };
            if series.kind.is_some() || !stack {
                take(value);
            } else if value >= 0.0 {
                up += value;
            } else {
                down += value;
            }
        }
        if stack {
            take(up);
            take(down);
        }
    }
    (low, high)
}

/// Whether a chart's series stack.
fn stacks(chart: &BasesChart) -> bool {
    matches!(chart.layout, ChartLayout::Stacked | ChartLayout::Percent)
}

/// The series a bar chart draws as bars (not line overlays), with their
/// indices.
fn bar_series(measure: &BasesChartMeasure) -> Vec<(usize, &BasesChartSeries)> {
    measure
        .series
        .iter()
        .enumerate()
        .filter(|(_, series)| series.kind.is_none_or(|kind| kind == ChartKind::Bar))
        .collect()
}

/// Each bar series' values, as percentages of the category total when the
/// layout asks.
fn bar_values(chart: &BasesChart, measure: &BasesChartMeasure) -> Vec<Vec<Option<f64>>> {
    let bars = bar_series(measure);
    let mut values: Vec<Vec<Option<f64>>> = bars.iter().map(|(_, s)| s.values.clone()).collect();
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

fn paths_at(series: &BasesChartSeries, category: usize) -> &[String] {
    series.paths.get(category).map_or(&[][..], Vec::as_slice)
}

// ── Bars ─────────────────────────────────────────────────────────────────────

#[allow(clippy::too_many_lines, clippy::needless_range_loop)] // one drawing pass
fn bar_svg(canvas: &Canvas<'_>, measure: &BasesChartMeasure) -> String {
    let chart = canvas.chart;
    let frame = canvas.frame;
    let (low, high) = if chart.layout == ChartLayout::Percent {
        let overlay = measure
            .series
            .iter()
            .filter(|s| s.kind.is_some())
            .flat_map(|s| s.values.iter().flatten().copied())
            .fold(100.0_f64, f64::max);
        (0.0, overlay)
    } else {
        measure_extent(chart, measure)
    };
    let axis = canvas.value_axis(low, high);
    let mut out = String::new();
    canvas.draw_value_axis(&mut out, &axis);
    let categories = measure.categories.len();
    #[allow(clippy::cast_precision_loss)]
    let slot = if chart.horizontal {
        frame.height()
    } else {
        frame.width()
    } / categories.max(1) as f64;
    canvas.draw_categories(&mut out, &measure.categories, slot);
    let origin = if chart.horizontal {
        frame.top
    } else {
        frame.left
    };
    let values = bar_values(chart, measure);
    let bars = bar_series(measure);
    let share = chart.style.bar_width.unwrap_or(0.8).clamp(0.05, 1.0);
    #[allow(clippy::cast_precision_loss)]
    let bar_count = bars.len().max(1) as f64;
    let mut labels = String::new();
    for category in 0..categories {
        #[allow(clippy::cast_precision_loss)]
        let center = origin + slot * (category as f64 + 0.5);
        let (mut up, mut down) = (0.0_f64, 0.0_f64);
        for (position, ((index, series), series_values)) in bars.iter().zip(&values).enumerate() {
            let Some(value) = series_values.get(category).copied().flatten() else {
                continue;
            };
            let (offset, thickness, from, to) = if stacks(chart) {
                let base = if value >= 0.0 { up } else { down };
                let top = base + value;
                if value >= 0.0 {
                    up = top;
                } else {
                    down = top;
                }
                let thickness = slot * share;
                (center - thickness / 2.0, thickness, base, top)
            } else {
                let thickness = slot * share / bar_count;
                #[allow(clippy::cast_precision_loss)]
                let offset = center - slot * share / 2.0 + thickness * position as f64;
                (offset, thickness, 0.0_f64.clamp(axis.low, axis.high), value)
            };
            let (p1, p2) = (axis.position(from), axis.position(to));
            let gap = if thickness > 3.0 { 1.0 } else { 0.0 };
            let (x, y, width, height) = if chart.horizontal {
                (
                    p1.min(p2),
                    offset,
                    (p1 - p2).abs().max(0.5),
                    (thickness - gap).max(0.5),
                )
            } else {
                (
                    offset,
                    p1.min(p2),
                    (thickness - gap).max(0.5),
                    (p1 - p2).abs().max(0.5),
                )
            };
            out.push_str(&canvas.mark(
                "rect",
                &format!(
                    "x=\"{x:.1}\" y=\"{y:.1}\" width=\"{width:.1}\" height=\"{height:.1}\" {}",
                    canvas.fill(*index, &series.name)
                ),
                &format!(
                    "{} · {}: {}",
                    series.name,
                    measure.categories[category],
                    canvas.value_label(value)
                ),
                paths_at(series, category),
            ));
            if chart.style.value_labels {
                bar_value_label(
                    &mut labels,
                    canvas,
                    value,
                    (x, y, width, height),
                    value < 0.0,
                );
            }
        }
    }
    // Line series over the bars.
    for (index, series) in measure.series.iter().enumerate() {
        if let Some(kind @ (ChartKind::Line | ChartKind::Area)) = series.kind {
            let layer: Vec<Option<(f64, f64)>> = series
                .values
                .iter()
                .map(|value| value.map(|value| (0.0, value)))
                .collect();
            #[allow(clippy::cast_precision_loss)]
            let x_at = |category: usize| origin + slot * (category as f64 + 0.5);
            draw_line_layer(
                &mut out,
                canvas,
                &axis,
                measure,
                index,
                &layer,
                &x_at,
                kind == ChartKind::Area,
            );
        }
    }
    out.push_str(&labels);
    canvas.draw_reference_lines(&mut out, &axis);
    out
}

/// A value on a bar: past its end, or inside it when stacked.
fn bar_value_label(
    out: &mut String,
    canvas: &Canvas<'_>,
    value: f64,
    (x, y, width, height): (f64, f64, f64, f64),
    negative: bool,
) {
    let text = escape(&canvas.value_label(value));
    let stacked = stacks(canvas.chart);
    if stacked
        && (if canvas.chart.horizontal {
            width
        } else {
            height
        }) < 12.0
    {
        return;
    }
    let _ = if canvas.chart.horizontal {
        let (lx, anchor) = if stacked {
            (x + width / 2.0, "middle")
        } else if negative {
            (x - 4.0, "end")
        } else {
            (x + width + 4.0, "start")
        };
        write!(
            out,
            "<text x=\"{lx:.1}\" y=\"{:.1}\" text-anchor=\"{anchor}\" fill=\"{MUTED}\" class=\"vm\" font-size=\"10\">{text}</text>",
            y + height / 2.0 + 3.5
        )
    } else {
        let ly = if stacked {
            y + height / 2.0 + 3.5
        } else if negative {
            y + height + 11.0
        } else {
            y - 4.0
        };
        write!(
            out,
            "<text x=\"{:.1}\" y=\"{ly:.1}\" text-anchor=\"middle\" fill=\"{}\" class=\"{}\" font-size=\"10\">{text}</text>",
            x + width / 2.0,
            if stacked { "#fff" } else { MUTED },
            if stacked { "" } else { "vm" },
        )
    };
}

// ── Lines and areas ──────────────────────────────────────────────────────────

fn line_svg(canvas: &Canvas<'_>, measure: &BasesChartMeasure) -> String {
    let chart = canvas.chart;
    let area = chart.kind == ChartKind::Area;
    let stacked = area && stacks(chart);
    let categories = measure.categories.len();
    let mut cumulative = vec![0.0_f64; categories];
    let mut layers = Vec::new();
    for series in &measure.series {
        let layer: Vec<Option<(f64, f64)>> = series
            .values
            .iter()
            .enumerate()
            .map(|(category, value)| {
                value.map(|value| {
                    if stacked {
                        let base = cumulative[category];
                        cumulative[category] += value;
                        (base, base + value)
                    } else {
                        (0.0, value)
                    }
                })
            })
            .collect();
        layers.push(layer);
    }
    let (low, high) = measure_extent(chart, measure);
    let axis = canvas.value_axis(low, high);
    let mut out = String::new();
    canvas.draw_value_axis(&mut out, &axis);
    #[allow(clippy::cast_precision_loss)]
    let slot = canvas.frame.width() / categories.max(1) as f64;
    canvas.draw_categories(&mut out, &measure.categories, slot);
    let left = canvas.frame.left;
    #[allow(clippy::cast_precision_loss)]
    let x_at = |category: usize| left + slot * (category as f64 + 0.5);
    // Later series are drawn first so the first stays on top.
    for (index, layer) in layers.iter().enumerate().rev() {
        draw_line_layer(&mut out, canvas, &axis, measure, index, layer, &x_at, area);
    }
    canvas.draw_reference_lines(&mut out, &axis);
    out
}

/// One series as a line (or area): runs between gaps, its curve, its
/// points and value labels.
#[allow(clippy::too_many_arguments)]
fn draw_line_layer(
    out: &mut String,
    canvas: &Canvas<'_>,
    axis: &ValueAxis,
    measure: &BasesChartMeasure,
    index: usize,
    layer: &[Option<(f64, f64)>],
    x_at: &dyn Fn(usize) -> f64,
    area: bool,
) {
    let style = &canvas.chart.style;
    let series = &measure.series[index];
    let width = style.line_width.unwrap_or(2.0);
    // A gap (and, when asked, a zero) breaks the line into runs.
    let mut runs: Vec<Vec<(usize, f64, f64)>> = vec![Vec::new()];
    for (category, point) in layer.iter().enumerate() {
        match point {
            Some((base, top)) if !(style.zero_breaks_line && (top - base) == 0.0) => {
                if let Some(run) = runs.last_mut() {
                    run.push((category, *base, *top));
                }
            }
            _ => runs.push(Vec::new()),
        }
    }
    let (color, class) = canvas.color(index, &series.name);
    for run in runs.iter().filter(|run| !run.is_empty()) {
        let top: Vec<(f64, f64)> = run
            .iter()
            .map(|(category, _, top)| (x_at(*category), axis.position(*top)))
            .collect();
        let line = curve_path(&top, style.curve);
        if area {
            let bottom: Vec<(f64, f64)> = run
                .iter()
                .rev()
                .map(|(category, base, _)| (x_at(*category), axis.position(*base)))
                .collect();
            let fill = if style.area_gradient {
                let id = canvas.gradient(&color, &class, style.area_opacity.unwrap_or(0.25));
                format!("fill=\"url(#{id})\"")
            } else {
                format!(
                    "fill=\"{color}\"{class} fill-opacity=\"{}\"",
                    style.area_opacity.unwrap_or(0.55)
                )
            };
            let _ = write!(
                out,
                "<path d=\"{line} {}Z\" {fill} stroke=\"none\"/>",
                curve_path(&bottom, style.curve).replacen('M', "L", 1)
            );
        }
        if run.len() > 1 {
            let _ = write!(
                out,
                "<path d=\"{line}\" fill=\"none\" stroke=\"{color}\"{class} stroke-width=\"{width}\" stroke-linejoin=\"round\"/>"
            );
        }
        let points = !style.hide_points && (!area || run.len() <= 32);
        for ((category, base, top), (x, y)) in run.iter().zip(&top) {
            let label = format!(
                "{} · {}: {}",
                series.name,
                measure.categories[*category],
                number(top - base)
            );
            let paths = paths_at(series, *category);
            if points {
                out.push_str(&canvas.mark(
                    "circle",
                    &format!(
                        "cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"{:.1}\" fill=\"{color}\"{class}",
                        1.0 + width
                    ),
                    &label,
                    paths,
                ));
            } else {
                // An invisible target keeps the tooltip and link.
                out.push_str(&canvas.mark(
                    "circle",
                    &format!("cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"6\" fill=\"transparent\""),
                    &label,
                    paths,
                ));
            }
            if style.value_labels {
                let _ = write!(
                    out,
                    "<text x=\"{x:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"{MUTED}\" class=\"vm\" font-size=\"10\">{}</text>",
                    y - (6.0 + 1.5 * width),
                    escape(&canvas.value_label(top - base))
                );
            }
        }
    }
}

/// An SVG path through `points` (left to right) along `curve`.
fn curve_path(points: &[(f64, f64)], curve: ChartCurve) -> String {
    let mut d = String::new();
    let Some(&(x0, y0)) = points.first() else {
        return d;
    };
    let _ = write!(d, "M{x0:.1},{y0:.1}");
    if points.len() == 1 {
        return d;
    }
    match curve {
        ChartCurve::Linear => {
            for (x, y) in &points[1..] {
                let _ = write!(d, " L{x:.1},{y:.1}");
            }
        }
        ChartCurve::Step | ChartCurve::StepBefore | ChartCurve::StepAfter => {
            for pair in points.windows(2) {
                let ((xa, ya), (xb, yb)) = (pair[0], pair[1]);
                let _ = match curve {
                    ChartCurve::StepBefore => write!(d, " L{xa:.1},{yb:.1} L{xb:.1},{yb:.1}"),
                    ChartCurve::StepAfter => write!(d, " L{xb:.1},{ya:.1} L{xb:.1},{yb:.1}"),
                    _ => {
                        let mid = f64::midpoint(xa, xb);
                        write!(d, " L{mid:.1},{ya:.1} L{mid:.1},{yb:.1} L{xb:.1},{yb:.1}")
                    }
                };
            }
        }
        ChartCurve::Bump => {
            for pair in points.windows(2) {
                let ((xa, ya), (xb, yb)) = (pair[0], pair[1]);
                let mid = f64::midpoint(xa, xb);
                let _ = write!(d, " C{mid:.1},{ya:.1} {mid:.1},{yb:.1} {xb:.1},{yb:.1}");
            }
        }
        ChartCurve::Monotone => {
            let tangents = monotone_tangents(points);
            for (i, pair) in points.windows(2).enumerate() {
                let ((xa, ya), (xb, yb)) = (pair[0], pair[1]);
                let h = (xb - xa) / 3.0;
                let _ = write!(
                    d,
                    " C{:.1},{:.1} {:.1},{:.1} {xb:.1},{yb:.1}",
                    xa + h,
                    ya + h * tangents[i],
                    xb - h,
                    yb - h * tangents[i + 1]
                );
            }
        }
        ChartCurve::Natural => {
            let xs: Vec<f64> = points.iter().map(|p| p.0).collect();
            let ys: Vec<f64> = points.iter().map(|p| p.1).collect();
            let (x1, x2) = natural_controls(&xs);
            let (y1, y2) = natural_controls(&ys);
            for i in 0..points.len() - 1 {
                let _ = write!(
                    d,
                    " C{:.1},{:.1} {:.1},{:.1} {:.1},{:.1}",
                    x1[i],
                    y1[i],
                    x2[i],
                    y2[i],
                    xs[i + 1],
                    ys[i + 1]
                );
            }
        }
    }
    d
}

/// Fritsch–Carlson tangents: a smooth curve that never overshoots.
fn monotone_tangents(points: &[(f64, f64)]) -> Vec<f64> {
    let n = points.len();
    let slopes: Vec<f64> = points
        .windows(2)
        .map(|pair| {
            let dx = pair[1].0 - pair[0].0;
            if dx == 0.0 {
                0.0
            } else {
                (pair[1].1 - pair[0].1) / dx
            }
        })
        .collect();
    let mut tangents = vec![0.0; n];
    tangents[0] = slopes[0];
    tangents[n - 1] = slopes[n - 2];
    for i in 1..n - 1 {
        let (a, b) = (slopes[i - 1], slopes[i]);
        tangents[i] = if a * b <= 0.0 {
            0.0
        } else {
            // Weighted harmonic mean keeps the curve monotone.
            let (ha, hb) = (points[i].0 - points[i - 1].0, points[i + 1].0 - points[i].0);
            let (wa, wb) = (2.0 * hb + ha, hb + 2.0 * ha);
            (wa + wb) / (wa / a + wb / b)
        };
    }
    tangents
}

/// A natural cubic spline's Bézier control points through `values`
/// (Thomas algorithm over the tridiagonal system).
fn natural_controls(values: &[f64]) -> (Vec<f64>, Vec<f64>) {
    let count = values.len() - 1;
    let mut lower = vec![0.0; count];
    let mut diagonal = vec![0.0; count];
    let mut right = vec![0.0; count];
    diagonal[0] = 2.0;
    right[0] = values[0] + 2.0 * values[1];
    for i in 1..count.saturating_sub(1) {
        lower[i] = 1.0;
        diagonal[i] = 4.0;
        right[i] = 4.0 * values[i] + 2.0 * values[i + 1];
    }
    if count > 1 {
        lower[count - 1] = 2.0;
        diagonal[count - 1] = 7.0;
        right[count - 1] = 8.0 * values[count - 1] + values[count];
    }
    for i in 1..count {
        let factor = lower[i] / diagonal[i - 1];
        diagonal[i] -= factor;
        right[i] -= factor * right[i - 1];
    }
    let mut first = vec![0.0; count];
    first[count - 1] = right[count - 1] / diagonal[count - 1];
    for i in (0..count - 1).rev() {
        first[i] = (right[i] - first[i + 1]) / diagonal[i];
    }
    let mut second = vec![0.0; count];
    second[count - 1] = f64::midpoint(values[count], first[count - 1]);
    for i in 0..count - 1 {
        second[i] = 2.0 * values[i + 1] - first[i + 1];
    }
    (first, second)
}

// ── Pies ─────────────────────────────────────────────────────────────────────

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
            slices.push((name, value, paths_at(series, index)));
        }
    }
    slices
}

fn pie_svg(canvas: &Canvas<'_>, measure: &BasesChartMeasure) -> String {
    let chart = canvas.chart;
    let slices = pie_slices(measure);
    let total: f64 = slices.iter().map(|(_, value, _)| value).sum();
    let mut out = String::new();
    if total <= 0.0 {
        return out;
    }
    let listed = chart.style.legend != ChartLegend::Hidden;
    let cx = if listed { HEIGHT / 2.0 } else { WIDTH / 2.0 };
    let (cy, radius) = (HEIGHT / 2.0, HEIGHT / 2.0 - 16.0);
    let inner = if chart.style.donut {
        radius * 44.0 / 76.0
    } else {
        0.0
    };
    let mut angle = -std::f64::consts::FRAC_PI_2;
    let mut labels = String::new();
    for (index, (name, value, paths)) in slices.iter().enumerate() {
        let share = value / total;
        let label = if chart.show_percentages {
            format!("{name}: {:.1}%", share * 100.0)
        } else {
            format!("{name}: {} ({:.1}%)", number(*value), share * 100.0)
        };
        let end = angle + share * std::f64::consts::TAU;
        let d = ring_path((cx, cy), radius, inner, angle, end);
        // The slice border takes the page background; a slice's dark
        // colour class goes with it.
        let (color, class) = canvas.color(index, name);
        let classes = if class.is_empty() {
            " class=\"vb\"".to_string()
        } else {
            class.replacen("class=\"", "class=\"vb ", 1)
        };
        out.push_str(&canvas.mark(
            "path",
            &format!("d=\"{d}\" fill=\"{color}\" stroke=\"#fff\"{classes} stroke-width=\"2\""),
            &label,
            paths,
        ));
        if chart.style.value_labels && share >= 0.04 {
            let middle = f64::midpoint(angle, end);
            let at = if inner > 0.0 {
                f64::midpoint(radius, inner)
            } else {
                radius * 0.65
            };
            let text = if chart.show_percentages {
                format!("{:.1}%", share * 100.0)
            } else {
                compact_number(*value)
            };
            let _ = write!(
                labels,
                "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#fff\" font-size=\"10\">{}</text>",
                cx + at * middle.cos(),
                cy + at * middle.sin() + 3.5,
                escape(&text)
            );
        }
        angle = end;
        #[allow(clippy::cast_precision_loss)]
        let y = 24.0 + 18.0 * index as f64;
        if listed && y < HEIGHT - 8.0 {
            let _ = write!(
                out,
                "<rect x=\"{}\" y=\"{:.1}\" width=\"10\" height=\"10\" {}/><text x=\"{}\" y=\"{:.1}\" fill=\"{TEXT}\" class=\"vt\">{}</text>",
                HEIGHT + 16.0,
                y - 9.0,
                canvas.fill(index, name),
                HEIGHT + 32.0,
                y,
                escape(&label)
            );
        }
    }
    out.push_str(&labels);
    out
}

/// A pie slice or ring segment from `start` to `end` (radians).
fn ring_path((cx, cy): (f64, f64), outer: f64, inner: f64, start: f64, end: f64) -> String {
    let full = end - start >= std::f64::consts::TAU - 1e-9;
    // A whole circle is two half arcs.
    let end = if full {
        start + std::f64::consts::TAU - 1e-4
    } else {
        end
    };
    let large = i32::from(end - start > std::f64::consts::PI);
    let point = |radius: f64, angle: f64| (cx + radius * angle.cos(), cy + radius * angle.sin());
    let (ox0, oy0) = point(outer, start);
    let (ox1, oy1) = point(outer, end);
    if inner <= 0.0 {
        let close = if full {
            String::new()
        } else {
            format!(" L{cx},{cy}")
        };
        return format!(
            "M{ox0:.2},{oy0:.2} A{outer},{outer} 0 {large} 1 {ox1:.2},{oy1:.2}{close} Z"
        );
    }
    let (ix1, iy1) = point(inner, end);
    let (ix0, iy0) = point(inner, start);
    format!(
        "M{ox0:.2},{oy0:.2} A{outer},{outer} 0 {large} 1 {ox1:.2},{oy1:.2} L{ix1:.2},{iy1:.2} A{inner:.2},{inner:.2} 0 {large} 0 {ix0:.2},{iy0:.2} Z"
    )
}

// ── Scatter ──────────────────────────────────────────────────────────────────

/// A heatmap: one cell per category (across) and series (down), darker
/// for larger values; an empty cell is left blank.
fn heatmap_svg(canvas: &Canvas<'_>, measure: &BasesChartMeasure) -> String {
    let frame = canvas.frame;
    let mut out = String::new();
    let columns = measure.categories.len().max(1);
    let rows = measure.series.len().max(1);
    #[allow(clippy::cast_precision_loss)]
    let (cell_width, cell_height) = (frame.width() / columns as f64, frame.height() / rows as f64);
    let max = measure
        .series
        .iter()
        .flat_map(|series| series.values.iter().flatten())
        .fold(0.0_f64, |max, value| max.max(value.abs()));
    let (color, class) = canvas.color(0, "");
    let gap = if cell_width.min(cell_height) > 6.0 {
        1.0
    } else {
        0.0
    };
    for (row, series) in measure.series.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let y = frame.top + cell_height * row as f64;
        if !canvas.chart.style.hide_y_labels {
            let name: String = series.name.chars().take(22).collect();
            let _ = write!(
                out,
                "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\" fill=\"{TEXT}\" class=\"vt\">{}</text>",
                frame.left - 6.0,
                y + cell_height / 2.0 + 4.0,
                escape(&name)
            );
        }
        for (column, value) in series.values.iter().enumerate() {
            let Some(value) = value else { continue };
            #[allow(clippy::cast_precision_loss)]
            let x = frame.left + cell_width * column as f64;
            let share = if max > 0.0 { value.abs() / max } else { 0.0 };
            let category = measure.categories.get(column).map_or("", String::as_str);
            out.push_str(&canvas.mark(
                "rect",
                &format!(
                    "x=\"{x:.1}\" y=\"{y:.1}\" width=\"{:.1}\" height=\"{:.1}\" fill=\"{color}\"{class} fill-opacity=\"{:.2}\" rx=\"2\"",
                    (cell_width - gap).max(0.5),
                    (cell_height - gap).max(0.5),
                    0.12 + 0.88 * share
                ),
                &format!(
                    "{} · {category}: {}",
                    series.name,
                    canvas.value_label(*value)
                ),
                series.paths.get(column).map_or(&[][..], Vec::as_slice),
            ));
            if canvas.chart.style.value_labels && cell_width > 18.0 && cell_height > 12.0 {
                let _ = write!(
                    out,
                    "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"{TEXT}\" class=\"vt\">{}</text>",
                    x + cell_width / 2.0,
                    y + cell_height / 2.0 + 4.0,
                    escape(&canvas.value_label(*value))
                );
            }
        }
    }
    canvas.draw_categories(&mut out, &measure.categories, cell_width);
    out
}

fn scatter_svg(canvas: &Canvas<'_>, measure: &BasesChartMeasure) -> String {
    let points: Vec<(usize, &crate::bases_charts::BasesChartPoint)> = measure
        .series
        .iter()
        .enumerate()
        .flat_map(|(index, series)| series.points.iter().map(move |point| (index, point)))
        .collect();
    if points.is_empty() {
        // An aggregated scatter has categories instead of points.
        return category_points(canvas, measure);
    }
    let frame = canvas.frame;
    let (x_low, x_high) = points
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), (_, p)| {
            (low.min(p.x), high.max(p.x))
        });
    let x_step = nice_step(((x_high - x_low).max(f64::MIN_POSITIVE)) / 4.0);
    let (x_low, x_high) = if x_high > x_low {
        (
            (x_low / x_step).floor() * x_step,
            (x_high / x_step).ceil() * x_step,
        )
    } else {
        (x_low - 1.0, x_high + 1.0)
    };
    let (low, high) = measure_extent(canvas.chart, measure);
    let axis = canvas.value_axis(low, high);
    let mut out = String::new();
    canvas.draw_value_axis(&mut out, &axis);
    let x_axis = ValueAxis {
        low: x_low,
        high: x_high,
        step: nice_step((x_high - x_low) / 4.0),
        horizontal: true,
        frame,
    };
    if !canvas.chart.style.hide_x_labels {
        for value in x_axis.ticks() {
            let _ = write!(
                out,
                "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"{MUTED}\" class=\"vm\">{}</text>",
                x_axis.position(value),
                frame.y_end() + 16.0,
                escape(&compact_number(value))
            );
        }
    }
    for (index, point) in &points {
        let title = point.label.as_deref().map_or_else(
            || format!("{}, {}", number(point.x), number(point.y)),
            |label| format!("{label}: {}, {}", number(point.x), number(point.y)),
        );
        let paths = if point.path.is_empty() {
            Vec::new()
        } else {
            vec![point.path.clone()]
        };
        out.push_str(&canvas.mark(
            "circle",
            &format!(
                "cx=\"{:.1}\" cy=\"{:.1}\" r=\"3.5\" {} fill-opacity=\"0.85\"",
                x_axis.position(point.x),
                axis.position(point.y),
                canvas.fill(*index, &measure.series[*index].name),
            ),
            &title,
            &paths,
        ));
    }
    canvas.draw_reference_lines(&mut out, &axis);
    out
}

/// Points over categories (an aggregated scatter).
fn category_points(canvas: &Canvas<'_>, measure: &BasesChartMeasure) -> String {
    let (low, high) = measure_extent(canvas.chart, measure);
    let axis = canvas.value_axis(low, high);
    let mut out = String::new();
    canvas.draw_value_axis(&mut out, &axis);
    #[allow(clippy::cast_precision_loss)]
    let slot = canvas.frame.width() / measure.categories.len().max(1) as f64;
    canvas.draw_categories(&mut out, &measure.categories, slot);
    for (index, series) in measure.series.iter().enumerate() {
        for (category, value) in series.values.iter().enumerate() {
            let Some(value) = value else { continue };
            #[allow(clippy::cast_precision_loss)]
            let x = canvas.frame.left + slot * (category as f64 + 0.5);
            out.push_str(&canvas.mark(
                "circle",
                &format!(
                    "cx=\"{x:.1}\" cy=\"{:.1}\" r=\"3.5\" {}",
                    axis.position(*value),
                    canvas.fill(index, &series.name)
                ),
                &format!(
                    "{} · {}: {}",
                    series.name,
                    measure.categories[category],
                    number(*value)
                ),
                paths_at(series, category),
            ));
        }
    }
    canvas.draw_reference_lines(&mut out, &axis);
    out
}

// ── Radar ────────────────────────────────────────────────────────────────────

#[allow(clippy::too_many_lines)] // one drawing pass
fn radar_svg(canvas: &Canvas<'_>) -> String {
    let chart = canvas.chart;
    // Spokes: categories in first-appearance order across measures, kept
    // when some polygon has a value there.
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
    if spokes.is_empty() {
        return out;
    }
    let names = radar_polygon_names(chart);
    let spokes_ref = &spokes;
    // (name, measure index, values)
    let polygons: Vec<(String, usize, Vec<f64>)> = chart
        .measures
        .iter()
        .enumerate()
        .flat_map(|(measure_index, measure)| {
            measure
                .series
                .iter()
                .map(move |series| (measure_index, spoke_values(measure, series, spokes_ref)))
        })
        .zip(names)
        .map(|((measure_index, values), name)| (name, measure_index, values))
        .collect();
    let shared_max = polygons
        .iter()
        .flat_map(|(_, _, values)| values.iter().copied())
        .fold(0.0_f64, f64::max)
        .max(f64::MIN_POSITIVE);
    let per_spoke_max: Vec<f64> = (0..spokes.len())
        .map(|spoke| {
            polygons
                .iter()
                .map(|(_, _, values)| values[spoke])
                .fold(0.0_f64, f64::max)
                .max(f64::MIN_POSITIVE)
        })
        .collect();
    let by_category = chart.radar_scale.as_deref() == Some("category");
    let frame = canvas.frame;
    let cx = frame.left + frame.width() / 2.0;
    let cy = frame.top + frame.height() / 2.0;
    let radius = (frame.height() / 2.0 - 16.0).max(20.0);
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
            "<polygon points=\"{}\" fill=\"none\" stroke=\"{GRID}\" class=\"vg\"/>",
            ring_points.join(" ")
        );
    }
    for (spoke, label) in spokes.iter().enumerate() {
        let (x, y) = point(spoke, 1.0);
        let (lx, ly) = point(spoke, 1.14);
        let anchor = if (lx - cx).abs() < 4.0 {
            "middle"
        } else if lx < cx {
            "end"
        } else {
            "start"
        };
        let text: String = label.chars().take(22).collect();
        let _ = write!(
            out,
            "<line x1=\"{cx:.1}\" y1=\"{cy:.1}\" x2=\"{x:.1}\" y2=\"{y:.1}\" stroke=\"{GRID}\" class=\"vg\"/><text x=\"{lx:.1}\" y=\"{:.1}\" text-anchor=\"{anchor}\" fill=\"{TEXT}\" class=\"vt\">{}</text>",
            ly + 4.0,
            escape(&text)
        );
    }
    let fill_opacity = if chart.style.hide_radar_fill {
        0.0
    } else {
        0.08
    };
    for (index, (name, measure_index, values)) in polygons.iter().enumerate() {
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
        // Measures are told apart by dash, as in Bases Chart Views.
        let dash = match measure_index % 3 {
            1 => LineDash::Dashed,
            2 => LineDash::Dotted,
            _ => LineDash::Solid,
        };
        let (color, class) = canvas.color(index, name);
        let _ = write!(
            out,
            "<polygon points=\"{}\" fill=\"{color}\" fill-opacity=\"{fill_opacity}\" stroke=\"{color}\"{class} stroke-width=\"2\"{}><title>{}</title></polygon>",
            shape.join(" "),
            dash_attribute(dash),
            escape(name)
        );
        for (spoke, value) in values.iter().enumerate() {
            let max = if by_category {
                per_spoke_max[spoke]
            } else {
                shared_max
            };
            let (x, y) = point(spoke, (value / max).clamp(0.0, 1.0));
            let _ = write!(
                out,
                "<circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"2.5\" fill=\"{color}\"{class}><title>{}</title></circle>",
                escape(&format!("{name} · {}: {}", spokes[spoke], number(*value)))
            );
        }
    }
    out
}

/// One polygon per measure and series: `<measure> · <series>` when there are
/// several measures and the chart is grouped.
pub(crate) fn radar_polygon_names(chart: &BasesChart) -> Vec<String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bases_chart_render::tests::sample;
    use crate::bases_charts::{ChartStyle, ReferenceLine};

    fn linked(chart: &BasesChart) -> String {
        render_chart_svg_linked(chart, &|path| {
            Some(format!("/notes/{}", path.trim_end_matches(".md")))
        })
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
            ChartKind::Heatmap,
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
            assert!(!svg.contains("inf"), "{kind:?}: {svg}");
        }
    }

    #[test]
    fn heatmaps_shade_cells_by_value() {
        let mut chart = sample(ChartKind::Heatmap, ChartLayout::Grouped);
        chart.palette = vec!["#00441b".to_string()];
        let svg = render_chart_svg(&chart);
        // Three values in two rows; the empty cells are left out.
        assert_eq!(svg.matches("<rect ").count(), 4, "{svg}");
        assert!(
            svg.contains("fill=\"#00441b\" fill-opacity=\"1.00\""),
            "{svg}"
        );
        assert!(svg.contains("fill-opacity=\"0.34\""), "{svg}");
        assert!(svg.contains("<title>open · 2026-10: 1</title>"), "{svg}");
        assert!(svg.contains(">done</text>"), "row labels: {svg}");
        assert!(!svg.contains("class=\"vg\""), "no value grid: {svg}");
    }

    #[test]
    fn panels_draw_one_titled_figure_each() {
        let mut first = sample(ChartKind::Bar, ChartLayout::Grouped);
        first.title = Some("Alpha".to_string());
        let mut second = first.clone();
        second.title = Some("Beta".to_string());
        let mut chart = first.clone();
        chart.measures.clear();
        chart.panels = vec![first, second];
        let svg = render_chart_svg(&chart);
        assert!(
            svg.starts_with("<div class=\"bases-chart-panels\">"),
            "{svg}"
        );
        assert_eq!(svg.matches("<figure ").count(), 2, "{svg}");
        assert!(
            svg.contains("<figcaption>Alpha: Tasks by Month</figcaption>"),
            "{svg}"
        );
        assert!(
            svg.contains("<figcaption>Beta: Tasks by Month</figcaption>"),
            "{svg}"
        );
        assert!(
            svg.contains("p0-0\"") && svg.contains("p1-0\""),
            "distinct ids: {svg}"
        );
    }

    #[test]
    fn marks_name_their_notes_and_link_to_them() {
        let mut chart = sample(ChartKind::Bar, ChartLayout::Grouped);
        chart.measures[0].series[0].paths = vec![
            vec!["Tasks/a.md".to_string()],
            Vec::new(),
            (1..=7).map(|n| format!("Tasks/t{n}.md")).collect(),
        ];
        let svg = linked(&chart);
        assert!(svg.contains("<a href=\"/notes/Tasks/a\"><rect"), "{svg}");
        assert!(svg.contains("done · 2026-09: 2\na</title>"), "{svg}");
        assert!(
            svg.contains("t1, t2, t3, t4, t5 (+2 more)</title>"),
            "{svg}"
        );
        // Seven notes: the bar links to their list, shown by `:target`.
        let id = chart_id(&chart);
        assert!(
            svg.contains(&format!("<a href=\"#{id}-0-n0\"><rect")),
            "{svg}"
        );
        assert!(
            svg.contains(&format!(
                "<section id=\"{id}-0-n0\"><p>done · &lt;b&gt;: 4</p><ul>"
            )),
            "{svg}"
        );
        assert!(
            svg.contains("<li><a href=\"/notes/Tasks/t7\">t7</a></li>"),
            "{svg}"
        );
        assert!(svg.contains(":target{display:block}"));
        let plain = render_chart_svg(&chart);
        assert!(!plain.contains("<a href"), "{plain}");
        assert!(!plain.contains("bases-chart-notes\""));
    }

    #[test]
    fn palettes_dark_colors_and_horizontal_bars_are_drawn() {
        let mut chart = sample(ChartKind::Bar, ChartLayout::Grouped);
        chart.palette = vec!["#111111".to_string(), "#222222".to_string()];
        chart.dark_palette = vec!["#eeeeee".to_string(), "#222222".to_string()];
        chart
            .series_colors
            .insert("open".to_string(), "#abcdef".to_string());
        chart.horizontal = true;
        let svg = render_chart_svg(&chart);
        assert!(svg.contains("fill=\"#111111\" class=\"c0\""), "{svg}");
        assert!(
            svg.contains("fill=\"#abcdef\""),
            "open takes its own colour"
        );
        assert!(!svg.contains("#4e79a7"), "the default palette is unused");
        let id = chart_id(&chart);
        assert!(
            svg.contains(&format!(
                "html[data-theme=dark] #{id}-0 .c0[fill]:not([fill=none]){{fill:#eeeeee}}"
            )),
            "{svg}"
        );
        assert!(svg.contains(&format!(".theme-dark #{id}-0 .c0")), "{svg}");
        assert!(
            !svg.contains("#222222\" class"),
            "an unchanged colour has no dark class"
        );
        // Category labels sit left of the bars, right-aligned.
        assert!(
            svg.contains(&format!("<text x=\"{:.1}\"", BAR_LABELS - 6.0)),
            "{svg}"
        );
        assert!(svg.contains(">2026-09</text>"), "{svg}");
        // Text and grid follow the page's theme.
        assert!(svg.contains("class=\"vt\""));
        assert!(svg.contains("var(--text-normal,var(--text,#333))"));
    }

    #[test]
    fn bars_draw_values_widths_and_the_legend() {
        let mut chart = sample(ChartKind::Bar, ChartLayout::Grouped);
        let svg = render_chart_svg(&chart);
        assert_eq!(
            svg.matches("</rect>").count(),
            4,
            "one titled bar per value"
        );
        assert!(svg.contains(">open</text>"), "the legend names each series");
        assert!(
            !svg.contains("font-size=\"10\""),
            "no value labels by default"
        );
        chart.style.value_labels = true;
        chart.style.bar_width = Some(0.5);
        chart.style.legend = ChartLegend::Hidden;
        let svg = render_chart_svg(&chart);
        assert!(svg.contains("font-size=\"10\">4</text>"), "{svg}");
        assert!(!svg.contains(">open</text>"), "{svg}");
        // Two bars share half of a 189-wide slot: 47.3 each, minus a gap.
        assert!(svg.contains("width=\"46.3\""), "{svg}");
    }

    #[test]
    fn value_axes_round_their_ticks_and_sync_across_measures() {
        let mut chart = sample(ChartKind::Bar, ChartLayout::Grouped);
        chart.y_min = None;
        chart.measures[0].series[0].values = vec![Some(13.0), None, Some(4.0)];
        let svg = render_chart_svg(&chart);
        for tick in ["0", "5", "10", "15"] {
            assert!(
                svg.contains(&format!("class=\"vm\">{tick}</text>")),
                "{tick}: {svg}"
            );
        }
        assert!(!svg.contains(">3.25<"), "{svg}");
        let mut second = chart.measures[0].clone();
        second.series[0].values = vec![Some(1.0), None, Some(2.0)];
        chart.measures.push(second);
        let unsynced = render_chart_svg(&chart);
        chart.style.sync_y = true;
        let synced = render_chart_svg(&chart);
        let second_figure = |svg: &str| svg.split("<figure").nth(2).unwrap().to_string();
        assert!(!second_figure(&unsynced).contains(">15</text>"));
        assert!(second_figure(&synced).contains(">15</text>"), "{synced}");
    }

    #[test]
    fn reference_lines_and_grids_are_drawn() {
        let mut chart = sample(ChartKind::Line, ChartLayout::Grouped);
        chart.style = ChartStyle {
            reference_lines: vec![ReferenceLine {
                value: 3.0,
                name: Some("Goal".to_string()),
                color: None,
                dash: LineDash::Dashed,
                width: 1.5,
            }],
            value_grid: Some(GridLine {
                width: 0.0,
                dash: LineDash::Solid,
            }),
            category_grid: Some(GridLine {
                width: 1.0,
                dash: LineDash::Dotted,
            }),
            ..ChartStyle::default()
        };
        let svg = render_chart_svg(&chart);
        assert!(svg.contains("stroke=\"#e93147\" stroke-width=\"1.5\" stroke-dasharray=\"4,4\"><title>Goal: 3</title>"), "{svg}");
        assert!(svg.contains(">Goal</text>"));
        assert_eq!(
            svg.matches("stroke-dasharray=\"2,2\"").count(),
            3,
            "a dotted line per category"
        );
    }

    #[test]
    fn lines_follow_their_curve_width_points_and_zero_breaks() {
        let mut chart = sample(ChartKind::Line, ChartLayout::Grouped);
        let svg = render_chart_svg(&chart);
        assert!(svg.contains("<path d=\"M"), "{svg}");
        assert!(svg.contains(" L"), "linear segments: {svg}");
        chart.style.curve = ChartCurve::Monotone;
        chart.style.line_width = Some(1.0);
        chart.style.hide_points = true;
        chart.measures[0].series[1].values = vec![Some(2.0), Some(0.0), Some(3.0)];
        let svg = render_chart_svg(&chart);
        assert!(svg.contains(" C"), "a smooth curve: {svg}");
        assert!(svg.contains("stroke-width=\"1\""), "{svg}");
        assert!(
            svg.contains("fill=\"transparent\""),
            "hidden points keep their tooltips"
        );
        chart.style.zero_breaks_line = true;
        let broken = render_chart_svg(&chart);
        let open_paths = |svg: &str| svg.matches("stroke=\"#f28e2b\" stroke-width").count();
        assert_eq!(open_paths(&broken), 0, "lone points draw no line: {broken}");
        for curve in [
            ChartCurve::Natural,
            ChartCurve::Bump,
            ChartCurve::Step,
            ChartCurve::StepBefore,
            ChartCurve::StepAfter,
        ] {
            let path = curve_path(&[(0.0, 0.0), (10.0, 5.0), (20.0, 0.0)], curve);
            assert!(path.starts_with("M0.0,0.0"), "{curve:?}: {path}");
            assert!(path.ends_with("20.0,0.0"), "{curve:?}: {path}");
        }
    }

    #[test]
    fn areas_stack_only_when_stacked_and_may_fade() {
        let mut chart = sample(ChartKind::Area, ChartLayout::Grouped);
        chart.style.area_gradient = true;
        let svg = render_chart_svg(&chart);
        assert!(svg.contains("<linearGradient"), "{svg}");
        assert!(svg.contains("fill=\"url(#"), "{svg}");
        let stacked = render_chart_svg(&sample(ChartKind::Area, ChartLayout::Stacked));
        let grouped = render_chart_svg(&sample(ChartKind::Area, ChartLayout::Grouped));
        assert_ne!(stacked, grouped, "overlapping areas differ from a stack");
    }

    #[test]
    fn pies_are_rings_with_values_when_asked() {
        let mut chart = sample(ChartKind::Pie, ChartLayout::Grouped);
        let full = render_chart_svg(&chart);
        assert!(
            full.contains(" L160,160 Z"),
            "slices meet at the centre: {full}"
        );
        chart.style.donut = true;
        chart.style.value_labels = true;
        let ring = render_chart_svg(&chart);
        assert!(!ring.contains(" L160,160 Z"), "{ring}");
        assert!(
            ring.contains("fill=\"#fff\" font-size=\"10\">2</text>"),
            "{ring}"
        );
        assert!(ring.contains("class=\"vb"), "slice borders follow the page");
    }

    #[test]
    fn line_series_are_drawn_over_bars() {
        let mut chart = sample(ChartKind::Bar, ChartLayout::Grouped);
        chart.measures[0].series[1].kind = Some(ChartKind::Line);
        let svg = render_chart_svg(&chart);
        assert_eq!(
            svg.matches("</rect>").count(),
            2,
            "only `done` is bars: {svg}"
        );
        assert!(svg.contains("fill=\"none\" stroke=\"#f28e2b\""), "{svg}");
    }

    #[test]
    fn legends_go_where_the_view_puts_them() {
        let mut chart = sample(ChartKind::Bar, ChartLayout::Grouped);
        chart.style.legend = ChartLegend::Right;
        let svg = render_chart_svg(&chart);
        assert!(
            svg.contains(&format!("<rect x=\"{:.1}\"", WIDTH - LEGEND_COLUMN + 8.0)),
            "{svg}"
        );
        chart.style.legend = ChartLegend::Top;
        assert!(render_chart_svg(&chart).contains("y=\"6.0\" width=\"10\""));
        chart.style.hide_x_labels = true;
        chart.style.hide_y_labels = true;
        let bare = render_chart_svg(&chart);
        assert!(!bare.contains(">2026-09</text>"));
        assert!(!bare.contains("class=\"vm\">"), "{bare}");
    }

    #[test]
    fn nice_steps_and_compact_numbers() {
        assert_eq!(nice_step(3.25), 5.0);
        assert_eq!(nice_step(0.3), 0.5);
        assert_eq!(nice_step(120.0), 200.0);
        assert_eq!(nice_step(22.0), 25.0);
        assert_eq!(compact_number(12_345.0), "12.3K");
        assert_eq!(compact_number(2_500_000.0), "2.5M");
        assert_eq!(compact_number(1.23456), "1.23");
    }
}
