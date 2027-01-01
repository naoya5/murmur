use super::*;

fn meetings() -> FixtureMeetings {
    FixtureMeetings(BTreeMap::from([(1, 1), (42, 1)]))
}

fn setup(rows: Vec<Row>) -> (Reminders, Fixture, Banner) {
    let mut policy = Reminders::default();
    let mut notice = Banner::default();
    policy.select(&[1], &mut notice);
    (
        policy,
        Fixture {
            access: Access::ReadGranted,
            rows: Some(rows),
            reads: 0,
        },
        notice,
    )
}

#[test]
fn disabled_never_even_checks_permission() {
    struct Forbidden;
    impl CalendarPort for Forbidden {
        fn access(&self) -> Access {
            panic!("queried while disabled");
        }
        fn read_window(&mut self, _: &BTreeSet<Calendar>, _: i64, _: i64) -> Option<Vec<Row>> {
            unreachable!()
        }
    }
    let mut p = Reminders::default();
    let mut b = Banner::default();
    p.refresh(0, &mut Forbidden, &mut b);
    p.select(&[], &mut b);
    p.refresh(0, &mut Forbidden, &mut b);
    assert_eq!((b.shown, b.withdrawn), (0, 0));
}

#[test]
fn revoke_disconnect_and_switch_clear_old_notification_actions() {
    for action in 0..3 {
        let (mut p, mut src, mut b) = setup(vec![row(1, 10, Response::Accepted)]);
        p.refresh(0, &mut src, &mut b);
        let old = p.choices()[0].1;
        match action {
            0 => {
                src.access = Access::NoReadGrant;
                p.refresh(0, &mut src, &mut b);
            }
            1 => p.disconnect(&mut b),
            _ => p.select(&[2], &mut b),
        }
        src.access = Access::ReadGranted;
        assert!(
            p.explicitly_associate(old, pick(1), &meetings(), 0, &mut src, &mut b)
                .is_none()
        );
        assert_eq!(src.reads, if action == 2 { 2 } else { 1 });
        assert_eq!((b.shown, b.withdrawn), (1, 1));
        p.select(&[1], &mut b);
        p.refresh(0, &mut src, &mut b);
        assert!(
            p.explicitly_associate(old, pick(1), &meetings(), 0, &mut src, &mut b)
                .is_none()
        );
    }
}

#[test]
fn exact_selection_and_bounded_absolute_window_are_enforced_even_for_bad_responses() {
    struct Leaky;
    impl CalendarPort for Leaky {
        fn access(&self) -> Access {
            Access::ReadGranted
        }
        fn read_window(&mut self, sel: &BTreeSet<Calendar>, a: i64, z: i64) -> Option<Vec<Row>> {
            assert_eq!(sel, &BTreeSet::from([1]));
            assert_eq!((a, z), (970, 1300));
            Some(vec![
                Row {
                    calendar: 9,
                    ..row(1, 1010, Response::Accepted)
                },
                row(2, 969, Response::Accepted),
                row(3, 1301, Response::Organizer),
                Row {
                    end: 999,
                    ..row(4, 980, Response::Accepted)
                },
                Row {
                    confirmed_timed_meeting: false,
                    ..row(5, 1010, Response::Accepted)
                },
                Row {
                    end: 1020,
                    ..row(6, 1020, Response::Accepted)
                },
                row(7, 970, Response::Organizer),
                row(8, 1300, Response::Accepted),
            ])
        }
    }
    let (mut p, _, mut b) = setup(Vec::new());
    p.refresh(1000, &mut Leaky, &mut b);
    assert_eq!(
        p.choices().iter().map(|x| x.0).collect::<Vec<_>>(),
        [970, 1300]
    );
}

#[test]
fn duplicate_conflicts_ambiguous_times_and_recurrences() {
    let (mut p, mut src, mut b) = setup(vec![
        row(1, 100, Response::Accepted),
        row(1, 100, Response::Accepted),
        row(1, 200, Response::Organizer),
        row(2, 150, Response::Accepted),
        row(2, 150, Response::Declined),
        row(3, 160, Response::Unconfirmed),
        row(4, 170, Response::Accepted),
        row(5, 170, Response::Accepted),
    ]);
    p.refresh(0, &mut src, &mut b);
    assert_eq!(
        p.choices().iter().map(|x| x.0).collect::<Vec<_>>(),
        [100, 200]
    );
    let old = p.choices()[0].1;
    src.rows.as_mut().unwrap().reverse();
    p.refresh(0, &mut src, &mut b);
    assert_eq!(b.shown, 1);
    let link = p
        .explicitly_associate(old, pick(42), &meetings(), 5, &mut src, &mut b)
        .unwrap();
    assert_eq!(
        (link.meeting, link.occurrence.series, link.occurrence.start),
        (42, 1, 100)
    );
    assert!(
        p.explicitly_associate(old, pick(42), &meetings(), 5, &mut src, &mut b)
            .is_none()
    );
    assert_eq!(p.choices().len(), 1);
}

#[test]
fn zone_offsets_describe_one_instant_dst_repeated_hours_describe_two() {
    // 2026-11-01 01:30 New York occurs twice. The first is also 14:30 Tokyo.
    let day = 1793491200_i64; // 00:00 UTC
    let ny_summer = day + (1 + 4) * 3600 + 1800;
    let tokyo = day + (14 - 9) * 3600 + 1800;
    let ny_winter = day + (1 + 5) * 3600 + 1800;
    let (mut p, mut src, mut b) = setup(vec![
        row(1, ny_summer, Response::Accepted),
        row(1, tokyo, Response::Accepted),
        row(1, ny_winter, Response::Accepted),
    ]);
    p.refresh(ny_summer - 60, &mut src, &mut b);
    assert_eq!(p.choices().len(), 1);
    let old = p.choices()[0].1;
    p.refresh(ny_winter - 60, &mut src, &mut b);
    assert_eq!(p.choices()[0].0, ny_winter);
    assert!(
        p.explicitly_associate(old, pick(1), &meetings(), ny_winter - 60, &mut src, &mut b)
            .is_none()
    );
}

#[test]
fn stale_offline_oversized_or_newly_declined_event_is_not_actionable() {
    for reason in 0..5 {
        let (mut p, mut src, mut b) = setup(vec![row(1, 100, Response::Accepted)]);
        p.refresh(0, &mut src, &mut b);
        let old = p.choices()[0].1;
        match reason {
            0 => src.access = Access::Unavailable,
            1 => src.rows = None,
            2 => src.rows = Some(vec![row(1, 100, Response::Accepted); 129]),
            3 => src.rows = Some(vec![row(1, 100, Response::Declined)]),
            _ => src.rows = Some(vec![row(1, 110, Response::Accepted)]),
        }
        assert!(
            p.explicitly_associate(old, pick(1), &meetings(), 0, &mut src, &mut b)
                .is_none()
        );
        if reason < 4 {
            assert_eq!((b.shown, b.withdrawn), (1, 1));
        }
        if reason == 0 {
            assert_eq!(src.reads, 1);
        }
    }
}

#[test]
fn revoke_during_query_never_publishes_returned_rows() {
    struct Revoking(bool);
    impl CalendarPort for Revoking {
        fn access(&self) -> Access {
            if self.0 {
                Access::NoReadGrant
            } else {
                Access::ReadGranted
            }
        }
        fn read_window(&mut self, _: &BTreeSet<Calendar>, _: i64, _: i64) -> Option<Vec<Row>> {
            self.0 = true;
            Some(vec![row(1, 100, Response::Accepted)])
        }
    }
    let (mut p, _, mut b) = setup(Vec::new());
    p.refresh(0, &mut Revoking(false), &mut b);
    assert!(p.choices().is_empty());
    assert_eq!(b.shown, 0);
}

#[test]
fn missing_deleted_or_changed_meeting_cannot_consume_a_suggestion() {
    let (mut p, mut src, mut b) = setup(vec![row(1, 100, Response::Accepted)]);
    p.refresh(0, &mut src, &mut b);
    let choice = p.choices()[0].1;
    let mut db = meetings();
    let selected = pick(42);
    db.0.remove(&42);
    for missing in [pick(u64::MAX), selected] {
        assert!(
            p.explicitly_associate(choice, missing, &db, 0, &mut src, &mut b)
                .is_none()
        );
    }
    db.0.insert(42, 2);
    assert!(
        p.explicitly_associate(choice, selected, &db, 0, &mut src, &mut b)
            .is_none()
    );
    assert!(
        p.explicitly_associate(
            choice,
            PickedMeeting {
                id: 42,
                revision: 2
            },
            &db,
            0,
            &mut src,
            &mut b
        )
        .is_some()
    );
}

#[test]
fn clock_rollback_does_not_reoffer_an_associated_occurrence() {
    let (mut p, mut src, mut b) = setup(vec![
        row(1, 100, Response::Accepted),
        row(2, 500, Response::Accepted),
    ]);
    p.refresh(0, &mut src, &mut b);
    let choice = p.choices()[0].1;
    assert!(
        p.explicitly_associate(choice, pick(1), &meetings(), 0, &mut src, &mut b)
            .is_some()
    );
    p.refresh(-1000, &mut src, &mut b);
    p.refresh(0, &mut src, &mut b);
    assert!(p.choices().is_empty());
    p.refresh(400, &mut src, &mut b); // expires the dedup state and offers a different event
    assert_eq!(p.choices().len(), 1);
    p.refresh(0, &mut src, &mut b);
    assert!(p.choices().is_empty());
    assert_eq!(b.withdrawn, 2);
}
