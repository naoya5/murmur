//! Explicit picker -> read-only review -> add. Nothing touches a file on startup.

use murmur_core::dictionary_pack::{self as pack, Disposition, Error, Review};
use murmur_core::settings::{DictionaryEntry, DictionaryScope};
use murmur_runtime::adapters::dictionary_pack as files;
use rune::{El, FileDialogOptions, ScrollSpec, Tx, col, row};

use crate::main_window::{Main, Tab};
use crate::theme::{Tokens, space};
use crate::ui;

#[derive(Default)]
pub(super) struct State {
    shown: bool,
    busy: bool,
    generation: u64,
    review: Option<(Vec<DictionaryEntry>, Review)>,
    undo: Vec<DictionaryEntry>,
}

impl State {
    pub(super) fn close(&mut self) {
        self.shown = false;
        self.generation = self.generation.wrapping_add(1);
        self.review = None;
    }

    fn reviewing(&self, generation: u64) -> bool {
        self.shown && self.generation == generation
    }
}

fn error(main: &mut Main, why: Error) {
    let s = &main.t().dictionary;
    main.toast(match why {
        Error::Limit => s.pack_limit,
        Error::Invalid => s.pack_invalid,
        Error::NameTaken => s.pack_name_taken,
        Error::File => s.pack_file_error,
        Error::Changed => s.pack_changed,
    });
}

fn import(main: &mut Main, tx: &mut Tx) {
    let w = main.t().dictionary;
    let state = &mut main.dictionary.packs;
    if state.busy || !state.shown || main.dictionary.open {
        return;
    }
    state.busy = true;
    let generation = state.generation;
    let options = FileDialogOptions {
        title: w.pack_import.into(),
        ..Default::default()
    }
    .filter("Murmur", &["murmurwords"]);
    tx.open_file(options, move |main: &mut Main, answer, _| {
        if !main.dictionary.packs.reviewing(generation) {
            main.dictionary.packs.busy = false;
            return;
        }
        let path = match answer {
            Ok(Some(p)) => p,
            other => {
                main.dictionary.packs.busy = false;
                if other.is_err() {
                    error(main, Error::File);
                }
                return;
            }
        };
        let existing = main.settings().dictionary.clone();
        main.run(
            move || {
                files::read(&path).map(|terms| {
                    let review = pack::review(terms, &existing);
                    (existing, review)
                })
            },
            move |main, result| {
                main.dictionary.packs.busy = false;
                if !main.dictionary.packs.reviewing(generation) || main.tab() != Tab::Dictionary {
                    return;
                }
                match result {
                    Ok(pair) => main.dictionary.packs.review = Some(pair),
                    Err(e) => error(main, e),
                }
            },
        );
    });
}

fn export(main: &mut Main, tx: &mut Tx) {
    let w = main.t().dictionary;
    let expected = main.settings().dictionary.clone();
    let state = &mut main.dictionary.packs;
    if state.busy || !state.shown || main.dictionary.open {
        return;
    }
    state.busy = true;
    let generation = state.generation;
    let options = FileDialogOptions {
        title: w.pack_export.into(),
        file_name: Some("Murmur.murmurwords".into()),
        ..Default::default()
    }
    .filter("Murmur", &["murmurwords"]);
    tx.save_file(options, move |main: &mut Main, answer, _| {
        if !main.dictionary.packs.reviewing(generation) {
            main.dictionary.packs.busy = false;
            return;
        }
        let path = match answer {
            Ok(Some(p)) => p,
            other => {
                main.dictionary.packs.busy = false;
                if other.is_err() {
                    error(main, Error::File);
                }
                return;
            }
        };
        if expected != main.settings().dictionary {
            main.dictionary.packs.busy = false;
            main.toast(main.t().dictionary.pack_export_changed);
            return;
        }
        main.export_reviewed_dictionary(expected, path, |main, result| {
            main.dictionary.packs.busy = false;
            match result {
                Ok(()) => main.toast(main.t().common.saved),
                Err(Error::Changed) => main.toast(main.t().dictionary.pack_export_changed),
                Err(e) => error(main, e),
            }
        });
    });
}

fn apply(main: &mut Main) {
    if main.dictionary.packs.busy || main.dictionary.open {
        return;
    }
    let Some((before, review)) = main.dictionary.packs.review.take() else {
        return;
    };
    if main.settings().dictionary != before {
        return error(main, Error::Changed);
    }
    let mut next = before.clone();
    let mut added = Vec::new();
    for term in review.additions() {
        // Never reuse an ID supplied by the pack or accidentally match a persisted legacy ID.
        let id = loop {
            let id = main.dictionary.next_id();
            if !next.iter().any(|entry| entry.id == id) {
                break id;
            }
        };
        let entry = term.entry(id);
        next.push(entry.clone());
        added.push(entry);
    }
    if added.is_empty() {
        return;
    }
    main.dictionary.packs.busy = true;
    main.write_reviewed_dictionary(before, next, move |main, saved| {
        main.dictionary.packs.busy = false;
        if saved {
            main.dictionary.packs.undo = added;
            main.toast(main.t().common.saved);
        }
    });
}

fn undo(main: &mut Main) {
    if main.dictionary.packs.busy || main.dictionary.open || main.dictionary.packs.undo.is_empty() {
        return;
    }
    let before = main.settings().dictionary.clone();
    let next = pack::undo(&before, &main.dictionary.packs.undo);
    main.dictionary.packs.busy = true;
    main.write_reviewed_dictionary(before, next, |main, saved| {
        main.dictionary.packs.busy = false;
        if saved {
            main.dictionary.packs.undo.clear();
            main.toast(main.t().dictionary.pack_undone);
        }
    });
}

pub(super) fn view(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let w = s.dictionary;
    let state = &main.dictionary.packs;
    let mut body = col().key("dictionary-pack-tools").w_full().gap(space::S1);
    if !state.shown {
        return body.child(row().child(ui::button(
            t,
            "pack-open",
            w.pack_tools,
            false,
            state.busy || main.dictionary.open,
            |m: &mut Main| {
                m.dictionary.packs.shown = true;
            },
        )));
    }
    let lock = state.busy || main.dictionary.open;
    if let Some((_, review)) = &state.review {
        let mut rows = col()
            .key("pack-preview-list")
            .h(140.0)
            .scroll(ScrollSpec::default());
        let mut counts = [0; 3];
        for (idx, (term, d)) in review.rows.iter().enumerate() {
            let (n, label) = match d {
                Disposition::Add => (0, w.pack_add),
                Disposition::Duplicate => (1, w.pack_same),
                Disposition::Conflict => (2, w.pack_clash),
            };
            counts[n] += 1;
            let scope = match term.scope {
                DictionaryScope::Ja => s.common.japanese,
                DictionaryScope::En => s.common.english,
                DictionaryScope::Both => s.common.both,
            };
            let form = if term.readings.is_empty() {
                term.written.clone()
            } else {
                format!("{} ({})", term.written, term.readings.join(", "))
            };
            rows = rows.child(
                ui::hint(t, format!("{label} · {scope}: {form}")).key(format!("pack-row-{idx}")),
            );
        }
        return body
            .child(ui::hint(
                t,
                format!(
                    "{}: {} / {} / {}",
                    w.pack_review, counts[0], counts[1], counts[2]
                ),
            ))
            .child(rows)
            .child(ui::hint(t, w.pack_skip.to_owned()))
            .child(
                row()
                    .gap(space::S2)
                    .child(ui::button(
                        t,
                        "pack-apply",
                        w.pack_apply,
                        true,
                        lock || counts[0] == 0,
                        apply,
                    ))
                    .child(ui::button(
                        t,
                        "pack-cancel",
                        s.common.cancel,
                        false,
                        lock,
                        |m: &mut Main| m.dictionary.packs.review = None,
                    )),
            );
    }
    body = body.child(ui::hint(t, w.pack_hint.to_owned()));
    let mut controls = row()
        .gap(space::S2)
        .child(ui::button_tx(
            t,
            "pack-import",
            w.pack_import,
            false,
            lock,
            import,
        ))
        .child(ui::button_tx(
            t,
            "pack-export",
            w.pack_export,
            false,
            lock || main.settings().dictionary.is_empty(),
            export,
        ));
    if !state.undo.is_empty() {
        controls = controls.child(ui::button(t, "pack-undo", w.pack_undo, false, lock, undo));
    }
    body = body.child(controls.child(ui::button(
        t,
        "pack-close",
        s.common.cancel,
        false,
        lock,
        |m: &mut Main| m.dictionary.packs.close(),
    )));
    if state.busy {
        body = body.child(ui::hint(t, w.pack_busy.to_owned()));
    }
    body
}
