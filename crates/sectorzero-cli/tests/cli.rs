use std::fs;
use std::process::Command;

fn s0(args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_s0"))
        .args(args)
        .env("SECTORZERO_LANG", "en")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

#[test]
fn new_inject_ls_extract() {
    let tmp = tempfile::tempdir().unwrap();
    let img = tmp.path().join("disk.ima");
    let img = img.to_str().unwrap();
    let file = tmp.path().join("readme.txt");
    fs::write(&file, b"SectorZero").unwrap();

    let (ok, out) = s0(&["new", img, "-f", "1.44", "-l", "SMOKE"]);
    assert!(ok, "{out}");
    assert!(out.contains("1.44 MB"), "{out}");

    let (ok, out) = s0(&["inject", img, file.to_str().unwrap(), "--to", "/docs"]);
    assert!(ok, "{out}");

    let (ok, out) = s0(&["ls", img, "-r"]);
    assert!(ok && out.contains("/docs/readme.txt"), "{out}");

    let (ok, out) = s0(&["info", img]);
    assert!(
        ok && out.contains("SMOKE") && out.contains("FAT12"),
        "{out}"
    );

    let dest = tmp.path().join("out");
    let (ok, out) = s0(&["extract", img, "/docs", "-o", dest.to_str().unwrap()]);
    assert!(ok, "{out}");
    assert_eq!(
        fs::read(dest.join("docs/readme.txt")).unwrap(),
        b"SectorZero"
    );

    // Errors go to stderr with a non-zero exit.
    let (ok, out) = s0(&["ls", img, "/nope"]);
    assert!(!ok && out.contains("not found"), "{out}");
}

#[test]
fn self_extracting_image_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let img = tmp.path().join("boot.ima");
    let img = img.to_str().unwrap();
    let file = tmp.path().join("readme.txt");
    fs::write(&file, b"packed").unwrap();
    assert!(s0(&["new", img, "-f", "720"]).0);
    assert!(s0(&["inject", img, file.to_str().unwrap()]).0);

    let exe = tmp.path().join(if cfg!(windows) {
        "boot.exe"
    } else {
        "boot.run"
    });
    let (ok, out) = s0(&["sfx", img, "-o", exe.to_str().unwrap(), "--comment", "Hi"]);
    assert!(ok, "{out}");

    let run = |args: &[&str]| {
        let o = Command::new(&exe)
            .args(args)
            .env("SECTORZERO_LANG", "en")
            .output()
            .unwrap();
        (
            o.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        )
    };
    let (ok, out) = run(&["--list"]);
    assert!(ok && out.contains("readme.txt"), "{out}");
    let dest = tmp.path().join("x");
    let (ok, out) = run(&["--extract", dest.to_str().unwrap()]);
    assert!(ok, "{out}");
    assert_eq!(fs::read(dest.join("readme.txt")).unwrap(), b"packed");
    let back = tmp.path().join("back.ima");
    let (ok, out) = run(&["--write-image", back.to_str().unwrap()]);
    assert!(ok, "{out}");
    assert_eq!(fs::read(&back).unwrap(), fs::read(img).unwrap());
    // Without arguments and without a terminal it explains itself and exits with 2.
    let o = Command::new(&exe)
        .env("SECTORZERO_LANG", "en")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stdout).contains("Hi"));
    // An SFX built from an SFX does not stack payloads.
    let exe2 = tmp.path().join(if cfg!(windows) {
        "again.exe"
    } else {
        "again.run"
    });
    let (ok, _) = s0(&["sfx", back.to_str().unwrap(), "-o", exe2.to_str().unwrap()]);
    assert!(ok);
    assert_eq!(
        fs::metadata(&exe2).unwrap().len(),
        fs::metadata(&exe).unwrap().len() - 2, /* "Hi" */
    );
}

#[test]
fn custom_geometry_and_attrib_from_the_command_line() {
    let tmp = tempfile::tempdir().unwrap();
    let img = tmp.path().join("c.ima");
    let img = img.to_str().unwrap();
    let (ok, out) = s0(&[
        "new",
        img,
        "--sectors",
        "2000",
        "--sectors-per-track",
        "10",
        "--heads",
        "2",
        "--cluster",
        "1K",
        "--fat",
        "12",
        "--media",
        "0xF9",
        "--drive",
        "0x00",
    ]);
    assert!(ok, "{out}");
    let (ok, out) = s0(&["boot", img]);
    assert!(ok && out.contains("2000") && out.contains("0xF9"), "{out}");
    let file = tmp.path().join("f.txt");
    fs::write(&file, b"x").unwrap();
    assert!(s0(&["inject", img, file.to_str().unwrap()]).0);
    let (ok, out) = s0(&[
        "attrib",
        img,
        "f.txt",
        "--set",
        "RH",
        "--modified",
        "2001-09-09 01:46:40",
    ]);
    assert!(ok, "{out}");
    let (ok, out) = s0(&["attrib", img, "f.txt"]);
    assert!(
        ok && out.contains("RH--") && out.contains("2001-09-09 01:46:40"),
        "{out}"
    );
    let (ok, out) = s0(&["attrib", img, "f.txt", "--set", "R", "--clear", "R"]);
    assert!(!ok && out.contains("both"), "{out}");
    let (ok, out) = s0(&["checksum", img, "f.txt"]);
    assert!(
        ok && out.contains("2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"),
        "{out}"
    );
}

/// Messages, engine errors and help follow --lang (and SECTORZERO_LANG); JSON does not.
#[test]
fn messages_follow_the_language() {
    let tmp = tempfile::tempdir().unwrap();
    let img = tmp.path().join("d.ima");
    let img = img.to_str().unwrap();
    let (ok, out) = s0(&["--lang", "de", "new", img, "-f", "1440"]);
    assert!(ok, "{out}");
    assert!(!out.contains("created"), "{out}");
    let (ok, out) = s0(&["--lang", "de", "ls", img, "/nothing"]);
    assert!(!ok);
    assert!(!out.contains("not found in image"), "{out}");
    assert!(out.contains("/nothing"), "{out}");
    let (_, out) = s0(&["--lang", "de", "--help"]);
    assert!(!out.contains("Usage:"), "{out}");
    let (ok, out) = s0(&["--lang", "de", "--json", "info", img]);
    assert!(ok && out.contains("\"free_bytes\""), "{out}");
    let (ok, out) = s0(&["--lang", "xx", "info", img]);
    assert!(!ok && out.contains("unknown language"), "{out}");
}

/// A blank (or wiped) disk has no file system, but its checksum is still the raw disk's.
#[test]
fn checksum_of_a_blank_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let raw = tmp.path().join("blank.img");
    std::fs::write(&raw, vec![0u8; 1 << 20]).unwrap();
    let (ok, out) = s0(&["--json", "checksum", raw.to_str().unwrap()]);
    assert!(ok, "{out}");
    // SHA-256 of 1 MiB of zeros.
    assert!(
        out.contains("30e14955ebf1352266dc2ff8067e68104607e750abb9d3b36582b8af909fcb58"),
        "{out}"
    );
}

/// Three 720 KB floppies a.ima, b.ima and c.ima in `dir`, each holding one file named after
/// it (a.txt, b.txt, c.txt).
fn three_floppies(dir: &std::path::Path) -> Vec<String> {
    ["a", "b", "c"]
        .iter()
        .map(|n| {
            let img = dir.join(format!("{n}.ima"));
            let img = img.to_str().unwrap().to_string();
            let file = dir.join(format!("{n}.txt"));
            fs::write(&file, format!("disk {n}")).unwrap();
            assert!(s0(&["new", &img, "-f", "720"]).0);
            let (ok, out) = s0(&["inject", &img, file.to_str().unwrap()]);
            assert!(ok, "{out}");
            img
        })
        .collect()
}

#[test]
fn image_lists_from_the_command_line() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let imgs = three_floppies(dir);
    let p = |n: &str| dir.join(n).to_str().unwrap().to_string();

    // A .wil naming the images where they are.
    let wil = p("set.wil");
    let (ok, out) = s0(&[
        "list",
        &wil,
        &imgs[0],
        &imgs[1],
        &imgs[2],
        "--comment",
        "First line\\nSecond line",
    ]);
    assert!(ok && out.contains("3 image(s)"), "{out}");
    let text = fs::read_to_string(&wil).unwrap();
    assert!(text.starts_with("[Image]\r\n"), "{text:?}");
    assert!(text.contains("b.ima\r\n"), "{text:?}");
    assert!(
        text.ends_with("[Comment]\r\nFirst line\r\nSecond line\r\n"),
        "{text:?}"
    );

    // Opening it: info, ls and extract with --member by number and by name.
    let (ok, out) = s0(&["info", &wil, "--member", "2"]);
    assert!(
        ok && out.contains("WinImage image list (WIL)")
            && out.contains("b.ima")
            && out.contains("3 image(s) in the list"),
        "{out}"
    );
    let (ok, out) = s0(&["ls", &wil, "--member", "c.ima"]);
    assert!(
        ok && (out.contains("C.TXT") || out.contains("c.txt")),
        "{out}"
    );
    let dest = dir.join("out");
    let (ok, out) = s0(&[
        "extract",
        &wil,
        "--member",
        "2",
        "-o",
        dest.to_str().unwrap(),
    ]);
    assert!(ok, "{out}");
    assert_eq!(fs::read(dest.join("b.txt")).unwrap(), b"disk b");
    let (ok, out) = s0(&["--json", "info", &wil]);
    assert!(ok && out.contains("\"wil\""), "{out}");

    // A .wlz made from the list holds all three images.
    let wlz = p("SET.WLZ");
    let (ok, out) = s0(&["--json", "list", &wlz, &wil, "--comment", "Packed"]);
    assert!(ok, "{out}");
    assert!(
        out.contains("\"SET1.IMA\"") && out.contains("\"SET3.IMA\""),
        "{out}"
    );
    let (ok, out) = s0(&["info", &wlz, "--member", "SET2.IMA"]);
    assert!(ok && out.contains("Packed") && out.contains("WLZ"), "{out}");
    let (ok, out) = s0(&["ls", &wlz, "--member", "3"]);
    assert!(
        ok && (out.contains("C.TXT") || out.contains("c.txt")),
        "{out}"
    );

    // Existing lists are kept unless --force.
    let (ok, out) = s0(&["list", &wlz, &imgs[0]]);
    assert!(!ok && out.contains("--force"), "{out}");
    assert!(s0(&["ls", &wlz, "--member", "3"]).0);
    let (ok, out) = s0(&["list", &wlz, &imgs[0], "--force"]);
    assert!(ok && out.contains("1 image(s)"), "{out}");

    // Images inside an archive (here a .wlz alone) are only listed in a .wil as copies.
    let (ok, out) = s0(&["list", &p("bad.wil"), &wlz]);
    assert!(
        !ok && out.contains("SET.WLZ holds its images inside an archive or list"),
        "{out}"
    );
    assert!(!dir.join("bad.wil").exists());
    s0(&["list", &wlz, &wil, "--force"]);
    // The copies go into a folder that does not exist yet: it is made.
    let (ok, out) = s0(&[
        "list",
        &p("copies.wil"),
        &wlz,
        "--images",
        &p("copies/COPY1.IMA"),
    ]);
    assert!(ok, "{out}");
    for n in ["COPY1.IMA", "COPY2.IMA", "COPY3.IMA"] {
        assert!(dir.join("copies").join(n).exists(), "{n}");
    }
    let (ok, out) = s0(&["ls", &p("copies.wil"), "--member", "COPY2.IMA"]);
    assert!(
        ok && (out.contains("B.TXT") || out.contains("b.txt")),
        "{out}"
    );

    // An encrypted .wlz needs its password to open; --encrypt is for .wlz lists only.
    let enc = p("ENC.WLZ");
    let (ok, out) = s0(&["list", &enc, &imgs[0], &imgs[1], "--encrypt", "sz-pw"]);
    assert!(ok && out.contains("encrypted"), "{out}");
    let (ok, out) = s0(&["ls", &enc, "--member", "2"]);
    assert!(!ok && out.contains("password"), "{out}");
    let (ok, out) = s0(&["--password", "sz-pw", "ls", &enc, "--member", "2"]);
    assert!(
        ok && (out.contains("B.TXT") || out.contains("b.txt")),
        "{out}"
    );
    let (ok, out) = s0(&["list", &p("x.wil"), &imgs[0], "--encrypt", "pw"]);
    assert!(!ok && out.contains(".wlz"), "{out}");
    let (ok, out) = s0(&["list", &p("x.zip"), &imgs[0]]);
    assert!(!ok && out.contains(".wil or .wlz"), "{out}");
}

#[test]
fn info_on_an_image_with_no_known_layout_in_a_list() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let imgs = three_floppies(dir);
    let p = |n: &str| dir.join(n).to_str().unwrap().to_string();
    let zero = p("zero.img");
    fs::write(&zero, vec![0u8; 737_280]).unwrap();
    let wlz = p("z.wlz");
    let (ok, out) = s0(&["list", &wlz, &imgs[0], &zero]);
    assert!(ok, "{out}");

    // Like `info zero.img`: the container is reported, the layout is unknown and the
    // volume is not readable, with exit code 0.
    let (ok, whole) = s0(&["info", &zero]);
    assert!(
        ok && whole.contains("unknown") && whole.contains("not readable"),
        "{whole}"
    );
    // The same image picked by number or name in a .wlz and in a .wil.
    let wil = p("z.wil");
    let (ok, out) = s0(&["list", &wil, &imgs[0], &zero]);
    assert!(ok, "{out}");
    for (list, member, kind, count) in [
        (&wlz, "2", "WLZ", "2 image(s) in the archive"),
        (&wlz, "z2.IMA", "WLZ", "2 image(s) in the archive"),
        (&wil, "2", "WIL", "2 image(s) in the list"),
        (&wil, "zero.img", "WIL", "2 image(s) in the list"),
    ] {
        let (ok, out) = s0(&["info", list, "--member", member]);
        assert!(
            ok && out.contains(kind)
                && out.contains(count)
                && out.contains("unknown")
                && out.contains("not readable"),
            "{out}"
        );
        let (ok, out) = s0(&["--json", "info", list, "--member", member]);
        assert!(
            ok && out.contains("\"layout\"") && out.contains("\"container\""),
            "{out}"
        );
    }
    let (ok, out) = s0(&["info", &wlz, "--member", "1"]);
    assert!(ok && out.contains("FAT12"), "{out}");
    let (ok, out) = s0(&["info", &wlz, "--member", "9"]);
    assert!(!ok && out.contains("cannot open"), "{out}");
}

#[test]
fn batches_from_the_command_line() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let imgs = three_floppies(dir);
    let p = |n: &str| dir.join(n).to_str().unwrap().to_string();
    fs::create_dir(dir.join("set")).unwrap();

    // Build a batch from options, save it and dry-run it: only the .bwz is written.
    let bwz = p("b.bwz");
    let (ok, out) = s0(&[
        "batch",
        "--images",
        &imgs[0],
        &imgs[1],
        &imgs[2],
        "--to-images",
        &p("set/SET1.IMA"),
        "--list",
        &p("set/SET.WLZ"),
        "--comment",
        "Made\\nby s0",
        "--extract-to",
        &p("files/DISK1"),
        "--save",
        &bwz,
        "--dry-run",
    ]);
    assert!(ok && out.contains("dry run"), "{out}");
    assert!(out.contains("SET2.IMA") && out.contains("DISK3"), "{out}");
    assert!(!dir.join("set/SET.WLZ").exists() && !dir.join("files").exists());
    let saved = fs::read_to_string(&bwz).unwrap();
    for line in [
        "[General]\r\nTargFlop=FALSE\r\nTargImg=TRUE\r\nTargExtr=TRUE\r\nSource=1\r\n",
        "NbImage=3\r\n",
        "Wlz=TRUE\r\n",
        "[TargImgComment]\r\nMade\r\nby s0\r\n",
        "IncrExtr=TRUE\r\n",
    ] {
        assert!(saved.contains(line), "{line:?} in {saved:?}");
    }

    // Run the saved batch.
    let (ok, out) = s0(&["batch", &bwz]);
    assert!(ok, "{out}");
    assert!(out.contains("3 image(s)"), "{out}");
    assert_eq!(fs::read(dir.join("files/DISK2/b.txt")).unwrap(), b"disk b");
    assert_eq!(fs::read(dir.join("files/DISK3/c.txt")).unwrap(), b"disk c");
    let (ok, out) = s0(&["info", &p("set/SET.WLZ"), "--member", "3"]);
    assert!(
        ok && out.contains("SET3.IMA") && out.contains("Made"),
        "{out}"
    );

    // Running it again stops before writing; --force replaces everything.
    let (ok, out) = s0(&["batch", &bwz]);
    assert!(!ok && out.contains("--force"), "{out}");
    let (ok, out) = s0(&["--json", "batch", &bwz, "--force"]);
    assert!(
        ok && out.contains("\"disks\"") && out.contains("\"list_report\""),
        "{out}"
    );

    // A .wlz source is recorded member by member.
    let (ok, out) = s0(&[
        "batch",
        "--images",
        &p("set/SET.WLZ"),
        "--extract-to",
        &p("again"),
        "--no-increment",
        "--save",
        &p("w.bwz"),
        "--no-run",
    ]);
    assert!(ok && out.contains("saved"), "{out}");
    let saved = fs::read_to_string(p("w.bwz")).unwrap();
    assert!(saved.contains("ListReadFN2=SET2.IMA\r\n"), "{saved:?}");
    assert!(saved.contains("IncrExtr=FALSE\r\n"), "{saved:?}");
    assert!(!dir.join("again").exists());
    let (ok, out) = s0(&["batch", &p("w.bwz")]);
    assert!(ok, "{out}");
    for n in ["a.txt", "b.txt", "c.txt"] {
        assert!(dir.join("again").join(n).exists(), "{n}");
    }
    // The saved batch is kept unless --force.
    let (ok, out) = s0(&[
        "batch",
        "--images",
        &imgs[0],
        "--extract-to",
        &p("x"),
        "--save",
        &p("w.bwz"),
        "--no-run",
    ]);
    assert!(!ok && out.contains("--force"), "{out}");

    // Folders injected into new floppies, with separate images and a .wil list.
    for (i, n) in ["disk1", "disk2", "disk3"].iter().enumerate() {
        let d = dir.join("folders").join(n);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(format!("f{i}.txt")), n.as_bytes()).unwrap();
    }
    fs::create_dir(dir.join("inj")).unwrap();
    let (ok, out) = s0(&[
        "batch",
        "--inject",
        &p("folders/disk1"),
        "--increment-folders",
        "--max",
        "2",
        "--format",
        "720",
        "--to-images",
        &p("inj/INJ1.IMA"),
        "--list",
        &p("inj/INJ1.wil"),
        "--save",
        &p("i.bwz"),
    ]);
    assert!(ok, "{out}");
    let saved = fs::read_to_string(p("i.bwz")).unwrap();
    assert!(
        saved.contains("[SrcInj]\r\nPosFormat=4\r\n") && saved.contains("NbMaxIncr=2\r\n"),
        "{saved:?}"
    );
    assert!(dir.join("inj/INJ2.IMA").exists() && !dir.join("inj/INJ3.IMA").exists());
    let (ok, out) = s0(&["info", &p("inj/INJ1.wil"), "--member", "2"]);
    assert!(ok && out.contains("720 KB"), "{out}");
    let (ok, out) = s0(&["ls", &p("inj/INJ2.IMA")]);
    assert!(
        ok && (out.contains("F1.TXT") || out.contains("f1.txt")),
        "{out}"
    );

    // Refused: a CONFIG with building options, no target, a .wil without image names,
    // and floppy drive batches.
    let (ok, out) = s0(&["batch", &bwz, "--images", &imgs[0]]);
    assert!(!ok && out.contains("cannot be used with"), "{out}");
    let (ok, out) = s0(&["batch", "--images", &imgs[0]]);
    assert!(!ok && out.contains("target"), "{out}");
    let (ok, out) = s0(&["batch", "--images", &imgs[0], "--list", &p("l.wil")]);
    assert!(!ok && out.contains("--to-images"), "{out}");
    let floppy = p("floppy.bwz");
    fs::write(
        &floppy,
        "[General]\r\nTargFlop=FALSE\r\nTargImg=TRUE\r\nTargExtr=FALSE\r\nSource=0\r\n",
    )
    .unwrap();
    let (ok, out) = s0(&["batch", &floppy]);
    assert!(!ok && out.contains("floppy drives"), "{out}");
}

#[test]
fn batch_saved_into_another_folder_keeps_its_files() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let sub = dir.join("sub");
    fs::create_dir(&sub).unwrap();
    let imgs = three_floppies(&sub);
    assert!(imgs[0].ends_with("a.ima"), "{}", imgs[0]);
    let p = |n: &str| dir.join(n).to_str().unwrap().to_string();

    // sub/job.bwz names its image and outputs relative to sub.
    let (ok, out) = s0(&[
        "batch",
        "--images",
        &imgs[0],
        "--extract-to",
        &p("sub/OUT1"),
        "--save",
        &p("sub/job.bwz"),
        "--no-run",
    ]);
    assert!(ok, "{out}");
    let text = fs::read_to_string(sub.join("job.bwz")).unwrap();
    let base = sub.to_str().unwrap();
    let relative = text
        .replace(&format!("{base}\\"), "")
        .replace(&format!("{base}/"), "");
    assert!(relative.contains("ListImage1=a.ima\r\n"), "{relative:?}");
    fs::write(sub.join("job.bwz"), &relative).unwrap();

    // Saved in the same folder, the entries stay relative.
    let (ok, out) = s0(&[
        "batch",
        &p("sub/job.bwz"),
        "--save",
        &p("sub/same.bwz"),
        "--no-run",
    ]);
    assert!(ok, "{out}");
    let same = fs::read_to_string(sub.join("same.bwz")).unwrap();
    assert!(same.contains("ListImage1=a.ima\r\n"), "{same:?}");

    // Saved one folder up, they are made absolute and still name sub's files.
    let (ok, out) = s0(&[
        "batch",
        &p("sub/job.bwz"),
        "--save",
        &p("job2.bwz"),
        "--no-run",
    ]);
    assert!(ok, "{out}");
    let moved = fs::read_to_string(p("job2.bwz")).unwrap();
    assert!(!moved.contains("ListImage1=a.ima\r\n"), "{moved:?}");
    let (ok, out) = s0(&["batch", &p("job2.bwz")]);
    assert!(ok, "{out}");
    assert_eq!(fs::read(sub.join("OUT1/a.txt")).unwrap(), b"disk a");
    assert!(!dir.join("OUT1").exists());
}

#[test]
fn shared_extraction_folder_collision() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let p = |n: &str| dir.join(n).to_str().unwrap().to_string();
    let file = dir.join("same.txt");
    let imgs: Vec<String> = ["one", "two"]
        .iter()
        .map(|n| {
            let img = p(&format!("{n}.ima"));
            assert!(s0(&["new", &img, "-f", "720"]).0);
            fs::write(&file, n.as_bytes()).unwrap();
            let (ok, out) = s0(&["inject", &img, file.to_str().unwrap()]);
            assert!(ok, "{out}");
            img
        })
        .collect();
    let shared = p("shared");
    let args = [
        "batch",
        "--images",
        &imgs[0],
        &imgs[1],
        "--extract-to",
        &shared,
        "--no-increment",
    ];

    // Both disks hold SAME.TXT: refused with its own message, not "exists".
    let (ok, out) = s0(&args);
    assert!(
        !ok && out.contains("is on disk 1 and disk 2") && !out.contains(" exists"),
        "{out}"
    );
    assert!(!dir.join("shared").exists());

    // With --force the later disk wins.
    let mut forced = args.to_vec();
    forced.push("--force");
    let (ok, out) = s0(&forced);
    assert!(ok, "{out}");
    let got = fs::read_dir(&shared)
        .unwrap()
        .map(|e| fs::read(e.unwrap().path()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(got, vec![b"two".to_vec()]);
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0xEDB8_8320
            } else {
                c >> 1
            };
        }
    }
    !c
}

/// A plain ZIP storing these files uncompressed.
fn stored_zip(path: &std::path::Path, files: &[(&str, Vec<u8>)]) {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let offset = out.len() as u32;
        // version, flags, method (stored), time, date (1980-01-01), CRC, sizes, name length,
        // extra length.
        let mut common = Vec::new();
        for v in [20u16, 0, 0, 0, 0x21] {
            common.extend_from_slice(&v.to_le_bytes());
        }
        for v in [crc32(data), data.len() as u32, data.len() as u32] {
            common.extend_from_slice(&v.to_le_bytes());
        }
        common.extend_from_slice(&(name.len() as u16).to_le_bytes());
        common.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&common);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&common);
        // comment length, disk, internal and external attributes, local header offset
        central.extend_from_slice(&[0; 10]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let start = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    for _ in 0..2 {
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    }
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&start.to_le_bytes());
    out.extend_from_slice(&[0; 2]);
    fs::write(path, out).unwrap();
}

/// Every file below `dir` with its contents, sorted by path.
fn snapshot(dir: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in fs::read_dir(&d).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                todo.push(path);
            } else {
                found.push((path.clone(), fs::read(&path).unwrap()));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn lists_encrypted_in_place_and_archives_of_several_images() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let imgs = three_floppies(dir);
    let p = |n: &str| dir.join(n).to_str().unwrap().to_string();

    // A .wlz re-encrypted onto itself: --password opens it, --encrypt is the new password.
    let enc = p("SET-ENC.WLZ");
    let (ok, out) = s0(&["list", &enc, &imgs[0], &imgs[1], "--encrypt", "sz-test"]);
    assert!(ok, "{out}");
    let (ok, out) = s0(&[
        "--password",
        "sz-test",
        "list",
        "--encrypt",
        "newpw",
        &enc,
        &enc,
        "--force",
    ]);
    assert!(ok && out.contains("2 image(s)"), "{out}");
    let (ok, out) = s0(&["--password", "sz-test", "ls", &enc, "--member", "2"]);
    assert!(!ok && out.contains("wrong password"), "{out}");
    let (ok, out) = s0(&["--password", "newpw", "ls", &enc, "--member", "2"]);
    assert!(
        ok && (out.contains("B.TXT") || out.contains("b.txt")),
        "{out}"
    );
    // ... and by a batch writing it as its list, in the dry run and for real.
    let batch = |pw: &str, new: &str, dry: bool| {
        let mut args = vec![
            "--password",
            pw,
            "batch",
            "--images",
            &enc,
            "--to-images",
            "E1.IMA",
            "--list",
            &enc,
            "--encrypt",
            new,
            "--force",
        ];
        if dry {
            args.push("--dry-run");
        }
        s0(&args)
    };
    let (ok, out) = batch("newpw", "third", true);
    assert!(ok && out.contains("dry run"), "{out}");
    let (ok, out) = s0(&["--password", "newpw", "ls", &enc, "--member", "2"]);
    assert!(ok, "{out}");
    let (ok, out) = batch("newpw", "third", false);
    assert!(ok && out.contains("encrypted"), "{out}");
    let (ok, out) = s0(&["--password", "third", "info", &enc, "--member", "2"]);
    assert!(ok && out.contains("E2.IMA") && out.contains("AES"), "{out}");

    // A plain ZIP of two images adds both, to a list and to a batch.
    let multi = p("multi.zip");
    stored_zip(
        std::path::Path::new(&multi),
        &[
            ("m1.ima", fs::read(&imgs[0]).unwrap()),
            ("m2.ima", fs::read(&imgs[1]).unwrap()),
        ],
    );
    let (ok, out) = s0(&["list", &p("new/L.wlz"), &multi]);
    assert!(ok && out.contains("2 image(s)"), "{out}");
    let (ok, out) = s0(&["batch", "--images", &multi, "--to-images", &p("z/Z1.IMA")]);
    assert!(ok, "{out}");
    assert_eq!(
        fs::read(dir.join("z/Z2.IMA")).unwrap(),
        fs::read(&imgs[1]).unwrap()
    );
    assert!(!dir.join("z/Z3.IMA").exists());
}

#[test]
fn batches_refused_before_anything_is_written() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let imgs = three_floppies(dir);
    let p = |n: &str| dir.join(n).to_str().unwrap().to_string();
    let before = snapshot(dir);
    let refused = |args: &[&str], what: &str| {
        let (ok, out) = s0(args);
        assert!(!ok && out.contains(what), "{what:?} in {out}");
        assert_eq!(snapshot(dir), before, "{args:?}");
    };

    // Compressed names of files that cannot be made are refused in the dry run already.
    for (name, what) in [
        ("o/X1.wil.gz", "make a list with the list command"),
        ("o/X1.wlz.gz", "make a list with the list command"),
        ("o/X1.cue.gz", "CD images are read-only"),
        ("o/X1.E01.zip", "EnCase"),
    ] {
        refused(
            &[
                "batch",
                "--images",
                &imgs[0],
                "--to-images",
                &p(name),
                "--dry-run",
            ],
            what,
        );
    }
    refused(
        &["list", &p("L.wil"), &imgs[0], "--images", &p("C1.wil.gz")],
        "make a list with the list command",
    );

    // A second name of a source (a hard link) as a target.
    let link = p("link.ima");
    fs::hard_link(&imgs[0], &link).unwrap();
    let before = snapshot(dir);
    let refused = |args: &[&str], what: &str| {
        let (ok, out) = s0(args);
        assert!(!ok && out.contains(what), "{what:?} in {out}");
        assert_eq!(snapshot(dir), before, "{args:?}");
    };
    refused(
        &[
            "batch",
            "--images",
            &imgs[0],
            "--to-images",
            &link,
            "--force",
        ],
        "an image of the set would replace one of the sources",
    );

    // Disks whose files would land on a source, on an image of the set, or where a folder
    // and a file of the same name are needed; an extraction folder that is a file. All of
    // them with and without --force.
    let src = tempfile::tempdir().unwrap();
    let put = |img: &str, name: &str, folder: bool| {
        let (ok, out) = s0(&["new", &p(img), "-f", "720"]);
        assert!(ok, "{out}");
        let (ok, out) = if folder {
            s0(&["mkdir", &p(img), name])
        } else {
            let f = src.path().join(name);
            fs::write(&f, b"not a floppy").unwrap();
            s0(&["inject", &p(img), f.to_str().unwrap()])
        };
        assert!(ok, "{out}");
    };
    put("named.ima", "b.ima", false);
    put("set2.ima", "SET2.IMA", false);
    put("folder.ima", "SUB", true);
    put("file.ima", "SUB", false);
    fs::write(dir.join("plain"), b"a file").unwrap();
    let before = snapshot(dir);
    let refused = |args: &[&str], what: &str| {
        for force in [false, true] {
            let mut args = args.to_vec();
            if force {
                args.push("--force");
            }
            let (ok, out) = s0(&args);
            assert!(!ok && out.contains(what), "{what:?} in {out}");
            assert_eq!(snapshot(dir), before, "{args:?}");
        }
    };
    let here = p("");
    refused(
        &[
            "batch",
            "--images",
            &p("named.ima"),
            &imgs[1],
            "--extract-to",
            &here,
            "--no-increment",
        ],
        "an extracted file would replace one of the sources",
    );
    refused(
        &[
            "batch",
            "--images",
            &p("set2.ima"),
            &imgs[1],
            "--to-images",
            &p("OUT/SET1.IMA"),
            "--extract-to",
            &p("OUT"),
            "--no-increment",
        ],
        "an extracted file would replace an image or the list this batch writes",
    );
    for pair in [["folder.ima", "file.ima"], ["file.ima", "folder.ima"]] {
        refused(
            &[
                "batch",
                "--images",
                &p(pair[0]),
                &p(pair[1]),
                "--extract-to",
                &p("sh"),
                "--no-increment",
            ],
            "the batch would need a file and a folder of this name",
        );
    }
    refused(
        &[
            "batch",
            "--images",
            &imgs[0],
            "--extract-to",
            &p("plain"),
            "--no-increment",
        ],
        "is a file, not a folder",
    );
    refused(
        &[
            "batch",
            "--images",
            &imgs[0],
            "--to-images",
            &p("plain/X1.IMA"),
        ],
        "is a file, not a folder",
    );

    // The extent of a fixed VMDK is an output too.
    fs::create_dir(dir.join("v")).unwrap();
    fs::write(dir.join("v/X1-flat.vmdk"), b"keep me").unwrap();
    let (ok, out) = s0(&["convert", &imgs[0], &p("v/X1.vmdk"), "--fixed"]);
    assert!(!ok && out.contains("X1-flat.vmdk"), "{out}");
    assert_eq!(fs::read(dir.join("v/X1-flat.vmdk")).unwrap(), b"keep me");
    assert!(!dir.join("v/X1.vmdk").exists());
}

/// A forced batch that fails half-way puts back the files it had already replaced.
#[cfg(windows)]
#[test]
fn failed_forced_batch_puts_back_what_it_replaced() {
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let imgs = three_floppies(dir);
    let p = |n: &str| dir.join(n).to_str().unwrap().to_string();
    let run = |order: [&str; 3]| {
        s0(&[
            "batch",
            "--images",
            order[0],
            order[1],
            order[2],
            "--to-images",
            &p("set/SET1.IMA"),
            "--list",
            &p("set/SET.wil"),
            "--extract-to",
            &p("files/DISK1"),
            "--force",
        ])
    };
    let (ok, out) = run([&imgs[0], &imgs[1], &imgs[2]]);
    assert!(ok, "{out}");
    let before = snapshot(dir);

    // SET2.IMA is held open without delete sharing: disk 2 cannot replace it.
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ
        .open(dir.join("set/SET2.IMA"))
        .unwrap();
    let (ok, out) = run([&imgs[2], &imgs[1], &imgs[0]]);
    drop(lock);
    assert!(!ok && out.contains("SET2.IMA"), "{out}");
    assert_eq!(snapshot(dir), before);
}
