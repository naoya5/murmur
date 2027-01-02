//! Fences accepted settings writes against normal app termination, including explicit update Quit.
//! Acquire in the input handler, before posting work or waiting for another save. Release
//! after acknowledgement; quitting and accepting a new write are mutually exclusive.

use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct SettingsExitGate(Arc<Mutex<Gate>>);

#[derive(Default)]
struct Gate {
    pending: usize,
    closing: bool,
}

#[must_use]
pub struct PendingWrite(Arc<Mutex<Gate>>);

impl SettingsExitGate {
    pub fn begin(&self) -> Option<PendingWrite> {
        let mut gate = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if gate.closing {
            return None;
        }
        gate.pending += 1;
        Some(PendingWrite(Arc::clone(&self.0)))
    }

    pub fn try_quit(&self) -> bool {
        let mut gate = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if gate.pending != 0 {
            return false;
        }
        gate.closing = true;
        true
    }
}

impl Drop for PendingWrite {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).pending -= 1;
    }
}
