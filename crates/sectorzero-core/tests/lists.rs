//! WinImage image lists (WIL), multi-image WLZ creation and batch files (BWZ).

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use sectorzero_core::{
    BatchFile, BatchImage, BatchKey, ContainerKind, CreateOptions, Error, FloppyFormat,
    ListOptions, ListSource, NewImage, OpenOptions, RunOptions, TextEncoding, Volume, WinImageList,
    convert, create_list, folder_name, image_name, looks_like_wil, probe, probe_member, run_batch,
    run_batch_file, set_password, winimage_format, winimage_format_number,
};

fn rw() -> OpenOptions {
    OpenOptions {
        writable: true,
        ..Default::default()
    }
}

fn member(m: &str) -> OpenOptions {
    OpenOptions {
        member: Some(m.into()),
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
    let host_dir = tempfile::tempdir().unwrap();
    let host = host_dir.path().join(name);
    fs::write(&host, data).unwrap();
    let v = Volume::open(path, &rw()).unwrap();
    v.inject(&host, "/", false).unwrap();
    v.close().unwrap();
}

fn read_file(img: &Path, opts: &OpenOptions, name: &str) -> Vec<u8> {
    let mut out = Vec::new();
    Volume::open(img, opts)
        .unwrap()
        .copy_out(name, &mut out)
        .unwrap();
    out
}

/// Three floppies `SRC1.IMA`..`SRC3.IMA` in `dir`, holding `FILEn.TXT`.
fn three_floppies(dir: &Path) -> Vec<PathBuf> {
    (1..=3)
        .map(|n| {
            let p = dir.join(format!("SRC{n}.IMA"));
            floppy(&p, &format!("FILE{n}.TXT"), format!("disk {n}").as_bytes());
            p
        })
        .collect()
}

fn sources(paths: &[PathBuf]) -> Vec<ListSource> {
    paths.iter().map(ListSource::file).collect()
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[test]
fn wil_text_in_both_layouts() {
    let list = WinImageList {
        images: vec!["P:\\set\\SET1.IMA".into(), "P:\\set\\SET2.IMA".into()],
        comment: "SectorZero comment\nsecond line".into(),
        ..Default::default()
    };
    assert_eq!(
        list.to_text(false),
        "[Image]\r\nP:\\set\\SET1.IMA\r\nP:\\set\\SET2.IMA\r\n\r\n[Comment]\r\nSectorZero comment\r\nsecond line\r\n"
    );
    assert_eq!(
        list.to_text(true),
        "[Image]\r\nP:\\set\\SET1.IMA\r\nP:\\set\\SET2.IMA\r\n\r\n\r\n[Comment]\r\nSectorZero comment\r\nsecond line"
    );
    let empty = WinImageList {
        images: vec!["A.IMA".into()],
        comment: String::new(),
        ..Default::default()
    };
    assert_eq!(
        empty.to_text(false),
        "[Image]\r\nA.IMA\r\n\r\n[Comment]\r\n\r\n"
    );
    assert_eq!(
        empty.to_text(true),
        "[Image]\r\nA.IMA\r\n\r\n\r\n[Comment]\r\n"
    );

    // Both layouts read back the same.
    let want = WinImageList {
        comment: "SectorZero comment\r\nsecond line".into(),
        ..list.clone()
    };
    assert_eq!(WinImageList::parse(&list.to_text(false)).unwrap(), want);
    assert_eq!(WinImageList::parse(&list.to_text(true)).unwrap(), want);
    assert_eq!(WinImageList::parse(&empty.to_text(false)).unwrap(), empty);
    assert_eq!(WinImageList::parse(&empty.to_text(true)).unwrap(), empty);

    // Tolerant: BOM, LF, case, blank lines, unknown sections, bracketed comment text.
    let loose = "\u{FEFF}\n[other]\nx=1\n[IMAGE]\n  a.ima  \n\nb.ima\n[comment]\nhello\n[not a section]\n\n\n";
    let l = WinImageList::parse(loose).unwrap();
    assert_eq!(l.images, ["a.ima", "b.ima"]);
    assert_eq!(l.comment, "hello\r\n[not a section]");
    assert!(matches!(
        WinImageList::parse("[Comment]\r\nno images\r\n"),
        Err(Error::Invalid(_))
    ));
    // Lines written as INI keys count as the paths they hold.
    let keyed =
        WinImageList::parse("[Image]\r\nImage1=C:\\a\\A.IMA\r\nimage2 = B.IMA\r\nx=1.ima\r\n")
            .unwrap();
    assert_eq!(keyed.images, ["C:\\a\\A.IMA", "B.IMA", "x=1.ima"]);

    assert!(looks_like_wil(b"[Image]\r\nA.IMA\r\n", 20));
    assert!(looks_like_wil(b"\xEF\xBB\xBF \r\n[image]\n", 20));
    assert!(!looks_like_wil(b"[Images]", 8));
    assert!(!looks_like_wil(b"[Image]\r\n", 2 * 1024 * 1024));
    assert!(!looks_like_wil(b"\xEB\x3C\x90MSDOS5.0", 1_474_560));
}

#[test]
fn naming_rules() {
    let n = |f: &str, i| image_name(Path::new(f), i).to_string_lossy().into_owned();
    assert_eq!(n("SET1.IMA", 0), "SET1.IMA");
    assert_eq!(n("SET1.IMA", 2), "SET3.IMA");
    assert_eq!(n("SET08.IMA", 1), "SET09.IMA");
    assert_eq!(n("SET08.IMA", 2), "SET10.IMA");
    assert_eq!(n("SET9.IMA", 1), "SET10.IMA");
    assert_eq!(n("ABC.IMA", 0), "ABC.IMA");
    assert_eq!(n("ABC.IMA", 1), "ABC2.IMA");
    assert_eq!(n("ABC.IMA", 2), "ABC3.IMA");
    assert_eq!(n("noext", 1), "noext2");
    assert_eq!(
        image_name(Path::new("out/INJ1.IMA"), 2),
        Path::new("out/INJ3.IMA")
    );
    let f = |f: &str, i| folder_name(Path::new(f), i);
    assert_eq!(f("x/DISK1", 2), Path::new("x/DISK3"));
    assert_eq!(f("x/OUT", 2), Path::new("x/OUT"));
    assert_eq!(f("x/D09", 1), Path::new("x/D10"));
}

#[test]
fn opening_a_wil_list() {
    let tmp = tempfile::tempdir().unwrap();
    let srcs = three_floppies(tmp.path());
    let wil = tmp.path().join("SET.WIL");
    let r = create_list(
        &wil,
        &sources(&srcs),
        &ListOptions {
            comment: "line one\nline two".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r.kind, ContainerKind::Wil);
    assert!(r.images_written.is_empty());
    let text = fs::read_to_string(&wil).unwrap();
    assert!(text.starts_with("[Image]\r\n"));
    assert!(text.ends_with("[Comment]\r\nline one\r\nline two\r\n"));
    for (entry, src) in r.members.iter().zip(&srcs) {
        assert!(Path::new(entry).is_absolute(), "{entry}");
        assert!(!entry.starts_with("\\\\?\\"), "{entry}");
        assert_eq!(Path::new(entry).file_name(), src.file_name());
    }

    let (info, _) = probe(&wil).unwrap();
    assert_eq!(info.kind, ContainerKind::Wil);
    assert_eq!(info.variant, "raw");
    assert_eq!(info.members, r.members);
    assert_eq!(info.member.as_deref(), Some(r.members[0].as_str()));
    assert_eq!(info.comment.as_deref(), Some("line one\r\nline two"));

    assert_eq!(
        read_file(&wil, &OpenOptions::default(), "FILE1.TXT"),
        b"disk 1"
    );
    assert_eq!(read_file(&wil, &member("2"), "FILE2.TXT"), b"disk 2");
    assert_eq!(read_file(&wil, &member("src3.ima"), "FILE3.TXT"), b"disk 3");
    assert_eq!(
        read_file(&wil, &member(&r.members[1]), "FILE2.TXT"),
        b"disk 2"
    );
    assert!(matches!(
        Volume::open(&wil, &member("4")),
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        Volume::open(&wil, &member("NOPE.IMA")),
        Err(Error::NotFound(_))
    ));

    // Writes go to the listed image.
    let host = tmp.path().join("NEW.TXT");
    fs::write(&host, b"written through the list").unwrap();
    let v = Volume::open(
        &wil,
        &OpenOptions {
            writable: true,
            member: Some("2".into()),
            ..Default::default()
        },
    )
    .unwrap();
    v.inject(&host, "/", false).unwrap();
    v.close().unwrap();
    assert_eq!(
        read_file(&srcs[1], &OpenOptions::default(), "NEW.TXT"),
        b"written through the list"
    );

    // Relative entries resolve against the list's folder.
    fs::create_dir(tmp.path().join("sub")).unwrap();
    fs::copy(&srcs[0], tmp.path().join("sub").join("R1.IMA")).unwrap();
    let rel = tmp.path().join("REL.WIL");
    fs::write(
        &rel,
        "[Image]\r\nsub\\R1.IMA\r\nSRC2.IMA\r\n\r\n[Comment]\r\n\r\n",
    )
    .unwrap();
    assert_eq!(
        read_file(&rel, &OpenOptions::default(), "FILE1.TXT"),
        b"disk 1"
    );
    assert_eq!(read_file(&rel, &member("2"), "FILE2.TXT"), b"disk 2");
    assert_eq!(probe(&rel).unwrap().0.comment, None);

    // A moved set: the entries point elsewhere, the images sit next to the list.
    let moved = tmp.path().join("MOVED.WIL");
    fs::write(
        &moved,
        "[Image]\r\nQ:\\gone\\SRC1.IMA\r\n/gone/too/SRC3.IMA\r\n\r\n[Comment]\r\n\r\n",
    )
    .unwrap();
    assert_eq!(
        read_file(&moved, &OpenOptions::default(), "FILE1.TXT"),
        b"disk 1"
    );
    assert_eq!(read_file(&moved, &member("2"), "FILE3.TXT"), b"disk 3");

    // A missing image is named.
    let missing = tmp.path().join("MISSING.WIL");
    fs::write(&missing, "[Image]\r\nQ:\\gone\\NOWHERE.IMA\r\n").unwrap();
    match probe(&missing) {
        Err(Error::NotFound(m)) => assert!(m.contains("NOWHERE.IMA"), "{m}"),
        other => panic!("{:?}", other.map(|_| ())),
    }

    // A list naming a list is refused.
    let nested = tmp.path().join("NESTED.WIL");
    fs::write(&nested, "[Image]\r\nSET.WIL\r\n").unwrap();
    assert!(matches!(probe(&nested), Err(Error::Invalid(_))));

    // --member on a plain image is still refused.
    assert!(matches!(
        Volume::open(&srcs[0], &member("1")),
        Err(Error::Invalid(_))
    ));
    // Lists are not disk images to create or rebuild.
    assert!(!ContainerKind::Wil.can_create());
    assert_eq!(
        ContainerKind::from_path(Path::new("a.WIL")),
        ContainerKind::Wil
    );
}

/// A ZIP local header: (name, flags, method, extra, data).
type Record = (String, u16, u16, Vec<u8>, Vec<u8>);

/// A ZIP central directory record: (name, made by, version needed, flags, method,
/// external attributes, local header offset, extra).
type Central = (String, u16, u16, u16, u16, u32, u32, Vec<u8>);

fn local_records(bytes: &[u8]) -> Vec<Record> {
    zip_records(bytes).0
}

/// The local headers and central directory records of a ZIP file.
fn zip_records(bytes: &[u8]) -> (Vec<Record>, Vec<Central>) {
    let u16le = |p: usize| u16::from_le_bytes([bytes[p], bytes[p + 1]]);
    let u32le = |p: usize| u32::from_le_bytes(bytes[p..p + 4].try_into().unwrap());
    let mut out = Vec::new();
    let mut p = 0;
    while bytes[p..p + 4] == [0x50, 0x4B, 3, 4] {
        assert_eq!(u16le(p + 4), 10, "version needed");
        let (flags, method) = (u16le(p + 6), u16le(p + 8));
        let csize = u32le(p + 18) as usize;
        let (n, m) = (u16le(p + 26) as usize, u16le(p + 28) as usize);
        let name = String::from_utf8(bytes[p + 30..p + 30 + n].to_vec()).unwrap();
        let extra = bytes[p + 30 + n..p + 30 + n + m].to_vec();
        let data = bytes[p + 30 + n + m..p + 30 + n + m + csize].to_vec();
        out.push((name, flags, method, extra, data));
        p += 30 + n + m + csize;
    }
    // Central directory: made by 0x000A, external attributes 0x20.
    let mut central = Vec::new();
    while bytes[p..p + 4] == [0x50, 0x4B, 1, 2] {
        assert_eq!(u16le(p + 4), 10);
        assert_eq!(u32le(p + 38), 0x20);
        let (n, m, k) = (
            u16le(p + 28) as usize,
            u16le(p + 30) as usize,
            u16le(p + 32) as usize,
        );
        central.push((
            String::from_utf8(bytes[p + 46..p + 46 + n].to_vec()).unwrap(),
            u16le(p + 4),
            u16le(p + 6),
            u16le(p + 8),
            u16le(p + 10),
            u32le(p + 38),
            u32le(p + 42),
            bytes[p + 46 + n..p + 46 + n + m].to_vec(),
        ));
        p += 46 + n + m + k;
    }
    assert_eq!(bytes[p..p + 4], [0x50, 0x4B, 5, 6]);
    (out, central)
}

#[test]
fn creating_a_wlz_list() {
    let tmp = tempfile::tempdir().unwrap();
    let srcs = three_floppies(tmp.path());
    let wlz = tmp.path().join("SET.WLZ");
    let r = create_list(
        &wlz,
        &sources(&srcs),
        &ListOptions {
            comment: "SectorZero comment\nsecond line".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r.kind, ContainerKind::Wlz);
    assert_eq!(r.members, ["SET1.IMA", "SET2.IMA", "SET3.IMA"]);
    assert!(!r.encrypted);
    let bytes = fs::read(&wlz).unwrap();
    assert!(bytes.ends_with(b"SectorZero comment\r\nsecond line"));
    let recs = local_records(&bytes);
    assert_eq!(recs.len(), 4);
    for (i, (name, flags, method, extra, _)) in recs[..3].iter().enumerate() {
        assert_eq!(name, &format!("SET{}.IMA", i + 1));
        assert_eq!((*flags, *method), (0, 8));
        let mut want = vec![0x57, 0x49, 8, 0, 1, 0, 0, 0];
        want.extend_from_slice(&1_474_560u32.to_le_bytes());
        assert_eq!(extra, &want);
    }
    let (name, flags, method, extra, data) = &recs[3];
    assert_eq!((name.as_str(), *flags, *method), ("SET.WIL", 0, 0));
    assert!(extra.is_empty());
    assert_eq!(
        data.as_slice(),
        b"[Image]\r\nSET1.IMA\r\nSET2.IMA\r\nSET3.IMA\r\n\r\n\r\n[Comment]\r\nSectorZero comment\r\nsecond line"
    );

    // The zip crate reads it, and the images are the sources.
    let mut zip = zip::ZipArchive::new(fs::File::open(&wlz).unwrap()).unwrap();
    assert_eq!(zip.comment(), b"SectorZero comment\r\nsecond line");
    for (i, src) in srcs.iter().enumerate() {
        let mut got = Vec::new();
        zip.by_index(i).unwrap().read_to_end(&mut got).unwrap();
        assert_eq!(got, fs::read(src).unwrap());
    }
    let (info, _) = probe(&wlz).unwrap();
    assert_eq!(info.kind, ContainerKind::Wlz);
    assert_eq!(info.members, ["SET1.IMA", "SET2.IMA", "SET3.IMA"]);
    assert_eq!(read_file(&wlz, &member("SET3.IMA"), "FILE3.TXT"), b"disk 3");

    // Existing lists are kept unless overwrite.
    let before = fs::read(&wlz).unwrap();
    assert!(matches!(
        create_list(&wlz, &sources(&srcs[..1]), &ListOptions::default()),
        Err(Error::Exists(_))
    ));
    assert_eq!(fs::read(&wlz).unwrap(), before);

    // A list as a source adds all its images; member names from the first image name.
    let abc = tmp.path().join("ABC.WLZ");
    let r = create_list(
        &abc,
        &[ListSource::file(&wlz)],
        &ListOptions {
            images: Some("ABC.IMA".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r.members, ["ABC.IMA", "ABC2.IMA", "ABC3.IMA"]);
    assert_eq!(r.comment, "");
    let recs = local_records(&fs::read(&abc).unwrap());
    assert_eq!(recs[3].0, "ABC.WIL");
    assert_eq!(
        recs[3].4.as_slice(),
        b"[Image]\r\nABC.IMA\r\nABC2.IMA\r\nABC3.IMA\r\n\r\n\r\n[Comment]\r\n"
    );
    assert_eq!(read_file(&abc, &member("2"), "FILE2.TXT"), b"disk 2");

    // Only .wil and .wlz lists.
    assert!(matches!(
        create_list(
            &tmp.path().join("x.zip"),
            &sources(&srcs),
            &ListOptions::default()
        ),
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        names_in(tmp.path()),
        ["ABC.WLZ", "SET.WLZ", "SRC1.IMA", "SRC2.IMA", "SRC3.IMA"]
    );
}

#[test]
fn encrypted_wlz_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let srcs = three_floppies(tmp.path());
    let wlz = tmp.path().join("ENC.WLZ");
    let r = create_list(
        &wlz,
        &sources(&srcs),
        &ListOptions {
            password: Some("sz-test".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r.encrypted);
    // The password that encrypts is not registered for the file.
    assert!(matches!(probe(&wlz), Err(Error::PasswordNeeded(_))));
    set_password(&wlz, Some("sz-test"));
    let recs = local_records(&fs::read(&wlz).unwrap());
    for (_, flags, method, extra, _) in &recs[..3] {
        assert_eq!((*flags, *method), (1, 8));
        assert_eq!(extra.len(), 24);
        assert_eq!(&extra[12..14], b"SI");
    }
    // The list stays readable.
    assert_eq!(recs[3].1, 0);
    assert!(recs[3].4.starts_with(b"[Image]\r\nENC1.IMA\r\n"));

    let (info, _) = probe(&wlz).unwrap();
    assert!(info.encrypted);
    assert_eq!(read_file(&wlz, &member("3"), "FILE3.TXT"), b"disk 3");
    set_password(&wlz, None);
    assert!(matches!(probe(&wlz), Err(Error::PasswordNeeded(_))));
    set_password(&wlz, Some("wrong"));
    assert!(matches!(probe(&wlz), Err(Error::WrongPassword)));
    set_password(&wlz, Some("sz-test"));
    assert_eq!(read_file(&wlz, &member("2"), "FILE2.TXT"), b"disk 2");
    set_password(&wlz, None);

    // A batch target in a folder that does not exist yet.
    let nested = tmp.path().join("new").join("deeper").join("SET.WLZ");
    let batch = BatchFile {
        first_image: nested
            .with_file_name("SET1.IMA")
            .to_string_lossy()
            .into_owned(),
        list: nested.to_string_lossy().into_owned(),
        wlz: true,
        ..image_batch(&srcs)
    };
    let opts = RunOptions {
        list_password: Some("sz-test".into()),
        ..Default::default()
    };
    let r = run_batch(&batch, tmp.path(), &opts, &mut |_| {}).unwrap();
    assert!(r.list_report.unwrap().encrypted);
    assert!(matches!(probe(&nested), Err(Error::PasswordNeeded(_))));
    set_password(&nested, Some("sz-test"));
    assert!(probe(&nested).unwrap().0.encrypted);
    set_password(&nested, None);

    // Encrypted again in place with a new password: the sources are the old list, opened
    // with its own password, which the new one does not shadow.
    set_password(&wlz, Some("sz-test"));
    create_list(
        &wlz,
        &[ListSource::file(&wlz)],
        &ListOptions {
            overwrite: true,
            password: Some("new-pw".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(probe(&wlz), Err(Error::WrongPassword)));
    set_password(&wlz, Some("new-pw"));
    assert_eq!(read_file(&wlz, &member("3"), "FILE3.TXT"), b"disk 3");
    // And by a batch: the source's password is registered, the new one is the option.
    let batch = BatchFile {
        images: vec![BatchFile::image_entry(&wlz.to_string_lossy(), None)],
        first_image: wlz
            .with_file_name("ENC1.IMA")
            .to_string_lossy()
            .into_owned(),
        list: wlz.to_string_lossy().into_owned(),
        wlz: true,
        ..image_batch(&srcs)
    };
    let opts = RunOptions {
        overwrite: true,
        list_password: Some("third".into()),
        ..Default::default()
    };
    let r = run_batch(&batch, tmp.path(), &opts, &mut |_| {}).unwrap();
    assert_eq!(r.list_report.unwrap().members.len(), 3);
    assert!(matches!(probe(&wlz), Err(Error::WrongPassword)));
    set_password(&wlz, Some("third"));
    assert_eq!(read_file(&wlz, &member("2"), "FILE2.TXT"), b"disk 2");
    set_password(&wlz, None);
}

#[test]
fn creating_a_wil_list_with_copies() {
    let tmp = tempfile::tempdir().unwrap();
    let srcs = three_floppies(tmp.path());
    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();
    let wlz = tmp.path().join("SET.WLZ");
    create_list(&wlz, &sources(&srcs), &ListOptions::default()).unwrap();

    // Images inside an archive cannot be listed where they are.
    let wil = out.join("COPY.WIL");
    assert!(matches!(
        create_list(&wil, &[ListSource::file(&wlz)], &ListOptions::default()),
        Err(Error::Invalid(_))
    ));
    assert!(names_in(&out).is_empty());

    // With a first image name they are copied next to the list.
    let r = create_list(
        &wil,
        &[ListSource::file(&wlz)],
        &ListOptions {
            images: Some("DISK1.IMA".into()),
            comment: "copied".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        names_in(&out),
        ["COPY.WIL", "DISK1.IMA", "DISK2.IMA", "DISK3.IMA"]
    );
    assert_eq!(r.images_written.len(), 3);
    for (i, src) in srcs.iter().enumerate() {
        assert_eq!(
            fs::read(out.join(format!("DISK{}.IMA", i + 1))).unwrap(),
            fs::read(src).unwrap()
        );
    }
    assert_eq!(read_file(&wil, &member("3"), "FILE3.TXT"), b"disk 3");
    let list = WinImageList::parse(&fs::read_to_string(&wil).unwrap()).unwrap();
    assert_eq!(list.comment, "copied");

    // Existing copies are refused before anything is written.
    fs::remove_file(out.join("DISK1.IMA")).unwrap();
    fs::remove_file(&wil).unwrap();
    let opts = ListOptions {
        images: Some("DISK1.IMA".into()),
        ..Default::default()
    };
    assert!(matches!(
        create_list(&wil, &[ListSource::file(&wlz)], &opts),
        Err(Error::Exists(_))
    ));
    assert_eq!(names_in(&out), ["DISK2.IMA", "DISK3.IMA"]);
    create_list(
        &wil,
        &[ListSource::file(&wlz)],
        &ListOptions {
            overwrite: true,
            ..opts
        },
    )
    .unwrap();
    assert_eq!(
        names_in(&out),
        ["COPY.WIL", "DISK1.IMA", "DISK2.IMA", "DISK3.IMA"]
    );
}

const B1: &str = "[General]\r\nTargFlop=FALSE\r\nTargImg=TRUE\r\nTargExtr=FALSE\r\nSource=1\r\n\
[SrcFlop]\r\nNbFlop=1\r\nbFlopUnit=4294967295\r\n\
[SrcImg]\r\nPosFormat=6\r\nIncrDir=FALSE\r\nNbImage=2\r\n\
PosRead1=0\r\nListImage1=P:\\IN\\DISK1.IMA\r\nListReadFN1=P:\\IN\\DISK1.IMA\r\n\
PosRead2=22552\r\nListImage2=P:\\out\\SET.WLZ\r\nListReadFN2=SET2.IMA\r\n\
[SrcImgComment]\r\n\r\n\
[SrcInj]\r\nPosFormat=6\r\nPathSrcInj=\r\nIncrDir=FALSE\r\nNbMaxIncr=0\r\n\
[TargImg]\r\nFnList=P:\\out\\wil\\SET1.WIL\r\nFnIma=P:\\out\\wil\\SET1.IMA\r\nWlz=FALSE\r\n\
[TargImgComment]\r\nSectorZero comment\r\nsecond line\r\n\
[TargExtr]\r\nPathExtr=C:\\Users\\X~1\\AppData\\Local\\Temp\\\r\nIncrExtr=TRUE\r\n\
[TargFlop]\r\nNbFlop=1\r\nbFlopUnit=4294967295\r\nFormFlop=FALSE\r\n";

const B4: &str = "[General]\r\nTargFlop=FALSE\r\nTargImg=TRUE\r\nTargExtr=TRUE\r\nSource=2\r\n\
[SrcFlop]\r\nNbFlop=1\r\nbFlopUnit=4294967295\r\n\
[SrcImg]\r\nPosFormat=6\r\nIncrDir=FALSE\r\nNbImage=0\r\n\
[SrcImgComment]\r\nsource comment\r\n\
[SrcInj]\r\nPosFormat=12\r\nPathSrcInj=P:\\in\\folders\\disk1\r\nIncrDir=TRUE\r\nNbMaxIncr=3\r\n\
[TargImg]\r\nFnList=\r\nFnIma=P:\\out\\inject\\INJ1.IMA\r\nWlz=TRUE\r\n\
[TargImgComment]\r\n\r\n\
[TargExtr]\r\nPathExtr=P:\\out\\names\\OUT\r\nIncrExtr=FALSE\r\n\
[TargFlop]\r\nNbFlop=1\r\nbFlopUnit=4294967295\r\nFormFlop=FALSE\r\n";

#[test]
fn batch_files_round_trip() {
    for text in [B1, B4] {
        let b = BatchFile::parse(text.as_bytes()).unwrap();
        assert_eq!(String::from_utf8(b.to_bytes()).unwrap(), text);
        // LF line ends read the same.
        assert_eq!(
            BatchFile::parse(text.replace("\r\n", "\n").as_bytes()).unwrap(),
            b
        );
    }
    let b = BatchFile::parse(B1.as_bytes()).unwrap();
    assert_eq!(b.source, 1);
    assert!(b.target_images && !b.target_extract && !b.target_floppy && !b.wlz);
    assert_eq!(
        b.images,
        [
            BatchImage {
                pos_read: 0,
                image: "P:\\IN\\DISK1.IMA".into(),
                read_fn: "P:\\IN\\DISK1.IMA".into()
            },
            BatchImage {
                pos_read: 22552,
                image: "P:\\out\\SET.WLZ".into(),
                read_fn: "SET2.IMA".into()
            }
        ]
    );
    assert_eq!(b.target_comment, "SectorZero comment\r\nsecond line");
    assert_eq!(b.src_images_comment, "");
    assert_eq!(b.src_floppy_unit, u32::MAX);
    assert_eq!(b.extract_folder, "C:\\Users\\X~1\\AppData\\Local\\Temp\\");
    let b4 = BatchFile::parse(B4.as_bytes()).unwrap();
    assert_eq!((b4.source, b4.inject_format, b4.inject_max), (2, 12, 3));
    assert!(b4.inject_increment && b4.wlz && !b4.extract_increment);
    assert_eq!(b4.src_images_comment, "source comment");

    // The default is a complete file that reads back the same.
    let d = BatchFile::default();
    let bytes = d.to_bytes();
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert!(text.starts_with(
        "[General]\r\nTargFlop=FALSE\r\nTargImg=TRUE\r\nTargExtr=FALSE\r\nSource=1\r\n"
    ));
    assert!(text.contains("[SrcImgComment]\r\n\r\n[SrcInj]\r\nPosFormat=6\r\nPathSrcInj=\r\n"));
    assert!(text.ends_with("[TargFlop]\r\nNbFlop=1\r\nbFlopUnit=4294967295\r\nFormFlop=FALSE\r\n"));
    assert_eq!(BatchFile::parse(&bytes).unwrap(), d);

    // Missing keys take the defaults; NbImage gives way to the entries present; unknown
    // keys and sections survive.
    let odd = "[general]\nsource=2\nNewKey=5\n[SrcImg]\nNbImage=7\nListImage2=b.ima\nListImage1=a.ima\nListReadFN1=a.ima\nflag\n[Future]\nwhatever = 1\n";
    let b = BatchFile::parse(odd.as_bytes()).unwrap();
    assert_eq!(b.source, 2);
    assert!(b.target_images);
    assert_eq!(b.inject_format, 6);
    assert_eq!(b.images.len(), 2);
    assert_eq!(b.images[0].image, "a.ima");
    assert_eq!(b.images[1].read_fn, "");
    assert_eq!(
        b.unknown_keys,
        [
            BatchKey {
                section: "General".into(),
                key: "NewKey".into(),
                value: Some("5".into())
            },
            BatchKey {
                section: "SrcImg".into(),
                key: "flag".into(),
                value: None
            }
        ]
    );
    let text = String::from_utf8(b.to_bytes()).unwrap();
    assert!(text.contains("Source=2\r\nNewKey=5\r\n[SrcFlop]"));
    assert!(text.contains("NbImage=2\r\n"));
    assert!(text.contains("ListReadFN2=\r\nflag\r\n[SrcImgComment]"));
    assert!(text.ends_with("FormFlop=FALSE\r\n[Future]\r\nwhatever = 1\r\n"));
    assert_eq!(BatchFile::parse(text.as_bytes()).unwrap(), b);

    assert!(matches!(
        BatchFile::parse(b"[General]\r\nSource=abc\r\n"),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn winimage_format_numbers() {
    let ids: Vec<&str> = (0..13).map(|n| winimage_format(n).unwrap().id).collect();
    assert_eq!(
        ids,
        [
            "160", "180", "320", "360", "720", "1200", "1440", "2880", "dmf2048", "dmf1024",
            "1680", "1720", "820"
        ]
    );
    assert!(winimage_format(13).is_none());
    for n in 0..13 {
        assert_eq!(winimage_format_number(winimage_format(n).unwrap()), Some(n));
    }
    assert_eq!(winimage_format(12).unwrap().size_bytes(), 839_680);
}

fn image_batch(images: &[PathBuf]) -> BatchFile {
    BatchFile {
        images: images
            .iter()
            .map(|p| BatchFile::image_entry(&p.to_string_lossy(), None))
            .collect(),
        ..Default::default()
    }
}

#[test]
fn batches_like_winimage_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let srcs = three_floppies(base);
    let run = |b: &BatchFile| {
        let mut steps = 0;
        let r = run_batch(b, base, &RunOptions::default(), &mut |_| steps += 1).unwrap();
        assert!(steps > 0);
        r
    };

    // B1: images to separate files and a standalone list (relative names from the base;
    // the run makes the missing folder).
    let b1 = BatchFile {
        first_image: "wil/SET1.IMA".into(),
        list: "wil/SET1.WIL".into(),
        target_comment: "SectorZero comment\r\nsecond line".into(),
        ..image_batch(&srcs)
    };
    let r = run(&b1);
    assert!(!r.dry_run);
    assert_eq!(
        names_in(&base.join("wil")),
        ["SET1.IMA", "SET1.WIL", "SET2.IMA", "SET3.IMA"]
    );
    for (i, s) in srcs.iter().enumerate() {
        assert_eq!(
            fs::read(base.join(format!("wil/SET{}.IMA", i + 1))).unwrap(),
            fs::read(s).unwrap()
        );
    }
    let list =
        WinImageList::parse(&fs::read_to_string(base.join("wil/SET1.WIL")).unwrap()).unwrap();
    assert_eq!(list.images.len(), 3);
    assert!(list.images[2].ends_with("SET3.IMA") && Path::new(&list.images[2]).is_absolute());
    assert_eq!(list.comment, "SectorZero comment\r\nsecond line");

    // B2: the same into a WLZ list only, again into a folder the run makes.
    let b2 = BatchFile {
        first_image: "wlz/SET1.IMA".into(),
        list: "wlz/SET.WLZ".into(),
        wlz: true,
        ..b1.clone()
    };
    let r = run(&b2);
    assert_eq!(names_in(&base.join("wlz")), ["SET.WLZ"]);
    assert_eq!(
        r.list_report.unwrap().members,
        ["SET1.IMA", "SET2.IMA", "SET3.IMA"]
    );
    assert_eq!(r.disks[1].member.as_deref(), Some("SET2.IMA"));
    let wlz = base.join("wlz/SET.WLZ");
    assert_eq!(
        probe(&wlz).unwrap().0.comment.as_deref(),
        Some("SectorZero comment\r\nsecond line")
    );

    // B3: members of the WLZ extracted to numbered folders.
    let b3 = BatchFile {
        target_images: false,
        target_extract: true,
        extract_folder: "extract/DISK1".into(),
        images: (1..=3)
            .map(|n| BatchFile::image_entry("wlz/SET.WLZ", Some(&format!("SET{n}.IMA"))))
            .collect(),
        ..Default::default()
    };
    let r = run(&b3);
    assert_eq!(names_in(&base.join("extract")), ["DISK1", "DISK2", "DISK3"]);
    for n in 1..=3 {
        assert_eq!(
            fs::read(base.join(format!("extract/DISK{n}/FILE{n}.TXT"))).unwrap(),
            format!("disk {n}").as_bytes()
        );
    }
    assert_eq!(r.disks[2].extracted.as_ref().unwrap().files, 1);
    // Again: the files exist now.
    assert!(matches!(
        run_batch(&b3, base, &RunOptions::default(), &mut |_| {}),
        Err(Error::Exists(_))
    ));
    run_batch(
        &b3,
        base,
        &RunOptions {
            overwrite: true,
            dry_run: false,
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();

    // B7: a WLZ named without a number, plus extraction into one shared folder.
    fs::create_dir(base.join("names")).unwrap();
    let b7 = BatchFile {
        target_images: true,
        target_extract: true,
        first_image: "names/ABC.IMA".into(),
        list: "names/ABC.WLZ".into(),
        wlz: true,
        extract_folder: "names/OUT".into(),
        extract_increment: true,
        ..b3.clone()
    };
    run(&b7);
    assert_eq!(names_in(&base.join("names")), ["ABC.WLZ", "OUT"]);
    assert_eq!(
        names_in(&base.join("names/OUT")),
        ["FILE1.TXT", "FILE2.TXT", "FILE3.TXT"]
    );
    assert_eq!(
        probe(&base.join("names/ABC.WLZ")).unwrap().0.members,
        ["ABC.IMA", "ABC2.IMA", "ABC3.IMA"]
    );

    // Saved and run from a file: paths relative to the file's folder.
    fs::create_dir(base.join("fromfile")).unwrap();
    let cfg = base.join("job.bwz");
    let saved = BatchFile {
        first_image: "fromfile/F1.IMA".into(),
        list: String::new(),
        ..b1.clone()
    };
    fs::write(&cfg, saved.to_bytes()).unwrap();
    run_batch_file(&cfg, &RunOptions::default(), &mut |_| {}).unwrap();
    assert_eq!(
        names_in(&base.join("fromfile")),
        ["F1.IMA", "F2.IMA", "F3.IMA"]
    );
}

#[test]
fn injecting_folders_into_new_images() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    for n in 1..=4 {
        let d = base.join(format!("folders/disk{n}"));
        fs::create_dir_all(d.join("SUB")).unwrap();
        fs::write(d.join(format!("FILE{n}.TXT")), format!("folder {n}")).unwrap();
        fs::write(d.join("SUB/DEEP.BIN"), vec![n as u8; 3000]).unwrap();
    }
    fs::create_dir(base.join("inject")).unwrap();
    // B4: three folders (the limit), 1.44 MB images and a list with no comment.
    let b4 = BatchFile {
        source: 2,
        inject_folder: "folders/disk1".into(),
        inject_increment: true,
        inject_max: 3,
        inject_format: 6,
        first_image: "inject/INJ1.IMA".into(),
        list: "inject/INJ1.wil".into(),
        ..Default::default()
    };
    let r = run_batch(&b4, base, &RunOptions::default(), &mut |_| {}).unwrap();
    assert_eq!(r.disks.len(), 3);
    assert_eq!(
        names_in(&base.join("inject")),
        ["INJ1.IMA", "INJ1.wil", "INJ2.IMA", "INJ3.IMA"]
    );
    for n in 1..=3 {
        let img = base.join(format!("inject/INJ{n}.IMA"));
        assert_eq!(fs::metadata(&img).unwrap().len(), 1_474_560);
        assert_eq!(
            read_file(&img, &OpenOptions::default(), &format!("FILE{n}.TXT")),
            format!("folder {n}").as_bytes()
        );
        assert_eq!(
            read_file(&img, &OpenOptions::default(), "SUB/DEEP.BIN"),
            vec![n as u8; 3000]
        );
    }
    let text = fs::read_to_string(base.join("inject/INJ1.wil")).unwrap();
    assert!(
        text.ends_with("INJ3.IMA\r\n\r\n[Comment]\r\n\r\n"),
        "{text}"
    );

    // No limit: all four folders; the 820 KB format; straight to extraction.
    let all = BatchFile {
        inject_max: 0,
        inject_format: 12,
        target_images: false,
        target_extract: true,
        extract_folder: "out/D1".into(),
        ..b4.clone()
    };
    let r = run_batch(&all, base, &RunOptions::default(), &mut |_| {}).unwrap();
    assert_eq!(r.disks.len(), 4);
    assert_eq!(
        fs::read(base.join("out/D4/FILE4.TXT")).unwrap(),
        b"folder 4"
    );

    // Unknown format numbers and folders too big for the floppy are refused.
    let bad = BatchFile {
        inject_format: 99,
        ..all.clone()
    };
    assert!(matches!(
        run_batch(&bad, base, &RunOptions::default(), &mut |_| {}),
        Err(Error::Invalid(_))
    ));
    let big = base.join("big1");
    fs::create_dir(&big).unwrap();
    fs::write(big.join("HUGE.BIN"), vec![7u8; 200_000]).unwrap();
    let too_big = BatchFile {
        inject_folder: "big1".into(),
        inject_format: 0,
        extract_folder: "never".into(),
        ..all
    };
    match run_batch(&too_big, base, &RunOptions::default(), &mut |_| {}) {
        Err(Error::Invalid(m)) => assert!(m.contains("big1"), "{m}"),
        other => panic!("{:?}", other.map(|_| ())),
    }
    assert!(!base.join("never").exists());
}

#[test]
fn batches_that_must_not_write() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let srcs = three_floppies(base);
    let before = names_in(base);

    // Floppy drives are refused up front.
    for b in [
        BatchFile {
            source: 0,
            ..image_batch(&srcs)
        },
        BatchFile {
            target_floppy: true,
            first_image: "X1.IMA".into(),
            ..image_batch(&srcs)
        },
    ] {
        assert!(matches!(
            run_batch(&b, base, &RunOptions::default(), &mut |_| {}),
            Err(Error::Unsupported(_))
        ));
    }
    // Nothing to do.
    let none = BatchFile {
        target_images: false,
        ..image_batch(&srcs)
    };
    assert!(matches!(
        run_batch(&none, base, &RunOptions::default(), &mut |_| {}),
        Err(Error::Invalid(_))
    ));

    // A dry run checks and reports but writes nothing.
    let b = BatchFile {
        first_image: "OUT1.IMA".into(),
        list: "OUT.WLZ".into(),
        wlz: true,
        target_extract: true,
        extract_folder: "X1".into(),
        ..image_batch(&srcs)
    };
    let r = run_batch(
        &b,
        base,
        &RunOptions {
            overwrite: false,
            dry_run: true,
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    assert!(r.dry_run);
    assert_eq!(r.disks.len(), 3);
    assert_eq!(r.disks[2].member.as_deref(), Some("OUT3.IMA"));
    assert_eq!(
        r.disks[2].extract_folder.as_deref(),
        Some(base.join("X3").as_path())
    );
    assert_eq!(r.list.as_deref(), Some(base.join("OUT.WLZ").as_path()));
    assert_eq!(names_in(base), before);

    // One existing output stops the whole batch before anything is written.
    let sep = BatchFile {
        first_image: "OUT1.IMA".into(),
        list: "OUT.WIL".into(),
        ..image_batch(&srcs)
    };
    fs::write(base.join("OUT3.IMA"), b"keep me").unwrap();
    assert!(matches!(
        run_batch(&sep, base, &RunOptions::default(), &mut |_| {}),
        Err(Error::Exists(_))
    ));
    assert_eq!(fs::read(base.join("OUT3.IMA")).unwrap(), b"keep me");
    assert!(!base.join("OUT1.IMA").exists() && !base.join("OUT.WIL").exists());

    // A missing source is found before writing.
    let missing = BatchFile {
        first_image: "NEW1.IMA".into(),
        ..image_batch(&[srcs[0].clone(), base.join("GONE.IMA")])
    };
    match run_batch(&missing, base, &RunOptions::default(), &mut |_| {}) {
        Err(Error::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::NotFound),
        other => panic!("{:?}", other.map(|_| ())),
    }
    assert!(!base.join("NEW1.IMA").exists());
}

fn dry() -> RunOptions {
    RunOptions {
        overwrite: false,
        dry_run: true,
        ..Default::default()
    }
}

fn force() -> RunOptions {
    RunOptions {
        overwrite: true,
        dry_run: false,
        ..Default::default()
    }
}

#[test]
fn copies_never_replace_the_images_a_list_names() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let srcs: Vec<PathBuf> = (1..=3)
        .map(|n| {
            let p = base.join(format!("SET{n}.IMA"));
            floppy(&p, &format!("FILE{n}.TXT"), format!("disk {n}").as_bytes());
            p
        })
        .collect();
    let wil = base.join("SET.WIL");
    create_list(&wil, &sources(&srcs), &ListOptions::default()).unwrap();
    let before: Vec<Vec<u8>> = srcs.iter().map(|p| fs::read(p).unwrap()).collect();
    let unchanged = || {
        for (p, b) in srcs.iter().zip(&before) {
            assert_eq!(&fs::read(p).unwrap(), b, "{}", p.display());
        }
    };

    // s0 convert SET.WIL SET1.IMA --force
    assert!(matches!(
        convert(&wil, None, &srcs[0], None, false, true),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        convert(&wil, Some("2"), &srcs[1], None, false, true),
        Err(Error::Invalid(_))
    ));
    if cfg!(windows) {
        assert!(matches!(
            convert(&wil, None, &base.join("set1.ima"), None, false, true),
            Err(Error::Invalid(_))
        ));
    }
    unchanged();

    // s0 list NEW.WIL SET.WIL --images SET1.IMA --force
    let new = base.join("NEW.WIL");
    let r = create_list(
        &new,
        &[ListSource::file(&wil)],
        &ListOptions {
            images: Some("SET1.IMA".into()),
            overwrite: true,
            ..Default::default()
        },
    );
    match r {
        Err(Error::Invalid(m)) => assert!(m.contains("replace one of the sources"), "{m}"),
        other => panic!("{:?}", other.map(|_| ())),
    }
    assert!(!new.exists());
    unchanged();

    // s0 batch --images SET.WIL --to-images SET1.IMA --force
    let b = BatchFile {
        first_image: srcs[0].to_string_lossy().into_owned(),
        ..image_batch(std::slice::from_ref(&wil))
    };
    for opts in [dry(), force()] {
        match run_batch(&b, base, &opts, &mut |_| {}) {
            Err(Error::Invalid(m)) => assert!(m.contains("replace one of the sources"), "{m}"),
            other => panic!("{:?}", other.map(|_| ())),
        }
    }
    unchanged();

    // Copying an image through the list somewhere else is fine.
    let other = base.join("OTHER.IMA");
    convert(&wil, Some("2"), &other, None, false, false).unwrap();
    assert_eq!(fs::read(&other).unwrap(), before[1]);
}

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

#[test]
fn ansi_batch_and_list_files() {
    if !ansi_is_cp1252() {
        eprintln!("ansi_batch_and_list_files: the ANSI code page is not CP-1252, skipped");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    // A batch as WinImage saves it on a Western system: CP-1252 'É' (C9), '’' (92), 'é'
    // (E9) and '€' (80).
    let bytes: &[u8] =
        b"[General]\r\nTargFlop=FALSE\r\nTargImg=TRUE\r\nTargExtr=FALSE\r\nSource=1\r\n\
[SrcFlop]\r\nNbFlop=1\r\nbFlopUnit=4294967295\r\n\
[SrcImg]\r\nPosFormat=6\r\nIncrDir=FALSE\r\nNbImage=1\r\n\
PosRead1=0\r\nListImage1=D\xC9\x92.IMA\r\nListReadFN1=D\xC9\x92.IMA\r\n\
[SrcImgComment]\r\n\r\n\
[SrcInj]\r\nPosFormat=6\r\nPathSrcInj=\r\nIncrDir=FALSE\r\nNbMaxIncr=0\r\n\
[TargImg]\r\nFnList=L\xC9.WIL\r\nFnIma=OUT1.IMA\r\nWlz=FALSE\r\n\
[TargImgComment]\r\nCaf\xE9 \x80\r\n\
[TargExtr]\r\nPathExtr=\r\nIncrExtr=TRUE\r\n\
[TargFlop]\r\nNbFlop=1\r\nbFlopUnit=4294967295\r\nFormFlop=FALSE\r\n";
    let b = BatchFile::parse(bytes).unwrap();
    assert_eq!(b.encoding, TextEncoding::Ansi);
    assert_eq!(b.images[0].image, "D\u{C9}\u{2019}.IMA");
    assert_eq!(b.list, "L\u{C9}.WIL");
    assert_eq!(b.target_comment, "Caf\u{E9} \u{20AC}");
    assert_eq!(b.to_bytes(), bytes);

    // The path resolves, and the list written is ANSI too.
    floppy(&base.join("D\u{C9}\u{2019}.IMA"), "A.TXT", b"ansi");
    run_batch(&b, base, &RunOptions::default(), &mut |_| {}).unwrap();
    assert!(base.join("OUT1.IMA").is_file());
    let list = fs::read(base.join("L\u{C9}.WIL")).unwrap();
    assert!(list.ends_with(b"[Comment]\r\nCaf\xE9 \x80\r\n"), "{list:?}");
    assert_eq!(
        WinImageList::from_bytes(&list).unwrap().comment,
        "Caf\u{E9} \u{20AC}"
    );

    // A UTF-8 batch is saved back as UTF-8, with or without a BOM.
    let utf8 = B1.replace("SectorZero comment", "Caf\u{E9} \u{2019}");
    let u = BatchFile::parse(utf8.as_bytes()).unwrap();
    assert_eq!(u.encoding, TextEncoding::Utf8);
    assert_eq!(u.to_bytes(), utf8.as_bytes());
    let bom = [b"\xEF\xBB\xBF".as_slice(), utf8.as_bytes()].concat();
    let u = BatchFile::parse(&bom).unwrap();
    assert_eq!(u.encoding, TextEncoding::Utf8Bom);
    assert_eq!(u.to_bytes(), bom);

    // A new list with 'É' is ANSI; text the code page lacks makes it UTF-8.
    let srcs = three_floppies(base);
    let wil = base.join("NEW.WIL");
    create_list(
        &wil,
        &sources(&srcs),
        &ListOptions {
            comment: "\u{C9}t\u{E9}".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(fs::read(&wil).unwrap().ends_with(b"\xC9t\xE9\r\n"));
    let wlz = base.join("NEW.WLZ");
    create_list(
        &wlz,
        &sources(&srcs),
        &ListOptions {
            comment: "\u{C9}t\u{E9}".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let wlz_bytes = fs::read(&wlz).unwrap();
    assert!(wlz_bytes.ends_with(b"\xC9t\xE9"));
    assert!(local_records(&wlz_bytes)[3].4.ends_with(b"\xC9t\xE9"));
    assert_eq!(
        probe(&wlz).unwrap().0.comment.as_deref(),
        Some("\u{C9}t\u{E9}")
    );
    let ru = base.join("RU.WIL");
    create_list(
        &ru,
        &sources(&srcs),
        &ListOptions {
            comment: "\u{414}\u{438}\u{441}\u{43A}".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        fs::read(&ru)
            .unwrap()
            .ends_with("\u{414}\u{438}\u{441}\u{43A}\r\n".as_bytes())
    );
}

#[test]
fn batches_check_everything_before_writing() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let srcs = three_floppies(base);
    let before = names_in(base);
    let refused = |b: &BatchFile| {
        let mut errs = Vec::new();
        for opts in [dry(), RunOptions::default()] {
            match run_batch(b, base, &opts, &mut |_| {}) {
                Ok(_) => panic!("accepted"),
                Err(e) => errs.push(e),
            }
            assert_eq!(names_in(base), before);
        }
        errs
    };

    // Images named .wil in a WLZ list, with extraction: the dry run sees it, the real run
    // writes nothing.
    let b = BatchFile {
        first_image: "X.WIL".into(),
        list: "OUT.WLZ".into(),
        wlz: true,
        target_extract: true,
        extract_folder: "E1".into(),
        ..image_batch(&srcs[..2])
    };
    for e in refused(&b) {
        match e {
            Error::Invalid(m) => assert!(m.contains("cannot be named .wil"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    // A CIF image set from a floppy.
    let c = BatchFile {
        first_image: "out/OUT1.cif".into(),
        target_extract: true,
        extract_folder: "ex/D1".into(),
        ..image_batch(&srcs[..1])
    };
    for e in refused(&c) {
        assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
    }

    // Separate images named .wil, and a comment too long for a WLZ.
    let w = BatchFile {
        first_image: "X1.WIL".into(),
        target_extract: true,
        extract_folder: "E1".into(),
        ..image_batch(&srcs[..1])
    };
    for e in refused(&w) {
        assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
    }
    let long = BatchFile {
        first_image: "OUT1.IMA".into(),
        list: "OUT.WLZ".into(),
        wlz: true,
        target_comment: "x".repeat(70_000),
        ..image_batch(&srcs[..1])
    };
    for e in refused(&long) {
        assert!(matches!(e, Error::Invalid(_)), "{e:?}");
    }

    // A step that fails while writing takes back what the batch wrote before it.
    fs::write(base.join("E2"), b"in the way").unwrap();
    let w = BatchFile {
        first_image: "w/sub/OUT1.IMA".into(),
        list: "w/sub/OUT.WIL".into(),
        target_extract: true,
        extract_folder: "E1".into(),
        ..image_batch(&srcs[..2])
    };
    assert!(run_batch(&w, base, &RunOptions::default(), &mut |_| {}).is_err());
    assert!(!base.join("w").exists());
    assert!(!base.join("E1").exists());
    assert_eq!(fs::read(base.join("E2")).unwrap(), b"in the way");
}

#[test]
fn shared_extraction_folder_collisions() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let p1 = base.join("P1.IMA");
    let p2 = base.join("P2.IMA");
    floppy(&p1, "SAME.TXT", b"one");
    floppy(&p2, "SAME.TXT", b"two");
    let b = BatchFile {
        target_images: false,
        target_extract: true,
        extract_folder: "shared".into(),
        extract_increment: false,
        ..image_batch(&[p1, p2])
    };
    for opts in [dry(), RunOptions::default()] {
        match run_batch(&b, base, &opts, &mut |_| {}) {
            Err(Error::Invalid(m)) => {
                assert!(m.contains("SAME.TXT is on disk 1 and disk 2"), "{m}")
            }
            other => panic!("{:?}", other.map(|_| ())),
        }
    }
    assert!(!base.join("shared").exists());
    // With overwrite the later disk wins.
    run_batch(&b, base, &force(), &mut |_| {}).unwrap();
    assert_eq!(fs::read(base.join("shared/SAME.TXT")).unwrap(), b"two");
}

#[test]
fn lists_make_missing_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let srcs = three_floppies(base);
    let r = create_list(
        &base.join("lists/c.wil"),
        &sources(&srcs),
        &ListOptions {
            images: Some(base.join("copies/C1.IMA")),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r.images_written.len(), 3);
    assert_eq!(
        names_in(&base.join("copies")),
        ["C1.IMA", "C2.IMA", "C3.IMA"]
    );
    assert_eq!(names_in(&base.join("lists")), ["c.wil"]);
    let r = create_list(
        &base.join("new/d.wil"),
        &sources(&srcs),
        &ListOptions::default(),
    )
    .unwrap();
    assert_eq!(r.members.len(), 3);

    // A folder that cannot be made is named, and nothing is left behind.
    fs::write(base.join("blocked"), b"a file").unwrap();
    let before = names_in(base);
    match create_list(
        &base.join("e.wil"),
        &sources(&srcs),
        &ListOptions {
            images: Some(base.join("blocked/sub/E1.IMA")),
            ..Default::default()
        },
    ) {
        Err(e) => assert!(e.to_string().contains("blocked"), "{e}"),
        Ok(_) => panic!("accepted"),
    }
    assert_eq!(names_in(base), before);
}

#[test]
fn comments_with_bracketed_lines() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let srcs = three_floppies(base);
    let comment = "Backup set\r\n[Disk 1]\r\nend";
    let b = BatchFile {
        first_image: "OUT1.IMA".into(),
        list: "OUT.wil".into(),
        target_comment: comment.into(),
        src_images_comment: "[x]".into(),
        ..image_batch(&srcs[..1])
    };
    let back = BatchFile::parse(&b.to_bytes()).unwrap();
    assert_eq!(back, b);
    assert!(back.unknown_sections.is_empty());
    assert_eq!(back.to_bytes(), b.to_bytes());
    let r = run_batch(&back, base, &RunOptions::default(), &mut |_| {}).unwrap();
    assert_eq!(r.list_report.unwrap().comment, comment);
    let list = WinImageList::from_bytes(&fs::read(base.join("OUT.wil")).unwrap()).unwrap();
    assert_eq!(list.comment, comment);
}

#[test]
fn batch_entries_like_winimage_records_them() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let srcs = three_floppies(base);
    let wlz = base.join("SET.WLZ");
    create_list(&wlz, &sources(&srcs), &ListOptions::default()).unwrap();
    let (_, central) = zip_records(&fs::read(&wlz).unwrap());
    let w = wlz.to_string_lossy().into_owned();
    for n in 1..=3 {
        let e = BatchFile::image_entry(&w, Some(&format!("SET{n}.IMA")));
        assert_eq!(e.image, w);
        assert_eq!(e.read_fn, format!("SET{n}.IMA"));
        assert_eq!(e.pos_read, u64::from(central[n - 1].6));
    }
    assert_eq!(BatchFile::image_entry(&w, Some("SET1.IMA")).pos_read, 0);
    assert!(BatchFile::image_entry(&w, Some("SET2.IMA")).pos_read > 0);
    assert_eq!(
        BatchFile::image_entry(&w, Some("3")).pos_read,
        u64::from(central[2].6)
    );

    // An image picked from a WIL list is recorded as the image itself.
    let wil = base.join("SET.WIL");
    create_list(&wil, &sources(&srcs), &ListOptions::default()).unwrap();
    let src2 = std::path::absolute(&srcs[1])
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let plain = BatchImage {
        pos_read: 0,
        image: src2.clone(),
        read_fn: src2.clone(),
    };
    assert_eq!(
        BatchFile::image_entry(&wil.to_string_lossy(), Some("2")),
        plain
    );
    // Also for a list written as INI keys.
    let keyed = base.join("KEYED.WIL");
    fs::write(&keyed, format!("[Image]\r\nImage1={src2}\r\n")).unwrap();
    assert_eq!(
        BatchFile::image_entry(&keyed.to_string_lossy(), Some("1")),
        plain
    );
    assert_eq!(
        read_file(&keyed, &OpenOptions::default(), "FILE2.TXT"),
        b"disk 2"
    );
    // A plain file.
    assert_eq!(BatchFile::image_entry(&src2, None), plain);
}

#[test]
fn probing_one_image_of_an_archive_or_list() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let srcs = three_floppies(base);
    let zero = base.join("ZERO.IMG");
    fs::write(&zero, vec![0u8; 737_280]).unwrap();
    let wlz = base.join("Z.WLZ");
    create_list(
        &wlz,
        &[ListSource::file(&srcs[0]), ListSource::file(&zero)],
        &ListOptions::default(),
    )
    .unwrap();
    // A blank image still probes: its layout is unknown.
    let (info, layout) = probe_member(&wlz, Some("2")).unwrap();
    assert_eq!(info.kind, ContainerKind::Wlz);
    assert_eq!(info.member.as_deref(), Some("Z2.IMA"));
    assert_eq!(info.virtual_size, 737_280);
    assert!(matches!(layout, sectorzero_core::Layout::Unknown));
    let (first, _) = probe_member(&wlz, None).unwrap();
    assert_eq!(first.member.as_deref(), Some("Z1.IMA"));
    let wil = base.join("Z.WIL");
    create_list(
        &wil,
        &[ListSource::file(&srcs[0]), ListSource::file(&zero)],
        &ListOptions::default(),
    )
    .unwrap();
    assert!(matches!(
        probe_member(&wil, Some("ZERO.IMG")).unwrap().1,
        sectorzero_core::Layout::Unknown
    ));
    assert!(matches!(
        probe_member(&wlz, Some("9")),
        Err(Error::NotFound(_))
    ));
}

#[test]
fn batch_paths_made_absolute_for_saving_elsewhere() {
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("sub");
    fs::create_dir(&sub).unwrap();
    let srcs = three_floppies(&sub);
    let b = BatchFile {
        images: vec![
            BatchFile::image_entry("SRC1.IMA", None),
            BatchImage {
                pos_read: 7,
                image: "SET.WLZ".into(),
                read_fn: "SET2.IMA".into(),
            },
            BatchFile::image_entry(&srcs[2].to_string_lossy(), None),
        ],
        first_image: "out/OUT1.IMA".into(),
        list: "out/OUT.WIL".into(),
        extract_folder: "x/D1".into(),
        target_extract: true,
        ..Default::default()
    };
    let a = b.with_absolute_paths(&sub);
    let abs = |p: &str| std::path::absolute(sub.join(p)).unwrap();
    assert_eq!(Path::new(&a.images[0].image), abs("SRC1.IMA"));
    assert_eq!(a.images[0].read_fn, a.images[0].image);
    assert_eq!(Path::new(&a.images[1].image), abs("SET.WLZ"));
    assert_eq!(
        (a.images[1].pos_read, a.images[1].read_fn.as_str()),
        (7, "SET2.IMA")
    );
    assert_eq!(a.images[2], b.images[2]);
    assert_eq!(Path::new(&a.first_image), abs("out/OUT1.IMA"));
    assert_eq!(Path::new(&a.list), abs("out/OUT.WIL"));
    assert_eq!(Path::new(&a.extract_folder), abs("x/D1"));
    assert_eq!(a.inject_folder, "");
    // Saved in another folder, it runs the same.
    let other = tmp.path().join("elsewhere");
    fs::create_dir(&other).unwrap();
    let cfg = other.join("job.bwz");
    let only_plain = BatchFile {
        images: vec![a.images[0].clone()],
        ..a.clone()
    };
    fs::write(&cfg, only_plain.to_bytes()).unwrap();
    run_batch_file(&cfg, &RunOptions::default(), &mut |_| {}).unwrap();
    assert!(sub.join("out/OUT1.IMA").is_file());
    assert!(sub.join("x/D1/FILE1.TXT").is_file());
}

#[test]
fn password_of_a_list_opens_the_image_it_names() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let imz = base.join("E.IMZ");
    set_password(&imz, Some("sz-test"));
    Volume::create(
        &imz,
        NewImage::Floppy(FloppyFormat::find("1440").unwrap()),
        &CreateOptions::default(),
    )
    .unwrap();
    set_password(&imz, None);
    let wil = base.join("L.WIL");
    fs::write(&wil, format!("[Image]\r\n{}\r\n", imz.display())).unwrap();

    assert!(matches!(probe(&wil), Err(Error::PasswordNeeded(_))));
    set_password(&wil, Some("wrong"));
    assert!(matches!(probe(&wil), Err(Error::WrongPassword)));
    // Asked again: the wrong one was not kept for the image.
    set_password(&wil, Some("sz-test"));
    let (info, _) = probe(&wil).unwrap();
    assert_eq!(info.kind, ContainerKind::Wil);
    assert!(info.encrypted);
    // The image's own password comes first.
    set_password(&imz, Some("sz-test"));
    set_password(&wil, Some("wrong"));
    probe(&wil).unwrap();
    set_password(&imz, None);
    set_password(&wil, None);
    assert!(matches!(probe(&wil), Err(Error::PasswordNeeded(_))));
}

#[cfg(windows)]
#[test]
fn a_failed_wlz_swap_leaves_no_temporary_file() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let srcs = three_floppies(base);
    let wlz = base.join("SET.WLZ");
    create_list(&wlz, &sources(&srcs[..1]), &ListOptions::default()).unwrap();
    let mut perms = fs::metadata(&wlz).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&wlz, perms.clone()).unwrap();
    let r = create_list(
        &wlz,
        &sources(&srcs[..1]),
        &ListOptions {
            overwrite: true,
            ..Default::default()
        },
    );
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    fs::set_permissions(&wlz, perms).unwrap();
    assert!(r.is_err());
    assert!(!base.join("SET.WLZ.s0-tmp").exists());
}

/// WinImage-made samples: run with `--ignored` and SZ_WINIMAGE_KIT set to
/// winimage-kit\output. Nothing is written into the kit.
#[test]
#[ignore = "needs SZ_WINIMAGE_KIT=<winimage-kit output folder>"]
fn winimage_samples() {
    let kit = std::env::var_os("SZ_WINIMAGE_KIT")
        .map(PathBuf::from)
        .expect("set SZ_WINIMAGE_KIT to the winimage-kit output folder to run this test");
    let mut seen = 0;
    for e in fs::read_dir(kit.join("bwz")).unwrap() {
        let p = e.unwrap().path();
        if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("bwz")) {
            continue;
        }
        let bytes = fs::read(&p).unwrap();
        let b = BatchFile::parse(&bytes).unwrap();
        assert_eq!(b.to_bytes(), bytes, "{}", p.display());
        assert!(b.unknown_keys.is_empty() && b.unknown_sections.is_empty());
        assert!(winimage_format(b.inject_format).is_some());
        seen += 1;
    }
    assert!(seen >= 13, "{seen} batch files");

    // Lists.
    for (wil, n, comment) in [
        ("wil/SET1.WIL", 3, "SectorZero comment\r\nsecond line"),
        ("inject/INJ1.wil", 3, ""),
    ] {
        let p = kit.join(wil);
        let bytes = fs::read(&p).unwrap();
        assert!(looks_like_wil(&bytes, bytes.len() as u64));
        let list = WinImageList::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
        assert_eq!(list.images.len(), n);
        assert_eq!(list.comment, comment);
        assert_eq!(list.to_text(false).as_bytes(), bytes.as_slice(), "{wil}");
        let read = WinImageList::from_bytes(&bytes).unwrap();
        assert_eq!(read.to_bytes(false), bytes, "{wil}");
        let (info, _) = probe(&p).unwrap();
        assert_eq!(info.kind, ContainerKind::Wil);
        assert_eq!(info.members, list.images);
        for m in 1..=n {
            Volume::open(&p, &member(&m.to_string())).unwrap();
        }
    }

    // WLZ lists, plain and encrypted, and the list inside each.
    for (wlz, pw) in [
        ("wlz/SET.WLZ", None),
        ("wlz/SET-ENC.WLZ", Some("sz-test")),
        ("names/ABC.WLZ", None),
    ] {
        let p = kit.join(wlz);
        set_password(&p, pw);
        let (info, _) = probe(&p).unwrap();
        assert_eq!(info.kind, ContainerKind::Wlz);
        assert_eq!(info.members.len(), 3);
        assert_eq!(info.encrypted, pw.is_some());
        for m in 1..=3 {
            Volume::open(&p, &member(&m.to_string())).unwrap();
        }
        let mut zip = zip::ZipArchive::new(fs::File::open(&p).unwrap()).unwrap();
        let wil_name = format!("{}.WIL", p.file_stem().unwrap().to_string_lossy());
        let mut text = String::new();
        zip.by_name(&wil_name)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        let list = WinImageList::parse(&text).unwrap();
        assert_eq!(list.images, info.members);
        assert_eq!(list.to_text(true), text, "{wlz}");
        set_password(&p, None);
    }

    // Batch entries for the members of SET.WLZ record WinImage's PosRead (b3, b7).
    let set = kit.join("wlz/SET.WLZ");
    for name in ["b3-wlz-to-extract.bwz", "b7-names-and-two-targets.bwz"] {
        let b = BatchFile::parse(&fs::read(kit.join("bwz").join(name)).unwrap()).unwrap();
        let pos: Vec<u64> = b.images.iter().map(|e| e.pos_read).collect();
        assert_eq!(pos, [0, 22552, 65594], "{name}");
        for e in &b.images {
            let ours = BatchFile::image_entry(&set.to_string_lossy(), Some(&e.read_fn));
            assert_eq!((ours.pos_read, &ours.read_fn), (e.pos_read, &e.read_fn));
        }
    }

    // Making SET.WLZ again from its own images gives the same members, list and comment.
    let tmp = tempfile::tempdir().unwrap();
    let again = tmp.path().join("SET.WLZ");
    let r = create_list(
        &again,
        &[ListSource::file(kit.join("wlz/SET.WLZ"))],
        &ListOptions {
            comment: "SectorZero comment\r\nsecond line".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r.members, ["SET1.IMA", "SET2.IMA", "SET3.IMA"]);
    let (ours, our_central) = zip_records(&fs::read(&again).unwrap());
    let (theirs, their_central) = zip_records(&fs::read(kit.join("wlz/SET.WLZ")).unwrap());
    assert_eq!(ours.len(), theirs.len());
    for (a, b) in ours.iter().zip(&theirs) {
        assert_eq!((&a.0, a.1, a.2, &a.3), (&b.0, b.1, b.2, &b.3));
    }
    assert_eq!(ours[3].4, theirs[3].4);
    // The central directory too: name, made by, version needed, flags, method, external
    // attributes and extra field (offsets differ with the compressed sizes).
    assert_eq!(our_central.len(), their_central.len());
    for (a, b) in our_central.iter().zip(&their_central) {
        assert_eq!(
            (&a.0, a.1, a.2, a.3, a.4, a.5, &a.7),
            (&b.0, b.1, b.2, b.3, b.4, b.5, &b.7)
        );
    }
    assert!(
        fs::read(&again)
            .unwrap()
            .ends_with(b"SectorZero comment\r\nsecond line")
    );
}
