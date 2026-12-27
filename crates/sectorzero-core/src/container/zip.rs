//! WinImage IMZ (a ZIP holding one raw image) and WLZ (a ZIP holding a .wil list and
//! several raw images). The selected image is held in memory; on sync the archive is
//! rewritten to a temporary file next to the original and swapped in, copying the other
//! members unchanged and keeping the archive comment (WinImage's image comment) and the
//! image's member name byte for byte.
//!
//! Text: a member name is UTF-8 when its general purpose flag bit 11 says so, else read like
//! list text (ANSI, see `text`); the archive comment is read like list text. A new member
//! name or comment is written in the ANSI code page when it fits, else as UTF-8 (names
//! then with bit 11). A WLZ's names and comment use the encoding of the list inside it.
//!
//! Password-encrypted members (WinImage's own scheme, see `wicrypt`) are read with the
//! password registered for the file (`set_password`). An archive that holds one, or whose
//! image is to be saved encrypted, is written by `write_by_hand`, which copies the other
//! members byte for byte.

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chrono::{Datelike, Local, Timelike};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use super::{
    ContainerInfo, ContainerKind, Disk, open_password_for, password_for, replace_file, wicrypt,
};
use crate::error::{Error, Result};
use crate::text::{self, TextEncoding};

/// General purpose flag bit 11: the name (and comment) is UTF-8.
const UTF8_FLAG: u16 = 0x0800;

/// A member's name as stored, and as text.
fn entry_name<R: Read>(f: &zip::read::ZipFile<'_, R>) -> String {
    text::decode_name(f.name_raw(), f.flags().as_u16() & UTF8_FLAG != 0)
}

/// A name or comment as stored: `(bytes, utf8)`, in `encoding` when given (`None`: the
/// ANSI code page when every character fits, else UTF-8). `utf8` says the bytes are UTF-8
/// and not plain ASCII, that is, a name needs flag bit 11.
pub(crate) fn stored_text(text: &str, encoding: Option<TextEncoding>) -> (Vec<u8>, bool) {
    let ansi = match encoding {
        None | Some(TextEncoding::Ansi) => text::encode_ansi(text),
        Some(_) => None,
    };
    match ansi {
        Some(b) => (b, false),
        None => (text.as_bytes().to_vec(), !text.is_ascii()),
    }
}

pub(crate) struct ZipDisk {
    path: PathBuf,
    data: Vec<u8>,
    /// Index of the open member in the archive (None for an archive not yet written).
    index: Option<usize>,
    member: String,
    /// The image member's name as stored, and whether it carries flag bit 11 (UTF-8).
    member_raw: Vec<u8>,
    member_utf8: bool,
    members: Vec<String>,
    /// The archive comment as text, and as stored (written back unchanged).
    comment: String,
    comment_raw: Vec<u8>,
    dirty: bool,
    wlz: bool,
    /// Save the image encrypted with this password.
    password: Option<String>,
    /// Some member of the source archive is encrypted, so the archive is written by hand.
    has_encrypted: bool,
}

fn is_image_member(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !lower.ends_with('/') && !lower.ends_with(".wil")
}

impl ZipDisk {
    /// `password`, when given, is tried before the one registered for `path`.
    pub(crate) fn open(
        path: &Path,
        _writable: bool,
        member: Option<&str>,
        password: Option<&str>,
    ) -> Result<Self> {
        let mut zip = ZipArchive::new(File::open(path)?)
            .map_err(|e| Error::Invalid(format!("not a readable IMZ/WLZ archive: {e}")))?;
        let mut names = Vec::new();
        for i in 0..zip.len() {
            let f = zip.by_index_raw(i).map_err(zip_err)?;
            names.push((i, entry_name(&f)));
        }
        let images: Vec<&(usize, String)> =
            names.iter().filter(|(_, n)| is_image_member(n)).collect();
        if images.is_empty() {
            return Err(Error::Invalid("the archive contains no disk image".into()));
        }
        let wlz = images.len() > 1
            || names
                .iter()
                .any(|(_, n)| n.to_ascii_lowercase().ends_with(".wil"));
        let (index, name) = match member {
            None => images[0].clone(),
            Some(m) => match m.parse::<usize>() {
                Ok(n) if n >= 1 && n <= images.len() => images[n - 1].clone(),
                _ => images
                    .iter()
                    .find(|(_, n)| n.eq_ignore_ascii_case(m))
                    .map(|x| (*x).clone())
                    .ok_or_else(|| Error::NotFound(format!("archive member {m}")))?,
            },
        };
        let comment_raw = zip.comment().to_vec();
        let comment = text::decode(&comment_raw).0;
        let mut has_encrypted = false;
        for i in 0..zip.len() {
            has_encrypted |= zip.by_index_raw(i).map_err(zip_err)?.encrypted();
        }
        let (encrypted, header, csize, crc, size, member_raw, member_utf8) = {
            let f = zip.by_index_raw(index).map_err(zip_err)?;
            (
                f.encrypted(),
                f.header_start(),
                f.compressed_size(),
                f.crc32(),
                f.size(),
                f.name_raw().to_vec(),
                f.flags().as_u16() & UTF8_FLAG != 0,
            )
        };
        if encrypted {
            let mut file = File::open(path)?;
            let (extra, data_at) = local_header(&mut file, header)?;
            if !wicrypt::has_marker(&extra) {
                return Err(Error::Unsupported(
                    "password-protected archives other than WinImage's own encryption \
                     (ZipCrypto, WinZip AES)"
                        .into(),
                ));
            }
            let password = password
                .map(str::to_string)
                .or_else(|| open_password_for(path))
                .ok_or_else(|| {
                    Error::PasswordNeeded(
                        path.file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| name.clone()),
                    )
                })?;
            let mut stored = vec![0u8; csize as usize];
            file.seek(SeekFrom::Start(data_at))?;
            file.read_exact(&mut stored)?;
            let data = wicrypt::decrypt(&stored, &password, crc, size)?;
            return Ok(ZipDisk {
                path: path.to_path_buf(),
                data,
                index: Some(index),
                member: name,
                member_raw,
                member_utf8,
                members: images.iter().map(|(_, n)| n.clone()).collect(),
                comment,
                comment_raw,
                dirty: false,
                wlz,
                password: Some(password),
                has_encrypted,
            });
        }
        let mut f = zip.by_index(index).map_err(|e| match e {
            zip::result::ZipError::UnsupportedArchive(_)
            | zip::result::ZipError::InvalidPassword => {
                Error::Unsupported("password-protected IMZ/WLZ images".into())
            }
            other => zip_err(other),
        })?;
        if f.encrypted() {
            return Err(Error::Unsupported(
                "password-protected IMZ/WLZ images".into(),
            ));
        }
        let mut data = Vec::with_capacity(f.size() as usize);
        f.read_to_end(&mut data).map_err(|e| {
            Error::Invalid(format!(
                "cannot decompress {name} (encrypted or damaged): {e}"
            ))
        })?;
        Ok(ZipDisk {
            path: path.to_path_buf(),
            data,
            index: Some(index),
            member: name,
            member_raw,
            member_utf8,
            members: images.iter().map(|(_, n)| n.clone()).collect(),
            comment,
            comment_raw,
            dirty: false,
            wlz,
            password: None,
            has_encrypted,
        })
    }

    pub(crate) fn create(path: &Path, size: u64) -> Result<Self> {
        Self::create_named(path, size, None, String::new())
    }

    pub(crate) fn create_named(
        path: &Path,
        size: u64,
        member: Option<String>,
        comment: String,
    ) -> Result<Self> {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "IMAGE".into());
        let member = member.unwrap_or_else(|| format!("{}.IMA", stem.to_uppercase()));
        let (member_raw, member_utf8) = stored_text(&member, None);
        let (comment_raw, _) = stored_text(&comment, None);
        let mut d = ZipDisk {
            path: path.to_path_buf(),
            data: vec![0; size as usize],
            index: None,
            member: member.clone(),
            member_raw,
            member_utf8,
            members: vec![member],
            comment,
            comment_raw,
            dirty: true,
            wlz: false,
            password: password_for(path),
            has_encrypted: false,
        };
        if d.password.is_some() && size > u32::MAX as u64 {
            return Err(Error::Unsupported(
                "encrypted IMZ images of 4 GiB or more".into(),
            ));
        }
        d.sync()?;
        Ok(d)
    }

    fn write_archive(&self) -> io::Result<()> {
        // The zip crate writes a name as UTF-8, with bit 11 when it is not ASCII: a name
        // stored otherwise is kept by writing by hand (which cannot write 4 GiB or more).
        let name_as_stored = self.member_raw == self.member.as_bytes()
            && self.member_utf8 == !self.member.is_ascii();
        if self.password.is_some()
            || self.has_encrypted
            || (!name_as_stored && (self.data.len() as u64) < 0xFFFF_FFFF)
        {
            return self.write_by_hand();
        }
        let tmp = tmp_path(&self.path);
        let result = (|| -> zip::result::ZipResult<()> {
            let mut out = ZipWriter::new(File::create(&tmp)?);
            let opts = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .last_modified_time(zip_now())
                .large_file(self.data.len() as u64 >= 0xFFFF_FFFF);
            match self.index {
                None => {
                    out.start_file(self.member.as_str(), opts)?;
                    out.write_all(&self.data)?;
                }
                Some(selected) => {
                    let mut src = ZipArchive::new(File::open(&self.path)?)?;
                    for i in 0..src.len() {
                        if i == selected {
                            out.start_file(self.member.as_str(), opts)?;
                            out.write_all(&self.data)?;
                        } else {
                            out.raw_copy_file(src.by_index_raw(i)?)?;
                        }
                    }
                }
            }
            if !self.comment_raw.is_empty() {
                out.set_raw_comment(self.comment_raw.clone().into_boxed_slice())?;
            }
            out.finish()?.sync_all()?;
            Ok(())
        })();
        match result {
            Ok(()) => replace_file(&tmp, &self.path),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(io::Error::other(e))
            }
        }
    }
}

impl ZipDisk {
    /// Write the archive without the zip crate: the image member is compressed (and
    /// encrypted when a password is set); every other member is copied byte for byte, with
    /// its central directory record.
    fn write_by_hand(&self) -> io::Result<()> {
        let too_big =
            || io::Error::other("images and archives of 4 GiB or more cannot be stored encrypted");
        let image_size = u32::try_from(self.data.len()).map_err(|_| too_big())?;
        let crc = wicrypt::crc32fast_hash(&self.data);
        let (stored, flags, extra) = match &self.password {
            Some(pw) => (
                wicrypt::encrypt(&self.data, pw)?,
                1u16,
                wicrypt::extra_fields(self.data.len() as u64),
            ),
            None => {
                let mut enc =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                enc.write_all(&self.data)?;
                (enc.finish()?, 0u16, Vec::new())
            }
        };
        let stored_len = u32::try_from(stored.len()).map_err(|_| too_big())?;
        let name = self.member_raw.as_slice();
        let flags = flags | if self.member_utf8 { UTF8_FLAG } else { 0 };
        let (time, date) = dos_now();
        // The fields the local and the central header share, from "version needed" on.
        let mut common = Vec::with_capacity(26);
        for v in [10u16, flags, 8, time, date] {
            common.extend_from_slice(&v.to_le_bytes());
        }
        for v in [crc, stored_len, image_size] {
            common.extend_from_slice(&v.to_le_bytes());
        }
        common.extend_from_slice(&(name.len() as u16).to_le_bytes());
        common.extend_from_slice(&(extra.len() as u16).to_le_bytes());

        let write_member =
            |out: &mut BufWriter<File>, central: &mut Vec<u8>, pos: &mut u64| -> io::Result<()> {
                let offset = u32::try_from(*pos).map_err(|_| too_big())?;
                out.write_all(&0x0403_4b50u32.to_le_bytes())?;
                out.write_all(&common)?;
                out.write_all(name)?;
                out.write_all(&extra)?;
                out.write_all(&stored)?;
                *pos += 30 + name.len() as u64 + extra.len() as u64 + stored.len() as u64;
                central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
                central.extend_from_slice(&10u16.to_le_bytes()); // made by MS-DOS, version 1.0
                central.extend_from_slice(&common);
                central.extend_from_slice(&[0; 6]); // comment length, disk, internal attributes
                central.extend_from_slice(&0x20u32.to_le_bytes()); // archive attribute
                central.extend_from_slice(&offset.to_le_bytes());
                central.extend_from_slice(name);
                central.extend_from_slice(&extra);
                Ok(())
            };

        let tmp = tmp_path(&self.path);
        let result = (|| -> io::Result<()> {
            let mut out = BufWriter::new(File::create(&tmp)?);
            let mut central = Vec::new();
            let mut pos = 0u64;
            let mut count = 0u16;
            match self.index {
                None => {
                    write_member(&mut out, &mut central, &mut pos)?;
                    count = 1;
                }
                Some(selected) => {
                    let mut src = File::open(&self.path)?;
                    let mut zip =
                        ZipArchive::new(File::open(&self.path)?).map_err(io::Error::other)?;
                    let cd_start = zip.central_directory_start();
                    let mut spans = Vec::new();
                    for i in 0..zip.len() {
                        let f = zip.by_index_raw(i).map_err(io::Error::other)?;
                        spans.push((f.header_start(), f.central_header_start()));
                    }
                    let mut starts: Vec<u64> = spans.iter().map(|s| s.0).collect();
                    starts.push(cd_start);
                    starts.sort_unstable();
                    for (i, &(local, cdh)) in spans.iter().enumerate() {
                        count += 1;
                        if i == selected {
                            write_member(&mut out, &mut central, &mut pos)?;
                            continue;
                        }
                        // The local record runs to the next one (data descriptor included).
                        let end = starts
                            .iter()
                            .copied()
                            .find(|&s| s > local)
                            .unwrap_or(cd_start);
                        let offset = u32::try_from(pos).map_err(|_| too_big())?;
                        src.seek(SeekFrom::Start(local))?;
                        pos += io::copy(&mut (&mut src).take(end - local), &mut out)?;
                        let mut head = [0u8; 46];
                        src.seek(SeekFrom::Start(cdh))?;
                        src.read_exact(&mut head)?;
                        if head[42..46] == [0xFF; 4] {
                            return Err(io::Error::other("ZIP64 members cannot be copied"));
                        }
                        let len = [28, 30, 32]
                            .iter()
                            .map(|&o| u16::from_le_bytes([head[o], head[o + 1]]) as usize)
                            .sum();
                        let mut rest = vec![0u8; len];
                        src.read_exact(&mut rest)?;
                        head[42..46].copy_from_slice(&offset.to_le_bytes());
                        central.extend_from_slice(&head);
                        central.extend_from_slice(&rest);
                    }
                }
            }
            let cd_offset = u32::try_from(pos).map_err(|_| too_big())?;
            out.write_all(&central)?;
            let comment = &self.comment_raw[..self.comment_raw.len().min(0xFFFF)];
            out.write_all(&0x0605_4b50u32.to_le_bytes())?;
            out.write_all(&[0; 4])?;
            out.write_all(&count.to_le_bytes())?;
            out.write_all(&count.to_le_bytes())?;
            out.write_all(&(central.len() as u32).to_le_bytes())?;
            out.write_all(&cd_offset.to_le_bytes())?;
            out.write_all(&(comment.len() as u16).to_le_bytes())?;
            out.write_all(comment)?;
            out.into_inner().map_err(|e| e.into_error())?.sync_all()
        })();
        match result {
            Ok(()) => replace_file(&tmp, &self.path),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(e)
            }
        }
    }
}

/// A member's local header: its extra field and where its data starts.
fn local_header(file: &mut File, at: u64) -> Result<(Vec<u8>, u64)> {
    let mut h = [0u8; 30];
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(&mut h)?;
    if h[..4] != [0x50, 0x4B, 0x03, 0x04] {
        return Err(Error::Invalid("IMZ/WLZ archive: bad local header".into()));
    }
    let n = u16::from_le_bytes([h[26], h[27]]) as u64;
    let m = u16::from_le_bytes([h[28], h[29]]) as usize;
    let mut extra = vec![0u8; m];
    file.seek(SeekFrom::Start(at + 30 + n))?;
    file.read_exact(&mut extra)?;
    Ok((extra, at + 30 + n + m as u64))
}

/// The local time as MS-DOS time and date words.
fn dos_now() -> (u16, u16) {
    let n = Local::now();
    let time = ((n.hour() << 11) | (n.minute() << 5) | (n.second() / 2)) as u16;
    let year = (n.year().clamp(1980, 2107) - 1980) as u32;
    let date = (year << 9 | n.month() << 5 | n.day()) as u16;
    (time, date)
}

pub(crate) fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".s0-tmp");
    path.with_file_name(name)
}

fn zip_now() -> zip::DateTime {
    let n = Local::now();
    zip::DateTime::from_date_and_time(
        n.year().clamp(1980, 2107) as u16,
        n.month() as u8,
        n.day() as u8,
        n.hour() as u8,
        n.minute() as u8,
        n.second() as u8,
    )
    .unwrap_or_default()
}

fn zip_err(e: zip::result::ZipError) -> Error {
    Error::Invalid(format!("IMZ/WLZ archive: {e}"))
}

impl Disk for ZipDisk {
    fn size(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let len = self.data.len() as u64;
        let start = offset.min(len) as usize;
        let n = (buf.len() as u64).min(len.saturating_sub(offset)) as usize;
        buf[..n].copy_from_slice(&self.data[start..start + n]);
        buf[n..].fill(0);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        let end = offset as usize + buf.len();
        if end > self.data.len() {
            self.data.resize(end, 0);
        }
        self.data[offset as usize..end].copy_from_slice(buf);
        self.dirty = true;
        Ok(())
    }

    fn sync(&mut self) -> io::Result<()> {
        if self.dirty {
            self.write_archive()?;
            if self.index.is_none() {
                self.index = Some(0);
            }
            self.dirty = false;
        }
        Ok(())
    }

    fn info(&self) -> ContainerInfo {
        ContainerInfo {
            kind: if self.wlz {
                ContainerKind::Wlz
            } else {
                ContainerKind::Imz
            },
            variant: "zip".into(),
            virtual_size: self.data.len() as u64,
            members: self.members.clone(),
            member: Some(self.member.clone()),
            comment: (!self.comment.is_empty()).then(|| self.comment.clone()),
            parent: None,
            encrypted: self.password.is_some(),
            compression: None,
        }
    }

    fn set_password(&mut self, password: Option<&str>) -> Result<()> {
        if password.is_some_and(str::is_empty) {
            return Err(Error::Invalid("the password is empty".into()));
        }
        if password.is_some() && self.data.len() as u64 > u32::MAX as u64 {
            return Err(Error::Unsupported(
                "encrypted IMZ images of 4 GiB or more".into(),
            ));
        }
        self.password = password.map(str::to_string);
        super::set_password(&self.path, password);
        self.dirty = true;
        Ok(())
    }
}

/// Counts the bytes written through it.
struct Counting<W> {
    inner: W,
    count: u64,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.count += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// The `WI` extra field WinImage gives every image member: u32 1, u32 image size.
fn wi_extra(size: u32) -> Vec<u8> {
    let mut e = Vec::with_capacity(12);
    e.extend_from_slice(&wicrypt::WI_TAG.to_le_bytes());
    e.extend_from_slice(&8u16.to_le_bytes());
    e.extend_from_slice(&1u32.to_le_bytes());
    e.extend_from_slice(&size.to_le_bytes());
    e
}

/// One member's local header (CRC and sizes may be patched later) and its central record.
struct MemberHeader<'a> {
    /// The name as stored; `utf8` sets flag bit 11.
    name: &'a [u8],
    utf8: bool,
    flags: u16,
    method: u16,
    time: u16,
    date: u16,
    crc: u32,
    stored: u32,
    size: u32,
    extra: &'a [u8],
}

impl MemberHeader<'_> {
    fn common(&self) -> Vec<u8> {
        let flags = self.flags | if self.utf8 { UTF8_FLAG } else { 0 };
        let mut c = Vec::with_capacity(26);
        for v in [10u16, flags, self.method, self.time, self.date] {
            c.extend_from_slice(&v.to_le_bytes());
        }
        for v in [self.crc, self.stored, self.size] {
            c.extend_from_slice(&v.to_le_bytes());
        }
        c.extend_from_slice(&(self.name.len() as u16).to_le_bytes());
        c.extend_from_slice(&(self.extra.len() as u16).to_le_bytes());
        c
    }

    fn local(&self) -> Vec<u8> {
        let mut h = 0x0403_4b50u32.to_le_bytes().to_vec();
        h.extend_from_slice(&self.common());
        h.extend_from_slice(self.name);
        h.extend_from_slice(self.extra);
        h
    }

    fn central(&self, offset: u32) -> Vec<u8> {
        let mut h = 0x0201_4b50u32.to_le_bytes().to_vec();
        h.extend_from_slice(&10u16.to_le_bytes()); // made by MS-DOS, version 1.0
        h.extend_from_slice(&self.common());
        h.extend_from_slice(&[0; 6]); // comment length, disk, internal attributes
        h.extend_from_slice(&0x20u32.to_le_bytes()); // archive attribute
        h.extend_from_slice(&offset.to_le_bytes());
        h.extend_from_slice(self.name);
        h.extend_from_slice(self.extra);
        h
    }
}

/// The image members of the IMZ/WLZ archive at `path` (from its central directory; nothing
/// is decrypted or unpacked), and whether it is a WLZ list (several images, or a `.wil`).
pub(crate) fn image_members(path: &Path) -> Result<(Vec<String>, bool)> {
    let mut zip = ZipArchive::new(File::open(path)?)
        .map_err(|e| Error::Invalid(format!("not a readable IMZ/WLZ archive: {e}")))?;
    let mut images = Vec::new();
    let mut has_list = false;
    for i in 0..zip.len() {
        let name = entry_name(&zip.by_index_raw(i).map_err(zip_err)?);
        has_list |= name.to_ascii_lowercase().ends_with(".wil");
        if is_image_member(&name) {
            images.push(name);
        }
    }
    if images.is_empty() {
        return Err(Error::Invalid("the archive contains no disk image".into()));
    }
    let wlz = images.len() > 1 || has_list;
    Ok((images, wlz))
}

/// Where the local header of image `member` (1-based number or name, as in
/// [`ZipDisk::open`]) starts in the IMZ/WLZ archive at `path`: WinImage's `PosRead` in
/// batch files. `None` when it cannot be read.
pub(crate) fn member_header_offset(path: &Path, member: &str) -> Option<u64> {
    let mut zip = ZipArchive::new(File::open(path).ok()?).ok()?;
    let mut images = Vec::new();
    for i in 0..zip.len() {
        let f = zip.by_index_raw(i).ok()?;
        let name = entry_name(&f);
        if is_image_member(&name) {
            images.push((name, f.header_start()));
        }
    }
    match member.parse::<usize>() {
        Ok(n) if n >= 1 && n <= images.len() => Some(images[n - 1].1),
        _ => images
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(member))
            .map(|(_, at)| *at),
    }
}

/// The limits of a WLZ archive: a comment (as stored) of up to 65535 bytes, and up to 65534
/// images (the list is one more member).
pub(crate) fn check_wlz_limits(comment_len: usize, images: usize) -> Result<()> {
    if comment_len > 0xFFFF || images + 1 > 0xFFFF {
        return Err(Error::Invalid(
            "the comment or the image list is too long for a WLZ archive".into(),
        ));
    }
    Ok(())
}

/// An image too big for a WLZ list (4 GiB or more).
pub(crate) fn too_big_for_wlz(name: &str) -> Error {
    Error::Unsupported(format!("images of 4 GiB or more in a WLZ list ({name})"))
}

/// Write a WLZ list the way WinImage does: the images (deflated, each with a `WI` extra
/// field; encrypted with `password` when given), then the list `wil_name` (stored, never
/// encrypted), with `comment` (the bytes as stored) as the archive comment. The member
/// names are stored in `encoding`, the encoding of the list `wil` (ANSI names without flag
/// bit 11, UTF-8 names with it). `open_image(i)` gives image `i` and the number of bytes to
/// store. The archive is written next to `path` and swapped in.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_wlz(
    path: &Path,
    names: &[String],
    open_image: &mut dyn FnMut(usize) -> Result<(Box<dyn Disk>, u64)>,
    wil_name: &str,
    wil: &[u8],
    comment: &[u8],
    encoding: TextEncoding,
    password: Option<&str>,
) -> Result<()> {
    let too_big = || Error::Unsupported("WLZ lists of 4 GiB or more".into());
    check_wlz_limits(comment.len(), names.len())?;
    let tmp = tmp_path(path);
    let result = (|| -> Result<()> {
        let mut out = BufWriter::new(File::create(&tmp)?);
        let (time, date) = dos_now();
        let mut central = Vec::new();
        let mut pos = 0u64;
        for (i, name) in names.iter().enumerate() {
            let (mut disk, size) = open_image(i)?;
            let size32 = u32::try_from(size)
                .ok()
                .filter(|&s| s < u32::MAX)
                .ok_or_else(|| too_big_for_wlz(name))?;
            let extra = match password {
                Some(_) => wicrypt::extra_fields(size),
                None => wi_extra(size32),
            };
            let (name_raw, utf8) = stored_text(name, Some(encoding));
            let mut header = MemberHeader {
                name: &name_raw,
                utf8,
                flags: u16::from(password.is_some()),
                method: 8,
                time,
                date,
                crc: 0,
                stored: 0,
                size: size32,
                extra: &extra,
            };
            let offset = u32::try_from(pos).map_err(|_| too_big())?;
            let local = header.local();
            out.write_all(&local)?;
            const CHUNK: u64 = 1024 * 1024;
            let (crc, stored) = match password {
                Some(pw) => {
                    let mut data = vec![0u8; size as usize];
                    for (k, part) in data.chunks_mut(CHUNK as usize).enumerate() {
                        disk.read_at(k as u64 * CHUNK, part)?;
                    }
                    let enc = wicrypt::encrypt(&data, pw)?;
                    out.write_all(&enc)?;
                    (wicrypt::crc32fast_hash(&data), enc.len() as u64)
                }
                None => {
                    let mut crc = crc32fast::Hasher::new();
                    let mut enc = flate2::write::DeflateEncoder::new(
                        Counting {
                            inner: &mut out,
                            count: 0,
                        },
                        flate2::Compression::default(),
                    );
                    let mut buf = vec![0u8; CHUNK as usize];
                    let mut at = 0;
                    while at < size {
                        let n = CHUNK.min(size - at) as usize;
                        disk.read_at(at, &mut buf[..n])?;
                        crc.update(&buf[..n]);
                        enc.write_all(&buf[..n])?;
                        at += n as u64;
                    }
                    let counted = enc.finish()?;
                    (crc.finalize(), counted.count)
                }
            };
            drop(disk);
            header.crc = crc;
            header.stored = u32::try_from(stored).map_err(|_| too_big())?;
            // Fill in the CRC and the stored size now that they are known.
            let end = pos + local.len() as u64 + stored;
            out.seek(SeekFrom::Start(pos))?;
            out.write_all(&header.local())?;
            out.seek(SeekFrom::Start(end))?;
            central.extend_from_slice(&header.central(offset));
            pos = end;
        }
        let (wil_name_raw, utf8) = stored_text(wil_name, Some(encoding));
        let header = MemberHeader {
            name: &wil_name_raw,
            utf8,
            flags: 0,
            method: 0,
            time,
            date,
            crc: wicrypt::crc32fast_hash(wil),
            stored: wil.len() as u32,
            size: wil.len() as u32,
            extra: &[],
        };
        let offset = u32::try_from(pos).map_err(|_| too_big())?;
        let local = header.local();
        out.write_all(&local)?;
        out.write_all(wil)?;
        central.extend_from_slice(&header.central(offset));
        pos += (local.len() + wil.len()) as u64;
        let cd_offset = u32::try_from(pos).map_err(|_| too_big())?;
        let count = (names.len() + 1) as u16;
        out.write_all(&central)?;
        out.write_all(&0x0605_4b50u32.to_le_bytes())?;
        out.write_all(&[0; 4])?;
        out.write_all(&count.to_le_bytes())?;
        out.write_all(&count.to_le_bytes())?;
        out.write_all(&(central.len() as u32).to_le_bytes())?;
        out.write_all(&cd_offset.to_le_bytes())?;
        out.write_all(&(comment.len() as u16).to_le_bytes())?;
        out.write_all(comment)?;
        out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        Ok(())
    })();
    // The temporary file goes whether building it or swapping it in failed.
    match result.and_then(|()| Ok(replace_file(&tmp, path)?)) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}
