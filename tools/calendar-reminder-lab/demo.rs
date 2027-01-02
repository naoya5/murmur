//! Calendar reminder proof. The only implementation of each port is an in-memory fixture.
mod coordinator;
#[cfg(test)]
mod coordinator_tests;
mod policy;
#[cfg(test)]
mod tests;
mod walkthrough;

use policy::*;
use std::collections::{BTreeMap, BTreeSet};

struct FixtureMeetings(BTreeMap<u64, u64>);
impl MeetingPort for FixtureMeetings {
    fn still_exists(&self, pick: PickedMeeting) -> bool {
        self.0.get(&pick.id) == Some(&pick.revision)
    }
}
fn pick(id: u64) -> PickedMeeting {
    PickedMeeting { id, revision: 1 }
}

struct Fixture {
    access: Access,
    rows: Option<Vec<Row>>,
    reads: usize,
}
impl CalendarPort for Fixture {
    fn access(&self) -> Access {
        self.access
    }
    fn read_window(
        &mut self,
        selected: &BTreeSet<Calendar>,
        first: i64,
        last: i64,
    ) -> Option<Vec<Row>> {
        self.reads += 1;
        Some(
            self.rows
                .as_ref()?
                .iter()
                .copied()
                .filter(|r| selected.contains(&r.calendar) && (first..=last).contains(&r.key.start))
                .collect(),
        )
    }
}
#[derive(Default)]
struct Banner {
    shown: usize,
    withdrawn: usize,
}
impl NoticePort for Banner {
    fn show_generic(&mut self) {
        self.shown += 1;
    }
    fn withdraw(&mut self) {
        self.withdrawn += 1;
    }
}
fn row(series: u64, start: i64, response: Response) -> Row {
    Row {
        calendar: 1,
        key: Occurrence { series, start },
        end: start + 900,
        response,
        confirmed_timed_meeting: true,
    }
}
fn main() {
    if std::env::args().nth(1).as_deref() == Some("--walkthrough") {
        walkthrough::render();
        return;
    }
    let mut p = Reminders::default();
    let mut b = Banner::default();
    let mut source = Fixture {
        access: Access::ReadGranted,
        rows: Some(vec![
            row(1, 100, Response::Accepted),
            row(1, 100, Response::Organizer),
            row(2, 110, Response::Unconfirmed),
            row(3, 120, Response::Declined),
        ]),
        reads: 0,
    };
    p.refresh(50, &mut source, &mut b);
    println!("Off: {} calendar reads.", source.reads);
    p.select(&[1], &mut b);
    p.refresh(50, &mut source, &mut b);
    if b.shown == 1 {
        println!("Private preview: Open Murmur to review a suggestion.");
    }
    if let Some((_, choice)) = p.choices().first().copied() {
        let linked = p
            .explicitly_associate(
                choice,
                pick(7),
                &FixtureMeetings(BTreeMap::from([(7, 1)])),
                60,
                &mut source,
                &mut b,
            )
            .is_some_and(|link| link.meeting == 7 && link.occurrence.series == 1);
        println!("Explicit fixture selection associated: {linked}. No recording started.");
    }
    source.access = Access::Unavailable;
    p.refresh(65, &mut source, &mut b);
    source.access = Access::NoReadGrant;
    p.refresh(70, &mut source, &mut b);
    println!("Permission revoked: {} choices.", p.choices().len());
}
