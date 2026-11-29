//! The Home screen's chart: one bar a day, hand drawn on `rune` elements.
//!
//! A port of `src/components/Charts.tsx`'s `Trend` onto elements rather than SVG paths: the app
//! still adds no chart library, and a bar is a box a headless test can measure. The CSS drew a
//! line of light over an amber haze; a bar per day reads better at the sizes the panel has and
//! costs one element instead of a path, a gradient and a blur.

use rune::{Align, El, col, el, row, text};

use crate::theme::{Tokens, radius, space, text as type_};

/// The height of the plot area, in points, above the day labels.
pub const PLOT_H: f32 = 96.0;

/// One column: a bar and the day it counts.
pub struct Bar {
    /// The date, already formatted for its language.
    pub label: String,
    pub value: u32,
    /// What the bar shows as a sentence, for assistive technology and a test.
    pub detail: String,
}

/// A bar chart of at most fourteen days, oldest on the left, with the value of the tallest day
/// standing in for the whole plot's height.
pub fn bar_chart(t: Tokens, key: &'static str, label: &str, bars: &[Bar]) -> El {
    let tallest = bars.iter().map(|bar| bar.value).max().unwrap_or(0).max(1);
    let count = bars.len().max(1);
    let width = 100.0 / count as f32;
    let mut columns = row()
        .key("plot")
        .w_full()
        .h(PLOT_H + 16.0)
        .items_end()
        .gap(3.0);
    for (index, bar) in bars.iter().enumerate() {
        let fraction = bar.value as f32 / tallest as f32;
        // A day with a dictation keeps a visible stub; a day with none keeps only the baseline.
        let height = if bar.value == 0 {
            2.0
        } else {
            6.0 + fraction * (PLOT_H - 6.0)
        };
        let mut column = col()
            .key(format!("bar-{index}"))
            .w_frac(width / 100.0)
            .min_w(0.0)
            .h(PLOT_H + 16.0)
            .justify_end()
            .items_center()
            .gap(space::S1)
            .child(
                el().key("bar")
                    .w_full()
                    .h(height)
                    .radius(radius::SM)
                    .fill(if bar.value == 0 { t.fill } else { t.accent })
                    .border(
                        1.0,
                        if bar.value == 0 {
                            t.hairline
                        } else {
                            t.accent_line
                        },
                    ),
            );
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
        .gap(space::S2)
        .child(columns)
        .child(
            row().key("bar-details").w_full().gap(space::S2).child(
                text(
                    bars.iter()
                        .map(|bar| bar.detail.clone())
                        .collect::<Vec<_>>()
                        .join(", "),
                )
                .key("bar-detail-text")
                .font(type_::CAPTION)
                .color(t.ink3)
                .wrap()
                .max_w(480.0)
                .a11y_hidden(),
            ),
        )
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
