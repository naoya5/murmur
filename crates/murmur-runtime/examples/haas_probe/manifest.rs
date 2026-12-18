//! Preflight the developer fixture before passing its path to Core ML.
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path};

use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
struct Manifest {
    files: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    path: String,
    bytes: u64,
    sha256: String,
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
    let manifest: Manifest =
        serde_json::from_str(include_str!("../../../../tools/haas-coreml/manifest.json"))
            .map_err(io::Error::other)?;
    for asset in &manifest.files {
        verify_one(root, asset)?;
    }
    Ok(())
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
}
