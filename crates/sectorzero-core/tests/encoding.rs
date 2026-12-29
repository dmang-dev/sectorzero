//! The text encoding of lists, batch files and IMZ/WLZ archives: one encoding for the parts
//! of a WLZ, comments and names kept byte for byte, s0's own UTF-8 written without a BOM
//! (WinImage cannot read a list or batch file that starts with one), and bracketed lines in
//! comments.

use std::fs;
use std::path::{Path, PathBuf};

use sectorzero_core::{
    BatchFile, ContainerKind, CreateOptions, FloppyFormat, ListOptions, ListSource, NewImage,
    OpenOptions, RunOptions, TextEncoding, Volume, WinImageList, convert, create_list, probe,
    run_batch, set_password,
};

const BOM: &[u8] = b"\xEF\xBB\xBF";

/// Whether the ANSI code page is CP-1252 (always so off Windows).
fn ansi_is_cp1252() -> bool {
    #[cfg(windows)]
    {
        // SAFETY: no arguments.
        unsafe { windows_sys::Win32::Globalization::GetACP() == 1252 }
    }
    #[cfg(not(windows))]
    {
        true
    }
}

fn opts(writable: bool, member: Option<&str>) -> OpenOptions {
    OpenOptions {
        writable,
        member: member.map(str::to_string),
        ..Default::default()
    }
}

/// A 1.44 MB floppy at `path` holding `name` with `data`.
fn floppy(path: &Path, name: &str, data: &[u8]) {
    Volume::create(
        path,
        NewImage::Floppy(FloppyFormat::find("1440").unwrap()),
        &CreateOptions {
            container: Some(ContainerKind::Raw),
            ..Default::default()
        },
    )
    .unwrap();
    inject(path, None, name, data);
}

/// Write `name` with `data` into the image at `path` (`member` of an archive).
fn inject(path: &Path, member: Option<&str>, name: &str, data: &[u8]) {
    let host_dir = tempfile::tempdir().unwrap();
    let host = host_dir.path().join(name);
    fs::write(&host, data).unwrap();
    let v = Volume::open(path, &opts(true, member)).unwrap();
    v.inject(&host, "/", false).unwrap();
    v.close().unwrap();
}

fn read_file(img: &Path, member: Option<&str>, name: &str) -> Vec<u8> {
    let mut out = Vec::new();
    Volume::open(img, &opts(false, member))
        .unwrap()
        .copy_out(name, &mut out)
        .unwrap();
    out
}

fn two_floppies(dir: &Path) -> Vec<ListSource> {
    (1..=2)
        .map(|n| {
            let p = dir.join(format!("SRC{n}.IMA"));
            floppy(&p, &format!("FILE{n}.TXT"), format!("disk {n}").as_bytes());
            ListSource::file(p)
        })
        .collect()
}

/// A ZIP file's central directory (name bytes, general purpose flags), the stored data of
/// its members by name bytes (only stored members are readable here) and its comment.
struct Zip {
    entries: Vec<(Vec<u8>, u16)>,
    stored: Vec<(Vec<u8>, Vec<u8>)>,
    comment: Vec<u8>,
}

fn read_zip(path: &Path) -> Zip {
    let b = fs::read(path).unwrap();
    let u16le = |p: usize| u16::from_le_bytes([b[p], b[p + 1]]) as usize;
    let u32le = |p: usize| u32::from_le_bytes(b[p..p + 4].try_into().unwrap()) as usize;
    let eocd = (0..=b.len() - 22)
        .rev()
        .find(|&p| b[p..p + 4] == [0x50, 0x4B, 5, 6])
        .unwrap();
    let count = u16le(eocd + 10);
    let comment = b[eocd + 22..eocd + 22 + u16le(eocd + 20)].to_vec();
    let mut p = u32le(eocd + 16);
    let (mut entries, mut stored) = (Vec::new(), Vec::new());
    for _ in 0..count {
        assert_eq!(b[p..p + 4], [0x50, 0x4B, 1, 2]);
        let (n, m, k) = (u16le(p + 28), u16le(p + 30), u16le(p + 32));
        let name = b[p + 46..p + 46 + n].to_vec();
        let flags = u16le(p + 8) as u16;
        // The local header agrees on the name and the flags.
        let local = u32le(p + 42);
        assert_eq!(b[local..local + 4], [0x50, 0x4B, 3, 4]);
        assert_eq!(u16le(local + 6) as u16, flags);
        let (ln, lm) = (u16le(local + 26), u16le(local + 28));
        assert_eq!(b[local + 30..local + 30 + ln], name[..]);
        if u16le(p + 10) == 0 {
            let at = local + 30 + ln + lm;
            stored.push((name.clone(), b[at..at + u32le(p + 20)].to_vec()));
        }
        entries.push((name, flags));
        p += 46 + n + m + k;
    }
    Zip {
        entries,
        stored,
        comment,
    }
}

fn utf8_flag(flags: u16) -> bool {
    flags & 0x0800 != 0
}

/// A WLZ's list, its comment and its member names share one encoding: ANSI (names without
/// flag bit 11) when every character fits, else UTF-8 (the list without a BOM, the names
/// with bit 11). Writing an image of the archive keeps the comment and the names byte for byte,
/// also when the archive is encrypted.
#[test]
fn wlz_parts_share_one_encoding_and_edits_keep_them() {
    if !ansi_is_cp1252() {
        eprintln!("skipped: the ANSI code page is not CP-1252");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let srcs = two_floppies(base);

    for password in [None, Some("sz-test")] {
        // ANSI: 'é' and 'É' fit CP-1252.
        let wlz = base.join(format!(
            "Donn\u{E9}es{}.wlz",
            password.map_or("", |_| "-enc")
        ));
        create_list(
            &wlz,
            &srcs,
            &ListOptions {
                comment: "\u{C9}t\u{E9}".into(),
                password: password.map(str::to_string),
                ..Default::default()
            },
        )
        .unwrap();
        set_password(&wlz, password);
        let stem = wlz.file_stem().unwrap().to_string_lossy().into_owned();
        let ansi =
            |s: &str| -> Vec<u8> { s.chars().map(|c| u8::try_from(c as u32).unwrap()).collect() };
        let want_names: Vec<Vec<u8>> = [
            format!("{stem}1.IMA"),
            format!("{stem}2.IMA"),
            format!("{stem}.WIL"),
        ]
        .iter()
        .map(|n| ansi(n))
        .collect();
        let check = |z: &Zip| {
            assert_eq!(z.comment, b"\xC9t\xE9");
            let names: Vec<_> = z.entries.iter().map(|e| e.0.clone()).collect();
            assert_eq!(names, want_names);
            assert!(z.entries.iter().all(|e| !utf8_flag(e.1)));
        };
        let z = read_zip(&wlz);
        check(&z);
        let wil = &z.stored.iter().find(|s| s.0 == want_names[2]).unwrap().1;
        assert!(!wil.starts_with(BOM));
        assert!(wil.ends_with(b"[Comment]\r\n\xC9t\xE9"));
        assert!(
            wil.windows(want_names[0].len())
                .any(|w| w == want_names[0].as_slice())
        );
        let (info, _) = probe(&wlz).unwrap();
        assert_eq!(info.comment.as_deref(), Some("\u{C9}t\u{E9}"));
        assert_eq!(
            info.members,
            [format!("{stem}1.IMA"), format!("{stem}2.IMA")]
        );
        let name2 = format!("{stem}2.IMA");
        assert_eq!(read_file(&wlz, Some(&name2), "FILE2.TXT"), b"disk 2");

        // An edit rewrites the archive: the comment and every name stay as they were.
        inject(&wlz, Some("2"), "NOTE.TXT", b"note");
        check(&read_zip(&wlz));
        assert_eq!(read_file(&wlz, Some("2"), "NOTE.TXT"), b"note");
        assert_eq!(read_file(&wlz, Some("1"), "FILE1.TXT"), b"disk 1");
        assert_eq!(
            probe(&wlz).unwrap().0.comment.as_deref(),
            Some("\u{C9}t\u{E9}")
        );
        set_password(&wlz, None);
    }

    // A name CP-1252 lacks: the list is UTF-8 without a BOM, the comment UTF-8 too, and the
    // names UTF-8 with bit 11.
    let wlz = base.join("\u{414}\u{438}\u{441}\u{43A}\u{438}.wlz");
    create_list(
        &wlz,
        &srcs,
        &ListOptions {
            comment: "\u{C9}t\u{E9}".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let z = read_zip(&wlz);
    assert_eq!(z.comment, "\u{C9}t\u{E9}".as_bytes());
    assert!(z.entries.iter().all(|e| utf8_flag(e.1)));
    assert_eq!(
        z.entries[0].0,
        "\u{414}\u{438}\u{441}\u{43A}\u{438}1.IMA".as_bytes()
    );
    let wil = &z.stored.last().unwrap().1;
    assert!(wil.starts_with(b"[Image]\r\n"));
    assert!(wil.ends_with("[Comment]\r\n\u{C9}t\u{E9}".as_bytes()));
    let (info, _) = probe(&wlz).unwrap();
    assert_eq!(info.comment.as_deref(), Some("\u{C9}t\u{E9}"));
    inject(&wlz, Some("1"), "NOTE.TXT", b"note");
    let after = read_zip(&wlz);
    assert_eq!(after.comment, z.comment);
    assert_eq!(after.entries, z.entries);
}

/// A new IMZ whose member name fits the ANSI code page stores it so (no bit 11), and keeps
/// it when the image is written again.
#[test]
fn imz_member_names_are_ansi_and_kept() {
    if !ansi_is_cp1252() {
        eprintln!("skipped: the ANSI code page is not CP-1252");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let src: PathBuf = base.join("A.IMA");
    floppy(&src, "A.TXT", b"a");
    let imz = base.join("\u{C9}t\u{E9}.imz");
    convert(&src, None, &imz, Some(ContainerKind::Imz), false, false).unwrap();
    let z = read_zip(&imz);
    assert_eq!(z.entries, [(b"\xC9T\xC9.IMA".to_vec(), 0)]);
    let (info, _) = probe(&imz).unwrap();
    assert_eq!(info.member.as_deref(), Some("\u{C9}T\u{C9}.IMA"));
    assert_eq!(read_file(&imz, Some("\u{C9}T\u{C9}.IMA"), "A.TXT"), b"a");
    inject(&imz, None, "B.TXT", b"b");
    assert_eq!(read_zip(&imz).entries, z.entries);
    assert_eq!(read_file(&imz, None, "B.TXT"), b"b");
}

/// Text no ANSI code page holds makes a new list or batch file UTF-8 without a BOM (which
/// WinImage refuses in a list and lets drop a batch file's first section), and it reads
/// back as UTF-8.
#[test]
fn s0_utf8_has_no_bom() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let srcs = two_floppies(base);
    let wil = base.join("RARE.WIL");
    let comment = "\u{1F4BE} disks";
    create_list(
        &wil,
        &srcs,
        &ListOptions {
            comment: comment.into(),
            ..Default::default()
        },
    )
    .unwrap();
    let bytes = fs::read(&wil).unwrap();
    assert!(bytes.starts_with(b"[Image]\r\n"));
    let list = WinImageList::from_bytes(&bytes).unwrap();
    assert_eq!(list.comment, comment);
    assert_eq!(list.encoding, TextEncoding::Utf8);

    let b = BatchFile {
        target_comment: comment.into(),
        ..Default::default()
    };
    assert_eq!(b.encoding, TextEncoding::Ansi);
    let bytes = b.to_bytes();
    assert!(bytes.starts_with(b"[General]\r\n"));
    let back = BatchFile::parse(&bytes).unwrap();
    assert_eq!(back.target_comment, comment);
    assert_eq!(back.encoding, TextEncoding::Utf8);
    assert_eq!(back.to_bytes(), bytes);
}

/// A batch file with a BOM whose text is not UTF-8: the BOM is dropped and the rest read
/// as ANSI, so no section is lost. It is saved back as ANSI, without the BOM.
#[test]
fn bom_before_ansi_text() {
    let body: &[u8] =
        b"[General]\r\nTargFlop=FALSE\r\nTargImg=FALSE\r\nTargExtr=TRUE\r\nSource=1\r\n\
[SrcImgComment]\r\nCaf\xE9\r\n\
[TargExtr]\r\nPathExtr=OUT\r\nIncrExtr=TRUE\r\n";
    let b = BatchFile::parse(&[BOM, body].concat()).unwrap();
    assert!(!b.target_images);
    assert!(b.target_extract);
    assert_eq!(b.extract_folder, "OUT");
    assert_eq!(b.encoding, TextEncoding::Ansi);
    assert!(!b.to_bytes().starts_with(BOM));
    if ansi_is_cp1252() {
        assert_eq!(b.src_images_comment, "Caf\u{E9}");
        assert!(
            b.to_bytes()
                .windows(14)
                .any(|w| w == b"]\r\nCaf\xE9\r\n[SrcI")
        );
    }

    let wil = WinImageList::from_bytes(b"\xEF\xBB\xBF[Image]\r\nA.IMA\r\n[Comment]\r\nCaf\xE9\r\n")
        .unwrap();
    assert_eq!(wil.images, ["A.IMA"]);
    assert_eq!(wil.encoding, TextEncoding::Ansi);
    assert!(!wil.to_bytes(false).starts_with(BOM));
}

/// Section names in comments: in a batch file only the section that follows a comment in
/// WinImage's order ends it (its last line before the next comment section); in a list
/// everything after `[Comment]` is the comment.
#[test]
fn section_names_inside_comments() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let srcs = two_floppies(base);
    // Each comment holds the section that follows it, and other section names.
    let target_comment =
        "Backup\r\n[TargExtr]\r\nkeep me\r\n[General]\r\n[SrcInj]\r\n[TargImgComment]";
    let src_comment = "[SrcInj]\r\n[SrcImg]\r\nPosFormat=1";
    let b = BatchFile {
        images: vec![BatchFile::image_entry(
            &srcs[0].path.to_string_lossy(),
            None,
        )],
        first_image: "OUT1.IMA".into(),
        list: "OUT.wil".into(),
        target_comment: target_comment.into(),
        src_images_comment: src_comment.into(),
        ..Default::default()
    };
    let back = BatchFile::parse(&b.to_bytes()).unwrap();
    assert_eq!(back.target_comment, target_comment);
    assert_eq!(back.src_images_comment, src_comment);
    assert!(back.unknown_keys.is_empty() && back.unknown_sections.is_empty());
    assert_eq!(back.to_bytes(), b.to_bytes());
    let r = run_batch(&back, base, &RunOptions::default(), &mut |_| {}).unwrap();
    assert_eq!(r.list_report.unwrap().comment, target_comment);
    let list = WinImageList::from_bytes(&fs::read(base.join("OUT.wil")).unwrap()).unwrap();
    assert_eq!(list.comment, target_comment);
    assert_eq!(list.images.len(), 1);

    // A list whose comment names another image still lists one.
    let wil = base.join("L.wil");
    let comment = "see\r\n[Image]\r\nB.IMA\r\n[Comment]";
    create_list(
        &wil,
        &srcs[..1],
        &ListOptions {
            comment: comment.into(),
            ..Default::default()
        },
    )
    .unwrap();
    let list = WinImageList::from_bytes(&fs::read(&wil).unwrap()).unwrap();
    assert_eq!(list.images.len(), 1);
    assert_eq!(list.comment, comment);
    assert_eq!(probe(&wil).unwrap().0.members.len(), 1);
}
