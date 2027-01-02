//! Read-only setup previews. No client configuration is read, written or executed.
use std::path::{Path, PathBuf};

use super::{Main, SettingsTab, Tab, Tokens, space, type_, ui};
use rune::{El, col, text};
use serde_json::json;

const CLIENTS: [&str; 4] = ["Codex", "Claude Code", "OpenCode v2", "CLI"];

#[derive(Default)]
pub(crate) struct Setup {
    pub(super) open: bool,
    epoch: u64,
    client: usize,
    checking: bool,
    helper: Option<String>,
    #[cfg(test)]
    pub(crate) fixture_exe: Option<PathBuf>,
    #[cfg(test)]
    pub(crate) clipboard: Vec<String>,
}

impl Setup {
    pub(crate) fn close(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.open = false;
        self.checking = false;
        self.client = 0;
        self.helper = None;
    }
    fn executable(&self) -> Option<PathBuf> {
        #[cfg(test)]
        if let Some(path) = &self.fixture_exe {
            return Some(path.clone());
        }
        std::env::current_exe().ok()
    }
}

fn bundled_helper(exe: &Path) -> Option<String> {
    if !exe.is_absolute()
        || !exe.ends_with("Contents/MacOS/murmur-app")
        || exe.ancestors().nth(3)?.extension()? != "app"
        || exe
            .components()
            .any(|part| part.as_os_str() == "AppTranslocation")
    {
        return None;
    }
    let path = exe.with_file_name("murmur");
    let s = path.to_str()?;
    // JSON/TOML quoting alone cannot turn client variable/file references into literal paths.
    if s.contains(['$', '{', '}'])
        || s.chars().any(|c| {
            c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return None;
    }
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    Some(s.to_owned())
}

fn snippet(client: usize, helper: &str) -> Option<String> {
    match client {
        // On the allowed paths, JSON and TOML basic-string escaping are identical.
        0 => Some(format!("[mcp_servers.murmur-meetings]\ncommand = {}\nargs = [\"mcp\"]", serde_json::to_string(helper).ok()?)),
        1 => serde_json::to_string_pretty(&json!({"mcpServers":{"murmur-meetings":{"type":"stdio","command":helper,"args":["mcp"]}}})).ok(),
        2 => serde_json::to_string_pretty(&json!({"mcp":{"servers":{"murmur-meetings":{"type":"local","command":[helper,"mcp"],"protocol":"legacy"}}}})).ok(),
        3 => Some(format!("'{}' meetings list --since 1d --limit 5 --json", helper.replace('\'', "'\\''"))),
        _ => None,
    }
}

fn visible(m: &Main) -> bool {
    m.tab() == Tab::Settings
        && m.settings().onboarding_completed
        && m.settings_ui.tab() == SettingsTab::Recording
        && !m.settings_ui.search.open
        && m.confirm().is_none()
        && !m.private_editor_open()
}

fn open(m: &mut Main) {
    if !visible(m) {
        return;
    }
    let setup = &mut m.settings_ui.agent_setup;
    setup.close();
    setup.open = true;
    setup.checking = true;
    let exe = setup.executable();
    let epoch = setup.epoch;
    m.run(
        move || exe.as_deref().and_then(bundled_helper),
        move |m, result| {
            let setup = &mut m.settings_ui.agent_setup;
            if setup.open && setup.epoch == epoch {
                setup.helper = result;
                setup.checking = false;
            }
        },
    );
}

pub(super) fn trigger(m: &Main, t: Tokens) -> El {
    ui::button_tx(
        t,
        "settings-agent-setup",
        m.t().agent_setup().title,
        false,
        false,
        |m, tx| {
            open(m);
            tx.focus("agent-setup-back", true);
        },
    )
}

fn active(m: &Main, epoch: u64, client: usize) -> bool {
    let s = &m.settings_ui.agent_setup;
    visible(m) && s.open && s.epoch == epoch && s.client == client && m.agent_reads_allowed()
}

fn copy(m: &mut Main, epoch: u64, client: usize) {
    if !active(m, epoch, client) {
        return;
    }
    let exe = m.settings_ui.agent_setup.executable();
    m.run(
        move || exe.as_deref().and_then(bundled_helper),
        move |m, helper| {
            publish(m, epoch, client, helper);
        },
    );
}

// The final guard and the clipboard write run in the same UI turn, not in separate jobs.
fn publish(m: &mut Main, epoch: u64, client: usize, helper: Option<String>) {
    if !active(m, epoch, client) {
        return;
    }
    if helper != m.settings_ui.agent_setup.helper || helper.is_none() {
        m.settings_ui.agent_setup.helper = None;
        return;
    }
    let Some(body) = helper.as_deref().and_then(|path| snippet(client, path)) else {
        return;
    };
    #[cfg(not(test))]
    let copied = !murmur_runtime::platform::macos::secure_input_enabled()
        && murmur_runtime::adapters::output::copy_text(&body).is_ok();
    #[cfg(test)]
    let copied = {
        m.settings_ui.agent_setup.clipboard.push(body);
        true
    };
    m.toast(if copied {
        m.t().common.copied
    } else {
        m.t().agent_setup().copy_failed
    });
}

#[cfg(test)]
pub(crate) fn deferred_publication(m: &Main) -> impl FnOnce(&mut Main) + use<> {
    let s = &m.settings_ui.agent_setup;
    let (epoch, client, path) = (s.epoch, s.client, s.helper.clone());
    move |m| publish(m, epoch, client, path)
}

pub(super) fn view(m: &Main, t: Tokens) -> El {
    let words = m.t().agent_setup();
    let setup = &m.settings_ui.agent_setup;
    let allowed = m.agent_reads_allowed();
    let client = setup.client;
    let epoch = setup.epoch;
    let detail = |s: &str| text(s.to_owned()).font(type_::SMALL).color(t.ink2).wrap();
    let mut pane = col()
        .key("agent-setup-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S3)
        .padding(space::S3)
        .scroll(rune::ScrollSpec::default())
        .child(ui::button_tx(
            t,
            "agent-setup-back",
            m.t().common.back,
            false,
            false,
            |m: &mut Main, tx| {
                m.settings_ui.agent_setup.close();
                tx.scroll_into_view_in("settings-tab-panel", "settings-agent-setup");
                tx.focus("settings-agent-setup", true);
            },
        ))
        .child(text(words.title).font(type_::BODY_STRONG).color(t.ink))
        .child(detail(if m.meeting_privacy_saving {
            m.t().settings.saving_preferences
        } else if allowed {
            words.allowed
        } else {
            words.off
        }))
        .child(detail(words.client_status))
        .child(detail(words.scope))
        .child(detail(words.review))
        .child(ui::segmented(
            t,
            "agent-setup-client",
            words.title,
            &CLIENTS,
            client,
            setup.checking,
            move |m: &mut Main, idx| {
                if visible(m)
                    && m.settings_ui.agent_setup.open
                    && !m.settings_ui.agent_setup.checking
                    && m.settings_ui.agent_setup.epoch == epoch
                    && CLIENTS.get(idx).is_some()
                {
                    let setup = &mut m.settings_ui.agent_setup;
                    if setup.client != idx {
                        setup.epoch = setup.epoch.wrapping_add(1);
                        setup.client = idx;
                    }
                }
            },
        ));
    if setup.checking {
        return pane;
    }
    let Some(body) = setup
        .helper
        .as_deref()
        .and_then(|path| snippet(client, path))
    else {
        return pane.child(detail(words.helper_missing));
    };
    pane = pane
        .child(detail(words.destinations[client]))
        .child(text(body).font(type_::SMALL).color(t.ink).wrap())
        .child(ui::button(
            t,
            "agent-setup-copy",
            words.copy,
            false,
            !allowed,
            move |m| copy(m, epoch, client),
        ));
    if client != 3 {
        pane = pane.child(detail(words.example));
    }
    pane
}
