//! Making image lists: a WinImage `.wil` that names image files, or a `.wlz` that holds the
//! images compressed (with its own `.wil` inside), laid out the way WinImage writes them.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::container::{self, ContainerKind, FileSet, path_key, wil, zip};
use crate::error::{Error, Result};
use crate::image::{check_convert, convert, disk_size_of};

pub use crate::container::wil::{WinImageList, looks_like_wil};

/// One image for a list: a file, and for an archive or list, which image in it (1-based
/// number or name; `None` takes the whole archive or list, or a plain file).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSource {
    pub path: PathBuf,
    pub member: Option<String>,
}

impl ListSource {
    pub fn file(path: impl Into<PathBuf>) -> Self {
        ListSource {
            path: path.into(),
            member: None,
        }
    }
}

/// Options for [`create_list`].
#[derive(Debug, Clone, Default)]
pub struct ListOptions {
    /// The list comment (`\n` or `\r\n` line breaks).
    pub comment: String,
    /// First image name. For a `.wlz`: the first member name (only the file name counts;
    /// default `<list name>1.IMA`). For a `.wil`: copy the images to this name and the ones
    /// after it (see [`image_name`]) and list the copies; without it the sources are listed
    /// where they are. A bare file name is put next to the list.
    pub images: Option<PathBuf>,
    /// Replace the list and copied images when they exist. The files replaced are kept
    /// until the list is written, and put back if anything fails.
    pub overwrite: bool,
    /// For a `.wlz`: store the images encrypted with this password (WinImage's own
    /// encryption). Not registered anywhere: sources are opened with their own passwords.
    pub password: Option<String>,
}

/// What [`create_list`] wrote.
#[derive(Debug, Clone, Serialize)]
pub struct ListReport {
    pub dest: PathBuf,
    /// [`ContainerKind::Wil`] or [`ContainerKind::Wlz`].
    pub kind: ContainerKind,
    /// The list entries: member names (WLZ) or image paths (WIL).
    pub members: Vec<String>,
    pub comment: String,
    /// The WLZ images are stored password-encrypted.
    pub encrypted: bool,
    /// Image files written besides the list (WIL with copies).
    pub images_written: Vec<PathBuf>,
}

/// The name of image `index` (0-based) of a set whose first image is `first`: a trailing
/// number in the file stem counts up (`SET1.IMA`, `SET2.IMA`; `SET08`, `SET09`, `SET10`),
/// otherwise the first keeps its name and the next get a number (`ABC.IMA`, `ABC2.IMA`,
/// `ABC3.IMA`). The extension and folder are kept; a compression extension after it counts
/// as part of it (`SET1.IMA.gz`, `SET2.IMA.gz`).
pub fn image_name(first: &Path, index: usize) -> PathBuf {
    let Some(name) = first.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return first.to_path_buf();
    };
    let split_ext = |name: &str| -> (usize, usize) {
        match name.rfind('.') {
            Some(i) if i > 0 => (i, name.len()),
            _ => (name.len(), name.len()),
        }
    };
    // `X1.img.zip`: the codec extension, then the image's own.
    let (mut at, _) = split_ext(&name);
    if container::compressed::Codec::from_ext(first).is_some() {
        at = split_ext(&name[..at]).0;
    }
    let (stem, ext) = (&name[..at], &name[at..]);
    let new_stem = match counted(stem, index) {
        Some(s) => s,
        None if index == 0 => stem.to_string(),
        None => format!("{stem}{}", index + 1),
    };
    first.with_file_name(format!("{new_stem}{ext}"))
}

/// The folder for disk `index` (0-based) when the first is `first`: a trailing number in
/// the folder name counts up (`DISK1`, `DISK2`); a name without one is shared by every disk.
pub fn folder_name(first: &Path, index: usize) -> PathBuf {
    let Some(name) = first.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return first.to_path_buf();
    };
    match counted(&name, index) {
        Some(n) => first.with_file_name(n),
        None => first.to_path_buf(),
    }
}

/// `text` with its trailing number increased by `by`, keeping at least its width.
fn counted(text: &str, by: usize) -> Option<String> {
    let digits = text.len() - text.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 {
        return None;
    }
    let (head, num) = text.split_at(text.len() - digits);
    let n: u128 = num.parse().ok()?;
    Some(format!("{head}{:0digits$}", n + by as u128))
}

fn lower_ext(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn list_kind(dest: &Path) -> Result<ContainerKind> {
    match lower_ext(dest).as_str() {
        "wil" => Ok(ContainerKind::Wil),
        "wlz" => Ok(ContainerKind::Wlz),
        _ => Err(Error::Invalid(format!(
            "{}: a list must be a .wil or .wlz file",
            dest.display()
        ))),
    }
}

/// The images of a list (WIL, or a WLZ: a ZIP with a .wil or several images) or of another
/// archive holding several (a ZIP or 7z of several images), or `None` for one image. Lists
/// and IMZ/WLZ archives are read without decrypting anything.
fn list_members(path: &Path) -> Result<Option<Vec<String>>> {
    container::image_members(path)
}

/// Replace every source that holds several images (a list, a WLZ, a ZIP or 7z of several
/// images) and names no member by all of its images, in order. The others are kept as they
/// are. Lists and IMZ/WLZ archives are read without decrypting anything, so this needs no
/// password.
pub fn expand_sources(sources: &[ListSource]) -> Result<Vec<ListSource>> {
    Ok(expand(sources)?.into_iter().map(|(s, _)| s).collect())
}

/// [`expand_sources`], marking the sources that came out of a list.
fn expand(sources: &[ListSource]) -> Result<Vec<(ListSource, bool)>> {
    let mut out = Vec::new();
    for s in sources {
        if s.member.is_some() {
            out.push((s.clone(), true));
            continue;
        }
        match list_members(&s.path)? {
            Some(members) => {
                for (i, m) in members.iter().enumerate() {
                    // A name listed twice is picked by number.
                    let twice = members.iter().filter(|o| o.eq_ignore_ascii_case(m)).count() > 1;
                    let member = if twice {
                        (i + 1).to_string()
                    } else {
                        m.clone()
                    };
                    out.push((
                        ListSource {
                            path: s.path.clone(),
                            member: Some(member),
                        },
                        true,
                    ));
                }
            }
            None => out.push((s.clone(), false)),
        }
    }
    if out.is_empty() {
        return Err(Error::Invalid("the list would hold no images".into()));
    }
    Ok(out)
}

/// An absolute path for a list entry.
pub(crate) fn absolute(path: &Path) -> Result<PathBuf> {
    Ok(std::path::absolute(path)?)
}

/// Write `text` to `path` through a temporary file in the same folder.
pub(crate) fn write_atomic(path: &Path, text: &[u8]) -> Result<()> {
    let tmp = zip::tmp_path(path);
    let result = std::fs::write(&tmp, text).and_then(|()| container::replace_file(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(result?)
}

fn refuse_existing(path: &Path, overwrite: bool) -> Result<()> {
    if !overwrite && path.exists() {
        return Err(Error::Exists(path.display().to_string()));
    }
    Ok(())
}

/// Refuse an output whose folder cannot be made because the nearest part of its path that
/// exists is a file, not a folder.
pub(crate) fn refuse_blocked(path: &Path) -> Result<()> {
    let mut dir = path.parent();
    while let Some(d) = dir.filter(|d| !d.as_os_str().is_empty()) {
        match std::fs::metadata(d) {
            Ok(m) if m.is_dir() => return Ok(()),
            Ok(_) => return Err(not_a_folder(path, d)),
            Err(_) => dir = d.parent(),
        }
    }
    Ok(())
}

/// `path` cannot be written because `file`, which would have to be a folder, is a file.
pub(crate) fn not_a_folder(path: &Path, file: &Path) -> Error {
    if path == file {
        Error::Invalid(format!("{} is a file, not a folder", path.display()))
    } else {
        Error::Invalid(format!(
            "{}: {} is a file, not a folder",
            path.display(),
            file.display()
        ))
    }
}

/// An I/O error that names the file or folder it happened on.
pub(crate) fn naming(path: &Path, e: Error) -> Error {
    match e {
        Error::Io(e) => Error::Io(std::io::Error::new(
            e.kind(),
            format!("{}: {e}", path.display()),
        )),
        other => other,
    }
}

/// The files and folders a job made, removed again when a later step fails. Files it writes
/// over are first moved aside to a backup in the same folder; a failure puts them back, and
/// [`Created::finish`] removes the backups once every step has succeeded.
#[derive(Debug, Default)]
pub(crate) struct Created {
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
    /// (file, its backup), in the order made.
    backups: Vec<(PathBuf, PathBuf)>,
    /// The keys of `files`, so a file the job writes twice is not backed up again.
    written: HashSet<String>,
}

/// A free name for a backup of `path`, in the same folder: `<name>.s0-bak`, else
/// `<name>.s0-bak-2`, `-3`, …
fn backup_path(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_os_string();
    (1..)
        .map(|n| {
            let mut b = name.clone();
            b.push(if n == 1 {
                ".s0-bak".to_string()
            } else {
                format!(".s0-bak-{n}")
            });
            path.with_file_name(b)
        })
        .find(|b| std::fs::symlink_metadata(b).is_err())
        .expect("a free backup name")
}

impl Created {
    /// Make `dir` and its missing parents, remembering the ones made.
    pub(crate) fn dir_all(&mut self, dir: &Path) -> Result<()> {
        let mut missing = Vec::new();
        let mut d = dir;
        while !d.as_os_str().is_empty() && !d.exists() {
            missing.push(d.to_path_buf());
            match d.parent() {
                Some(p) => d = p,
                None => break,
            }
        }
        std::fs::create_dir_all(dir).map_err(|e| naming(dir, e.into()))?;
        self.dirs.extend(missing.into_iter().rev());
        Ok(())
    }

    /// Make the missing folders a file at `path` goes in.
    pub(crate) fn parent_of(&mut self, path: &Path) -> Result<()> {
        match path.parent().filter(|d| !d.as_os_str().is_empty()) {
            Some(dir) => self.dir_all(dir),
            None => Ok(()),
        }
    }

    /// Remember a file about to be written. When it exists (and this job did not write it),
    /// it is moved aside to a backup first, so a failure can put it back.
    pub(crate) fn new_file(&mut self, path: &Path) -> Result<()> {
        let key = path_key(path);
        if self.written.contains(&key) {
            return Ok(());
        }
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && !meta.is_dir()
        {
            // Put back under the name it has (`A.TXT` stays so when `A.txt` replaces it on
            // a file system that ignores case).
            let original = match std::fs::canonicalize(path) {
                Ok(c) if !meta.file_type().is_symlink() => match c.file_name() {
                    Some(name) => path.with_file_name(name),
                    None => path.to_path_buf(),
                },
                _ => path.to_path_buf(),
            };
            let backup = backup_path(path);
            std::fs::rename(path, &backup).map_err(|e| naming(path, e.into()))?;
            self.backups.push((original, backup));
        }
        self.files.push(path.to_path_buf());
        self.written.insert(key);
        Ok(())
    }

    /// Remember a file the job replaces atomically as its last step (a list written through
    /// a temporary file), when it does not exist yet. An existing one is left in place: it
    /// is only replaced once everything else has succeeded.
    pub(crate) fn last_file(&mut self, path: &Path) {
        if !path.exists() {
            self.files.push(path.to_path_buf());
            self.written.insert(path_key(path));
        }
    }

    /// Remember a folder about to be made, when it does not exist yet.
    pub(crate) fn new_dir(&mut self, path: &Path) {
        if !path.exists() {
            self.dirs.push(path.to_path_buf());
        }
    }

    /// Remove what was made: the files, then put the backups back, then remove the folders
    /// that are empty, deepest first.
    pub(crate) fn undo(&mut self) {
        for f in self.files.drain(..).rev() {
            let _ = std::fs::remove_file(f);
        }
        for (file, backup) in self.backups.drain(..).rev() {
            let _ = std::fs::rename(&backup, &file);
        }
        self.written.clear();
        let mut dirs = std::mem::take(&mut self.dirs);
        dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        for d in dirs {
            let _ = std::fs::remove_dir(d);
        }
    }

    /// Every step succeeded: remove the backups (or put one back when nothing was written
    /// in its place after all) and forget the rest.
    pub(crate) fn finish(&mut self) {
        for (file, backup) in self.backups.drain(..) {
            if std::fs::symlink_metadata(&file).is_ok() {
                let _ = std::fs::remove_file(backup);
            } else {
                let _ = std::fs::rename(&backup, &file);
            }
        }
        self.files.clear();
        self.dirs.clear();
        self.written.clear();
    }
}

impl Drop for Created {
    /// A job that returns early (an error passed on with `?`) undoes what it made.
    fn drop(&mut self) {
        self.undo();
    }
}

/// What [`create_list`] writes, worked out and checked before anything is written.
struct Plan {
    sources: Vec<ListSource>,
    comment: String,
    writes: Writes,
}

enum Writes {
    /// A WLZ: member names and the list's stem.
    Wlz { names: Vec<String>, stem: String },
    /// A WIL naming the images where they are: the entries.
    WilInPlace { entries: Vec<String> },
    /// A WIL naming copies of the images: where they go.
    WilCopies { targets: Vec<PathBuf> },
}

/// Check a list [`create_list`] would make: the outputs (unless `overwrite`), the names
/// and the limits of the list. Nothing is written.
pub(crate) fn check_list(dest: &Path, sources: &[ListSource], opts: &ListOptions) -> Result<()> {
    plan(dest, sources, opts).map(|_| ())
}

fn plan(dest: &Path, sources: &[ListSource], opts: &ListOptions) -> Result<Plan> {
    let kind = list_kind(dest)?;
    let comment = wil::normalize_comment(&opts.comment);
    let expanded = expand(sources)?;
    let writes = match kind {
        ContainerKind::Wlz => plan_wlz(dest, &expanded, opts, &comment)?,
        _ => plan_wil(dest, &expanded, opts)?,
    };
    Ok(Plan {
        sources: expanded.into_iter().map(|(s, _)| s).collect(),
        comment,
        writes,
    })
}

fn plan_wlz(
    dest: &Path,
    sources: &[(ListSource, bool)],
    opts: &ListOptions,
    comment: &str,
) -> Result<Writes> {
    let stem = dest
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "LIST".into());
    let first = match opts.images.as_deref().and_then(Path::file_name) {
        Some(name) => PathBuf::from(name),
        None => PathBuf::from(format!("{stem}1.IMA")),
    };
    let names: Vec<String> = (0..sources.len())
        .map(|i| image_name(&first, i).to_string_lossy().into_owned())
        .collect();
    for (i, n) in names.iter().enumerate() {
        if n.to_ascii_lowercase().ends_with(".wil") {
            return Err(Error::Invalid(format!(
                "{n}: images in a WLZ list cannot be named .wil"
            )));
        }
        if names[..i].iter().any(|o| o.eq_ignore_ascii_case(n)) {
            return Err(Error::Invalid(format!(
                "{n}: two images would share a name"
            )));
        }
    }
    zip::check_wlz_limits(wlz_texts(&names, comment).comment.len(), names.len())?;
    refuse_blocked(dest)?;
    refuse_existing(dest, opts.overwrite)?;
    for ((s, _), name) in sources.iter().zip(&names) {
        let mut disk = container::open(&s.path, false, s.member.as_deref())?;
        if disk_size_of(disk.as_mut())? >= u64::from(u32::MAX) {
            return Err(zip::too_big_for_wlz(name));
        }
    }
    Ok(Writes::Wlz { names, stem })
}

/// The text parts of a WLZ, all in one encoding: the list inside it (ANSI when every
/// character of it fits, else UTF-8 without a BOM), and the archive comment and the member
/// names in the same encoding (see [`zip::write_wlz`]).
struct WlzTexts {
    wil: Vec<u8>,
    comment: Vec<u8>,
    encoding: crate::text::TextEncoding,
}

fn wlz_texts(names: &[String], comment: &str) -> WlzTexts {
    let list = WinImageList {
        images: names.to_vec(),
        comment: comment.to_string(),
        ..Default::default()
    };
    let (wil, encoding) = crate::text::encode_as(&list.to_text(true), list.encoding);
    WlzTexts {
        wil,
        comment: zip::stored_text(comment, Some(encoding)).0,
        encoding,
    }
}

fn plan_wil(dest: &Path, sources: &[(ListSource, bool)], opts: &ListOptions) -> Result<Writes> {
    let Some(images) = opts.images.as_deref() else {
        // List the images where they are.
        let mut entries = Vec::new();
        for (s, from_archive) in sources {
            if *from_archive {
                return Err(Error::Invalid(format!(
                    "{} holds its images inside an archive or list: give a first image name so they are copied",
                    s.path.display()
                )));
            }
            if wil::is_list_file(&s.path)? {
                return Err(Error::Invalid(format!(
                    "{} is a list; a list can only name images",
                    s.path.display()
                )));
            }
            container::open(&s.path, false, None)?;
            entries.push(absolute(&s.path)?.to_string_lossy().into_owned());
        }
        refuse_blocked(dest)?;
        refuse_existing(dest, opts.overwrite)?;
        return Ok(Writes::WilInPlace { entries });
    };
    let first = if images.components().count() == 1 && images.is_relative() {
        dest.parent().unwrap_or(Path::new("")).join(images)
    } else {
        images.to_path_buf()
    };
    let targets: Vec<PathBuf> = (0..sources.len()).map(|i| image_name(&first, i)).collect();
    refuse_blocked(dest)?;
    refuse_existing(dest, opts.overwrite)?;
    // Every file a source reads: the source, an image listed in a WIL, a differencing
    // disk's parents, a cue sheet's track file, … (by identity when they exist).
    let read = container::sources_read(
        sources
            .iter()
            .map(|(s, _)| (s.path.as_path(), s.member.as_deref())),
    );
    let list: FileSet = [dest].into_iter().collect();
    let mut written = FileSet::default();
    for (t, (s, _)) in targets.iter().zip(sources) {
        if lower_ext(t) == "wil" || list.contains(t) {
            return Err(Error::Invalid(format!(
                "{}: an image copy cannot be a list",
                t.display()
            )));
        }
        refuse_blocked(t)?;
        for f in copy_files(t) {
            if read.contains(&f) {
                return Err(Error::Invalid(format!(
                    "{}: an image copy would replace one of the sources",
                    f.display()
                )));
            }
            if written.contains(&f) || list.contains(&f) {
                return Err(Error::Invalid(format!(
                    "{}: two images would share a name",
                    f.display()
                )));
            }
            refuse_existing(&f, opts.overwrite)?;
            written.insert(&f);
        }
        check_convert(&s.path, s.member.as_deref(), t, false)?;
    }
    Ok(Writes::WilCopies { targets })
}

/// Every file an image copy at `path` is written to (made like [`convert`] with
/// `dynamic: false`): the file and, for a fixed VMDK, its extent.
pub(crate) fn copy_files(path: &Path) -> Vec<PathBuf> {
    container::output_files(path, ContainerKind::from_path(path), false)
}

/// Make an image list at `dest`:
///
/// - `*.wlz`: a WinImage compressed list holding every source image (its whole virtual
///   disk, as a raw image), plus `<name>.WIL` naming them, with the comment as the archive
///   comment. Encrypted with [`ListOptions::password`] when given.
/// - `*.wil`: a text list naming the source images by absolute path, or, with
///   [`ListOptions::images`], naming copies of them made under that name and the next ones
///   (missing folders are made).
///
/// A source that is itself a list (a WIL, or a WLZ) and names no member adds all of its
/// images. Everything is checked before anything is written: existing outputs are refused
/// unless `overwrite`, and a copy may not replace a file a source reads. When writing
/// fails, the files and folders made so far are removed and the files replaced are put
/// back. The list text is in the ANSI code page when every character fits, else UTF-8
/// without a BOM.
pub fn create_list(dest: &Path, sources: &[ListSource], opts: &ListOptions) -> Result<ListReport> {
    let plan = plan(dest, sources, opts)?;
    let comment = plan.comment;
    let sources = plan.sources;
    match plan.writes {
        Writes::Wlz { names, stem } => {
            let texts = wlz_texts(&names, &comment);
            let password = opts.password.clone();
            let mut created = Created::default();
            created.parent_of(dest)?;
            zip::write_wlz(
                dest,
                &names,
                &mut |i| {
                    let s = &sources[i];
                    let mut disk = container::open(&s.path, false, s.member.as_deref())?;
                    let size = disk_size_of(disk.as_mut())?;
                    Ok((disk, size))
                },
                &format!("{stem}.WIL"),
                &texts.wil,
                &texts.comment,
                texts.encoding,
                password.as_deref(),
            )?;
            created.finish();
            Ok(ListReport {
                dest: dest.to_path_buf(),
                kind: ContainerKind::Wlz,
                members: names,
                comment,
                encrypted: password.is_some(),
                images_written: vec![],
            })
        }
        Writes::WilInPlace { entries } => {
            let list = WinImageList {
                images: entries,
                comment,
                ..Default::default()
            };
            let mut created = Created::default();
            created.parent_of(dest)?;
            write_atomic(dest, &list.to_bytes(false))?;
            created.finish();
            Ok(ListReport {
                dest: dest.to_path_buf(),
                kind: ContainerKind::Wil,
                members: list.images,
                comment: list.comment,
                encrypted: false,
                images_written: vec![],
            })
        }
        Writes::WilCopies { targets } => {
            // Dropped on an error: what was written goes, and the files replaced come back.
            let mut created = Created::default();
            created.parent_of(dest)?;
            let mut entries = Vec::new();
            for (s, t) in sources.iter().zip(&targets) {
                created.parent_of(t)?;
                for f in copy_files(t) {
                    created.new_file(&f)?;
                }
                convert(&s.path, s.member.as_deref(), t, None, false, opts.overwrite)
                    .map_err(|e| naming(t, e))?;
                entries.push(absolute(t)?.to_string_lossy().into_owned());
            }
            let list = WinImageList {
                images: entries.clone(),
                comment: comment.clone(),
                ..Default::default()
            };
            write_atomic(dest, &list.to_bytes(false))?;
            created.finish();
            Ok(ListReport {
                dest: dest.to_path_buf(),
                kind: ContainerKind::Wil,
                members: entries,
                comment,
                encrypted: false,
                images_written: targets,
            })
        }
    }
}
