//! Field-scoped, compare-and-apply transactions for the named mode editor.
//! These settings have no host side effects: the controller reads them on the next hotkey.

use std::sync::Arc;

use murmur_core::settings::{DictationModes, DictationStyle};

use super::{ApplyError, save_and_publish};
use crate::app::App;

pub enum ModeChange {
    Save {
        id: Option<u64>,
        name: String,
        style: DictationStyle,
    },
    Select(Option<u64>),
    Remove(u64),
}

#[derive(Debug, thiserror::Error)]
pub enum ModeSaveError {
    #[error("the modes changed since they were displayed")]
    Changed,
    #[error("invalid mode edit")]
    Invalid,
    #[error(transparent)]
    Apply(#[from] ApplyError),
}

/// Mutate the latest durable settings under the same lock as other settings writes.
/// A stale operation never edits a mode that was removed or restores an old list or ID counter.
/// No whole-settings UI snapshot is accepted here.
pub fn edit_dictation_modes(
    services: &Arc<App>,
    expected: &DictationModes,
    change: ModeChange,
) -> Result<(), ModeSaveError> {
    let _update = match services.settings_update.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let old = services.settings();
    let next = apply_edit(&old, expected, change)?;
    next.validate().map_err(ApplyError::from)?;
    // No hotkeys, model, history, other settings, or host state is changed.
    save_and_publish(
        &services.paths().settings,
        &next,
        || services.replace_settings(next.clone()),
        || {},
    )?;
    Ok(())
}

fn apply_edit(
    old: &murmur_core::settings::Settings,
    expected: &DictationModes,
    change: ModeChange,
) -> Result<murmur_core::settings::Settings, ModeSaveError> {
    if &old.dictation_modes != expected {
        return Err(ModeSaveError::Changed);
    }
    let mut next = old.clone();
    let modes = &mut next.dictation_modes;
    match change {
        ModeChange::Save { id, name, style } => {
            modes
                .save_mode(id, &name, style)
                .map_err(|_| ModeSaveError::Invalid)?;
        }
        ModeChange::Select(id) => {
            if id.is_some_and(|id| !modes.entries.iter().any(|entry| entry.id == id)) {
                return Err(ModeSaveError::Changed);
            }
            modes.select(id);
        }
        ModeChange::Remove(id) => {
            if !modes.entries.iter().any(|entry| entry.id == id) {
                return Err(ModeSaveError::Changed);
            }
            modes.remove(id);
        }
    }
    next.prune_output_rules();
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_core::settings::{SettingKey, Settings};
    fn create(name: &str) -> ModeChange {
        ModeChange::Save {
            id: None,
            name: name.to_owned(),
            style: DictationStyle::Polished,
        }
    }

    #[test]
    fn out_of_order_mutations_cannot_revert_selection_resurrect_or_reuse_ids() {
        let initial = Settings::default();
        let created = apply_edit(&initial, &initial.dictation_modes, create("Mail")).unwrap();
        let id = created.dictation_modes.entries[0].id;
        // Concurrent unrelated changes are retained, not copied from an old snapshot.
        let mut current = created.clone();
        current.auto_paste = !initial.auto_paste;
        let selected = apply_edit(
            &current,
            &created.dictation_modes,
            ModeChange::Select(Some(id)),
        )
        .unwrap();
        assert_eq!(current.diff(&selected), [SettingKey::DictationModes]);
        // A delayed duplicate save from before selection is not replayed.
        assert!(matches!(
            apply_edit(&selected, &initial.dictation_modes, create("Mail")),
            Err(ModeSaveError::Changed)
        ));
        let removed =
            apply_edit(&selected, &selected.dictation_modes, ModeChange::Remove(id)).unwrap();
        // A rename issued from stale selection after deletion cannot revive the mode.
        let stale = ModeChange::Save {
            id: Some(id),
            name: "Work".into(),
            style: DictationStyle::Plain,
        };
        assert!(matches!(
            apply_edit(&removed, &selected.dictation_modes, stale),
            Err(ModeSaveError::Changed)
        ));
        let created_again = apply_edit(&removed, &removed.dictation_modes, create("Mail")).unwrap();
        assert!(created_again.dictation_modes.entries[0].id > id);
        assert!(created_again.dictation_modes.active_id.is_none());
        assert_eq!(created_again.auto_paste, current.auto_paste);
    }
}
