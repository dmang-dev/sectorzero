//! UDF volumes made by other systems: samples from the UDF cross-check in CI
//! (.github/oracle/udf.sh and udf_windows.ps1), kept in tests/data/udf with a manifest of what
//! the system that made them showed with the volume mounted (sizes, SHA-256, link targets).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

use sectorzero_core::{ContainerKind, Error, OpenOptions, Volume, convert};

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/udf")
        .join(name)
}

fn open(path: &Path, volume: Option<&str>) -> sectorzero_core::Result<Volume> {
    Volume::open(
        path,
        &OpenOptions {
            volume: volume.map(Into::into),
            ..Default::default()
        },
    )
}

/// Folders the systems keep for themselves, which the manifests leave out.
fn housekeeping(path: &str) -> bool {
    let top = path.split('/').next().unwrap_or("");
    matches!(
        top,
        "lost+found" | "System Volume Information" | "$RECYCLE.BIN"
    )
}

/// Every entry of the manifest is in `v` with the same contents, and `v` has nothing else.
fn assert_matches(v: &Volume, manifest: &str) -> usize {
    let manifest: serde_json::Map<String, Value> =
        serde_json::from_str(&fs::read_to_string(data(manifest)).unwrap()).unwrap();
    let entries: std::collections::HashMap<String, _> = v
        .walk("")
        .unwrap()
        .into_iter()
        .map(|e| (e.path.nfc().collect::<String>(), e))
        .filter(|(p, _)| !housekeeping(p))
        .collect();
    let mut files = 0;
    for (path, want) in &manifest {
        let e = entries
            .get(path)
            .unwrap_or_else(|| panic!("{path} missing"));
        match want["type"].as_str().unwrap() {
            "dir" => assert!(e.is_dir, "{path}"),
            "link" => {
                let mut target = Vec::new();
                v.copy_out(&e.path, &mut target).unwrap();
                assert_eq!(
                    target,
                    want["target"].as_str().unwrap().as_bytes(),
                    "{path}"
                );
            }
            _ => {
                files += 1;
                assert_eq!(e.size, want["size"].as_u64().unwrap(), "{path} size");
                let sum = v.checksum(&e.path).unwrap();
                assert_eq!(sum.sha256, want["sha256"].as_str().unwrap(), "{path}");
            }
        }
    }
    for path in entries.keys() {
        assert!(manifest.contains_key(path), "{path} is not in the manifest");
    }
    files
}

fn fs_type(v: &Volume) -> String {
    v.info().unwrap().fs_type
}

#[test]
fn linux_volume_matches_the_kernel() {
    let v = open(&data("linux-201.img.gz"), None).unwrap();
    let info = v.info().unwrap();
    assert_eq!(info.fs_type, "UDF 2.01");
    assert_eq!(info.label, "SZ linux-201");
    assert!(!info.fs_writable);
    let udf = info.udf.as_ref().unwrap();
    assert_eq!(udf.block_size, 512);
    assert_eq!(udf.partition_kind, "physical");
    assert!(
        udf.free_blocks
            .is_some_and(|f| f > 0 && f < udf.partition_blocks)
    );
    assert!(assert_matches(&v, "linux-201.json") > 300);
    // Hard links and symbolic links (relative, up a level and absolute).
    let read = |p: &str| {
        let mut out = Vec::new();
        v.copy_out(p, &mut out).unwrap();
        out
    };
    assert_eq!(read("hard-link.txt"), read("readme.txt"));
    assert_eq!(read("names/up-link"), b"../sizes/size-1.bin");
    assert_eq!(read("abs-link"), b"/absolute/target");
}

#[test]
fn sparable_partition_of_a_rewritable_disc() {
    let v = open(&data("linux-sparable.img.gz"), None).unwrap();
    let info = v.info().unwrap();
    assert_eq!(info.fs_type, "UDF 1.50");
    assert_eq!(info.udf.as_ref().unwrap().partition_kind, "sparable");
    assert_matches(&v, "linux-sparable.json");
}

#[test]
fn windows_volume_in_a_partition() {
    // Windows' UDF 2.50 (a metadata partition) in MBR partition 1 of a VHD, which starts
    // 64 KiB in, so the disk itself must not be taken for a UDF disc.
    let v = open(&data("win-250-sample.vhd.gz"), None).unwrap();
    let info = v.info().unwrap();
    assert_eq!(info.fs_type, "UDF 2.50");
    assert_eq!(info.label, "SZ 2.50");
    assert_eq!(info.partition.as_ref().unwrap().index, 1);
    let udf = info.udf.as_ref().unwrap();
    assert_eq!(udf.partition_kind, "metadata");
    assert_eq!(udf.recorded_by, "*Microsoft Windows");
    assert!(assert_matches(&v, "win-250-sample.json") > 300);
}

#[test]
fn macos_disc() {
    // hdiutil makehybrid writes UDF 1.50 for any revision after 1.02, and stores
    // symbolic links as plain text instead of path components.
    let v = open(&data("mac.iso.gz"), None).unwrap();
    assert_eq!(fs_type(&v), "UDF 1.50");
    let mut target = Vec::new();
    v.copy_out("names/up-link", &mut target).unwrap();
    assert_eq!(target, b"../sizes/size-1.bin");
    assert_matches(&v, "mac.json");
}

#[test]
fn bridge_disc_reads_udf_or_iso9660() {
    let iso = data("bridge.iso.gz");
    let v = open(&iso, None).unwrap();
    assert_eq!(fs_type(&v), "UDF 1.02 + ISO 9660");
    assert_matches(&v, "bridge.json");
    for pick in ["iso9660", "ISO"] {
        let v = open(&iso, Some(pick)).unwrap();
        assert!(fs_type(&v).starts_with("ISO 9660"), "{pick}");
        assert!(v.stat("readme.txt").unwrap().is_some());
    }
    assert!(fs_type(&open(&iso, Some("udf")).unwrap()).starts_with("UDF"));
    // A disc with UDF only has nothing to pick.
    let err = open(&data("linux-201.img.gz"), Some("iso9660"))
        .err()
        .unwrap();
    assert!(err.to_string().contains("--volume only applies"), "{err}");
}

#[test]
fn damaged_file_entries_are_an_error_not_wrong_data() {
    let dir = tempfile::tempdir().unwrap();
    let raw = dir.path().join("udf.img");
    convert(
        &data("linux-201.img.gz"),
        None,
        &raw,
        Some(ContainerKind::Raw),
        false,
        false,
    )
    .unwrap();
    let mut img = fs::read(&raw).unwrap();
    // Flip a byte in every file entry and extended file entry (tags 261 and 266) except the
    // root's, past the tag so only the CRC can tell.
    let mut hit = 0;
    for b in (0..img.len()).step_by(512).skip(300) {
        let tag = u16::from_le_bytes([img[b], img[b + 1]]);
        if matches!(tag, 261 | 266) && img[b + 27] == 5 {
            img[b + 60] ^= 0x10;
            hit += 1;
        }
    }
    assert!(hit > 100, "{hit} file entries");
    fs::write(&raw, &img).unwrap();
    let v = open(&raw, None).unwrap();
    let err = v
        .walk("")
        .err()
        .or_else(|| {
            ["readme.txt", "sizes/size-4097.bin"]
                .iter()
                .find_map(|p| v.checksum(p).err())
        })
        .expect("damaged file entries must give an error");
    assert!(matches!(err, Error::Invalid(_)), "{err}");
    assert!(err.to_string().contains("damaged UDF volume"), "{err}");
}
