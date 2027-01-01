//! Recording settings. Choosing a backup pins both devices; a late click must not
//! attach the old pair to a newly selected primary.
use murmur_core::settings::BackupMicrophone;
use murmur_runtime::adapters::audio::InputDevice;

use super::{Main, Tokens, row_plain, ui};
use rune::El;

pub(super) fn rows(main: &Main, t: Tokens) -> [El; 2] {
    let s = main.t();
    let settings = main.settings();
    let devices = main.settings_ui.devices();
    let primary = settings.microphone.as_deref();
    let offline = s.settings.microphone_offline;
    let mut names: Vec<Option<String>> = vec![None];
    names.extend(devices.iter().map(|d| Some(d.name.clone())));
    if let Some(name) = primary
        && !devices.iter().any(|d| d.name == name)
    {
        names.push(Some(name.to_owned()));
    }
    let selected = names
        .iter()
        .position(|n| n.as_deref() == primary)
        .unwrap_or(0);
    let options: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let label = match n {
                None => s.settings.system_default.to_owned(),
                Some(n) if devices.iter().any(|d| d.name == *n) => n.clone(),
                Some(n) => format!("{n} ({offline})"),
            };
            (i.to_string(), label)
        })
        .collect();
    let primary_row = row_plain(
        t,
        Some(ui::Icon::Mic),
        "settings-microphone",
        s.settings.microphone,
        None,
        ui::select(
            t,
            "settings-microphone-dropdown".to_owned(),
            s.settings.microphone,
            &options,
            selected,
            main.settings_ui.open == Some("settings-microphone"),
            false,
            |m: &mut Main| toggle(m, "settings-microphone"),
            move |m: &mut Main, i| {
                m.settings_ui.open = None;
                if let Some(chosen) = names.get(i).cloned() {
                    m.save(move |s| {
                        if s.microphone != chosen {
                            s.microphone = chosen;
                            s.backup_microphone = None;
                        }
                    });
                }
            },
        ),
    );
    let chosen = settings.backup_microphone.clone();
    let mut pairs = candidates(primary, devices);
    let selected = if let Some(ref pair) = chosen {
        if let Some(i) = pairs
            .iter()
            .position(|p| p.primary_id == pair.primary_id && p.backup_id == pair.backup_id)
        {
            i + 1
        } else {
            pairs.push(pair.clone());
            pairs.len()
        }
    } else {
        0
    };
    let mut options = vec![("off".to_owned(), s.common.off.to_owned())];
    options.extend(pairs.iter().enumerate().map(|(i, p)| {
        let label = devices
            .iter()
            .find(|d| d.route_id.as_ref() == Some(&p.backup_id))
            .map_or_else(
                || format!("{} ({offline})", p.backup_name),
                |d| d.name.clone(),
            );
        ((i + 1).to_string(), label)
    }));
    let backup_row = row_plain(
        t,
        Some(ui::Icon::Mic),
        "settings-backup-microphone",
        s.settings.backup_microphone,
        Some(s.settings.backup_microphone_hint),
        ui::select(
            t,
            "settings-backup-microphone-dropdown".into(),
            s.settings.backup_microphone,
            &options,
            selected,
            main.settings_ui.open == Some("settings-backup-microphone"),
            options.len() == 1,
            |m: &mut Main| toggle(m, "settings-backup-microphone"),
            move |m: &mut Main, i| {
                m.settings_ui.open = None;
                let new = match i {
                    0 => None,
                    i => match pairs.get(i - 1) {
                        Some(p) => Some(p.clone()),
                        None => return,
                    },
                };
                let expected = chosen.clone();
                m.save(move |s| {
                    if s.backup_microphone == expected
                        && new
                            .as_ref()
                            .is_none_or(|p| p.valid_for(s.microphone.as_deref()))
                    {
                        s.backup_microphone = new;
                    }
                });
            },
        ),
    );
    [primary_row, backup_row]
}

fn toggle(main: &mut Main, key: &'static str) {
    let state = &mut main.settings_ui;
    state.open = if state.open == Some(key) {
        None
    } else {
        state.devices.take();
        Some(key)
    };
}

fn candidates(primary: Option<&str>, devices: &[InputDevice]) -> Vec<BackupMicrophone> {
    let Some(p) = devices.iter().find(|d| Some(d.name.as_str()) == primary) else {
        return vec![];
    };
    let Some(id) = &p.route_id else { return vec![] };
    devices
        .iter()
        .filter_map(|d| {
            let pair = BackupMicrophone {
                primary_name: p.name.clone(),
                primary_id: id.clone(),
                backup_name: d.name.clone(),
                backup_id: d.route_id.clone()?,
            };
            pair.valid_for(primary).then_some(pair)
        })
        .collect()
}
