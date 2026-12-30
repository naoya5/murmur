//! Only explicit native picker answers reach these functions; never log paths or dictionary text.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Read, Write};
use std::path::Path;

use murmur_core::dictionary_pack::{self as pack, Error, MAX_BYTES, Term};
use murmur_core::settings::DictionaryEntry;

pub fn read(path: &Path) -> Result<Vec<Term>, Error> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|_| Error::File)?;
    let meta = file.metadata().map_err(|_| Error::File)?;
    if !meta.is_file() {
        return Err(Error::File);
    }
    if meta.len() > MAX_BYTES as u64 {
        return Err(Error::Limit);
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::File)?;
    pack::decode(&bytes)
}

pub fn export(path: &Path, entries: &[DictionaryEntry]) -> Result<(), Error> {
    let bytes = pack::encode(entries)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(path).map_err(|e| {
        if e.kind() == ErrorKind::AlreadyExists {
            Error::NameTaken
        } else {
            Error::File
        }
    })?;
    if f.write_all(&bytes).and_then(|()| f.sync_all()).is_err() {
        let _ = f.set_len(0);
        return Err(Error::File);
    }
    Ok(())
}
