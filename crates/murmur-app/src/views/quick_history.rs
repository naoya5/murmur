//! A small copy-only picker of saved dictations. No keyboard event is sent to the previous app.

use murmur_core::settings::HistoryRetention;
use murmur_runtime::adapters::store::TranscriptRow;
use rune::{El, col, el, row, text};

use crate::format::format_when;
use crate::main_window::Main;
use crate::theme::{Tokens, radius, space, text as ty};
use crate::ui;

#[derive(Clone, Copy, Default)]
pub(crate) enum Version {
    #[default]
    Processed,
    Original,
}

#[derive(Default)]
pub(crate) struct Picker {
    pub open: bool,
    pub return_to_other_app: bool,
    pub pending: bool,
    pub ticket: u64,
    pub copy_failed: bool,
    items: Option<Result<Vec<TranscriptRow>, ()>>,
    selected: usize,
    version: Version,
}

impl Picker {
    pub fn close(&mut self) {
        let ticket = self.ticket;
        *self = Self {
            ticket,
            ..Self::default()
        };
    }

    pub fn begin(&mut self) -> u64 {
        self.close();
        self.ticket = self.ticket.wrapping_add(1);
        self.open = true;
        self.ticket
    }

    pub fn complete(&mut self, ticket: u64, result: Result<Vec<TranscriptRow>, ()>) {
        if self.open && self.ticket == ticket {
            self.items = Some(result);
        }
    }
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

pub(crate) fn view(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let p = &main.quick_history;
    let picker = col()
        .key("quick-history-picker")
        .role("dialog")
        .label(s.history.quick_history)
        .modal(true, Main::close_quick_history)
        .w(540.0)
        .max_h(420.0)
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
    let content = match &p.items {
        None => text(s.common.loading).color(t.ink2),
        Some(Err(())) => text(s.history.load_error).color(t.red),
        Some(Ok(items)) if items.is_empty() => text(s.history.empty_title).color(t.ink2),
        Some(Ok(items)) => list(main, t, items),
    };
    el().key("quick-history-surface")
        .w_full()
        .h_full()
        .center()
        .child(picker.child(heading).child(content))
}

fn list(main: &Main, t: Tokens, items: &[TranscriptRow]) -> El {
    let s = main.t();
    let p = &main.quick_history;
    let mut entries = col()
        .key("quick-history-rows")
        .w_full()
        .max_h(205.0)
        .min_h(0.0)
        .gap(space::S1)
        .scroll(rune::ScrollSpec::default());
    for (i, item) in items.iter().enumerate() {
        let first = version_text(item, Version::Processed).unwrap_or("");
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
                    main.quick_history.selected = i;
                    main.quick_history.version = Version::Processed;
                    main.quick_history.copy_failed = false;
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
    let body = version_text(item, version);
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
            p.pending || version_text(item, Version::Original).is_none(),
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
        let stale = picker.begin();
        picker.close();
        picker.complete(stale, Ok(Vec::new()));
        assert!(picker.items.is_none());
        let fresh = picker.begin();
        picker.complete(stale, Ok(Vec::new()));
        assert!(picker.items.is_none());
        picker.complete(fresh, Ok(Vec::new()));
        assert!(matches!(picker.items, Some(Ok(_))));
    }
}
