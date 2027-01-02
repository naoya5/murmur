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
    fn CFDictionaryGetValue(dict: Ref, key: Ref) -> Ref;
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
// The auxiliary CLI has no main-bundle Info.plist of its own. Pin the same
// decoder in the CLI's signing identifier, obtained from this running process,
// not from argv, an environment variable, or a mutable file next to the binary.
#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecCodeCopySelf(flags: u32, code: *mut Ref) -> i32;
    fn SecCodeCopyStaticCode(code: Ref, flags: u32, code_out: *mut Ref) -> i32;
    fn SecCodeCopySigningInformation(code: Ref, flags: u32, info: *mut Ref) -> i32;
    static kSecCodeInfoIdentifier: Ref;
}
struct OwnedRef(Ref);
impl Drop for OwnedRef {
    fn drop(&mut self) {
        // SAFETY: only constructed from successful non-null Copy results.
        unsafe { CFRelease(self.0) };
    }
}
fn copied(copy: impl FnOnce(*mut Ref) -> i32) -> Option<OwnedRef> {
    let mut value = ptr::null();
    if copy(&mut value) == 0 && !value.is_null() {
        Some(OwnedRef(value))
    } else {
        None
    }
}
fn cli_identity() -> Option<(String, String)> {
    // SAFETY: retain Copy results through all uses, including the borrowed
    // dictionary value. kSecCSSigningInformation requests the signed identifier.
    unsafe {
        let running = copied(|out| SecCodeCopySelf(0, out))?;
        let code = copied(|out| SecCodeCopyStaticCode(running.0, 0, out))?;
        let info = copied(|out| SecCodeCopySigningInformation(code.0, 1 << 1, out))?;
        let id = CFDictionaryGetValue(info.0, kSecCodeInfoIdentifier);
        let mut buf = [0i8; 128];
        if id.is_null()
            || CFGetTypeID(id) != CFStringGetTypeID()
            || CFStringGetCString(id, buf.as_mut_ptr(), buf.len() as isize, UTF8) == 0
        {
            return None;
        }
        let id = CStr::from_ptr(buf.as_ptr()).to_str().ok()?;
        let hash = id.strip_prefix("io.github.naoya5.murmur.cli.")?;
        (hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| (hash.to_owned(), format!("=identifier \"{id}\"")))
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
            || !(named(&exe, "murmur-app") || named(&exe, "murmur"))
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
        let (hash, parent_req) = if named(&exe, "murmur-app") {
            let hash = bundled_hash().ok_or_else(unavailable)?;
            let req = format!("=info[MurmurImportCodecCDHash] = \"{hash}\"");
            (hash, req)
        } else {
            cli_identity().ok_or_else(unavailable)?
        };
        let requirement = format!("=cdhash H\"{hash}\"");
        verify(&["--verify", "--deep", "--strict"], bundle, check)?;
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
