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
        matches!(self.status, Status::Checking | Status::Installing(..))
    }

    fn release(&self) -> Option<&Release> {
        match &self.status {
            Status::Available(release) | Status::Installing(release, _) => Some(release),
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

/// Downloads, verifies and installs `release`, then starts the new build. Returns the bundle that
/// was replaced. Runs from a blocking thread.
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

/// Downloads the artifact, verifies it, unpacks it and puts it where the running bundle is.
async fn install(release: &Release, progress: &impl Fn(Progress)) -> Result<PathBuf, UpdateError> {
    let bundle = current_bundle().ok_or_else(|| UpdateError::Install(NOT_BUNDLED.to_owned()))?;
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
    let work = work_dir()?;
    let archive = work.join("Murmur.app.tar.gz");
    std::fs::write(&archive, &artifact).map_err(|error| {
        UpdateError::Install(format!("the download could not be saved: {error}"))
    })?;
    drop(artifact);
    let outcome = place(&archive, &work, &bundle);
    let _ = std::fs::remove_dir_all(&work);
    outcome?;
    relaunch(&bundle)?;
    Ok(bundle)
}

/// Unpacks the archive and swaps the bundle in one step, so the cleanup is the caller's.
fn place(archive: &Path, work: &Path, bundle: &Path) -> Result<(), UpdateError> {
    extract(archive, work)?;
    let staged = find_app(work)?;
    swap(&staged, bundle)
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

/// A scratch folder for this run's archive and the unpacked bundle.
fn work_dir() -> Result<PathBuf, UpdateError> {
    let dir = std::env::temp_dir().join(format!("murmur-update-{}", std::process::id()));
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|error| {
            UpdateError::Install(format!("the scratch folder is busy: {error}"))
        })?;
    }
    std::fs::create_dir_all(&dir)
        .map_err(|error| UpdateError::Install(format!("no scratch folder: {error}")))?;
    Ok(dir)
}

/// Unpacks the artifact into `work`: a `.app` bundle tarred by `scripts/bundle-macos.sh
/// --updater-tarball`.
fn extract(archive: &Path, work: &Path) -> Result<(), UpdateError> {
    let mut command = std::process::Command::new("tar");
    command
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(work)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    run_with_timeout(&mut command, STEP_TIMEOUT)
        .map_err(|error| UpdateError::Install(format!("the archive did not unpack: {error}")))
}

/// The `.app` the archive unpacked.
fn find_app(dir: &Path) -> Result<PathBuf, UpdateError> {
    let entries = std::fs::read_dir(dir).map_err(|error| {
        UpdateError::Install(format!("the unpacked folder is unreadable: {error}"))
    })?;
    for entry in entries.flatten() {
        let path = entry.path();
        let is_app = path.extension().and_then(|extension| extension.to_str()) == Some("app");
        if is_app && path.is_dir() {
            return Ok(path);
        }
    }
    Err(UpdateError::Install(
        "the archive holds no .app bundle".to_owned(),
    ))
}

/// Replaces `target` with `staged`. The new bundle is copied next to the old one first, so the
/// rename that swaps them stays on one volume; the running process keeps its mapped executable.
fn swap(staged: &Path, target: &Path) -> Result<(), UpdateError> {
    let parent = target.parent().ok_or_else(|| {
        UpdateError::Install("the running bundle has no folder to sit in".to_owned())
    })?;
    let next = parent.join(format!(".Murmur.update.{}", std::process::id()));
    if next.exists() {
        std::fs::remove_dir_all(&next)
            .map_err(|error| UpdateError::Install(format!("the staged bundle is busy: {error}")))?;
    }
    copy_tree(staged, &next)?;
    if target.exists() {
        std::fs::remove_dir_all(target).map_err(|error| {
            UpdateError::Install(format!("the old bundle could not be removed: {error}"))
        })?;
    }
    match std::fs::rename(&next, target) {
        Ok(()) => Ok(()),
        // A rename across volumes is the one failure worth a second way in: copy the staged
        // bundle to the path instead, so a user whose app folder is another volume still updates.
        Err(error) => {
            copy_tree(&next, target).map_err(|_| {
                UpdateError::Install(format!("the new bundle could not be moved in: {error}"))
            })?;
            let _ = std::fs::remove_dir_all(&next);
            Ok(())
        }
    }
}

/// Copies a folder, keeping its permissions and extended attributes (`ditto` on macOS).
fn copy_tree(from: &Path, to: &Path) -> Result<(), UpdateError> {
    let mut command = std::process::Command::new("ditto");
    command
        .arg(from)
        .arg(to)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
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

/// Starts the bundle that was just installed, as a separate process, then leaves it to the caller
/// to quit this one. `open -n` asks LaunchServices for a fresh instance.
fn relaunch(bundle: &Path) -> Result<(), UpdateError> {
    std::process::Command::new("open")
        .arg("-n")
        .arg(bundle)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_child| ())
        .map_err(|error| {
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
