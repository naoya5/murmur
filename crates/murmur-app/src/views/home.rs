//! Home: the time speaking saved, the last two weeks, the totals behind them and the newest
//! transcripts.
//!
//! A port of `src/views/Home.tsx`. The hero card carries the saved time and one bar a day for the
//! last fortnight; the grid under it carries the running totals, the speaking rate, the median
//! latency and the streak; the panel at the bottom previews the three newest transcripts, each
//! with the one click that copies it. The React screen also drew a 20 week heatmap; the bar chart
//! already answers "how much, lately", so the heatmap is not ported (noted in the phase report).

use murmur_core::Language;
use murmur_core::metrics::Dashboard;
use rune::{El, ScrollSpec, col, row, text};

use crate::format::{duration_parts, format_duration, format_number, format_when};
use crate::main_window::Main;
use crate::theme::{Tokens, radius, space, text as type_};
use crate::ui::{self, Bar};

/// The Home screen.
pub fn view(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let hotkey = crate::hotkey::display_accelerator(&main.settings().hotkey);
    let screen = col()
        .key("screen-home")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S4)
        .child(ui::view_header(
            t,
            s.home.title.to_owned(),
            Some(ui::status_pill(t, std::slice::from_ref(&hotkey))),
        ));
    let Some(snapshot) = main.snapshot() else {
        return screen.child(
            text(s.common.loading.to_owned())
                .key("home-loading")
                .font(type_::SMALL)
                .color(t.ink3),
        );
    };
    if let Some(error) = &snapshot.error {
        return screen.child(
            ui::padded_panel(t)
                .child(
                    text(s.home.load_error.to_owned())
                        .key("home-error")
                        .font(type_::BODY)
                        .color(t.ink2),
                )
                .child(
                    text(error.clone())
                        .key("home-error-detail")
                        .font(type_::SMALL)
                        .color(t.ink3)
                        .selectable(true),
                ),
        );
    }
    let Some(dashboard) = &snapshot.dashboard else {
        return screen.child(
            text(s.common.loading.to_owned())
                .key("home-loading")
                .font(type_::SMALL)
                .color(t.ink3),
        );
    };
    if dashboard.total_sessions == 0 {
        return screen.child(ui::padded_panel(t).child(ui::empty_state(
            t,
            s.home.empty_title.to_owned(),
            Some(&s.home_empty_body(&hotkey)),
        )));
    }
    screen.child(
        col()
            .key("home-body")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(space::S4)
            .scroll(ScrollSpec::default())
            .child(hero(t, main, dashboard))
            .child(totals(t, main, dashboard))
            .child(activity(t, main, dashboard))
            .child(recent(t, main)),
    )
}

/// The newest few transcripts, each with the copy that is the reason to look at them.
fn recent(t: Tokens, main: &Main) -> El {
    let s = main.t();
    let Some(snapshot) = main.snapshot() else {
        return col().key("home-recent").w_full();
    };
    if snapshot.recent.is_empty() {
        return col().key("home-recent").w_full();
    }
    let ja_locale = s.locale.tight();
    // A failed dictation has nothing to copy, so it is left out of the preview.
    let rows: Vec<El> = snapshot
        .recent
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let body = entry.text.clone()?;
            let copy = body.clone();
            let mut line = row()
                .key("home-recent-line")
                .w_full()
                .items_center()
                .gap(space::S3);
            if let Some(language) = entry.language {
                line = line.child(ui::lang_badge(
                    t,
                    language == Language::Ja,
                    s.language_name(language),
                ));
            }
            line = line
                .child(
                    text(format_when(entry.created_at_ms, ja_locale))
                        .key("home-recent-when")
                        .font(type_::NUMERIC_SMALL)
                        .color(t.ink3),
                )
                .child(
                    text(body)
                        .key("home-recent-text")
                        .grow(1.0)
                        .min_w(0.0)
                        .font(type_::BODY)
                        .color(t.ink)
                        .wrap()
                        .max_lines(2),
                )
                .child(ui::icon_button(
                    t,
                    format!("home-recent-copy-{index}"),
                    "⧉",
                    s.common.copy,
                    copy.is_empty(),
                    move |main: &mut Main| main.copy(&copy),
                ));
            Some(
                col()
                    .key(format!("home-recent-{index}"))
                    .w_full()
                    .padding(space::S3)
                    .child(line),
            )
        })
        .collect();
    if rows.is_empty() {
        return col().key("home-recent").w_full();
    }
    col()
        .key("home-recent")
        .w_full()
        .gap(space::S1)
        .child(
            row()
                .key("home-recent-head")
                .w_full()
                .items_center()
                .justify_between()
                .child(ui::section_header(t, s.home.recent.to_owned()))
                .child(ui::button(
                    t,
                    "home-recent-all",
                    s.home.recent_all,
                    false,
                    false,
                    |main: &mut Main| main.set_tab(crate::main_window::Tab::History),
                )),
        )
        .child(ui::panel(t).children(rows))
}

/// The hero card: the saved time, today's count and the last fortnight's bars.
fn hero(t: Tokens, main: &Main, dashboard: &Dashboard) -> El {
    let s = main.t();
    let mut numbers = row().key("hero-value").items_end().gap(space::S1);
    for part in duration_parts(dashboard.saved_ms, s) {
        numbers = numbers.child(
            text(part.value)
                .key(format!("hero-number-{}", part.unit))
                .font(type_::DISPLAY)
                .color(t.ink),
        );
        numbers = numbers.child(
            text(part.unit.to_owned())
                .key(format!("hero-unit-{}", part.unit))
                .font(type_::LEAD)
                .color(t.ink2),
        );
    }
    let summary = col()
        .key("hero-summary")
        .w_full()
        .gap(space::S2)
        .child(
            row()
                .key("hero-head")
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    text(s.home.time_saved.to_owned())
                        .key("hero-label")
                        .font(type_::SMALL)
                        .color(t.ink2),
                )
                .child(ui::badge(
                    t,
                    "hero-today",
                    s.today(dashboard.today_sessions),
                    crate::theme::Tone::Accent,
                )),
        )
        .child(numbers)
        .child(
            text(s.time_saved_sub(
                &format_duration(dashboard.total_speech_ms, s),
                &format_duration(dashboard.typing_ms, s),
            ))
            .key("hero-sub")
            .font(type_::SMALL)
            .color(t.ink3)
            .wrap(),
        );
    let chart = col()
        .key("hero-chart")
        .w_full()
        .gap(space::S2)
        .padding(space::S4)
        .radius(radius::CARD)
        .fill(t.well)
        .border(1.0, t.hairline)
        .child(
            row()
                .key("chart-head")
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    text(s.home.last_14.to_owned())
                        .key("chart-title")
                        .font(type_::SMALL)
                        .color(t.ink)
                        .a11y_hidden(),
                )
                .child(
                    text(s.home.per_day.to_owned())
                        .key("chart-meta")
                        .font(type_::CAPTION)
                        .color(t.ink3)
                        .a11y_hidden(),
                ),
        )
        .child(ui::trend_chart(
            t,
            "home-chart",
            &format!("{}, {}", s.home.last_14, s.home.per_day),
            &bars(dashboard),
            main.home_hover,
            |main: &mut Main, idx: Option<usize>| main.home_hover = idx,
        ));
    col()
        .key("hero")
        .w_full()
        .gap(space::S4)
        .padding(space::S5)
        .fill(t.card())
        .radius(radius::CARD)
        .border(1.0, t.card_border())
        .shadow(1.0, 2.0, t.shadow)
        .child(summary)
        .child(chart)
}

/// The bars the chart draws: one a day, oldest first.
fn bars(dashboard: &Dashboard) -> Vec<Bar> {
    dashboard
        .last_14_days
        .iter()
        .map(|point| Bar {
            label: short_day(&point.date),
            value: point.sessions,
            detail: format!("{}: {}", short_day(&point.date), point.sessions),
        })
        .collect()
}

/// "2026-03-04" reads as "3/4".
fn short_day(date: &str) -> String {
    let mut parts = date.split('-');
    let _year = parts.next();
    match (parts.next(), parts.next()) {
        (Some(month), Some(day)) => {
            let month: u32 = month.parse().unwrap_or(1);
            let day: u32 = day.parse().unwrap_or(1);
            format!("{month}/{day}")
        }
        _ => date.to_owned(),
    }
}

/// The totals under the hero card.
fn totals(t: Tokens, main: &Main, dashboard: &Dashboard) -> El {
    let s = main.t();
    let ja = s.locale.tight();
    let rate_ja = dashboard.speaking_cpm_ja;
    let rate_en = dashboard.speaking_wpm_en;
    let rate_value = match (rate_ja, rate_en) {
        (Some(rate), _) => format_number(rate as u64, ja),
        (None, Some(rate)) => format_number(rate as u64, ja),
        (None, None) => "-".to_owned(),
    };
    let rate_unit = if rate_ja.is_some() {
        Some(s.home.cpm)
    } else if rate_en.is_some() {
        Some(s.home.wpm)
    } else {
        None
    };
    let row_top = row()
        .key("home-totals-top")
        .w_full()
        .gap(space::S3)
        .child(stat(
            t,
            "stat-sessions",
            s.home.sessions,
            &format_number(u64::from(dashboard.total_sessions), ja),
            None,
            None,
        ))
        .child(stat(
            t,
            "stat-words",
            s.home.words,
            &format_number(u64::from(dashboard.total_latin_words), ja),
            None,
            None,
        ))
        .child(stat(
            t,
            "stat-characters",
            s.home.characters,
            &format_number(u64::from(dashboard.total_cjk_chars), ja),
            None,
            None,
        ));
    let rate_sub = match (rate_ja, rate_en) {
        (Some(_), Some(en)) => Some(format!("{} {}", format_number(en as u64, ja), s.home.wpm)),
        _ => None,
    };
    let row_bottom = row()
        .key("home-totals-bottom")
        .w_full()
        .gap(space::S3)
        .child(stat(
            t,
            "stat-rate",
            s.home.speaking_rate,
            &rate_value,
            rate_unit,
            rate_sub.as_deref(),
        ))
        .child(stat(
            t,
            "stat-latency",
            s.home.latency,
            &match dashboard.median_latency_ms {
                Some(ms) => format_number(ms, ja),
                None => "-".to_owned(),
            },
            dashboard.median_latency_ms.map(|_| s.units.ms),
            Some(s.home.latency_hint),
        ))
        .child(stat(
            t,
            "stat-streak",
            s.home.streak,
            &format_number(u64::from(dashboard.streak_days), ja),
            Some(if dashboard.streak_days == 1 {
                s.home.day
            } else {
                s.home.days
            }),
            None,
        ));
    col()
        .key("home-grid")
        .w_full()
        .gap(space::S3)
        .child(row_top)
        .child(row_bottom)
}

/// The 20-week activity heatmap card under the stats grid.
fn activity(t: Tokens, main: &Main, dashboard: &Dashboard) -> El {
    let s = main.t();
    let ja = s.locale.tight();
    col()
        .key("home-activity")
        .w_full()
        .gap(space::S3)
        .padding(space::S4)
        .radius(radius::CARD)
        .fill(t.card())
        .border(1.0, t.card_border())
        .child(
            row()
                .key("activity-head")
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    text(s.home.activity.to_owned())
                        .key("activity-title")
                        .font(type_::SMALL)
                        .color(t.ink),
                )
                .child(
                    text(s.home.last_weeks.to_owned())
                        .key("activity-meta")
                        .font(type_::CAPTION)
                        .color(t.ink3),
                ),
        )
        .child(ui::heatmap(
            t,
            "home-heatmap",
            &format!("{}, {}", s.home.activity, s.home.last_weeks),
            &dashboard.heatmap,
            ja,
        ))
}

/// One totals card.
fn stat(
    t: Tokens,
    key: &'static str,
    label: &str,
    value: &str,
    unit: Option<&str>,
    sub: Option<&str>,
) -> El {
    let mut card = col()
        .key(key)
        .grow(1.0)
        .min_w(0.0)
        .gap(space::S1)
        .padding(space::S4)
        .radius(radius::CARD)
        .fill(t.card())
        .border(1.0, t.card_border())
        .child(
            text(label.to_owned())
                .key("stat-label")
                .font(type_::CAPTION)
                .color(t.ink3),
        )
        .child(
            row()
                .key("stat-value")
                .items_end()
                .gap(space::S1)
                .child(
                    text(value.to_owned())
                        .key("value")
                        .font(type_::TITLE)
                        .color(t.ink),
                )
                .children(unit.map(|unit| {
                    text(unit.to_owned())
                        .key("unit")
                        .font(type_::CAPTION)
                        .color(t.ink3)
                })),
        );
    if let Some(sub) = sub {
        card = card.child(
            text(sub.to_owned())
                .key("stat-sub")
                .font(type_::CAPTION)
                .color(t.ink3),
        );
    }
    card
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_day_reads_as_month_and_day() {
        assert_eq!(short_day("2026-03-04"), "3/4");
        assert_eq!(short_day("2026-11-20"), "11/20");
        assert_eq!(short_day("nonsense"), "nonsense");
    }
}
