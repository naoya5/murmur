//! The six screens and the data they read.
//!
//! Each screen is `pub fn view(main: &Main, t: Tokens) -> El`: it reads the cached state `Main`
//! holds and returns its column. The state is refreshed by [`load`], which runs on the runtime's
//! blocking pool from `crate::host` when history or settings change, and inline when the window is
//! built (and in the headless tests, which have no event loop to push into).

pub(crate) mod annotation_review;
pub(crate) mod development_prompt;
pub mod dictionary;
pub mod history;
pub mod home;
pub mod meetings;
pub mod models;
pub mod onboarding;
pub(crate) mod quick_history;
pub mod settings;

use std::sync::Arc;

use murmur_core::metrics::{self, Dashboard};
use murmur_runtime::adapters::models::ModelStatus;
use murmur_runtime::adapters::refiner::RefinerStatus;
use murmur_runtime::adapters::store::{TranscriptRow, local_day};
use murmur_runtime::app::App;
use murmur_runtime::platform::macos::{self, Permission};

/// The three permissions the screens show the state of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permissions {
    pub microphone: Permission,
    pub accessibility: bool,
    pub screen_recording: bool,
}

impl Permissions {
    /// Reads every permission from macOS right now (G8: the check is the one the action needs).
    pub fn read() -> Permissions {
        Permissions {
            microphone: macos::microphone_permission(),
            accessibility: macos::accessibility_trusted(),
            screen_recording: macos::screen_recording_granted(),
        }
    }

    /// A stand-in for a window that has no runtime attached (the placeholder spec).
    pub fn unknown() -> Permissions {
        Permissions {
            microphone: Permission::NotDetermined,
            accessibility: false,
            screen_recording: false,
        }
    }
}

/// One history page: the rows and how many match in total.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryPage {
    pub items: Vec<TranscriptRow>,
    pub total: u32,
}

/// One catalog entry with its state on this Mac.
#[derive(Clone, Debug)]
pub struct ModelInfo {
    pub entry: &'static murmur_core::catalog::ModelEntry,
    pub status: ModelStatus,
    /// The languages this model is the current choice for.
    pub selected_for: Vec<murmur_core::Language>,
}

/// What the history page needs to know when it is rebuilt.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageRequest {
    pub query: String,
    pub offset: u32,
}

/// The Meetings screen's data: the coordinator's snapshot, plus the selected record's turns and
/// whether a retry can work now. `None` when the runtime has no Meetings installed at all.
#[derive(Clone, Debug)]
pub struct MeetingView {
    pub snapshot: murmur_runtime::meetings::Snapshot,
    pub detail: Option<murmur_runtime::meetings::Detail>,
    pub retry: Option<murmur_core::meetings::RetryCheck>,
}

/// Reads the Meetings screen, inline: the snapshot is memory, the turns are one short query.
///
/// G7: the turns are `TurnRow`, whose `Debug` redacts the text, and they are drawn, never logged.
pub fn meeting_view(services: &Arc<App>) -> Option<MeetingView> {
    let meetings = services.meetings()?;
    let snapshot = meetings.snapshot();
    let selected = snapshot.selected.clone();
    let detail = selected
        .as_deref()
        .and_then(|id| meetings.detail(id).ok().flatten());
    let retry = selected.as_deref().map(|id| meetings.retry_check(id));
    Some(MeetingView {
        snapshot,
        detail,
        retry,
    })
}

/// Everything a screen reads, as one value, so a background read can hand it back in one push.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub dashboard: Option<Dashboard>,
    pub history: Option<HistoryPage>,
    pub models: Vec<ModelInfo>,
    pub haas_v15: Option<models::HaasCapabilities>,
    pub haas_ready: bool,
    pub haas_voice_ready: bool,
    pub haas_profile_exists: bool,
    pub haas_profile_usable: bool,
    pub haas_helper: bool,
    pub haas_installed: bool,
    pub haas_progress: Option<murmur_runtime::adapters::models::DownloadProgress>,
    pub permissions: Permissions,
    pub refiner: RefinerStatus,
    pub meetings: Option<MeetingView>,
    pub error: Option<String>,
}

/// The rows a history page shows, as `historyPaging.ts` sizes them.
pub const PAGE_SIZE: u32 = 20;

/// The offset to show after the total changed (rows deleted, history cleared, new rows).
pub fn clamp_offset(offset: u32, total: u32) -> u32 {
    if total == 0 {
        return 0;
    }
    let last_page = ((total - 1) / PAGE_SIZE) * PAGE_SIZE;
    offset.min(last_page)
}

/// The "from" and "to" of a page, for the pager's sentence.
pub fn page_range(offset: u32, count: usize, total: u32) -> (u32, u32) {
    if total == 0 || count == 0 {
        return (0, 0);
    }
    let from = offset + 1;
    let to = total.min(offset + count as u32);
    (from, to)
}

/// Whether there is a newer page.
pub fn has_newer(offset: u32) -> bool {
    offset > 0
}

/// Whether there is an older page.
pub fn has_older(offset: u32, total: u32) -> bool {
    offset + PAGE_SIZE < total
}

/// Reads everything a screen shows. Runs on a blocking thread, so it never blocks the UI.
///
/// G7: nothing here prints or `Debug`-reads a transcript. The rows carry `TranscriptRow`, whose
/// `Debug` redacts the text, and the screen draws it only into the view.
pub fn load(services: &Arc<App>, page: &PageRequest) -> Snapshot {
    let settings = services.settings();
    let speeds = metrics::TypingSpeeds {
        wpm_en: settings.typing_wpm_en,
        cpm_ja: settings.typing_cpm_ja,
    };
    let store = services.store();
    let mut error: Option<String> = None;
    let dashboard = match (store.day_totals(), store.recent_latencies(100)) {
        (Ok(totals), Ok(latencies)) => Some(metrics::dashboard(
            &totals,
            &latencies,
            local_day(chrono::Utc::now().timestamp_millis()),
            speeds,
        )),
        (Err(failure), _) | (_, Err(failure)) => {
            error = Some(failure.to_string());
            None
        }
    };
    let history = match store.list_page(&page.query, PAGE_SIZE, page.offset) {
        Ok((items, total)) => Some(HistoryPage { items, total }),
        Err(failure) => {
            error.get_or_insert(failure.to_string());
            None
        }
    };
    let catalogue: Vec<ModelInfo> = {
        let statuses = services.models().statuses();
        murmur_core::catalog::CATALOG
            .iter()
            .filter_map(|entry| {
                let status = statuses
                    .iter()
                    .find(|status| status.id == entry.id)?
                    .clone();
                let selected_for = murmur_core::Language::ALL
                    .into_iter()
                    .filter(|language| settings.models.for_language(*language) == entry.id)
                    .collect();
                Some(ModelInfo {
                    entry,
                    status,
                    selected_for,
                })
            })
            .collect()
    };
    let haas_ready = services.check_haas_dictation();
    let haas_loaded =
        services.inference().loaded_model() == Some(murmur_core::settings::HAAS_V15_COREML_ID);
    Snapshot {
        haas_ready,
        haas_voice_ready: haas_ready && services.inference().loaded_haas_speaker_focus(),
        haas_profile_exists: services.has_haas_focus_profile(),
        haas_profile_usable: services.has_usable_haas_focus_profile(),
        haas_helper: services.haas_helper_available(),
        haas_installed: services.check_haas_bundle(),
        haas_progress: services.models().haas_progress(),
        // Capabilities belong to the latest successfully loaded exact helper.
        haas_v15: (haas_ready && haas_loaded).then_some(models::HaasCapabilities {
            intended: true,
            streaming: services.inference().loaded_haas_live(),
            compute: murmur_core::settings::HaasCompute::VERIFIED.len() > 1,
            vocabulary: services.inference().loaded_haas_vocabulary(),
        }),
        dashboard,
        history,
        models: catalogue,
        permissions: Permissions::read(),
        refiner: services.refiner().status(),
        meetings: meeting_view(services),
        error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_clamped_to_the_last_one() {
        assert_eq!(clamp_offset(0, 0), 0, "no rows means no offset");
        assert_eq!(clamp_offset(40, 25), 20, "25 rows end at the second page");
        assert_eq!(clamp_offset(0, 25), 0);
        assert_eq!(clamp_offset(40, 90), 40, "an offset inside the range stays");
    }

    #[test]
    fn the_pager_words_its_range_and_its_edges() {
        assert_eq!(page_range(0, 20, 25), (1, 20));
        assert_eq!(page_range(20, 5, 25), (21, 25));
        assert_eq!(page_range(0, 0, 0), (0, 0));
        assert!(!has_newer(0));
        assert!(has_newer(20));
        assert!(has_older(0, 25));
        assert!(!has_older(20, 25));
    }
}
