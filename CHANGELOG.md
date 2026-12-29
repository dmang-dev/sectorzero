# Changelog

## 0.2.0

The first published release (0.1.0 was tagged but never published).

SectorZero creates, opens, edits and converts disk images: floppies, hard disks, virtual machine
disks and CDs. You can browse them, add and extract files, and copy images to and from real
drives, without mounting anything. It comes as a desktop app and a command-line tool (`s0`), in
17 languages. The [README](https://github.com/dmang-dev/sectorzero/blob/v0.2.0/README.md) lists
every format and what works with it.

### New since 0.1.0

**Formats you can open**

- Apple disk images: `.dmg` (also split ones), sparse images and sparse bundles.
- APFS volumes, including files macOS compressed, resource forks and containers with several
  volumes.
- UDF discs, revisions 1.02 to 2.60: DVDs, Blu-ray discs and Windows install ISOs.
- EnCase evidence files (`.E01`) and SMART `.s01`.
- Backups: Windows Backup system images, Macrium Reflect X (`.mrimgx`, also encrypted),
  Clonezilla and Rescuezilla folders, and partclone images.
- OVA virtual appliances and stream-optimized VMDK.

All of these are read-only: you can browse them, extract files and convert them to other formats.

**Formats you can open and create**

- Easy CD Creator images (`.cif`), from a folder or from another disc image.
- Compressed images: any supported image as `.gz`, `.xz`, `.zst`, `.bz2`, `.zip` or `.7z`.
- Snapshots: differencing VHDX and VMDK, made with `s0 diff`. Existing differencing VDI disks
  open and can be changed. QCOW2 images with zstd compression can now be changed too.
- Image lists: `.wil` files, and `.wlz` archives that hold several images, optionally with a
  password.

**Batches**

- `s0 batch` and the app's Batch dialog turn a set of images or numbered folders into numbered
  images, a list, or extracted files in one run. Batch files (`.bwz`) can be loaded, saved and
  run, and `--dry-run` shows the plan without writing anything.

**Also new**

- The 820 KB floppy format.
- The app can open backup folders, and asks which image to open when a file holds several.

### Known limits

- Encrypted Apple disk images and encrypted APFS volumes do not open.
- NTFS is read-only, and ISO files can only have files replaced by ones that fit.
- SectorZero does not low-level format floppies yet, and does not run batches that read or write
  floppy drives.
- Writing to a drive erases what is on it. Check the target, and keep backups.

### Downloads

| System | Desktop app | Command line |
|---|---|---|
| Windows, 64-bit (most PCs) | `SectorZero_0.2.0_x64-setup.exe` | `s0-0.2.0-windows-x64.zip` |
| Windows on ARM | `SectorZero_0.2.0_arm64-setup.exe` | `s0-0.2.0-windows-arm64.zip` |
| Windows, 32-bit | `SectorZero_0.2.0_x86-setup.exe` | `s0-0.2.0-windows-x86.zip` |
| Debian, Ubuntu | `SectorZero_0.2.0_amd64.deb` | `s0-0.2.0-linux-x64.tar.gz` |
| Other Linux, 64-bit | `SectorZero_0.2.0_amd64.AppImage` | `s0-0.2.0-linux-x64.tar.gz` |

Windows builds need Windows 10 or later. They are not code-signed yet, so Windows SmartScreen
warns about an unknown publisher: choose **More info**, then **Run anyway**. The `SHA256SUMS`
files hold the checksums to compare your download with.

On Linux the desktop app (`.deb` and AppImage) needs glibc 2.39 or later: Ubuntu 24.04, Debian 13
or newer. `s0` needs glibc 2.34 or later: Ubuntu 22.04, Debian 12 or newer.

## 0.1.0

Tagged on 2026-11-24, never published.
