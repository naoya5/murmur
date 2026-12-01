//! The Home screen's charts: the 14-day smooth trend spline and the 20-week activity heatmap,
//! matching the original React `src/components/Charts.tsx` hand-drawn visuals on `rune` canvases.

use chrono::{Datelike, NaiveDate};
use murmur_core::metrics::DayPoint;
use rune::{Align, Color, El, LineCap, Path, Shape, canvas, col, el, row, text};

use crate::theme::{Tokens, rgb, space, text as type_};

/// The height of the plot area, in points, above the day labels.
pub const PLOT_H: f32 = 132.0;

/// The diameter of the trend's glowing dot, in points.
const DOT: f32 = 14.0;

/// The space between the dot and its tip, and the tip's height, in points.
const TIP_GAP: f32 = 6.0;
const TIP_H: f32 = 40.0;

/// A row that holds `child` at `fraction` (0..1) of the free space across it.
fn at_fraction(fraction: f32, child: El) -> El {
    let fraction = fraction.clamp(0.0, 1.0);
    row()
        .child(el().grow(fraction))
        .child(child)
        .child(el().grow(1.0 - fraction))
}

/// One column: a bar and the day it counts.
pub struct Bar {
    /// The date, already formatted for its language.
    pub label: String,
    pub value: u32,
    /// What the bar shows as a sentence, for assistive technology and a test.
    pub detail: String,
}

/// Smooth monotone-ish cubic spline over the last 14 days, with an amber haze underneath and
/// an interactive glowing dot + glass tooltip on the hovered day (or the latest day at rest),
/// matching `Trend` in `src/components/Charts.tsx`.
pub fn trend_chart<S: 'static>(
    t: Tokens,
    key: &'static str,
    label: &str,
    bars: &[Bar],
    hovered: Option<usize>,
    on_hover: impl Fn(&mut S, Option<usize>) + Clone + 'static,
) -> El {
    let vw = 480.0_f32;
    let vh = PLOT_H;
    let pad_top = 16.0_f32;
    let pad_bottom = 6.0_f32;
    let pad_x = 8.0_f32;
    let n = bars.len();
    let active_idx = hovered
        .unwrap_or_else(|| n.saturating_sub(1))
        .min(n.saturating_sub(1));

    let mut shape = Shape::new().view_box(vw, vh);
    let mut tip: Option<(f32, f32, u32, String)> = None;
    if n > 0 {
        let max = bars.iter().map(|b| b.value).max().unwrap_or(0).max(1) as f32;
        let span = (vw - pad_x * 2.0).max(1.0);
        let x_at = |i: usize| -> f32 {
            if n == 1 {
                vw * 0.5
            } else {
                pad_x + (i as f32 / (n - 1) as f32) * span
            }
        };
        let y_at =
            |v: u32| -> f32 { pad_top + (1.0 - v as f32 / max) * (vh - pad_top - pad_bottom) };

        let xs: Vec<f32> = (0..n).map(x_at).collect();
        let ys: Vec<f32> = bars.iter().map(|b| y_at(b.value)).collect();

        // Subtle horizontal mid-line and baseline.
        let mid_y = (pad_top + vh - pad_bottom) * 0.5;
        shape = shape
            .stroke(
                vec![[pad_x, mid_y], [vw - pad_x, mid_y]],
                1.0,
                rgb(255, 238, 220, 0.05),
            )
            .stroke(
                vec![[pad_x, vh - pad_bottom], [vw - pad_x, vh - pad_bottom]],
                1.0,
                rgb(255, 238, 220, 0.08),
            );

        // Smooth cubic path (tension 0.22, vertically clamped so curves never dip below baseline).
        let clamp_y = |y: f32| y.clamp(pad_top, vh - pad_bottom);
        let mut line = Path::new().move_to([xs[0], ys[0]]);
        let mut area = Path::new().move_to([xs[0], ys[0]]);
        for i in 0..n.saturating_sub(1) {
            let x0 = xs[i.saturating_sub(1)];
            let y0 = ys[i.saturating_sub(1)];
            let x1 = xs[i];
            let y1 = ys[i];
            let x2 = xs[i + 1];
            let y2 = ys[i + 1];
            let x3 = xs[(i + 2).min(n - 1)];
            let y3 = ys[(i + 2).min(n - 1)];
            let tension = 0.22;
            let c1 = [x1 + (x2 - x0) * tension, clamp_y(y1 + (y2 - y0) * tension)];
            let c2 = [x2 - (x3 - x1) * tension, clamp_y(y2 - (y3 - y1) * tension)];
            line = line.cubic_to(c1, c2, [x2, y2]);
            area = area.cubic_to(c1, c2, [x2, y2]);
        }
        area = area
            .line_to([xs[n - 1], vh - pad_bottom])
            .line_to([xs[0], vh - pad_bottom])
            .close();

        // Layered warm amber haze under the curve + luminous ember line.
        shape = shape
            .fill_path(&area, rgb(255, 148, 60, 0.14))
            .stroke_path(&line, 4.0, LineCap::Round, rgb(255, 148, 60, 0.22))
            .stroke_path(&line, 1.8, LineCap::Round, rgb(255, 236, 214, 0.92));

        // Active (hovered or latest) day indicator: a vertical line here, and the glowing dot as
        // an element over the canvas. The view box stretches only across, so a dot drawn in it
        // would come out as a wide oval.
        let ax = xs[active_idx];
        let ay = ys[active_idx];
        shape = shape.stroke(
            vec![[ax, ay + 5.0], [ax, vh - pad_bottom]],
            1.0,
            rgb(255, 196, 138, 0.26),
        );

        if let Some(bar) = bars.get(active_idx) {
            tip = Some((ax / vw, ay, bar.value, bar.label.clone()));
        }
    }

    let first_label = bars.first().map(|b| b.label.clone()).unwrap_or_default();
    let mid_label = bars
        .get(n / 2)
        .filter(|_| n > 2)
        .map(|b| b.label.clone())
        .unwrap_or_default();
    let last_label = bars
        .last()
        .filter(|_| n > 1)
        .map(|b| b.label.clone())
        .unwrap_or_default();

    let mut axis = row()
        .key("plot-axis")
        .w_full()
        .justify_between()
        .px(4.0)
        .child(
            text(first_label)
                .key("axis-first")
                .font(type_::CAPTION)
                .color(t.ink3)
                .a11y_hidden(),
        );
    if !mid_label.is_empty() {
        axis = axis.child(
            text(mid_label)
                .key("axis-mid")
                .font(type_::CAPTION)
                .color(t.ink3)
                .a11y_hidden(),
        );
    }
    if !last_label.is_empty() {
        axis = axis.child(
            text(last_label)
                .key("axis-last")
                .font(type_::CAPTION)
                .color(t.ink3)
                .a11y_hidden(),
        );
    }

    let on_move = on_hover.clone();
    let on_leave = on_hover;
    let mut plot_box = el()
        .key("trend-host")
        .w_full()
        .h(PLOT_H)
        .on_pointer_move_local(move |state: &mut S, ev: rune::PointerEvent, _tx| {
            if n == 0 || ev.w <= 1.0 {
                return;
            }
            let ratio = ((ev.x - pad_x) / (ev.w - pad_x * 2.0).max(1.0)).clamp(0.0, 1.0);
            let idx = (ratio * (n - 1) as f32).round() as usize;
            on_move(state, Some(idx.min(n - 1)));
        })
        .on_hover_change(move |state: &mut S, inside: bool, _tx| {
            if !inside {
                on_leave(state, None);
            }
        })
        .child(canvas(shape).key("trend-canvas").w_full().h(PLOT_H));

    // Floating glass tooltip for the active day (value + date), mirroring `Charts.tsx`.
    if let Some((x_frac, ay, value, date_label)) = tip {
        let tip_card = col()
            .key("trend-tip")
            .px(8.0)
            .py(4.0)
            .items_center()
            .radius(8.0)
            .fill(t.glass_solid)
            .border(1.0, t.glass_edge)
            .child(
                text(value.to_string())
                    .font(type_::NUMERIC_SMALL)
                    .color(t.ink)
                    .a11y_hidden(),
            )
            .child(
                text(date_label)
                    .font(type_::CAPTION)
                    .color(t.ink3)
                    .a11y_hidden(),
            )
            .a11y_hidden();
        // The tip sits beside the dot on the side with more room, centred on it, so it never
        // covers the line that runs into the dot.
        let side = DOT + TIP_GAP;
        let (left, right) = if x_frac > 0.5 {
            (None, Some(side))
        } else {
            (Some(side), None)
        };
        let dot = el()
            .key("trend-dot")
            .w(DOT)
            .h(DOT)
            .radius(DOT * 0.5)
            .fill(rgb(255, 148, 60, 0.30))
            .items_center()
            .justify_center()
            .child(
                el().w(DOT * 0.5)
                    .h(DOT * 0.5)
                    .radius(DOT * 0.25)
                    .fill(t.accent_hi),
            )
            .child(tip_card.pin(left, Some(DOT * 0.5 - TIP_H * 0.5), right, None))
            .a11y_hidden();
        // The plot's width is known only after layout, so the dot sits in a row split by two
        // growing spacers in the ratio `x_frac : 1 - x_frac`. The row is widened by half a dot on
        // each side, which puts the dot's centre on the point exactly.
        plot_box = plot_box.child(at_fraction(x_frac, dot).pin(
            Some(-DOT * 0.5),
            Some(ay - DOT * 0.5),
            Some(-DOT * 0.5),
            None,
        ));
    }

    col()
        .key(key)
        .role("img")
        .label(label.to_owned())
        .w_full()
        .gap(space::S1)
        .child(plot_box)
        .child(axis)
}

/// 20-week activity heatmap (up to 140 days, 20 columns of 7 rows, Sunday on top), matching
/// `Heatmap` in `src/components/Charts.tsx`.
pub fn heatmap(t: Tokens, key: &'static str, label: &str, days: &[DayPoint], ja: bool) -> El {
    let cell = 16.0_f32;
    let gap = 4.0_f32;
    let step = cell + gap;
    let offset = days
        .first()
        .and_then(|d| NaiveDate::parse_from_str(&d.date, "%Y-%m-%d").ok())
        .map(|d| d.weekday().num_days_from_sunday() as usize)
        .unwrap_or(0);
    let col_count = (days.len() + offset).div_ceil(7).max(1);
    let max = days.iter().map(|d| d.sessions).max().unwrap_or(0);

    // Collect month labels positioned by week column.
    let mut months: Vec<(usize, String)> = Vec::new();
    let mut last_month: Option<u32> = None;
    for (i, d) in days.iter().enumerate() {
        let Ok(date) = NaiveDate::parse_from_str(&d.date, "%Y-%m-%d") else {
            continue;
        };
        let col_idx = (i + offset) / 7;
        if last_month != Some(date.month()) && date.day() <= 7 {
            last_month = Some(date.month());
            let far_enough = months
                .last()
                .map(|(prev_col, _)| col_idx.saturating_sub(*prev_col) > 2)
                .unwrap_or(true);
            if far_enough {
                let text_label = if ja {
                    format!("{}月", date.month())
                } else {
                    match date.month() {
                        1 => "Jan",
                        2 => "Feb",
                        3 => "Mar",
                        4 => "Apr",
                        5 => "May",
                        6 => "Jun",
                        7 => "Jul",
                        8 => "Aug",
                        9 => "Sep",
                        10 => "Oct",
                        11 => "Nov",
                        _ => "Dec",
                    }
                    .to_owned()
                };
                months.push((col_idx, text_label));
            }
        }
    }

    let grid_w = (col_count as f32 * step - gap).max(cell);
    let mut month_row = el().key("heatmap-months").w(grid_w).h(18.0);
    for (col_idx, m_label) in months {
        month_row = month_row.child(
            text(m_label)
                .font(type_::SMALL)
                .color(t.ink3)
                .absolute(col_idx as f32 * step, 0.0)
                .a11y_hidden(),
        );
    }

    let grid_h = 7.0 * step - gap;
    let mut shape = Shape::new().view_box(grid_w, grid_h);
    for (i, d) in days.iter().enumerate() {
        let col_idx = (i + offset) / 7;
        let row_idx = (i + offset) % 7;
        let level = if d.sessions == 0 || max == 0 {
            0
        } else {
            (((d.sessions as f32 / max as f32) * 4.0).ceil() as u32).clamp(1, 4)
        };
        let color: Color = match level {
            0 => rgb(255, 240, 225, 0.045),
            1 => rgb(255, 157, 77, 0.24),
            2 => rgb(255, 157, 77, 0.48),
            3 => rgb(255, 168, 92, 0.74),
            _ => rgb(255, 196, 138, 0.96),
        };
        shape = shape.rounded_rect(
            [col_idx as f32 * step, row_idx as f32 * step, cell, cell],
            3.0,
            color,
        );
    }

    col()
        .key(key)
        .role("img")
        .label(label.to_owned())
        .w_full()
        .items_center()
        .gap(space::S1)
        .child(month_row)
        .child(canvas(shape).key("heatmap-canvas").size(grid_w, grid_h))
}

/// A bar chart of at most fourteen days, oldest on the left, with the value of the tallest day
/// standing in for the whole plot's height.
pub fn bar_chart(t: Tokens, key: &'static str, label: &str, bars: &[Bar]) -> El {
    let tallest = bars.iter().map(|bar| bar.value).max().unwrap_or(0).max(1);
    let mut columns = row()
        .key("plot")
        .w_full()
        .h(PLOT_H + 20.0)
        .items_end()
        .gap(4.0);
    for (index, bar) in bars.iter().enumerate() {
        let fraction = bar.value as f32 / tallest as f32;
        // A day with a dictation keeps a visible stub; a day with none keeps only the baseline.
        let height = if bar.value == 0 {
            2.0
        } else {
            6.0 + fraction * (PLOT_H - 6.0)
        };
        let mut bar_el = el().key("bar").w_full().h(height).radius(4.0);
        if bar.value == 0 {
            bar_el = bar_el.fill(t.fill).border(1.0, t.hairline);
        } else {
            bar_el = bar_el
                .gradient(t.accent_hi, t.accent_lo)
                .border(1.0, t.accent_line);
        }
        let mut column = col()
            .key(format!("bar-{index}"))
            .grow(1.0)
            .min_w(0.0)
            .h(PLOT_H + 20.0)
            .justify_end()
            .items_center()
            .gap(space::S1)
            .child(bar_el);
        // Only the first, the middle and the last day carry a label: fourteen would collide.
        let labelled = index == 0 || index + 1 == bars.len() || index == bars.len() / 2;
        column = column.child(
            text(if labelled {
                bar.label.clone()
            } else {
                String::new()
            })
            .key("bar-label")
            .font(type_::CAPTION)
            .color(t.ink3)
            .align(Align::Center)
            .a11y_hidden(),
        );
        columns = columns.child(column);
    }
    col()
        .key(key)
        .role("img")
        .label(label.to_owned())
        .w_full()
        .child(columns)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    struct Screen {
        bars: Vec<Bar>,
    }

    fn view(screen: &Screen, _cx: &mut rune::Cx<Screen>) -> El {
        let t = Tokens::dark();
        col()
            .key("root")
            .w_full()
            .h_full()
            .padding(16.0)
            .child(bar_chart(
                t,
                "chart",
                "Last 14 days, dictations per day",
                &screen.bars,
            ))
    }

    fn bars() -> Vec<Bar> {
        (0..14)
            .map(|index| Bar {
                label: format!("3/{}", index + 1),
                value: index as u32,
                detail: format!("3/{}: {}", index + 1, index),
            })
            .collect()
    }

    #[test]
    fn a_bar_chart_draws_one_bar_a_day_and_labels_three_of_them() {
        let mut rt = Runtime::new(
            Screen { bars: bars() },
            view,
            (620.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let elements = rt.elements();
        let bars = elements
            .iter()
            .filter(|element| element.key.as_deref() == Some("bar"))
            .count();
        assert_eq!(bars, 14, "every day has a bar");
        let labels: Vec<String> = elements
            .iter()
            .filter(|element| element.key.as_deref() == Some("bar-label"))
            .filter_map(|element| element.text.clone())
            .filter(|label| !label.is_empty())
            .collect();
        assert_eq!(
            labels,
            vec!["3/1", "3/8", "3/14"],
            "first, middle and last only"
        );
    }

    #[test]
    fn an_empty_chart_is_all_baseline() {
        let bars = vec![Bar {
            label: "3/1".to_owned(),
            value: 0,
            detail: "3/1: 0".to_owned(),
        }];
        let mut rt = Runtime::new(Screen { bars }, view, (620.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(
            rt.find("bar-0").is_some(),
            "a quiet day still draws its column"
        );
    }
}
