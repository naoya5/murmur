//! SOT: meeting-app suggestions
//! What: a strict allowlist and a one-shot offer after sustained focus, never a recording action.
//! Why: a frontmost app is not evidence of a call; fast switching and dismissals must stay quiet.
//! Where: the frontmost adapter supplies a Client; murmur-app's meeting_prompt draws the offer.

use std::time::Duration;

const DWELL: Duration = Duration::from_secs(3);
const VISIBLE: Duration = Duration::from_secs(12);
const QUIET: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    Zoom,
    Teams,
    FaceTime,
}

impl Client {
    pub fn from_bundle(bundle: &str) -> Option<Self> {
        match bundle {
            "us.zoom.xos" => Some(Self::Zoom),
            "com.microsoft.teams2" | "com.microsoft.teams" => Some(Self::Teams),
            "com.apple.FaceTime" => Some(Self::FaceTime),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Zoom => "Zoom",
            Self::Teams => "Teams",
            Self::FaceTime => "FaceTime",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Show(Client),
    Hide,
    None,
}

/// Times are monotonic offsets since enabling the option. Keep no application history.
#[derive(Default)]
pub struct Prompt {
    focused: Option<Client>,
    due: Option<Duration>,
    hide: Option<Duration>,
    quiet_until: Duration,
}

impl Prompt {
    /// Pass no client while busy or on focus loss. Consume the opportunity when shown, not
    /// when dismissed: a click, a timeout and switching away all have the same cooldown.
    pub fn sample(&mut self, now: Duration, client: Option<Client>) -> Effect {
        let changed = self.focused != client;
        if changed {
            self.focused = client;
            self.due = client
                .filter(|_| now >= self.quiet_until)
                .map(|_| now + DWELL);
        }
        if self.hide.is_some_and(|end| changed || now >= end) {
            self.hide = None;
            return Effect::Hide;
        }
        if let Some(client) = client
            && self.due.is_some_and(|due| now >= due)
        {
            self.due = None;
            self.hide = Some(now + VISIBLE);
            self.quiet_until = now + QUIET;
            return Effect::Show(client);
        }
        Effect::None
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Client::{self, *},
        Effect, Prompt,
    };
    use std::time::Duration as D;

    #[test]
    fn exact_clients_only() {
        for (id, client) in [
            ("us.zoom.xos", Zoom),
            ("com.microsoft.teams", Teams),
            ("com.microsoft.teams2", Teams),
            ("com.apple.FaceTime", FaceTime),
        ] {
            assert_eq!(Client::from_bundle(id), Some(client));
        }
        for id in [
            "com.apple.Safari",
            "com.google.Chrome",
            "com.tinyspeck.slackmacgap",
            "us.zoom.xos.helper",
            "",
        ] {
            assert_eq!(Client::from_bundle(id), None);
        }
    }

    #[test]
    fn transient_focus_and_busy_periods_interrupt_dwell() {
        let mut gate = Prompt::default();
        for (second, focus) in [
            (0, Some(Zoom)),
            (2, Some(Teams)),
            (4, None),
            (6, Some(Teams)),
            (8, Some(Teams)),
        ] {
            assert_eq!(gate.sample(D::from_secs(second), focus), Effect::None);
        }
        assert_eq!(
            gate.sample(D::from_secs(9), Some(Teams)),
            Effect::Show(Teams)
        );
        assert_eq!(gate.sample(D::from_secs(10), None), Effect::Hide);
        assert_eq!(gate.sample(D::from_secs(11), Some(Zoom)), Effect::None);
        assert_eq!(gate.sample(D::from_secs(15), Some(Zoom)), Effect::None);
        // Never pop up halfway through a long focus, even after the cooldown ends.
        assert_eq!(gate.sample(D::from_secs(1810), Some(Zoom)), Effect::None);
        assert_eq!(
            gate.sample(D::from_secs(1811), Some(FaceTime)),
            Effect::None
        );
        assert_eq!(
            gate.sample(D::from_secs(1814), Some(FaceTime)),
            Effect::Show(FaceTime)
        );
    }

    #[test]
    fn one_offer_per_focus_even_if_user_hides_it_immediately() {
        let mut gate = Prompt::default();
        let mut sample = |s| gate.sample(D::from_secs(s), Some(Zoom));
        assert_eq!(sample(0), Effect::None);
        assert_eq!(sample(3), Effect::Show(Zoom));
        assert_eq!(sample(4), Effect::None);
        assert_eq!(sample(15), Effect::Hide);
        assert_eq!(sample(2000), Effect::None);
    }
}
