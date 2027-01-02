//! A synthetic browser-site policy. Built only as a Cargo test target.
//! The port has no API for full URLs, page/field text, clipboard, or paste.

use std::rc::Rc;

use murmur_core::settings::{DictationStyle, MAX_DICTATION_PROFILES};

const BROWSER: &str = "com.google.Chrome";

// Opaque, process-local IDs, not titles, URLs, or DOM selectors. Continuity
// changes on navigation, focus/permission loss, or an away-and-back transition.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Target {
    process_instance: u64,
    window: u64,
    tab: u64,
    document: u64,
    field: u64,
    continuity: u64,
}

#[derive(Clone, Copy)]
struct Surface<'a> {
    signed_browser: &'a str,
    permission: Option<bool>,
    private_tab: Option<bool>,
    secure_input: Option<bool>,
    editable_nonsecret: Option<bool>,
    target: Option<Target>,
}

impl Surface<'_> {
    fn eligible(self) -> Option<Target> {
        let target = self.target?;
        (self.signed_browser == BROWSER
            && self.permission == Some(true)
            && self.private_tab == Some(false)
            && self.secure_input == Some(false)
            && self.editable_nonsecret == Some(true)
            && [
                target.process_instance,
                target.window,
                target.tab,
                target.document,
                target.field,
                target.continuity,
            ]
            .into_iter()
            .all(|id| id != 0))
        .then_some(target)
    }
}

// Adapter contract: this is the browser-parsed committed HTTPS authority, not
// an address-bar string. A pending navigation cannot supply this proof.
#[derive(Clone, Copy)]
struct Authority<'a> {
    target: Target,
    https: bool,
    userinfo_absent: Option<bool>,
    port: Option<u16>,
    hostname: &'a str,
}

trait Source {
    fn surface(&mut self) -> Option<Surface<'_>>;
    // Verify eligibility and target at the point of reading; return None without
    // fetching a hostname if either changed. A post-read check cannot undo a read.
    fn authority(&mut self, target: Target) -> Option<Authority<'_>>;
}

// Accept a deliberately small hostname language. No globs, userinfo, ports,
// paths, numeric/IP hosts, Unicode or punycode. A terminal DNS root dot is OK.
fn host(s: &str) -> Option<&str> {
    let s = s.strip_suffix('.').unwrap_or(s);
    if s.len() > 253 || !s.is_ascii() || !s.contains('.') {
        return None;
    }
    let tld = s.rsplit('.').next()?;
    if tld.len() < 2 || !tld.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    s.split('.')
        .all(|label| {
            let b = label.as_bytes();
            !label.is_empty()
                && label.len() <= 63
                && !b
                    .get(..4)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"xn--"))
                && b[0].is_ascii_alphanumeric()
                && b[b.len() - 1].is_ascii_alphanumeric()
                && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
        })
        .then_some(s)
}

#[derive(Default)]
struct Lab {
    // Only explicitly enrolled canonical hostnames stay in this in-memory lab.
    rules: Vec<(String, DictationStyle)>,
    active: Option<Snapshot>,
}

struct Ticket(Rc<()>);

struct Snapshot {
    recording: Rc<()>,
    target: Target,
    rule_index: usize,
}

#[derive(Debug, PartialEq)]
enum Finish {
    Inactive,
    Preview(DictationStyle),
    OriginalForManualCopy,
}

impl Lab {
    // Revocation, even followed immediately by identical re-enrolment, cannot
    // revive a recording. Invalid replacement also leaves the feature off.
    fn configure(&mut self, entries: &[(&str, DictationStyle)]) -> bool {
        self.rules.clear();
        self.active = None;
        if entries.len() > MAX_DICTATION_PROFILES {
            return false;
        }
        let mut rules: Vec<(String, DictationStyle)> = Vec::new();
        for &(name, style) in entries {
            let Some(name) = host(name) else { return false };
            if rules
                .iter()
                .any(|(other, _)| other.eq_ignore_ascii_case(name))
            {
                return false;
            }
            rules.push((name.to_ascii_lowercase(), style));
        }
        self.rules = rules;
        true
    }

    fn matched(
        &self,
        source: &mut impl Source,
        required: Option<Target>,
    ) -> Option<(Target, usize)> {
        let before = source.surface()?.eligible()?;
        if required.is_some_and(|expected| expected != before) {
            return None;
        }
        let a = source.authority(before)?;
        if a.target != before
            || !a.https
            || a.userinfo_absent != Some(true)
            || !matches!(a.port, None | Some(443))
        {
            return None;
        }
        let observed = host(a.hostname)?;
        let index = self
            .rules
            .iter()
            .position(|(h, _)| h.eq_ignore_ascii_case(observed))?;
        (source.surface()?.eligible()? == before).then_some((before, index))
    }

    // None means the lab has no opinion; existing Murmur rules stay in charge.
    // Explicit named modes/shortcuts always take precedence and perform zero probes.
    fn begin(&mut self, automatic_mode: bool, source: &mut impl Source) -> Option<Ticket> {
        self.active = None;
        if !automatic_mode || self.rules.is_empty() {
            return None;
        }
        let (target, rule_index) = self.matched(source, None)?;
        let recording = Rc::new(());
        self.active = Some(Snapshot {
            recording: Rc::clone(&recording),
            target,
            rule_index,
        });
        Some(Ticket(recording))
    }

    // "Preview" is data, not permission to write to a live application. A
    // stale completion never consumes a newer recording's candidate.
    fn finish(&mut self, ticket: Ticket, source: &mut impl Source) -> Finish {
        if !self
            .active
            .as_ref()
            .is_some_and(|s| Rc::ptr_eq(&s.recording, &ticket.0))
        {
            return Finish::Inactive;
        }
        let Some(snapshot) = self.active.take() else {
            return Finish::Inactive;
        };
        if self.matched(source, Some(snapshot.target)).map(|(_, i)| i) != Some(snapshot.rule_index)
        {
            return Finish::OriginalForManualCopy;
        }
        Finish::Preview(self.rules[snapshot.rule_index].1)
    }
}

#[cfg(test)]
mod tests;
