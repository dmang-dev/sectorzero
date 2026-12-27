//! Telling whether two paths are one file: by the file's identity on its volume when it
//! exists (so hard links, `\\localhost\C$\…` and other second names are caught), by path
//! otherwise.

use std::collections::HashSet;
use std::io;
use std::path::Path;

use super::path_key;

/// Where a file is stored: its volume and its number on that volume (volume serial number
/// and file ID on Windows, device and inode elsewhere).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct FileId {
    volume: u64,
    index: u128,
}

/// The identity of the existing file or folder at `path`. `Ok(None)` when the file system
/// gives none (a volume and number of zero), so it cannot be told apart that way.
pub(crate) fn file_id(path: &Path) -> io::Result<Option<FileId>> {
    let id = imp::file_id(path)?;
    Ok((id.volume != 0 || id.index != 0).then_some(id))
}

/// Whether the existing files `a` and `b` are one file (by identity, see [`file_id`]; by
/// path when the file system gives no identity).
pub(crate) fn same_file_identity(a: &Path, b: &Path) -> io::Result<bool> {
    match (file_id(a)?, file_id(b)?) {
        (Some(x), Some(y)) => Ok(x == y),
        _ => Ok(path_key(a) == path_key(b)),
    }
}

/// A set of files: a path is in it when it names one of them by path ([`path_key`]) or,
/// when it exists, by identity ([`file_id`]). For telling whether an output would replace a
/// file that is read or written elsewhere.
#[derive(Debug, Default, Clone)]
pub(crate) struct FileSet {
    keys: HashSet<String>,
    ids: HashSet<FileId>,
}

impl FileSet {
    pub(crate) fn insert(&mut self, path: &Path) {
        self.keys.insert(path_key(path));
        if let Ok(Some(id)) = file_id(path) {
            self.ids.insert(id);
        }
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        self.keys.contains(&path_key(path))
            || (!self.ids.is_empty()
                && matches!(file_id(path), Ok(Some(id)) if self.ids.contains(&id)))
    }
}

impl<P: AsRef<Path>> FromIterator<P> for FileSet {
    fn from_iter<I: IntoIterator<Item = P>>(iter: I) -> Self {
        let mut set = FileSet::default();
        for p in iter {
            set.insert(p.as_ref());
        }
        set
    }
}

#[cfg(windows)]
mod imp {
    use std::fs::OpenOptions;
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };

    use super::FileId;

    pub(super) fn file_id(path: &Path) -> io::Result<FileId> {
        // No access rights asked: only the file's information is read, whoever has it open.
        let file = OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let handle = file.as_raw_handle();
        let mut info = FILE_ID_INFO::default();
        // SAFETY: `handle` is open for the call and `info` is a FILE_ID_INFO of the size given.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileIdInfo,
                (&mut info as *mut FILE_ID_INFO).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            )
        };
        if ok != 0 {
            return Ok(FileId {
                volume: info.VolumeSerialNumber,
                index: u128::from_le_bytes(info.FileId.Identifier),
            });
        }
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: as above, with a BY_HANDLE_FILE_INFORMATION.
        if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(FileId {
            volume: u64::from(info.dwVolumeSerialNumber),
            index: (u128::from(info.nFileIndexHigh) << 32) | u128::from(info.nFileIndexLow),
        })
    }
}

#[cfg(unix)]
mod imp {
    use std::io;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    use super::FileId;

    pub(super) fn file_id(path: &Path) -> io::Result<FileId> {
        let m = std::fs::metadata(path)?;
        Ok(FileId {
            volume: m.dev(),
            index: u128::from(m.ino()),
        })
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    use std::io;
    use std::path::Path;

    use super::FileId;

    pub(super) fn file_id(path: &Path) -> io::Result<FileId> {
        std::fs::metadata(path)?;
        Ok(FileId {
            volume: 0,
            index: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hard_links_and_second_names_are_one_file() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.img");
        let b = dir.path().join("b.img");
        let c = dir.path().join("c.img");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&c, b"c").unwrap();
        std::fs::hard_link(&a, &b).unwrap();
        assert!(same_file_identity(&a, &b).unwrap());
        assert!(!same_file_identity(&a, &c).unwrap());
        let set: FileSet = [&a].into_iter().collect();
        assert!(set.contains(&b));
        assert!(!set.contains(&c));
        // Not made yet: by path only.
        assert!(!set.contains(&dir.path().join("new.img")));
    }
}
