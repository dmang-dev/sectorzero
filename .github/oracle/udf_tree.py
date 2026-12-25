#!/usr/bin/env python3
"""File trees for the UDF cross-check (.github/oracle/udf.sh, udf_windows.ps1).

  udf_tree.py populate DIR [--small|--tiny] [--no-links]   fill DIR with test files
  udf_tree.py fragment DIR N                        two files written in alternating chunks
  udf_tree.py manifest DIR OUT.json                 sizes, SHA-256, link targets, times
  udf_tree.py compare REF GOT [--no-times]          GOT (s0's extraction) must match REF

Runs on Linux, macOS and Windows with the standard library only.
"""
import hashlib
import json
import os
import random
import sys
import unicodedata

# 2001-02-03 04:05:06 UTC and a few others, to check time zones and old dates.
TIMES = [981173106, 1262304000, 1700000000, 315532800]


def write(path, data, mtime=None):
    os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)
    if mtime is not None:
        os.utime(path, (mtime, mtime))


def populate(root, small=False, links=True, tiny=False):
    rnd = random.Random(20261224)
    # Sizes around block boundaries (512, 2048, 4096) and larger files. --tiny keeps the
    # samples kept in the repository small.
    if tiny:
        sizes = [0, 1, 511, 512, 513, 2047, 2048, 2049, 4097, 20000]
    else:
        sizes = [0, 1, 100, 511, 512, 513, 2047, 2048, 2049, 4095, 4096, 4097, 65536, 100000]
        sizes += [1 << 20, 3 * (1 << 20) + 17] if not small else [300000]
    for i, n in enumerate(sizes):
        write(os.path.join(root, "sizes", f"size-{n}.bin"), rnd.randbytes(n), TIMES[i % len(TIMES)])
    write(os.path.join(root, "readme.txt"), b"SectorZero UDF oracle\n", TIMES[0])
    # Names: Latin-1, other scripts (so 16-bit identifiers), long ones, spaces and dots.
    names = ["caf\u00e9.txt", "\u65e5\u672c\u8a9e.txt", "\u0420\u0443\u0441\u0441\u043a\u0438\u0439.txt",
             "\u03b5\u03bb\u03bb\u03b7\u03bd\u03b9\u03ba\u03ac.txt", "with space.txt", "dots.in.name.txt",
             "L" * 200 + ".txt", "trailing-dot-free name (1).txt"]
    for n in names:
        write(os.path.join(root, "names", n), (n + "\n").encode(), TIMES[1])
    # Deep folders and an empty one.
    deep = os.path.join(root, *[f"d{i}" for i in range(10)])
    write(os.path.join(deep, "deep.txt"), b"deep\n", TIMES[2])
    os.makedirs(os.path.join(root, "empty"), exist_ok=True)
    # A folder with many entries, so it takes several blocks.
    count = 300 if small or tiny else 2000
    for i in range(count):
        write(os.path.join(root, "many", f"file-{i:05d}.txt"), f"{i}\n".encode(), TIMES[3])
    if links and hasattr(os, "symlink"):
        try:
            os.symlink("readme.txt", os.path.join(root, "link-to-readme"))
            os.symlink("../sizes/size-1.bin", os.path.join(root, "names", "up-link"))
            os.symlink("/absolute/target", os.path.join(root, "abs-link"))
            os.link(os.path.join(root, "readme.txt"), os.path.join(root, "hard-link.txt"))
        except OSError as e:
            print(f"note: links not made: {e}")


def fragment(root, n):
    """Two files written in alternating 4 KiB chunks, so each is in many extents."""
    rnd = random.Random(7)
    a = open(os.path.join(root, "frag-a.bin"), "wb")
    b = open(os.path.join(root, "frag-b.bin"), "wb")
    for _ in range(n):
        for f in (a, b):
            f.write(rnd.randbytes(4096))
            f.flush()
            os.fsync(f.fileno())
    a.close()
    b.close()


def nfc(s):
    return unicodedata.normalize("NFC", s)


def scan(root):
    """Path (NFC, /-separated) -> details, for everything under root."""
    out = {}
    for dirpath, dirs, files in os.walk(root):
        dirs.sort()
        rel = os.path.relpath(dirpath, root)
        rel = "" if rel == "." else rel.replace(os.sep, "/")
        for name in dirs + files:
            p = os.path.join(dirpath, name)
            key = nfc(f"{rel}/{name}" if rel else name)
            st = os.lstat(p)
            if os.path.islink(p):
                # macOS 15 cannot read back the links makehybrid writes (error 10000).
                try:
                    target = os.readlink(p)
                except OSError:
                    target = None
                out[key] = {"type": "link", "target": target}
                if name in dirs:
                    dirs.remove(name)
            elif name in dirs:
                out[key] = {"type": "dir"}
            else:
                h = hashlib.sha256()
                with open(p, "rb") as f:
                    for chunk in iter(lambda: f.read(1 << 20), b""):
                        h.update(chunk)
                out[key] = {"type": "file", "size": st.st_size, "sha256": h.hexdigest(),
                            "mtime": int(st.st_mtime)}
    # Volume housekeeping that s0 shows but is not part of the test.
    for k in list(out):
        top = k.split("/")[0]
        if top in ("lost+found", "System Volume Information", ".Trashes", ".fseventsd",
                   ".Spotlight-V100", "$RECYCLE.BIN"):
            del out[k]
    return out


def compare(ref, got, times=True):
    a, b = scan(ref), scan(got)
    if not a:
        print(f"nothing to compare: {ref} is empty")
        return 1
    problems = []
    for k in sorted(set(a) | set(b)):
        if k not in b:
            problems.append(f"missing: {k}")
        elif k not in a:
            problems.append(f"extra: {k}")
        else:
            x, y = a[k], b[k]
            if x["type"] == "link" and os.name == "nt":
                continue
            if x["type"] != y["type"]:
                problems.append(f"{k}: {x['type']} vs {y['type']}")
            elif x["type"] == "file":
                if x["size"] != y["size"] or x["sha256"] != y["sha256"]:
                    problems.append(f"{k}: contents differ ({x['size']} vs {y['size']} bytes)")
                elif times and abs(x["mtime"] - y["mtime"]) > 2:
                    problems.append(f"{k}: modified {x['mtime']} vs {y['mtime']}")
            elif x["type"] == "link" and x["target"] is not None and x["target"] != y["target"]:
                problems.append(f"{k}: link to {x['target']!r} vs {y['target']!r}")
    for p in problems[:40]:
        print(p)
    files = sum(1 for v in a.values() if v["type"] == "file")
    print(f"{len(a)} entries ({files} files), {len(problems)} problem(s)")
    return 1 if problems else 0


def main(argv):
    cmd = argv[1]
    if cmd == "populate":
        populate(argv[2], "--small" in argv, "--no-links" not in argv, "--tiny" in argv)
    elif cmd == "fragment":
        fragment(argv[2], int(argv[3]))
    elif cmd == "manifest":
        with open(argv[3], "w", encoding="utf-8") as f:
            json.dump(scan(argv[2]), f, indent=1, ensure_ascii=False, sort_keys=True)
    elif cmd == "compare":
        return compare(argv[2], argv[3], "--no-times" not in argv)
    else:
        print(__doc__)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
