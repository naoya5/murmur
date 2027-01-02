//! Two-phase scheduling proof. A serial, fake platform boundary, not an EventKit adapter.
use crate::policy::*;
use std::collections::BTreeSet;

const DEADLINE: u64 = 5;

#[derive(Clone, Copy)]
pub struct Clock {
    pub utc: i64,
    pub tick: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Ticket(pub(crate) u64);

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Notice(pub(crate) u64);

pub struct Query {
    pub selected: BTreeSet<Calendar>,
    pub first: i64,
    pub last: i64,
}

#[derive(Clone, Copy)]
enum Intent {
    Refresh,
    OpenPicker,
    Associate(Choice, PickedMeeting),
}

struct Pending {
    ticket: Ticket,
    start: Clock,
    started: bool,
    intent: Intent,
}

#[derive(Default)]
struct Silent;
impl NoticePort for Silent {
    fn show_generic(&mut self) {}
    fn withdraw(&mut self) {}
}

// Apply the snapshot captured by the fake store, with the original policy's filtering.
// No additional external reads, hidden EventKit access, or notification delivery is possible.
struct Snapshot(Option<Vec<Row>>);
impl CalendarPort for Snapshot {
    fn access(&self) -> Access {
        Access::ReadGranted
    }
    fn read_window(&mut self, _: &BTreeSet<Calendar>, _: i64, _: i64) -> Option<Vec<Row>> {
        self.0.take()
    }
}

pub struct Lab {
    model: Reminders,
    selected: BTreeSet<Calendar>,
    access: Access,
    sequence: u64,
    high_water: Option<Clock>,
    pending: Option<Pending>,
    notice: Option<Notice>,
    picker: bool,
}

impl Default for Lab {
    fn default() -> Self {
        Self {
            model: Reminders::default(),
            selected: BTreeSet::new(),
            access: Access::NoReadGrant,
            sequence: 0,
            high_water: None,
            pending: None,
            notice: None,
            picker: false,
        }
    }
}

impl Lab {
    fn reset_view(&mut self) {
        self.pending = None;
        self.notice = None;
        self.picker = false;
        self.model.clear_choices(&mut Silent);
    }

    pub fn disconnect(&mut self) {
        self.reset_view();
        self.selected.clear();
        self.high_water = None;
        self.model.disconnect(&mut Silent);
    }

    // A simulated status observation, never an authorization request. An observed
    // loss of read permission destroys selection even if a grant returns later.
    pub fn access_changed(&mut self, access: Access) {
        if self.access == access {
            return;
        }
        self.access = access;
        match access {
            Access::NoReadGrant => self.disconnect(),
            _ => self.reset_view(),
        }
    }

    pub fn select(&mut self, selected: &[Calendar]) {
        self.disconnect();
        if self.access == Access::ReadGranted {
            self.selected.extend(selected.iter().copied());
            self.model.select(selected, &mut Silent);
        }
    }

    pub fn store_changed(&mut self) {
        self.reset_view();
    }

    pub fn selection_size(&self) -> usize {
        self.selected.len()
    }

    pub fn notice(&self) -> Option<Notice> {
        self.notice
    }

    pub fn choices(&self) -> Vec<(i64, Choice)> {
        if self.picker && self.pending.is_none() {
            self.model.choices()
        } else {
            Vec::new()
        }
    }

    fn ready(&self) -> bool {
        self.access == Access::ReadGranted && !self.selected.is_empty()
    }

    // Observe only current-generation operations. Old receipts must never advance
    // or reset this session fence. The actual read and publication are both observed.
    fn observe(&mut self, now: Clock) -> bool {
        if self
            .high_water
            .is_some_and(|last| now.utc < last.utc || now.tick < last.tick)
        {
            return false;
        }
        self.high_water = Some(now);
        true
    }

    fn begin(&mut self, start: Clock, intent: Intent) -> Option<Ticket> {
        if !self.ready() {
            return None;
        }
        if !self.observe(start) {
            self.reset_view();
            return None;
        }
        self.notice = None;
        let Some(next) = self.sequence.checked_add(1) else {
            self.reset_view();
            return None;
        };
        self.sequence = next;
        let ticket = Ticket(self.sequence);
        self.pending = Some(Pending {
            ticket,
            start,
            started: false,
            intent,
        });
        Some(ticket)
    }

    pub fn refresh(&mut self, now: Clock) -> Option<Ticket> {
        self.begin(now, Intent::Refresh)
    }

    // A notification carries a process-local notice nonce, no occurrence or meeting ID.
    // It opens only the private picker, and only after a new valid snapshot.
    pub fn tap_notice(&mut self, notice: Notice, now: Clock) -> Option<Ticket> {
        if self.notice != Some(notice) {
            return None;
        }
        self.begin(now, Intent::OpenPicker)
    }

    pub fn choose(&mut self, choice: Choice, picked: PickedMeeting, now: Clock) -> Option<Ticket> {
        if !self.choices().iter().any(|(_, offered)| *offered == choice) {
            return None;
        }
        self.begin(now, Intent::Associate(choice, picked))
    }

    fn current(&self, ticket: Ticket) -> bool {
        self.ready()
            && self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.ticket == ticket)
    }

    fn within_deadline(&self, now: Clock) -> bool {
        self.pending.as_ref().is_some_and(|pending| {
            let wall_elapsed = now.utc.checked_sub(pending.start.utc);
            now.tick
                .checked_sub(pending.start.tick)
                .is_some_and(|dt| dt <= DEADLINE)
                && wall_elapsed.is_some_and(|dt| (0..=DEADLINE as i64).contains(&dt))
        })
    }

    // Called by the fixture immediately before its simulated store read. An old or
    // twice-used ticket cannot launch a read. No nil/all-calendars predicate exists.
    pub fn before_read(&mut self, ticket: Ticket, now: Clock) -> Option<Query> {
        if !self.current(ticket) || self.pending.as_ref().is_some_and(|p| p.started) {
            return None;
        }
        if !self.observe(now) || !self.within_deadline(now) {
            self.reset_view();
            return None;
        }
        let pending = self.pending.as_mut()?;
        pending.started = true;
        Some(Query {
            selected: self.selected.clone(),
            first: pending.start.utc.saturating_sub(LATE_GRACE),
            last: pending.start.utc.saturating_add(MAX_LEAD),
        })
    }

    // The fixture sends permission/change observations before completion.
    // A native implementation must enforce this on a serial executor with a
    // fresh grant check before the actual read and again before publication.
    pub fn complete(
        &mut self,
        ticket: Ticket,
        now: Clock,
        rows: Option<Vec<Row>>,
        meetings: &impl MeetingPort,
    ) -> Option<Link> {
        if !self.current(ticket) {
            return None;
        }
        if !self.pending.as_ref().is_some_and(|p| p.started)
            || !self.observe(now)
            || !self.within_deadline(now)
        {
            self.reset_view();
            return None;
        }
        let pending = self.pending.take()?;
        let rows = rows.filter(|rows| rows.len() <= MAX_ROWS).map(|rows| {
            rows.into_iter()
                .filter(|row| {
                    row.key.start >= pending.start.utc.saturating_sub(LATE_GRACE)
                        && row.key.start <= pending.start.utc.saturating_add(MAX_LEAD)
                })
                .collect()
        });
        self.model
            .refresh(now.utc, &mut Snapshot(rows), &mut Silent);
        if matches!(pending.intent, Intent::OpenPicker) {
            self.picker = true;
        }
        let link = match pending.intent {
            Intent::Associate(choice, picked) if self.picker => {
                self.model
                    .associate_current(choice, picked, meetings, &mut Silent)
            }
            _ => None,
        };
        if self.model.choices().is_empty() {
            self.picker = false;
        } else if !self.picker {
            // Only one generic notice; old notice actions fail after replacement.
            self.notice = Some(Notice(ticket.0));
        }
        link
    }
}
