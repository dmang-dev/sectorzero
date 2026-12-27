//! Batches, lists and conversions never destroy what they read, and a run that fails puts
//! back what it replaced.

use std::fs;
use std::path::{Path, PathBuf};

use sectorzero_core::{
    BatchFile, BatchStep, ContainerKind, CreateOptions, Error, FloppyFormat, IsoBuildOptions,
    ListOptions, ListSource, NewImage, OpenOptions, RunOptions, Volume, build_iso, convert,
    create_differencing, create_list, expand_sources, image_name, probe, run_batch, set_password,
};

fn rw() -> OpenOptions {
    OpenOptions {
        writable: true,
        ..Default::default()
    }
}

/// A 1.44 MB floppy at `path` holding the host files and folders in `items` (a name, and
/// `Some(data)` for a file or `None` for a folder holding `inner.txt`).
fn floppy_with(path: &Path, items: &[(&str, Option<&[u8]>)]) {
    Volume::create(
        path,
        NewImage::Floppy(FloppyFormat::find("1440").unwrap()),
        &CreateOptions {
            container: Some(ContainerKind::Raw),
            overwrite: true,
            ..Default::default()
        },
    )
    .unwrap();
    let host_dir = tempfile::tempdir().unwrap();
    let v = Volume::open(path, &rw()).unwrap();
    for (name, data) in items {
        let host = host_dir.path().join(name);
        match data {
            Some(d) => fs::write(&host, d).unwrap(),
            None => {
                fs::create_dir(&host).unwrap();
                fs::write(host.join("inner.txt"), b"inner").unwrap();
            }
        }
        v.inject(&host, "/", false).unwrap();
    }
    v.close().unwrap();
}

fn floppy(path: &Path, name: &str, data: &[u8]) {
    floppy_with(path, &[(name, Some(data))]);
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// Every file under `dir` with a hash of its bytes, to tell that nothing changed.
fn snapshot(dir: &Path) -> Vec<(PathBuf, u64)> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.push((p.clone(), 0));
                todo.push(p);
            } else {
                let mut h = DefaultHasher::new();
                fs::read(&p).unwrap().hash(&mut h);
                out.push((p, h.finish() | 1));
            }
        }
    }
    out.sort();
    out
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn image_batch(images: &[&Path]) -> BatchFile {
    BatchFile {
        images: images
            .iter()
            .map(|p| BatchFile::image_entry(&s(p), None))
            .collect(),
        ..Default::default()
    }
}

/// A batch writing the image set `first` from `images`.
fn set_batch(images: &[&Path], first: &Path) -> BatchFile {
    BatchFile {
        first_image: s(first),
        ..image_batch(images)
    }
}

/// A batch extracting `images` into `folder` (numbered folders when `increment`).
fn extract_batch(images: &[&Path], folder: &Path, increment: bool) -> BatchFile {
    BatchFile {
        target_images: false,
        target_extract: true,
        extract_folder: s(folder),
        extract_increment: increment,
        ..image_batch(images)
    }
}

fn dry() -> RunOptions {
    RunOptions {
        dry_run: true,
        ..Default::default()
    }
}

fn force() -> RunOptions {
    RunOptions {
        overwrite: true,
        ..Default::default()
    }
}

fn dry_force() -> RunOptions {
    RunOptions {
        overwrite: true,
        dry_run: true,
        ..Default::default()
    }
}

/// `b` is refused (dry run and forced run) with a message containing `what`, and `dir` is
/// left as it was.
fn refused(b: &BatchFile, base: &Path, dir: &Path, what: &str) {
    let before = snapshot(dir);
    for opts in [dry(), dry_force(), force()] {
        match run_batch(b, base, &opts, &mut |_| {}) {
            Err(e) => assert!(e.to_string().contains(what), "{e} (wanted {what:?})"),
            Ok(_) => panic!("accepted ({opts:?}), wanted {what:?}"),
        }
        assert_eq!(snapshot(dir), before);
    }
}

const SOURCES: &str = "would replace one of the sources";

#[test]
fn second_names_of_a_source_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let fresh = base.join("FRESH.IMA");
    floppy(&fresh, "f.txt", b"fresh");
    let link = base.join("HL1.IMA");
    fs::hard_link(&fresh, &link).unwrap();
    let other = base.join("OTHER.IMA");
    floppy(&other, "o.txt", b"other");
    let before = snapshot(base);

    // Directly, through a WIL list, as a list copy and as an image of a batch set.
    assert!(matches!(
        convert(&link, None, &fresh, None, false, true),
        Err(Error::Invalid(_))
    ));
    let wil = base.join("L.WIL");
    create_list(&wil, &[ListSource::file(&link)], &ListOptions::default()).unwrap();
    let before_wil = snapshot(base);
    assert!(matches!(
        convert(&wil, None, &fresh, None, false, true),
        Err(Error::Invalid(_))
    ));
    let copies = ListOptions {
        images: Some(fresh.clone()),
        overwrite: true,
        ..Default::default()
    };
    assert!(create_list(&base.join("NEW.WIL"), &[ListSource::file(&wil)], &copies).is_err());
    refused(&set_batch(&[&wil], &fresh), base, base, SOURCES);
    refused(&set_batch(&[&other, &link], &other), base, base, SOURCES);
    assert_eq!(snapshot(base), before_wil);
    fs::remove_file(&wil).unwrap();
    assert_eq!(snapshot(base), before);

    // The same file through the administrative share of its drive.
    #[cfg(windows)]
    {
        let full = std::path::absolute(&fresh).unwrap();
        let text = s(&full);
        let b = text.as_bytes();
        if b.len() > 3 && b[1] == b':' && b[2] == b'\\' {
            let unc = PathBuf::from(format!("\\\\localhost\\{}$\\{}", &text[..1], &text[3..]));
            if unc.is_file() {
                assert!(matches!(
                    convert(&fresh, None, &unc, None, false, true),
                    Err(Error::Invalid(_))
                ));
                assert!(matches!(
                    convert(&unc, None, &fresh, None, false, true),
                    Err(Error::Invalid(_))
                ));
                let unc_wil = base.join("UNC.WIL");
                fs::write(
                    &unc_wil,
                    format!("[Image]\r\n{}\r\n\r\n[Comment]\r\n\r\n", s(&unc)),
                )
                .unwrap();
                assert!(matches!(
                    convert(&unc_wil, None, &fresh, None, false, true),
                    Err(Error::Invalid(_))
                ));
                refused(&set_batch(&[&unc_wil], &fresh), base, base, SOURCES);
                fs::remove_file(&unc_wil).unwrap();
            } else {
                eprintln!("{} is not reachable: share case skipped", unc.display());
            }
        }
    }
    assert_eq!(snapshot(base), before);
}

#[test]
fn files_behind_a_source_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let disk = base.join("disk1.ima");
    floppy(&disk, "a.txt", b"a");

    // A differencing VHD and its parent.
    let parent = base.join("P1.vhd");
    convert(&disk, None, &parent, None, false, false).unwrap();
    let child = base.join("C.vhd");
    create_differencing(&child, &parent, false).unwrap();
    // A cue sheet and its track file.
    let src = base.join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("hello.txt"), b"hello").unwrap();
    let bin = base.join("disc.bin");
    build_iso(&src, &bin, &IsoBuildOptions::default()).unwrap();
    fs::remove_dir_all(&src).unwrap();
    let cue = base.join("disc.cue");
    fs::write(
        &cue,
        "FILE \"disc.bin\" BINARY\r\n  TRACK 01 MODE1/2048\r\n    INDEX 01 00:00:00\r\n",
    )
    .unwrap();
    // A fixed VMDK and its extent.
    let vmdk = base.join("S.vmdk");
    convert(&disk, None, &vmdk, None, false, false).unwrap();
    let flat = base.join("S-flat.vmdk");
    assert!(flat.is_file());
    // A list naming the cue sheet.
    let wil = base.join("CUE.WIL");
    create_list(&wil, &[ListSource::file(&cue)], &ListOptions::default()).unwrap();
    let before = snapshot(base);

    for (source, target) in [
        (&child, &parent),
        (&cue, &bin),
        (&vmdk, &flat),
        (&wil, &bin),
    ] {
        assert!(
            matches!(
                convert(source, None, target, None, false, true),
                Err(Error::Invalid(_))
            ),
            "{} -> {}",
            source.display(),
            target.display()
        );
        let copies = ListOptions {
            images: Some(target.clone()),
            overwrite: true,
            ..Default::default()
        };
        match create_list(&base.join("X.WIL"), &[ListSource::file(source)], &copies) {
            Err(e) => assert!(e.to_string().contains(SOURCES), "{e}"),
            Ok(_) => panic!("list copy over {} accepted", target.display()),
        }
        refused(&set_batch(&[source], target), base, base, SOURCES);
        assert_eq!(snapshot(base), before);
    }
    // The sources still open.
    for p in [&child, &cue, &vmdk, &wil] {
        probe(p).unwrap();
    }
}

#[test]
fn forced_runs_put_back_what_they_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let a = base.join("A.IMA");
    let b = base.join("B.IMA");
    floppy(&a, "A.txt", b"new a");
    floppy(&b, "B.txt", b"new b");
    let set1 = base.join("SET1.IMA");
    floppy(&set1, "old1.txt", b"old 1");
    floppy(&base.join("SET2.IMA"), "old2.txt", b"old 2");
    let list = base.join("SET.WIL");
    create_list(
        &list,
        &[
            ListSource::file(&set1),
            ListSource::file(base.join("SET2.IMA")),
        ],
        &ListOptions::default(),
    )
    .unwrap();
    let e1 = base.join("E1");
    fs::create_dir(&e1).unwrap();
    fs::write(e1.join("keep.txt"), b"keep").unwrap();
    // Replaced by the run: disk 1's extracted file.
    fs::write(e1.join("A.TXT"), b"old extracted").unwrap();
    let before = snapshot(base);

    // A forced batch over the old set, which fails at its last disk: something blocks the
    // second extraction folder once the run has started.
    let batch = BatchFile {
        first_image: s(&set1),
        list: s(&list),
        target_extract: true,
        extract_folder: s(&e1),
        ..image_batch(&[&a, &b])
    };
    run_batch(&batch, base, &dry_force(), &mut |_| {}).unwrap();
    let e2 = base.join("E2");
    let r = run_batch(&batch, base, &force(), &mut |p| {
        if p.step == BatchStep::Extract && p.disk == 2 {
            fs::write(&e2, b"in the way").unwrap();
        }
    });
    assert!(r.is_err());
    fs::remove_file(&e2).unwrap();
    assert_eq!(snapshot(base), before);

    // The same with a fixed VMDK set: no extent is left behind.
    let o = base.join("o");
    let vbatch = BatchFile {
        target_extract: true,
        extract_folder: s(&e1),
        ..set_batch(&[&a, &b], &o.join("X1.vmdk"))
    };
    let r = run_batch(&vbatch, base, &force(), &mut |p| {
        if p.step == BatchStep::Extract && p.disk == 2 {
            fs::write(&e2, b"in the way").unwrap();
        }
    });
    assert!(r.is_err());
    fs::remove_file(&e2).unwrap();
    assert_eq!(snapshot(base), before);

    // A forced run that succeeds leaves no backups.
    run_batch(&batch, base, &force(), &mut |_| {}).unwrap();
    assert!(
        snapshot(base)
            .iter()
            .all(|(p, _)| !s(p).contains(".s0-bak")),
        "{:?}",
        names_in(base)
    );
    assert_eq!(fs::read(e1.join("keep.txt")).unwrap(), b"keep");
}

/// A list of copies over an existing set whose last copy fails puts the set back.
#[cfg(windows)]
#[test]
fn forced_list_copies_put_back_what_they_replaced() {
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let srcs: Vec<PathBuf> = (1..=3)
        .map(|n| {
            let p = base.join(format!("SRC{n}.IMA"));
            floppy(&p, &format!("FILE{n}.TXT"), format!("disk {n}").as_bytes());
            p
        })
        .collect();
    let out = base.join("out");
    fs::create_dir(&out).unwrap();
    for n in 1..=3 {
        floppy(&out.join(format!("SET{n}.IMA")), "old.txt", b"old");
    }
    let list = out.join("SET.WIL");
    fs::write(&list, b"[Image]\r\nold\r\n\r\n[Comment]\r\n\r\n").unwrap();
    let before = snapshot(base);
    // SET3.IMA is held open without delete sharing, so it cannot be moved aside.
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ
        .open(out.join("SET3.IMA"))
        .unwrap();
    let r = create_list(
        &list,
        &srcs.iter().map(ListSource::file).collect::<Vec<_>>(),
        &ListOptions {
            images: Some(out.join("SET1.IMA")),
            overwrite: true,
            ..Default::default()
        },
    );
    drop(lock);
    match r {
        Err(e) => assert!(e.to_string().contains("SET3.IMA"), "{e}"),
        Ok(_) => panic!("the locked copy was written"),
    }
    assert_eq!(snapshot(base), before);
}

#[test]
fn extraction_is_checked_like_it_is_written() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let b = base.join("B.IMA");
    floppy(&b, "bfile.txt", b"b");
    // A.IMA holds a file named like the source B.IMA.
    let a = base.join("A.IMA");
    floppy(&a, "B.IMA", b"not a floppy at all");
    let mut no_inc = extract_batch(&[&a, &b], base, false);
    refused(
        &no_inc,
        base,
        base,
        "an extracted file would replace one of the sources",
    );

    // ... or like an image of the set the batch writes.
    let out = base.join("OUT");
    let a2 = base.join("A2.IMA");
    floppy(&a2, "SET2.IMA", b"text");
    no_inc = BatchFile {
        target_images: true,
        first_image: s(&out.join("SET1.IMA")),
        extract_folder: s(&out),
        ..extract_batch(&[&a2, &b], &out, false)
    };
    refused(
        &no_inc,
        base,
        base,
        "would replace an image or the list this batch writes",
    );

    // A folder on one disk and a file of the same name on another, either way round.
    let sub = base.join("sub.ima");
    floppy_with(&sub, &[("SUB", None)]);
    let sub2 = base.join("sub2.ima");
    floppy(&sub2, "SUB", b"file");
    let sh = base.join("sh");
    for order in [
        [sub.as_path(), sub2.as_path()],
        [sub2.as_path(), sub.as_path()],
    ] {
        refused(
            &extract_batch(&order, &sh, false),
            base,
            base,
            "a file and a folder",
        );
    }
    // ... or an existing file or folder in the way.
    fs::create_dir_all(sh.join("SUB")).unwrap();
    refused(
        &extract_batch(&[&sub2], &sh, false),
        base,
        base,
        "a file and a folder",
    );
    fs::remove_dir(sh.join("SUB")).unwrap();
    fs::write(sh.join("SUB"), b"x").unwrap();
    refused(
        &extract_batch(&[&sub], &sh, false),
        base,
        base,
        "is a file, not a folder",
    );
    fs::remove_dir_all(&sh).unwrap();

    // Outputs under a file.
    let f = base.join("f");
    fs::write(&f, b"a file").unwrap();
    let not_folder = "is a file, not a folder";
    refused(&set_batch(&[&b], &f.join("X1.IMA")), base, base, not_folder);
    refused(
        &extract_batch(&[&b], &f.join("D1"), true),
        base,
        base,
        not_folder,
    );
    refused(&extract_batch(&[&b], &f, true), base, base, not_folder);
    let wlz = BatchFile {
        wlz: true,
        list: s(&f.join("L.wlz")),
        ..set_batch(&[&b], &base.join("L1.IMA"))
    };
    refused(&wlz, base, base, not_folder);
    assert!(matches!(
        create_list(
            &f.join("x.wlz"),
            &[ListSource::file(&b)],
            &ListOptions::default()
        ),
        Err(Error::Invalid(_))
    ));

    // An extraction folder that is an image of the set.
    let o = base.join("o");
    let same = BatchFile {
        target_extract: true,
        extract_folder: s(&o.join("X1.IMA")),
        extract_increment: false,
        ..set_batch(&[&b], &o.join("X1.IMA"))
    };
    refused(&same, base, base, "a file and a folder");
}

#[test]
fn every_file_of_an_output_is_checked() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let d = base.join("disk1.ima");
    floppy(&d, "a.txt", b"a");
    let o = base.join("o");
    fs::create_dir(&o).unwrap();
    fs::write(o.join("X1-flat.vmdk"), b"user file").unwrap();
    let b = set_batch(&[&d], &o.join("X1.vmdk"));
    for opts in [dry(), RunOptions::default()] {
        assert!(matches!(
            run_batch(&b, base, &opts, &mut |_| {}),
            Err(Error::Exists(p)) if p.contains("X1-flat.vmdk")
        ));
    }
    assert!(matches!(
        convert(&d, None, &o.join("X1.vmdk"), None, false, false),
        Err(Error::Exists(_))
    ));
    assert_eq!(names_in(&o), ["X1-flat.vmdk"]);

    // Compressed names whose inner kind cannot be made are refused in the check.
    for name in [
        "X1.cue.gz",
        "X1.wil.gz",
        "X1.wlz.gz",
        "X1.dmg.xz",
        "X1.E01.zip",
    ] {
        match run_batch(
            &set_batch(&[&d], &base.join(name)),
            base,
            &dry(),
            &mut |_| {},
        ) {
            Err(Error::Unsupported(_)) => {}
            other => panic!("{name}: {other:?}"),
        }
    }
    run_batch(
        &set_batch(&[&d], &base.join("X1.imz.gz")),
        base,
        &dry(),
        &mut |_| {},
    )
    .unwrap();

    // A codec extension after the image's own counts with it.
    assert_eq!(
        image_name(Path::new("o/X1.img.zip"), 1),
        Path::new("o/X2.img.zip")
    );
    assert_eq!(
        image_name(Path::new("X1.imz.gz"), 2),
        Path::new("X3.imz.gz")
    );
    assert_eq!(image_name(Path::new("SET.zip"), 1), Path::new("SET2.zip"));
}

#[test]
fn sources_holding_several_images() {
    use std::io::Write;
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let m1 = base.join("m1.ima");
    let m2 = base.join("m2.ima");
    floppy(&m1, "one.txt", b"1");
    floppy(&m2, "two.txt", b"2");
    // A plain ZIP of two images.
    let multi = base.join("multi.zip");
    {
        let mut z = zip::ZipWriter::new(fs::File::create(&multi).unwrap());
        for p in [&m1, &m2] {
            z.start_file(
                p.file_name().unwrap().to_string_lossy(),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            z.write_all(&fs::read(p).unwrap()).unwrap();
        }
        z.finish().unwrap();
    }
    let o = base.join("o");
    let r = run_batch(
        &set_batch(&[&multi], &o.join("Z1.IMA")),
        base,
        &force(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(r.disks.len(), 2);
    assert_eq!(names_in(&o), ["Z1.IMA", "Z2.IMA"]);
    assert_eq!(fs::read(o.join("Z2.IMA")).unwrap(), fs::read(&m2).unwrap());
    // A WLZ list into a folder that does not exist yet.
    let r = create_list(
        &base.join("new").join("L.wlz"),
        &[ListSource::file(&multi)],
        &ListOptions::default(),
    )
    .unwrap();
    assert_eq!(r.members.len(), 2);

    // Encrypted archives expand without their password.
    let enc = base.join("ENC.WLZ");
    create_list(
        &enc,
        &[ListSource::file(&m1), ListSource::file(&m2)],
        &ListOptions {
            password: Some("sz-test".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let found = expand_sources(&[ListSource::file(&enc)]).unwrap();
    assert_eq!(found.len(), 2);
    let imz = base.join("enc.imz");
    set_password(&imz, Some("sz-test"));
    convert(&m1, None, &imz, None, false, false).unwrap();
    set_password(&imz, None);
    let encl = base.join("ENCL.WIL");
    fs::write(
        &encl,
        format!("[Image]\r\n{}\r\n\r\n[Comment]\r\n\r\n", s(&imz)),
    )
    .unwrap();
    assert_eq!(expand_sources(&[ListSource::file(&encl)]).unwrap().len(), 1);
    assert!(matches!(probe(&encl), Err(Error::PasswordNeeded(_))));

    // A WIL entry that names a WLZ is that WLZ's first image, everywhere.
    let lw = base.join("LW.WIL");
    fs::write(
        &lw,
        format!("[Image]\r\n{}\r\n\r\n[Comment]\r\n\r\n", s(&r.dest)),
    )
    .unwrap();
    assert_eq!(probe(&lw).unwrap().0.members.len(), 1);
    let entry = BatchFile::image_entry(&s(&lw), Some("1"));
    assert_eq!(entry.image, s(&r.dest));
    assert_eq!(entry.read_fn, r.members[0]);
    assert_eq!(entry.pos_read, 0);
    let mut b = extract_batch(&[&lw], &base.join("X1"), true);
    b.images = vec![entry];
    assert_eq!(
        run_batch(&b, base, &dry(), &mut |_| {})
            .unwrap()
            .disks
            .len(),
        1
    );
    let b = extract_batch(&[&lw], &base.join("X1"), true);
    assert_eq!(
        run_batch(&b, base, &dry(), &mut |_| {})
            .unwrap()
            .disks
            .len(),
        1
    );
}
