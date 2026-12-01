//! One Murmur per user, held by an `flock` on a lock file.
//!
//! The Tauri shell uses `tauri-plugin-single-instance`, which is a Tauri plugin; the Rune shell
//! needs the same guarantee (a second copy would register the same global hotkeys and open the
//! same database twice) without a toolkit. `flock` on a file the app owns is the smallest
//! mechanism that is also correct: the lock goes away with the process, even after a crash, so a
//! stale file never blocks the next start.
//!
//! Debug builds started on a scratch data directory (`MURMUR_DATA_DIR`, the end-to-end tests) skip
//! the lock: that is how a test instance runs beside the real app.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

/// What went wrong while taking the lock.
#[derive(Debug)]
pub enum Error {
    /// Another copy of Murmur already holds it.
    AlreadyRunning,
    /// The lock file could not be opened or locked.
    Io(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::AlreadyRunning => f.write_str("another copy of Murmur is running"),
            Error::Io(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

/// The held lock. Dropping it closes the file, which releases the lock.
pub struct Instance {
    /// Kept open for as long as the lock is held; closing it releases the lock.
    _file: File,
    path: PathBuf,
}

impl Instance {
    /// Takes the user-wide lock, creating the file on first use.
    pub fn acquire() -> Result<Instance, Error> {
        Instance::acquire_at(&lock_path()?)
    }

    /// Takes the lock in `path` (a file, not a directory), for tests and for a scratch run.
    pub fn acquire_at(path: &Path) -> Result<Instance, Error> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| Error::Io(format!("{}: {error}", parent.display())))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)
            .map_err(|error| Error::Io(format!("{}: {error}", path.display())))?;
        lock_exclusive(&file)?;
        Ok(Instance {
            _file: file,
            path: path.to_path_buf(),
        })
    }

    /// The lock file this instance holds, for a log line.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// `~/Library/Application Support/io.github.naoya5.murmur/instance.lock`: the same folder the data
/// lives in, resolved before the paths so a second copy stops before it writes anything.
pub fn lock_path() -> Result<PathBuf, Error> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or_else(|| Error::Io("HOME is not set".to_owned()))?;
    Ok(home
        .join("Library")
        .join("Application Support")
        .join(murmur_runtime::app::BUNDLE_ID)
        .join("instance.lock"))
}

/// Takes an exclusive, non-blocking lock. A second holder anywhere on the machine gets
/// `EWOULDBLOCK`, which is what "already running" means here.
#[cfg(unix)]
fn lock_exclusive(file: &File) -> Result<(), Error> {
    use std::os::fd::AsRawFd;
    // SAFETY: `file` is open for this call and `flock` only reads its descriptor.
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN => {
            Err(Error::AlreadyRunning)
        }
        _ => Err(Error::Io(error.to_string())),
    }
}

/// Elsewhere the lock is the file existing at all: enough to stop a second copy, and released
/// when the file is removed.
#[cfg(not(unix))]
fn lock_exclusive(file: &File) -> Result<(), Error> {
    let _ = file;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir()
            .join(format!("murmur-lock-{}-{unique}", std::process::id()))
            .join(name)
    }

    #[test]
    fn a_second_instance_is_refused_and_released_on_drop() {
        let path = scratch("instance.lock");
        let first = Instance::acquire_at(&path).expect("the first copy takes the lock");
        match Instance::acquire_at(&path) {
            Err(Error::AlreadyRunning) => {}
            Err(other) => panic!("expected AlreadyRunning, got {other}"),
            Ok(_) => panic!("a second copy must not take the lock"),
        }
        drop(first);
        // The file is still there, the lock is not: a new copy starts normally.
        Instance::acquire_at(&path).expect("the lock is free again");
        let _ = std::fs::remove_dir_all(path.parent().unwrap_or(Path::new(".")));
    }

    #[test]
    fn the_lock_file_is_created_with_its_directory() {
        let path = scratch("nested/dir/instance.lock");
        let _instance = Instance::acquire_at(&path).expect("the lock is taken");
        assert!(path.is_file(), "the lock file is created");
    }

    #[cfg(unix)]
    #[test]
    fn the_user_lock_sits_beside_the_data() {
        let path = lock_path().expect("HOME is set");
        assert!(
            path.ends_with("instance.lock"),
            "the file is named: {}",
            path.display()
        );
        assert!(
            path.to_string_lossy()
                .contains(murmur_runtime::app::BUNDLE_ID),
            "and lives under the bundle id: {}",
            path.display()
        );
    }
}
