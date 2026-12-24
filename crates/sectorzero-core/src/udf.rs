//! UDF (Universal Disk Format), read-only, written from ECMA-167 and OSTA's UDF specification
//! (revisions 1.02 to 2.60): the volume recognition sequence, anchor and volume descriptors,
//! partition maps (physical, sparable, virtual for CD-R and metadata for UDF 2.50 and later),
//! file entries and extended file entries, and the file identifiers of folders. DVD and
//! Blu-ray discs, Windows install ISOs (whose ISO 9660 side shows only a readme) and disks
//! Windows or mkudffs formatted with UDF open through it.
//!
//! Every descriptor's tag checksum and CRC are checked, so damage gives an error instead of
//! wrong data. On a bridge disc (UDF and ISO 9660 together) UDF is read, as Windows and Linux do.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, UNIX_EPOCH};

use chrono::{Local, TimeZone};
use serde::Serialize;

use crate::error::{Error, Result, display};
use crate::util::{le16, le32, le64};
use crate::volume::{Attributes, Entry, Stats, host_safe_name, join, split_parent};
use crate::window::Window;

// Descriptor tag identifiers (ECMA-167 3/7.2.1 and 4/7.2.1).
const TAG_PVD: u16 = 1;
const TAG_AVDP: u16 = 2;
const TAG_VDP: u16 = 3;
const TAG_PD: u16 = 5;
const TAG_LVD: u16 = 6;
const TAG_TD: u16 = 8;
const TAG_LVID: u16 = 9;
const TAG_FSD: u16 = 256;
const TAG_FID: u16 = 257;
const TAG_AED: u16 = 258;
const TAG_IE: u16 = 259;
const TAG_FE: u16 = 261;
const TAG_EFE: u16 = 266;

// File types in the ICB tag (ECMA-167 4/14.6.6, UDF 2.3.5.2).
const FT_DIR: u8 = 4;
const FT_FILE: u8 = 5;
const FT_SYMLINK: u8 = 12;
const FT_VAT: u8 = 248;
const FT_METADATA: u8 = 250;
const FT_METADATA_MIRROR: u8 = 251;

// File characteristics of a file identifier descriptor.
const FID_HIDDEN: u8 = 1;
const FID_DELETED: u8 = 4;
const FID_PARENT: u8 = 8;

// ICB flags.
const ICB_AD_MASK: u16 = 7;
const ICB_ARCHIVE: u16 = 0x20;
const ICB_SYSTEM: u16 = 0x400;

/// Write permission for owner, group and others.
const PERM_WRITE: u32 = 0x0842;

/// Blocks kept in the metadata cache before it is emptied.
const CACHE_BLOCKS: usize = 4096;
/// Allocation extent descriptors followed for one file before it is called damaged.
const MAX_AED: usize = 65536;
/// Largest folder read into memory.
const MAX_DIR: u64 = 256 << 20;

#[track_caller]
fn damaged() -> Error {
    if std::env::var_os("SZ_UDF_DEBUG").is_some() {
        eprintln!("udf: damaged at {}", std::panic::Location::caller());
    }
    Error::Invalid("damaged UDF volume".into())
}

/// What the `info` command shows about a UDF volume.
#[derive(Debug, Clone, Serialize)]
pub struct UdfInfo {
    /// UDF revision, e.g. `2.01`.
    pub revision: String,
    pub block_size: u32,
    /// Blocks in the partition that holds the files.
    pub partition_blocks: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_blocks: Option<u64>,
    /// `physical`, `sparable`, `virtual` (CD-R, with a VAT) or `metadata` (UDF 2.50 and later).
    pub partition_kind: String,
    /// `read-only`, `write-once`, `rewritable` or `overwritable`.
    pub access: String,
    pub volume_set: String,
    pub file_set: String,
    /// When the volume was recorded, from the primary volume descriptor.
    pub recorded: String,
    /// The program that recorded the volume (the implementation identifier).
    pub recorded_by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folders: Option<u32>,
    /// Whether the volume was closed cleanly (its integrity descriptor says "close").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed: Option<bool>,
    /// Whether the disc also has an ISO 9660 file system (a bridge disc).
    pub iso9660: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ad {
    Recorded,
    /// Allocated but not recorded, or not allocated: reads as zeros.
    Zero,
}

/// One extent of a file: `len` bytes at logical block `lbn` of partition map `part`.
#[derive(Debug, Clone, Copy)]
struct Ext {
    len: u64,
    kind: Ad,
    part: u16,
    lbn: u32,
}

enum MapKind {
    Physical,
    Sparable { packet: u32, table: Vec<(u32, u32)> },
    Virtual { under: usize, vat: Vec<u32> },
    Metadata { under: usize, file: Vec<Ext> },
}

struct Map {
    number: u16,
    /// First block of the partition (from its partition descriptor).
    start: u64,
    len: u64,
    kind: MapKind,
}

/// A file entry or extended file entry.
struct Node {
    kind: u8,
    flags: u16,
    size: u64,
    perms: u32,
    modified: Option<Duration>,
    accessed: Option<Duration>,
    created: Option<Duration>,
    /// The file's data when it is kept in the entry itself.
    embedded: Option<Vec<u8>>,
    exts: Vec<Ext>,
}

#[derive(Clone)]
struct Child {
    name: String,
    part: u16,
    lbn: u32,
    hidden: bool,
}

pub(crate) struct UdfFs {
    w: RefCell<Window>,
    bs: u64,
    /// Blocks in the window.
    blocks: u64,
    maps: Vec<Map>,
    root: (u16, u32),
    label: String,
    info: UdfInfo,
    cache: RefCell<HashMap<u64, Rc<Vec<u8>>>>,
    nodes: RefCell<HashMap<(u16, u32), Rc<Node>>>,
}

/// CRC-ITU-T (polynomial 0x1021, initial value 0) used by descriptor tags.
fn crc_itu(data: &[u8]) -> u16 {
    crate::hfs::crc16_xmodem(data)
}

/// A descriptor tag's identifier if the checksum, version and CRC hold.
fn tag_ok(b: &[u8]) -> Option<u16> {
    if b.len() < 16 {
        return None;
    }
    let sum = b[..16]
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != 4)
        .fold(0u8, |a, (_, &x)| a.wrapping_add(x));
    if sum != b[4] || !matches!(le16(b, 2), 2 | 3) {
        return None;
    }
    let crc_len = le16(b, 10) as usize;
    if 16 + crc_len > b.len() || crc_itu(&b[16..16 + crc_len]) != le16(b, 8) {
        return None;
    }
    Some(le16(b, 0))
}

/// The tag's recorded location (the block it says it is in).
fn tag_location(b: &[u8]) -> u32 {
    le32(b, 12)
}

/// OSTA compressed Unicode (CS0): a compression ID (8: one byte per character, 16: UTF-16
/// big-endian; 254 and 255 are the same for UDF 2.50 and later), then the characters.
fn cs0(b: &[u8]) -> String {
    let Some((&id, rest)) = b.split_first() else {
        return String::new();
    };
    match id {
        8 | 254 => rest.iter().map(|&c| char::from(c)).collect(),
        16 | 255 => {
            let units: Vec<u16> = rest
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect();
            String::from_utf16_lossy(&units)
        }
        _ => String::new(),
    }
}

/// A fixed-length dstring: CS0 characters with the used length in the last byte.
fn dstring(b: &[u8]) -> String {
    let Some((&n, body)) = b.split_last() else {
        return String::new();
    };
    let n = usize::from(n).min(body.len());
    cs0(&body[..n]).trim_end_matches('\0').to_string()
}

/// The identifier of a regid (entity identifier), e.g. `*OSTA UDF Compliant`.
fn regid(b: &[u8]) -> String {
    let id = &b[1..24];
    let end = id.iter().position(|&c| c == 0).unwrap_or(id.len());
    String::from_utf8_lossy(&id[..end]).trim().to_string()
}

/// A 12-byte timestamp as time since 1970 (UTC), using its time zone when it has one.
fn timestamp(b: &[u8]) -> Option<Duration> {
    let tz = le16(b, 0);
    let year = le16(b, 2) as i16;
    let (mon, day, h, m, s) = (b[4], b[5], b[6], b[7], b[8]);
    if year == 0 && mon == 0 && day == 0 {
        return None;
    }
    let utc = chrono::NaiveDate::from_ymd_opt(i32::from(year), u32::from(mon), u32::from(day))?
        .and_hms_opt(u32::from(h), u32::from(m), u32::from(s.min(59)))?
        .and_utc()
        .timestamp();
    // Type 1 (local time) carries an offset from UTC in minutes; -2047 means none is known.
    let mut offset = i64::from(((tz & 0x0FFF) << 4) as i16 >> 4);
    if tz >> 12 != 1 || offset == -2047 {
        offset = 0;
    }
    let secs = utc - offset * 60;
    let nanos = u64::from(b[9]) * 10_000_000 + u64::from(b[10]) * 100_000 + u64::from(b[11]) * 1000;
    (secs >= 0).then(|| Duration::new(secs as u64, nanos.min(999_999_999) as u32))
}

fn format_time(t: Option<Duration>, with_time: bool) -> String {
    let Some(t) = t else {
        return String::new();
    };
    match Local.timestamp_opt(t.as_secs() as i64, 0).single() {
        Some(t) if with_time => t.format("%Y-%m-%d %H:%M:%S").to_string(),
        Some(t) => t.format("%Y-%m-%d").to_string(),
        None => String::new(),
    }
}

/// Whether the volume recognition sequence (from byte 32768) names a UDF volume: a `BEA01`
/// extended area holding `NSR02` or `NSR03`. Descriptors are 2048 bytes apart, or a block
/// apart for larger blocks, so empty 2048-byte slots are passed over.
pub(crate) fn present(w: &mut Window) -> bool {
    let len = w.len();
    recognized(len, |at, b| w.read_at(at, b).is_ok())
}

/// [`present`] for a volume of `len` bytes read through `read` (offsets from its start).
pub(crate) fn recognized(len: u64, mut read: impl FnMut(u64, &mut [u8]) -> bool) -> bool {
    let mut b = [0u8; 7];
    let mut in_bea = false;
    for i in 0..64u64 {
        let at = 32768 + i * 2048;
        if at + 2048 > len || !read(at, &mut b) {
            return false;
        }
        match &b[1..6] {
            b"BEA01" => in_bea = true,
            b"NSR02" | b"NSR03" if in_bea => return true,
            b"TEA01" => in_bea = false,
            b"CD001" | b"CDW02" | b"BOOT2" => {}
            // The sequence starts at byte 32768 itself; empty slots only come between
            // descriptors of a volume with blocks larger than 2048 bytes.
            _ if b == [0; 7] && i > 0 => {}
            _ => return false,
        }
    }
    false
}

impl UdfFs {
    pub(crate) fn open(w: Window, iso9660: bool) -> Result<UdfFs> {
        let len = w.len();
        let mut fs = UdfFs {
            w: RefCell::new(w),
            bs: 2048,
            blocks: 0,
            maps: Vec::new(),
            root: (0, 0),
            label: String::new(),
            info: UdfInfo {
                revision: String::new(),
                block_size: 0,
                partition_blocks: 0,
                free_blocks: None,
                partition_kind: String::new(),
                access: String::new(),
                volume_set: String::new(),
                file_set: String::new(),
                recorded: String::new(),
                recorded_by: String::new(),
                files: None,
                folders: None,
                closed: None,
                iso9660,
            },
            cache: RefCell::new(HashMap::new()),
            nodes: RefCell::new(HashMap::new()),
        };
        let avdp = fs.find_anchor(len)?;
        let (pvd, lvd, pds) = match fs.read_vds(le32(&avdp, 20), le32(&avdp, 16)) {
            Ok(v) => v,
            // The reserve copy of the volume descriptor sequence.
            Err(_) => fs.read_vds(le32(&avdp, 28), le32(&avdp, 24))?,
        };
        if u64::from(le32(&lvd, 212)) != fs.bs {
            return Err(Error::Unsupported(format!(
                "UDF volumes whose logical blocks ({} bytes) differ from their sectors ({} bytes)",
                le32(&lvd, 212),
                fs.bs
            )));
        }
        let domain = &lvd[216..248];
        let mut revision = if regid(domain).contains("OSTA UDF") {
            le16(domain, 24)
        } else {
            0
        };
        fs.label = dstring(&lvd[84..212]);
        fs.info.volume_set = dstring(&pvd[72..200]);
        fs.info.recorded = format_time(timestamp(&pvd[376..388]), true);
        fs.info.recorded_by = regid(&lvd[272..304]);
        fs.info.block_size = fs.bs as u32;
        fs.read_maps(&lvd, &pds)?;
        let (main, access) = fs.main_partition(&pds);
        fs.info.partition_blocks = fs.maps.get(main).map_or(0, |m| m.len);
        fs.info.access = access;
        fs.info.partition_kind = match fs
            .maps
            .iter()
            .map(|m| &m.kind)
            .find(|k| !matches!(k, MapKind::Physical))
        {
            Some(MapKind::Sparable { .. }) => "sparable",
            Some(MapKind::Virtual { .. }) => "virtual",
            Some(MapKind::Metadata { .. }) => "metadata",
            _ => "physical",
        }
        .into();
        // The domain identifier names the revision; failing that, the revision needed to read
        // the volume (not the newest one its writer knows, which the integrity sequence also has).
        if let Some(rev) = fs.read_integrity(le32(&lvd, 436), le32(&lvd, 432))
            && revision == 0
        {
            revision = rev;
        }
        fs.info.revision = if revision == 0 {
            String::from("?")
        } else {
            format!("{:x}.{:02x}", revision >> 8, revision & 0xFF)
        };

        // The file set descriptor (from the logical volume's contents use) holds the root.
        let fsd_len = le32(&lvd, 248) & 0x3FFF_FFFF;
        let (fsd_part, fsd_lbn) = (le16(&lvd, 256), le32(&lvd, 252));
        if fsd_len == 0 {
            return Err(damaged());
        }
        let fsd = fs.block(fsd_part, fsd_lbn)?;
        if tag_ok(&fsd) != Some(TAG_FSD) {
            return Err(damaged());
        }
        fs.info.file_set = dstring(&fsd[304..336]);
        if fs.label.is_empty() {
            fs.label = dstring(&fsd[112..240]);
        }
        fs.root = (le16(&fsd, 408), le32(&fsd, 404));
        let root = fs.node(fs.root.0, fs.root.1)?;
        if root.kind != FT_DIR {
            return Err(damaged());
        }
        Ok(fs)
    }

    /// The anchor volume descriptor pointer: at block 256, the last block or 256 before it
    /// (or block 512 on unclosed CD-R discs), for whichever block size makes one valid.
    fn find_anchor(&mut self, len: u64) -> Result<Vec<u8>> {
        for bs in [2048u64, 512, 1024, 4096] {
            let n = len / bs;
            if n < 257 {
                continue;
            }
            for at in [256, n - 1, n - 257, 512] {
                if at >= n {
                    continue;
                }
                let mut b = vec![0u8; bs as usize];
                if self.w.get_mut().read_at(at * bs, &mut b).is_err() {
                    continue;
                }
                if tag_ok(&b) == Some(TAG_AVDP) && u64::from(tag_location(&b)) == at {
                    self.bs = bs;
                    self.blocks = n;
                    return Ok(b);
                }
            }
        }
        Err(damaged())
    }

    /// Read `len` bytes at an absolute block.
    fn read_abs(&self, block: u64, len: usize) -> Result<Vec<u8>> {
        if block >= self.blocks {
            return Err(damaged());
        }
        let mut b = vec![0u8; len];
        self.w.borrow_mut().read_at(block * self.bs, &mut b)?;
        Ok(b)
    }

    /// The primary and logical volume descriptors and the partition descriptors of a volume
    /// descriptor sequence (the newest of each, by sequence number).
    #[allow(clippy::type_complexity)]
    fn read_vds(&self, mut loc: u32, mut len: u32) -> Result<(Vec<u8>, Vec<u8>, Vec<Vec<u8>>)> {
        let (mut pvd, mut lvd): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
        let mut pds: Vec<Vec<u8>> = Vec::new();
        let mut steps = 0;
        let newer = |old: &Option<Vec<u8>>, b: &[u8]| {
            old.as_ref().is_none_or(|o| le32(b, 16) >= le32(o, 16))
        };
        'seq: while len >= self.bs as u32 {
            for i in 0..u64::from(len) / self.bs {
                steps += 1;
                if steps > 4096 {
                    break 'seq;
                }
                let b = self.read_abs(u64::from(loc) + i, self.bs as usize)?;
                match tag_ok(&b) {
                    Some(TAG_PVD) if newer(&pvd, &b) => pvd = Some(b),
                    Some(TAG_LVD) if newer(&lvd, &b) => lvd = Some(b),
                    Some(TAG_PD) => {
                        let number = le16(&b, 22);
                        match pds.iter_mut().find(|p| le16(p, 22) == number) {
                            Some(p) if le32(&b, 16) >= le32(p, 16) => *p = b,
                            Some(_) => {}
                            None => pds.push(b),
                        }
                    }
                    Some(TAG_VDP) => {
                        len = le32(&b, 20);
                        loc = le32(&b, 24);
                        continue 'seq;
                    }
                    Some(TAG_TD) | None => break 'seq,
                    Some(_) => {}
                }
            }
            break;
        }
        match (pvd, lvd) {
            (Some(p), Some(l)) if !pds.is_empty() => Ok((p, l, pds)),
            _ => Err(damaged()),
        }
    }

    /// The partition maps of the logical volume.
    fn read_maps(&mut self, lvd: &[u8], pds: &[Vec<u8>]) -> Result<()> {
        let count = le32(lvd, 268) as usize;
        let table_len = le32(lvd, 264) as usize;
        if 440 + table_len > lvd.len() || count > 64 {
            return Err(damaged());
        }
        let table = &lvd[440..440 + table_len];
        let pd_of = |number: u16| -> Result<(u64, u64)> {
            pds.iter()
                .find(|p| le16(p, 22) == number)
                .map(|p| (u64::from(le32(p, 188)), u64::from(le32(p, 192))))
                .ok_or_else(damaged)
        };
        let mut at = 0;
        let mut pending = Vec::new();
        for _ in 0..count {
            if at + 2 > table.len() {
                return Err(damaged());
            }
            let (ty, len) = (table[at], usize::from(table[at + 1]));
            if len < 6 || at + len > table.len() {
                return Err(damaged());
            }
            let m = &table[at..at + len];
            match ty {
                1 => {
                    let number = le16(m, 4);
                    let (start, plen) = pd_of(number)?;
                    self.maps.push(Map {
                        number,
                        start,
                        len: plen,
                        kind: MapKind::Physical,
                    });
                }
                2 if len >= 64 => {
                    let ident = regid(&m[4..36]);
                    let number = le16(m, 38);
                    let (start, plen) = pd_of(number)?;
                    let index = self.maps.len();
                    if ident.contains("Sparable") {
                        let packet = u32::from(le16(m, 40)).max(1);
                        let tables = usize::from(m[42]).min(4);
                        let size = le32(m, 44) as usize;
                        let mut table = None;
                        for t in 0..tables {
                            let loc = le32(m, 48 + t * 4);
                            if let Some(entries) = self.sparing_table(loc, size) {
                                table = Some(entries);
                                break;
                            }
                        }
                        let table = table.ok_or_else(damaged)?;
                        self.maps.push(Map {
                            number,
                            start,
                            len: plen,
                            kind: MapKind::Sparable { packet, table },
                        });
                    } else if ident.contains("Virtual") {
                        self.maps.push(Map {
                            number,
                            start,
                            len: plen,
                            kind: MapKind::Virtual {
                                under: usize::MAX,
                                vat: Vec::new(),
                            },
                        });
                        pending.push((index, 0u32, 0u32));
                    } else if ident.contains("Metadata") {
                        self.maps.push(Map {
                            number,
                            start,
                            len: plen,
                            kind: MapKind::Metadata {
                                under: usize::MAX,
                                file: Vec::new(),
                            },
                        });
                        pending.push((index, le32(m, 40), le32(m, 44)));
                    } else {
                        return Err(Error::Unsupported(format!(
                            "UDF partitions of type {ident:?}"
                        )));
                    }
                }
                _ => return Err(damaged()),
            }
            at += len;
        }
        // Virtual and metadata partitions sit on top of the physical (or sparable) one with
        // the same partition number.
        for (index, main, mirror) in pending {
            let number = self.maps[index].number;
            let under = self
                .maps
                .iter()
                .position(|m| {
                    m.number == number
                        && matches!(m.kind, MapKind::Physical | MapKind::Sparable { .. })
                })
                .unwrap_or(index);
            if under == index {
                // A sparable or physical map is missing: read the partition directly.
                self.maps.push(Map {
                    number,
                    start: self.maps[index].start,
                    len: self.maps[index].len,
                    kind: MapKind::Physical,
                });
            }
            let under = if under == index {
                self.maps.len() - 1
            } else {
                under
            };
            match self.maps[index].kind {
                MapKind::Virtual { .. } => {
                    let vat = self.find_vat(under)?;
                    self.maps[index].kind = MapKind::Virtual { under, vat };
                }
                MapKind::Metadata { .. } => {
                    let file = match self.metadata_file(under, main, FT_METADATA) {
                        Ok(f) => f,
                        Err(_) => self.metadata_file(under, mirror, FT_METADATA_MIRROR)?,
                    };
                    self.maps[index].kind = MapKind::Metadata { under, file };
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// A sparing table: (original packet, replacement block) pairs.
    fn sparing_table(&self, loc: u32, size: usize) -> Option<Vec<(u32, u32)>> {
        let blocks = size.div_ceil(self.bs as usize).max(1);
        let b = self
            .read_abs(u64::from(loc), blocks * self.bs as usize)
            .ok()?;
        if tag_ok(&b) != Some(0) || !regid(&b[16..48]).contains("Sparing") {
            return None;
        }
        let n = usize::from(le16(&b, 48));
        if 56 + n * 8 > b.len() {
            return None;
        }
        Some(
            (0..n)
                .map(|i| (le32(&b, 56 + i * 8), le32(&b, 60 + i * 8)))
                .filter(|&(orig, _)| orig < 0xFFFF_FFF0)
                .collect(),
        )
    }

    /// The block after the last one that is not all zeros (an image of a CD-R can be padded
    /// with unwritten space after its last session).
    fn recorded_end(&self) -> u64 {
        const CHUNK: u64 = 256;
        let mut end = self.blocks;
        while end > 0 {
            let first = end.saturating_sub(CHUNK);
            let Ok(b) = self.read_abs(first, ((end - first) * self.bs) as usize) else {
                return self.blocks;
            };
            if let Some(i) = b.iter().rposition(|&x| x != 0) {
                return first + i as u64 / self.bs + 1;
            }
            end = first;
        }
        self.blocks
    }

    /// The virtual allocation table of a CD-R: its file entry is in the last recorded block.
    fn find_vat(&self, under: usize) -> Result<Vec<u32>> {
        let start = self.maps[under].start;
        let end = self.recorded_end();
        for back in 1..=64u64.min(end) {
            let block = end - back;
            let Ok(b) = self.read_abs(block, self.bs as usize) else {
                continue;
            };
            if !matches!(tag_ok(&b), Some(TAG_FE | TAG_EFE)) || block < start {
                continue;
            }
            let Ok(node) = self.parse_node(&b, under as u16) else {
                continue;
            };
            let mut data = Vec::new();
            match node.kind {
                FT_VAT => {
                    self.copy_node(&node, &mut data)?;
                    let header = usize::from(le16(&data, 0)).min(data.len());
                    return Ok(data[header..]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|c| u32::from_le_bytes(*c))
                        .collect());
                }
                // UDF 1.50: a plain file ending in "*UDF Virtual Alloc Tbl" and the previous VAT.
                0 if node.size >= 36 => {
                    self.copy_node(&node, &mut data)?;
                    let tail = data.len() - 36;
                    if regid(&data[tail..tail + 32]).contains("Alloc") {
                        return Ok(data[..tail]
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|c| u32::from_le_bytes(*c))
                            .collect());
                    }
                }
                _ => {}
            }
        }
        Err(Error::Unsupported(
            "UDF CD-R discs whose virtual allocation table cannot be found".into(),
        ))
    }

    /// The extents of the metadata file (or its mirror) at block `lbn` of map `under`.
    fn metadata_file(&self, under: usize, lbn: u32, kind: u8) -> Result<Vec<Ext>> {
        let b = self.read_abs(self.phys(under as u16, lbn)?, self.bs as usize)?;
        if !matches!(tag_ok(&b), Some(TAG_FE | TAG_EFE)) || tag_location(&b) != lbn {
            return Err(damaged());
        }
        let node = self.parse_node(&b, under as u16)?;
        if node.kind != kind || node.embedded.is_some() {
            return Err(damaged());
        }
        Ok(node.exts)
    }

    /// Which partition map holds the files, and how its partition may be written.
    fn main_partition(&self, pds: &[Vec<u8>]) -> (usize, String) {
        let main = self
            .maps
            .iter()
            .position(|m| !matches!(m.kind, MapKind::Virtual { .. } | MapKind::Metadata { .. }))
            .unwrap_or(0);
        let access = self
            .maps
            .get(main)
            .and_then(|m| pds.iter().find(|p| le16(p, 22) == m.number))
            .map_or(0, |p| le32(p, 184));
        let access = match access {
            1 => "read-only",
            2 => "write-once",
            3 => "rewritable",
            4 => "overwritable",
            _ => "",
        };
        (main, access.into())
    }

    /// Free space, file and folder counts and the minimum UDF revision needed to read the
    /// volume, from the logical volume integrity sequence.
    fn read_integrity(&mut self, mut loc: u32, mut len: u32) -> Option<u16> {
        let mut last = None;
        let mut steps = 0;
        'seq: while len >= self.bs as u32 {
            for i in 0..u64::from(len) / self.bs {
                steps += 1;
                if steps > 1024 {
                    break 'seq;
                }
                let Ok(b) = self.read_abs(u64::from(loc) + i, self.bs as usize) else {
                    break 'seq;
                };
                match tag_ok(&b) {
                    Some(TAG_LVID) => {
                        let (next_len, next_loc) = (le32(&b, 32), le32(&b, 36));
                        last = Some(b);
                        if next_len != 0 {
                            len = next_len;
                            loc = next_loc;
                            continue 'seq;
                        }
                    }
                    _ => break 'seq,
                }
            }
            break;
        }
        let b = last?;
        self.info.closed = Some(le32(&b, 28) == 1);
        let n = le32(&b, 72) as usize;
        let iu_len = le32(&b, 76) as usize;
        if 80 + n * 8 > b.len() || n > 64 {
            return None;
        }
        let free: Vec<u32> = (0..n)
            .map(|i| le32(&b, 80 + i * 4))
            .filter(|&f| f != u32::MAX)
            .collect();
        if !free.is_empty() {
            self.info.free_blocks = Some(free.iter().map(|&f| u64::from(f)).sum());
        }
        let iu = 80 + n * 8;
        if iu_len >= 46 && iu + 46 <= b.len() {
            self.info.files = Some(le32(&b, iu + 32));
            self.info.folders = Some(le32(&b, iu + 36));
            return Some(le16(&b, iu + 40));
        }
        None
    }

    /// The absolute block of logical block `lbn` in partition map `part`.
    fn phys(&self, part: u16, lbn: u32) -> Result<u64> {
        let m = self.maps.get(usize::from(part)).ok_or_else(damaged)?;
        match &m.kind {
            MapKind::Physical => Ok(m.start + u64::from(lbn)),
            MapKind::Sparable { packet, table } => {
                let base = lbn / packet * packet;
                match table.iter().find(|&&(orig, _)| orig == base) {
                    Some(&(_, mapped)) => Ok(u64::from(mapped) + u64::from(lbn - base)),
                    None => Ok(m.start + u64::from(lbn)),
                }
            }
            MapKind::Virtual { under, vat } => match vat.get(lbn as usize) {
                Some(&v) if v != u32::MAX => self.phys(*under as u16, v),
                _ => Err(damaged()),
            },
            MapKind::Metadata { under, file } => {
                let mut off = u64::from(lbn) * self.bs;
                for e in file {
                    if off < e.len {
                        if e.kind != Ad::Recorded {
                            return Err(damaged());
                        }
                        return self.phys(*under as u16, e.lbn + (off / self.bs) as u32);
                    }
                    off -= e.len;
                }
                Err(damaged())
            }
        }
    }

    /// One block of a partition, through the cache.
    fn block(&self, part: u16, lbn: u32) -> Result<Rc<Vec<u8>>> {
        let abs = self.phys(part, lbn)?;
        if let Some(b) = self.cache.borrow().get(&abs) {
            return Ok(b.clone());
        }
        let b = Rc::new(self.read_abs(abs, self.bs as usize)?);
        let mut c = self.cache.borrow_mut();
        if c.len() >= CACHE_BLOCKS {
            c.clear();
        }
        c.insert(abs, b.clone());
        Ok(b)
    }

    /// The file entry at `lbn` of partition map `part` (following indirect entries of
    /// strategy 4096 to the newest one).
    fn node(&self, part: u16, lbn: u32) -> Result<Rc<Node>> {
        if let Some(n) = self.nodes.borrow().get(&(part, lbn)) {
            return Ok(n.clone());
        }
        let (mut p, mut l) = (part, lbn);
        let mut hops = 0;
        let node = loop {
            let b = self.block(p, l)?;
            if !matches!(tag_ok(&b), Some(TAG_FE | TAG_EFE)) || tag_location(&b) != l {
                return Err(damaged());
            }
            if le16(&b, 20) == 4096 && hops < 64 {
                // The next block may be an indirect entry pointing to a newer entry.
                if let Ok(next) = self.block(p, l + 1)
                    && tag_ok(&next) == Some(TAG_IE)
                    && le32(&next, 36) & 0x3FFF_FFFF != 0
                {
                    p = le16(&next, 44);
                    l = le32(&next, 40);
                    hops += 1;
                    continue;
                }
            }
            break self.parse_node(&b, p)?;
        };
        let node = Rc::new(node);
        let mut c = self.nodes.borrow_mut();
        if c.len() >= CACHE_BLOCKS {
            c.clear();
        }
        c.insert((part, lbn), node.clone());
        Ok(node)
    }

    /// A file entry (tag 261) or extended file entry (266) whose ICB is in map `part`.
    fn parse_node(&self, b: &[u8], part: u16) -> Result<Node> {
        let ext = le16(b, 0) == TAG_EFE;
        let base = if ext { 216 } else { 176 };
        let (l_ea, l_ad) = if ext {
            (le32(b, 208) as usize, le32(b, 212) as usize)
        } else {
            (le32(b, 168) as usize, le32(b, 172) as usize)
        };
        if base + l_ea + l_ad > b.len() {
            return Err(damaged());
        }
        let flags = le16(b, 34);
        let ad = &b[base + l_ea..base + l_ea + l_ad];
        let size = le64(b, 56);
        let mut node = Node {
            kind: b[27],
            flags,
            size,
            perms: le32(b, 44),
            modified: timestamp(&b[if ext { 92 } else { 84 }..]),
            accessed: timestamp(&b[if ext { 80 } else { 72 }..]),
            created: if ext { timestamp(&b[104..]) } else { None },
            embedded: None,
            exts: Vec::new(),
        };
        match flags & ICB_AD_MASK {
            3 => {
                if size > ad.len() as u64 {
                    return Err(damaged());
                }
                node.embedded = Some(ad[..size as usize].to_vec());
            }
            t @ 0..=2 => node.exts = self.read_ads(ad, t, part)?,
            _ => return Err(damaged()),
        }
        Ok(node)
    }

    /// Allocation descriptors of type `t` (0 short, 1 long, 2 extended), following
    /// allocation extent descriptors.
    fn read_ads(&self, first: &[u8], t: u16, part: u16) -> Result<Vec<Ext>> {
        let size = match t {
            0 => 8,
            1 => 16,
            _ => 20,
        };
        let mut out = Vec::new();
        let mut area = first.to_vec();
        let mut hops = 0;
        'area: loop {
            let mut at = 0;
            while at + size <= area.len() {
                let d = &area[at..at + size];
                let raw = le32(d, 0);
                let (len, ty) = (u64::from(raw & 0x3FFF_FFFF), raw >> 30);
                if len == 0 {
                    break 'area;
                }
                let (lbn, p) = match t {
                    0 => (le32(d, 4), part),
                    1 => (le32(d, 4), le16(d, 8)),
                    _ => (le32(d, 12), le16(d, 16)),
                };
                if ty == 3 {
                    // The rest continues in an allocation extent descriptor.
                    hops += 1;
                    if hops > MAX_AED {
                        return Err(damaged());
                    }
                    let blocks = len.div_ceil(self.bs).max(1);
                    let mut b = Vec::new();
                    for i in 0..blocks as u32 {
                        b.extend_from_slice(&self.block(p, lbn + i)?);
                    }
                    if tag_ok(&b) != Some(TAG_AED) {
                        return Err(damaged());
                    }
                    let n = le32(&b, 20) as usize;
                    if 24 + n > b.len() {
                        return Err(damaged());
                    }
                    area = b[24..24 + n].to_vec();
                    continue 'area;
                }
                out.push(Ext {
                    len,
                    kind: if ty == 0 { Ad::Recorded } else { Ad::Zero },
                    part: p,
                    lbn,
                });
                at += size;
            }
            break;
        }
        Ok(out)
    }

    /// Write a file's data to `out`; returns the bytes written.
    fn copy_node(&self, n: &Node, out: &mut dyn Write) -> Result<u64> {
        if let Some(d) = &n.embedded {
            out.write_all(d)?;
            return Ok(d.len() as u64);
        }
        let mut left = n.size;
        let mut buf = vec![0u8; 1 << 20];
        for e in &n.exts {
            if left == 0 {
                break;
            }
            let take = e.len.min(left);
            if e.kind == Ad::Zero {
                write_zeros(out, take)?;
                left -= take;
                continue;
            }
            // Runs of blocks that are contiguous on the disk are read together.
            let blocks = take.div_ceil(self.bs);
            let mut done = 0u64;
            let mut i = 0u64;
            while i < blocks {
                let start = self.phys(e.part, e.lbn + i as u32)?;
                let mut run = 1u64;
                let cap = buf.len() as u64 / self.bs;
                while i + run < blocks
                    && run < cap
                    && self.phys(e.part, e.lbn + (i + run) as u32)? == start + run
                {
                    run += 1;
                }
                let bytes = (run * self.bs).min(take - done) as usize;
                if start + run > self.blocks {
                    return Err(damaged());
                }
                self.w
                    .borrow_mut()
                    .read_at(start * self.bs, &mut buf[..bytes])?;
                out.write_all(&buf[..bytes])?;
                done += bytes as u64;
                i += run;
            }
            left -= take;
        }
        // A file longer than its extents reads as zeros past them.
        write_zeros(out, left)?;
        Ok(n.size)
    }

    /// The entries of a folder (without its parent link and deleted entries).
    fn children(&self, dir: &Node) -> Result<Vec<Child>> {
        if dir.size > MAX_DIR {
            return Err(damaged());
        }
        let mut data = Vec::new();
        self.copy_node(dir, &mut data)?;
        let mut out = Vec::new();
        let mut at = 0;
        while at + 38 <= data.len() {
            let f = &data[at..];
            if le16(f, 0) == 0 {
                break;
            }
            let l_fi = usize::from(f[19]);
            let l_iu = usize::from(le16(f, 36));
            let total = (38 + l_iu + l_fi).next_multiple_of(4);
            if at + 38 + l_iu + l_fi > data.len() {
                return Err(damaged());
            }
            // The tag's CRC covers the descriptor after the tag.
            let desc = &data[at..(at + total).min(data.len())];
            if tag_ok(desc) != Some(TAG_FID) {
                return Err(damaged());
            }
            let ch = f[18];
            if ch & (FID_DELETED | FID_PARENT) == 0 && le32(f, 20) & 0x3FFF_FFFF != 0 {
                out.push(Child {
                    name: cs0(&f[38 + l_iu..38 + l_iu + l_fi]),
                    lbn: le32(f, 24),
                    part: le16(f, 28),
                    hidden: ch & FID_HIDDEN != 0,
                });
            }
            at += total;
        }
        Ok(out)
    }

    pub(crate) fn info(&self) -> &UdfInfo {
        &self.info
    }

    pub(crate) fn label(&self) -> String {
        self.label.clone()
    }

    /// The entry at `path` ("" is the root): names match exactly, then ignoring case.
    fn lookup(&self, path: &str) -> Result<Option<(Child, Rc<Node>)>> {
        let mut cur = Child {
            name: String::new(),
            part: self.root.0,
            lbn: self.root.1,
            hidden: false,
        };
        let mut node = self.node(cur.part, cur.lbn)?;
        if path.is_empty() {
            return Ok(Some((cur, node)));
        }
        for part in path.split('/') {
            if node.kind != FT_DIR {
                return Ok(None);
            }
            let kids = self.children(&node)?;
            let lower = part.to_lowercase();
            let Some(c) = kids
                .iter()
                .find(|c| c.name == part)
                .or_else(|| kids.iter().find(|c| c.name.to_lowercase() == lower))
            else {
                return Ok(None);
            };
            cur = c.clone();
            node = self.node(cur.part, cur.lbn)?;
        }
        Ok(Some((cur, node)))
    }

    fn entry(&self, parent: &str, c: &Child, n: &Node) -> Entry {
        let is_dir = n.kind == FT_DIR;
        Entry {
            path: join(parent, &c.name),
            short_name: c.name.clone(),
            name: c.name.clone(),
            is_dir,
            size: if is_dir { 0 } else { n.size },
            modified: format_time(n.modified, true),
            created: format_time(n.created, true),
            accessed: format_time(n.accessed, false),
            attributes: Attributes {
                read_only: n.perms & PERM_WRITE == 0,
                hidden: c.hidden,
                system: n.flags & ICB_SYSTEM != 0,
                archive: n.flags & ICB_ARCHIVE != 0,
            },
            mac: None,
        }
    }

    pub(crate) fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let (_, node) = self
            .lookup(dir)?
            .ok_or_else(|| Error::NotFound(display(dir)))?;
        if node.kind != FT_DIR {
            return Err(Error::Invalid(format!("not a folder: {}", display(dir))));
        }
        let mut out = Vec::new();
        for c in self.children(&node)? {
            let n = self.node(c.part, c.lbn)?;
            out.push(self.entry(dir, &c, &n));
        }
        out.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(out)
    }

    pub(crate) fn stat(&self, path: &str) -> Result<Option<Entry>> {
        if path.is_empty() {
            return Ok(None);
        }
        let (parent, _) = split_parent(path);
        Ok(self.lookup(path)?.map(|(c, n)| self.entry(parent, &c, &n)))
    }

    pub(crate) fn copy_out(&self, path: &str, out: &mut dyn Write) -> Result<u64> {
        let (_, n) = self
            .lookup(path)?
            .ok_or_else(|| Error::NotFound(display(path)))?;
        if n.kind == FT_DIR {
            return Err(Error::Invalid(format!("{} is a folder", display(path))));
        }
        if n.kind == FT_SYMLINK {
            let t = self.link_target(&n)?;
            out.write_all(t.as_bytes())?;
            return Ok(t.len() as u64);
        }
        self.copy_node(&n, out)
    }

    /// A symbolic link's target, from its path components (ECMA-167 4/14.16). macOS
    /// (`hdiutil makehybrid`) stores the target as plain text instead, which no component list
    /// can look like (a component starts with a type from 1 to 5), so that is read as it is.
    fn link_target(&self, n: &Node) -> Result<String> {
        let mut data = Vec::new();
        self.copy_node(n, &mut data)?;
        if data.first().is_some_and(|&b| b >= 0x20) {
            return Ok(String::from_utf8_lossy(&data).into_owned());
        }
        path_components(&data)
    }

    pub(crate) fn extract(&self, src: &str, dest: &Path, overwrite: bool) -> Result<Stats> {
        fs::create_dir_all(dest)?;
        let mut stats = Stats::default();
        let (c, n) = self
            .lookup(src)?
            .ok_or_else(|| Error::NotFound(display(src)))?;
        if src.is_empty() {
            for k in self.children(&n)? {
                self.extract_one(&k, dest, overwrite, &mut stats)?;
            }
        } else {
            self.extract_one(&c, dest, overwrite, &mut stats)?;
        }
        Ok(stats)
    }

    fn extract_one(
        &self,
        c: &Child,
        dest: &Path,
        overwrite: bool,
        stats: &mut Stats,
    ) -> Result<()> {
        let target = dest.join(host_safe_name(&c.name));
        let n = self.node(c.part, c.lbn)?;
        match n.kind {
            FT_DIR => {
                fs::create_dir_all(&target)?;
                stats.dirs += 1;
                for k in self.children(&n)? {
                    self.extract_one(&k, &target, overwrite, stats)?;
                }
                Ok(())
            }
            FT_SYMLINK => {
                #[cfg(unix)]
                {
                    let t = self.link_target(&n)?;
                    if target.symlink_metadata().is_ok() {
                        if !overwrite {
                            return Err(Error::Exists(target.display().to_string()));
                        }
                        let _ = fs::remove_file(&target);
                    }
                    std::os::unix::fs::symlink(t, &target)?;
                    stats.files += 1;
                }
                Ok(())
            }
            // Device nodes, FIFOs and sockets have no contents to copy.
            k if k != FT_FILE && k != 0 => Ok(()),
            _ => {
                if !overwrite && target.symlink_metadata().is_ok() {
                    return Err(Error::Exists(target.display().to_string()));
                }
                let mut out = File::create(&target)?;
                stats.bytes += self.copy_node(&n, &mut out)?;
                stats.files += 1;
                if let Some(t) = n.modified {
                    let _ = out.set_modified(UNIX_EPOCH + t);
                }
                Ok(())
            }
        }
    }
}

/// A path from ECMA-167 path components: root, parent, current folder or a name each.
fn path_components(data: &[u8]) -> Result<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut absolute = false;
    let mut at = 0;
    while at < data.len() {
        let (ty, len) = match data.get(at..at + 4) {
            Some(h) => (h[0], usize::from(h[1])),
            None => return Err(damaged()),
        };
        let name = data.get(at + 4..at + 4 + len).ok_or_else(damaged)?;
        match ty {
            1 | 2 => {
                absolute = true;
                parts.clear();
            }
            3 => parts.push("..".into()),
            4 => parts.push(".".into()),
            5 => parts.push(cs0(name)),
            _ => return Err(damaged()),
        }
        at += 4 + len;
    }
    let path = parts.join("/");
    Ok(if absolute { format!("/{path}") } else { path })
}

fn write_zeros(out: &mut dyn Write, mut n: u64) -> Result<()> {
    static Z: [u8; 65536] = [0; 65536];
    while n > 0 {
        let k = n.min(Z.len() as u64) as usize;
        out.write_all(&Z[..k])?;
        n -= k as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_strings() {
        assert_eq!(cs0(b"\x08caf\xe9"), "café");
        assert_eq!(cs0(&[16, 0, b'a', 0x26, 0x3A]), "a☺");
        assert_eq!(cs0(&[]), "");
        let mut d = [0u8; 32];
        d[..5].copy_from_slice(b"\x08DISC");
        d[31] = 5;
        assert_eq!(dstring(&d), "DISC");
    }

    #[test]
    fn link_targets() {
        // ../sizes/x as components: parent, then two names (8-bit CS0).
        let mut c = vec![3, 0, 0, 0, 5, 6, 0, 0];
        c.extend_from_slice(b"\x08sizes");
        c.extend_from_slice(&[5, 2, 0, 0, 8, b'x']);
        assert_eq!(path_components(&c).unwrap(), "../sizes/x");
        assert_eq!(
            path_components(&[2, 0, 0, 0, 5, 2, 0, 0, 8, b'a']).unwrap(),
            "/a"
        );
        assert!(path_components(&[5, 9, 0, 0, 8]).is_err());
        assert!(path_components(&[9, 0, 0, 0]).is_err());
    }

    #[test]
    fn timestamps_use_their_time_zone() {
        // 2024-03-01 12:00:00 at UTC+2 (type 1, offset 120 minutes) is 10:00 UTC.
        let mut t = [0u8; 12];
        t[0..2].copy_from_slice(&(0x1000u16 | 120).to_le_bytes());
        t[2..4].copy_from_slice(&2024u16.to_le_bytes());
        t[4..9].copy_from_slice(&[3, 1, 12, 0, 0]);
        let want = chrono::NaiveDate::from_ymd_opt(2024, 3, 1)
            .unwrap()
            .and_hms_opt(10, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        assert_eq!(timestamp(&t).unwrap().as_secs() as i64, want);
        // A negative offset (UTC-5) and an unknown one.
        t[0..2].copy_from_slice(&(0x1000u16 | (-300i16 as u16 & 0x0FFF)).to_le_bytes());
        assert_eq!(timestamp(&t).unwrap().as_secs() as i64, want + 7 * 3600);
        t[0..2].copy_from_slice(&(0x1000u16 | (-2047i16 as u16 & 0x0FFF)).to_le_bytes());
        assert_eq!(timestamp(&t).unwrap().as_secs() as i64, want + 2 * 3600);
    }

    #[test]
    fn tag_checksum_and_crc() {
        let mut b = vec![0u8; 64];
        b[0] = 2;
        b[2] = 2;
        b[10] = 48;
        b[20..24].copy_from_slice(b"data");
        let crc = crc_itu(&b[16..64]);
        b[8..10].copy_from_slice(&crc.to_le_bytes());
        b[4] = b[..16]
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != 4)
            .fold(0u8, |a, (_, &x)| a.wrapping_add(x));
        assert_eq!(tag_ok(&b), Some(2));
        // ECMA-167's example: the CRC of 70 6A 77 is 3299.
        assert_eq!(crc_itu(&[0x70, 0x6A, 0x77]), 0x3299);
        b[30] ^= 1;
        assert_eq!(tag_ok(&b), None);
    }
}
