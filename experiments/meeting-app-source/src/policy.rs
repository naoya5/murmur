//! Pure instance-bound consent policy. This experiment cannot request a global tap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct Instance {
    pub pid: i32,
    /// Seconds and microseconds from the OS process instance, not the PID alone.
    pub started_seconds: u64,
    pub started_micros: u64,
    /// Fixed fixture identity: A=1 or B=2, never arbitrary process names.
    pub fixture: u32,
}
impl Instance {
    pub fn valid(self) -> bool {
        self.pid > 0
            && self.started_seconds > 0
            && self.started_micros < 1_000_000
            && matches!(self.fixture, 1 | 2)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct Resolution {
    pub instance: Instance,
    pub object: u32,
    pub reverse_pid: i32,
    pub reverse_fixture: u32,
    /// Native verifier checks canonical executable path + fixed signed test bundle.
    pub path_matches: u32,
}
impl Resolution {
    fn exact(self, selected: Instance) -> bool {
        selected.valid()
            && self.instance == selected
            && self.object != 0
            && self.reverse_pid == selected.pid
            && self.reverse_fixture == selected.fixture
            && self.path_matches == 1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub enum State {
    Selected,
    VerifyOnly,
    Verified,
    Fenced,
    Closed,
    Quarantined,
}
#[derive(Debug)]
pub struct Session {
    pub generation: u64,
    pub instance: Instance,
    pub state: State,
    object: u32,
}
impl Session {
    pub fn select(generation: u64, instance: Instance) -> Option<Self> {
        (generation != 0 && instance.valid()).then_some(Self {
            generation,
            instance,
            state: State::Selected,
            object: 0,
        })
    }
    /// Produces a *single* nonzero AudioObjectID, never an empty list.
    pub fn resolve(&mut self, generation: u64, facts: Resolution) -> Option<u32> {
        if generation != self.generation || self.state != State::Selected {
            return None;
        }
        if !facts.exact(self.instance) {
            self.state = State::Fenced;
            return None;
        }
        self.object = facts.object;
        self.state = State::VerifyOnly;
        Some(self.object)
    }
    /// Opening a tap or hearing silence is not verification. Readback and identity are
    /// independently checked, then the native detector can report a measured positive.
    pub fn observe(
        &mut self,
        generation: u64,
        facts: Resolution,
        tap_exact: bool,
        positive: bool,
    ) -> bool {
        if generation != self.generation
            || !matches!(self.state, State::VerifyOnly | State::Verified)
        {
            return false;
        }
        if !facts.exact(self.instance) || facts.object != self.object || !tap_exact {
            self.state = State::Fenced;
            return false;
        }
        if positive {
            self.state = State::Verified;
        }
        true
    }
    pub fn fence(&mut self, generation: u64) -> bool {
        if self.generation != generation || matches!(self.state, State::Closed | State::Quarantined)
        {
            return false;
        }
        self.state = State::Fenced;
        true
    }
    pub fn finish(&mut self, generation: u64, acknowledged: bool) -> bool {
        if self.generation != generation || self.state != State::Fenced {
            return false;
        }
        self.state = if acknowledged {
            State::Closed
        } else {
            State::Quarantined
        };
        acknowledged
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn instance() -> Instance {
        Instance {
            pid: 101,
            started_seconds: 2026,
            started_micros: 9,
            fixture: 1,
        }
    }
    fn facts() -> Resolution {
        Resolution {
            instance: instance(),
            object: 12,
            reverse_pid: 101,
            reverse_fixture: 1,
            path_matches: 1,
        }
    }
    #[test]
    fn exact_nonzero_object_only() {
        let mut s = Session::select(1, instance()).unwrap();
        assert_eq!(s.resolve(1, facts()), Some(12));
        assert!(s.observe(1, facts(), true, false));
        assert_eq!(s.state, State::VerifyOnly);
        assert!(s.observe(1, facts(), true, true));
        assert_eq!(s.state, State::Verified);
    }
    #[test]
    fn empty_and_wrong_resolutions_fail_closed() {
        for f in [
            Resolution {
                object: 0,
                ..facts()
            },
            Resolution {
                reverse_pid: 102,
                ..facts()
            },
            Resolution {
                reverse_fixture: 2,
                ..facts()
            },
            Resolution {
                path_matches: 0,
                ..facts()
            },
            Resolution {
                instance: Instance {
                    started_micros: 10,
                    ..instance()
                },
                ..facts()
            },
        ] {
            let mut s = Session::select(1, instance()).unwrap();
            assert_eq!(s.resolve(1, f), None);
            assert_eq!(s.state, State::Fenced);
            assert_eq!(s.resolve(1, facts()), None);
        }
    }
    #[test]
    fn stale_generation_and_restart_cannot_rearm() {
        let mut s = Session::select(2, instance()).unwrap();
        assert_eq!(s.resolve(1, facts()), None);
        assert_eq!(s.resolve(2, facts()), Some(12));
        assert!(!s.observe(1, facts(), true, true));
        assert!(!s.observe(
            2,
            Resolution {
                instance: Instance {
                    started_seconds: 2027,
                    ..instance()
                },
                ..facts()
            },
            true,
            true
        ));
        assert_eq!(s.state, State::Fenced);
        assert!(!s.observe(2, facts(), true, true));
        assert!(!s.finish(1, true));
        assert!(!s.finish(2, false));
        assert_eq!(s.state, State::Quarantined);
        assert!(!s.finish(2, true));
        assert_eq!(s.resolve(2, facts()), None);
    }
    #[test]
    fn readback_failure_and_object_replacement_fence() {
        for (f, tap_exact) in [
            (facts(), false),
            (
                Resolution {
                    object: 13,
                    ..facts()
                },
                true,
            ),
        ] {
            let mut s = Session::select(1, instance()).unwrap();
            s.resolve(1, facts()).unwrap();
            assert!(!s.observe(1, f, tap_exact, true));
            assert!(s.finish(1, true));
            assert_eq!(s.state, State::Closed);
        }
    }
}
