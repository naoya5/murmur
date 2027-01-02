//! Distinguish a negative/unknown acknowledgment from success; timeouts are never success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ack {
    NotAcquired,
    Acknowledged,
    Failed,
    Uncertain,
}
impl Ack {
    fn safe(self) -> bool {
        matches!(self, Self::NotAcquired | Self::Acknowledged)
    }
    pub fn from_raw(code: u32) -> Self {
        match code {
            0 => Self::NotAcquired,
            1 => Self::Acknowledged,
            2 => Self::Failed,
            _ => Self::Uncertain,
        }
    }
}
#[derive(Debug, PartialEq, Eq)]
pub struct CloseResult {
    pub callbacks_quiesced: bool,
    pub all_closed: bool,
}
pub fn assess(stop: Ack, io_proc: Ack, aggregate: Ack, tap: Ack) -> CloseResult {
    let callbacks_quiesced = stop.safe() && io_proc.safe();
    CloseResult {
        callbacks_quiesced,
        all_closed: callbacks_quiesced && aggregate.safe() && tap.safe(),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_step_must_be_safe() {
        let all = [Ack::Acknowledged; 4];
        assert!(assess(all[0], all[1], all[2], all[3]).all_closed);
        for idx in 0..4 {
            for failure in [Ack::Failed, Ack::Uncertain] {
                let mut a = all;
                a[idx] = failure;
                let r = assess(a[0], a[1], a[2], a[3]);
                assert!(!r.all_closed);
                assert_eq!(r.callbacks_quiesced, idx >= 2);
            }
        }
        assert!(
            assess(
                Ack::NotAcquired,
                Ack::NotAcquired,
                Ack::Acknowledged,
                Ack::Acknowledged
            )
            .all_closed
        );
    }
}
