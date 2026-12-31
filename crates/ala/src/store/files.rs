use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use rustix::fs::{CWD, RenameFlags, renameat_with};

/// Names of unfinished files start with it.
pub(crate) const TEMPORARY_PREFIX: &str = ".tmp-";

/// Reads a file, failing instead of truncating when it exceeds the limit.
pub fn read_bounded(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("file is larger than {max_bytes} bytes"),
        ));
    }
    Ok(bytes)
}

/// Space that this user may still take in the file system of the path.
pub fn free_bytes(path: &Path) -> io::Result<u64> {
    let space = rustix::fs::statvfs(path)?;
    Ok(space.f_bavail.saturating_mul(space.f_frsize))
}

/// Replaces a file so that after a power loss it is either old or new, never partial.
///
/// Expects a single writer per directory.
pub fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let temporary = dir.join(format!("{TEMPORARY_PREFIX}{name}"));
    let mut file = File::create(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, dir.join(name))?;
    sync_dir(dir)
}

/// Writes a file that is not there yet, whole or not at all. One that is there stays.
///
/// Expects a single writer per directory.
pub fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let mut temporary = OsString::from(TEMPORARY_PREFIX);
    temporary.push(name);
    let temporary = dir.join(temporary);
    let mut file = File::create(&temporary)?;
    let written = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| {
            Ok(renameat_with(
                CWD,
                &temporary,
                CWD,
                path,
                RenameFlags::NOREPLACE,
            )?)
        });
    if written.is_err() {
        // What has gone wrong before matters more.
        let _ = fs::remove_file(&temporary);
    }
    written?;
    sync_dir(dir)
}

pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_file_is_whole_or_absent_and_never_replaces_another() {
        let dir = std::env::temp_dir().join(format!("ala-files-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("one.json");
        let unfinished = dir.join(".tmp-one.json");
        // Nothing can be written in this place, so the name must not appear either.
        fs::create_dir(&unfinished).unwrap();
        assert!(write_new(&path, b"one").is_err());
        assert!(!path.exists());
        fs::remove_dir(&unfinished).unwrap();

        // A power loss has left a part.
        fs::write(&unfinished, b"a longer part of something").unwrap();
        write_new(&path, b"one").unwrap();
        let again = write_new(&path, b"two").unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"one");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }
}
