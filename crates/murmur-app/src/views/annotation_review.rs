//! Private, transient annotation review. The selected frame's pixels and words have a common
//! immutable source. No paste, file reopen, clipboard read, or inter-app action is available.

pub(crate) mod spelling;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::main_window::Main;
use crate::theme::{Tokens, radius, space, text as ty};
use crate::ui;
use murmur_core::settings::Settings;
use murmur_runtime::host::{AnnotationCard, AnnotationReview};
use rune::{El, Pixels, col, el, row, text};

/// One bounded handoff. Publication and timeout compete for the same decision, so a
/// delayed shell cannot install a draft after the controller has reported a timeout.
pub(crate) struct Admission {
    deadline: Instant,
    outcome: std::sync::Mutex<Option<bool>>,
    ready: std::sync::Condvar,
}
impl Admission {
    pub fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            outcome: std::sync::Mutex::new(None),
            ready: std::sync::Condvar::new(),
        }
    }
    pub fn publish(&self, commit: impl FnOnce()) -> bool {
        let mut outcome = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
        if outcome.is_some() || Instant::now() >= self.deadline {
            return false;
        }
        commit();
        *outcome = Some(true);
        self.ready.notify_one();
        true
    }
    pub fn reject(&self) {
        let mut outcome = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
        outcome.get_or_insert(false);
        self.ready.notify_one();
    }
    pub fn wait(&self) -> bool {
        let outcome = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
        let (mut outcome, _) = self
            .ready
            .wait_timeout_while(
                outcome,
                self.deadline.saturating_duration_since(Instant::now()),
                |v| v.is_none(),
            )
            .unwrap_or_else(|e| e.into_inner());
        *outcome.get_or_insert(false)
    }
}

pub(crate) struct Draft {
    pub session: u64,
    pub settings: Arc<Settings>,
    pub closed: Arc<AtomicBool>,
    pub opened: Instant,
    pub cards: Vec<Card>,
    pub selected: usize,
    pub spelling: spelling::Review,
    pub feedback: Option<bool>,
    pub return_to_other_app: bool,
}
pub(crate) struct Card {
    data: AnnotationCard,
    pixels: Option<Pixels>,
}

impl Draft {
    pub fn new(
        input: AnnotationReview,
        settings: Arc<Settings>,
        return_to_other_app: bool,
    ) -> Option<Self> {
        if input.cards.is_empty() || input.cards.len() > murmur_core::annotations::MAX_KEYFRAMES {
            return None;
        }
        let mut cards = Vec::with_capacity(input.cards.len());
        let count = input.cards.len();
        for (i, data) in input.cards.into_iter().enumerate() {
            let pixels = if let Some(p) = &data.picture {
                let (w, h) = (p.thumb_width, p.thumb_height);
                if data.number != i + 1
                    || w == 0
                    || h == 0
                    || w > 800
                    || h > 800
                    || p.rgba.len() != (w * h * 4) as usize
                    || p.png.is_empty()
                {
                    return None;
                }
                let pixels = Pixels::new();
                pixels.set(w, h, p.rgba.to_vec());
                Some(pixels)
            } else {
                if count != 1 || data.number != 0 || data.caption.trim().is_empty() {
                    return None;
                }
                None
            };
            cards.push(Card { data, pixels });
        }
        Some(Self {
            session: input.session,
            settings,
            closed: Arc::new(AtomicBool::new(false)),
            opened: Instant::now(),
            cards,
            selected: 0,
            spelling: spelling::Review::default(),
            feedback: None,
            return_to_other_app,
        })
    }

    pub(crate) fn spelling_action(
        &mut self,
        session: u64,
        index: usize,
        generation: u64,
        action: spelling::Action,
        copy: impl FnOnce(&str) -> bool,
    ) {
        if session != self.session
            || index != self.selected
            || generation != self.spelling.generation
        {
            return;
        }
        match action {
            spelling::Action::Open if self.spelling.rows.is_none() => {
                self.spelling
                    .open(&self.cards[index].data.caption, &self.settings.dictionary);
                self.feedback = None;
            }
            spelling::Action::Dismiss => {
                self.spelling.clear();
                self.feedback = None;
            }
            spelling::Action::Copy(i) => {
                if let Some((_, word)) = self.spelling.rows.as_ref().and_then(|rows| rows.get(i)) {
                    self.feedback = Some(copy(word));
                }
            }
            _ => {}
        }
    }

    pub fn copy_with(
        &mut self,
        session: u64,
        index: usize,
        picture: bool,
        copy_png: impl FnOnce(&[u8]) -> bool,
        copy_text: impl FnOnce(&str) -> bool,
    ) {
        if self.session != session || index != self.selected {
            return;
        }
        let Some(card) = self.cards.get(index) else {
            return;
        };
        self.feedback = Some(if picture {
            card.data.picture.as_ref().is_some_and(|p| copy_png(&p.png))
        } else {
            !card.data.caption.is_empty() && copy_text(&card.data.caption)
        });
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
    }
}

pub(crate) fn view(main: &Main, t: Tokens, draft: &Draft) -> El {
    let s = main.t();
    let l = crate::i18n::AnnotationReviewText::new(s.locale.tight());
    let index = draft.selected;
    let session = draft.session;
    let mut panel = col()
        .key("annotation-review")
        .role("dialog")
        .label(l.title)
        .modal(true, Main::close_annotation_review)
        .instant_changes()
        .transition(rune::Transition::none())
        .w_full()
        .h_full()
        .padding(space::S4)
        .gap(space::S3)
        .radius(radius::SHEET)
        .fill(t.glass_solid)
        .child(
            row()
                .w_full()
                .justify_between()
                .child(text(l.title).font(ty::HEADING).color(t.ink))
                .child(ui::button_tx(
                    t,
                    "annotation-review-close",
                    s.common.close,
                    false,
                    false,
                    |m: &mut Main, tx| {
                        tx.settle();
                        m.close_annotation_review();
                    },
                )),
        )
        .child(text(l.help).font(ty::SMALL).color(t.ink2).wrap());
    let Some(card) = draft.cards.get(index) else {
        return panel;
    };
    let mut tabs = row().gap(space::S2);
    for (i, card) in draft.cards.iter().enumerate() {
        let label = if card.data.picture.is_some() {
            format!("{} {}", l.image, card.data.number)
        } else {
            l.words.to_owned()
        };
        tabs = tabs.child(ui::button_tx(
            t,
            format!("annotation-select-{i}"),
            label,
            i == index,
            false,
            move |m: &mut Main, tx| m.select_annotation_card(session, i, tx),
        ));
    }
    let mut detail = col()
        .key("annotation-card-detail")
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S2)
        .scroll(rune::ScrollSpec::default());
    if let Some(pixels) = &card.pixels {
        detail = detail.child(
            el().key("annotation-frame")
                .role("img")
                .label(format!("{} {}", l.image, card.data.number))
                .w_full()
                .h(235.0)
                .pixels_fit(pixels, rune::SurfaceFit::Fit),
        );
    }
    detail = detail
        .child(text(l.words).font(ty::BODY_STRONG).color(t.ink2))
        .child(
            text(if card.data.caption.is_empty() {
                l.empty
            } else {
                &card.data.caption
            })
            .key("annotation-caption")
            .font(ty::BODY)
            .color(t.ink)
            .wrap(),
        );
    let gen_id = draft.spelling.generation;
    if let Some(rows) = &draft.spelling.rows {
        detail = detail.child(text(l.spelling_hint).font(ty::SMALL).color(t.ink2).wrap());
        if rows.is_empty() {
            detail = detail.child(
                text(l.spelling_empty)
                    .role("status")
                    .font(ty::SMALL)
                    .color(t.ink2),
            );
        }
        for (i, (reading, word)) in rows.iter().enumerate() {
            detail = detail.child(ui::button_tx(
                t,
                format!("annotation-spelling-copy-{i}"),
                format!("{reading} → {word} · {}", l.copy_term),
                false,
                false,
                move |m: &mut Main, tx| {
                    m.annotation_spelling(session, index, gen_id, spelling::Action::Copy(i), tx)
                },
            ));
        }
        detail = detail.child(ui::button_tx(
            t,
            "annotation-spelling-dismiss",
            l.hide_spellings,
            false,
            false,
            move |m: &mut Main, tx| {
                m.annotation_spelling(session, index, gen_id, spelling::Action::Dismiss, tx)
            },
        ));
    } else if !card.data.caption.is_empty() {
        detail = detail.child(ui::button_tx(
            t,
            "annotation-spelling-open",
            l.show_spellings,
            false,
            false,
            move |m: &mut Main, tx| {
                m.annotation_spelling(session, index, gen_id, spelling::Action::Open, tx)
            },
        ));
    }
    let controls = row()
        .gap(space::S2)
        .child(ui::button_tx(
            t,
            "annotation-copy-picture",
            l.copy_image,
            true,
            card.pixels.is_none(),
            move |m: &mut Main, tx| m.copy_annotation(session, index, true, tx),
        ))
        .child(ui::button_tx(
            t,
            "annotation-copy-caption",
            l.copy_words,
            false,
            card.data.caption.is_empty(),
            move |m: &mut Main, tx| m.copy_annotation(session, index, false, tx),
        ));
    panel = panel.child(tabs).child(detail).child(controls);
    if let Some(ok) = draft.feedback {
        panel = panel.child(
            text(if ok { s.common.copied } else { l.error })
                .role("status")
                .font(ty::SMALL)
                .color(t.ink2),
        );
    }
    panel
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_runtime::host::AnnotationPicture;
    pub(crate) fn cards() -> AnnotationReview {
        AnnotationReview {
            session: 7,
            cards: (1..=2)
                .map(|n| AnnotationCard {
                    number: n,
                    caption: format!("fixture {n}"),
                    picture: Some(AnnotationPicture {
                        png: vec![n as u8].into(),
                        thumb_width: 1,
                        thumb_height: 1,
                        rgba: vec![0, 0, 0, 255].into(),
                    }),
                })
                .collect(),
        }
    }

    #[test]
    fn only_explicit_current_frame_or_its_words_may_be_copied() {
        let mut d = Draft::new(cards(), Arc::new(Settings::default()), false).unwrap();
        let mut copied = Vec::new();
        d.selected = 1;
        for (session, index) in [(6, 1), (7, 0), (7, 2)] {
            d.copy_with(
                session,
                index,
                true,
                |_| panic!("stale image"),
                |_| panic!("stale words"),
            );
        }
        d.copy_with(
            7,
            1,
            true,
            |p| {
                copied.extend_from_slice(p);
                true
            },
            |_| panic!("words"),
        );
        assert_eq!(copied, [2]);
        let mut text = String::new();
        d.copy_with(
            7,
            1,
            false,
            |_| panic!("image"),
            |s| {
                text.push_str(s);
                true
            },
        );
        assert_eq!(text, "fixture 2");
        let mut invalid = cards();
        invalid.cards[0].number = 2;
        assert!(Draft::new(invalid, Arc::new(Settings::default()), false).is_none());
    }
}
