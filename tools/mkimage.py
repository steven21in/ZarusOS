#!/usr/bin/env python3
r"""Make the file people write to a USB stick to try Zarus OS and install it (an .iso, and a
.zip with it, a fifth of the size, to download).

    python3 tools/mkimage.py [-o FILE.iso] [--download] [--no-build]

--download   fetch what isn't in the repository first: the protection lists everyone gets
             (the signed ones in zStore), Face ID's networks and, where the browser is in
             this repository, its engine (`zarus.py models`, `engine`)
--no-build   use the kernel already in target/image/
--update     also a .zip of just the system's files, to unpack onto a stick that has Zarus OS on
             it already (replacing what is there): settings, files and installed apps stay

Only the Python standard library is needed, plus Rust for the kernel, which is built without
the development console. What the building PC knows (its trusted publishers, its user name)
doesn't go in: the end of the run looks for it.

What the file is: a disk with one FAT32 partition, the stick as Zarus OS uses it. So Rufus
("DD image"), balenaEtcher, Raspberry Pi Imager or dd write a stick that starts and that keeps
settings and files. A plain ISO can't do that: its file system is read-only. It is an ISO as
well: the same files, at the same places, are also listed in an ISO 9660 file system in front of
the partition. Programs that open an .iso find them there, and so does Rufus when it is told
to copy the files (its "ISO image" mode) instead of writing the disk.

    block 0         partition table (MBR; signature ZSTK, which src/growstick.rs looks for)
    from 32 KiB     ISO 9660: volume descriptors, path tables, folders (plain and Joliet)
    from a MiB on   the FAT32 partition, its files each in one piece

The file system's tables are made for 32 GB, so the first start can let it grow to the size
of the stick. It has 8 KiB clusters: 65525 of them are the fewest a FAT32 may have, 512 MiB.
"""
import argparse
import os
import re
import struct
import subprocess
import sys
import time
import zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import zarus  # noqa: E402  (the list of system files)

NAME = "ZARUSOS"
MIB = 1 << 20
CLUSTER = 8192
GROW_TO = 32_000_000_000 // CLUSTER  # clusters the tables have room for
SPARE = 64 * MIB  # free in the image itself, for a stick that can't grow
# System files that must not leave the PC they were made on.
OURS_ONLY = {"CODEROOT.BIN"}
# Programs that only test the system: of no use to the people who get the image.
TESTS = {"HELLO.EXE", "CTEST.EXE", "WINTEST.EXE", "CXXTEST.EXE", "SEHTEST.EXE", "GPUTEST.EXE", "GPU/VKTEST.EXE"}
# The add-on "Windows programs" in zStore (tools/zstore.py): Wine, and the 3D driver only its
# programs use. Most people never need it, and it is nearly half of everything.
ADDON = ("WINE/", "GPU/")
# Only in a kernel with the development console (src/net.rs).
DEV_CONSOLE = b"LZ-DEV-CONSOLE"
LEAKS = {
    "a Windows user folder": rb"[A-Za-z]:[\\/]+Users[\\/]+(?!Public|Default|user[\\/])[^\\/\s\0\"%<>|:*?]{2,}[\\/]",
    "a secret": rb"gh[pousr]_\w{36}|github_pat_\w{30}|-----BEGIN [A-Z ]*PRIVATE KEY-----\r?\n[A-Za-z0-9+/]{40}",
}


# ---- what goes in ----

def build():
    """The kernel people get: no development console, no folder names of this PC."""
    folder = os.path.join(ROOT, "target", "image")
    with open(os.path.join(ROOT, ".cargo", "config.toml"), encoding="utf-8") as f:
        flags = re.search(r"^rustflags = \[(.*)\]", f.read(), re.M).group(1)
    flags = [m.replace('\\"', '"') for m in re.findall(r'"((?:[^"\\]|\\.)*)"', flags)]
    home = os.environ.get("CARGO_HOME") or os.path.join(os.path.expanduser("~"), ".cargo")
    # (The standard library's own code names the folder Rust is installed in. The last one
    # that fits counts; the person's own folder is there for whatever else is in it.)
    rust = subprocess.run(["rustc", "--print", "sysroot"], cwd=ROOT, check=True, capture_output=True, text=True).stdout.strip()
    flags += [f"--remap-path-prefix={os.path.expanduser('~')}=home", f"--remap-path-prefix={home}=cargo", f"--remap-path-prefix={rust}=rust", f"--remap-path-prefix={ROOT}=src", "-Clink-arg=/PDBALTPATH:kernel.pdb"]
    flags.append("-Awarnings")  # they are for whoever changes the code, and look like errors here
    env = dict(os.environ, CARGO_ENCODED_RUSTFLAGS="\x1f".join(flags))
    subprocess.run(["cargo", "build", "--release", "--no-default-features", "--target-dir", folder], cwd=ROOT, env=env, check=True)


def has_browser():
    """Is the browser in this repository? (Where people get it from zStore, it isn't, and the
    image has no engine for it either.)"""
    return any(name == "BROWSER.EXE" and os.path.exists(os.path.join(ROOT, src)) for name, src in zarus.SYSFILES)


def download():
    for what in (["engine"] if has_browser() else []) + ["models"]:
        subprocess.run([sys.executable, os.path.join(ROOT, "tools", "zarus.py"), what], check=True)
    protection()


def protection():
    """The signed protection lists (tools/zstore.py lists), into target/protect/."""
    import hashlib
    import urllib.request
    import zstore
    folder = os.path.join(ROOT, "target", "protect")
    os.makedirs(folder, exist_ok=True)
    get = lambda url: urllib.request.urlopen(url, timeout=120).read()
    signed = os.path.join(folder, "lists.txt")
    with open(signed, "wb") as f:
        f.write(get(f"{zstore.RAW}/lists.txt"))
    print(zstore.zsign("checklists", signed, *zstore.built_in()))
    with open(signed, encoding="utf-8") as f:
        lines = [ln.split(" ") for ln in f.read().split("\n--\n", 1)[1].splitlines() if ln.startswith("file ")]
    for _, name, size, sha, url in lines:
        to = os.path.join(folder, zarus.PROTECT[name])
        if os.path.exists(to) and zstore.fetch(to) == (int(size), sha):
            continue
        d = get(url)
        if (len(d), hashlib.sha256(d).hexdigest()) != (int(size), sha):
            sys.exit(f"{url} isn't the file that was signed.")
        with open(to, "wb") as f:
            f.write(d)


def lists():
    """{name: file} of the protection lists: the ones that may be passed on (target/protect/),
    never this PC's own (target/feeds/)."""
    return {n: os.path.join(ROOT, "target", "protect", f) for n, f in zarus.PROTECT.items()}


def contents(kernel=None):
    """{path: bytes} of the stick. (`kernel`: another one, for tests.)"""
    kernel = kernel or os.path.join(ROOT, "target", "image", "x86_64-unknown-uefi", "release", "kernel.efi")
    if not os.path.exists(kernel):
        sys.exit("No kernel in target/image: run without --no-build")
    files, missing, browser = {}, [], has_browser()

    def add(name, src):
        with open(os.path.join(ROOT, src), "rb") as f:
            data = f.read()
        files[name] = zarus.lzma.decompress(data) if src.endswith(".xz") else data

    add("EFI/BOOT/BOOTX64.EFI", kernel)
    protect = lists()
    for name, src in [f for f in zarus.SYSFILES if f[0] not in protect] + list(protect.items()) + zarus.models_sysfiles():
        if name in OURS_ONLY | TESTS or name.startswith(ADDON) or (not browser and name.startswith(("BROWSER.", "ENGINE/"))):
            continue
        if os.path.exists(os.path.join(ROOT, src)):
            add("ZARUS/" + name, src)
        else:
            missing.append(name)
    names = []
    if browser:
        try:
            with open(os.path.join(zarus.ENGINE_DIR, "BIGFILES.TXT")) as f:
                names = [line.split(" ")[0] for line in f if line.strip()]
        except OSError:
            missing.append("the browser's engine")
    for name in names:
        add("ZARUS/" + name, os.path.join(zarus.ENGINE_DIR, *name.split("/")[1:]))
    if "ZARUS/MODELS/FACEREC.BIN" not in files:
        missing.append("Face ID's networks")
    # The cameras' driver is under the GPL: its licence and source go wherever it goes.
    source = [name for name, _ in zarus.SYSFILES if name.startswith("CAMDRV/")]
    if "ZARUS/CAMDRV.EXE" in files and (not source or any("ZARUS/" + name not in files for name in source)):
        sys.exit("The cameras' driver (CAMDRV.EXE) is here without all of its source and licence (CAMDRV/): no image made.")
    for name in ("LICENSE", "NOTICE"):
        add(f"ZARUS/{name}.TXT", name)
    if missing:
        print("left out, because it isn't here (--download fetches it): " + ", ".join(missing))
    return files


def look_for_leaks(files):
    import getpass
    pats = dict(LEAKS)
    user = getpass.getuser()
    if user not in ("root", "user", "runner"):
        pats["this PC's user name in a path"] = rb"[\\/](?:Users|home)[\\/]" + re.escape(user.encode()) + rb"[\\/]"
    bad = [f"  {n}: {what}: {m.group()[:80]!r}" for n, d in files.items() for what, p in pats.items() if (m := re.search(p, d, re.I))]
    if DEV_CONSOLE in files["EFI/BOOT/BOOTX64.EFI"]:
        bad.append("  the kernel has the development console")
    # (Whoever builds it: on most PCs that folder has the person's name in it.)
    if m := re.search(rb"[\\/]\.(?:rustup|cargo)[\\/]", files["EFI/BOOT/BOOTX64.EFI"]):
        bad.append(f"  the kernel names the folder Rust is in on this PC: {m.group()!r}")
    if bad:
        sys.exit("No image made. This must not get out:\n" + "\n".join(bad))


# ---- FAT32 ----

class Dir:
    def __init__(self):
        self.files, self.dirs = {}, {}
        self.cluster = 0


def tree(files):
    root = Dir()
    for path in sorted(files):
        *folders, leaf = path.split("/")
        d = root
        for f in folders:
            d = d.dirs.setdefault(f, Dir())
        d.files[leaf] = path
    return root


def folders(d, path=()):
    """Every folder, parents first."""
    yield path, d
    for n in sorted(d.dirs):
        yield from folders(d.dirs[n], path + (n,))


PLAIN = re.compile(r"[A-Z0-9_!#$%&'()@^`{}~-]{1,8}(\.[A-Z0-9_!#$%&'()@^`{}~-]{1,3})?")


def short_names(names):
    """name -> its 11 letters; made up as Windows does where the name doesn't fit."""
    out = {n: n for n in names if PLAIN.fullmatch(n)}
    taken = set(out)
    for n in names:
        if n in out:
            continue
        stem, _, ext = n.upper().rpartition(".") if "." in n.lstrip(".") else (n.upper(), "", "")
        stem, ext = re.sub(r"[^A-Z0-9_-]", "", stem) or "FILE", re.sub(r"[^A-Z0-9_-]", "", ext)[:3]
        k = 1
        while True:
            tail = f"~{k}"
            s = stem[:8 - len(tail)] + tail + (f".{ext}" if ext else "")
            if s not in taken:
                break
            k += 1
        taken.add(s)
        out[n] = s
    return {n: (s.split(".")[0].ljust(8) + (s.split(".") + [""])[1].ljust(3)).encode("ascii") for n, s in out.items()}


def fat_stamp(t):
    return (t.tm_year - 1980) << 9 | t.tm_mon << 5 | t.tm_mday, t.tm_hour << 11 | t.tm_min << 5 | t.tm_sec // 2


def entry(short, attr, cluster, size, stamp):
    d, t = stamp
    return struct.pack("<11sBBBHHHHHHHI", short, attr, 0, 0, t, d, d, cluster >> 16, t, d, cluster & 0xFFFF, size)


def long_name(name, short):
    s = 0
    for c in short:
        s = ((s >> 1) | (s & 1) << 7) + c & 0xFF
    u = name.encode("utf-16-le")
    if len(u) % 26:
        u = (u + b"\0\0").ljust((len(u) + 27) // 26 * 26, b"\xff")
    parts = [u[i:i + 26] for i in range(0, len(u), 26)]
    return b"".join(bytes([k + 1 | (0x40 if k + 1 == len(parts) else 0)]) + p[:10] + b"\x0f\0" + bytes([s]) + p[10:22] + b"\0\0" + p[22:]
                    for k, p in reversed(list(enumerate(parts))))


def fat_folder(d, parent, label, places, files, stamp):
    out = b""
    if parent is None:
        out += entry(label.encode().ljust(11), 0x08, 0, 0, stamp)
    else:
        out += entry(b".".ljust(11), 0x10, d.cluster, 0, stamp) + entry(b"..".ljust(11), 0x10, parent, 0, stamp)
    names = sorted(d.dirs) + sorted(d.files)
    for n, s in short_names(names).items():
        if not PLAIN.fullmatch(n):
            out += long_name(n, s)
        if n in d.dirs:
            out += entry(s, 0x10, d.dirs[n].cluster, 0, stamp)
        else:
            out += entry(s, 0x20, places[d.files[n]], len(files[d.files[n]]), stamp)
    return out


# ---- ISO 9660 ----

def both16(n):
    return struct.pack("<H", n) + struct.pack(">H", n)


def both32(n):
    return struct.pack("<I", n) + struct.pack(">I", n)


def iso_name(n, joliet, is_dir):
    if joliet:
        return n.encode("utf-16-be")
    n = re.sub(r"[^A-Z0-9_.]", "_", n.upper())
    return (n if is_dir else n + ("" if "." in n else ".") + ";1").encode("ascii")


def iso_record(name, at, size, is_dir, t):
    when = bytes([t.tm_year - 1900, t.tm_mon, t.tm_mday, t.tm_hour, t.tm_min, t.tm_sec, 0])
    r = b"\0" + both32(at) + both32(size) + when + bytes([2 if is_dir else 0, 0, 0]) + both16(1) + bytes([len(name)]) + name
    r += b"\0" * (len(r) + 1 & 1)
    return bytes([len(r) + 1]) + r


def iso_system(root, where, files, total, t, room):
    """The ISO's blocks from number 16 on. `where`: path -> ISO block of its data."""
    dirs = list(folders(root))
    dirs.sort(key=lambda p: (len(p[0]), p[0]))
    number = {p: k + 1 for k, (p, _) in enumerate(dirs)}
    at = 16 + 3  # after the plain descriptor, the Joliet one and the end mark
    made = []
    for joliet in (False, True):
        def records(p, d, place):
            up = p[:-1] if p else p
            recs = [iso_record(b"\0", *place[p], True, t), iso_record(b"\1", *place[up], True, t)]
            kids = [(iso_name(n, joliet, True), *place[p + (n,)], True) for n in d.dirs]
            kids += [(iso_name(n, joliet, False), where[f], len(files[f]), False) for n, f in d.files.items()]
            recs += [iso_record(*k, t) for k in sorted(kids)]
            out = b""
            for r in recs:
                if len(out) % 2048 + len(r) > 2048:
                    out = out.ljust(-(-len(out) // 2048) * 2048, b"\0")
                out += r
            return out.ljust(-(-len(out) // 2048) * 2048, b"\0")

        nowhere = {p: (0, 0) for p, _ in dirs}
        sizes = {p: len(records(p, d, nowhere)) for p, d in dirs}
        tables = {}
        length = sum(8 + n + (n & 1) for p, _ in dirs for n in [len(iso_name(p[-1], joliet, True)) if p else 1])
        blocks = -(-length // 2048)
        low, high = at, at + blocks
        at += 2 * blocks
        place = {}
        for p, _ in dirs:
            place[p] = (at, sizes[p])
            at += sizes[p] // 2048
        for big in (False, True):
            b = b""
            for p, _ in dirs:
                n = iso_name(p[-1], joliet, True) if p else b"\0"
                b += bytes([len(n), 0]) + struct.pack(">IH" if big else "<IH", place[p][0], number[p[:-1]]) + n + b"\0" * (len(n) & 1)
            tables[high if big else low] = b
        for p, d in dirs:
            tables[place[p][0]] = records(p, d, place)

        def text(s, n):
            return s.ljust(n // 2).encode("utf-16-be").ljust(n, b"\0") if joliet else s.ljust(n).encode("ascii")

        stamp = time.strftime("%Y%m%d%H%M%S00", t).encode() + b"\0"
        never = b"0" * 16 + b"\0"
        v = (bytes([2 if joliet else 1]) + b"CD001\1\0" + text("", 32) + text(NAME, 32) + bytes(8) + both32(total) +
             (b"%/E" if joliet else b"").ljust(32, b"\0") + both16(1) + both16(1) + both16(2048) + both32(length) +
             struct.pack("<II", low, 0) + struct.pack(">II", high, 0) + iso_record(b"\0", *place[()], True, t))
        assert len(v) == 190
        v += text("", 128) + text("", 128) + text("", 128) + text("ZARUS OS", 128) + text("", 37) * 3 + stamp * 2 + never * 2 + b"\1\0"
        made.append((16 + joliet, v.ljust(2048, b"\0")))
        made += tables.items()
    made.append((18, b"\xffCD001\1".ljust(2048, b"\0")))
    if at * 2048 > room:
        sys.exit("too many files for the ISO's folder area")
    return made


# ---- the image ----

def make(out, files, when=None):
    """Write the image. Returns its size."""
    t = time.gmtime(when)
    root = tree(files)
    dirs = list(folders(root))
    stamp = fat_stamp(t)
    # Clusters: folders first (the top one is number 2), then the files, each in one piece.
    clusters = lambda n: -(-n // CLUSTER)  # noqa: E731
    places = dict.fromkeys(files, 0)
    following, chain = 2, []

    def take(n):
        nonlocal following
        first = following
        following += n
        if n:
            chain.append((first, n))
        return first if n else 0

    parents = {}
    for p, d in dirs:
        parents[p] = d
        size = len(fat_folder(d, None if not p else 0, NAME, places, files, stamp))
        d.cluster = take(clusters(size + 32))
        d.blocks = clusters(size + 32)
    for f, data in files.items():
        places[f] = take(clusters(len(data)))
    count = max(following - 2 + SPARE // CLUSTER, 65525 + 16)
    fat = -(-(GROW_TO + 2) * 4 // 512)
    if count > GROW_TO:
        sys.exit("the files don't fit on a 32 GB stick")
    start = 4 * MIB
    data_at = -(-(32 + 2 * fat) // 2048) * 2048
    reserved = data_at - 2 * fat
    total = -(-(data_at + count * CLUSTER // 512) // 2048) * 2048  # the partition, whole MiB
    count = (total - data_at) * 512 // CLUSTER
    pos = lambda c: start + data_at * 512 + (c - 2) * CLUSTER  # noqa: E731

    boot = bytearray(512)
    boot[:3], boot[3:11] = b"\xEB\x58\x90", b"ZARUSIMG"
    struct.pack_into("<HBHBHHBHHHII", boot, 11, 512, CLUSTER // 512, reserved, 2, 0, 0, 0xF8, 0, 63, 255, start // 512, total)
    struct.pack_into("<IHHIHH", boot, 36, fat, 0, 0, 2, 1, 6)
    boot[64], boot[66] = 0x80, 0x29
    boot[67:71] = struct.pack("<I", int(time.mktime(t)) & 0xFFFFFFFF)
    boot[71:90] = NAME.encode().ljust(11) + b"FAT32   "
    boot[510:] = b"\x55\xAA"
    info = bytearray(512)
    info[:4], info[484:488] = b"RRaA", b"rrAa"
    struct.pack_into("<II", info, 488, count - (following - 2), following)
    info[510:] = b"\x55\xAA"
    table = bytearray(struct.pack("<II", 0x0FFFFFF8, 0x0FFFFFFF) + bytes((following - 2) * 4))
    for first, n in chain:
        for c in range(first, first + n):
            struct.pack_into("<I", table, c * 4, 0x0FFFFFFF if c == first + n - 1 else c + 1)

    size = start + total * 512
    where = {f: pos(places[f]) // 2048 if places[f] else 0 for f in files}
    mbr = bytearray(512)
    mbr[440:444] = b"ZSTK"
    # Active, FAT32: what Windows makes on a stick, and what the firmware looks for.
    mbr[446:462] = struct.pack("<8B2I", 0x80, 0xFE, 0xFF, 0xFF, 0x0C, 0xFE, 0xFF, 0xFF, start // 512, total)
    mbr[510:] = b"\x55\xAA"
    with open(out, "wb") as f:
        f.truncate(size)

        def put(at, data):
            f.seek(at)
            f.write(data)

        put(0, mbr)
        for block, data in iso_system(root, where, files, size // 2048, t, start):
            put(block * 2048, data)
        for k in (0, 6):
            put(start + k * 512, bytes(boot) + bytes(info))
        for k in (0, 1):
            put(start + (reserved + k * fat) * 512, table)
        for p, d in dirs:
            data = fat_folder(d, None if not p else (parents[p[:-1]].cluster if len(p) > 1 else 0), NAME, places, files, stamp)
            assert clusters(len(data) + 32) == d.blocks
            put(pos(d.cluster), data)
        for name, data in files.items():
            if data:
                put(pos(places[name]), data)
    return size


STEPS = """Zarus OS for the first Surface Go (2018, Pentium Gold 4415Y)

1. Write ISO to a USB stick of 2 GB or more, with balenaEtcher or Rufus
   ("DD image"). Everything on the stick is erased. Copying the file onto the
   stick isn't enough.
2. Turn Secure Boot off: hold Volume Up while you switch the Surface on, then
   Security > Secure Boot > None. If Windows is on it, write down your
   BitLocker recovery key first: https://aka.ms/myrecoverykey
3. Start from the stick: hold Volume Down while you switch the Surface on.
   Nothing on the Surface's own drive changes while you try it.
4. If you like it: Settings > Storage > Partitions > Install... puts it next to
   Windows, once Windows has made space for it.

The same with pictures, how to make the space, and how to remove it:
https://github.com/steven21in/ZarusOS/blob/main/INSTALL.md
"""


def pack(iso):
    """The .zip people download: most of the .iso is empty space for the stick."""
    out = os.path.splitext(iso)[0] + ".zip"
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        z.writestr("READ ME.txt", STEPS.replace("ISO", os.path.basename(iso), 1).replace("\n", "\r\n"))
        z.write(iso, os.path.basename(iso))
    return out


def pack_update(iso, files):
    """A .zip to unpack onto a stick that has Zarus OS already. What it doesn't name stays."""
    out = os.path.splitext(iso)[0] + "-update.zip"
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for name, data in files.items():
            z.writestr(name, data)
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("-o", "--out")
    ap.add_argument("--download", action="store_true")
    ap.add_argument("--no-build", action="store_true")
    ap.add_argument("--update", action="store_true")
    a = ap.parse_args()
    if a.download:
        download()
    if not a.no_build:
        build()
    with open(os.path.join(ROOT, "WHATSNEW.txt"), encoding="utf-8") as f:
        version = next(line.split()[0] for line in f if line[0].isdigit())
    out = a.out or os.path.join(ROOT, "target", f"zarus-os-{version}.iso")
    files = contents()
    look_for_leaks(files)
    size = make(out, files)
    print(f"{out}: {size / 1e6:.0f} MB, {len(files)} files")
    for out in [pack(out)] + ([pack_update(out, files)] if a.update else []):
        print(f"{out}: {os.path.getsize(out) / 1e6:.0f} MB")


if __name__ == "__main__":
    main()
