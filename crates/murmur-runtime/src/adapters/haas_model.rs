//! Verify and atomically publish a local Core ML artifact. No network or app startup effects.
use std::ffi::{CStr, CString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
pub(crate) struct Manifest {
    pub revision: String,
    pub folder: String,
    pub files: Vec<Asset>,
}

#[derive(Deserialize)]
pub(crate) struct Asset {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

fn rejected() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid pinned Core ML model")
}

fn verify_one(root: &Path, asset: &Asset) -> io::Result<()> {
    let mut path = root.to_path_buf();
    let mut components = Path::new(&asset.path).components().peekable();
    while let Some(Component::Normal(part)) = components.next() {
        path.push(part);
        let metadata = fs::symlink_metadata(&path)?;
        if components.peek().is_some() {
            if !metadata.is_dir() {
                return Err(rejected());
            }
            continue;
        }
        if !metadata.is_file() || metadata.len() != asset.bytes {
            return Err(rejected());
        }
        let mut hash = Sha256::new();
        let read = io::copy(&mut File::open(&path)?.take(asset.bytes + 1), &mut hash)?;
        if read == asset.bytes && format!("{:x}", hash.finalize()) == asset.sha256 {
            return Ok(());
        }
        return Err(rejected());
    }
    Err(rejected())
}

pub fn verify(root: &Path) -> io::Result<()> {
    if !root.is_absolute() || !fs::symlink_metadata(root)?.is_dir() {
        return Err(rejected());
    }
    let manifest = pinned()?;
    for asset in &manifest.files {
        verify_one(root, asset)?;
    }
    Ok(())
}

pub(crate) fn pinned() -> io::Result<Manifest> {
    serde_json::from_str(include_str!("../../../../tools/haas-coreml/manifest.json"))
        .map_err(io::Error::other)
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)
}

const MIN_FREE_BYTES: u64 = 5 * 1024 * 1024 * 1024;

fn require_space(root: &File, minimum: u64) -> io::Result<()> {
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: stat points to writable storage; successful fstatvfs initializes it.
    if unsafe { libc::fstatvfs(root.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: success was checked above.
    let stat = unsafe { stat.assume_init() };
    if u64::from(stat.f_bavail).saturating_mul(stat.f_frsize) < minimum {
        return Err(io::Error::from_raw_os_error(libc::ENOSPC));
    }
    Ok(())
}

pub(crate) struct Stage(PathBuf);

impl Stage {
    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub(crate) fn new(root: &Path) -> io::Result<Self> {
        let template = c_path(&root.join(".haas-stage.XXXXXX"))?;
        let mut bytes = template.into_bytes_with_nul();
        // SAFETY: bytes is a mutable NUL-terminated name ending in six Xs.
        let path = unsafe { libc::mkdtemp(bytes.as_mut_ptr().cast()) };
        if path.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: mkdtemp returned the same live buffer containing the resolved name.
        let name = unsafe { CStr::from_ptr(path) }.to_bytes();
        Ok(Self(
            Path::new(std::ffi::OsStr::from_bytes(name)).to_path_buf(),
        ))
    }
    pub(crate) fn for_download(root: &Path) -> io::Result<Self> {
        match fs::DirBuilder::new().mode(0o700).create(root) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let dir = private_model_root(root)?;
        require_space(&dir, MIN_FREE_BYTES)?;
        Self::new(root)
    }

    pub(crate) fn asset_path(&self, asset: &Asset) -> io::Result<PathBuf> {
        let relative = Path::new(&asset.path);
        if !relative
            .components()
            .all(|p| matches!(p, Component::Normal(_)))
        {
            return Err(rejected());
        }
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().ok_or_else(rejected)?)?;
        Ok(path)
    }

    pub(crate) fn check_download_space(&self) -> io::Result<()> {
        let dir = private_model_root(&self.0)?;
        require_space(&dir, 3 * 1024 * 1024 * 1024)
    }

    pub(crate) fn commit(mut self, folder: &str) -> io::Result<PathBuf> {
        if !matches!(
            Path::new(folder)
                .components()
                .collect::<Vec<_>>()
                .as_slice(),
            [Component::Normal(_)]
        ) {
            return Err(rejected());
        }
        let dest = self.0.parent().ok_or_else(rejected)?.join(folder);
        let from = c_path(&self.0)?;
        let to = c_path(&dest)?;
        // SAFETY: valid live C strings on the same volume. RENAME_EXCL never overwrites.
        if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } != 0 {
            return Err(io::Error::last_os_error());
        }
        self.0.clear();
        Ok(dest)
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn private_model_root(root: &Path) -> io::Result<File> {
    if !root.is_absolute() {
        return Err(rejected());
    }
    let root_handle = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(root)?;
    let meta = root_handle.metadata()?;
    // SAFETY: geteuid is a pure process identity query.
    if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Haas model root must be private",
        ));
    }
    Ok(root_handle)
}

fn publish(
    source: &Path,
    root: &Path,
    manifest: &Manifest,
    check_space: bool,
) -> io::Result<PathBuf> {
    if !source.is_absolute() || !fs::symlink_metadata(source)?.is_dir() || !root.is_absolute() {
        return Err(rejected());
    }
    if !matches!(
        Path::new(&manifest.folder)
            .components()
            .collect::<Vec<_>>()
            .as_slice(),
        [Component::Normal(_)]
    ) {
        return Err(rejected());
    }
    let root_handle = private_model_root(root)?;
    if check_space {
        require_space(&root_handle, MIN_FREE_BYTES)?;
    }
    let destination = root.join(&manifest.folder);
    match fs::symlink_metadata(&destination) {
        Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let stage = Stage::new(root)?;
    for asset in &manifest.files {
        let relative = Path::new(&asset.path);
        if !relative
            .components()
            .all(|p| matches!(p, Component::Normal(_)))
        {
            return Err(rejected());
        }
        let original = source.join(relative);
        let input = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(original)?;
        let meta = input.metadata()?;
        if !meta.is_file() || meta.len() != asset.bytes {
            return Err(rejected());
        }
        let output_path = stage.0.join(relative);
        fs::create_dir_all(output_path.parent().ok_or_else(rejected)?)?;
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(output_path)?;
        if io::copy(&mut input.take(asset.bytes + 1), &mut output)? != asset.bytes {
            return Err(rejected());
        }
        output.sync_all()?;
        verify_one(&stage.0, asset)?;
    }
    stage.commit(&manifest.folder)
}

/// Atomically publish the exact pinned bundle into an existing app-owned 0700
/// directory. Both paths must have stable, app-controlled ancestors. Downloads
/// and Core ML compilation are deliberately outside this operation.
pub fn install_verified(source: &Path, root: &Path) -> io::Result<PathBuf> {
    publish(source, root, &pinned()?, true)
}

const HELPER: &str = "murmur-haas-coreml";

fn helper_candidate(exe: &Path) -> Option<(&Path, PathBuf)> {
    if !exe.is_absolute() || exe.file_name()? != "murmur-app" {
        return None;
    }
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    if macos.file_name()? != "MacOS"
        || contents.file_name()? != "Contents"
        || bundle.extension()? != "app"
    {
        return None;
    }
    // Reject symlinks anywhere within the bundle path we're trusting.
    if ![bundle, contents, macos]
        .iter()
        .all(|path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()))
        || !fs::symlink_metadata(contents.join("Info.plist")).is_ok_and(|meta| meta.is_file())
    {
        return None;
    }
    let helper = macos.join(HELPER);
    let metadata = fs::symlink_metadata(&helper).ok()?;
    (metadata.is_file() && metadata.mode() & 0o111 != 0).then_some((bundle, helper))
}

/// Find the exact helper only inside the running, sealed macOS application bundle.
/// Call on a blocking worker, not during UI rendering or typing. Does not spawn
/// the helper or infer any engine capabilities.
pub fn bundled_helper() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let (bundle, helper) = helper_candidate(&exe)?;
    Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?
        .success()
        .then_some(helper)
}

/// Resolve the exact pinned directory beneath an app-owned model root and confirm
/// every asset. Does not start Core ML or advertise any loaded features.
pub fn verified_installed_model(root: &Path) -> io::Result<PathBuf> {
    let dir = private_model_root(root)?;
    let manifest = pinned()?;
    let path = root.join(manifest.folder);
    verify(&path)?;
    drop(dir);
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_manifest_is_nonempty_and_rejects_missing_files() {
        let manifest: Manifest =
            serde_json::from_str(include_str!("../../../../tools/haas-coreml/manifest.json"))
                .unwrap();
        assert_eq!(manifest.files.len(), 12);
        struct Temp(std::path::PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = fs::remove_file(self.0.join("test.bin"));
                let _ = fs::remove_dir(&self.0);
            }
        }
        let path =
            std::env::temp_dir().join(format!("murmur-haas-manifest-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let temp = Temp(path);
        assert!(verify(&temp.0).is_err());
        let payload = b"test";
        let asset = Asset {
            path: "test.bin".into(),
            bytes: payload.len() as u64,
            sha256: format!("{:x}", Sha256::digest(payload)),
        };
        let file = temp.0.join(&asset.path);
        fs::write(&file, payload).unwrap();
        assert!(verify_one(&temp.0, &asset).is_ok());
        fs::write(&file, b"abcd").unwrap();
        assert!(verify_one(&temp.0, &asset).is_err());
    }
    #[test]
    fn publishes_only_verified_bytes_without_replacing_existing_model() {
        let temp = Stage::new(&std::env::temp_dir()).unwrap();
        let source = Stage::new(&temp.0).unwrap();
        let installed = Stage::new(&temp.0).unwrap();
        let asset = Asset {
            path: "config.json".into(),
            bytes: 4,
            sha256: format!("{:x}", Sha256::digest(b"good")),
        };
        let manifest = Manifest {
            revision: "fixture".into(),
            folder: "only-version".into(),
            files: vec![asset],
        };
        let original = source.0.join("config.json");
        fs::write(&original, b"bad!").unwrap();
        assert!(publish(&source.0, &installed.0, &manifest, false).is_err());
        assert_eq!(fs::read_dir(&installed.0).unwrap().count(), 0);
        fs::remove_file(&original).unwrap();
        std::os::unix::fs::symlink("/dev/null", &original).unwrap();
        assert!(publish(&source.0, &installed.0, &manifest, false).is_err());
        assert_eq!(fs::read_dir(&installed.0).unwrap().count(), 0);
        fs::remove_file(&original).unwrap();
        fs::write(&original, b"good").unwrap();
        let path = publish(&source.0, &installed.0, &manifest, false).unwrap();
        assert_eq!(fs::read(path.join("config.json")).unwrap(), b"good");
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o700);
        assert_eq!(
            fs::metadata(path.join("config.json")).unwrap().mode() & 0o777,
            0o600
        );
        assert_eq!(
            publish(&source.0, &installed.0, &manifest, false)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read_dir(&installed.0).unwrap().count(), 1);
    }
    #[test]
    fn volume_check_refuses_insufficient_available_space() {
        let temp = Stage::new(&std::env::temp_dir()).unwrap();
        let handle = private_model_root(temp.path()).unwrap();
        assert_eq!(
            require_space(&handle, u64::MAX).unwrap_err().raw_os_error(),
            Some(libc::ENOSPC)
        );
    }

    #[test]
    fn helper_candidate_requires_an_executable_in_exact_bundle_layout() {
        use std::os::unix::fs::PermissionsExt;
        let temp = Stage::new(&std::env::temp_dir()).unwrap();
        let bundle = temp.0.join("Murmur.app");
        let macos = bundle.join("Contents/MacOS");
        fs::create_dir_all(&macos).unwrap();
        fs::write(bundle.join("Contents/Info.plist"), b"fixture").unwrap();
        let exe = macos.join("murmur-app");
        let helper = macos.join(HELPER);
        fs::write(&helper, b"fixture").unwrap();
        assert!(helper_candidate(&exe).is_none());
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            helper_candidate(&exe),
            Some((bundle.as_path(), helper.clone()))
        );
        assert!(helper_candidate(&macos.join("another-app")).is_none());
        fs::rename(&helper, macos.join("alternate")).unwrap();
        std::os::unix::fs::symlink(macos.join("alternate"), &helper).unwrap();
        assert!(helper_candidate(&exe).is_none());
    }
}
