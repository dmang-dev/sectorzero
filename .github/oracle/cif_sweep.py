"""Temporary: which variants of a CIF written by s0 does libmirage accept? Each variant
changes one field (or a few) of the file; libmirage is used as a black box.

    cif_sweep.py <s0-written CIF> <work dir>
"""

import os
import struct
import subprocess
import sys

src, work = sys.argv[1], sys.argv[2]
os.makedirs(work, exist_ok=True)
base = bytearray(open(src, "rb").read())


def chunks(d):
    out, at = [], 0
    while at + 20 <= len(d) and d[at : at + 4] == b"RIFF":
        size = struct.unpack_from("<I", d, at + 4)[0]
        out.append((at, bytes(d[at + 8 : at + 12]), size))
        at += 8 + size
        at += at & 1
    return out


C = {c[1]: c for c in chunks(base)}
info_at, _, info_size = C[b"info"]
ofs_at = C[b"ofs "][0] + 20
n = (info_size - 12) // 2056
T = 0x70  # track record


def put(d, fmt, at, v):
    struct.pack_into(fmt, d, at, v)


variants = {}


def variant(name, *edits):
    d = bytearray(base)
    for fmt, at, v in edits:
        put(d, fmt, at, v)
    variants[name] = d


variant("baseline")
variant("sectors=n", ("<I", T + 4, n))
variant("sectors=n+10", ("<I", T + 4, n + 10))
variant("sectors=n+152", ("<I", T + 4, n + 152))
variant("sectors=n+300", ("<I", T + 4, n + 300))
variant("ofs-offset=chunk", ("<I", ofs_at + 14, info_at))
variant("ofs-offset=data", ("<I", ofs_at + 14, info_at + 20))
variant("ofs-offset=chunk+4", ("<I", ofs_at + 14, info_at + 4))
variant("dao=1", ("<H", T + 0x14, 1))
variant("track+0x0c=1", ("<H", T + 0x0C, 1))
variant("track+0x0e=1", ("<H", T + 0x0E, 1))
variant("track+0x10=1", ("<H", T + 0x10, 1))
variant("track+0x12=1", ("<H", T + 0x12, 1))
variant("track+0x1a=150", ("<H", T + 0x1A, 150))
variant("pregap0", ("<H", T + 0x18, 0))
variant("pregap0,sectors=n", ("<H", T + 0x18, 0), ("<I", T + 4, n))
variant("session-type=1", ("<H", 0x5E + 10, 1))
variant("disc-type=0", ("<H", 0x4E + 10, 0))
# Easy CD Creator 4's longer "ofs " chunk: after the entry, the data start and info end.
d = bytearray(base[:ofs_at - 20])
extra = struct.pack(
    "<HHIIIIIIII", 0x1000, 2, info_at + 20, info_at + 8 + info_size, info_at + 8 + info_size,
    2, info_at + 8 + info_size, info_at + 8 + info_size, 0, 2,
)
entry = base[ofs_at : ofs_at + 22]
payload = entry + extra
d += b"RIFF" + struct.pack("<I", 12 + len(payload)) + b"ofs " + bytes(8) + payload
variants["ofs-long"] = d

script = r"""
import sys, gi
gi.require_version("Mirage", "3.2")
from gi.repository import Mirage
Mirage.initialize()
ctx = Mirage.Context()
ctx.set_debug_mask(0x7FFFFFFF)
try:
    disc = ctx.load_image([sys.argv[1]])
    t = disc.get_track_by_index(0)
    print("LOADED", t.layout_get_length())
except Exception as e:
    print("ERROR", e)
"""
for name, d in variants.items():
    p = os.path.join(work, name + ".cif")
    open(p, "wb").write(d)
    r = subprocess.run(
        [sys.executable, "-c", script, p], capture_output=True, text=True,
        env={**os.environ, "G_MESSAGES_DEBUG": "all"},
    )
    lines = (r.stdout + r.stderr).splitlines()
    result = [l for l in lines if l.startswith(("LOADED", "ERROR"))]
    hints = [l.split("CIF-Parser:")[-1].strip() for l in lines if "computed" in l or "WARNING" in l and "CIF" in l]
    print(f"{name:22} {' '.join(result)[:70]:70} | {' / '.join(hints)[:200]}")
