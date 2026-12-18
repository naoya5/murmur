//! The microphone is one resource shared by four features, so one owner holds it at a time.
//!
//! What: an atomic lease (`try_acquire`) carrying a holder tag; dropping the lease frees the
//! microphone. Dictation (main and alternate language), translation, annotations and Meetings all
//! take it before they open a device, warm the engine or ask for permission.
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

/// Who holds the microphone. Only used for diagnostics: a refusal is a refusal.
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
pub struct MicArbiter {
    slot: Arc<Mutex<Option<Holder>>>,
}

impl MicArbiter {
    pub fn new() -> MicArbiter {
        MicArbiter {
            slot: Arc::new(Mutex::new(None)),
        }
    }

    /// Takes the microphone, or returns `None` when another feature holds it. The critical
    /// section is a field write.
    pub fn try_acquire(&self, holder: Holder) -> Option<MicLease> {
        let mut slot = self.slot.lock().ok()?;
        if slot.is_some() {
            return None;
        }
        *slot = Some(holder);
        Some(MicLease {
            holder,
            slot: Arc::clone(&self.slot),
        })
    }

    /// Who holds it now, for the log line of a refusal.
    pub fn current(&self) -> Option<Holder> {
        self.slot.lock().ok().and_then(|slot| *slot)
    }
}

/// The microphone, held. Dropping it frees the microphone for the next feature.
#[derive(Debug)]
pub struct MicLease {
    holder: Holder,
    slot: Arc<Mutex<Option<Holder>>>,
}

impl MicLease {
    pub fn holder(&self) -> Holder {
        self.holder
    }
}

impl Drop for MicLease {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.slot.lock()
            && *slot == Some(self.holder)
        {
            *slot = None;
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
