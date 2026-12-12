use crate::ui;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, rc::Retained};
use objc2_app_kit::{
    NSAccessibility, NSBezierPath, NSColor, NSFont, NSLineCapStyle, NSLineJoinStyle,
    NSTextAlignment, NSTextField, NSView,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};

const FONT_SIZE: f64 = 11.0;
const LEGEND_Y: f64 = 11.0;
const SWATCH_W: f64 = 22.0;
const PLOT_TOP: f64 = 28.0;
const BOTTOM_MARGIN: f64 = 26.0;
const RIGHT_MARGIN: f64 = 12.0;
const X_LABEL_GAP: f64 = 8.0;
const MEAN_RADIUS: f64 = 2.8;
const MEDIAN_DIAMOND: f64 = 5.4;

#[derive(Debug, Default, Clone)]
pub struct Point {
    pub label: String,
    pub tooltip: String,
    pub count: usize,
    pub mean: f64,
    pub median: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Center,
    Right,
}

#[derive(Debug)]
struct XLabel {
    rect: NSRect,
    text: String,
    align: Align,
}

#[derive(Debug)]
struct Slice {
    rect: NSRect,
    tooltip: String,
}

#[derive(Debug)]
struct Scene {
    plot: NSRect,
    legend_mean_x: f64,
    legend_median_x: f64,
    y_grid: [f64; 3],
    x_ticks: Vec<f64>,
    mean_runs: Vec<Vec<NSPoint>>,
    median_runs: Vec<Vec<NSPoint>>,
    mean_dots: Vec<NSPoint>,
    median_dots: Vec<NSPoint>,
    isolated_stems: Vec<(f64, f64)>,
}

#[derive(Debug)]
struct Layout {
    scene: Scene,
    mean_label_rect: NSRect,
    median_label_rect: NSRect,
    y_labels: [(NSRect, String); 3],
    x_labels: Vec<XLabel>,
    slices: Vec<Slice>,
    samples: usize,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Scene]
    struct TrendView;

    impl TrendView {
        #[unsafe(method(isFlipped))]
        fn flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.ivars().paint();
        }
    }
);

pub fn draw(parent: &NSView, frame: NSRect, points: &[Point], format: fn(f64) -> String) {
    let w = frame.size.width;
    let h = frame.size.height;
    if !frame.origin.x.is_finite()
        || !frame.origin.y.is_finite()
        || !w.is_finite()
        || !h.is_finite()
        || w <= 0.0
        || h <= 0.0
    {
        return;
    }

    if points.is_empty() {
        draw_empty(parent, frame);
        return;
    }

    let mtm = parent.mtm();
    let probe = make_probe(mtm);
    let measure = |s: &str| -> f64 {
        probe.setStringValue(&NSString::from_str(s));
        probe.sizeThatFits(NSSize::new(1000.0, 20.0)).width.ceil()
    };

    let Some(layout) = compute_layout(w, h, points, format, measure) else {
        draw_empty(parent, frame);
        return;
    };

    let Layout {
        scene,
        mean_label_rect,
        median_label_rect,
        y_labels,
        x_labels,
        slices,
        samples,
    } = layout;

    // TrendView inherits NSView's designated initializer initWithFrame:.
    let view: Retained<TrendView> = unsafe {
        msg_send![
            super(TrendView::alloc(mtm).set_ivars(scene)),
            initWithFrame: frame
        ]
    };
    let root: &NSView = &view;
    let summary = format!(
        "График тренда: Среднее и Медиана, {samples} из {} интервалов с данными",
        points.len()
    );
    root.setAccessibilityElement(true);
    root.setAccessibilityLabel(Some(&NSString::from_str(&summary)));
    root.setAccessibilityRoleDescription(Some(&NSString::from_str("график тренда")));

    add_legend_label(root, mean_label_rect, "Среднее", "Среднее по интервалу");
    add_legend_label(root, median_label_rect, "Медиана", "Медиана по интервалу");

    for (rect, text) in &y_labels {
        add_axis_label(root, *rect, text, Align::Right);
    }
    for label in &x_labels {
        add_axis_label(root, label.rect, &label.text, label.align);
    }

    for slice in &slices {
        let hit = NSView::initWithFrame(NSView::alloc(mtm), slice.rect);
        let tip = NSString::from_str(&slice.tooltip);
        hit.setToolTip(Some(&tip));
        hit.setAccessibilityElement(true);
        hit.setAccessibilityLabel(Some(&tip));
        hit.setAccessibilityRoleDescription(Some(&NSString::from_str("интервал графика")));
        root.addSubview(&hit);
    }

    parent.addSubview(root);
}

fn draw_empty(parent: &NSView, frame: NSRect) {
    let w = frame.size.width;
    let h = frame.size.height;
    let root = ui::canvas(parent.mtm(), frame);
    ui::fill(
        &root,
        ui::rect(0.0, 0.0, w, h),
        &NSColor::quaternaryLabelColor().colorWithAlphaComponent(0.035),
        8.0,
    );
    let msg = "Нет данных за выбранный период";
    let label = ui::hint(
        &root,
        ui::rect(16.0, ((h - 18.0) * 0.5).max(0.0), (w - 32.0).max(0.0), 18.0),
        msg,
    );
    label.setAlignment(NSTextAlignment::Center);
    label.setToolTip(None);
    root.setAccessibilityElement(true);
    root.setAccessibilityLabel(Some(&NSString::from_str(&format!("График тренда: {msg}"))));
    root.setAccessibilityRoleDescription(Some(&NSString::from_str("график тренда")));
    parent.addSubview(&root);
}

fn make_probe(mtm: MainThreadMarker) -> Retained<NSTextField> {
    let field = NSTextField::labelWithString(&NSString::from_str(""), mtm);
    field.setFont(Some(&NSFont::systemFontOfSize(FONT_SIZE)));
    field.setUsesSingleLineMode(true);
    field
}

fn add_legend_label(parent: &NSView, frame: NSRect, title: &str, tip: &str) {
    let field = ui::text(parent, frame, title, FONT_SIZE, false);
    field.setTextColor(Some(&NSColor::labelColor()));
    field.setToolTip(Some(&NSString::from_str(tip)));
}

fn add_axis_label(parent: &NSView, frame: NSRect, text: &str, align: Align) {
    let field = ui::text(parent, frame, text, FONT_SIZE, false);
    field.setTextColor(Some(&NSColor::secondaryLabelColor()));
    field.setAlignment(match align {
        Align::Left => NSTextAlignment::Left,
        Align::Center => NSTextAlignment::Center,
        Align::Right => NSTextAlignment::Right,
    });
    field.setToolTip(None);
}

impl Scene {
    fn paint(&self) {
        let plot_bg = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(self.plot, 6.0, 6.0);
        NSColor::quaternaryLabelColor()
            .colorWithAlphaComponent(0.035)
            .setFill();
        plot_bg.fill();

        let left = self.plot.origin.x;
        let right = left + self.plot.size.width;
        let bottom = self.plot.origin.y + self.plot.size.height;

        // Horizontal gridlines (top and middle dashed, bottom baseline solid).
        NSColor::separatorColor()
            .colorWithAlphaComponent(0.45)
            .setStroke();
        for &gy in &self.y_grid[..2] {
            stroke_dashed_line(
                NSPoint::new(left, snap(gy)),
                NSPoint::new(right, snap(gy)),
                1.0,
                &[3.0, 3.0],
            );
        }
        NSColor::separatorColor()
            .colorWithAlphaComponent(0.85)
            .setStroke();
        stroke_line(
            NSPoint::new(left, snap(self.y_grid[2])),
            NSPoint::new(right, snap(self.y_grid[2])),
            1.0,
        );

        // X-axis tick marks for visible date labels.
        NSColor::separatorColor()
            .colorWithAlphaComponent(0.7)
            .setStroke();
        for &tx in &self.x_ticks {
            stroke_line(
                NSPoint::new(snap(tx), bottom),
                NSPoint::new(snap(tx), bottom + 3.0),
                1.0,
            );
        }

        // Anchor isolated points to the baseline so sparse intervals stay readable.
        if !self.isolated_stems.is_empty() {
            NSColor::separatorColor()
                .colorWithAlphaComponent(0.6)
                .setStroke();
            for &(x, top_y) in &self.isolated_stems {
                stroke_dashed_line(
                    NSPoint::new(snap(x), bottom),
                    NSPoint::new(snap(x), top_y),
                    1.0,
                    &[2.0, 2.0],
                );
            }
        }

        // Mean series: solid blue line + filled circle markers.
        let mean_color = NSColor::systemBlueColor();
        mean_color.setStroke();
        mean_color.setFill();
        for run in &self.mean_runs {
            stroke_run(run, 2.0, None);
        }
        for &pt in &self.mean_dots {
            fill_dot(pt, MEAN_RADIUS);
        }

        // Median series: dashed orange line + hollow diamond markers so coincident values remain distinct.
        let median_color = NSColor::systemOrangeColor();
        median_color.setStroke();
        for run in &self.median_runs {
            stroke_run(run, 1.8, Some(&[5.0, 4.0]));
        }
        for &pt in &self.median_dots {
            stroke_diamond(pt, MEDIAN_DIAMOND, 1.6);
        }

        // Legend swatches inside frame.
        mean_color.setStroke();
        mean_color.setFill();
        stroke_line(
            NSPoint::new(self.legend_mean_x, LEGEND_Y),
            NSPoint::new(self.legend_mean_x + SWATCH_W, LEGEND_Y),
            2.0,
        );
        fill_dot(
            NSPoint::new(self.legend_mean_x + SWATCH_W * 0.5, LEGEND_Y),
            MEAN_RADIUS,
        );

        median_color.setStroke();
        let mid_x = self.legend_median_x + SWATCH_W * 0.5;
        stroke_line(
            NSPoint::new(self.legend_median_x, LEGEND_Y),
            NSPoint::new(mid_x - 5.5, LEGEND_Y),
            1.8,
        );
        stroke_line(
            NSPoint::new(mid_x + 5.5, LEGEND_Y),
            NSPoint::new(self.legend_median_x + SWATCH_W, LEGEND_Y),
            1.8,
        );
        stroke_diamond(NSPoint::new(mid_x, LEGEND_Y), 4.6, 1.5);
    }
}

fn snap(v: f64) -> f64 {
    v.floor() + 0.5
}

fn stroke_line(a: NSPoint, b: NSPoint, width: f64) {
    let path = NSBezierPath::bezierPath();
    path.setLineWidth(width);
    path.moveToPoint(a);
    path.lineToPoint(b);
    path.stroke();
}

fn stroke_dashed_line(a: NSPoint, b: NSPoint, width: f64, dash: &[f64; 2]) {
    let path = NSBezierPath::bezierPath();
    path.setLineWidth(width);
    // `dash` is a valid 2-element CGFloat array matching count 2.
    unsafe { path.setLineDash_count_phase(dash.as_ptr(), dash.len() as isize, 0.0) };
    path.moveToPoint(a);
    path.lineToPoint(b);
    path.stroke();
}

fn stroke_run(points: &[NSPoint], width: f64, dash: Option<&[f64; 2]>) {
    if points.len() < 2 {
        return;
    }
    let path = NSBezierPath::bezierPath();
    path.setLineWidth(width);
    path.setLineCapStyle(NSLineCapStyle::Round);
    path.setLineJoinStyle(NSLineJoinStyle::Round);
    if let Some(d) = dash {
        // `d` is a valid 2-element CGFloat array matching count 2.
        unsafe { path.setLineDash_count_phase(d.as_ptr(), d.len() as isize, 0.0) };
    }
    path.moveToPoint(points[0]);
    for &pt in &points[1..] {
        path.lineToPoint(pt);
    }
    path.stroke();
}

fn fill_dot(center: NSPoint, r: f64) {
    let oval = ui::rect(center.x - r, center.y - r, r * 2.0, r * 2.0);
    NSBezierPath::bezierPathWithOvalInRect(oval).fill();
}

fn stroke_diamond(center: NSPoint, r: f64, width: f64) {
    let path = NSBezierPath::bezierPath();
    path.setLineWidth(width);
    path.setLineJoinStyle(NSLineJoinStyle::Round);
    path.moveToPoint(NSPoint::new(center.x, center.y - r));
    path.lineToPoint(NSPoint::new(center.x + r, center.y));
    path.lineToPoint(NSPoint::new(center.x, center.y + r));
    path.lineToPoint(NSPoint::new(center.x - r, center.y));
    path.closePath();
    path.stroke();
}

fn compute_layout(
    width: f64,
    height: f64,
    points: &[Point],
    format: fn(f64) -> String,
    measure: impl Fn(&str) -> f64,
) -> Option<Layout> {
    if points.is_empty()
        || !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
    {
        return None;
    }

    let mut raw_min = f64::INFINITY;
    let mut raw_max = f64::NEG_INFINITY;
    let mut samples = 0usize;

    for p in points {
        if p.count == 0 {
            continue;
        }
        let mut any = false;
        for v in [p.mean, p.median] {
            if v.is_finite() {
                raw_min = raw_min.min(v);
                raw_max = raw_max.max(v);
                any = true;
            }
        }
        if any {
            samples += 1;
        }
    }
    if samples == 0 {
        return None;
    }

    let (y_min, y_max) = y_bounds(raw_min, raw_max);
    let y_mid = y_min * 0.5 + y_max * 0.5;
    let y_texts = [format(y_max), format(y_mid), format(y_min)];

    let y_label_w = y_texts
        .iter()
        .map(|s| measure(s))
        .fold(0.0_f64, f64::max)
        .clamp(36.0, (width * 0.28).max(36.0));

    let plot_left = 4.0 + y_label_w + 10.0;
    let plot_right = (width - RIGHT_MARGIN).max(plot_left + 16.0);
    let plot_w = plot_right - plot_left;
    let plot_top = PLOT_TOP;
    let plot_bottom = (height - BOTTOM_MARGIN).max(plot_top + 20.0);
    let plot_h = plot_bottom - plot_top;
    let plot = ui::rect(plot_left, plot_top, plot_w, plot_h);

    let y_grid = [plot_top, plot_top + plot_h * 0.5, plot_bottom];
    let y_labels = [
        (
            ui::rect(4.0, (y_grid[0] - 8.0).max(plot_top - 6.0), y_label_w, 16.0),
            y_texts[0].clone(),
        ),
        (
            ui::rect(4.0, y_grid[1] - 8.0, y_label_w, 16.0),
            y_texts[1].clone(),
        ),
        (
            ui::rect(
                4.0,
                (y_grid[2] - 8.0).min((height - 18.0).max(0.0)),
                y_label_w,
                16.0,
            ),
            y_texts[2].clone(),
        ),
    ];

    let mean_lbl_w = (measure("Среднее") + 4.0).min((width - plot_left - SWATCH_W - 10.0).max(0.0));
    let legend_mean_x = plot_left;
    let mean_label_rect = ui::rect(legend_mean_x + SWATCH_W + 6.0, 3.0, mean_lbl_w, 16.0);

    let legend_median_x = mean_label_rect.origin.x + mean_label_rect.size.width + 16.0;
    let median_text_x = legend_median_x + SWATCH_W + 6.0;
    let median_lbl_w = (measure("Медиана") + 4.0).min((width - median_text_x - 4.0).max(0.0));
    let median_label_rect = ui::rect(median_text_x, 3.0, median_lbl_w, 16.0);

    let n = points.len();
    let pad_x = if n == 1 {
        0.0
    } else {
        (plot_w * 0.025).clamp(8.0, 14.0).min(plot_w * 0.25)
    };
    let xs: Vec<f64> = if n == 1 {
        vec![plot_left + plot_w * 0.5]
    } else {
        let usable = (plot_w - 2.0 * pad_x).max(1.0);
        (0..n)
            .map(|i| plot_left + pad_x + usable * (i as f64) / ((n - 1) as f64))
            .collect()
    };

    let map_y = |v: f64| -> f64 {
        let half_span = y_max * 0.5 - y_min * 0.5;
        let t = if half_span.is_finite() && half_span > 0.0 {
            let ratio = (v * 0.5 - y_min * 0.5) / half_span;
            if ratio.is_finite() {
                ratio.clamp(0.0, 1.0)
            } else {
                0.0
            }
        } else {
            0.0
        };
        plot_bottom - t * plot_h
    };

    let mut mean_runs = Vec::new();
    let mut median_runs = Vec::new();
    let mut cur_mean = Vec::new();
    let mut cur_median = Vec::new();
    let mut mean_dots = Vec::new();
    let mut median_dots = Vec::new();
    let mut valid_top_y: Vec<Option<f64>> = vec![None; n];

    for (i, p) in points.iter().enumerate() {
        if p.count == 0 {
            flush_run(&mut cur_mean, &mut mean_runs);
            flush_run(&mut cur_median, &mut median_runs);
            continue;
        }
        let mut top_y = f64::INFINITY;
        if p.mean.is_finite() {
            let y = map_y(p.mean);
            let pt = NSPoint::new(xs[i], y);
            mean_dots.push(pt);
            cur_mean.push(pt);
            top_y = top_y.min(y);
        } else {
            flush_run(&mut cur_mean, &mut mean_runs);
        }
        if p.median.is_finite() {
            let y = map_y(p.median);
            let pt = NSPoint::new(xs[i], y);
            median_dots.push(pt);
            cur_median.push(pt);
            top_y = top_y.min(y);
        } else {
            flush_run(&mut cur_median, &mut median_runs);
        }
        if top_y.is_finite() {
            valid_top_y[i] = Some(top_y);
        }
    }
    flush_run(&mut cur_mean, &mut mean_runs);
    flush_run(&mut cur_median, &mut median_runs);

    let mut isolated_stems = Vec::new();
    for (i, top_y) in valid_top_y.iter().enumerate() {
        let Some(top_y) = *top_y else { continue };
        let prev_ok = i > 0 && valid_top_y[i - 1].is_some();
        let next_ok = i + 1 < n && valid_top_y[i + 1].is_some();
        if !prev_ok && !next_ok {
            isolated_stems.push((xs[i], top_y));
        }
    }

    let (x_labels, x_ticks) =
        select_x_labels(points, &xs, plot_left, plot_right, plot_bottom, &measure);

    let slice_top = (plot_top - 4.0).max(0.0);
    let slice_h = (height - slice_top).max(1.0);
    let slices: Vec<Slice> = (0..n)
        .map(|i| {
            let left = if i == 0 {
                plot_left
            } else {
                0.5 * (xs[i - 1] + xs[i])
            };
            let right = if i + 1 == n {
                plot_right
            } else {
                0.5 * (xs[i] + xs[i + 1])
            };
            Slice {
                rect: ui::rect(left, slice_top, (right - left).max(1.0), slice_h),
                tooltip: resolve_tooltip(&points[i], format),
            }
        })
        .collect();

    Some(Layout {
        scene: Scene {
            plot,
            legend_mean_x,
            legend_median_x,
            y_grid,
            x_ticks,
            mean_runs,
            median_runs,
            mean_dots,
            median_dots,
            isolated_stems,
        },
        mean_label_rect,
        median_label_rect,
        y_labels,
        x_labels,
        slices,
        samples,
    })
}

fn flush_run(cur: &mut Vec<NSPoint>, runs: &mut Vec<Vec<NSPoint>>) {
    if cur.len() >= 2 {
        runs.push(std::mem::take(cur));
    } else {
        cur.clear();
    }
}

fn y_bounds(raw_min: f64, raw_max: f64) -> (f64, f64) {
    if raw_min >= 0.0 {
        let top = if raw_max <= 0.0 {
            1.0
        } else {
            nice_ceil(raw_max)
        };
        return (0.0, top);
    }
    if raw_max <= 0.0 {
        return (-nice_ceil(-raw_min), 0.0);
    }
    let half_span = (raw_max * 0.5 - raw_min * 0.5).max(1e-9);
    let step = nice_ceil(half_span);
    let lo_cand = (raw_min / step).floor() * step;
    let lo = if lo_cand.is_finite() {
        lo_cand
    } else {
        raw_min
    };
    let hi_cand = (raw_max / step).ceil() * step;
    let mut hi = if hi_cand.is_finite() {
        hi_cand
    } else {
        raw_max
    };
    if (hi - lo).abs() < f64::EPSILON {
        let next = lo + step;
        hi = if next.is_finite() { next } else { raw_max };
    }
    (lo, hi)
}

fn nice_ceil(v: f64) -> f64 {
    if !v.is_finite() || v <= 0.0 {
        return 1.0;
    }
    const STEPS: [f64; 11] = [1.0, 1.2, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0];
    let exp = 10.0_f64.powf(v.log10().floor());
    let norm = v / exp;
    let step = STEPS
        .iter()
        .copied()
        .find(|&s| s + 1e-9 >= norm)
        .unwrap_or(10.0);
    let candidate = step * exp;
    if candidate.is_finite() {
        candidate.max(v)
    } else {
        v
    }
}

fn select_x_labels(
    points: &[Point],
    xs: &[f64],
    plot_left: f64,
    plot_right: f64,
    plot_bottom: f64,
    measure: &impl Fn(&str) -> f64,
) -> (Vec<XLabel>, Vec<f64>) {
    let n = points.len();
    let label_y = plot_bottom + 8.0;
    let plot_w = (plot_right - plot_left).max(1.0);

    let max_label_w = plot_w.min(96.0);
    let min_label_w = 24.0_f64.min(max_label_w);
    let widths: Vec<f64> = points
        .iter()
        .map(|p| (measure(&p.label) + 4.0).clamp(min_label_w, max_label_w))
        .collect();

    let slot = |i: usize| -> (f64, f64, Align) {
        let w = widths[i];
        if n == 1 {
            let l = (xs[0] - w * 0.5).clamp(plot_left, (plot_right - w).max(plot_left));
            (l, (l + w).min(plot_right), Align::Center)
        } else if i == 0 {
            (plot_left, (plot_left + w).min(plot_right), Align::Left)
        } else if i + 1 == n {
            let l = (plot_right - w).max(plot_left);
            (l, plot_right, Align::Right)
        } else {
            let l = (xs[i] - w * 0.5).clamp(plot_left, (plot_right - w).max(plot_left));
            (l, (l + w).min(plot_right), Align::Center)
        }
    };

    let mut chosen = Vec::new();
    if n == 1 {
        if !points[0].label.is_empty() {
            chosen.push(0);
        }
    } else {
        let (_, first_r, _) = slot(0);
        let (last_l, _, _) = slot(n - 1);
        let show_first = !points[0].label.is_empty();
        let show_last =
            !points[n - 1].label.is_empty() && (!show_first || first_r + X_LABEL_GAP <= last_l);

        // Find the smallest uniform stride whose labels never collide.
        let step = (1..=n)
            .find(|&s| {
                let mut prev_r: Option<f64> = None;
                let mut idx = 0;
                while idx < n - 1 {
                    if !points[idx].label.is_empty() {
                        let (l, r, _) = slot(idx);
                        if prev_r.is_some_and(|pr| pr + X_LABEL_GAP > l) {
                            return false;
                        }
                        prev_r = Some(r);
                    }
                    idx += s;
                }
                true
            })
            .unwrap_or(n);

        let mut prev_r: Option<f64> = None;
        let mut idx = 0;
        while idx < n - 1 {
            if !points[idx].label.is_empty() {
                let (l, r, _) = slot(idx);
                let fits_prev = prev_r.is_none_or(|pr| pr + X_LABEL_GAP <= l);
                let fits_last = !show_last || r + X_LABEL_GAP <= last_l;
                if fits_prev && fits_last {
                    chosen.push(idx);
                    prev_r = Some(r);
                }
            }
            idx += step;
        }
        if show_last && prev_r.is_none_or(|pr| pr + X_LABEL_GAP <= last_l) {
            chosen.push(n - 1);
        }
    }

    let labels = chosen
        .iter()
        .map(|&i| {
            let (l, r, align) = slot(i);
            XLabel {
                rect: ui::rect(l, label_y, (r - l).max(0.0), 16.0),
                text: points[i].label.clone(),
                align,
            }
        })
        .collect();
    let ticks = chosen.into_iter().map(|i| xs[i]).collect();
    (labels, ticks)
}

fn resolve_tooltip(point: &Point, format: fn(f64) -> String) -> String {
    if !point.tooltip.trim().is_empty() {
        return point.tooltip.clone();
    }
    if point.count == 0 {
        return if point.label.is_empty() {
            "Нет данных".into()
        } else {
            format!("{} · Нет данных", point.label)
        };
    }
    let mean_s = if point.mean.is_finite() {
        format(point.mean)
    } else {
        "—".into()
    };
    let median_s = if point.median.is_finite() {
        format(point.median)
    } else {
        "—".into()
    };
    let body = format!("Среднее: {mean_s}, Медиана: {median_s}");
    if point.label.is_empty() {
        body
    } else {
        format!("{} · {body}", point.label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(v: f64) -> String {
        format!("{v:.1}")
    }

    fn approx_width(s: &str) -> f64 {
        s.chars().count() as f64 * 6.8 + 4.0
    }

    fn pt(label: &str, count: usize, mean: f64, median: f64) -> Point {
        Point {
            label: label.into(),
            tooltip: format!("{label}: mean={mean}, median={median}, n={count}"),
            count,
            mean,
            median,
        }
    }

    #[test]
    fn empty_and_zero_sample_series_produce_no_layout() {
        assert!(compute_layout(600.0, 200.0, &[], fmt, approx_width).is_none());

        let only_gaps = [pt("01.12", 0, 0.0, 0.0), pt("02.12", 0, 10.0, 5.0)];
        assert!(compute_layout(600.0, 200.0, &only_gaps, fmt, approx_width).is_none());

        let non_finite = [pt("01.12", 2, f64::NAN, f64::INFINITY)];
        assert!(compute_layout(600.0, 200.0, &non_finite, fmt, approx_width).is_none());
    }

    #[test]
    fn single_zero_point_renders_on_baseline_with_stem_and_full_slice() {
        let points = [pt("08.12", 3, 0.0, 0.0)];
        let layout = compute_layout(546.0, 188.0, &points, fmt, approx_width).unwrap();

        assert_eq!(layout.samples, 1);
        assert!(layout.scene.mean_runs.is_empty());
        assert!(layout.scene.median_runs.is_empty());
        assert_eq!(layout.scene.mean_dots.len(), 1);
        assert_eq!(layout.scene.median_dots.len(), 1);
        assert_eq!(layout.scene.isolated_stems.len(), 1);

        let bottom = layout.scene.plot.origin.y + layout.scene.plot.size.height;
        assert!((layout.scene.mean_dots[0].y - bottom).abs() < 1e-6);
        assert_eq!(layout.scene.mean_dots[0], layout.scene.median_dots[0]);
        assert_eq!(layout.slices.len(), 1);
        assert!((layout.slices[0].rect.size.width - layout.scene.plot.size.width).abs() < 1e-6);
    }

    #[test]
    fn gaps_break_lines_and_anchor_isolated_points() {
        let points = [
            pt("01.12", 2, 10.0, 8.0),
            pt("02.12", 4, 20.0, 15.0),
            pt("03.12", 0, 99.0, 99.0),
            pt("04.12", 1, 12.0, 12.0),
            pt("05.12", 0, 0.0, 0.0),
            pt("06.12", 3, 30.0, 25.0),
            pt("07.12", 2, 18.0, 18.0),
        ];
        let layout = compute_layout(640.0, 200.0, &points, fmt, approx_width).unwrap();

        assert_eq!(layout.samples, 5);
        assert_eq!(layout.scene.mean_runs.len(), 2);
        assert_eq!(layout.scene.mean_runs[0].len(), 2);
        assert_eq!(layout.scene.mean_runs[1].len(), 2);
        assert_eq!(layout.scene.median_runs.len(), 2);
        assert_eq!(layout.scene.mean_dots.len(), 5);
        assert_eq!(layout.scene.median_dots.len(), 5);
        assert_eq!(layout.scene.isolated_stems.len(), 1);
        assert_eq!(layout.slices.len(), points.len());

        // Higher value (30.0 at index 5) has smaller flipped Y than lower value (10.0 at index 0).
        assert!(layout.scene.mean_dots[3].y < layout.scene.mean_dots[0].y);
    }

    #[test]
    fn dense_31_points_keep_non_overlapping_labels_and_contiguous_slices_across_bounds() {
        let points: Vec<Point> = (1..=31)
            .map(|d| {
                pt(
                    &format!("{d:02}.12"),
                    d % 4,
                    d as f64 * 40_000.0,
                    d as f64 * 35_000.0,
                )
            })
            .collect();

        for (w, h) in [(546.0, 188.0), (840.0, 210.0), (1200.0, 226.0)] {
            let layout = compute_layout(
                w,
                h,
                &points,
                |v| format!("{:.1} млн", v / 1e6),
                approx_width,
            )
            .unwrap();
            let plot_left = layout.scene.plot.origin.x;
            let plot_right = plot_left + layout.scene.plot.size.width;

            // Legend fits inside frame above the plot.
            assert!(layout.mean_label_rect.origin.x >= plot_left);
            assert!(layout.median_label_rect.origin.x + layout.median_label_rect.size.width <= w);
            assert!(
                layout.mean_label_rect.origin.y + layout.mean_label_rect.size.height
                    < layout.scene.plot.origin.y
            );

            // X labels include endpoints, stay within plot bounds, and never overlap.
            assert_eq!(layout.x_labels.first().unwrap().text, "01.12");
            assert_eq!(layout.x_labels.last().unwrap().text, "31.12");
            for pair in layout.x_labels.windows(2) {
                let prev_right = pair[0].rect.origin.x + pair[0].rect.size.width;
                assert!(prev_right + X_LABEL_GAP <= pair[1].rect.origin.x + 1e-6);
            }
            for label in &layout.x_labels {
                assert!(label.rect.origin.x >= plot_left - 1e-6);
                assert!(label.rect.origin.x + label.rect.size.width <= plot_right + 1e-6);
                assert!(label.rect.origin.y + label.rect.size.height <= h + 1e-6);
            }

            // Hover slices cover every interval contiguously across [plot_left, plot_right].
            assert_eq!(layout.slices.len(), 31);
            assert!((layout.slices[0].rect.origin.x - plot_left).abs() < 1e-6);
            for pair in layout.slices.windows(2) {
                let end = pair[0].rect.origin.x + pair[0].rect.size.width;
                assert!((end - pair[1].rect.origin.x).abs() < 1e-6);
            }
            let last = layout.slices.last().unwrap();
            assert!(((last.rect.origin.x + last.rect.size.width) - plot_right).abs() < 1e-6);
        }
    }

    #[test]
    fn fallback_tooltips_and_negative_bounds_stay_finite() {
        let points = [
            Point {
                label: "01.12".into(),
                tooltip: String::new(),
                count: 0,
                mean: 0.0,
                median: 0.0,
            },
            Point {
                label: "02.12".into(),
                tooltip: "   ".into(),
                count: 2,
                mean: -12.5,
                median: 7.5,
            },
        ];
        let layout = compute_layout(546.0, 188.0, &points, fmt, approx_width).unwrap();
        assert_eq!(layout.slices[0].tooltip, "01.12 · Нет данных");
        assert_eq!(
            layout.slices[1].tooltip,
            "02.12 · Среднее: -12.5, Медиана: 7.5"
        );
        assert!(layout.scene.mean_dots[0].y > layout.scene.median_dots[0].y);
    }

    #[test]
    fn narrow_frame_and_extreme_opposite_sign_values_stay_panic_free_and_finite() {
        let narrow = [pt("01.12", 1, 10.0, 10.0)];
        let layout = compute_layout(80.0, 200.0, &narrow, fmt, approx_width).unwrap();
        assert!(layout.scene.mean_dots[0].x.is_finite());
        assert!(layout.scene.mean_dots[0].y.is_finite());

        for extreme in [
            [pt("01.12", 1, -1.0e308, 1.0e308)],
            [pt("01.12", 1, -1.0, 1.7e308)],
        ] {
            let layout = compute_layout(600.0, 200.0, &extreme, fmt, approx_width).unwrap();
            assert!(layout.scene.mean_dots[0].y.is_finite());
            assert!(layout.scene.median_dots[0].y.is_finite());
            assert!(layout.scene.mean_dots[0].y > layout.scene.median_dots[0].y);
            assert!(
                layout
                    .y_labels
                    .iter()
                    .all(|(_, s)| !s.contains("inf") && !s.contains("NaN"))
            );
        }
    }
}
