//! Single main-thread scalar ABI for the isolated QA bundle. No pointer or event content crosses it.
#[path = "../coordinator.rs"]
mod coordinator;
#[path = "../policy.rs"]
mod policy;
use coordinator::*;
use policy::*;
use std::cell::RefCell;

#[derive(Default)]
struct State {
    lab: Lab,
    batch: Option<(Ticket, Query, Vec<Row>)>,
}
thread_local! { static QA: RefCell<State> = RefCell::default(); }
fn use_qa<T>(f: impl FnOnce(&mut State) -> T) -> T {
    QA.with(|state| f(&mut state.borrow_mut()))
}
#[unsafe(no_mangle)]
pub extern "C" fn qa_reset() {
    use_qa(|s| {
        s.batch = None;
        s.lab.disconnect();
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn qa_select() {
    use_qa(|s| {
        s.batch = None;
        s.lab.access_changed(Access::ReadGranted);
        s.lab.select(&[1]);
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn qa_changed() {
    use_qa(|s| {
        s.batch = None;
        s.lab.store_changed();
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn qa_begin(action: u8, nonce: u64, utc: i64, tick: u64) -> u64 {
    use_qa(|s| {
        let now = Clock { utc, tick };
        let ticket = match action {
            0 => s.lab.refresh(now),
            1 => s.lab.tap_notice(Notice(nonce), now),
            2 => s
                .lab
                .choose(Choice(nonce), PickedMeeting { id: 1, revision: 1 }, now),
            _ => None,
        };
        let Some(t) = ticket else { return 0 };
        let Some(q) = s.lab.before_read(t, now) else {
            return 0;
        };
        if q.selected.len() != 1 || !q.selected.contains(&1) {
            return 0;
        }
        s.batch = Some((t, q, vec![]));
        t.0
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn qa_bound(t: u64, last: bool) -> i64 {
    use_qa(|s| {
        s.batch
            .as_ref()
            .filter(|(ticket, _, _)| ticket.0 == t)
            .map_or(0, |(_, q, _)| if last { q.last } else { q.first })
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn qa_row(t: u64, series: u64, start: i64, end: i64, eligible: bool) -> bool {
    use_qa(|s| {
        let Some((_, _, rows)) = s.batch.as_mut().filter(|(ticket, _, _)| ticket.0 == t) else {
            return false;
        };
        if rows.len() >= MAX_ROWS || series == 0 {
            return false;
        }
        rows.push(Row {
            calendar: 1,
            key: Occurrence { series, start },
            end,
            response: if eligible {
                Response::Accepted
            } else {
                Response::Unconfirmed
            },
            confirmed_timed_meeting: eligible,
        });
        true
    })
}
struct SyntheticMeeting(bool);
impl MeetingPort for SyntheticMeeting {
    fn still_exists(&self, pick: PickedMeeting) -> bool {
        self.0 && pick.id == 1 && pick.revision == 1
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn qa_finish(
    t: u64,
    available: bool,
    utc: i64,
    tick: u64,
    fixture_exists: bool,
) -> bool {
    use_qa(|s| {
        if !s.batch.as_ref().is_some_and(|(ticket, _, _)| ticket.0 == t) {
            return false;
        }
        let Some((ticket, _, rows)) = s.batch.take() else {
            return false;
        };
        s.lab
            .complete(
                ticket,
                Clock { utc, tick },
                available.then_some(rows),
                &SyntheticMeeting(fixture_exists),
            )
            .is_some()
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn qa_notice() -> u64 {
    use_qa(|s| s.lab.notice().map_or(0, |n| n.0))
}
#[unsafe(no_mangle)]
pub extern "C" fn qa_choice(index: u32) -> u64 {
    use_qa(|s| s.lab.choices().get(index as usize).map_or(0, |c| c.1.0))
}
#[unsafe(no_mangle)]
pub extern "C" fn qa_time(index: u32) -> i64 {
    use_qa(|s| s.lab.choices().get(index as usize).map_or(0, |c| c.0))
}
