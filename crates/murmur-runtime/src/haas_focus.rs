//! Scoped local enrollment lifecycle. No file chooser, runtime activation, or microphone access.
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use murmur_core::ports::CancelToken;

use crate::adapters::haas_profile::{ProfileStore, Voiceprint};

#[derive(Default)]
struct State {
    generation: u64,
    enrollment: Option<CancelToken>,
    use_cancel: Option<CancelToken>,
}

pub(crate) struct FocusManager {
    state: Mutex<State>,
    store: ProfileStore,
}

pub(crate) struct Enrollment {
    generation: u64,
    pub cancel: CancelToken,
}

pub(crate) struct FocusUse {
    pub voiceprint: Arc<Voiceprint>,
    pub cancel: CancelToken,
}

impl FocusManager {
    pub fn new(data: &Path) -> Self {
        Self {
            state: Mutex::new(State::default()),
            store: ProfileStore::new(data),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn has_profile(&self) -> bool {
        self.store.load().is_ok()
    }

    pub fn has_entry(&self) -> bool {
        self.store.has_entry()
    }

    pub fn interrupt_enrollment(&self) {
        let mut state = self.lock();
        state.generation = state.generation.wrapping_add(1);
        if let Some(cancel) = state.enrollment.take() {
            cancel.cancel();
        }
    }

    pub fn begin_enrollment(&self, cancel: CancelToken) -> io::Result<Enrollment> {
        let mut state = self.lock();
        if cancel.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if state.enrollment.is_some() || self.has_entry() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        state.generation = state.generation.wrapping_add(1);
        state.enrollment = Some(cancel.clone());
        Ok(Enrollment {
            generation: state.generation,
            cancel,
        })
    }

    pub fn complete_enrollment(
        &self,
        ticket: Enrollment,
        voice: Option<&Voiceprint>,
    ) -> io::Result<()> {
        let mut state = self.lock();
        if state.generation != ticket.generation || ticket.cancel.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        state.enrollment = None;
        if let Some(voice) = voice {
            self.store.save_new(voice)?;
        }
        Ok(())
    }

    pub fn begin_use(&self) -> io::Result<FocusUse> {
        let mut state = self.lock();
        let voiceprint = Arc::new(self.store.load()?);
        if let Some(previous) = state.use_cancel.take() {
            previous.cancel();
        }
        let cancel = CancelToken::new();
        state.use_cancel = Some(cancel.clone());
        Ok(FocusUse { voiceprint, cancel })
    }

    pub fn revoke_use(&self) {
        if let Some(cancel) = self.lock().use_cancel.take() {
            cancel.cancel();
        }
    }

    pub fn forget(&self) -> io::Result<()> {
        let mut state = self.lock();
        state.generation = state.generation.wrapping_add(1);
        if let Some(cancel) = state.enrollment.take() {
            cancel.cancel();
        }
        if let Some(cancel) = state.use_cancel.take() {
            cancel.cancel();
        }
        // Hold the generation lock through removal; a cancelled request cannot publish later.
        self.store.forget()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn forget_revokes_pending_enrollment_and_active_use_without_resurrection() {
        let scratch =
            Scratch(std::env::temp_dir().join(format!("haas-focus-{}", uuid::Uuid::new_v4())));
        fs::create_dir(&scratch.0).unwrap();
        let manager = FocusManager::new(&scratch.0);
        let mut vector = vec![0.0; 192];
        vector[1] = 1.0;
        let profile = Voiceprint::from_values(vector).unwrap();
        let already_cancelled = CancelToken::new();
        already_cancelled.cancel();
        assert!(manager.begin_enrollment(already_cancelled).is_err());
        let stale = manager.begin_enrollment(CancelToken::new()).unwrap();
        manager.forget().unwrap();
        assert!(stale.cancel.is_cancelled());
        assert!(manager.complete_enrollment(stale, Some(&profile)).is_err());
        assert!(!manager.has_profile());
        let ticket = manager.begin_enrollment(CancelToken::new()).unwrap();
        manager.complete_enrollment(ticket, Some(&profile)).unwrap();
        let capture = manager.begin_use().unwrap();
        assert_eq!(capture.voiceprint.values()[1], 1.0);
        manager.revoke_use();
        assert!(capture.cancel.is_cancelled());
        let next = manager.begin_use().unwrap();
        manager.forget().unwrap();
        assert!(next.cancel.is_cancelled());
        assert!(manager.begin_use().is_err());
    }
}
