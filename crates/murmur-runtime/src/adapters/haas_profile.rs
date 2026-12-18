//! Opt-in local voice profile file for the exact Haas v1.5 engine.
//! No settings enablement, recording, logging or app integration in this module.
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const PROFILE: &str = "haas-ja-v1.5-speaker.f32le";
const DIMENSION: usize = 192;
const PROFILE_BYTES: usize = DIMENSION * 4;
const MIN_SAMPLES: usize = 2 * 16_000;
const MAX_SAMPLES: usize = 20 * 16_000;

pub struct Voiceprint([f32; DIMENSION]);

impl Voiceprint {
    pub fn from_values(values: Vec<f32>) -> io::Result<Self> {
        let values: [f32; DIMENSION] = values.try_into().map_err(|_| invalid())?;
        let norm: f64 = values.iter().map(|value| f64::from(*value).powi(2)).sum();
        if !norm.is_finite() || (norm - 1.0).abs() > 0.02 {
            return Err(invalid());
        }
        Ok(Self(values))
    }

    pub fn values(&self) -> &[f32] {
        &self.0
    }
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid local Haas voice profile or clip",
    )
}

pub struct ProfileStore(PathBuf);

impl ProfileStore {
    pub fn new(app_owned_data: &Path) -> Self {
        Self(app_owned_data.join("haas-speaker"))
    }

    fn private_root(&self) -> io::Result<()> {
        if !self.0.is_absolute() {
            return Err(invalid());
        }
        let meta = fs::symlink_metadata(&self.0)?;
        // SAFETY: geteuid is a pure process identity query.
        if !meta.is_dir()
            || meta.mode() & 0o777 != 0o700
            || meta.uid() != unsafe { libc::geteuid() }
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    fn profile_file(&self) -> io::Result<File> {
        self.private_root()?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.0.join(PROFILE))?;
        let meta = file.metadata()?;
        // SAFETY: geteuid is a pure process identity query.
        if !meta.is_file()
            || meta.mode() & 0o777 != 0o600
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.nlink() != 1
            || meta.len() != PROFILE_BYTES as u64
        {
            return Err(invalid());
        }
        Ok(file)
    }

    pub fn has_entry(&self) -> bool {
        self.private_root().is_ok() && fs::symlink_metadata(self.0.join(PROFILE)).is_ok()
    }

    pub fn load(&self) -> io::Result<Voiceprint> {
        let mut bytes = [0; PROFILE_BYTES];
        let mut file = self.profile_file()?;
        file.read_exact(&mut bytes)?;
        let mut extra = [0; 1];
        if file.read(&mut extra)? != 0 {
            return Err(invalid());
        }
        Voiceprint::from_values(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(f32::from_le_bytes)
                .collect(),
        )
    }

    /// Publish a validated profile once; replacement requires explicit deletion first.
    /// The caller must ensure the app-owned data directory and its ancestors are stable.
    pub fn save_new(&self, voice: &Voiceprint) -> io::Result<()> {
        match fs::DirBuilder::new().mode(0o700).create(&self.0) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        self.private_root()?;
        let stage = self
            .0
            .join(format!(".haas-profile-{}", uuid::Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&stage)?;
        let operation = (|| {
            for value in voice.values() {
                file.write_all(&value.to_le_bytes())?;
            }
            file.sync_all()?;
            let from = CString::new(stage.as_os_str().as_bytes()).map_err(io::Error::other)?;
            let to = CString::new(self.0.join(PROFILE).as_os_str().as_bytes())
                .map_err(io::Error::other)?;
            // SAFETY: both names are live C strings in the same process-owned directory.
            if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        })();
        if operation.is_err() {
            let _ = fs::remove_file(&stage);
        }
        operation
    }

    /// Remove only the profile entry; never follow it or touch the source audio.
    pub fn forget(&self) -> io::Result<()> {
        match self.private_root() {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        }
        match fs::remove_file(self.0.join(PROFILE)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        // Best-effort crash residue from our exact temp naming convention is
        // within a private root. Do not recursively remove unrelated entries.
        for entry in fs::read_dir(&self.0)? {
            let entry = entry?;
            if entry.file_name().to_str().is_some_and(|name| {
                name.strip_prefix(".haas-profile-")
                    .and_then(|id| uuid::Uuid::parse_str(id).ok())
                    .is_some()
            }) {
                match fs::remove_file(entry.path()) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }
}

/// Reads a user-selected, 2–20 second 16 kHz mono PCM16 WAV without copying or changing it.
/// Read-only, bounded, and does not follow symlinks or open devices/pipes for audio.
pub fn read_enrollment_clip(path: &Path) -> io::Result<Vec<f32>> {
    if !path.is_absolute() {
        return Err(invalid());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > 1024 * 1024 {
        return Err(invalid());
    }
    let mut wav = hound::WavReader::new(file.take(1024 * 1024)).map_err(|_| invalid())?;
    let spec = wav.spec();
    let samples = wav.duration() as usize;
    if spec.channels != 1
        || spec.sample_rate != 16_000
        || spec.bits_per_sample != 16
        || spec.sample_format != hound::SampleFormat::Int
        || !(MIN_SAMPLES..=MAX_SAMPLES).contains(&samples)
    {
        return Err(invalid());
    }
    let pcm = wav
        .samples::<i16>()
        .take(MAX_SAMPLES)
        .map(|result| {
            result
                .map(|sample| f32::from(sample) / 32768.0)
                .map_err(|_| invalid())
        })
        .collect::<io::Result<Vec<_>>>()?;
    if pcm.len() != samples || pcm.iter().all(|&sample| sample == 0.0) {
        return Err(invalid());
    }
    Ok(pcm)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("murmur-haas-profile-{}", uuid::Uuid::new_v4()));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn profile_rejects_unbounded_values_and_never_overwrites_or_follows_links() {
        let scratch = Scratch::new();
        let profile = ProfileStore::new(&scratch.0);
        assert!(Voiceprint::from_values(vec![0.0; 192]).is_err());
        let mut values = vec![0.0; 192];
        values[0] = f32::NAN;
        assert!(Voiceprint::from_values(values.clone()).is_err());
        values[0] = 1.0;
        let voice = Voiceprint::from_values(values).unwrap();
        profile.save_new(&voice).unwrap();
        assert_eq!(profile.load().unwrap().values(), voice.values());
        assert_eq!(
            profile.save_new(&voice).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read_dir(&profile.0).unwrap().count(), 1);
        profile.forget().unwrap();
        let original = scratch.0.join("source.wav");
        fs::write(&original, b"synthetic file not modified").unwrap();
        std::os::unix::fs::symlink(&original, profile.0.join(PROFILE)).unwrap();
        assert!(profile.load().is_err());
        profile.forget().unwrap();
        profile.forget().unwrap();
        assert_eq!(fs::read(original).unwrap(), b"synthetic file not modified");
    }

    #[test]
    fn clip_validation_reads_only_the_bounded_synthetic_wav() {
        let scratch = Scratch::new();
        let clip = scratch.0.join("synthetic.wav");
        let mut writer = hound::WavWriter::create(
            &clip,
            hound::WavSpec {
                channels: 1,
                sample_rate: 16_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for i in 0..MIN_SAMPLES {
            writer
                .write_sample(if i % 2 == 0 { 200i16 } else { -200i16 })
                .unwrap();
        }
        writer.finalize().unwrap();
        let before = fs::read(&clip).unwrap();
        assert_eq!(read_enrollment_clip(&clip).unwrap().len(), MIN_SAMPLES);
        assert_eq!(fs::read(&clip).unwrap(), before);
        let link = scratch.0.join("link.wav");
        std::os::unix::fs::symlink(&clip, &link).unwrap();
        assert!(read_enrollment_clip(&link).is_err());
        fs::write(&clip, b"invalid wave").unwrap();
        assert!(read_enrollment_clip(&clip).is_err());
    }
}
