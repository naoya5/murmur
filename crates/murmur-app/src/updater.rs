//! SOT: app-updater
//!
//! What: Murmur's self-updater: one `latest.json` fetch, a semver comparison, a minisign check of
//! the artifact and the bundle swap that installs it.
//! Why: it replaces `tauri-plugin-updater`, which came with the Tauri shell. Updates are the only
//! network call besides model download (G11), so they are checked only when
//! `settings.auto_check_updates` is on, and nothing is installed until the signature over the
//! downloaded artifact matches the pinned public key. The two constants below are the only copies
//! of the endpoint and the key in the repository, and a test pins their shape.
//! Where: `check` and `install` are the two operations (`check_now` / `install_now` run them from a
//! blocking thread), `schedule` runs the background check, `Status`/`State` are what
//! `crate::main_window` shows in the banner and the About tab, and `crate::tray` has the menu item.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::Engine;
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde::Deserialize;

/// The release endpoint: the `latest.json` asset of the newest published release, which the release
/// runbook writes (`.agents/skills/murmur-release`).
pub const ENDPOINT: &str = "https://github.com/naoya5/murmur/releases/latest/download/latest.json";
/// The minisign public key: the minisign public key file (`untrusted comment` line included),
/// base64-encoded. It pairs with the release signing key; never change it in place.
pub const PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDQ3NUZDRTVCMzBFMjVBRTYKUldUbVd1SXdXODVmUnplb3JZakhSdER4VmJxNG9sYitKWmIyRzRFS0g1dEpGd0g2a1VsZ0RKWm0K";
/// The `platforms` key of this build: Murmur ships for Apple silicon only.
pub const TARGET: &str = "darwin-aarch64";
/// How often the background check runs.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
/// Wait this long after start so the check never competes with app start-up.
pub const START_DELAY: Duration = Duration::from_secs(10);
/// Upper bound for one check (G5).
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// Upper bound for one download: the user waits on it, but not forever (G5).
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Bound on unpacking and on copying the new bundle into place (G5).
pub const STEP_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// A download larger than this is refused before it is buffered.
const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;
/// GitHub answers without one, but a requests without a user agent is rude and often blocked.
const USER_AGENT: &str = concat!("Murmur/", env!("CARGO_PKG_VERSION"));
/// Why an install cannot proceed: the app is not inside a bundle to replace.
const NOT_BUNDLED: &str =
    "Murmur is not running from a .app bundle, so an update cannot replace it";
/// Why a check or an install failed. The variant is the kind the UI words differently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    /// The endpoint could not be reached, or answered with nothing usable.
    Check(String),
    /// The artifact's minisign signature did not match the pinned key.
    Signature(String),
    /// The artifact was downloaded but could not be unpacked or put in place.
    Install(String),
}

impl UpdateError {
    /// The kind the About row and the banner word differently (`check` or `install`). A signature
    /// that fails is an install failure: the user was already past the check.
    pub fn kind(&self) -> &'static str {
        match self {
            UpdateError::Check(_) => "check",
            UpdateError::Signature(_) | UpdateError::Install(_) => "install",
        }
    }

    /// The reason, without the sentence the UI puts in front of it.
    pub fn message(&self) -> &str {
        match self {
            UpdateError::Check(message)
            | UpdateError::Signature(message)
            | UpdateError::Install(message) => message,
        }
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpdateError::Check(message) => write!(f, "update check failed: {message}"),
            UpdateError::Signature(message) => write!(f, "update signature failed: {message}"),
            UpdateError::Install(message) => write!(f, "update install failed: {message}"),
        }
    }
}

impl std::error::Error for UpdateError {}

/// A newer version found on the update endpoint, as the About row and the banner show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    /// Release notes, if the release has any.
    pub notes: Option<String>,
    /// Publication date as the manifest writes it, if known.
    pub date: Option<String>,
}

/// A newer version with what installing it needs: the artifact and its signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub info: UpdateInfo,
    pub url: String,
    pub signature: String,
}

/// The part of `latest.json` this shell reads. The manifest is Tauri's static format: a version, a
/// date, notes, and one entry per platform.
#[derive(Debug, Deserialize)]
pub struct Manifest {
    pub version: String,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub pub_date: Option<String>,
    #[serde(default)]
    pub platforms: BTreeMap<String, PlatformRelease>,
}

/// One platform's artifact and the minisign signature over it.
#[derive(Debug, Clone, Deserialize)]
pub struct PlatformRelease {
    pub url: String,
    pub signature: String,
}

/// Coarse, monotone milestones. Percentages are emitted at most once per five percent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Progress {
    Downloading(Option<u8>),
    Verifying,
    Installing,
}

/// What the About row and the update banner show, as `UpdateState` in `src/app/updates.tsx`.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    /// Nothing asked yet.
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Installing(Release, Progress),
    /// The authenticated update is staged; the running bundle still contains the old version.
    Ready(Release),
    /// The last attempt failed; the release it failed on, if it got that far.
    Failed {
        error: UpdateError,
        release: Option<Release>,
    },
}

/// The window's update state: the status, and whether the banner was put away for this release.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub status: Status,
    pub dismissed: bool,
    revision: u64,
}

impl Default for State {
    fn default() -> State {
        State {
            status: Status::Idle,
            dismissed: false,
            revision: 0,
        }
    }
}

impl State {
    /// A check or an install runs: both buttons are disabled and the row spins.
    pub fn busy(&self) -> bool {
        matches!(
            self.status,
            Status::Checking | Status::Installing(..) | Status::Ready(_)
        )
    }

    fn release(&self) -> Option<&Release> {
        match &self.status {
            Status::Available(release)
            | Status::Ready(release)
            | Status::Installing(release, _) => Some(release),
            Status::Failed { release, .. } => release.as_ref(),
            Status::Idle | Status::Checking | Status::UpToDate => None,
        }
    }

    pub fn info(&self) -> Option<&UpdateInfo> {
        self.release().map(|release| &release.info)
    }

    /// A button is valid only for the precise offer/attempt the user saw.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn dismiss(&mut self, rendered: u64) {
        if rendered == self.revision && !self.busy() {
            self.dismissed = true;
            self.changed();
        }
    }

    pub fn progress(&self) -> Option<Progress> {
        match self.status {
            Status::Installing(_, progress) => Some(progress),
            _ => None,
        }
    }

    /// The release the banner shows: none once it was dismissed, and none when the app is up to
    /// date or nothing has been found.
    pub fn banner(&self) -> Option<&UpdateInfo> {
        if self.dismissed {
            return None;
        }
        self.info()
    }

    /// Background results must never change the signed artifact under an in-flight operation,
    /// resurrect a dismissed offer, replace a newer version, or hide a retryable failure.
    pub fn offer(&mut self, release: Release) {
        if self.busy()
            || self.info().is_some_and(|old| {
                !matches!(is_newer(&old.version, &release.info.version), Ok(true))
            })
        {
            return;
        }
        self.changed();
        self.status = Status::Available(release);
        self.dismissed = false;
    }

    /// A check was asked for: the previous answer is dropped.
    pub fn begin_check(&mut self) {
        self.changed();
        self.status = Status::Checking;
    }

    /// A check finished: the release found, or that there is none.
    pub fn checked(&mut self, found: Option<Release>) {
        self.changed();
        self.status = match found {
            Some(info) => {
                self.dismissed = false;
                Status::Available(info)
            }
            None => Status::UpToDate,
        };
    }

    /// A check failed. Nothing was found, so the banner has nothing to show.
    pub fn check_failed(&mut self, error: UpdateError) {
        self.changed();
        self.status = Status::Failed {
            error,
            release: None,
        };
    }

    /// An actionable offer has one complete signed release, shared by the banner and About.
    /// No second install/retry can start while this token is live.
    pub fn begin_install(&mut self, rendered: u64) -> Option<(u64, Release)> {
        if self.busy() || rendered != self.revision {
            return None;
        }
        let release = self.release()?.clone();
        self.changed();
        self.status = Status::Installing(release.clone(), Progress::Downloading(None));
        Some((self.revision, release))
    }

    pub fn advance(&mut self, attempt: u64, next: Progress) {
        if self.revision == attempt
            && let Status::Installing(_, ref mut current) = self.status
        {
            *current = (*current).max(next);
        }
    }

    pub fn prepared(&mut self, attempt: u64) {
        if self.revision == attempt
            && let Status::Installing(release, _) = &self.status
        {
            self.status = Status::Ready(release.clone());
            self.changed();
        }
    }

    /// A ready artifact may be explicitly discarded until the user commits to Quit.
    pub fn cancel_preparation(&mut self, rendered: u64, discard: impl FnOnce(&str) -> bool) {
        if self.revision == rendered
            && let Status::Ready(release) = &self.status
            && discard(&release.info.version)
        {
            self.status = Status::Available(release.clone());
            self.changed();
        }
    }

    /// Retain exactly what failed, including its signature, for an explicit retry.
    pub fn install_failed(&mut self, attempt: u64, error: UpdateError) {
        if self.revision == attempt
            && let Status::Installing(release, _) = &self.status
        {
            self.status = Status::Failed {
                error,
                release: Some(release.clone()),
            };
            self.changed();
        }
    }
}

/// This build's version, from the workspace manifest (`SOT: app-version`).
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// `current` as semver, or why it is not one.
fn parse_version(version: &str) -> Result<Version, UpdateError> {
    Version::parse(version)
        .map_err(|error| UpdateError::Check(format!("\"{version}\" is not a version: {error}")))
}

/// Whether `offered` is newer than `current`. A build with a suffix (`0.1.5-beta.1`) compares as
/// semver says it does, so a pre-release never replaces a release of the same number.
pub fn is_newer(current: &str, offered: &str) -> Result<bool, UpdateError> {
    Ok(parse_version(offered)? > parse_version(current)?)
}

/// Reads a `latest.json` body: the release this build should move to, or `None` when it is current
/// (or newer, which a rollback must not undo).
pub fn parse_manifest(json: &str, current: &str) -> Result<Option<Release>, UpdateError> {
    let manifest: Manifest = serde_json::from_str(json)
        .map_err(|error| UpdateError::Check(format!("latest.json is not readable: {error}")))?;
    if !is_newer(current, &manifest.version)? {
        return Ok(None);
    }
    let platform = manifest
        .platforms
        .get(TARGET)
        .ok_or_else(|| UpdateError::Check(format!("latest.json has no artifact for {TARGET}")))?;
    if !platform.url.starts_with("https://") {
        return Err(UpdateError::Check(format!(
            "the artifact is not served over https: {}",
            platform.url
        )));
    }
    if platform.signature.trim().is_empty() {
        return Err(UpdateError::Check(
            "latest.json carries no signature for the artifact".to_owned(),
        ));
    }
    Ok(Some(Release {
        info: UpdateInfo {
            version: manifest.version,
            notes: manifest.notes,
            date: manifest.pub_date,
        },
        url: platform.url.clone(),
        signature: platform.signature.clone(),
    }))
}

/// Verifies `data` against `signature`, both as the release publishes them: the public key and the
/// signature are base64 of the minisign files (comments included), as `latest.json` keeps them.
pub fn verify_signature(public_key: &str, signature: &str, data: &[u8]) -> Result<(), UpdateError> {
    let key = decode_text(public_key, "the public key")?;
    let public_key = PublicKey::decode(&key)
        .map_err(|error| UpdateError::Signature(format!("the public key is unusable: {error}")))?;
    let text = decode_text(signature, "the signature")?;
    let signature = Signature::decode(&text)
        .map_err(|error| UpdateError::Signature(format!("the signature is unusable: {error}")))?;
    public_key
        .verify(data, &signature, true)
        .map_err(|error| UpdateError::Signature(format!("the artifact does not match: {error}")))
}

/// Base64 of a minisign file, back to its text.
fn decode_text(encoded: &str, what: &str) -> Result<String, UpdateError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|error| UpdateError::Signature(format!("{what} is not base64: {error}")))?;
    String::from_utf8(bytes)
        .map_err(|_| UpdateError::Signature(format!("{what} is not text after base64")))
}

/// The HTTP client both operations share: a bounded connect, no cookies, nothing kept.
fn client() -> Result<reqwest::Client, UpdateError> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .user_agent(USER_AGENT)
        .build()
        .map_err(|error| UpdateError::Check(format!("no HTTP client: {error}")))
}

#[cfg(test)]
fn local_fixture_client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// Checks the endpoint once. `None` means this build is current.
pub async fn check(endpoint: &str, current: &str) -> Result<Option<Release>, UpdateError> {
    let client = client()?;
    let body = match tokio::time::timeout(CHECK_TIMEOUT, fetch(&client, endpoint)).await {
        Ok(result) => result?,
        Err(_) => {
            return Err(UpdateError::Check(
                "the update endpoint did not answer in time".to_owned(),
            ));
        }
    };
    parse_manifest(&body, current)
}

/// Fetches the manifest body.
async fn fetch(client: &reqwest::Client, endpoint: &str) -> Result<String, UpdateError> {
    let response = client
        .get(endpoint)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| UpdateError::Check(error.to_string()))?;
    if !response.status().is_success() {
        return Err(UpdateError::Check(format!(
            "the update endpoint answered {}",
            response.status()
        )));
    }
    response
        .text()
        .await
        .map_err(|error| UpdateError::Check(error.to_string()))
}

/// Checks from a blocking thread (the main window's check button).
pub fn check_now() -> Result<Option<Release>, UpdateError> {
    let runtime = blocking_runtime().map_err(UpdateError::Check)?;
    match runtime.block_on(async {
        tokio::time::timeout(CHECK_TIMEOUT, check(ENDPOINT, current_version())).await
    }) {
        Ok(result) => result,
        Err(_) => Err(UpdateError::Check(
            "the update endpoint did not answer in time".to_owned(),
        )),
    }
}

/// Downloads, verifies and installs `release`, then queues a restart after the old instance
/// has finished shutting down. Runs from a blocking thread.
pub fn install_now(release: &Release, progress: impl Fn(Progress)) -> Result<PathBuf, UpdateError> {
    let runtime = blocking_runtime().map_err(UpdateError::Install)?;
    match runtime.block_on(async {
        tokio::time::timeout(DOWNLOAD_TIMEOUT, install(release, &progress)).await
    }) {
        Ok(result) => result,
        Err(_) => Err(UpdateError::Install(
            "the download did not finish in time".to_owned(),
        )),
    }
}

/// One async runtime for a blocking caller: Murmur's own pool is already busy with it.
fn blocking_runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("no async runtime: {error}"))
}

/// Downloads and authenticates the artifact, queues it for application at orderly shutdown.
async fn install(release: &Release, progress: &impl Fn(Progress)) -> Result<PathBuf, UpdateError> {
    let bundle = current_bundle().ok_or_else(|| UpdateError::Install(NOT_BUNDLED.to_owned()))?;
    let original = bundle_identity(&bundle)?;
    let client = client().map_err(|error| match error {
        UpdateError::Check(message) => UpdateError::Install(message),
        other => other,
    })?;
    let artifact =
        match tokio::time::timeout(DOWNLOAD_TIMEOUT, download(&client, &release.url, progress))
            .await
        {
            Ok(result) => result?,
            Err(_) => {
                return Err(UpdateError::Install(
                    "the download did not finish in time".to_owned(),
                ));
            }
        };
    // Nothing is written anywhere until the signature over exactly these bytes is good.
    progress(Progress::Verifying);
    verify_signature(PUBLIC_KEY, &release.signature, &artifact)?;
    progress(Progress::Installing);
    let staged = PendingUpdate::stage(release, &artifact, bundle.clone(), original)?;
    drop(artifact);
    let mut pending = PENDING_RESTART
        .lock()
        .map_err(|_| UpdateError::Install("the update restart is unavailable".to_owned()))?;
    pending.stage(staged)?;
    Ok(bundle)
}

/// Unpack and copy the authenticated archive before entering the short restart commit gate.
#[cfg(test)]
fn prepare(
    archive: &Path,
    work: &Path,
    bundle: &Path,
    original: BundleIdentity,
    version: &str,
) -> Result<PreparedSwap, UpdateError> {
    extract(archive, work)?;
    prepare_extracted(work, bundle, original, version)
}

fn prepare_extracted(
    work: &Path,
    bundle: &Path,
    original: BundleIdentity,
    version: &str,
) -> Result<PreparedSwap, UpdateError> {
    let staged = find_app(work)?;
    let prepared = prepare_swap(&staged, bundle, original)?;
    // Validate the exact copied app that will be exchanged, not merely the archive's
    // signature: a legitimate signature alone does not bind metadata in latest.json.
    verify_candidate(&prepared.backup.path().join("Murmur.app"), version)?;
    Ok(prepared)
}

#[cfg(target_os = "macos")]
fn verify_candidate(bundle: &Path, version: &str) -> Result<(), UpdateError> {
    use std::os::unix::fs::PermissionsExt;
    let contents = bundle.join("Contents");
    let macos = contents.join("MacOS");
    for dir in [bundle, contents.as_path(), macos.as_path()] {
        if !std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) {
            return Err(UpdateError::Install(
                "the signed bundle has an invalid directory".to_owned(),
            ));
        }
    }
    let plist = contents.join("Info.plist");
    let executable = macos.join("murmur-app");
    if !std::fs::symlink_metadata(&plist).is_ok_and(|meta| meta.is_file())
        || !std::fs::symlink_metadata(&executable)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    {
        return Err(UpdateError::Install(
            "the signed bundle is missing its expected executable or Info.plist".to_owned(),
        ));
    }
    let work = PrivateDir::create(&std::env::temp_dir(), "murmur-info.XXXXXX")?;
    for (key, expected) in [
        ("CFBundleIdentifier", murmur_runtime::app::BUNDLE_ID),
        ("CFBundleShortVersionString", version),
        ("CFBundleExecutable", "murmur-app"),
        ("CFBundlePackageType", "APPL"),
    ] {
        let output = work.path().join(key);
        let file = std::fs::File::create(&output).map_err(|error| {
            UpdateError::Install(format!("cannot read bundle metadata: {error}"))
        })?;
        let mut command = std::process::Command::new("/usr/bin/plutil");
        command
            .args(["-extract", key, "raw", "-expect", "string", "-n", "-o", "-"])
            .arg(&plist)
            .stdout(file)
            .stderr(std::process::Stdio::null());
        run_with_timeout(&mut command, Duration::from_secs(10)).map_err(|error| {
            UpdateError::Install(format!("the signed bundle lacks valid {key}: {error}"))
        })?;
        if std::fs::read(&output)
            .map_err(|error| UpdateError::Install(format!("cannot read {key}: {error}")))?
            != expected.as_bytes()
        {
            return Err(UpdateError::Install(format!(
                "the signed bundle's {key} does not match the release"
            )));
        }
    }
    let mut command = std::process::Command::new("/usr/bin/codesign");
    command
        .args(["--verify", "--deep", "--strict"])
        .arg(bundle)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    run_with_timeout(&mut command, STEP_TIMEOUT).map_err(|error| {
        UpdateError::Install(format!(
            "the copied bundle failed macOS code signature verification: {error}"
        ))
    })
}

#[cfg(not(target_os = "macos"))]
fn verify_candidate(_bundle: &Path, _version: &str) -> Result<(), UpdateError> {
    Err(UpdateError::Install(
        "self-update is available on macOS only".to_owned(),
    ))
}

/// Fetches the artifact bytes, refusing anything larger than [`MAX_ARTIFACT_BYTES`].
async fn download(
    client: &reqwest::Client,
    url: &str,
    progress: &impl Fn(Progress),
) -> Result<Vec<u8>, UpdateError> {
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|error| UpdateError::Install(error.to_string()))?;
    if !response.status().is_success() {
        return Err(UpdateError::Install(format!(
            "the artifact answered {}",
            response.status()
        )));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_ARTIFACT_BYTES)
    {
        return Err(UpdateError::Install(
            "the artifact is larger than an update should be".to_owned(),
        ));
    }
    let length = response.content_length().filter(|&length| length > 0);
    let mut bytes = Vec::new();
    let mut last_bucket = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| UpdateError::Install(error.to_string()))?
    {
        let received = (bytes.len() as u64).saturating_add(chunk.len() as u64);
        if received > MAX_ARTIFACT_BYTES {
            return Err(UpdateError::Install(
                "the artifact is larger than an update should be".to_owned(),
            ));
        }
        bytes.extend_from_slice(&chunk);
        if let Some(total) = length {
            let bucket = ((received * 20 / total).min(20)) as u8;
            if bucket > last_bucket {
                progress(Progress::Downloading(Some(bucket * 5)));
                last_bucket = bucket;
            }
        }
    }
    Ok(bytes)
}

/// Atomically create private update folders and remove only the folders this process made.
struct PrivateDir(PathBuf);

impl PrivateDir {
    #[cfg(unix)]
    fn create(parent: &Path, name: &str) -> Result<Self, UpdateError> {
        use std::ffi::{CStr, CString, OsStr};
        use std::os::unix::ffi::OsStrExt;
        let template = CString::new(parent.join(name).as_os_str().as_bytes()).map_err(|error| {
            UpdateError::Install(format!("cannot name the update folder: {error}"))
        })?;
        let mut bytes = template.into_bytes_with_nul();
        // SAFETY: mkdtemp accepts a writable NUL-terminated template ending in six Xs
        // and creates its mode-0700 directory atomically.
        let path = unsafe { libc::mkdtemp(bytes.as_mut_ptr().cast()) };
        if path.is_null() {
            return Err(UpdateError::Install(format!(
                "no private update folder: {}",
                std::io::Error::last_os_error()
            )));
        }
        // SAFETY: mkdtemp returned the initialized template in the live bytes buffer.
        let name = unsafe { CStr::from_ptr(path) }.to_bytes();
        Ok(Self(PathBuf::from(OsStr::from_bytes(name))))
    }

    #[cfg(not(unix))]
    fn create(_parent: &Path, _name: &str) -> Result<Self, UpdateError> {
        Err(UpdateError::Install(
            "self-update is available on macOS only".to_owned(),
        ))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            tracing::warn!(%error, "could not clean an update staging folder");
        }
    }
}

/// Unpacks the artifact into `work`: a `.app` bundle tarred by `scripts/bundle-macos.sh
/// --updater-tarball`.
#[cfg(test)]
fn extract(archive: &Path, work: &Path) -> Result<(), UpdateError> {
    let mut command = std::process::Command::new("/usr/bin/tar");
    command
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(work)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    run_with_timeout(&mut command, STEP_TIMEOUT)
        .map_err(|error| UpdateError::Install(format!("the archive did not unpack: {error}")))
}

/// The `.app` the archive unpacked.
fn find_app(dir: &Path) -> Result<PathBuf, UpdateError> {
    let entries = std::fs::read_dir(dir).map_err(|error| {
        UpdateError::Install(format!("the unpacked folder is unreadable: {error}"))
    })?;
    let mut found = None;
    for entry in entries {
        let entry = entry.map_err(|error| {
            UpdateError::Install(format!("cannot read the staged bundle: {error}"))
        })?;
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) == Some("app") {
            let file_type = entry.file_type().map_err(|error| {
                UpdateError::Install(format!("cannot inspect the staged bundle: {error}"))
            })?;
            if !file_type.is_dir() || found.is_some() {
                return Err(UpdateError::Install(
                    "the archive must contain one real .app bundle".to_owned(),
                ));
            }
            found = Some(path);
        }
    }
    found.ok_or_else(|| UpdateError::Install("the archive holds no .app bundle".to_owned()))
}

/// Identity of the installed bundle when the download started.
type BundleIdentity = (u64, u64);

#[cfg(unix)]
fn bundle_identity(path: &Path) -> Result<BundleIdentity, UpdateError> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        UpdateError::Install(format!("the installed bundle is unavailable: {error}"))
    })?;
    if !metadata.is_dir() {
        return Err(UpdateError::Install(
            "the installed bundle is not a regular directory".to_owned(),
        ));
    }
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn bundle_identity(_path: &Path) -> Result<BundleIdentity, UpdateError> {
    Err(UpdateError::Install(
        "self-update is available on macOS only".to_owned(),
    ))
}

/// A copied bundle ready for the brief, atomic exchange. Before commit this owns only the new
/// copy; after a successful exchange the returned guard owns the old copy.
struct PreparedSwap {
    backup: PrivateDir,
    target: PathBuf,
    original: BundleIdentity,
}

impl PreparedSwap {
    fn commit(self) -> Result<PrivateDir, UpdateError> {
        self.commit_with(exchange)
    }

    fn commit_with(
        self,
        exchange: impl FnOnce(&Path, &Path) -> Result<(), UpdateError>,
    ) -> Result<PrivateDir, UpdateError> {
        if bundle_identity(&self.target)? != self.original {
            return Err(UpdateError::Install(
                "the installed bundle changed during the update; restart and try again".to_owned(),
            ));
        }
        let next = self.backup.path().join("Murmur.app");
        let prepared_identity = bundle_identity(&next)?;
        exchange(&next, &self.target)?;
        // An independent installer could replace the destination between our identity check
        // and rename. Never delete the exchanged directory until its identity is confirmed.
        if bundle_identity(&next).ok() != Some(self.original)
            || bundle_identity(&self.target).ok() != Some(prepared_identity)
        {
            let recovery = self.backup.path().display().to_string();
            std::mem::forget(self.backup);
            return Err(UpdateError::Install(format!(
                "the installed bundle changed during the exchange; both directories were left in place. Check the installed app and retained folder {recovery} manually"
            )));
        }
        Ok(self.backup)
    }
}

/// Copy next to the target before revalidating and atomically exchanging the directories. No
/// deletion, partial move, or destructive copy fallback on failure.
fn prepare_swap(
    staged: &Path,
    target: &Path,
    original: BundleIdentity,
) -> Result<PreparedSwap, UpdateError> {
    let parent = target.parent().ok_or_else(|| {
        UpdateError::Install("the running bundle has no folder to sit in".to_owned())
    })?;
    let backup = PrivateDir::create(parent, ".Murmur.update.XXXXXX")?;
    copy_tree(staged, &backup.path().join("Murmur.app"))?;
    Ok(PreparedSwap {
        backup,
        target: target.to_path_buf(),
        original,
    })
}

#[cfg(target_os = "macos")]
fn exchange(from: &Path, to: &Path) -> Result<(), UpdateError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let path = |value: &Path| {
        CString::new(value.as_os_str().as_bytes())
            .map_err(|error| UpdateError::Install(format!("invalid bundle path: {error}")))
    };
    let from = path(from)?;
    let to = path(to)?;
    // SAFETY: both arguments are live, immutable NUL-terminated paths. RENAME_SWAP
    // exchanges both existing directories atomically on supported volumes.
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) };
    if result != 0 {
        return Err(UpdateError::Install(format!(
            "the bundles could not be exchanged safely: {}; install manually",
            std::io::Error::last_os_error()
        )));
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn exchange(_from: &Path, _to: &Path) -> Result<(), UpdateError> {
    Err(UpdateError::Install(
        "self-update is available on macOS only".to_owned(),
    ))
}

/// Copies a folder, keeping its permissions and extended attributes (`ditto` on macOS).
fn copy_tree(from: &Path, to: &Path) -> Result<(), UpdateError> {
    let mut command = std::process::Command::new("/usr/bin/ditto");
    command
        .arg(from)
        .arg(to)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    run_with_timeout(&mut command, STEP_TIMEOUT).map_err(|error| {
        UpdateError::Install(format!("the new bundle could not be copied: {error}"))
    })
}

/// The `.app` the running executable lives in, if it runs from one at all (a `cargo run` does not).
pub fn bundle_of(executable: &Path) -> Option<PathBuf> {
    let macos = executable.parent()?;
    if macos.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents = macos.parent()?;
    if contents.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let bundle = contents.parent()?;
    let is_app = bundle.extension().and_then(|extension| extension.to_str()) == Some("app");
    is_app.then(|| bundle.to_path_buf())
}

/// This build's own bundle, when it runs from one.
pub fn current_bundle() -> Option<PathBuf> {
    bundle_of(&std::env::current_exe().ok()?)
}

/// Ready owns only the authenticated archive as an unlinked file. A prepared .app must never
/// replace the old app or sit beside it while recording and inference helpers may still run.
struct PendingUpdate {
    archive: std::fs::File,
    signature: String,
    version: String,
    bundle: PathBuf,
    original: BundleIdentity,
}

impl PendingUpdate {
    fn stage(
        release: &Release,
        bytes: &[u8],
        bundle: PathBuf,
        original: BundleIdentity,
    ) -> Result<Self, UpdateError> {
        use std::io::Write;
        let work = PrivateDir::create(&std::env::temp_dir(), "murmur-stage.XXXXXX")?;
        let name = work.path().join("archive");
        let mut archive = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&name)
            .map_err(|error| UpdateError::Install(format!("cannot stage update: {error}")))?;
        // Remove its name BEFORE writing authenticated bytes. Process exit releases the last
        // descriptor, including forced quit. No long-lived on-disk candidate is trusted.
        std::fs::remove_file(&name).map_err(|error| {
            UpdateError::Install(format!("cannot make update staging private: {error}"))
        })?;
        archive
            .write_all(bytes)
            .map_err(|error| UpdateError::Install(format!("cannot stage update: {error}")))?;
        let pending = Self {
            archive,
            signature: release.signature.clone(),
            version: release.info.version.clone(),
            bundle,
            original,
        };
        pending.extract_verified(work.path())?;
        verify_candidate(&find_app(work.path())?, &pending.version)?;
        Ok(pending)
    }

    fn extract_verified(&self, work: &Path) -> Result<(), UpdateError> {
        use std::io::{Read, Seek, SeekFrom};
        let error = |error| UpdateError::Install(format!("cannot read staged update: {error}"));
        let mut archive = self.archive.try_clone().map_err(error)?;
        archive.seek(SeekFrom::Start(0)).map_err(error)?;
        let mut bytes = Vec::new();
        (&mut archive)
            .take(MAX_ARTIFACT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(error)?;
        if bytes.len() as u64 > MAX_ARTIFACT_BYTES {
            return Err(UpdateError::Install(
                "staged update is too large".to_owned(),
            ));
        }
        verify_signature(PUBLIC_KEY, &self.signature, &bytes)?;
        // Tar receives only the anonymous descriptor just verified, not a mutable file path.
        drop(bytes);
        archive.seek(SeekFrom::Start(0)).map_err(error)?;
        let mut command = std::process::Command::new("/usr/bin/tar");
        command
            .args(["-xzf", "-", "-C"])
            .arg(work)
            .stdin(archive)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        run_with_timeout(&mut command, STEP_TIMEOUT)
            .map_err(|error| UpdateError::Install(format!("the archive did not unpack: {error}")))
    }

    fn apply(self) -> Result<Restart, UpdateError> {
        if bundle_identity(&self.bundle)? != self.original {
            return Err(UpdateError::Install(
                "the installed bundle changed while the update was ready".to_owned(),
            ));
        }
        let work = PrivateDir::create(&std::env::temp_dir(), "murmur-apply.XXXXXX")?;
        self.extract_verified(work.path())?;
        let prepared = prepare_extracted(work.path(), &self.bundle, self.original, &self.version)?;
        let backup = prepared.commit()?;
        Ok(Restart {
            bundle: self.bundle,
            backup,
        })
    }
}

/// A completed swap whose new app may start only after the old single-instance lock is released.
struct Restart {
    bundle: PathBuf,
    backup: PrivateDir,
}

struct RestartGate {
    closed: bool,
    explicit_consent: bool,
    restart: Option<PendingUpdate>,
}

impl RestartGate {
    fn stage(&mut self, staged: PendingUpdate) -> Result<(), UpdateError> {
        if self.closed {
            return Err(UpdateError::Install(
                "Murmur is quitting; the update was not installed".to_owned(),
            ));
        }
        if self.restart.is_some() {
            return Err(UpdateError::Install(
                "an update is already ready; restart Murmur".to_owned(),
            ));
        }
        self.restart = Some(staged);
        Ok(())
    }

    fn explicit_quit(&mut self) {
        if !self.closed {
            self.closed = true;
            self.explicit_consent = self.restart.is_some();
        }
    }

    fn cancel(&mut self, version: &str) -> Option<PendingUpdate> {
        if !self.closed
            && self
                .restart
                .as_ref()
                .is_some_and(|pending| pending.version == version)
        {
            self.restart.take()
        } else {
            None
        }
    }

    fn finish(&mut self) -> (Option<PendingUpdate>, bool) {
        self.closed = true;
        (self.restart.take(), self.explicit_consent)
    }
}

static PENDING_RESTART: std::sync::Mutex<RestartGate> = std::sync::Mutex::new(RestartGate {
    closed: false,
    explicit_consent: false,
    restart: None,
});

/// Only an explicit tray Quit while the candidate is Ready consents to apply/relaunch.
pub(crate) fn request_explicit_quit() {
    if let Ok(mut gate) = PENDING_RESTART.lock() {
        gate.explicit_quit();
    }
}

/// Cancel exactly the Ready release while the UI is still running. Dropping the anonymous
/// archive closes its descriptor outside the gate.
pub(crate) fn cancel_prepared(version: &str) -> bool {
    let cancelled = PENDING_RESTART
        .lock()
        .ok()
        .and_then(|mut gate| gate.cancel(version));
    cancelled.is_some()
}

/// Called after any Rune loop exit, including OS shutdown. Non-explicit exits discard Ready.
pub(crate) fn close_restart_gate() {
    if let Ok(mut gate) = PENDING_RESTART.lock() {
        gate.closed = true;
    }
}

pub(crate) fn finish_restart(instance: Option<crate::single_instance::Instance>) {
    let restart = PENDING_RESTART.lock().ok().and_then(|mut pending| {
        let (item, consent) = pending.finish();
        if consent { item } else { None }
    });
    let applied = match restart {
        Some(pending) if instance.is_some() => pending.apply().map(Some),
        Some(_) => Err(UpdateError::Install(
            "cannot apply an update without the instance lock".to_owned(),
        )),
        None => Ok(None),
    };
    match applied {
        Ok(restart) => {
            if !finish_restart_with(instance, restart, relaunch) {
                show_restart_alert(true);
            }
        }
        Err(error) => {
            tracing::error!(%error, "Murmur update could not be applied; reopen manually");
            drop(instance);
            show_restart_alert(false);
        }
    }
}

fn show_restart_alert(applied: bool) {
    // The UI loop has ended; use static scripts without untrusted interpolation.
    let script = if applied {
        "display alert \"Murmur update installed / 更新をインストールしました\" message \"Murmur could not reopen automatically. Please open Murmur manually.\n自動再起動できませんでした。Murmurを手動で開いてください。\" giving up after 30"
    } else {
        "display alert \"Murmur update not applied / 更新を適用できませんでした\" message \"Please reopen Murmur and retry the update, or install manually.\nMurmurを開き直して再試行するか、手動でインストールしてください。\" giving up after 30"
    };
    let mut alert = std::process::Command::new("/usr/bin/osascript");
    alert
        .args(["-e", script])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let _ = run_with_timeout(&mut alert, Duration::from_secs(35));
}

fn finish_restart_with(
    instance: Option<crate::single_instance::Instance>,
    restart: Option<Restart>,
    open: impl FnOnce(&Path) -> Result<(), UpdateError>,
) -> bool {
    drop(instance);
    if let Some(restart) = restart {
        let result = open(&restart.bundle);
        if let Err(error) = result {
            // LaunchServices did not confirm the open request. Keep the known good prior bundle;
            // do not swap again while a new process might already have started.
            tracing::error!(%error, backup = %restart.backup.path().display(), "Murmur updated; reopen the app manually");
            std::mem::forget(restart.backup);
            return false;
        }
        // Success means LaunchServices accepted the open request, not that the new process
        // completed initialization. The old process is already shut down and its lock is free.
    }
    true
}

/// Starts a fresh instance of the installed bundle and checks the open request's exit status.
fn relaunch(bundle: &Path) -> Result<(), UpdateError> {
    let mut command = std::process::Command::new("/usr/bin/open");
    command
        .arg("-n")
        .arg(bundle)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    run_with_timeout(&mut command, Duration::from_secs(20)).map_err(|error| {
        UpdateError::Install(format!("the new build could not be started: {error}"))
    })
}

/// Runs `command` to completion, killing it after `timeout` (G5: no wait without a bound).
fn run_with_timeout(command: &mut std::process::Command, timeout: Duration) -> Result<(), String> {
    let mut child = command.spawn().map_err(|error| format!("{error}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("it exited with {status}")),
            Ok(None) => {}
            Err(error) => return Err(format!("{error}")),
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err("it did not finish in time".to_owned());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Checks at start and every six hours, but only while `enabled` says so. Never blocks the caller;
/// a failure is logged and retried on the next round.
pub fn schedule(
    on_available: impl Fn(Release) + Send + Sync + 'static,
    enabled: impl Fn() -> bool + Send + Sync + 'static,
) {
    murmur_runtime::task::spawn(async move {
        tokio::time::sleep(START_DELAY).await;
        loop {
            if enabled() {
                match check(ENDPOINT, current_version()).await {
                    Ok(Some(release)) => on_available(release),
                    Ok(None) => {}
                    Err(error) => tracing::info!(%error, "update check failed; retrying later"),
                }
            }
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

#[cfg(test)]
mod tests;
