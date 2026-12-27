//! WinImage batch files (`.bwz`) and running them.
//!
//! A batch file is INI text with CRLF line ends, learned from files WinImage 11 saved
//! (black box). It always holds every section, in this order: `[General]` (which targets
//! are ticked, and the source: 0 floppies, 1 image files, 2 folders to inject), `[SrcFlop]`,
//! `[SrcImg]` (the source images: `PosReadN`, `ListImageN`, `ListReadFNN`), `[SrcImgComment]`,
//! `[SrcInj]` (folder injecting), `[TargImg]` (image set and list), `[TargImgComment]`,
//! `[TargExtr]` (file extraction) and `[TargFlop]`. Comment sections hold the comment lines
//! as they are (one empty line for no comment). The password of an encrypted list is never
//! stored. The text is in the ANSI code page, as WinImage writes it (see [`TextEncoding`]);
//! a file is saved back in the encoding it was read in.
//!
//! Floppy drive sources and targets are kept in the file but not run.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::container::{self, ContainerKind, FileSet, path_key, wil, zip};
use crate::error::{Error, Result};
use crate::format::{FLOPPY_FORMATS, FloppyFormat, NewImage};
use crate::image::{OpenOptions, check_convert, convert};
use crate::list::refuse_blocked;
use crate::list::{Created, ListOptions, ListReport, ListSource, create_list, expand_sources};
use crate::list::{check_list, copy_files, folder_name, image_name, naming, not_a_folder};
use crate::text::{self, TextEncoding};
use crate::volume::{CreateOptions, Stats, Volume, host_target};

/// One source image of a batch (`[SrcImg]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchImage {
    /// `PosReadN`: where the member's ZIP local header starts inside a WLZ (0 for a plain
    /// file). Kept as written; s0 finds the image by `ListReadFNN`.
    pub pos_read: u64,
    /// `ListImageN`: the image file, or the archive holding it.
    pub image: String,
    /// `ListReadFNN`: the member inside the archive, or the image path again.
    pub read_fn: String,
}

/// A key the batch file had that is not one of the known ones, kept for saving.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchKey {
    /// The known section it was in (`General`, `SrcImg`, …).
    pub section: String,
    pub key: String,
    /// `None` for a line without `=`.
    pub value: Option<String>,
}

/// A section the batch file had that is not one of the known ones, kept for saving.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchSection {
    pub name: String,
    pub lines: Vec<String>,
}

/// A WinImage batch file. [`BatchFile::default`] is what a fresh batch dialog saves: image
/// files as the source (none yet), an image set as the only target (no names yet), the
/// 1.44 MB format (`PosFormat=6`) for injecting, no folder increments limit
/// (`NbMaxIncr=0`), incremented extraction folders, one floppy and no floppy drive chosen
/// (`bFlopUnit=4294967295`), empty comments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BatchFile {
    /// `[General] TargFlop`: write floppies (not supported when running).
    pub target_floppy: bool,
    /// `[General] TargImg`: write an image set.
    pub target_images: bool,
    /// `[General] TargExtr`: extract the files.
    pub target_extract: bool,
    /// `[General] Source`: 0 floppies, 1 image files, 2 folders to inject.
    pub source: u32,
    /// `[SrcFlop] NbFlop`.
    pub src_floppy_count: u32,
    /// `[SrcFlop] bFlopUnit` (4294967295: no drive chosen).
    pub src_floppy_unit: u32,
    /// `[SrcImg] PosFormat` (no known effect).
    pub src_images_format: u32,
    /// `[SrcImg] IncrDir`.
    pub src_images_increment: bool,
    /// `[SrcImg]` entries (`NbImage` is their count).
    pub images: Vec<BatchImage>,
    /// `[SrcImgComment]`, lines joined with CRLF.
    pub src_images_comment: String,
    /// `[SrcInj] PosFormat`: the floppy format of the images built (see [`winimage_format`]).
    pub inject_format: u32,
    /// `[SrcInj] PathSrcInj`: the first folder to inject.
    pub inject_folder: String,
    /// `[SrcInj] IncrDir`: go on with the next numbered folders.
    pub inject_increment: bool,
    /// `[SrcInj] NbMaxIncr`: the most folders taken (0: no limit).
    pub inject_max: u32,
    /// `[TargImg] FnList`: the list to write (`.wil`, or `.wlz` with `wlz`), or empty.
    pub list: String,
    /// `[TargImg] FnIma`: the first image name.
    pub first_image: String,
    /// `[TargImg] Wlz`: put the images in a WLZ list instead of separate files.
    pub wlz: bool,
    /// `[TargImgComment]`, lines joined with CRLF.
    pub target_comment: String,
    /// `[TargExtr] PathExtr`: the folder files are extracted to.
    pub extract_folder: String,
    /// `[TargExtr] IncrExtr`: one numbered folder per disk.
    pub extract_increment: bool,
    /// `[TargFlop] NbFlop`.
    pub target_floppy_count: u32,
    /// `[TargFlop] bFlopUnit`.
    pub target_floppy_unit: u32,
    /// `[TargFlop] FormFlop`.
    pub target_floppy_format: bool,
    /// Keys of the known sections this version does not know, written back at the end of
    /// their section.
    pub unknown_keys: Vec<BatchKey>,
    /// Sections this version does not know, written back at the end.
    pub unknown_sections: Vec<BatchSection>,
    /// How the file is stored: what it was read in, ANSI for a new batch.
    pub encoding: TextEncoding,
}

/// No floppy drive chosen.
const NO_UNIT: u32 = u32::MAX;

impl Default for BatchFile {
    fn default() -> Self {
        BatchFile {
            target_floppy: false,
            target_images: true,
            target_extract: false,
            source: 1,
            src_floppy_count: 1,
            src_floppy_unit: NO_UNIT,
            src_images_format: 6,
            src_images_increment: false,
            images: Vec::new(),
            src_images_comment: String::new(),
            inject_format: 6,
            inject_folder: String::new(),
            inject_increment: false,
            inject_max: 0,
            list: String::new(),
            first_image: String::new(),
            wlz: false,
            target_comment: String::new(),
            extract_folder: String::new(),
            extract_increment: true,
            target_floppy_count: 1,
            target_floppy_unit: NO_UNIT,
            target_floppy_format: false,
            unknown_keys: Vec::new(),
            unknown_sections: Vec::new(),
            encoding: TextEncoding::default(),
        }
    }
}

/// WinImage's floppy format numbers (`PosFormat`), as s0 format ids.
const FORMAT_NUMBERS: [(u32, &str); 13] = [
    (0, "160"),
    (1, "180"),
    (2, "320"),
    (3, "360"),
    (4, "720"),
    (5, "1200"),
    (6, "1440"),
    (7, "2880"),
    (8, "dmf2048"),
    (9, "dmf1024"),
    (10, "1680"),
    (11, "1720"),
    (12, "820"),
];

/// The floppy format WinImage numbers `pos` in batch files (`PosFormat`). 0 and 6 to 12
/// were seen in files; 1 to 5 follow the order of WinImage's format list.
pub fn winimage_format(pos: u32) -> Option<&'static FloppyFormat> {
    let id = FORMAT_NUMBERS.iter().find(|(n, _)| *n == pos)?.1;
    FLOPPY_FORMATS.iter().find(|f| f.id == id)
}

/// WinImage's number for a floppy format (see [`winimage_format`]).
pub fn winimage_format_number(f: &FloppyFormat) -> Option<u32> {
    FORMAT_NUMBERS
        .iter()
        .find(|(_, id)| *id == f.id)
        .map(|(n, _)| *n)
}

const SECTIONS: [&str; 9] = [
    "General",
    "SrcFlop",
    "SrcImg",
    "SrcImgComment",
    "SrcInj",
    "TargImg",
    "TargImgComment",
    "TargExtr",
    "TargFlop",
];

fn flag(v: bool) -> &'static str {
    if v { "TRUE" } else { "FALSE" }
}

fn parse_bool(section: &str, key: &str, value: &str) -> Result<bool> {
    match value.to_ascii_uppercase().as_str() {
        "TRUE" | "1" | "YES" => Ok(true),
        "FALSE" | "0" | "NO" | "" => Ok(false),
        _ => Err(bad_value(section, key, value)),
    }
}

fn parse_u32(section: &str, key: &str, value: &str) -> Result<u32> {
    if value.is_empty() {
        return Ok(0);
    }
    value
        .parse::<u32>()
        .or_else(|_| value.parse::<i32>().map(|v| v as u32))
        .map_err(|_| bad_value(section, key, value))
}

fn bad_value(section: &str, key: &str, value: &str) -> Error {
    Error::Invalid(format!(
        "batch file: [{section}] {key}={value} is not a valid value"
    ))
}

/// Comment section lines as a comment: CRLF-joined, and one empty line means none.
fn comment_of(lines: &[String]) -> String {
    if lines.len() == 1 && lines[0].is_empty() {
        String::new()
    } else {
        lines.join("\r\n")
    }
}

fn push_comment(out: &mut String, comment: &str) {
    if comment.is_empty() {
        out.push_str("\r\n");
        return;
    }
    for line in comment
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
    {
        out.push_str(line);
        out.push_str("\r\n");
    }
}

impl BatchFile {
    /// Read a batch file. Tolerant: LF or CRLF line ends, keys in any case, missing keys
    /// and sections take the defaults, and the source images are the entries present
    /// (whatever `NbImage` says). The text is UTF-8 or the ANSI code page (remembered in
    /// [`BatchFile::encoding`]). A comment section is free text: it ends only at the section
    /// WinImage writes after it (`[SrcInj]` after `[SrcImgComment]`, `[TargExtr]` after
    /// `[TargImgComment]`), at the last line naming that section before the next comment
    /// section, so a comment may hold any bracketed line, that one included.
    pub fn parse(bytes: &[u8]) -> Result<BatchFile> {
        let (text, encoding) = text::decode(bytes);
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
        let mut b = BatchFile {
            encoding,
            ..BatchFile::default()
        };
        // (section name as written, lines)
        let mut sections: Vec<(String, Vec<String>)> = Vec::new();
        let lines: Vec<&str> = text.lines().collect();
        let header = |j: usize| {
            let t = lines[j].trim();
            (t.len() >= 2 && t.starts_with('[') && t.ends_with(']'))
                .then(|| t[1..t.len() - 1].trim())
        };
        let names = |j: usize, name: &str| header(j).is_some_and(|h| h.eq_ignore_ascii_case(name));
        let mut i = 0;
        while i < lines.len() {
            let Some(name) = header(i) else {
                if let Some((_, l)) = sections.last_mut() {
                    l.push(lines[i].to_string());
                }
                i += 1;
                continue;
            };
            sections.push((name.to_string(), Vec::new()));
            i += 1;
            // A comment is free text: it ends only at the section WinImage writes after it,
            // at the last line naming that section before the next comment section starts
            // (so a comment may hold that line too). A file without that section ends the
            // comment at the next known section.
            let (next, bound) = match name {
                n if n.eq_ignore_ascii_case("SrcImgComment") => ("SrcInj", Some("TargImgComment")),
                n if n.eq_ignore_ascii_case("TargImgComment") => ("TargExtr", None),
                _ => continue,
            };
            let bound = bound
                .and_then(|b| (i..lines.len()).find(|&j| names(j, b)))
                .unwrap_or(lines.len());
            let end = (i..bound)
                .rev()
                .find(|&j| names(j, next))
                .or_else(|| (i..lines.len()).find(|&j| names(j, next)))
                .or_else(|| (i..lines.len()).find(|&j| SECTIONS.iter().any(|s| names(j, s))))
                .unwrap_or(lines.len());
            if let Some((_, l)) = sections.last_mut() {
                l.extend(lines[i..end].iter().map(|l| l.to_string()));
            }
            i = end;
        }
        let mut entries: std::collections::BTreeMap<u32, BatchImage> = Default::default();
        for (name, lines) in sections {
            let Some(known) = SECTIONS.iter().find(|s| s.eq_ignore_ascii_case(&name)) else {
                b.unknown_sections.push(BatchSection { name, lines });
                continue;
            };
            match *known {
                "SrcImgComment" => {
                    b.src_images_comment = comment_of(&lines);
                    continue;
                }
                "TargImgComment" => {
                    b.target_comment = comment_of(&lines);
                    continue;
                }
                _ => {}
            }
            for line in lines {
                let Some((key, value)) = line.split_once('=') else {
                    if !line.trim().is_empty() {
                        b.unknown_keys.push(BatchKey {
                            section: known.to_string(),
                            key: line.trim().to_string(),
                            value: None,
                        });
                    }
                    continue;
                };
                let (key, value) = (key.trim(), value.trim());
                let k = key.to_ascii_lowercase();
                let s = *known;
                let used = match (s, k.as_str()) {
                    ("General", "targflop") => {
                        b.target_floppy = parse_bool(s, key, value)?;
                        true
                    }
                    ("General", "targimg") => {
                        b.target_images = parse_bool(s, key, value)?;
                        true
                    }
                    ("General", "targextr") => {
                        b.target_extract = parse_bool(s, key, value)?;
                        true
                    }
                    ("General", "source") => {
                        b.source = parse_u32(s, key, value)?;
                        true
                    }
                    ("SrcFlop", "nbflop") => {
                        b.src_floppy_count = parse_u32(s, key, value)?;
                        true
                    }
                    ("SrcFlop", "bflopunit") => {
                        b.src_floppy_unit = parse_u32(s, key, value)?;
                        true
                    }
                    ("SrcImg", "posformat") => {
                        b.src_images_format = parse_u32(s, key, value)?;
                        true
                    }
                    ("SrcImg", "incrdir") => {
                        b.src_images_increment = parse_bool(s, key, value)?;
                        true
                    }
                    // Recomputed from the entries.
                    ("SrcImg", "nbimage") => true,
                    ("SrcImg", _) => {
                        let entry = |prefix: &str| {
                            k.strip_prefix(prefix)
                                .filter(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
                                .and_then(|n| n.parse::<u32>().ok())
                        };
                        if let Some(n) = entry("posread") {
                            entries.entry(n).or_default().pos_read =
                                value.parse::<u64>().map_err(|_| bad_value(s, key, value))?;
                            true
                        } else if let Some(n) = entry("listimage") {
                            entries.entry(n).or_default().image = value.to_string();
                            true
                        } else if let Some(n) = entry("listreadfn") {
                            entries.entry(n).or_default().read_fn = value.to_string();
                            true
                        } else {
                            false
                        }
                    }
                    ("SrcInj", "posformat") => {
                        b.inject_format = parse_u32(s, key, value)?;
                        true
                    }
                    ("SrcInj", "pathsrcinj") => {
                        b.inject_folder = value.to_string();
                        true
                    }
                    ("SrcInj", "incrdir") => {
                        b.inject_increment = parse_bool(s, key, value)?;
                        true
                    }
                    ("SrcInj", "nbmaxincr") => {
                        b.inject_max = parse_u32(s, key, value)?;
                        true
                    }
                    ("TargImg", "fnlist") => {
                        b.list = value.to_string();
                        true
                    }
                    ("TargImg", "fnima") => {
                        b.first_image = value.to_string();
                        true
                    }
                    ("TargImg", "wlz") => {
                        b.wlz = parse_bool(s, key, value)?;
                        true
                    }
                    ("TargExtr", "pathextr") => {
                        b.extract_folder = value.to_string();
                        true
                    }
                    ("TargExtr", "incrextr") => {
                        b.extract_increment = parse_bool(s, key, value)?;
                        true
                    }
                    ("TargFlop", "nbflop") => {
                        b.target_floppy_count = parse_u32(s, key, value)?;
                        true
                    }
                    ("TargFlop", "bflopunit") => {
                        b.target_floppy_unit = parse_u32(s, key, value)?;
                        true
                    }
                    ("TargFlop", "formflop") => {
                        b.target_floppy_format = parse_bool(s, key, value)?;
                        true
                    }
                    _ => false,
                };
                if !used {
                    b.unknown_keys.push(BatchKey {
                        section: known.to_string(),
                        key: key.to_string(),
                        value: Some(value.to_string()),
                    });
                }
            }
        }
        // An entry without an image is left out.
        b.images = entries
            .into_values()
            .filter(|e| !e.image.is_empty())
            .collect();
        Ok(b)
    }

    /// The batch file as WinImage writes it: every section in its order, CRLF line ends,
    /// in [`BatchFile::encoding`].
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = String::new();
        let kv = |out: &mut String, k: &str, v: &str| {
            out.push_str(k);
            out.push('=');
            out.push_str(v);
            out.push_str("\r\n");
        };
        let unknown = |out: &mut String, section: &str| {
            for k in self
                .unknown_keys
                .iter()
                .filter(|k| k.section.eq_ignore_ascii_case(section))
            {
                out.push_str(&k.key);
                if let Some(v) = &k.value {
                    out.push('=');
                    out.push_str(v);
                }
                out.push_str("\r\n");
            }
        };
        for section in SECTIONS {
            out.push('[');
            out.push_str(section);
            out.push_str("]\r\n");
            match section {
                "General" => {
                    kv(&mut out, "TargFlop", flag(self.target_floppy));
                    kv(&mut out, "TargImg", flag(self.target_images));
                    kv(&mut out, "TargExtr", flag(self.target_extract));
                    kv(&mut out, "Source", &self.source.to_string());
                }
                "SrcFlop" => {
                    kv(&mut out, "NbFlop", &self.src_floppy_count.to_string());
                    kv(&mut out, "bFlopUnit", &self.src_floppy_unit.to_string());
                }
                "SrcImg" => {
                    kv(&mut out, "PosFormat", &self.src_images_format.to_string());
                    kv(&mut out, "IncrDir", flag(self.src_images_increment));
                    kv(&mut out, "NbImage", &self.images.len().to_string());
                    for (i, e) in self.images.iter().enumerate() {
                        let n = i + 1;
                        kv(&mut out, &format!("PosRead{n}"), &e.pos_read.to_string());
                        kv(&mut out, &format!("ListImage{n}"), &e.image);
                        kv(&mut out, &format!("ListReadFN{n}"), &e.read_fn);
                    }
                }
                "SrcImgComment" => push_comment(&mut out, &self.src_images_comment),
                "SrcInj" => {
                    kv(&mut out, "PosFormat", &self.inject_format.to_string());
                    kv(&mut out, "PathSrcInj", &self.inject_folder);
                    kv(&mut out, "IncrDir", flag(self.inject_increment));
                    kv(&mut out, "NbMaxIncr", &self.inject_max.to_string());
                }
                "TargImg" => {
                    kv(&mut out, "FnList", &self.list);
                    kv(&mut out, "FnIma", &self.first_image);
                    kv(&mut out, "Wlz", flag(self.wlz));
                }
                "TargImgComment" => push_comment(&mut out, &self.target_comment),
                "TargExtr" => {
                    kv(&mut out, "PathExtr", &self.extract_folder);
                    kv(&mut out, "IncrExtr", flag(self.extract_increment));
                }
                _ => {
                    kv(&mut out, "NbFlop", &self.target_floppy_count.to_string());
                    kv(&mut out, "bFlopUnit", &self.target_floppy_unit.to_string());
                    kv(&mut out, "FormFlop", flag(self.target_floppy_format));
                }
            }
            if !section.ends_with("Comment") {
                unknown(&mut out, section);
            }
        }
        for s in &self.unknown_sections {
            out.push('[');
            out.push_str(&s.name);
            out.push_str("]\r\n");
            for line in &s.lines {
                out.push_str(line);
                out.push_str("\r\n");
            }
        }
        text::encode(&out, self.encoding)
    }

    /// A source image entry as WinImage records it: for an image file, or for `member`
    /// inside the archive `image` (`PosRead` is the member's ZIP header offset in an
    /// IMZ/WLZ). An image picked from a WIL list is recorded as the image file the list
    /// names; when that file holds several images (a WLZ, a ZIP of several images), as its
    /// first image, the one the list opens. When `image` cannot be read, the entry is made
    /// from the names alone.
    pub fn image_entry(image: &str, member: Option<&str>) -> BatchImage {
        let plain = |path: &str| BatchImage {
            pos_read: 0,
            image: path.to_string(),
            read_fn: path.to_string(),
        };
        let Some(m) = member else {
            return plain(image);
        };
        let path = Path::new(image);
        if let Some(listed) = wil::listed_image(path, Some(m)) {
            let archive = listed.to_string_lossy().into_owned();
            return match container::image_members(&listed) {
                Ok(Some(members)) if !members.is_empty() => BatchImage {
                    pos_read: zip::member_header_offset(&listed, &members[0]).unwrap_or(0),
                    image: archive,
                    read_fn: members[0].clone(),
                },
                _ => plain(&archive),
            };
        }
        BatchImage {
            pos_read: zip::member_header_offset(path, m).unwrap_or(0),
            image: image.to_string(),
            read_fn: m.to_string(),
        }
    }
}

impl BatchFile {
    /// The batch with every relative path in it (source images, the folder to inject, the
    /// list, the first image name, the extraction folder) made absolute against `base`,
    /// the folder they were relative to. For saving a batch into another folder, where
    /// relative paths would point elsewhere. Archive member names are kept as they are.
    pub fn with_absolute_paths(&self, base: &Path) -> BatchFile {
        let abs = |s: &str| -> String {
            if s.is_empty() || wil::windows_absolute(s) || Path::new(s).is_absolute() {
                return s.to_string();
            }
            let p = resolve(base, s);
            std::path::absolute(&p)
                .unwrap_or(p)
                .to_string_lossy()
                .into_owned()
        };
        let mut b = self.clone();
        for e in &mut b.images {
            let plain = e.read_fn.is_empty() || e.read_fn.eq_ignore_ascii_case(&e.image);
            let image = abs(&e.image);
            if plain && !e.read_fn.is_empty() {
                e.read_fn = image.clone();
            }
            e.image = image;
        }
        b.inject_folder = abs(&b.inject_folder);
        b.list = abs(&b.list);
        b.first_image = abs(&b.first_image);
        b.extract_folder = abs(&b.extract_folder);
        b
    }
}

/// Options for [`run_batch`].
#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    /// Replace existing images, lists and extracted files. The files replaced are kept
    /// until the batch is done, and put back if a step fails.
    pub overwrite: bool,
    /// Check everything and report what would be written, writing nothing.
    pub dry_run: bool,
    /// Store the images of a `.wlz` list encrypted with this password. Not registered
    /// anywhere: the sources are opened with their own passwords.
    pub list_password: Option<String>,
}

/// What a batch step works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BatchStep {
    /// Opening and checking a source image.
    Check,
    /// Building an image from a folder.
    Build,
    /// Writing an image file of the set.
    Image,
    /// Writing the list (WIL or WLZ).
    List,
    /// Extracting the files of a disk.
    Extract,
}

/// Progress of [`run_batch`]: `step` on disk `disk` (1-based) of `disks`.
#[derive(Debug, Clone, Serialize)]
pub struct BatchProgress {
    pub step: BatchStep,
    pub disk: usize,
    pub disks: usize,
    /// The file or folder the step reads or writes.
    pub path: PathBuf,
}

/// One disk of a batch and where it went.
#[derive(Debug, Clone, Serialize)]
pub struct BatchDisk {
    /// The source: an image (with the member inside an archive) or a folder.
    pub source: String,
    /// The image file written (an image set without WLZ).
    pub image: Option<PathBuf>,
    /// The member name in the WLZ list written.
    pub member: Option<String>,
    /// The folder its files are extracted to.
    pub extract_folder: Option<PathBuf>,
    /// What was extracted (not on a dry run).
    pub extracted: Option<Stats>,
}

/// What [`run_batch`] did (or would do, on a dry run).
#[derive(Debug, Clone, Serialize)]
pub struct BatchReport {
    pub dry_run: bool,
    pub disks: Vec<BatchDisk>,
    /// The list file (WIL or WLZ) written.
    pub list: Option<PathBuf>,
    /// Details of the list written (not on a dry run).
    pub list_report: Option<ListReport>,
}

/// A batch path: relative paths are taken from `base`.
fn resolve(base: &Path, s: &str) -> PathBuf {
    let s = if cfg!(windows) {
        s.to_string()
    } else {
        s.replace('\\', "/")
    };
    let p = Path::new(&s);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

/// Fill a new image of format `f` at `path` with the files and folders of `folder`.
fn build_from_folder(path: &Path, folder: &Path, f: &'static FloppyFormat) -> Result<()> {
    Volume::create(
        path,
        NewImage::Floppy(f),
        &CreateOptions {
            container: Some(ContainerKind::Raw),
            overwrite: true,
            ..Default::default()
        },
    )?;
    let vol = Volume::open(
        path,
        &OpenOptions {
            writable: true,
            ..Default::default()
        },
    )?;
    let mut children: Vec<PathBuf> = std::fs::read_dir(folder)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<_>>()?;
    children.sort();
    for c in children {
        vol.inject(&c, "/", false)?;
    }
    vol.close()
}

/// Run a batch. Relative paths in it are taken from `base_dir` (the batch file's folder).
///
/// Every disk of the source (the image files, or one new floppy image per injected folder)
/// goes to every ticked target: the image set (separate image files named from the first
/// image name, with an optional `.wil` list, or a `.wlz` list holding them) and file
/// extraction. Everything is checked (sources, formats, free output names unless
/// `overwrite`) before anything is written. Floppy drives are not supported: such batches
/// are refused. A `.wlz` list is encrypted with [`RunOptions::list_password`]. When a step
/// fails, what the batch wrote is removed and the files it wrote over are put back.
pub fn run_batch(
    batch: &BatchFile,
    base_dir: &Path,
    opts: &RunOptions,
    progress: &mut dyn FnMut(BatchProgress),
) -> Result<BatchReport> {
    if batch.source == 0 || batch.target_floppy {
        return Err(Error::Unsupported(
            "batches that read or write floppy drives (not supported yet)".into(),
        ));
    }
    if !batch.target_images && !batch.target_extract {
        return Err(Error::Invalid(
            "the batch has no target: choose an image set or file extraction".into(),
        ));
    }
    // Keeps the images built from folders until the batch is done.
    let mut _scratch = None;
    let (sources, descriptions): (Vec<ListSource>, Vec<String>) = match batch.source {
        1 => {
            if batch.images.is_empty() {
                return Err(Error::Invalid("the batch lists no source images".into()));
            }
            let listed: Vec<ListSource> = batch
                .images
                .iter()
                .map(|e| {
                    let member = (!e.read_fn.is_empty()
                        && !e.read_fn.eq_ignore_ascii_case(&e.image))
                    .then(|| e.read_fn.clone());
                    ListSource {
                        path: resolve(base_dir, &e.image),
                        member,
                    }
                })
                .collect();
            let sources = expand_sources(&listed)?;
            let n = sources.len();
            for (i, s) in sources.iter().enumerate() {
                progress(BatchProgress {
                    step: BatchStep::Check,
                    disk: i + 1,
                    disks: n,
                    path: s.path.clone(),
                });
                container::open(&s.path, false, s.member.as_deref())?;
            }
            let desc = sources
                .iter()
                .map(|s| match &s.member {
                    Some(m) => format!("{} ({})", s.path.display(), m),
                    None => s.path.display().to_string(),
                })
                .collect();
            (sources, desc)
        }
        2 => {
            if batch.inject_folder.is_empty() {
                return Err(Error::Invalid("the batch names no folder to inject".into()));
            }
            let first = resolve(base_dir, &batch.inject_folder);
            if !first.is_dir() {
                return Err(Error::NotFound(first.display().to_string()));
            }
            let format = winimage_format(batch.inject_format).ok_or_else(|| {
                Error::Invalid(format!(
                    "unknown floppy format number {} in the batch",
                    batch.inject_format
                ))
            })?;
            let numbered = first
                .file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(|c: char| c.is_ascii_digit()));
            let mut folders = vec![first.clone()];
            if batch.inject_increment && numbered {
                loop {
                    let i = folders.len();
                    if batch.inject_max != 0 && i >= batch.inject_max as usize {
                        break;
                    }
                    let next = folder_name(&first, i);
                    if !next.is_dir() {
                        break;
                    }
                    folders.push(next);
                }
            }
            let scratch = container::compressed::scratch_dir()?;
            let n = folders.len();
            let mut sources = Vec::new();
            for (i, folder) in folders.iter().enumerate() {
                progress(BatchProgress {
                    step: BatchStep::Build,
                    disk: i + 1,
                    disks: n,
                    path: folder.clone(),
                });
                let img = scratch.path().join(format!("disk{}.ima", i + 1));
                build_from_folder(&img, folder, format).map_err(|e| {
                    Error::Invalid(format!(
                        "cannot put {} on a {} floppy: {}",
                        folder.display(),
                        format.name,
                        e
                    ))
                })?;
                sources.push(ListSource::file(img));
            }
            _scratch = Some(scratch);
            let desc = folders.iter().map(|f| f.display().to_string()).collect();
            (sources, desc)
        }
        other => {
            return Err(Error::Invalid(format!(
                "unknown batch source {other} (0 floppies, 1 image files, 2 folders)"
            )));
        }
    };
    let n = sources.len();
    let mut disks: Vec<BatchDisk> = descriptions
        .into_iter()
        .map(|source| BatchDisk {
            source,
            image: None,
            member: None,
            extract_folder: None,
            extracted: None,
        })
        .collect();

    // Check the outputs, all before writing anything (and before a dry run returns).
    // Every file a source reads (the source, an image a WIL list names, a differencing
    // disk's parents, a cue sheet's track file, …), compared by identity when it exists.
    let read = container::sources_read(
        sources
            .iter()
            .map(|s| (s.path.as_path(), s.member.as_deref())),
    );
    // Every file the image set and the list are written to, and the folders made for them.
    let mut written = FileSet::default();
    let mut made_dirs: HashMap<String, PathBuf> = HashMap::new();
    let mut list_path = None;
    let mut names = Vec::new();
    if batch.target_images {
        if batch.first_image.is_empty() {
            return Err(Error::Invalid(
                "the image set needs a first image name".into(),
            ));
        }
        let first = resolve(base_dir, &batch.first_image);
        names = (0..n).map(|i| image_name(&first, i)).collect();
        let list_ext = Path::new(&batch.list)
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if batch.wlz {
            if batch.list.is_empty() || list_ext != "wlz" {
                return Err(Error::Invalid(
                    "an image set in a WLZ list needs a .wlz list file name".into(),
                ));
            }
        } else if !batch.list.is_empty() && list_ext != "wil" {
            return Err(Error::Invalid(
                "the list of separate images must be a .wil file".into(),
            ));
        }
        if !batch.list.is_empty() {
            let lp = resolve(base_dir, &batch.list);
            refuse_blocked(&lp)?;
            if !opts.overwrite && lp.exists() {
                return Err(Error::Exists(lp.display().to_string()));
            }
            note_parents(&lp, &mut made_dirs);
            written.insert(&lp);
            list_path = Some(lp);
        }
        for ((d, name), s) in disks.iter_mut().zip(&names).zip(&sources) {
            if batch.wlz {
                d.member = name.file_name().map(|f| f.to_string_lossy().into_owned());
                continue;
            }
            refuse_blocked(name)?;
            for f in copy_files(name) {
                if read.contains(&f) {
                    return Err(Error::Invalid(format!(
                        "{}: an image of the set would replace one of the sources",
                        f.display()
                    )));
                }
                if written.contains(&f) {
                    return Err(Error::Invalid(format!(
                        "{}: two images of the set (or an image and the list) would be the same file",
                        f.display()
                    )));
                }
                if !opts.overwrite && f.exists() {
                    return Err(Error::Exists(f.display().to_string()));
                }
                written.insert(&f);
            }
            note_parents(name, &mut made_dirs);
            // The kind of image can be made, and holds this source.
            check_convert(&s.path, s.member.as_deref(), name, false)?;
            d.image = Some(name.clone());
        }
        if batch.wlz
            && let Some(lp) = &list_path
        {
            // Member names, sizes and the archive's limits.
            check_list(lp, &sources, &wlz_options(batch, &names, opts))?;
        }
    }
    if batch.target_extract {
        if batch.extract_folder.is_empty() {
            return Err(Error::Invalid("file extraction needs a folder".into()));
        }
        let first = resolve(base_dir, &batch.extract_folder);
        // Each file to extract and the disk (1-based) that has it, and each folder.
        let mut planned: HashMap<String, usize> = HashMap::new();
        let mut folders: HashMap<String, PathBuf> = made_dirs;
        for (i, (d, s)) in disks.iter_mut().zip(&sources).enumerate() {
            let folder = if batch.extract_increment {
                folder_name(&first, i)
            } else {
                first.clone()
            };
            check_folder(&folder, &written, &planned)?;
            refuse_blocked(&folder)?;
            folders.insert(path_key(&folder), folder.clone());
            let vol = Volume::open(
                &s.path,
                &OpenOptions {
                    member: s.member.clone(),
                    ..Default::default()
                },
            )?;
            for (target, is_dir) in extraction_targets(&vol, &folder)? {
                if is_dir {
                    check_folder(&target, &written, &planned)?;
                    folders.insert(path_key(&target), target);
                    continue;
                }
                if read.contains(&target) {
                    return Err(Error::Invalid(format!(
                        "{}: an extracted file would replace one of the sources",
                        target.display()
                    )));
                }
                if written.contains(&target) {
                    return Err(Error::Invalid(format!(
                        "{}: an extracted file would replace an image or the list this batch writes",
                        target.display()
                    )));
                }
                let key = path_key(&target);
                if folders.contains_key(&key) || target.is_dir() {
                    return Err(file_and_folder(&target));
                }
                if let Some(other) = planned.insert(key, i + 1)
                    && !opts.overwrite
                {
                    return Err(Error::Invalid(format!(
                        "{} is on disk {} and disk {}: both would be extracted to the same file (use --force to let the later disk replace it)",
                        target.display(),
                        other,
                        i + 1
                    )));
                }
                if !opts.overwrite && target.exists() {
                    return Err(Error::Exists(target.display().to_string()));
                }
            }
            d.extract_folder = Some(folder);
        }
    }
    if opts.dry_run {
        return Ok(BatchReport {
            dry_run: true,
            disks,
            list: list_path,
            list_report: None,
        });
    }

    // Write. The folders of the image set and its list are made like extraction folders.
    // When a step fails, the files and folders made so far are removed, and the files
    // written over (moved aside to backups first) are put back. Dropping `created` on an
    // error does that.
    let mut created = Created::default();
    for p in disks
        .iter()
        .filter_map(|d| d.image.as_ref())
        .chain(&list_path)
    {
        created.parent_of(p)?;
    }
    for (i, (d, s)) in disks.iter_mut().zip(&sources).enumerate() {
        if let Some(image) = &d.image {
            progress(BatchProgress {
                step: BatchStep::Image,
                disk: i + 1,
                disks: n,
                path: image.clone(),
            });
            for f in copy_files(image) {
                created.new_file(&f)?;
            }
            convert(
                &s.path,
                s.member.as_deref(),
                image,
                None,
                false,
                opts.overwrite,
            )
            .map_err(|e| naming(image, e))?;
        }
        if let Some(folder) = &d.extract_folder {
            progress(BatchProgress {
                step: BatchStep::Extract,
                disk: i + 1,
                disks: n,
                path: folder.clone(),
            });
            let vol = Volume::open(
                &s.path,
                &OpenOptions {
                    member: s.member.clone(),
                    ..Default::default()
                },
            )?;
            created.dir_all(folder)?;
            for (target, is_dir) in extraction_targets(&vol, folder)? {
                if is_dir {
                    created.new_dir(&target);
                } else {
                    created.new_file(&target)?;
                }
            }
            d.extracted = Some(vol.extract("", folder, opts.overwrite)?);
        }
    }
    let list_report = match &list_path {
        None => None,
        Some(lp) => {
            progress(BatchProgress {
                step: BatchStep::List,
                disk: n,
                disks: n,
                path: lp.clone(),
            });
            // Written through a temporary file as the last step: an existing list is only
            // replaced once everything else has succeeded.
            created.last_file(lp);
            Some(if batch.wlz {
                create_list(lp, &sources, &wlz_options(batch, &names, opts))?
            } else {
                let written: Vec<ListSource> = names.iter().map(ListSource::file).collect();
                create_list(
                    lp,
                    &written,
                    &ListOptions {
                        comment: batch.target_comment.clone(),
                        images: None,
                        overwrite: opts.overwrite,
                        password: None,
                    },
                )?
            })
        }
    };
    created.finish();
    Ok(BatchReport {
        dry_run: false,
        disks,
        list: list_path,
        list_report,
    })
}

/// Remember the folders that writing `path` makes (its missing parents), by key.
fn note_parents(path: &Path, dirs: &mut HashMap<String, PathBuf>) {
    let mut dir = path.parent();
    while let Some(d) = dir.filter(|d| !d.as_os_str().is_empty() && !d.exists()) {
        dirs.insert(path_key(d), d.to_path_buf());
        dir = d.parent();
    }
}

/// A folder extraction makes (or writes into): not a file this batch writes, a file another
/// disk extracts, or an existing file.
fn check_folder(dir: &Path, written: &FileSet, planned: &HashMap<String, usize>) -> Result<()> {
    if written.contains(dir) || planned.contains_key(&path_key(dir)) {
        return Err(file_and_folder(dir));
    }
    if std::fs::metadata(dir).is_ok_and(|m| !m.is_dir()) {
        return Err(not_a_folder(dir, dir));
    }
    Ok(())
}

/// The batch would need `path` to be a file and a folder at once.
fn file_and_folder(path: &Path) -> Error {
    Error::Invalid(format!(
        "{}: the batch would need a file and a folder of this name",
        path.display()
    ))
}

/// Every entry extracting `vol` into `folder` writes, as the host paths the extractors use
/// (names made safe for the host), with whether it is a folder; folders before what they
/// hold.
fn extraction_targets(vol: &Volume, folder: &Path) -> Result<Vec<(PathBuf, bool)>> {
    let mut out = Vec::new();
    let mut todo = vec![(String::new(), folder.to_path_buf())];
    while let Some((dir, host)) = todo.pop() {
        for e in vol.list(&dir)? {
            let target = host_target(&host, &e.name);
            if e.is_dir {
                todo.push((e.path.clone(), target.clone()));
            }
            out.push((target, e.is_dir));
        }
    }
    Ok(out)
}

/// The [`ListOptions`] of a batch's WLZ list holding the image set `names`.
fn wlz_options(batch: &BatchFile, names: &[PathBuf], opts: &RunOptions) -> ListOptions {
    ListOptions {
        comment: batch.target_comment.clone(),
        images: names.first().cloned(),
        overwrite: opts.overwrite,
        password: opts.list_password.clone(),
    }
}

/// Read the batch file at `path` and run it, with relative paths taken from its folder.
pub fn run_batch_file(
    path: &Path,
    opts: &RunOptions,
    progress: &mut dyn FnMut(BatchProgress),
) -> Result<BatchReport> {
    let batch = BatchFile::parse(&std::fs::read(path)?)?;
    let base = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    run_batch(&batch, &base, opts, progress)
}
