//! WinImage image lists (`.wil`): a text file naming image files, with a comment.
//!
//! Learned from lists WinImage 11 wrote (black box). The text is CRLF, two sections:
//!
//! ```text
//! [Image]
//! P:\set\SET1.IMA
//! P:\set\SET2.IMA
//!
//! [Comment]
//! first comment line
//! ```
//!
//! A standalone list names images by absolute path and ends every line with CRLF (an empty
//! comment is one empty line). The list WinImage stores inside a WLZ names the archive's
//! members, has one more blank line before `[Comment]` and no CRLF after the last comment
//! line.
//!
//! Opening a list opens one of the images it names (see [`WilDisk`]).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{ContainerInfo, ContainerKind, Disk, password_for};
use crate::error::{Error, Result};
use crate::text::{self, TextEncoding};

/// The biggest file taken for a list.
const MAX_LIST: u64 = 1024 * 1024;

const BOM: &[u8] = b"\xEF\xBB\xBF";

/// The contents of a WinImage image list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WinImageList {
    /// The listed images: paths (standalone lists) or member names (inside a WLZ).
    pub images: Vec<String>,
    /// The comment, lines joined with CRLF.
    pub comment: String,
    /// How the file is stored (see [`WinImageList::from_bytes`], [`WinImageList::to_bytes`]).
    pub encoding: TextEncoding,
}

#[derive(PartialEq)]
enum Section {
    None,
    Image,
    Comment,
    Other,
}

impl WinImageList {
    /// Read a list file's bytes: UTF-8, or the ANSI code page (see [`TextEncoding`]),
    /// remembered in [`WinImageList::encoding`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let (text, encoding) = text::decode(bytes);
        Ok(WinImageList {
            encoding,
            ..Self::parse(&text)?
        })
    }

    /// Read a list. Tolerant: a UTF-8 BOM, LF or CRLF line ends, any case in the section
    /// names, blank lines among the images and unknown sections are accepted. An image
    /// line written as `ImageN=path` (as INI tools write lists) counts as the path.
    /// Everything after `[Comment]` is the comment, bracketed lines included.
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        let mut section = Section::None;
        let mut seen_image = false;
        let mut images = Vec::new();
        let mut comment: Vec<&str> = Vec::new();
        for line in text.split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let t = line.trim();
            // WinImage writes the comment last: everything after `[Comment]` is its text.
            if section != Section::Comment && t.starts_with('[') && t.ends_with(']') && t.len() >= 2
            {
                let name = t[1..t.len() - 1].trim().to_ascii_lowercase();
                section = match name.as_str() {
                    "image" => Section::Image,
                    "comment" => Section::Comment,
                    _ => Section::Other,
                };
                seen_image |= section == Section::Image;
                continue;
            }
            match section {
                Section::Image if !t.is_empty() => images.push(strip_key(t).to_string()),
                Section::Comment => comment.push(line),
                _ => {}
            }
        }
        if !seen_image {
            return Err(Error::Invalid(
                "not a WinImage list (it has no [Image] section)".into(),
            ));
        }
        while comment.last().is_some_and(|l| l.trim().is_empty()) {
            comment.pop();
        }
        Ok(WinImageList {
            images,
            comment: comment.join("\r\n"),
            encoding: TextEncoding::default(),
        })
    }

    /// [`WinImageList::to_text`] stored in [`WinImageList::encoding`] (ANSI for a new list,
    /// UTF-8 without a BOM when the text does not fit the code page).
    pub fn to_bytes(&self, embedded: bool) -> Vec<u8> {
        text::encode(&self.to_text(embedded), self.encoding)
    }

    /// The list as WinImage writes it: standalone (`embedded: false`) or inside a WLZ.
    pub fn to_text(&self, embedded: bool) -> String {
        let comment = normalize_comment(&self.comment);
        let mut s = String::from("[Image]\r\n");
        for image in &self.images {
            s.push_str(image);
            s.push_str("\r\n");
        }
        s.push_str(if embedded { "\r\n\r\n" } else { "\r\n" });
        s.push_str("[Comment]\r\n");
        s.push_str(&comment);
        if !embedded {
            s.push_str("\r\n");
        }
        s
    }
}

/// An image entry without an `ImageN=` key in front.
fn strip_key(entry: &str) -> &str {
    if let Some((key, rest)) = entry.split_once('=')
        && let key = key.trim()
        && key.len() >= 5
        && key[..5].eq_ignore_ascii_case("image")
        && key[5..].bytes().all(|b| b.is_ascii_digit())
        && !rest.trim().is_empty()
    {
        return rest.trim();
    }
    entry
}

/// A comment with CRLF line breaks and no trailing line breaks.
pub(crate) fn normalize_comment(comment: &str) -> String {
    comment
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim_end_matches('\n')
        .replace('\n', "\r\n")
}

/// Whether a file starting with `head` (of `len` bytes in all) is an image list: small, and
/// its text (after a BOM and white space) starts with `[Image]`.
pub fn looks_like_wil(head: &[u8], len: u64) -> bool {
    if len > MAX_LIST {
        return false;
    }
    let head = head.strip_prefix(BOM).unwrap_or(head);
    let start = head
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(head.len());
    head[start..]
        .get(..7)
        .is_some_and(|h| h.eq_ignore_ascii_case(b"[image]"))
}

/// Read and parse a list file.
pub(crate) fn read_list(path: &Path) -> Result<WinImageList> {
    let len = fs::metadata(path)?.len();
    if len > MAX_LIST {
        return Err(Error::Invalid(format!(
            "{} is too big for an image list",
            path.display()
        )));
    }
    WinImageList::from_bytes(&fs::read(path)?)
}

/// The image file that opening the list at `path` with `member` reads, or `None` when
/// `path` is not a list (or names nothing that exists).
pub(crate) fn listed_image(path: &Path, member: Option<&str>) -> Option<PathBuf> {
    if !is_list_file(path).ok()? {
        return None;
    }
    let list = read_list(path).ok()?;
    let index = pick(&list.images, member).ok()?;
    resolve(path, &list.images[index]).ok()
}

/// The file name part of a list entry (after the last `\` or `/`).
pub(crate) fn entry_file_name(entry: &str) -> &str {
    entry.rsplit(['\\', '/']).next().unwrap_or(entry)
}

/// A drive-letter or UNC path, which only means something on Windows.
pub(crate) fn windows_absolute(entry: &str) -> bool {
    let b = entry.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/'))
        || entry.starts_with("\\\\")
}

/// Index of the entry `member` picks: none (the first), a 1-based number, or an entry
/// matching the whole entry or its file name, in any case.
pub(crate) fn pick(images: &[String], member: Option<&str>) -> Result<usize> {
    if images.is_empty() {
        return Err(Error::Invalid("the list names no images".into()));
    }
    let Some(m) = member else {
        return Ok(0);
    };
    if let Ok(n) = m.trim().parse::<usize>()
        && n >= 1
        && n <= images.len()
    {
        return Ok(n - 1);
    }
    images
        .iter()
        .position(|e| e.eq_ignore_ascii_case(m))
        .or_else(|| {
            images
                .iter()
                .position(|e| entry_file_name(e).eq_ignore_ascii_case(entry_file_name(m)))
        })
        .ok_or_else(|| Error::NotFound(format!("archive member {m}")))
}

/// Where the image an entry names is: the entry itself when absolute, else relative to the
/// list's folder; when that does not exist (a set moved to another folder or machine), a
/// file of the same name next to the list.
pub(crate) fn resolve(list: &Path, entry: &str) -> Result<PathBuf> {
    let dir = match list.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let direct = if cfg!(windows) {
        Some(dir.join(entry))
    } else if windows_absolute(entry) {
        None
    } else {
        Some(dir.join(entry.replace('\\', "/")))
    };
    if let Some(p) = direct.filter(|p| p.is_file()) {
        return Ok(p);
    }
    let name = entry_file_name(entry);
    let near = dir.join(name);
    if !name.is_empty() && near.is_file() {
        return Ok(near);
    }
    Err(Error::NotFound(format!(
        "{} (listed in {})",
        entry,
        list.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    )))
}

/// The serde name of a container kind ("raw", "imz", …).
fn kind_id(kind: ContainerKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// A WIL list opened as the image it names. Reads, writes and passwords go to that image.
pub(crate) struct WilDisk {
    inner: Box<dyn Disk>,
    /// The image file the list names.
    target: PathBuf,
    list: WinImageList,
    member: String,
}

impl WilDisk {
    /// `password` (or else the one registered for the list) opens the image the list names
    /// when that image has no password of its own registered.
    pub(crate) fn open(
        path: &Path,
        writable: bool,
        member: Option<&str>,
        password: Option<&str>,
    ) -> Result<Self> {
        let list = read_list(path)?;
        let index = pick(&list.images, member)?;
        let entry = list.images[index].clone();
        let target = resolve(path, &entry)?;
        if is_list_file(&target)? {
            return Err(Error::Invalid(format!(
                "{} names another list ({}); a list can only name images",
                path.display(),
                entry
            )));
        }
        // A password given for the list opens the image it names (unless that image has
        // its own). It is passed to that open only, never registered for the image.
        let carried = password_for(&target)
            .is_none()
            .then(|| password.map(str::to_string).or_else(|| password_for(path)))
            .flatten();
        let inner = super::open_with_password(&target, writable, None, carried.as_deref())?;
        Ok(WilDisk {
            inner,
            target,
            list,
            member: entry,
        })
    }
}

/// Whether the file at `path` is an image list (by content).
pub(crate) fn is_list_file(path: &Path) -> Result<bool> {
    use std::io::Read;
    let mut f = fs::File::open(path)?;
    let len = f.metadata()?.len();
    let mut head = [0u8; 64];
    let mut got = 0;
    while got < head.len() {
        match f.read(&mut head[got..])? {
            0 => break,
            n => got += n,
        }
    }
    Ok(looks_like_wil(&head[..got], len))
}

impl Disk for WilDisk {
    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn sector_size(&self) -> u32 {
        self.inner.sector_size()
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.inner.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        self.inner.write_at(offset, buf)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.inner.sync()
    }

    fn info(&self) -> ContainerInfo {
        let mut info = self.inner.info();
        info.variant = kind_id(info.kind);
        info.kind = ContainerKind::Wil;
        info.members = self.list.images.clone();
        info.member = Some(self.member.clone());
        info.comment = (!self.list.comment.is_empty()).then(|| self.list.comment.clone());
        info
    }

    fn set_password(&mut self, password: Option<&str>) -> Result<()> {
        self.inner.set_password(password)
    }

    fn backing_files(&self) -> Vec<PathBuf> {
        super::with_backing(&self.target, self.inner.as_ref())
    }

    fn is_allocated(&mut self, offset: u64, len: u64) -> io::Result<bool> {
        self.inner.is_allocated(offset, len)
    }
}
