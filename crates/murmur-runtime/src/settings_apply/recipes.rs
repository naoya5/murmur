//! Save only the reviewed target's recipe. Late writes never revive a removed assignment.
use std::sync::Arc;

use murmur_core::output_rules::{Recipe, Target};
use murmur_core::settings::{DictationStyle, Settings};

use super::{ApplyError, save_and_publish};
use crate::app::App;

pub fn save_recipe(
    services: &Arc<App>,
    target: &Target,
    style: DictationStyle,
    expected: Recipe,
    recipe: Recipe,
) -> Result<(), ApplyError> {
    let _guard = services
        .settings_update
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let old = services.settings();
    let next = changed(&old, target, style, expected, recipe)?;
    next.validate()?;
    save_and_publish(
        &services.paths().settings,
        &next,
        || services.replace_settings(next.clone()),
        || {},
    )
}

fn changed(
    old: &Settings,
    target: &Target,
    style: DictationStyle,
    expected: Recipe,
    recipe: Recipe,
) -> Result<Settings, ApplyError> {
    if target.style(old) != Some(style) || old.output_rules.get(target) != expected {
        return Err(ApplyError::RecipeChanged);
    }
    let mut next = old.clone();
    next.output_rules.set(target, recipe);
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_core::output_rules::Step;

    #[test]
    fn late_editor_cannot_restore_removed_mode_or_replace_newer_steps() {
        let mut s = Settings::default();
        let style = DictationStyle::Plain;
        let id = s.dictation_modes.save_mode(None, "Code", style).unwrap();
        let t = Target::Mode(id);
        let blank = Recipe::default();
        let rules = Recipe::try_from(vec![Step::SentenceLines]).unwrap();
        let saved = changed(&s, &t, style, blank, rules).unwrap();
        assert!(matches!(
            changed(&saved, &t, style, blank, blank),
            Err(ApplyError::RecipeChanged)
        ));
        s.dictation_modes.remove(id);
        assert!(matches!(
            changed(&s, &t, style, blank, rules),
            Err(ApplyError::RecipeChanged)
        ));
    }
}
