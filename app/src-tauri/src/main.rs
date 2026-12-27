//! SectorZero desktop app: a thin Tauri shell over `sectorzero-core`.
//!
//! The app remembers which image is open; each command reopens it for the duration of
//! the call, so nothing holds the file open between actions.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use sectorzero_core::{
    BatchFile, BatchImage, BatchReport, BootPlatform, BootSectorEdit, BootSectorInfo, Checksums,
    ContainerKind, ConvertReport, CreateOptions, DefragReport, DriveInfo, DriveWriteOptions,
    DriveWriteReport, Entry, EntryEdit, Error, FLOPPY_FORMATS, FloppyFormat, ForkMode, FsKind,
    Geometry, Image, IsoBuildOptions, IsoBuildReport, ListSource, ListingFormat, NewImage,
    OpenOptions, PartitionScheme, RunOptions, Stats, TruncateReport, Volume, VolumeInfo, build_iso,
    checksum_file, convert, convert_with_progress, create_differencing, expand_sources,
    list_drives, render_listing, truncate_image, winimage_format, write_image_to_drive,
};
use serde::{Deserialize, Serialize};
use tauri::{Emitter, State};

#[derive(Default)]
struct Current {
    path: Option<PathBuf>,
    partition: Option<usize>,
    member: Option<String>,
}

#[derive(Default)]
struct AppState(Mutex<Current>);

/// Errors sent to the UI: `kind` lets it react (e.g. offer to overwrite on `exists`).
#[derive(Debug, Serialize)]
struct CmdError {
    kind: &'static str,
    message: String,
    /// The file a password is needed for (which may not be the file the UI opened: a WIL
    /// list needs the password of the image it names), or for `relative_path`, the path.
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
}

impl From<Error> for CmdError {
    fn from(e: Error) -> Self {
        let kind = match &e {
            Error::NotFound(_) => "not_found",
            Error::Exists(_) => "exists",
            Error::InvalidPath(_) => "invalid_path",
            Error::Unsupported(_) => "unsupported",
            Error::NotFat(_) => "not_fat",
            Error::Invalid(_) => "invalid",
            Error::PasswordNeeded(_) => "password_needed",
            Error::WrongPassword => "wrong_password",
            Error::Io(_) => "io",
        };
        CmdError {
            kind,
            message: sectorzero_i18n::tr(&e.to_string()),
            path: None,
        }
    }
}

impl From<std::io::Error> for CmdError {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e).into()
    }
}

fn invalid(message: String) -> CmdError {
    CmdError {
        kind: "invalid",
        message: sectorzero_i18n::tr(&message),
        path: None,
    }
}

fn no_image() -> CmdError {
    CmdError {
        kind: "no_image",
        message: sectorzero_i18n::tr("No image is open."),
        path: None,
    }
}

type CmdResult<T> = Result<T, CmdError>;

#[derive(Debug, Serialize)]
struct Opened {
    path: String,
    name: String,
    info: VolumeInfo,
}

fn opened(path: &Path, vol: &Volume) -> CmdResult<Opened> {
    Ok(Opened {
        path: path.display().to_string(),
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        info: info_of(vol)?,
    })
}

/// Volume details with the engine's read-only reason in the UI's language.
fn info_of(vol: &Volume) -> CmdResult<VolumeInfo> {
    let mut info = vol.info()?;
    info.read_only_reason = info.read_only_reason.map(|r| sectorzero_i18n::tr(&r));
    Ok(info)
}

fn current_opts(state: &State<AppState>, writable: bool) -> CmdResult<(PathBuf, OpenOptions)> {
    let cur = state.0.lock().unwrap();
    let path = cur.path.clone().ok_or_else(no_image)?;
    Ok((
        path,
        OpenOptions {
            writable,
            partition: cur.partition,
            member: cur.member.clone(),
            volume: None,
        },
    ))
}

fn open_current(state: &State<AppState>, writable: bool) -> CmdResult<Volume> {
    let (path, opts) = current_opts(state, writable)?;
    Ok(Volume::open(&path, &opts)?)
}

fn image_current(state: &State<AppState>, writable: bool) -> CmdResult<Image> {
    let (path, opts) = current_opts(state, writable)?;
    Ok(Image::open(&path, &opts)?)
}

fn reopened(state: &State<AppState>) -> CmdResult<Opened> {
    let (path, opts) = current_opts(state, false)?;
    opened(&path, &Volume::open(&path, &opts)?)
}

fn remember(
    state: &State<AppState>,
    path: PathBuf,
    partition: Option<usize>,
    member: Option<String>,
) {
    *state.0.lock().unwrap() = Current {
        path: Some(path),
        partition,
        member,
    };
}

#[tauri::command]
fn formats() -> Vec<FloppyFormat> {
    FLOPPY_FORMATS.to_vec()
}

#[tauri::command]
fn media_formats() -> Vec<sectorzero_core::MediaFormat> {
    sectorzero_core::MEDIA_FORMATS.to_vec()
}

/// The language engine messages are translated into (the UI's language).
#[tauri::command]
fn set_language(lang: String) -> String {
    sectorzero_i18n::set_language(&lang).to_string()
}

/// `password` is for encrypted IMZ/WLZ images; it is remembered for the rest of the session.
/// For a WIL list it is the password of the image the list names, and is remembered for
/// both once the image opens. A password that does not open the image is not kept: the
/// registrations are left as they were before the call. A password error names the file
/// that needs the password.
#[tauri::command(async)]
fn open_image(
    path: String,
    partition: Option<usize>,
    member: Option<String>,
    password: Option<String>,
    state: State<AppState>,
) -> CmdResult<Opened> {
    let path = PathBuf::from(path);
    let opts = OpenOptions {
        writable: false,
        partition,
        member: member.clone(),
        volume: None,
    };
    let out = open_with_password(&path, &opts, password.as_deref())?;
    remember(&state, path, partition, member);
    Ok(out)
}

/// Open `path` with `password` (if any) registered for the file that needs it. On success
/// the password stays registered for that file and for `path` (a list carries it to its
/// other images); on any failure every registration is left as it was before.
fn open_with_password(
    path: &Path,
    opts: &OpenOptions,
    password: Option<&str>,
) -> CmdResult<Opened> {
    let member = opts.member.as_deref();
    let password = password.filter(|p| !p.is_empty());
    let mut scope = PasswordScope::default();
    if let Some(pw) = password {
        scope.set(&password_file(path, member), Some(pw));
    }
    let vol = Volume::open(path, opts).map_err(|e| password_error(e, path, member))?;
    let out = opened(path, &vol)?;
    if let Some(pw) = password {
        scope.set(path, Some(pw));
    }
    scope.keep();
    Ok(out)
}

fn spec_of(
    format: Option<&str>,
    size_mb: Option<f64>,
    geometry: Option<Geometry>,
) -> CmdResult<NewImage> {
    if let Some(g) = geometry {
        return Ok(NewImage::Custom(g));
    }
    match (format, size_mb) {
        (Some(f), _) => match (FloppyFormat::find(f), sectorzero_core::MediaFormat::find(f)) {
            (Some(f), _) => Ok(NewImage::Floppy(f)),
            (None, Some(m)) => Ok(NewImage::Media(m)),
            _ => Err(invalid(format!("Unknown format {f}"))),
        },
        (None, Some(mb)) if mb > 0.0 => Ok(NewImage::Volume {
            size_bytes: (mb * 1024.0 * 1024.0) as u64,
        }),
        _ => Err(invalid("Choose a floppy format or a disk size.".into())),
    }
}

fn container_of(name: Option<&str>) -> CmdResult<Option<ContainerKind>> {
    Ok(match name {
        None | Some("auto") => None,
        Some("raw") => Some(ContainerKind::Raw),
        Some("imz") => Some(ContainerKind::Imz),
        Some("vhd") => Some(ContainerKind::Vhd),
        Some("vhdx") => Some(ContainerKind::Vhdx),
        Some("vmdk") => Some(ContainerKind::Vmdk),
        Some("vdi") => Some(ContainerKind::Vdi),
        Some("qcow2") => Some(ContainerKind::Qcow2),
        Some("nhd") => Some(ContainerKind::Nhd),
        Some("hdi") => Some(ContainerKind::Hdi),
        Some("fdi") => Some(ContainerKind::Fdi),
        Some("cif") => Some(ContainerKind::Cif),
        Some(other) => return Err(invalid(format!("Unknown container {other}"))),
    })
}

#[derive(Deserialize)]
struct NewSpec {
    path: String,
    /// Floppy format id, or None for a hard disk image of `size_mb`.
    format: Option<String>,
    size_mb: Option<f64>,
    label: Option<String>,
    /// "none", "mbr" or "gpt".
    scheme: Option<String>,
    /// "fat" (default), "ext2" or "ext3".
    #[serde(default)]
    fs: Option<String>,
    container: Option<String>,
    dynamic: bool,
    /// Custom layout; overrides `format` and `size_mb`.
    #[serde(default)]
    geometry: Option<Geometry>,
    /// Encrypt an IMZ image with this password.
    #[serde(default)]
    password: Option<String>,
}

/// The save dialog already confirmed replacing an existing file, so this overwrites.
#[tauri::command(async)]
fn new_image(spec: NewSpec, state: State<AppState>) -> CmdResult<Opened> {
    let path = PathBuf::from(&spec.path);
    // The image is encrypted with the password registered for it; if creating fails, the
    // registration goes back to what it was.
    let mut scope = PasswordScope::default();
    scope.set(&path, spec.password.as_deref().filter(|p| !p.is_empty()));
    let opts = CreateOptions {
        label: spec.label.filter(|l| !l.trim().is_empty()),
        fs: FsKind::parse(spec.fs.as_deref().unwrap_or("fat"))
            .ok_or_else(|| Error::Invalid(format!("unknown file system {:?}", spec.fs)))?,
        container: container_of(spec.container.as_deref())?,
        scheme: match spec.scheme.as_deref() {
            Some("mbr") => PartitionScheme::Mbr,
            Some("gpt") => PartitionScheme::Gpt,
            Some("apm") => PartitionScheme::Apm,
            _ => PartitionScheme::None,
        },
        dynamic: spec.dynamic,
        overwrite: true,
    };
    Volume::create(
        &path,
        spec_of(spec.format.as_deref(), spec.size_mb, spec.geometry)?,
        &opts,
    )?;
    scope.keep();
    let vol = Volume::open(&path, &OpenOptions::default())?;
    let out = opened(&path, &vol)?;
    remember(&state, path, None, None);
    Ok(out)
}

#[tauri::command]
fn close_image(state: State<AppState>) {
    *state.0.lock().unwrap() = Current::default();
}

#[tauri::command(async)]
fn image_info(state: State<AppState>) -> CmdResult<VolumeInfo> {
    info_of(&open_current(&state, false)?)
}

#[tauri::command(async)]
fn list_dir(dir: String, state: State<AppState>) -> CmdResult<Vec<Entry>> {
    Ok(open_current(&state, false)?.list(&dir)?)
}

#[tauri::command(async)]
fn inject(
    paths: Vec<String>,
    dest: String,
    overwrite: bool,
    forks: Option<String>,
    state: State<AppState>,
) -> CmdResult<Stats> {
    let forks = fork_mode(forks.as_deref())?;
    let vol = open_current(&state, true)?;
    let mut total = Stats::default();
    for p in &paths {
        add(
            &mut total,
            vol.inject_with(Path::new(p), &dest, overwrite, forks)?,
        );
    }
    vol.close()?;
    Ok(total)
}

/// `paths` empty means everything in the image.
#[tauri::command(async)]
fn extract(
    paths: Vec<String>,
    dest: String,
    overwrite: bool,
    forks: Option<String>,
    state: State<AppState>,
) -> CmdResult<Stats> {
    let forks = fork_mode(forks.as_deref())?;
    let vol = open_current(&state, false)?;
    let paths = if paths.is_empty() {
        vec![String::new()]
    } else {
        paths
    };
    let mut total = Stats::default();
    for p in &paths {
        add(
            &mut total,
            vol.extract_with(p, Path::new(&dest), overwrite, forks)?,
        );
    }
    Ok(total)
}

/// "data" (default), "appledouble" or "macbinary".
fn fork_mode(s: Option<&str>) -> std::result::Result<ForkMode, Error> {
    ForkMode::parse(s.unwrap_or("data"))
        .ok_or_else(|| Error::Invalid(format!("unknown fork mode {s:?}")))
}

/// The UI confirms before calling, so folders are removed with their contents.
#[tauri::command(async)]
fn delete(paths: Vec<String>, state: State<AppState>) -> CmdResult<Stats> {
    let vol = open_current(&state, true)?;
    let mut total = Stats::default();
    for p in &paths {
        add(&mut total, vol.remove(p, true)?);
    }
    vol.close()?;
    Ok(total)
}

#[tauri::command(async)]
fn make_dir(path: String, state: State<AppState>) -> CmdResult<()> {
    let vol = open_current(&state, true)?;
    vol.mkdir(&path)?;
    Ok(vol.close()?)
}

#[tauri::command(async)]
fn rename(from: String, to: String, state: State<AppState>) -> CmdResult<()> {
    let vol = open_current(&state, true)?;
    vol.rename(&from, &to)?;
    Ok(vol.close()?)
}

#[tauri::command(async)]
fn set_label(label: Option<String>, state: State<AppState>) -> CmdResult<Opened> {
    image_current(&state, true)?.set_label(label.as_deref())?;
    reopened(&state)
}

#[tauri::command(async)]
fn boot_info(state: State<AppState>) -> CmdResult<BootSectorInfo> {
    Ok(image_current(&state, false)?.boot_sector_info()?)
}

#[tauri::command(async)]
fn edit_boot(edit: BootSectorEdit, state: State<AppState>) -> CmdResult<BootSectorInfo> {
    let img = image_current(&state, true)?;
    img.edit_boot_sector(&edit)?;
    Ok(img.boot_sector_info()?)
}

/// The save dialog already confirmed replacing the file.
#[tauri::command(async)]
fn export_boot(dest: String, state: State<AppState>) -> CmdResult<()> {
    std::fs::write(dest, image_current(&state, false)?.boot_sector()?)?;
    Ok(())
}

#[tauri::command(async)]
fn import_boot(src: String, state: State<AppState>) -> CmdResult<BootSectorInfo> {
    let data = std::fs::read(src)?;
    let img = image_current(&state, true)?;
    img.import_boot_sector(&data)?;
    Ok(img.boot_sector_info()?)
}

#[tauri::command(async)]
fn defrag(analyze: bool, zero_free: bool, state: State<AppState>) -> CmdResult<DefragReport> {
    let img = image_current(&state, !analyze)?;
    Ok(if analyze {
        img.analyze_fragmentation()?
    } else {
        img.defragment(zero_free)?
    })
}

#[tauri::command(async)]
fn change_format(
    format: Option<String>,
    size_mb: Option<f64>,
    geometry: Option<Geometry>,
    state: State<AppState>,
) -> CmdResult<Opened> {
    let (path, opts) = current_opts(&state, true)?;
    Volume::change_format(&path, &opts, spec_of(format.as_deref(), size_mb, geometry)?)?;
    reopened(&state)
}

/// Resize a partitioned disk (see `Volume::resize_disk`).
#[tauri::command(async)]
fn resize_disk(size_mb: f64, keep_partitions: bool, state: State<AppState>) -> CmdResult<Opened> {
    let (path, opts) = current_opts(&state, true)?;
    if !(size_mb.is_finite() && size_mb >= 2.0) {
        return Err(Error::Invalid("the disk size must be 2 MB or more".into()).into());
    }
    let size = (size_mb * 1_048_576.0) as u64 / 512 * 512;
    Volume::resize_disk(&path, &opts, size, !keep_partitions)?;
    reopened(&state)
}

/// Save a copy in another container; the save dialog already confirmed replacing `dest`.
#[tauri::command(async)]
/// `password` encrypts an IMZ copy; without one the copy is not encrypted.
fn save_as(
    dest: String,
    container: Option<String>,
    dynamic: bool,
    password: Option<String>,
    state: State<AppState>,
) -> CmdResult<ConvertReport> {
    let (path, opts) = current_opts(&state, false)?;
    let kind = container_of(container.as_deref())?;
    save_copy(
        &path,
        opts.member.as_deref(),
        Path::new(&dest),
        kind,
        dynamic,
        password.as_deref(),
    )
}

/// Convert `path` (with `member`) to `dest`, encrypted with `password` when it is an IMZ.
/// The copy is encrypted with the password registered for `dest`; until the copy is
/// written, `dest` may still be a file that is open (or the open image itself, which
/// convert refuses), so a failed save puts its registration back.
fn save_copy(
    path: &Path,
    member: Option<&str>,
    dest: &Path,
    kind: Option<ContainerKind>,
    dynamic: bool,
    password: Option<&str>,
) -> CmdResult<ConvertReport> {
    let mut scope = PasswordScope::default();
    scope.set(dest, password.filter(|p| !p.is_empty()));
    let report = convert(path, member, dest, kind, dynamic, true)?;
    scope.keep();
    Ok(report)
}

/// Encrypt the open IMZ/WLZ image, change its password, or (with none) decrypt it.
#[tauri::command(async)]
fn set_image_password(password: Option<String>, state: State<AppState>) -> CmdResult<Opened> {
    let pw = password.filter(|p| !p.is_empty());
    image_current(&state, true)?.set_password(pw.as_deref())?;
    reopened(&state)
}

#[tauri::command(async)]
fn make_iso(
    folder: String,
    dest: String,
    label: String,
    boot: Option<String>,
    efi: bool,
) -> CmdResult<IsoBuildReport> {
    let opts = IsoBuildOptions {
        volume_id: label,
        boot_image: boot.map(PathBuf::from),
        boot_platform: if efi {
            BootPlatform::Uefi
        } else {
            BootPlatform::Bios
        },
        overwrite: true,
        ..Default::default()
    };
    Ok(build_iso(Path::new(&folder), Path::new(&dest), &opts)?)
}

/// A floppy format a batch can build images in, with WinImage's number for it
/// (`PosFormat` in batch files).
#[derive(Serialize)]
struct BatchFormat {
    number: u32,
    format: FloppyFormat,
}

/// The floppy formats batch files can name, in WinImage's order.
#[tauri::command]
fn batch_formats() -> Vec<BatchFormat> {
    (0..64)
        .filter_map(|number| winimage_format(number).map(|f| BatchFormat { number, format: *f }))
        .collect()
}

/// Password registrations made for the length of one call: dropped, it puts back what
/// was registered before, exactly, unless [`PasswordScope::keep`] was called.
#[derive(Default)]
struct PasswordScope(Vec<(PathBuf, Option<String>)>);

impl PasswordScope {
    /// Register `password` for `path` (or with `None`, none), remembering the earlier one.
    fn set(&mut self, path: &Path, password: Option<&str>) {
        if !self.0.iter().any(|(p, _)| p == path) {
            self.0
                .push((path.to_path_buf(), sectorzero_core::password_for(path)));
        }
        sectorzero_core::set_password(path, password);
    }

    /// Keep the registrations made so far.
    fn keep(mut self) {
        self.0.clear();
    }
}

impl Drop for PasswordScope {
    fn drop(&mut self) {
        // Last first, so two spellings of one file end with the earliest registration.
        for (path, old) in self.0.drain(..).rev() {
            sectorzero_core::set_password(&path, old.as_deref());
        }
    }
}

/// Register the passwords the UI asked for, by file, for encrypted batch sources, for as
/// long as `scope` lives: they do not outlast the batch call, so a wrong or outdated one
/// cannot replace a registration the open image needs.
fn register_passwords(scope: &mut PasswordScope, passwords: Option<HashMap<String, String>>) {
    for (path, pw) in passwords.unwrap_or_default() {
        if !pw.is_empty() {
            scope.set(Path::new(&path), Some(&pw));
        }
    }
}

fn is_password_error(e: &Error) -> bool {
    matches!(e, Error::PasswordNeeded(_) | Error::WrongPassword)
}

/// The file whose password opening `path` (with `member`) needs: for a WIL list, the
/// image it names (a list itself is never encrypted); otherwise `path` itself.
fn password_file(path: &Path, member: Option<&str>) -> PathBuf {
    // For a list member, the batch entry names the listed file (with its first image when
    // that file is an archive); for anything else it keeps the file and names the member.
    let name = path.to_string_lossy();
    let entry = BatchFile::image_entry(&name, Some(member.unwrap_or("1")));
    if entry.image != name {
        PathBuf::from(entry.image)
    } else {
        path.to_path_buf()
    }
}

/// `e`; a password error names the file that needs the password (see [`password_file`]),
/// so the UI can ask for it and register it under that file.
fn password_error(e: Error, path: &Path, member: Option<&str>) -> CmdError {
    let named = is_password_error(&e);
    let mut err = CmdError::from(e);
    if named {
        err.path = Some(password_file(path, member).display().to_string());
    }
    err
}

/// A batch path as the engine reads it: relative paths are taken from `base`.
fn batch_path(base: &Path, s: &str) -> PathBuf {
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

/// Source entries for image files added to a batch. A list adds one entry per image, as
/// WinImage records them: a WIL by the images it names, a WLZ as the archive plus the
/// member name. A password error names the file that needs the password.
#[tauri::command(async)]
fn batch_images(
    paths: Vec<String>,
    passwords: Option<HashMap<String, String>>,
) -> CmdResult<Vec<BatchImage>> {
    let mut scope = PasswordScope::default();
    register_passwords(&mut scope, passwords);
    let mut out = Vec::new();
    for p in &paths {
        let path = PathBuf::from(p);
        let expanded = expand_sources(&[ListSource::file(&path)])
            .map_err(|e| password_error(e, &path, None))?;
        out.extend(
            expanded
                .iter()
                .map(|s| BatchFile::image_entry(p, s.member.as_deref())),
        );
    }
    Ok(out)
}

/// Read a batch file; with no path, a new batch as WinImage's batch dialog starts it.
#[tauri::command(async)]
fn load_batch(path: Option<String>) -> CmdResult<BatchFile> {
    match path {
        Some(p) => Ok(BatchFile::parse(&std::fs::read(&p)?)?),
        None => Ok(BatchFile::default()),
    }
}

/// Save a batch; the save dialog already confirmed replacing the file. Passwords are never
/// saved. `base_dir` is the folder the batch's relative paths were taken from (that of the
/// file it was loaded from or last saved to). Saved into another folder, its relative
/// paths are made absolute so they still name the same files; the batch as saved is
/// returned when that changed it.
#[tauri::command(async)]
fn save_batch(
    path: String,
    batch: BatchFile,
    base_dir: Option<String>,
) -> CmdResult<Option<BatchFile>> {
    let dest = PathBuf::from(&path);
    let new_dir = match dest.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let rebased = base_dir
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .filter(|old| !same_dir(old, &new_dir))
        .map(|old| batch.with_absolute_paths(&old))
        .filter(|b| *b != batch);
    std::fs::write(&dest, rebased.as_ref().unwrap_or(&batch).to_bytes())?;
    Ok(rebased)
}

/// Whether two paths name the same folder.
fn same_dir(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canon(a) == canon(b)
}

/// The first relative path among those `batch` uses, if any. A batch never saved has no
/// folder to take them from.
fn first_relative(batch: &BatchFile) -> Option<String> {
    let relative = |s: &str| {
        let b = s.as_bytes();
        // A drive-letter or UNC path is absolute wherever the batch runs.
        let windows_absolute = (b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/'))
            || s.starts_with("\\\\");
        !s.is_empty() && !windows_absolute && !batch_path(Path::new(""), s).is_absolute()
    };
    let mut used: Vec<&str> = Vec::new();
    match batch.source {
        1 => used.extend(batch.images.iter().map(|e| e.image.as_str())),
        2 => used.push(&batch.inject_folder),
        _ => {}
    }
    if batch.target_images {
        used.extend([batch.first_image.as_str(), batch.list.as_str()]);
    }
    if batch.target_extract {
        used.push(&batch.extract_folder);
    }
    used.into_iter().find(|s| relative(s)).map(str::to_string)
}

/// Sent to the window as "progress" (phase "batch") for each step of a batch.
#[derive(Clone, Serialize)]
struct BatchProgressEvent {
    phase: &'static str,
    #[serde(flatten)]
    progress: sectorzero_core::BatchProgress,
}

/// Open every source image of `batch` (as the engine will: lists expanded, members
/// picked), stopping at the first that needs a password, with the file that needs it.
/// Other errors are left for the engine to report.
fn check_source_passwords(batch: &BatchFile, base: &Path) -> CmdResult<()> {
    let mut seen = std::collections::HashSet::new();
    for entry in &batch.images {
        let path = batch_path(base, &entry.image);
        if !path.is_file() {
            continue;
        }
        let member = (!entry.read_fn.is_empty()
            && !entry.read_fn.eq_ignore_ascii_case(&entry.image))
        .then(|| entry.read_fn.clone());
        let sources = match expand_sources(&[ListSource {
            path: path.clone(),
            member,
        }]) {
            Ok(sources) => sources,
            Err(e) if is_password_error(&e) => return Err(password_error(e, &path, None)),
            Err(_) => continue,
        };
        for s in sources {
            // One check per file that can need a password: an archive once, a list's
            // images each.
            if !seen.insert(password_file(&s.path, s.member.as_deref())) {
                continue;
            }
            if let Err(e) = sectorzero_core::probe_member(&s.path, s.member.as_deref())
                && is_password_error(&e)
            {
                return Err(password_error(e, &s.path, s.member.as_deref()));
            }
        }
    }
    Ok(())
}

/// Run a batch (or with `dry_run`, only check it). Relative paths in it are taken from
/// `base_dir`, the batch file's folder; a batch never saved (no `base_dir`) must use
/// absolute paths, or it fails with kind `relative_path` and the first relative path.
/// `password` encrypts a `.wlz` list; `passwords` are those of encrypted source files, by
/// path, registered only while the call runs. A source that needs a password fails with
/// the path of the file that needs it.
#[tauri::command(async)]
fn run_batch(
    batch: BatchFile,
    base_dir: Option<String>,
    overwrite: bool,
    dry_run: bool,
    password: Option<String>,
    passwords: Option<HashMap<String, String>>,
    app: tauri::AppHandle,
) -> CmdResult<BatchReport> {
    let base = match base_dir.filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => {
            if let Some(rel) = first_relative(&batch) {
                // The UI words the message.
                return Err(CmdError {
                    kind: "relative_path",
                    message: rel.clone(),
                    path: Some(rel),
                });
            }
            std::env::current_dir()?
        }
    };
    let mut scope = PasswordScope::default();
    register_passwords(&mut scope, passwords);
    // The list's password goes to the engine for writing only; nothing registers it, so a
    // check, a declined overwrite or a failed run leaves the list's registration alone.
    let list_password = password.filter(|p| !p.is_empty());
    // Look for encrypted sources first, so the error can name the file.
    if batch.source == 1 {
        check_source_passwords(&batch, &base)?;
    }
    let opts = RunOptions {
        overwrite,
        dry_run,
        list_password,
    };
    Ok(sectorzero_core::run_batch(
        &batch,
        &base,
        &opts,
        &mut |progress| {
            let _ = app.emit(
                "progress",
                BatchProgressEvent {
                    phase: "batch",
                    progress,
                },
            );
        },
    )?)
}

#[tauri::command(async)]
fn export_boot_image(entry: usize, dest: String, state: State<AppState>) -> CmdResult<u64> {
    let data = open_current(&state, false)?.boot_image(entry)?;
    std::fs::write(dest, &data)?;
    Ok(data.len() as u64)
}

/// New differencing (undo) VHD over the open VHD; the save dialog confirmed replacing.
#[tauri::command(async)]
fn make_differencing(dest: String, state: State<AppState>) -> CmdResult<Opened> {
    let (parent, _) = current_opts(&state, false)?;
    let child = PathBuf::from(dest);
    create_differencing(&child, &parent, true)?;
    let vol = Volume::open(&child, &OpenOptions::default())?;
    let out = opened(&child, &vol)?;
    remember(&state, child, None, None);
    Ok(out)
}

/// The layout of an existing image or a saved 512-byte boot sector, for "same as" in the
/// New and Change format dialogs. `None` reads the open image.
#[tauri::command(async)]
fn geometry_of(path: Option<String>, state: State<AppState>) -> CmdResult<Geometry> {
    let boot = match path {
        Some(p) if std::fs::metadata(&p)?.len() == 512 => std::fs::read(&p)?,
        Some(p) => Image::open(Path::new(&p), &OpenOptions::default())?.boot_sector()?,
        None => image_current(&state, false)?.boot_sector()?,
    };
    Ok(Geometry::from_boot_sector(&boot)?)
}

/// Attributes and dates of one or more entries. Returns how many entries changed.
#[tauri::command(async)]
fn edit_entries(
    paths: Vec<String>,
    edit: EntryEdit,
    recursive: bool,
    state: State<AppState>,
) -> CmdResult<u64> {
    let img = image_current(&state, true)?;
    let mut n = 0;
    for p in &paths {
        n += img.edit_entry(p, &edit, recursive)?;
    }
    Ok(n)
}

/// `what`: "disk" (the disk inside the container), "image" (the image file as stored) or
/// "file" (one file inside the image, `path`).
#[tauri::command(async)]
fn checksum(what: String, path: Option<String>, state: State<AppState>) -> CmdResult<Checksums> {
    match what.as_str() {
        "disk" => Ok(image_current(&state, false)?.checksum_disk()?),
        "image" => {
            let (p, _) = current_opts(&state, false)?;
            Ok(checksum_file(&p)?)
        }
        "file" => {
            let path = path.ok_or_else(|| invalid("Choose a file first.".into()))?;
            Ok(open_current(&state, false)?.checksum(&path)?)
        }
        other => Err(invalid(format!("Unknown checksum target {other}"))),
    }
}

/// Write a listing of `dir` and everything under it. The save dialog confirmed replacing.
#[tauri::command(async)]
fn export_listing(
    dest: String,
    format: ListingFormat,
    dir: String,
    state: State<AppState>,
) -> CmdResult<usize> {
    let (path, _) = current_opts(&state, false)?;
    let entries = open_current(&state, false)?.walk(&dir)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let title = if dir.is_empty() {
        name
    } else {
        format!("{name} — /{dir}")
    };
    std::fs::write(dest, render_listing(&title, &entries, format))?;
    Ok(entries.len())
}

#[tauri::command(async)]
fn truncate(state: State<AppState>) -> CmdResult<TruncateReport> {
    let (path, opts) = current_opts(&state, false)?;
    if opts.partition.is_some() || opts.member.is_some() {
        return Err(invalid(
            "Only raw images holding a single volume can be truncated.".into(),
        ));
    }
    Ok(truncate_image(&path)?)
}

#[tauri::command(async)]
fn iso_replace(path: String, src: String, state: State<AppState>) -> CmdResult<()> {
    let data = std::fs::read(src)?;
    Ok(image_current(&state, true)?.iso_replace_file(&path, &data)?)
}

/// The physical drives (USB sticks, memory cards, floppy drives, disks).
#[tauri::command(async)]
fn drives() -> CmdResult<Vec<DriveInfo>> {
    Ok(list_drives()?)
}

/// Sent to the window as "progress" while a drive is read or written.
#[derive(Clone, Serialize)]
struct ProgressEvent {
    phase: String,
    done: u64,
    total: u64,
}

/// A progress callback that emits at most one event per percent.
fn emitter(app: &tauri::AppHandle) -> impl FnMut(&str, u64, u64) + '_ {
    let mut last = (String::new(), u64::MAX);
    move |phase, done, total| {
        let pct = done * 100 / total.max(1);
        if last.0 == phase && last.1 == pct {
            return;
        }
        last = (phase.to_string(), pct);
        let _ = app.emit(
            "progress",
            ProgressEvent {
                phase: phase.to_string(),
                done,
                total,
            },
        );
    }
}

/// Read a whole drive into a new image file.
#[tauri::command(async)]
fn read_drive(
    drive: String,
    dest: String,
    container: Option<String>,
    dynamic: bool,
    app: tauri::AppHandle,
) -> CmdResult<ConvertReport> {
    let mut progress = emitter(&app);
    Ok(convert_with_progress(
        Path::new(&drive),
        None,
        Path::new(&dest),
        container_of(container.as_deref())?,
        dynamic,
        true,
        &mut |done, total| progress("reading", done, total),
    )?)
}

/// Write an image onto a drive, replacing everything on it.
#[tauri::command(async)]
fn write_drive(
    image: String,
    drive: String,
    verify: bool,
    allow_fixed: bool,
    app: tauri::AppHandle,
    state: State<AppState>,
) -> CmdResult<DriveWriteReport> {
    let member = {
        let cur = state.0.lock().unwrap();
        cur.path
            .as_deref()
            .filter(|p| *p == Path::new(&image))
            .and(cur.member.clone())
    };
    let mut progress = emitter(&app);
    Ok(write_image_to_drive(
        Path::new(&image),
        &drive,
        &DriveWriteOptions {
            verify,
            allow_fixed,
            member,
        },
        &mut progress,
    )?)
}

/// Erase a whole drive: zeros, or random data and then zeros.
#[tauri::command(async)]
fn wipe_drive(
    drive: String,
    random: bool,
    verify: bool,
    allow_fixed: bool,
    app: tauri::AppHandle,
) -> CmdResult<DriveWriteReport> {
    let mut progress = emitter(&app);
    Ok(sectorzero_core::wipe_drive(
        &drive,
        &sectorzero_core::DriveWipeOptions {
            pattern: if random {
                sectorzero_core::WipePattern::Random
            } else {
                sectorzero_core::WipePattern::Zero
            },
            verify,
            allow_fixed,
        },
        &mut progress,
    )?)
}

/// Eject a removable drive's medium.
#[tauri::command(async)]
fn eject_drive(drive: String) -> CmdResult<()> {
    Ok(sectorzero_core::eject_drive(&drive)?)
}

/// Files copied out of images (for opening or dragging) go under here. The folder is
/// cleared when the app starts and when it exits.
fn temp_root() -> PathBuf {
    std::env::temp_dir().join("SectorZero")
}

fn clean_temp() {
    let _ = std::fs::remove_dir_all(temp_root());
}

/// Copy `paths` out of the image into a new folder under [`temp_root`]; returns where each
/// one landed.
fn extract_to_temp(
    kind: &str,
    paths: &[String],
    state: &State<AppState>,
) -> CmdResult<Vec<PathBuf>> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let vol = open_current(state, false)?;
    let dir = temp_root().join(format!(
        "{kind}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir)?;
    let mut out = Vec::new();
    for p in paths {
        vol.extract(p, &dir, true)?;
        let name = p.trim_end_matches('/').rsplit('/').next().unwrap_or(p);
        out.push(dir.join(name));
    }
    Ok(out)
}

/// Double-click: copy the file out and open it with its default program.
#[tauri::command(async)]
fn open_entry(path: String, state: State<AppState>) -> CmdResult<()> {
    let file = extract_to_temp("open", std::slice::from_ref(&path), &state)?.remove(0);
    tauri_plugin_opener::open_path(&file, None::<&str>).map_err(|e| invalid(e.to_string()))
}

/// Drag entries out of the window: copy them out, then start a native file drag.
/// Resolves with true when they were dropped somewhere, false when the drag was cancelled.
#[tauri::command(async)]
fn drag_out(
    paths: Vec<String>,
    window: tauri::Window,
    app: tauri::AppHandle,
    state: State<AppState>,
) -> CmdResult<bool> {
    let files = extract_to_temp("drag", &paths, &state)?;
    let (tx, rx) = std::sync::mpsc::channel::<Result<bool, String>>();
    app.run_on_main_thread(move || {
        #[cfg(target_os = "linux")]
        let handle = window.gtk_window();
        #[cfg(not(target_os = "linux"))]
        let handle = tauri::Result::Ok(window.clone());
        let done = tx.clone();
        let started = match handle {
            Ok(w) => drag::start_drag(
                &w,
                drag::DragItem::Files(files),
                drag::Image::Raw(include_bytes!("../icons/32x32.png").to_vec()),
                move |result, _| {
                    let _ = done.send(Ok(matches!(result, drag::DragResult::Dropped)));
                },
                drag::Options::default(),
            )
            .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(e) = started {
            let _ = tx.send(Err(e));
        }
    })
    .map_err(|e| invalid(e.to_string()))?;
    rx.recv()
        .map_err(|e| invalid(e.to_string()))?
        .map_err(invalid)
}

fn add(total: &mut Stats, s: Stats) {
    total.files += s.files;
    total.dirs += s.dirs;
    total.bytes += s.bytes;
}

fn main() {
    clean_temp();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            formats,
            media_formats,
            set_language,
            open_image,
            new_image,
            close_image,
            image_info,
            list_dir,
            inject,
            extract,
            delete,
            make_dir,
            rename,
            set_label,
            boot_info,
            edit_boot,
            export_boot,
            import_boot,
            defrag,
            change_format,
            resize_disk,
            save_as,
            set_image_password,
            make_iso,
            batch_formats,
            batch_images,
            load_batch,
            save_batch,
            run_batch,
            export_boot_image,
            geometry_of,
            edit_entries,
            checksum,
            export_listing,
            truncate,
            iso_replace,
            open_entry,
            drag_out,
            make_differencing,
            drives,
            read_drive,
            write_drive,
            wipe_drive,
            eject_drive,
        ])
        .build(tauri::generate_context!())
        .expect("error while starting SectorZero");
    app.run(|_, event| {
        if let tauri::RunEvent::Exit = event {
            clean_temp();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use sectorzero_core::{ListOptions, create_list, password_for, set_password};

    /// A new empty folder for one test.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sz-app-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A 1.44 MB floppy image, as an IMZ encrypted with `password` when one is given.
    fn floppy(path: &Path, password: Option<&str>) {
        let mut scope = PasswordScope::default();
        scope.set(path, password);
        let opts = CreateOptions {
            container: password.map(|_| ContainerKind::Imz),
            ..Default::default()
        };
        let format = NewImage::Floppy(FloppyFormat::find("1440").unwrap());
        Volume::create(path, format, &opts).unwrap();
    }

    fn open(path: &Path, member: Option<&str>, password: Option<&str>) -> CmdResult<Opened> {
        let opts = OpenOptions {
            member: member.map(str::to_string),
            ..Default::default()
        };
        open_with_password(path, &opts, password)
    }

    #[test]
    fn a_password_scope_puts_back_what_was_registered() {
        let dir = scratch("scope");
        let (a, b) = (dir.join("a.imz"), dir.join("b.imz"));
        set_password(&a, Some("old"));
        {
            let mut scope = PasswordScope::default();
            scope.set(&a, Some("new"));
            scope.set(&b, Some("other"));
            scope.set(&a, None);
            assert_eq!(password_for(&a), None);
            assert_eq!(password_for(&b).as_deref(), Some("other"));
        }
        assert_eq!(password_for(&a).as_deref(), Some("old"));
        assert_eq!(password_for(&b), None);
        let mut scope = PasswordScope::default();
        scope.set(&b, Some("kept"));
        scope.keep();
        assert_eq!(password_for(&b).as_deref(), Some("kept"));
        set_password(&a, None);
        set_password(&b, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// gui#0: a mistyped password for one image of a list leaves the list's password (which
    /// another image of it opens with) as it was.
    #[test]
    fn a_wrong_password_keeps_what_the_open_image_needs() {
        let dir = scratch("open");
        let (a, b, c) = (dir.join("a.imz"), dir.join("b.imz"), dir.join("c.imz"));
        floppy(&a, Some("A"));
        floppy(&b, Some("A"));
        floppy(&c, Some("C"));
        let wil = dir.join("SET.WIL");
        std::fs::write(
            &wil,
            "[Image]\r\na.imz\r\nb.imz\r\nc.imz\r\n[Comment]\r\n\r\n",
        )
        .unwrap();
        assert_eq!(password_file(&wil, Some("3")), c);

        open(&wil, None, Some("A")).unwrap();
        assert_eq!(password_for(&a).as_deref(), Some("A"));
        assert_eq!(password_for(&wil).as_deref(), Some("A"));
        // b.imz opens with the list's password.
        open(&wil, Some("2"), None).unwrap();
        let e = open(&wil, Some("3"), Some("X")).unwrap_err();
        assert_eq!(e.kind, "wrong_password");
        assert_eq!(e.path.as_deref(), Some(c.display().to_string().as_str()));
        assert_eq!(password_for(&c), None);
        assert_eq!(password_for(&wil).as_deref(), Some("A"));
        open(&wil, Some("2"), None).unwrap();
        open(&wil, Some("3"), Some("C")).unwrap();
        assert_eq!(password_for(&c).as_deref(), Some("C"));

        for f in [&a, &b, &c, &wil] {
            set_password(f, None);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A list entry naming an archive of several images needs the archive's password.
    #[test]
    fn a_list_naming_an_archive_needs_the_archive_password() {
        let dir = scratch("wlz");
        let (d1, d2) = (dir.join("d1.ima"), dir.join("d2.ima"));
        floppy(&d1, None);
        floppy(&d2, None);
        let wlz = dir.join("SET.WLZ");
        let opts = ListOptions {
            password: Some("P".into()),
            ..Default::default()
        };
        create_list(&wlz, &[ListSource::file(&d1), ListSource::file(&d2)], &opts).unwrap();
        let wil = dir.join("L.WIL");
        std::fs::write(&wil, "[Image]\r\nSET.WLZ\r\n[Comment]\r\n\r\n").unwrap();
        assert_eq!(password_file(&wil, None), wlz);
        assert_eq!(password_file(&wlz, Some("2")), wlz);
        let e = open(&wil, None, None).unwrap_err();
        assert_eq!(e.path.as_deref(), Some(wlz.display().to_string().as_str()));
        open(&wil, None, Some("P")).unwrap();
        assert_eq!(password_for(&wlz).as_deref(), Some("P"));

        for f in [&wlz, &wil] {
            set_password(f, None);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// gui#5: saving the open image over itself fails and leaves its password registered.
    #[test]
    fn a_failed_save_keeps_the_destination_password() {
        let dir = scratch("save");
        let enc = dir.join("enc.imz");
        floppy(&enc, Some("P"));
        set_password(&enc, Some("P"));
        assert!(save_copy(&enc, None, &enc, None, false, None).is_err());
        assert_eq!(password_for(&enc).as_deref(), Some("P"));
        let copy = dir.join("copy.imz");
        save_copy(&enc, None, &copy, None, false, Some("Q")).unwrap();
        assert_eq!(password_for(&copy).as_deref(), Some("Q"));
        set_password(&copy, None);
        assert_eq!(open(&copy, None, None).unwrap_err().kind, "password_needed");

        set_password(&enc, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// gui#2: the passwords a batch call is given do not outlast it.
    #[test]
    fn batch_passwords_last_only_for_the_call() {
        let dir = scratch("batch");
        let enc = dir.join("enc.imz");
        floppy(&enc, Some("P"));
        set_password(&enc, Some("P"));
        let key = enc.display().to_string();
        let wrong = HashMap::from([(key.clone(), "W".to_string())]);
        // Listing an archive's members needs no password; the wrong one is not kept.
        batch_images(vec![key.clone()], Some(wrong)).unwrap();
        assert_eq!(password_for(&enc).as_deref(), Some("P"));
        set_password(&enc, None);
        let right = HashMap::from([(key.clone(), "P".to_string())]);
        batch_images(vec![key], Some(right)).unwrap();
        assert_eq!(password_for(&enc), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
