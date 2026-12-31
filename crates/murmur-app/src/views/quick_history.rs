//! A small copy-only picker of saved dictations. No keyboard event is sent to the previous app.

use murmur_core::settings::HistoryRetention;
use murmur_runtime::adapters::store::{QUICK_PAGE_SIZE as PAGE, QuickPreview, TranscriptRow};
use rune::{El, Key, TextEdit, col, el, row, text};
use rune_kit::TextInput;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::format::format_when;
use crate::main_window::Main;
use crate::theme::{Tokens, radius, space, text as ty};
use crate::ui;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Version {
    #[default]
    Processed,
    Original,
}

type Cursor = (i64, String);
type Rows = Result<(u64, Vec<QuickPreview>), ()>;

#[derive(Default)]
pub(crate) struct Picker {
    pub open: bool,
    pub return_to_other_app: bool,
    pub pending: bool,
    pub ticket: u64,
    pub reading: Option<u64>,
    pub copy_failed: bool,
    pub closed: Arc<AtomicBool>,
    pub superseded: Arc<AtomicBool>,
    pub query: TextEdit,
    pub days: Option<u32>,
    cursors: Vec<Cursor>,
    items: Option<Rows>,
    selected: usize,
    pub version: Version,
}

impl Picker {
    pub fn close(&mut self) {
        self.closed.store(true, Ordering::Release);
        self.superseded.store(true, Ordering::Release);
        *self = Self {
            ticket: self.ticket.wrapping_add(1),
            reading: self.reading,
            ..Self::default()
        };
    }

    pub fn begin(&mut self) {
        self.close();
        self.open = true;
    }

    pub fn invalidate(&mut self) {
        self.superseded.store(true, Ordering::Release);
        self.superseded = Arc::default();
        self.pending = false;
        self.ticket = self.ticket.wrapping_add(1);
        self.items = None;
        self.select(0);
    }

    fn select(&mut self, index: usize) {
        self.selected = index;
        self.version = Version::Processed;
        self.copy_failed = false;
    }

    pub fn cutoff(&self, retention: HistoryRetention) -> i64 {
        date_cutoff(retention, self.days)
    }

    pub fn cursor(&self) -> Option<Cursor> {
        self.cursors.last().cloned()
    }

    pub fn current_rows(&self, epoch: u64, cutoff: i64) -> bool {
        match &self.items {
            Some(Ok((read_epoch, rows))) => {
                *read_epoch == epoch && rows.iter().all(|r| r.created_at_ms >= cutoff)
            }
            _ => true,
        }
    }

    pub fn complete(&mut self, ticket: u64, result: Rows) {
        if self.reading == Some(ticket) {
            self.reading = None;
        }
        if self.open && self.ticket == ticket {
            self.items = Some(result);
        }
    }

    pub fn selected_id(&self) -> Option<&str> {
        self.items
            .as_ref()?
            .as_ref()
            .ok()?
            .1
            .get(self.selected)
            .map(|r| r.id.as_str())
    }
}

pub(crate) fn date_cutoff(retention: HistoryRetention, days: Option<u32>) -> i64 {
    let since = cutoff(retention);
    days.map_or(since, |d| {
        since.max(chrono::Utc::now().timestamp_millis() - i64::from(d) * 86_400_000)
    })
}

pub(crate) fn cutoff(retention: HistoryRetention) -> i64 {
    match retention {
        HistoryRetention::Forever => i64::MIN,
        HistoryRetention::Days { days } => {
            chrono::Utc::now().timestamp_millis() - i64::from(days) * 86_400_000
        }
    }
}

pub(crate) fn version_text(item: &TranscriptRow, version: Version) -> Option<&str> {
    let nonempty = |s: &&str| !s.trim().is_empty();
    match version {
        Version::Processed => item.text.as_deref().filter(nonempty),
        Version::Original => item
            .raw_text
            .as_deref()
            .filter(nonempty)
            .or_else(|| item.pre_refine_text.as_deref().filter(nonempty)),
    }
}

fn snippet(text: &str, limit: usize) -> String {
    let mut chars = text
        .trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c });
    let mut preview: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        preview.push('…');
    }
    preview
}

fn surface(content: El) -> El {
    // Default Rune exits keep deleted/expired transcript text visible for another 240 ms.
    // Both replacements inside the picker and removal of the entire sensitive surface must snap.
    el().key("quick-history-surface")
        .instant_changes()
        .transition(rune::Transition::none())
        .w_full()
        .h_full()
        .center()
        .child(content)
}

pub(crate) fn view(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let p = &main.quick_history;
    let picker = col()
        .key("quick-history-picker")
        .role("dialog")
        .label(s.history.quick_history)
        .modal(true, Main::close_quick_history)
        .w(570.0)
        .max_h(430.0)
        .padding(space::S4)
        .gap(space::S2)
        .radius(radius::SHEET)
        .fill(t.glass_solid)
        .border(1.0, t.glass_edge);
    let heading = row()
        .w_full()
        .justify_between()
        .items_center()
        .child(text(s.history.quick_history).font(ty::HEADING).color(t.ink))
        .child(ui::button(
            t,
            "quick-history-close",
            s.common.close,
            false,
            false,
            Main::close_quick_history,
        ));
    if !main.quick_history_allowed() {
        return surface(picker.child(heading));
    }
    let valid = main.quick_history_rows_current();
    let content = match &p.items {
        _ if !valid => text(s.common.loading).color(t.ink2),
        None => text(s.common.loading).color(t.ink2),
        Some(Err(())) => text(s.history.load_error).color(t.red),
        Some(Ok((_, items))) if items.is_empty() => text(s.history.no_match).color(t.ink2),
        Some(Ok((_, items))) => list(main, t, &items[..items.len().min(PAGE)]),
    };
    let input = TextInput::new(&p.query)
        .label(s.history.search)
        .placeholder(s.history.search)
        .width(None)
        .active_descendant(
            p.selected_id()
                .filter(|_| valid)
                .map(|_| format!("quick-history-row-{}", p.selected)),
        )
        .on_edit(|m: &mut Main| &mut m.quick_history.query)
        .on_change(|m: &mut Main, _| {
            let query = &mut m.quick_history.query;
            if query.text.chars().nth(128).is_some() {
                let bounded: String = query.text.chars().take(128).collect();
                query.replace_text(&bounded);
            }
            m.quick_history.cursors.clear();
            m.quick_history.invalidate();
            m.read_quick_history();
        })
        .on_key(|m: &mut Main, event, tx| {
            if m.quick_history.pending || m.quick_history.query.preedit().is_some() {
                return false;
            }
            if !matches!(event.key, Key::Down | Key::Up) {
                return false;
            }
            let p = &mut m.quick_history;
            if let Some(Ok((_, rows))) = &p.items {
                let last = rows.len().min(PAGE).saturating_sub(1);
                p.select(if event.key == Key::Down {
                    (p.selected + 1).min(last)
                } else {
                    p.selected.saturating_sub(1)
                });
                tx.scroll_into_view_in(
                    "quick-history-rows",
                    format!("quick-history-row-{}", p.selected),
                );
            }
            true
        })
        .on_submit(|m: &mut Main, _| {
            if m.quick_history.query.preedit().is_none()
                && let Some(id) = m.quick_history.selected_id().map(str::to_owned)
            {
                m.copy_from_quick_history(id, m.quick_history.version);
            }
        })
        .build(&main.kit())
        .key("quick-history-search");
    let mut filters = row().items_center().gap(space::S1);
    for (days, key, label) in [
        (None, "all", s.history.quick_history_all),
        (Some(1), "day", s.history.quick_history_day),
        (Some(7), "week", s.history.quick_history_week),
    ] {
        filters = filters.child(ui::button(
            t,
            format!("quick-history-{key}"),
            label,
            days == p.days,
            p.pending,
            move |m: &mut Main| {
                m.quick_history.days = days;
                m.quick_history.cursors.clear();
                m.quick_history.invalidate();
                m.read_quick_history();
            },
        ));
    }
    let next = if valid {
        p.items
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .and_then(|(_, rows)| {
                (rows.len() > PAGE)
                    .then(|| (rows[PAGE - 1].created_at_ms, rows[PAGE - 1].id.clone()))
            })
    } else {
        None
    };
    filters = filters
        .child(el().grow(1.0))
        .child(ui::button(
            t,
            "quick-history-prev",
            s.history.prev,
            false,
            p.pending || p.cursors.is_empty(),
            |m: &mut Main| {
                m.quick_history.cursors.pop();
                m.quick_history.invalidate();
                m.read_quick_history();
            },
        ))
        .child(ui::button(
            t,
            "quick-history-next",
            s.history.next,
            false,
            p.pending || next.is_none(),
            move |m: &mut Main| {
                if let Some(cursor) = &next {
                    m.quick_history.cursors.push(cursor.clone());
                    m.quick_history.invalidate();
                    m.read_quick_history();
                }
            },
        ));
    surface(
        picker
            .child(heading)
            .child(input)
            .child(filters)
            .child(content)
            .child(
                text(s.history.quick_history_metadata)
                    .font(ty::SMALL)
                    .color(t.ink2)
                    .wrap(),
            ),
    )
}

fn list(main: &Main, t: Tokens, items: &[QuickPreview]) -> El {
    let s = main.t();
    let p = &main.quick_history;
    let mut entries = col()
        .key("quick-history-rows")
        .w_full()
        .max_h(143.0)
        .min_h(0.0)
        .gap(space::S1)
        .scroll(rune::ScrollSpec::default());
    for (i, item) in items.iter().enumerate() {
        let first = &item.processed;
        let ticket = p.ticket;
        entries = entries.child(
            ui::button(
                t,
                format!("quick-history-row-{i}"),
                format!(
                    "{}  ·  {}",
                    format_when(item.created_at_ms, s.locale.tight()),
                    snippet(first, 36)
                ),
                i == p.selected,
                p.pending,
                move |main: &mut Main| {
                    if main.quick_history.ticket == ticket {
                        main.quick_history.select(i);
                    }
                },
            )
            .w_full(),
        );
    }
    let Some(item) = items.get(p.selected) else {
        return entries;
    };
    let id = item.id.clone();
    let version = p.version;
    let body = match version {
        Version::Processed => Some(item.processed.as_str()),
        Version::Original => item.original.as_deref(),
    };
    let controls = row()
        .w_full()
        .gap(space::S2)
        .items_center()
        .child(ui::button(
            t,
            "quick-history-processed",
            s.history.quick_history_processed,
            matches!(version, Version::Processed),
            p.pending,
            |main: &mut Main| main.quick_history.version = Version::Processed,
        ))
        .child(ui::button(
            t,
            "quick-history-original",
            s.history.quick_history_original,
            matches!(version, Version::Original),
            p.pending || item.original.is_none(),
            |main: &mut Main| main.quick_history.version = Version::Original,
        ))
        .child(el().grow(1.0))
        .child(ui::button(
            t,
            "quick-history-copy",
            s.common.copy,
            true,
            p.pending || body.is_none(),
            move |main: &mut Main| main.copy_from_quick_history(id.clone(), version),
        ));
    col()
        .w_full()
        .min_h(0.0)
        .gap(space::S2)
        .child(entries)
        .child(controls)
        .child(
            text(snippet(body.unwrap_or(""), 220))
                .key("quick-history-preview")
                .font(ty::SMALL)
                .color(t.ink2)
                .wrap(),
        )
        .child(if p.copy_failed {
            text(s.history.quick_history_copy_error)
                .role("alert")
                .font(ty::SMALL)
                .color(t.red)
                .wrap()
        } else {
            el()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_window_reads_cannot_resurrect_a_closed_picker() {
        let mut picker = Picker::default();
        picker.begin();
        let stale = picker.ticket;
        picker.close();
        picker.complete(stale, Ok((0, Vec::new())));
        assert!(picker.items.is_none());
        picker.begin();
        picker.complete(stale, Ok((0, Vec::new())));
        assert!(picker.items.is_none());
        let before_edit = picker.ticket;
        picker.invalidate();
        picker.complete(before_edit, Ok((0, Vec::new())));
        assert!(picker.items.is_none());
        picker.complete(picker.ticket, Ok((0, Vec::new())));
        assert!(matches!(picker.items, Some(Ok(_))));
    }
}
