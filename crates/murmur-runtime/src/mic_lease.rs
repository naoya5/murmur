//! The microphone is one resource shared by four features, so one owner holds it at a time.
//!
//! What: an atomic lease (`try_acquire`) carrying a holder tag; dropping the lease frees the
//! microphone. Dictation (main and alternate language), translation, annotations and Meetings all
//! take it before they open a device, warm the engine or ask for permission. An explicitly muted
//! meeting keeps a primary reservation and can lend one exclusive physical lease to dictation.
//!
//! Why: two features must never open the microphone together. Meetings would record a dictation's
//! audio, a dictation would start mid-meeting, and the system prompt would race. A stale UI
//! snapshot cannot answer "is the microphone in use", so the answer lives here, with the handle
//! that holds it. The critical section is one short mutex, never held across I/O or a permission
//! wait.
//!
//! Where: `App` owns one `Arc<MicArbiter>`; `controller.rs` takes it before opening the
//! microphone, `meetings.rs` before asking for permission, and the shell shows a localized notice
//! when a start is refused.

use std::sync::{Arc, Mutex};

/// Which feature is requesting the microphone; only ordinary dictation may borrow during mute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    Dictation,
    Translation,
    Annotation,
    Meeting,
    /// Excludes capture during explicit offline clip enrollment; never opens the device.
    HaasEnrollment,
}

/// The shared microphone. One holder at a time.
#[derive(Debug, Default)]
struct Slot {
    primary: Option<Holder>,
    dictation_allowed: bool,
    borrowed: bool,
}

/// A muted meeting may reserve the resource while lending physical ownership to one dictation.
#[derive(Debug, Default)]
pub struct MicArbiter {
    slot: Arc<Mutex<Slot>>,
}

impl MicArbiter {
    pub fn new() -> MicArbiter {
        MicArbiter {
            slot: Arc::new(Mutex::new(Slot::default())),
        }
    }

    /// Takes the microphone, or returns `None` when another feature holds it. The critical
    /// section is a field write.
    pub fn try_acquire(&self, holder: Holder) -> Option<MicLease> {
        let mut slot = self.slot.lock().ok()?;
        if slot.borrowed {
            return None;
        }
        let borrowed = match slot.primary {
            None => {
                slot.primary = Some(holder);
                false
            }
            Some(Holder::Meeting) if slot.dictation_allowed && holder == Holder::Dictation => {
                slot.borrowed = true;
                true
            }
            Some(_) => return None,
        };
        Some(MicLease {
            holder,
            borrowed,
            slot: Arc::clone(&self.slot),
        })
    }

    /// Who holds it now, for the log line of a refusal.
    pub fn current(&self) -> Option<Holder> {
        self.slot.lock().ok().and_then(|slot| {
            if slot.borrowed {
                Some(Holder::Dictation)
            } else {
                slot.primary
            }
        })
    }
}

/// The microphone, held. Dropping it frees the microphone for the next feature.
#[derive(Debug)]
pub struct MicLease {
    holder: Holder,
    borrowed: bool,
    slot: Arc<Mutex<Slot>>,
}

impl MicLease {
    pub fn holder(&self) -> Holder {
        self.holder
    }

    /// Called by the meeting only after a physical close ACK and durable checkpoint.
    /// Keeping the primary reservation excludes every feature except ordinary dictation.
    pub(crate) fn allow_dictation(&self) -> bool {
        let Ok(mut slot) = self.slot.lock() else {
            return false;
        };
        if self.holder != Holder::Meeting || slot.primary != Some(Holder::Meeting) {
            return false;
        }
        slot.dictation_allowed = true;
        true
    }

    /// Loan to the gesture that initiated a confirmed close, without opening the public
    /// manual-mute lending path to a second press.
    pub(crate) fn lend_exclusively(&self) -> Option<MicLease> {
        let mut slot = self.slot.lock().ok()?;
        if self.holder != Holder::Meeting
            || slot.primary != Some(Holder::Meeting)
            || slot.dictation_allowed
            || slot.borrowed
        {
            return None;
        }
        slot.borrowed = true;
        Some(MicLease {
            holder: Holder::Dictation,
            borrowed: true,
            slot: self.slot.clone(),
        })
    }

    /// Atomic unmute check: no admitted dictation can race the device reopening.
    /// A failed check leaves the microphone muted until another explicit user request.
    pub(crate) fn try_block_dictation(&self) -> bool {
        let Ok(mut slot) = self.slot.lock() else {
            return false;
        };
        if self.holder != Holder::Meeting || slot.primary != Some(Holder::Meeting) || slot.borrowed
        {
            return false;
        }
        slot.dictation_allowed = false;
        true
    }

    /// Stop/disable forbids further loans without cancelling an already-owned dictation.
    pub(crate) fn revoke_dictation(&self) {
        if self.holder == Holder::Meeting
            && let Ok(mut slot) = self.slot.lock()
            && slot.primary == Some(Holder::Meeting)
        {
            slot.dictation_allowed = false;
        }
    }

    pub(crate) fn dictation_active(&self) -> bool {
        self.holder == Holder::Meeting && self.slot.lock().map_or(true, |slot| slot.borrowed)
    }
}

impl Drop for MicLease {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.slot.lock() {
            if self.borrowed {
                slot.borrowed = false;
            } else if slot.primary == Some(self.holder) {
                slot.primary = None;
                slot.dictation_allowed = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_holder_at_a_time() {
        let arbiter = MicArbiter::new();
        let lease = arbiter
            .try_acquire(Holder::Meeting)
            .expect("the first lease");
        assert!(arbiter.try_acquire(Holder::Dictation).is_none());
        assert_eq!(arbiter.current(), Some(Holder::Meeting));
        drop(lease);
        assert!(arbiter.current().is_none());
        let second = arbiter
            .try_acquire(Holder::Dictation)
            .expect("after release");
        assert_eq!(second.holder(), Holder::Dictation);
        drop(second);
        assert!(arbiter.try_acquire(Holder::Annotation).is_some());
    }

    #[test]
    fn muted_meeting_lends_only_dictation_and_resume_is_exclusive() {
        let arbiter = MicArbiter::new();
        let meeting = arbiter.try_acquire(Holder::Meeting).unwrap();
        assert!(arbiter.try_acquire(Holder::Dictation).is_none());
        assert!(meeting.allow_dictation());
        for holder in [
            Holder::Meeting,
            Holder::Annotation,
            Holder::Translation,
            Holder::HaasEnrollment,
        ] {
            assert!(arbiter.try_acquire(holder).is_none());
        }
        let dictation = Arc::new(arbiter.try_acquire(Holder::Dictation).unwrap());
        let owner = Arc::clone(&dictation);
        assert!(meeting.dictation_active());
        assert!(!meeting.try_block_dictation());
        drop(dictation);
        assert!(!meeting.try_block_dictation());
        assert!(arbiter.try_acquire(Holder::Dictation).is_none());
        drop(owner);
        assert!(!meeting.dictation_active());
        assert!(meeting.try_block_dictation());
        assert!(arbiter.try_acquire(Holder::Dictation).is_none());
        assert_eq!(arbiter.current(), Some(Holder::Meeting));
    }

    #[test]
    fn dictation_and_resume_race_has_only_one_winner() {
        use std::sync::Barrier;
        for _ in 0..16 {
            let arbiter = Arc::new(MicArbiter::new());
            let meeting = arbiter.try_acquire(Holder::Meeting).unwrap();
            assert!(meeting.allow_dictation());
            let barrier = Arc::new(Barrier::new(2));
            let worker = std::thread::spawn({
                let arbiter = Arc::clone(&arbiter);
                let barrier = Arc::clone(&barrier);
                move || {
                    barrier.wait();
                    arbiter.try_acquire(Holder::Dictation)
                }
            });
            barrier.wait();
            let resumed = meeting.try_block_dictation();
            let dictation = worker.join().unwrap();
            assert_eq!(resumed, dictation.is_none());
            if !resumed {
                drop(dictation);
                assert!(meeting.try_block_dictation());
            }
        }
    }

    #[test]
    fn stopping_meeting_does_not_release_the_active_dictation_owner() {
        let arbiter = MicArbiter::new();
        let meeting = arbiter.try_acquire(Holder::Meeting).unwrap();
        assert!(meeting.allow_dictation());
        let dictation = arbiter.try_acquire(Holder::Dictation).unwrap();
        meeting.revoke_dictation();
        drop(meeting);
        assert_eq!(arbiter.current(), Some(Holder::Dictation));
        assert!(arbiter.try_acquire(Holder::Meeting).is_none());
        assert!(arbiter.try_acquire(Holder::Translation).is_none());
        drop(dictation);
        let next = arbiter.try_acquire(Holder::Meeting).unwrap();
        assert!(arbiter.try_acquire(Holder::Dictation).is_none());
        assert!(!next.dictation_active());
    }

    #[test]
    fn two_arbiters_do_not_share_a_slot() {
        // A test app and the real app each own one; a lease only frees its own arbiter.
        let first = MicArbiter::new();
        let second = MicArbiter::new();
        let lease = first.try_acquire(Holder::Translation).expect("a lease");
        assert!(second.try_acquire(Holder::Meeting).is_some());
        drop(lease);
        assert!(first.current().is_none());
    }
}
