//! Only trust the nested code hash sealed in the currently running app. Hand the media
//! descriptor across AFTER the specific child PID meets this requirement, not just after
//! verifying a pathname that might be replaced by an update before exec.
use crate::DecodeError as E;
use std::{
    ffi::{CStr, c_char, c_void},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr, thread,
    time::Duration,
};
type Ref = *const c_void;
const UTF8: u32 = 0x08000100;
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFBundleGetMainBundle() -> Ref;
    fn CFBundleGetValueForInfoDictionaryKey(bundle: Ref, key: Ref) -> Ref;
    fn CFStringCreateWithCString(allocator: Ref, text: *const c_char, encoding: u32) -> Ref;
    fn CFRelease(obj: Ref);
    fn CFStringGetTypeID() -> usize;
    fn CFGetTypeID(value: Ref) -> usize;
    fn CFStringGetCString(value: Ref, buf: *mut c_char, size: isize, encoding: u32) -> u8;
    fn CFStringGetLength(value: Ref) -> isize;
}
fn bundled_hash() -> Option<String> {
    let mut buf = [0i8; 41];
    // SAFETY: Get refs are borrowed; release only the non-null Create key.
    unsafe {
        let bundle = CFBundleGetMainBundle();
        if bundle.is_null() {
            return None;
        }
        let key = CFStringCreateWithCString(ptr::null(), c"MurmurImportCodecCDHash".as_ptr(), UTF8);
        if key.is_null() {
            return None;
        }
        let value = CFBundleGetValueForInfoDictionaryKey(bundle, key);
        CFRelease(key);
        if value.is_null()
            || CFGetTypeID(value) != CFStringGetTypeID()
            || CFStringGetLength(value) != 40
            || CFStringGetCString(value, buf.as_mut_ptr(), 41, UTF8) == 0
        {
            return None;
        }
        let hash = CStr::from_ptr(buf.as_ptr()).to_str().ok()?;
        (hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hash.to_owned())
    }
}
pub(crate) struct Helper {
    pub path: PathBuf,
    requirement: String,
}
fn verify(args: &[&str], object: &Path, check: &impl Fn() -> Result<(), E>) -> Result<(), E> {
    check()?;
    let mut child = Command::new("/usr/bin/codesign")
        .args(args)
        .arg(object)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| E::HelperUnavailable)?;
    loop {
        let status = child.try_wait();
        if let Ok(Some(exit)) = status {
            return if exit.success() {
                Ok(())
            } else {
                Err(E::HelperUnavailable)
            };
        }
        let live = check();
        if status.is_err() || live.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return live.and(Err(E::HelperUnavailable));
        }
        thread::sleep(Duration::from_millis(10));
    }
}
impl Helper {
    pub fn locate(check: &impl Fn() -> Result<(), E>) -> Result<Self, E> {
        let unavailable = || E::HelperUnavailable;
        let exe = std::env::current_exe().map_err(|_| unavailable())?;
        let macos = exe.parent().ok_or_else(unavailable)?;
        let contents = macos.parent().ok_or_else(unavailable)?;
        let bundle = contents.parent().ok_or_else(unavailable)?;
        let named = |p: &Path, n: &str| p.file_name().and_then(|v| v.to_str()) == Some(n);
        let path = macos.join("murmur-audio-decode");
        if !exe.is_absolute()
            || !named(&exe, "murmur-app")
            || !named(macos, "MacOS")
            || !named(contents, "Contents")
            || bundle.extension().and_then(|v| v.to_str()) != Some("app")
            || ![bundle, contents, macos]
                .iter()
                .all(|v| fs::symlink_metadata(v).is_ok_and(|m| m.is_dir()))
            || ![&exe, &path, &contents.join("Info.plist")]
                .iter()
                .all(|v| fs::symlink_metadata(v).is_ok_and(|m| m.is_file()))
        {
            return Err(unavailable());
        }
        let hash = bundled_hash().ok_or_else(unavailable)?;
        let requirement = format!("=cdhash H\"{hash}\"");
        verify(&["--verify", "--deep", "--strict"], bundle, check)?;
        let parent_req = format!("=info[MurmurImportCodecCDHash] = \"{hash}\"");
        verify(
            &["--verify", "-R", &parent_req],
            Path::new(&std::process::id().to_string()),
            check,
        )?;
        verify(&["--verify", "--strict", "-R", &requirement], &path, check)?;
        Ok(Self { path, requirement })
    }
    pub fn verify_peer(&self, pid: i32, check: &impl Fn() -> Result<(), E>) -> Result<(), E> {
        verify(
            &["--verify", "-R", &self.requirement],
            Path::new(&pid.to_string()),
            check,
        )
    }
}
