//! The login item: a per-user LaunchAgent that starts Murmur at login.
//!
//! `SMAppService` is the modern route, but it needs a signed bundle: a `cargo run` in a working
//! copy is not one, and the shells used while developing would silently fail. A LaunchAgent plist
//! under `~/Library/LaunchAgents` works the same from a bundle and from an unbundled binary, is
//! visible to the user (and removable) with the same tools Apple documents, and needs no
//! signatures. `set_enabled` writes or removes it; the Tauri shell's `tauri-plugin-autostart`
//! uses exactly this mechanism (`MacosLauncher::LaunchAgent`).
//!
//! The program the agent starts is the app itself: a bundled `Murmur.app` is opened with
//! `/usr/bin/open` (which is what a Dock click does), and an unbundled binary runs directly.

use std::path::{Path, PathBuf};

/// The label the agent is registered under. It is also the plist's file name.
pub const LABEL: &str = "io.github.naoya5.murmur";

/// Where the user's login items live.
fn agents_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or_else(|| "HOME is not set".to_owned())?;
    Ok(home.join("Library").join("LaunchAgents"))
}

/// The plist this app owns.
pub fn plist_path() -> Result<PathBuf, String> {
    Ok(agents_dir()?.join(format!("{LABEL}.plist")))
}

/// Whether the login item is installed.
pub fn is_enabled() -> bool {
    plist_path().map(|path| path.is_file()).unwrap_or(false)
}

/// Writes or removes the agent to match `enabled`, then reports the state that is on disk.
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let dir = agents_dir()?;
    set_enabled_in(&dir, enabled)
}

/// [`set_enabled`] against a given directory, so the paths can be exercised without touching the
/// user's real login items.
pub fn set_enabled_in(dir: &Path, enabled: bool) -> Result<(), String> {
    let path = dir.join(format!("{LABEL}.plist"));
    if enabled {
        let program = program_arguments(&current_exe()?)?;
        std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        std::fs::write(&path, plist(&program))
            .map_err(|error| format!("{}: {error}", path.display()))?;
        tracing::info!(path = %path.display(), "the login item is installed");
        Ok(())
    } else if path.exists() {
        std::fs::remove_file(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        tracing::info!("the login item is removed");
        Ok(())
    } else {
        Ok(())
    }
}

/// This process's binary.
fn current_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|error| format!("the binary's path is unknown: {error}"))
}

/// The command the agent runs for `exe`: inside a bundle, `open -a` the app so macOS launches it
/// the way a Dock click does; otherwise the binary itself.
pub fn program_arguments(exe: &Path) -> Result<Vec<String>, String> {
    let exe = exe
        .to_str()
        .ok_or_else(|| format!("the binary's path is not text: {}", exe.display()))?;
    match bundle_root(exe) {
        Some(app) => Ok(vec![
            "/usr/bin/open".to_owned(),
            "-a".to_owned(),
            app,
            "--args".to_owned(),
        ]),
        None => Ok(vec![exe.to_owned()]),
    }
}

/// The `.app` a binary sits inside, if it does: `.../Murmur.app/Contents/MacOS/Murmur`.
pub fn bundle_root(exe: &str) -> Option<String> {
    let marker = ".app/Contents/MacOS/";
    let index = exe.find(marker)?;
    let end = index + ".app".len();
    Some(exe[..end].to_owned())
}

/// The agent's XML. `RunAtLoad` starts it at login, `KeepAlive` is off (quitting stays quit), and
/// `ProcessType` keeps launchd from throttling the app like a daemon.
pub fn plist(program: &[String]) -> String {
    let mut arguments = String::new();
    for argument in program {
        arguments.push_str(&format!("    <string>{}</string>\n", escape(argument)));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \x20 <key>Label</key>\n\
         \x20 <string>{label}</string>\n\
         \x20 <key>ProgramArguments</key>\n\
         \x20 <array>\n\
         {arguments}\
         \x20 </array>\n\
         \x20 <key>RunAtLoad</key>\n\
         \x20 <true/>\n\
         \x20 <key>KeepAlive</key>\n\
         \x20 <false/>\n\
         \x20 <key>ProcessType</key>\n\
         \x20 <string>Interactive</string>\n\
         </dict>\n\
         </plist>\n",
        label = escape(LABEL),
        arguments = arguments,
    )
}

/// XML text escaping for the two characters a path can hold.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        // A directory of this test's own, removed by `Drop` in a real run; these tests only read
        // and write inside it, so a unique name per process is enough.
        let dir = std::env::temp_dir().join(format!(
            "murmur-autostart-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.subsec_nanos())
            .unwrap_or(0);
        dir.join(nanos.to_string())
    }

    #[test]
    fn the_plist_names_the_label_and_every_argument() {
        let program = vec![
            "/Applications/Murmur.app/Contents/MacOS/Murmur".to_owned(),
            "--flag".to_owned(),
        ];
        let text = plist(&program);
        assert!(text.starts_with("<?xml version=\"1.0\""));
        assert!(text.contains(&format!("<string>{LABEL}</string>")));
        for argument in &program {
            assert!(
                text.contains(&format!("<string>{argument}</string>")),
                "the plist names {argument}"
            );
        }
        assert!(text.contains("<key>RunAtLoad</key>"));
        assert!(text.contains("<key>KeepAlive</key>"));
        assert!(text.trim_end().ends_with("</plist>"));
    }

    #[test]
    fn a_path_with_xml_characters_is_escaped() {
        let text = plist(&["/tmp/a&b<c>".to_owned()]);
        assert!(text.contains("<string>/tmp/a&amp;b&lt;c&gt;</string>"));
        assert!(!text.contains("a&b"));
    }

    #[test]
    fn a_bundled_binary_is_opened_as_its_app() {
        let exe = Path::new("/Applications/Murmur.app/Contents/MacOS/Murmur");
        assert_eq!(
            program_arguments(exe).expect("the path is text"),
            ["/usr/bin/open", "-a", "/Applications/Murmur.app", "--args"]
        );
        assert_eq!(
            bundle_root("/Applications/Murmur.app/Contents/MacOS/Murmur").as_deref(),
            Some("/Applications/Murmur.app")
        );
    }

    #[test]
    fn an_unbundled_binary_runs_itself() {
        let exe = Path::new("/Users/someone/murmur/target/debug/murmur-app");
        assert_eq!(
            program_arguments(exe).expect("the path is text"),
            ["/Users/someone/murmur/target/debug/murmur-app"]
        );
        assert_eq!(bundle_root("/tmp/murmur-app"), None);
    }

    #[test]
    fn enabling_writes_the_agent_and_disabling_removes_it() {
        let dir = scratch();
        assert!(!dir.join(format!("{LABEL}.plist")).exists());
        set_enabled_in(&dir, true).expect("the agent is written");
        let path = dir.join(format!("{LABEL}.plist"));
        assert!(path.is_file());
        let text = std::fs::read_to_string(&path).expect("the agent is readable");
        assert!(text.contains(&format!("<string>{LABEL}</string>")));
        set_enabled_in(&dir, true).expect("writing it again is harmless");
        set_enabled_in(&dir, false).expect("the agent is removed");
        assert!(!path.exists());
        set_enabled_in(&dir, false).expect("removing a missing agent is harmless");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_label_and_the_bundle_id_agree() {
        assert_eq!(LABEL, murmur_runtime::app::BUNDLE_ID);
    }
}
