#!/usr/bin/env bash
# UDF cross-check, run on Ubuntu and macOS GitHub Actions runners (see
# .github/workflows/oracle-udf.yml).
#
# Linux: mkudffs formats images of every UDF revision, block size and kind of medium; the
# kernel's UDF driver mounts them and fills them with files (udf_tree.py populate); genisoimage
# makes a UDF + ISO 9660 bridge disc. macOS: hdiutil makehybrid makes UDF discs of every
# revision. s0 must extract every file and link exactly as the mounted volume shows it.
#
#   .github/oracle/udf.sh path/to/s0 [work dir]
#
# Exits non-zero if any check fails. Small sample images with manifests go to $W/samples.
set -uo pipefail

S0=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
TREE=$(cd "$(dirname "$0")" && pwd)/udf_tree.py
W=${2:-${RUNNER_TEMP:-/tmp}/udf-oracle}
rm -rf "$W"
mkdir -p "$W/out" "$W/samples" "$W/mnt" "$W/src"
cd "$W" || exit 1

pass=0
fail=0
ok() { echo "ok   $1"; pass=$((pass + 1)); }
bad() { echo "FAIL $1"; fail=$((fail + 1)); }

# s0 extracts image $1 (extra s0 options after the reference folder $2) and the result must
# match the reference: the mounted volume, or the folder the image was made from.
check() { # image reference [s0 options]
  local img=$1 ref=$2 name
  shift 2
  name=$(echo "$img$*" | tr -c 'A-Za-z0-9.\n-' '_')
  if ! "$S0" info "$img" "$@" > "out/$name.info" 2>&1; then
    bad "$name: s0 info: $(tail -1 "out/$name.info")"
    return
  fi
  rm -rf "x-$name"
  if ! "$S0" extract "$img" "$@" -o "x-$name" > "out/$name.extract" 2>&1; then
    bad "$name: s0 extract: $(tail -1 "out/$name.extract")"
    return
  fi
  if python3 "$TREE" compare "$ref" "x-$name" ${NOTIMES:-} > "out/$name.diff" 2>&1; then
    ok "$name: $(grep -i 'file system' "out/$name.info" | head -1 | sed 's/  */ /g'): $(tail -1 "out/$name.diff")"
  else
    bad "$name: $(head -4 "out/$name.diff" | tr '\n' ' ')"
  fi
  rm -rf "x-$name"
}

# The image must open and its file system line must match a pattern.
check_info() { # label pattern image [s0 options]
  local label=$1 pattern=$2
  shift 2
  if ! "$S0" info "$@" > out/info.txt 2>&1; then
    bad "$label: s0 info: $(tail -1 out/info.txt)"
  elif grep -qiE "$pattern" out/info.txt && "$S0" ls "$@" > out/ls.txt 2>&1; then
    ok "$label: $(grep -iE "$pattern" out/info.txt | head -1 | sed 's/  */ /g')"
  else
    bad "$label: $(tr '\n' ' ' < out/info.txt | head -c 300)"
  fi
}

linux() {
  mkudffs --help 2>&1 | head -1
  # mkudffs formats, the kernel mounts read-write and fills the volume, then s0 must match
  # the read-only mount.
  udf() { # name media revision block-size MiB [populate options]
    local name=$1 media=$2 rev=$3 bs=$4 mib=$5
    shift 5
    rm -f "$name.img"
    truncate -s "${mib}M" "$name.img"
    if ! mkudffs --media-type="$media" --udfrev="$rev" --blocksize="$bs" --label="SZ $name" \
      "$name.img" > "out/$name.mkudffs" 2>&1; then
      bad "$name: mkudffs: $(tail -1 "out/$name.mkudffs")"
      return
    fi
    if ! sudo mount -t udf -o loop,rw "$name.img" mnt 2> "out/$name.mount"; then
      bad "$name: mount: $(tail -1 "out/$name.mount")"
      return
    fi
    if grep -q " $W/mnt .*[(,]ro[,)]" /proc/mounts || ! sudo touch mnt/.rw-test 2> /dev/null; then
      echo "note: $name mounts read-only; checking it empty"
      sudo umount mnt
      check_info "$name (empty)" "UDF $rev" "$name.img"
      return
    fi
    sudo rm -f mnt/.rw-test
    sudo python3 "$TREE" populate mnt "$@"
    [ "$name" = frag ] && sudo python3 "$TREE" fragment mnt 300
    sudo umount mnt
    sudo mount -t udf -o loop,ro,unhide "$name.img" mnt
    check "$name.img" mnt
    sudo umount mnt
  }
  udf hd512-102 hd 1.02 512 96
  udf hd512-150 hd 1.50 512 96
  udf hd512-201 hd 2.01 512 96
  udf hd2048 hd 2.01 2048 96
  udf hd4096 hd 2.01 4096 128
  udf dvdram dvdram 2.01 2048 96
  udf cdrw cdrw 1.50 2048 96
  udf dvdrw dvdrw 2.01 2048 96
  udf frag hd 2.01 512 48 --small
  # Write-once media, which the kernel mounts read-only, so only empty volumes: a CD-R (a
  # virtual partition and its allocation table, UDF 1.50 and 2.01) and BD-R (UDF 2.50 and
  # 2.60, with a metadata partition; mkudffs makes 2.50 and later only for BD-R).
  for v in cdr:1.50 cdr:2.01 bdr:2.50 bdr:2.60; do
    media=${v%%:*} rev=${v#*:} name=$media-${v#*:}
    rm -f "$name.img"
    truncate -s 64M "$name.img"
    if mkudffs --media-type="$media" --udfrev="$rev" --label="SZ $name" "$name.img" > "out/$name.mkudffs" 2>&1; then
      check_info "$name (empty)" "UDF $rev" "$name.img"
      if sudo mount -t udf -o loop,ro "$name.img" mnt 2> "out/$name.mount"; then
        sudo umount mnt
      else
        echo "note: the kernel does not mount $name: $(tail -1 "out/$name.mount")"
      fi
    else
      bad "$name: mkudffs: $(tail -1 "out/$name.mkudffs")"
    fi
  done

  # A bridge disc from genisoimage: UDF 1.02 and ISO 9660 with Joliet and Rock Ridge.
  python3 "$TREE" populate src --small --no-links
  genisoimage -quiet -udf -J -R -V "SZ BRIDGE" -o bridge.iso src 2> out/genisoimage.log ||
    bad "genisoimage: $(tail -1 out/genisoimage.log)"
  sudo mount -t udf -o loop,ro,unhide bridge.iso mnt
  check bridge.iso mnt
  sudo umount mnt
  check_info "bridge" "UDF 1.02 \+ ISO 9660" bridge.iso
  check_info "bridge as ISO 9660" "ISO 9660 \+" bridge.iso --volume iso9660

  # Samples for the test suite: small volumes with manifests of the mount.
  sample() { # name media revision block-size MiB
    rm -f "$1.img"
    truncate -s "${5}M" "$1.img"
    mkudffs --media-type="$2" --udfrev="$3" --blocksize="$4" --label="SZ $1" "$1.img" > /dev/null &&
      sudo mount -t udf -o loop,rw "$1.img" mnt && {
      sudo python3 "$TREE" populate mnt --tiny
      sudo umount mnt
      sudo mount -t udf -o loop,ro,unhide "$1.img" mnt
      python3 "$TREE" manifest mnt "samples/$1.json"
      sudo umount mnt
      gzip -9 -c "$1.img" > "samples/$1.img.gz"
    }
  }
  sample linux-201 hd 2.01 512 4
  sample linux-sparable cdrw 1.50 2048 6
  # The bridge sample, from a tiny tree.
  python3 "$TREE" populate tiny --tiny --no-links
  genisoimage -quiet -udf -J -R -V "SZ BRIDGE" -o tiny-bridge.iso tiny 2>> out/genisoimage.log &&
    sudo mount -t udf -o loop,ro,unhide tiny-bridge.iso mnt &&
    python3 "$TREE" manifest mnt samples/bridge.json &&
    sudo umount mnt &&
    gzip -9 -c tiny-bridge.iso > samples/bridge.iso.gz
}

macos() {
  sw_vers
  python3 "$TREE" populate src --small
  for rev in 1.02 1.50 2.00 2.01 2.50 2.60; do
    name=mac-${rev/./}
    if ! hdiutil makehybrid -quiet -udf -udf-version "$rev" -udf-volume-name "SZ $rev" \
      -o "$name.iso" src > "out/$name.make" 2>&1; then
      bad "$name: makehybrid: $(tail -1 "out/$name.make")"
      continue
    fi
    dev=$(hdiutil attach -nobrowse -readonly -mountpoint "$W/mnt" "$name.iso" | head -1 | cut -f1 | tr -d ' ')
    check "$name.iso" mnt
    hdiutil detach -quiet "$dev" || hdiutil detach -quiet -force "$dev"
  done
  # newfs_udf formats a blank image with a given revision; if macOS mounts it writable, it
  # is filled and checked like the others.
  for rev in 1.50 2.00 2.01 2.50 2.60; do
    name=newfs-${rev/./}
    hdiutil create -quiet -size 64m -layout NONE -type UDIF "$name.dmg" > /dev/null 2>&1 ||
      { bad "$name: hdiutil create"; continue; }
    dev=$(hdiutil attach -nomount -nobrowse "$name.dmg" | head -1 | cut -f1 | tr -d ' ')
    if ! newfs_udf -r "$rev" -v "SZ $rev" "${dev/disk/rdisk}" > "out/$name.newfs" 2>&1; then
      echo "note: newfs_udf -r $rev: $(tail -1 "out/$name.newfs")"
      hdiutil detach -quiet "$dev"
      continue
    fi
    hdiutil detach -quiet "$dev"
    dev=$(hdiutil attach -nobrowse -mountpoint "$W/mnt" "$name.dmg" | head -1 | cut -f1 | tr -d ' ')
    if touch mnt/.rw-test 2> /dev/null; then
      rm -f mnt/.rw-test
      python3 "$TREE" populate mnt --small
      hdiutil detach -quiet "$dev" || hdiutil detach -quiet -force "$dev"
      dev=$(hdiutil attach -nobrowse -readonly -mountpoint "$W/mnt" "$name.dmg" | head -1 | cut -f1 | tr -d ' ')
      check "$name.dmg" mnt
    else
      echo "note: $name mounts read-only; checking it empty"
      check_info "$name (empty)" "UDF" "$name.dmg"
    fi
    hdiutil detach -quiet "$dev" || hdiutil detach -quiet -force "$dev"
  done

  # A bridge disc: UDF, ISO 9660 and Joliet.
  hdiutil makehybrid -quiet -udf -iso -joliet -o mac-bridge.iso src > out/mac-bridge.make 2>&1 ||
    bad "mac-bridge: makehybrid: $(tail -1 out/mac-bridge.make)"
  NOTIMES=--no-times check mac-bridge.iso src
  check_info "mac-bridge" "\+ ISO 9660" mac-bridge.iso
  check_info "mac-bridge as ISO 9660" "file system +ISO 9660" mac-bridge.iso --volume iso9660
  # The sample: a makehybrid disc from a tiny tree, with a manifest of the mount.
  python3 "$TREE" populate tiny --tiny
  hdiutil makehybrid -quiet -udf -udf-volume-name "SZ MAC" -o tiny-mac.iso tiny &&
    dev=$(hdiutil attach -nobrowse -readonly -mountpoint "$W/mnt" tiny-mac.iso | head -1 | cut -f1 | tr -d ' ') &&
    python3 "$TREE" manifest mnt samples/mac.json &&
    hdiutil detach -quiet "$dev" &&
    gzip -9 -c tiny-mac.iso > samples/mac.iso.gz
}

case "$(uname)" in
  Linux) linux ;;
  Darwin) macos ;;
esac
ls -l samples

echo
echo "$pass passed, $fail failed"
[ "$fail" -eq 0 ]
