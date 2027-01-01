//! Explicit local-only actions for the recording library, outside the capture and sharing paths.
use super::{Meetings, SearchHit, StoreError, summary, wall_now_ms};
use murmur_core::meetings::MeetingTag;

pub const TAG_PAGE_SIZE: u32 = 5;

#[derive(Clone, Copy)]
pub enum TagAction {
    Add,
    Remove,
}

impl Meetings {
    pub fn recording_tag_page(&self, offset: u32) -> Result<Vec<(MeetingTag, i64)>, StoreError> {
        let inner = self.lock();
        if !inner.enabled || !inner.machine.state().accepts_start() {
            return Ok(vec![]);
        }
        drop(inner);
        self.store.recording_tag_page(
            offset,
            TAG_PAGE_SIZE + 1,
            self.completed_retention().cutoff(wall_now_ms()),
        )
    }

    pub fn filter_recording_tag(&self, tag: &MeetingTag) -> Result<Vec<SearchHit>, StoreError> {
        if !self.lock().enabled {
            return Ok(vec![]);
        }
        Ok(self
            .store
            .by_recording_tag(tag, self.completed_retention().cutoff(wall_now_ms()))?
            .into_iter()
            .map(|row| SearchHit {
                record: summary(&row),
                location: Default::default(),
            })
            .collect())
    }

    pub fn selected_recording_tags(
        &self,
        id: &str,
        revision: u32,
    ) -> Result<Option<Vec<MeetingTag>>, StoreError> {
        let inner = self.lock();
        if !inner.enabled
            || !inner.machine.state().accepts_start()
            || inner.selected.as_deref() != Some(id)
        {
            return Ok(None);
        }
        self.store.recording_tags(
            id,
            revision,
            self.completed_retention().cutoff(wall_now_ms()),
        )
    }

    /// Bind the click to its selected, retained record and both observed metadata and
    /// content epochs. Editing a private label never changes transcript/agent-output revision.
    pub fn change_recording_tag(
        &self,
        id: &str,
        revision: u32,
        epoch: u64,
        expected: &[MeetingTag],
        tag: &MeetingTag,
        action: TagAction,
    ) -> Result<bool, StoreError> {
        let changed = self
            .store
            .try_meeting_gate(id, || {
                let inner = self.lock();
                if !inner.enabled
                    || inner.scanning
                    || !inner.machine.state().accepts_start()
                    || inner.selected.as_deref() != Some(id)
                    || self.content_epoch() != epoch
                {
                    return Ok(false);
                }
                let changed = self.store.change_recording_tag(
                    id,
                    revision,
                    expected,
                    tag,
                    matches!(action, TagAction::Add),
                    self.completed_retention().cutoff(wall_now_ms()),
                )?;
                if changed {
                    self.content_epoch
                        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                }
                Ok(changed)
            })?
            .unwrap_or(false);
        if changed {
            self.notify();
        }
        Ok(changed)
    }
}
