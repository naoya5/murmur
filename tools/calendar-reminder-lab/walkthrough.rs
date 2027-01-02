//! Fixed synthetic scenario traces consumed by the HTML preview. No arbitrary input.
use crate::coordinator::*;
use crate::policy::*;
use crate::{FixtureMeetings, pick, row};
use std::collections::BTreeMap;

struct Demo {
    lab: Lab,
    reads: usize,
    linked: bool,
    db: FixtureMeetings,
}

impl Default for Demo {
    fn default() -> Self {
        Self {
            lab: Lab::default(),
            reads: 0,
            linked: false,
            db: FixtureMeetings(BTreeMap::from([(7, 1)])),
        }
    }
}
const NOW: Clock = Clock { utc: 0, tick: 0 };

impl Demo {
    fn read(&mut self, ticket: Ticket) -> Option<Vec<Row>> {
        let query = self.lab.before_read(ticket, NOW)?;
        self.reads += 1;
        Some(
            vec![
                row(1, 120, Response::Accepted),
                row(2, 180, Response::Declined),
                row(3, 240, Response::Unconfirmed),
                Row {
                    calendar: 2,
                    ..row(4, 300, Response::Accepted)
                },
            ]
            .into_iter()
            .filter(|row| {
                query.selected.contains(&row.calendar)
                    && (query.first..=query.last).contains(&row.key.start)
            })
            .collect(),
        )
    }
    fn finish(&mut self, ticket: Ticket, result: Option<Vec<Row>>) {
        self.linked |= self.lab.complete(ticket, NOW, result, &self.db).is_some();
    }
    fn roundtrip(&mut self, ticket: Option<Ticket>) {
        if let Some(ticket) = ticket {
            let result = self.read(ticket);
            self.finish(ticket, result);
        }
    }
    fn snapshot(&self, phase: &'static str, access: &'static str) {
        // Only compile-time scene labels and measured aggregate outcomes. No event text/IDs.
        print!(
            "{{\"phase\":\"{phase}\",\"access\":\"{access}\",\"selected\":{},\"reads\":{},\"notice\":{},\"choices\":{},\"linked\":{}}}",
            self.lab.selection_size(),
            self.reads,
            self.lab.notice().is_some(),
            self.lab.choices().len(),
            self.linked
        );
    }
    fn subsequent(&self, phase: &'static str, access: &'static str) {
        print!(",");
        self.snapshot(phase, access);
    }
}

// A deterministic fixture transcript, not a JS reimplementation of selection or consent.
pub fn render() {
    let mut d = Demo::default();
    print!("[{{\"scenario\":\"normal\",\"steps\":[");
    d.snapshot("off", "off");
    d.lab.access_changed(Access::ReadGranted);
    d.subsequent("connect", "granted");
    d.lab.select(&[1]);
    d.subsequent("selected", "granted");
    let refresh = d.lab.refresh(NOW);
    d.roundtrip(refresh);
    d.subsequent("notice", "granted");
    if let Some(notice) = d.lab.notice() {
        let open = d.lab.tap_notice(notice, NOW);
        d.roundtrip(open);
    }
    d.subsequent("picker", "granted");
    if let Some((_, choice)) = d.lab.choices().first() {
        let association = d.lab.choose(*choice, pick(7), NOW);
        d.roundtrip(association);
    }
    d.subsequent("linked", "granted");
    print!("]}},{{\"scenario\":\"revoke\",\"steps\":[");
    let mut d = Demo::default();
    d.lab.access_changed(Access::ReadGranted);
    d.lab.select(&[1]);
    d.snapshot("selected", "granted");
    let refresh = d.lab.refresh(NOW);
    d.roundtrip(refresh);
    d.subsequent("notice", "granted");
    if let Some(notice) = d.lab.notice() {
        if let Some(open) = d.lab.tap_notice(notice, NOW) {
            let delayed = d.read(open);
            d.subsequent("pending", "granted");
            d.lab.access_changed(Access::NoReadGrant);
            d.subsequent("revoked", "revoked");
            d.finish(open, delayed);
            d.subsequent("discarded", "revoked");
            let old_action = d.lab.tap_notice(notice, NOW);
            d.roundtrip(old_action);
        }
    }
    d.lab.access_changed(Access::ReadGranted);
    d.subsequent("regrant", "granted");
    print!("]}},{{\"scenario\":\"offline\",\"steps\":[");
    let mut d = Demo::default();
    d.lab.access_changed(Access::ReadGranted);
    d.lab.select(&[1]);
    d.snapshot("selected", "granted");
    let refresh = d.lab.refresh(NOW);
    d.roundtrip(refresh);
    d.subsequent("notice", "granted");
    d.lab.access_changed(Access::Unavailable);
    d.subsequent("offline", "offline");
    d.lab.access_changed(Access::ReadGranted);
    let refresh = d.lab.refresh(NOW);
    d.roundtrip(refresh);
    d.subsequent("recovered", "granted");
    print!("]}},{{\"scenario\":\"change\",\"steps\":[");
    let mut d = Demo::default();
    d.lab.access_changed(Access::ReadGranted);
    d.lab.select(&[1]);
    d.snapshot("selected", "granted");
    let refresh = d.lab.refresh(NOW);
    d.roundtrip(refresh);
    d.subsequent("notice", "granted");
    if let Some(notice) = d.lab.notice() {
        if let Some(open) = d.lab.tap_notice(notice, NOW) {
            let delayed = d.read(open);
            d.subsequent("pending", "granted");
            d.lab.store_changed();
            d.subsequent("changed", "granted");
            d.finish(open, delayed);
            d.subsequent("discarded", "granted");
        }
    }
    println!("]}}]");
}
