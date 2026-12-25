#!/usr/bin/env bash
# Black-box check of the Easy CD Creator (CIF) images s0 writes: libmirage (CDEmu's image
# library, used here only as a program, through mirage2iso or its GObject bindings) must read
# the data track of each CIF back as the disc it was made from, and libmagic must recognise
# the file. Sources: discs s0 builds itself, genisoimage ISO 9660 and UDF bridge discs, and a
# mkudffs UDF volume.
#
#   cif.sh <s0> <work dir>
set -u
S0=$(realpath "$1")
W=$2
TREE=$(realpath "$(dirname "$0")/udf_tree.py")
mkdir -p "$W/out" "$W/samples"
cd "$W" || exit 1
pass=0
fail=0
ok() { echo "ok   $1"; pass=$((pass + 1)); }
bad() { echo "FAIL $1"; fail=$((fail + 1)); }

# How libmirage is reached: the mirage2iso program, else Python's GObject bindings.
oracle=""
if command -v mirage2iso > /dev/null; then
  oracle=mirage2iso
elif python3 -c 'import gi; gi.require_version("Mirage", "3.2")' 2> /dev/null; then
  oracle=gi
fi
echo "libmirage through: ${oracle:-nothing}"

# mirage_read CIF ISO: write the 2048-byte user data of the first data track to ISO.
mirage_read() {
  case $oracle in
    mirage2iso) mirage2iso --force "$1" "$2" > "out/$(basename "$1").mirage" 2>&1 ;;
    gi)
      G_MESSAGES_DEBUG=all python3 - "$1" "$2" > "out/$(basename "$1").mirage" 2>&1 << 'EOF'
import sys
import gi
gi.require_version("Mirage", "3.2")
from gi.repository import Mirage

Mirage.initialize()
ctx = Mirage.Context()
ctx.set_debug_mask(0x7FFFFFFF)  # libmirage's own messages, to see why a file is refused
disc = ctx.load_image([sys.argv[1]])
print("medium", disc.get_medium_type(), "sessions", disc.get_number_of_sessions(),
      "tracks", disc.get_number_of_tracks())
track = None
for i in range(disc.get_number_of_tracks()):
    t = disc.get_track_by_index(i)
    print("track", i, "mode", t.get_sector_type(), "start", t.layout_get_start_sector(),
          "length", t.layout_get_length())
    if track is None and t.get_sector_type() != Mirage.SectorType.AUDIO:
        track = t
# Track-relative addresses count the pregap libmirage puts before the data.
start = track.get_track_start()
print("pregap", start)
with open(sys.argv[2], "wb") as out:
    for n in range(track.layout_get_length() - start):
        data = track.get_sector(start + n, False).get_data()[1]
        out.write(bytes(data)[:2048])
EOF
      ;;
    *) return 1 ;;
  esac
}

# check NAME ISO CIF: libmirage reads CIF back as ISO (its length, then the same bytes).
check() {
  local name=$1 iso=$2 cif=$3
  if [ ! -s "$cif" ]; then
    bad "$name: s0 wrote nothing"
    return
  fi
  local magic
  magic=$(file -b "$cif")
  case $magic in
    *"Easy CD Creator"*) ;;
    *)
      bad "$name: libmagic says '$magic'"
      return
      ;;
  esac
  if ! mirage_read "$cif" "out/$name.back.iso"; then
    bad "$name: libmirage could not read it: $(grep -v '^ *$' "out/$(basename "$cif").mirage" | tail -12 | tr '\n' ' ' | cut -c1-1500)"
    return
  fi
  # The disc's own size, rounded up to whole sectors (s0 stores whole sectors).
  local n got
  n=$(( ($(stat -c %s "$iso") + 2047) / 2048 * 2048 ))
  got=$(stat -c %s "out/$name.back.iso")
  if [ "$got" -ne "$n" ]; then
    bad "$name: libmirage reads $got bytes, the disc has $n"
  elif cmp -s "$iso" "out/$name.back.iso" 2>/dev/null || cmp -s -n "$(stat -c %s "$iso")" "$iso" "out/$name.back.iso"; then
    ok "$name: libmirage reads the $n bytes of the disc"
  else
    bad "$name: libmirage's data differs: $(cmp -n "$n" "$iso" "out/$name.back.iso" 2>&1 | head -1)"
  fi
}

python3 "$TREE" populate src --small --no-links

# 1. A disc s0 builds, converted to CIF, and the same disc built straight into a CIF.
"$S0" iso src s0.iso > /dev/null || bad "s0 iso"
"$S0" convert s0.iso s0.cif > out/s0.convert 2>&1 || bad "s0 convert: $(cat out/s0.convert)"
check s0-convert s0.iso s0.cif
# (a build of its own, so its timestamps may differ from s0.iso: compare it with s0's reading)
"$S0" iso src direct.cif > out/direct.build 2>&1 || bad "s0 iso to CIF: $(cat out/direct.build)"
"$S0" convert direct.cif direct.iso > out/direct.convert 2>&1 || bad "s0 convert direct.cif: $(cat out/direct.convert)"
check s0-iso-direct direct.iso direct.cif

# 2. genisoimage discs: ISO 9660 + Joliet + Rock Ridge, and a UDF bridge disc.
genisoimage -quiet -J -R -V "SZ GENISO" -o geniso.iso src 2>> out/genisoimage.log &&
  "$S0" convert geniso.iso geniso.cif > out/geniso.convert 2>&1
check genisoimage geniso.iso geniso.cif
genisoimage -quiet -udf -J -R -V "SZ BRIDGE" -o bridge.iso src 2>> out/genisoimage.log &&
  "$S0" convert bridge.iso bridge.cif > out/bridge.convert 2>&1
check bridge bridge.iso bridge.cif

# 3. A UDF-only volume with 2048-byte blocks.
truncate -s 64M udf.img &&
  mkudffs --media-type=hd --blocksize=2048 --label="SZ UDF" udf.img > out/mkudffs.log 2>&1 &&
  "$S0" convert udf.img udf.cif > out/udf.convert 2>&1
check udf udf.img udf.cif

# 4. s0 extracts the same files from its CIF as from the ISO it came from (names as the
#    disc stores them: Joliet shortens long ones).
rm -rf got-iso got-cif &&
  "$S0" extract s0.iso -o got-iso > /dev/null 2>&1 &&
  "$S0" extract s0.cif -o got-cif > /dev/null 2>&1 &&
  diff -r got-iso got-cif > out/s0-extract.diff 2>&1 &&
  ok "s0 extracts the same files from the CIF as from the ISO" ||
  bad "s0 extract of its own CIF: $(head -3 out/s0-extract.diff | tr '\n' ' ')"

# 5. Things that are not discs are refused.
if ! "$S0" new floppy.ima -f 1440 > out/floppy.new 2>&1; then
  bad "s0 new floppy.ima: $(cat out/floppy.new)"
elif "$S0" convert floppy.ima floppy.cif > out/floppy.convert 2>&1; then
  bad "a floppy was turned into a CIF"
elif grep -q "CIF images of anything but a CD or DVD" out/floppy.convert && [ ! -e floppy.cif ]; then
  ok "a floppy is refused"
else
  bad "a floppy is refused for the wrong reason: $(cat out/floppy.convert)"
fi
"$S0" convert s0.iso s0.cif.gz > out/gz.convert 2>&1
if grep -q "compressed CIF images" out/gz.convert && [ ! -e s0.cif.gz ]; then
  ok "a compressed CIF is refused"
else
  bad "s0.cif.gz: $(cat out/gz.convert)"
fi

# Small samples for a check in WinImage, which reads CIF too.
gzip -9 -c s0.cif > samples/s0.cif.gz
gzip -9 -c geniso.cif > samples/geniso.cif.gz

echo "$pass passed, $fail failed"
[ "$fail" -eq 0 ]
