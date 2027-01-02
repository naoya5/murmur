//! A synchronous, in-memory policy experiment. No EventKit, notifications, persistence or audio.
use std::collections::{BTreeMap, BTreeSet};

pub type Calendar = u32;
type Instant = i64; // UTC seconds; local wall-clock labels are never identity.
pub const MAX_LEAD: Instant = 300;
pub const LATE_GRACE: Instant = 30;
pub const MAX_ROWS: usize = 128;

// Opaque handles are scoped to one adapter session. A series has one identity, but two
// recurrences are distinct. The adapter must not derive identity from a title or an invite URL.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Occurrence {
    pub series: u64,
    pub start: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Response {
    Accepted,
    Organizer,
    Declined,
    Unconfirmed,
}

#[derive(Clone, Copy)]
pub struct Row {
    pub calendar: Calendar,
    pub key: Occurrence,
    pub end: Instant,
    pub response: Response,
    pub confirmed_timed_meeting: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    ReadGranted,
    NoReadGrant, // Not determined, write-only, denied, restricted or unknown.
    Unavailable,
}

pub trait CalendarPort {
    // Status only. This port deliberately has no request-authorization or write method.
    fn access(&self) -> Access;
    // Return None for incomplete/truncated/stale data. Never use an all-calendars predicate.
    fn read_window(
        &mut self,
        calendars: &BTreeSet<Calendar>,
        first: Instant,
        last: Instant,
    ) -> Option<Vec<Row>>;
}

// The fake delivery port cannot accept event text, ids or a callback that starts recording.
pub trait NoticePort {
    fn show_generic(&mut self);
    fn withdraw(&mut self);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Choice(pub(crate) u64);
// The private picker pins the revision while it is visible. A deleted/recreated or
// edited meeting is not the one the user selected.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PickedMeeting {
    pub id: u64,
    pub revision: u64,
}
pub trait MeetingPort {
    fn still_exists(&self, pick: PickedMeeting) -> bool;
}
pub struct Link {
    pub meeting: u64,
    pub occurrence: Occurrence,
}

#[derive(Default)]
pub struct Reminders {
    calendars: BTreeSet<Calendar>,
    live: BTreeMap<Occurrence, Choice>,
    used: BTreeSet<Occurrence>,
    last_choice: u64,
    high_water: Option<Instant>,
    visible: bool,
}

impl Reminders {
    pub(crate) fn clear_choices(&mut self, notice: &mut impl NoticePort) {
        self.live.clear();
        if self.visible {
            notice.withdraw();
            self.visible = false;
        }
    }

    pub fn disconnect(&mut self, notice: &mut impl NoticePort) {
        self.calendars.clear();
        self.used.clear();
        self.high_water = None;
        self.clear_choices(notice);
    }

    // The experiment equates explicit Connect + selection with this single action.
    // Empty selection is off. Newly discovered calendars are never selected implicitly.
    pub fn select(&mut self, selected: &[Calendar], notice: &mut impl NoticePort) {
        self.disconnect(notice);
        self.calendars.extend(selected.iter().copied());
    }

    fn can_read(&mut self, port: &impl CalendarPort, notice: &mut impl NoticePort) -> bool {
        if self.calendars.is_empty() {
            return false;
        }
        match port.access() {
            Access::ReadGranted => true,
            Access::NoReadGrant => {
                self.disconnect(notice);
                false
            }
            Access::Unavailable => {
                self.clear_choices(notice);
                false
            }
        }
    }

    pub fn refresh(
        &mut self,
        now: Instant,
        port: &mut impl CalendarPort,
        notice: &mut impl NoticePort,
    ) {
        if !self.can_read(port, notice) {
            return;
        }
        // A rewound wall clock must not resurrect an occurrence whose dedup state expired.
        if self.high_water.is_some_and(|last| now < last) {
            self.clear_choices(notice);
            return;
        }
        self.high_water = Some(now);
        let first = now.saturating_sub(LATE_GRACE);
        let last = now.saturating_add(MAX_LEAD);
        self.used.retain(|k| k.start >= first && k.start <= last);
        let rows = port.read_window(&self.calendars, first, last);
        if !self.can_read(port, notice) {
            return;
        }
        let Some(rows) = rows.filter(|rows| rows.len() <= MAX_ROWS) else {
            self.clear_choices(notice);
            return;
        };

        let mut eligible = BTreeMap::new();
        for row in rows {
            if !self.calendars.contains(&row.calendar) || !(first..=last).contains(&row.key.start) {
                continue;
            }
            let yes = row.confirmed_timed_meeting
                && matches!(row.response, Response::Accepted | Response::Organizer)
                && row.end > now.max(row.key.start);
            // Conflicting copies fail closed, independent of source order.
            *eligible.entry(row.key).or_insert(true) &= yes;
        }
        // The picker shows times only. A collision cannot identify a meeting safely.
        let mut unique_times = BTreeMap::new();
        for (key, yes) in &eligible {
            if *yes {
                unique_times
                    .entry(key.start)
                    .and_modify(|unique| *unique = false)
                    .or_insert(true);
            }
        }
        let mut live = BTreeMap::new();
        for (key, yes) in eligible {
            if !yes || unique_times.get(&key.start) != Some(&true) || self.used.contains(&key) {
                continue;
            }
            if let Some(&choice) = self.live.get(&key) {
                live.insert(key, choice);
            } else if let Some(next) = self.last_choice.checked_add(1) {
                self.last_choice = next;
                live.insert(key, Choice(next));
            }
        }
        self.live = live;
        let visible = !self.live.is_empty();
        if visible && !self.visible {
            notice.show_generic();
        } else if !visible && self.visible {
            notice.withdraw();
        }
        self.visible = visible;
    }

    // Private picker: display a time only. Tokens stay inside this process.
    pub fn choices(&self) -> Vec<(Instant, Choice)> {
        let mut choices: Vec<_> = self.live.iter().map(|(k, c)| (k.start, *c)).collect();
        choices.sort_unstable_by_key(|(time, _)| *time);
        choices
    }

    pub fn explicitly_associate(
        &mut self,
        choice: Choice,
        picked: PickedMeeting,
        meetings: &impl MeetingPort,
        now: Instant,
        port: &mut impl CalendarPort,
        notice: &mut impl NoticePort,
    ) -> Option<Link> {
        self.refresh(now, port, notice);
        self.associate_current(choice, picked, meetings, notice)
    }

    // Only the fixture coordinator uses this after a newly completed, fenced snapshot.
    pub(crate) fn associate_current(
        &mut self,
        choice: Choice,
        picked: PickedMeeting,
        meetings: &impl MeetingPort,
        notice: &mut impl NoticePort,
    ) -> Option<Link> {
        let key = *self.live.iter().find(|(_, c)| **c == choice)?.0;
        if !meetings.still_exists(picked) {
            return None;
        }
        self.used.insert(key);
        self.live.remove(&key);
        if self.live.is_empty() {
            self.clear_choices(notice);
        }
        Some(Link {
            meeting: picked.id,
            occurrence: key,
        })
    }
}
