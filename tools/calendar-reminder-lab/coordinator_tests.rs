use super::{FixtureMeetings, pick, row};
use crate::coordinator::*;
use crate::policy::*;
use std::collections::{BTreeMap, BTreeSet};

const NOW: Clock = Clock { utc: 10, tick: 100 };
fn ready() -> Lab {
    let mut lab = Lab::default();
    lab.access_changed(Access::ReadGranted);
    lab.select(&[1]);
    lab
}
fn db() -> FixtureMeetings {
    FixtureMeetings(BTreeMap::from([(7, 1)]))
}
fn rows() -> Option<Vec<Row>> {
    Some(vec![row(1, 120, Response::Accepted)])
}
fn notice(lab: &mut Lab) -> Notice {
    let t = lab.refresh(NOW).unwrap();
    let q = lab.before_read(t, NOW).unwrap();
    assert_eq!(q.selected, BTreeSet::from([1]));
    assert_eq!((q.first, q.last), (-20, 310));
    assert!(lab.before_read(t, NOW).is_none());
    assert!(lab.complete(t, NOW, rows(), &db()).is_none());
    lab.notice().unwrap()
}
fn open(lab: &mut Lab) -> Choice {
    let n = notice(lab);
    assert!(lab.choices().is_empty());
    let t = lab.tap_notice(n, NOW).unwrap();
    assert!(lab.choices().is_empty());
    assert!(lab.before_read(t, NOW).is_some());
    assert!(lab.complete(t, NOW, rows(), &db()).is_none());
    assert!(lab.notice().is_none());
    assert!(lab.tap_notice(n, NOW).is_none());
    lab.choices()[0].1
}

#[test]
fn grant_is_not_selection_and_disabled_cannot_launch_a_read() {
    let mut lab = Lab::default();
    lab.select(&[1]);
    assert_eq!(lab.selection_size(), 0);
    assert!(lab.refresh(NOW).is_none());
    lab.access_changed(Access::ReadGranted);
    assert!(lab.refresh(NOW).is_none());
    lab.select(&[1]);
    assert!(lab.refresh(NOW).is_some());
    lab.disconnect();
    assert!(lab.refresh(NOW).is_none());
}

#[test]
fn reverse_completion_and_double_delivery_cannot_revive_old_view() {
    let mut lab = ready();
    let old = lab.refresh(NOW).unwrap();
    assert!(lab.before_read(old, NOW).is_some());
    let latest = lab.refresh(NOW).unwrap();
    assert!(lab.before_read(latest, NOW).is_some());
    lab.complete(old, NOW, rows(), &db());
    assert!(lab.notice().is_none());
    lab.complete(latest, NOW, rows(), &db());
    let n = lab.notice().unwrap();
    lab.complete(old, NOW, None, &db());
    assert!(lab.notice() == Some(n));
    lab.complete(latest, NOW, None, &db());
    assert!(lab.notice() == Some(n));
}

#[test]
fn all_invalidations_before_and_after_read_fence_pending_and_stale_notice() {
    for reason in 0..5 {
        for already_started in [false, true] {
            let mut lab = ready();
            let previous = notice(&mut lab);
            let next = lab.tap_notice(previous, NOW).unwrap();
            if already_started {
                assert!(lab.before_read(next, NOW).is_some());
            }
            match reason {
                0 => lab.disconnect(),
                1 => lab.access_changed(Access::NoReadGrant),
                2 => lab.access_changed(Access::Unavailable),
                3 => lab.select(&[2]),
                _ => lab.store_changed(),
            }
            lab.access_changed(Access::ReadGranted);
            assert!(lab.before_read(next, NOW).is_none());
            lab.complete(next, NOW, rows(), &db());
            assert!(lab.notice().is_none() && lab.choices().is_empty());
            assert!(lab.tap_notice(previous, NOW).is_none());
            if reason < 2 {
                assert!(lab.refresh(NOW).is_none());
            }
        }
    }
}

#[test]
fn premature_timed_out_or_rewound_completion_is_rejected() {
    for end in [
        NOW,
        Clock { utc: 10, tick: 106 },
        Clock { utc: 9, tick: 100 },
        Clock { utc: 16, tick: 101 },
        Clock { utc: 10, tick: 99 },
    ] {
        let mut lab = ready();
        let t = lab.refresh(NOW).unwrap();
        if end.tick != NOW.tick || end.utc != NOW.utc {
            assert!(lab.before_read(t, NOW).is_some());
        }
        lab.complete(t, end, rows(), &db());
        assert!(lab.notice().is_none());
    }
}

#[test]
fn notification_tap_only_revalidates_and_opens_explicit_picker() {
    let mut lab = ready();
    let choice = open(&mut lab);
    let t = lab.choose(choice, pick(7), NOW).unwrap();
    assert!(lab.choices().is_empty());
    assert!(lab.choose(choice, pick(7), NOW).is_none());
    assert!(lab.before_read(t, NOW).is_some());
    let link = lab.complete(t, NOW, rows(), &db()).unwrap();
    assert_eq!(link.meeting, 7);
    assert!(lab.choices().is_empty());
    assert!(lab.complete(t, NOW, rows(), &db()).is_none());
}

#[test]
fn before_commit_revalidate_grant_event_status_and_selected_meeting_revision() {
    for reason in 0..6 {
        let mut lab = ready();
        let c = open(&mut lab);
        let t = lab.choose(c, pick(7), NOW).unwrap();
        assert!(lab.before_read(t, NOW).is_some());
        let mut fixture = db();
        let result = match reason {
            0 => {
                lab.access_changed(Access::NoReadGrant);
                rows()
            }
            1 => {
                lab.disconnect();
                rows()
            }
            2 => Some(vec![row(1, 120, Response::Declined)]),
            3 => {
                fixture.0.insert(7, 2);
                rows()
            }
            4 => {
                fixture.0.remove(&7);
                rows()
            }
            _ => None,
        };
        assert!(lab.complete(t, NOW, result, &fixture).is_none());
    }
}

#[test]
fn bounded_receipt_does_not_accept_start_outside_original_query() {
    let mut lab = ready();
    let t = lab.refresh(NOW).unwrap();
    assert!(lab.before_read(t, NOW).is_some());
    lab.complete(
        t,
        Clock { utc: 11, tick: 101 },
        Some(vec![row(1, 311, Response::Accepted)]),
        &db(),
    );
    assert!(lab.notice().is_none());
    let fresh = Clock { utc: 11, tick: 101 };
    let t = lab.refresh(fresh).unwrap();
    assert!(lab.before_read(t, fresh).is_some());
    lab.complete(
        t,
        fresh,
        Some(vec![row(1, 500, Response::Accepted); 129]),
        &db(),
    );
    assert!(lab.notice().is_none());
}

#[test]
fn actual_read_clock_is_a_fence_not_just_query_begin() {
    let mut lab = ready();
    let t = lab.refresh(NOW).unwrap();
    assert!(lab.before_read(t, Clock { utc: 14, tick: 103 }).is_some());
    lab.complete(t, Clock { utc: 11, tick: 104 }, rows(), &db());
    assert!(lab.notice().is_none());
    assert!(lab.refresh(Clock { utc: 12, tick: 105 }).is_none());
}

#[test]
fn session_clock_guards_reads_before_model_can_filter_and_stale_receipts_do_not_poison() {
    let mut lab = ready();
    let later = Clock {
        utc: 20000,
        tick: 100,
    };
    let first = lab.refresh(later).unwrap();
    assert!(lab.before_read(first, later).is_some());
    let second = lab.refresh(later).unwrap();
    // A superseded receipt must not advance the session watermark.
    lab.complete(
        first,
        Clock {
            utc: 99999,
            tick: 99999,
        },
        rows(),
        &db(),
    );
    assert!(lab.before_read(second, later).is_some());
    lab.complete(second, later, None, &db());
    assert!(lab.refresh(Clock { utc: 0, tick: 101 }).is_none());
    assert!(
        lab.refresh(Clock {
            utc: 20001,
            tick: 99
        })
        .is_none()
    );
    assert!(
        lab.refresh(Clock {
            utc: 20001,
            tick: 101
        })
        .is_some()
    );
    // Explicit new selection starts a new session.
    lab.select(&[1]);
    assert!(lab.refresh(NOW).is_some());
}
