#!/usr/bin/env python3
r"""Development helper for Zarus OS: network boot server, network console, build loop.

Only the Python standard library is needed. Works on Windows, Linux and macOS.

    python tools/zarus.py serve            network boot server (proxy DHCP + TFTP)
    python tools/zarus.py serve --direct   ... when the Surface is cabled straight to this PC
    python tools/zarus.py log              show the Surface's screen output live
    python tools/zarus.py run "bt"         type a command on the Surface, show the output
    python tools/zarus.py reboot           restart the Surface
    python tools/zarus.py acpidump         save the Surface's ACPI tables to hwdata/acpi/*.aml
    python tools/zarus.py cycle            build, publish for network boot, reboot, show boot log
    python tools/zarus.py sysfiles E:\ZARUS   copy the system files to a folder (a new stick)
    python tools/zarus.py putfile FILE     copy a file (e.g. a program's setup.exe) to \Downloads on the stick
    python tools/zarus.py putapp ZIP|DIR   install a big Windows program on the Surface, file by file
    python tools/zarus.py models           download Face ID's two face models (OpenCV Zoo) for the next cycle

System files: the kernel (EFI\BOOT\BOOTX64.EFI) loads chip firmware, the start-up
animation and the test apps from \ZARUS\ on the stick. `cycle` publishes them
too; the Surface's `update` copies the ones that changed.

Network console protocol (see src/net.rs): the Surface sends its console text to UDP
port 6666 and listens for commands on UDP port 6667.
"""

import argparse
import lzma
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time
import zipfile

LOG_PORT = 6666
CMD_PORT = 6667
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
KERNEL = os.path.join(ROOT, "target", "x86_64-unknown-uefi", "release", "kernel.efi")
TFTP_DIR = os.path.join(ROOT, "target", "netboot")
BOOT_FILE = "BOOTX64.EFI"
READY_TEXT = "Touch the keys to type"
# \ZARUS\ on the stick: name there (8.3) -> source in the repo. Keep in step with
# NAMES in src/sysfiles.rs.
SYSFILES = [
    # Picks one of the two kernels at start-up (apps/starter, src/safeupdate.rs). The kernel
    # only needs it while installing an update, so it isn't in NAMES.
    ("STARTER.EFI", "apps/bin/starter.efi"),
    ("ANIM.BIN", "assets/zarus.bin"),
    ("WIFIFW.BIN", "firmware/ath10k/firmware-6.bin"),
    ("WIFIBRD2.BIN", "firmware/ath10k/board-2.bin"),
    ("WIFIBRD.BIN", "firmware/ath10k/board.bin"),
    ("BTPATCH.BIN", "firmware/qca/rampatch_usb_00000302.bin"),
    ("BTNVM.BIN", "firmware/qca/nvm_usb_00000302.bin"),
    ("MSVCRT.DLL", "apps/bin/msvcrt.dll"),
    ("HELLO.EXE", "apps/bin/hello.exe"),
    ("CTEST.EXE", "apps/bin/ctest.exe"),
    ("USER32.DLL", "apps/bin/user32.dll"),
    ("WINTEST.EXE", "apps/bin/wintest.exe"),
    ("TRACKERS.TXT", "assets/trackers.txt"),
    # Threat lists: made by `feeds` (downloaded, so not in git); skipped when missing.
    ("THREATIP.TXT", "target/feeds/threatip.txt"),
    ("THREATDN.TXT", "target/feeds/threatdn.txt"),
    ("CXXTEST.EXE", "apps/bin/cxxtest.exe"),
    ("SEHTEST.EXE", "apps/bin/sehtest.exe"),
    # The 3D driver's device check (apps/gputest): `wine ZARUS\GPUTEST.EXE`.
    ("GPUTEST.EXE", "apps/bin/gputest.exe"),
    ("CACERTS.PEM", "assets/cacerts.pem"),
    # Known-malware file fingerprints (src/malscan.rs): made by `feeds`, skipped when missing.
    ("MALHASH.BIN", "target/feeds/malhash.bin"),
    # Malware pattern rules (src/yara.rs): made by `rules`, skipped when missing.
    ("RULES.BIN", "target/feeds/rules.bin"),
    # The Draw app's program (apps/draw).
    ("DRAW.EXE", "apps/bin/draw.exe"),
    # The start-up tune (src/sound.rs), made by tools/chime/mktunes.py.
    ("CHIME.WAV", "assets/chime.wav"),
    # The Text Editor's program (apps/editor).
    ("EDITOR.EXE", "apps/bin/editor.exe"),
    # The fonts of themes (src/theme.rs), made by tools/mkthemefonts.py.
    ("FONTS/FIGTREE.BIN", "fonts/figtree/figtree.bin"),
    ("FONTS/GROTESK.BIN", "fonts/grotesk/grotesk.bin"),
    ("FONTS/NUNITO.BIN", "fonts/nunito/nunito.bin"),
    ("FONTS/SERIF.BIN", "fonts/serif/serif.bin"),
    ("FONTS/SOFT.BIN", "fonts/soft/soft.bin"),
    # Publishers this PC's Windows trusts for signing programs (apps/scanner/src/codesign.rs): made
    # from Windows' own certificate store on every publish (`roots`); never in git.
    ("CODEROOT.BIN", "target/feeds/coderoot.bin"),
    # The Gallery's program (apps/gallery).
    ("GALLERY.EXE", "apps/bin/gallery.exe"),
    # The malware scanner's program (apps/scanner).
    ("SCANNER.EXE", "apps/bin/scanner.exe"),
    # Face ID's two networks (apps/faceid).
    ("FACEID.EXE", "apps/bin/faceid.exe"),
    # zStore's program (apps/store).
    ("STORE.EXE", "apps/bin/store.exe"),
    # The program of Files (apps/files).
    ("FILES.EXE", "apps/bin/files.exe"),
    # The program of Settings (apps/settings).
    ("SETTINGS.EXE", "apps/bin/settings.exe"),
    # Fetches new versions of the system (apps/updater).
    ("UPDATER.EXE", "apps/bin/updater.exe"),
    # The cameras' driver (apps/camdrv). It is under the GPL, which wants its text and the
    # driver's source code to go wherever the program goes.
    ("CAMDRV.EXE", "apps/bin/camdrv.exe"),
    ("CAMDRV/COPYING.TXT", "apps/camdrv/COPYING"),
    ("CAMDRV/README.TXT", "apps/camdrv/README.md"),
    ("CAMDRV/CARGO.TOML", "apps/camdrv/Cargo.toml"),
    ("CAMDRV/CARGO.LOCK", "apps/camdrv/Cargo.lock"),
    ("CAMDRV/CONFIG.TOML", "apps/camdrv/.cargo/config.toml"),
    ("CAMDRV/MAIN.RS", "apps/camdrv/src/main.rs"),
    ("CAMDRV/DRIVER.RS", "apps/camdrv/src/driver.rs"),
    ("CAMDRV/CHIPS.RS", "apps/camdrv/src/chips.rs"),
    ("CAMDRV/RECEIVER.RS", "apps/camdrv/src/receiver.rs"),
    ("CAMDRV/PRETEND.RS", "apps/camdrv/src/pretend.rs"),
    ("CAMDRV/SYS.RS", "apps/camdrv/src/sys.rs"),
    ("CAMDRV/CAMLINK.RS", "src/camlink.rs"),
    # The words the on-screen keyboards suggest (src/typing.rs), made by tools/mkwords.py.
    ("WORDS.BIN", "assets/words.bin"),
    # The 3D driver, Mesa's (apps/gpu3d), and its test; read when a program needs them.
    ("GPU/VULKAN-1.DLL", "apps/gpu3d/bin/vulkan-1.dll.xz"),
    ("GPU/VKTEST.EXE", "apps/gpu3d/bin/vktest.exe"),
    ("GPU/LICENSES.TXT", "apps/gpu3d/LICENSES.txt"),
]


# Wine's own Windows DLLs and language files (LGPL 2.1+), for Windows programs run with
# `wine NAME.EXE` on the Surface (src/nt/). Made by `wine` (downloaded, never in git)
# into target/wine/; they go to \ZARUS\WINE\ unmodified apart from the debug
# information being left out, with Wine's licence and copyright file next to them.
WINE_DEB = ("http://archive.ubuntu.com/ubuntu/pool/universe/w/wine/libwine_9.0~repack-4build3_amd64.deb",
            "eb421a3660bfdc090d70ce16b06aadfde1c2bce2593292023e520988f45d009e")
WINE_DLLS = ["ntdll", "kernel32", "kernelbase", "apisetschema", "msvcrt", "ucrtbase", "advapi32", "sechost", "ws2_32",
             "win32u", "user32", "gdi32", "imm32", "ole32", "combase", "rpcrt4", "coml2",
             "wow64", "wow64cpu", "wow64win"]
# 32-bit Windows programs (setup.exe installers are nearly all 32-bit) run on Wine's
# 32-bit DLLs through wow64*.dll above: Ubuntu's i386 libwine, into WINE/I386.
WINE_DEB32 = ("http://archive.ubuntu.com/ubuntu/pool/universe/w/wine/libwine_9.0~repack-4build3_i386.deb",
              "f60c753e22fbc48d3c01821f9ae1788f86550a240559012ccd06f7a957ef2f79")
WINE_DLLS32 = ["ntdll", "kernel32", "kernelbase", "msvcrt", "ucrtbase", "advapi32", "sechost", "win32u", "user32",
               "gdi32", "imm32", "ole32", "combase", "rpcrt4", "coml2", "version", "comctl32", "shell32", "shlwapi",
               "shcore", "oleaut32", "comdlg32", "uxtheme", "ws2_32", "msi", "cabinet", "setupapi", "userenv",
               "msacm32", "winmm", "crypt32", "bcrypt", "dbghelp", "mpr", "netapi32", "winspool.drv", "winhttp",
               "wininet", "urlmon", "wintrust", "imagehlp", "iphlpapi", "dnsapi", "nsi", "jsproxy", "mspatcha",
               "odbccp32", "sxs", "compstui",
               # Often loaded on demand (delay-load) by setup programs and apps.
               "wtsapi32", "msctf", "dwmapi", "propsys", "powrprof", "psapi", "riched20", "riched32", "msftedit",
               "oleacc", "msimg32", "oledlg", "wsock32", "mswsock", "secur32", "netutils", "cryptui", "shfolder",
               "olepro32", "sspicli", "mlang", "wldap32", "normaliz",
               # GDI+ and the image codecs it uses (KeePass and many other programs).
               "gdiplus", "windowscodecs",
               # CryptoAPI's default provider (KeePass and others: CRYPT_LoadProvider).
               "rsaenh"]
# (Names without an extension are .dll.)
# What Chromium's chrome.exe/chrome_elf.dll/chrome.dll import (also delay-loaded), with
# everything those Wine DLLs import in turn (worked out from the package, 2026-12-16).
WINE_DLLS += ["bcrypt", "bcryptprimitives", "cfgmgr32", "comctl32", "comdlg32", "compstui", "credui", "crypt32",
              "cryptui", "d3d11", "d3d12", "dbghelp", "dcomp", "dhcpcsvc", "dnsapi", "dwmapi", "dwrite", "dxgi",
              "esent", "hid", "iphlpapi", "jsproxy", "mf", "mfplat", "mfreadwrite", "mmdevapi", "mpr", "msacm32",
              "ncrypt", "netapi32", "nsi", "oleacc", "oleaut32", "opengl32", "pdh", "propsys", "rtworkq", "secur32",
              "setupapi", "shcore", "shell32", "shlwapi", "tbs", "uiautomationcore", "urlmon", "userenv", "uxtheme",
              "version", "wevtapi", "wined3d", "winhttp", "wininet", "winmm", "winspool.drv", "wintrust", "winusb",
              "wtsapi32",
              # Brave's chrome.dll also needs these (its VPN and Bluetooth parts, 2026-12-19).
              "rasapi32", "bthprops.cpl", "bluetoothapis",
              # Behind api-ms-win-power-base/-setting (Chromium's power monitor).
              "powrprof",
              # CryptoAPI's provider (CryptAcquireContext): saved passwords, root store.
              "rsaenh",
              # Sound for the Windows sound API (mmdevapi): its Linux half is src/nt/audio.rs.
              "winepulse.drv"]
# zlib1.dll for Wine's user32 (Ubuntu's MinGW build of zlib, zlib licence).
ZLIB_DEB = ("http://archive.ubuntu.com/ubuntu/pool/universe/libz/libz-mingw-w64/libz-mingw-w64_1.3.1+dfsg-1_all.deb",
            "eb4ffd7e941578c58a323331b6b6953cef8a0bd61d6e0ba82f1b9b6e66650d16")
# Wine's own fonts (Tahoma, MS Sans Serif, Marlett...: Wine's LGPL designs, not
# Microsoft's), for \ZARUS\WINE\fonts.
FONTS_DEB = ("http://archive.ubuntu.com/ubuntu/pool/universe/w/wine/fonts-wine_9.0~repack-4build3_all.deb",
             "7dcb227d236eed96c707f532dd498ef227da27b2950ee49bbea37efc309e2bcc")
WINE_NLS = ["locale", "l_intl", "sortdefault", "normnfc", "normnfd", "c_1252", "c_437", "c_850", "c_20127", "c_28591"]
ENGINE_DIR = os.path.join(ROOT, "target", "engine")
# An engine built here (tools/buildengine.py), which `cycle` prefers. It isn't for others, so
# whatever is made for the public takes ENGINE_DIR.
OWN_ENGINE_DIR = os.path.join(ROOT, "target", "engine-own")
WINE_DIR = os.path.join(ROOT, "target", "wine")
# The version of the add-on "Windows programs" in zStore that holds them (tools/zstore.py).
# When any of its files changes: 9.0.1 and so on.
WINE_VERSION = "9.0"


def wine_winsxs():
    """Side-by-side copies of Wine's comctl32 (version 6), as a Wine prefix has them.
    Programs whose manifest asks for Microsoft.Windows.Common-Controls 6.0 (Chrome,
    Brave, most GUI programs) can't start without them: Wine's loader stops at the
    first dependent assembly it can't find. Made here from the comctl32.dll files
    `wine`/`wine32` took (the manifest is a resource inside them), no download."""
    out = []
    for sub, arch in (("", "amd64"), ("I386", "x86")):
        dll = os.path.join(WINE_DIR, sub, "comctl32.dll")
        if not os.path.isfile(dll):
            continue
        data = open(dll, "rb").read()
        a = data.find(b"<assembly ")
        b = data.find(b"</assembly>", a)
        m = re.search(rb'version="([0-9.]+)"', data[a:b]) if a >= 0 and b > a else None
        if not m:
            continue
        text = data[a:b + 11].replace(b'processorArchitecture=""', b'processorArchitecture="' + arch.encode() + b'"')
        text = b'<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n' + text + b"\n"
        name = f"{arch}_microsoft.windows.common-controls_6595b64144ccf1df_{m.group(1).decode()}_none_deadbeef"
        d = os.path.join(WINE_DIR, "winsxs")
        os.makedirs(os.path.join(d, "manifests"), exist_ok=True)
        os.makedirs(os.path.join(d, name), exist_ok=True)
        for path, body in ((os.path.join(d, "manifests", name + ".manifest"), text), (os.path.join(d, name, "comctl32.dll"), data)):
            if not os.path.isfile(path) or open(path, "rb").read() != body:
                with open(path, "wb") as f:
                    f.write(body)
            out.append(("WINE/winsxs/" + os.path.relpath(path, d).replace(os.sep, "/"), os.path.relpath(path, ROOT)))
    return out


# Face ID's networks (apps/faceid), from the OpenCV Zoo: YuNet finds
# faces and their landmarks (MIT licence), SFace turns a face into a 128-number vector
# (Apache-2.0). Made by `models` (downloaded, never in git) into target/models/ as our
# own LZNN files (tools/nnconv.py); they go to \ZARUS\MODELS\ with their licences.
MODELS_DIR = os.path.join(ROOT, "target", "models")
_ZOO = "https://media.githubusercontent.com/media/opencv/opencv_zoo/main/models/"
FACE_MODELS = [
    ("FACEDET.BIN", _ZOO + "face_detection_yunet/face_detection_yunet_2023mar.onnx",
     "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4", "YUNET.TXT",
     "https://raw.githubusercontent.com/opencv/opencv_zoo/main/models/face_detection_yunet/LICENSE"),
    ("FACEREC.BIN", _ZOO + "face_recognition_sface/face_recognition_sface_2021dec.onnx",
     "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79", "SFACE.TXT",
     "https://raw.githubusercontent.com/opencv/opencv_zoo/main/models/face_recognition_sface/LICENSE"),
]


def models_sysfiles():
    """(name on the stick under ZARUS, file here) for what `models` made."""
    if not os.path.isdir(MODELS_DIR):
        return []
    return [("MODELS/" + n, os.path.relpath(os.path.join(MODELS_DIR, n), ROOT))
            for n in sorted(os.listdir(MODELS_DIR)) if os.path.isfile(os.path.join(MODELS_DIR, n))]


def cmd_models(args):
    """Download Face ID's two models, check them and convert them to LZNN files."""
    import hashlib
    import urllib.request
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    import nnconv
    shutil.rmtree(MODELS_DIR, ignore_errors=True)
    os.makedirs(MODELS_DIR)
    for name, url, sha, lic_name, lic_url in FACE_MODELS:
        print(f"downloading {url.rsplit('/', 1)[1]} ...")
        with urllib.request.urlopen(url, timeout=120) as r:
            data = r.read()
        if hashlib.sha256(data).hexdigest() != sha:
            sys.exit(f"{url}: the download doesn't match the expected SHA-256: not used")
        out = nnconv.convert(data)
        with open(os.path.join(MODELS_DIR, name), "wb") as f:
            f.write(out)
        with urllib.request.urlopen(lic_url, timeout=60) as r:
            lic = r.read()
        with open(os.path.join(MODELS_DIR, lic_name), "wb") as f:
            f.write(lic)
        print(f"  {name}: {len(out) // 1024} KiB")
    with open(os.path.join(MODELS_DIR, "README.TXT"), "w", newline="\r\n") as f:
        f.write("Face ID's networks, from the OpenCV Zoo (https://github.com/opencv/opencv_zoo),\n"
                "converted unchanged in substance to Zarus OS's own format (tools/nnconv.py:\n"
                "batch norms folded in, weights stored as 16-bit floats).\n"
                "FACEDET.BIN: YuNet face detection (face_detection_yunet_2023mar), by Shiqi Yu\n"
                "and contributors, MIT licence: see YUNET.TXT.\n"
                "FACEREC.BIN: SFace face recognition (face_recognition_sface_2021dec, a\n"
                "MobileFaceNet trained with the SFace loss, https://github.com/zhongyy/SFace),\n"
                "Apache License 2.0: see SFACE.TXT.\n")
    print(f"Face ID models in {MODELS_DIR}; the next `cycle` copies them to \\ZARUS\\MODELS")


def wine_sysfiles():
    """(name on the stick under ZARUS, file here) for what `wine` made."""
    out = []
    for sub in ("", "NLS", "fonts", "I386"):
        d = os.path.join(WINE_DIR, sub)
        if os.path.isdir(d):
            for n in sorted(os.listdir(d)):
                if os.path.isfile(os.path.join(d, n)):
                    out.append(("WINE/" + (sub + "/" if sub else "") + n, os.path.relpath(os.path.join(d, n), ROOT)))
    # Our build of Wine's win32u (windows and drawing in user mode) replaces Wine's
    # system-call-only win32u.dll.
    own = os.path.join("apps", "winegui", "win32u.dll")
    if out and os.path.exists(os.path.join(ROOT, own)):
        out = [(n, own if n == "WINE/win32u.dll" else src) for n, src in out]
    if out:
        out += wine_winsxs()
    return out


def publish_sysfiles(dest, manifest=True):
    """Copy the system files to `dest` (and list them in SYSFILES.TXT for `update`)."""
    import zlib
    os.makedirs(dest, exist_ok=True)
    if os.name == "nt":
        try:
            export_roots()
        except Exception as e:  # noqa: BLE001 - the old list (if any) still works
            print(f"  (trusted publishers not refreshed: {e})")
    lines = []
    for name, src in SYSFILES + wine_sysfiles() + models_sysfiles():
        if not os.path.exists(os.path.join(ROOT, src)):
            how = ", run `roots` on Windows to make it)" if name == "CODEROOT.BIN" else ", run `feeds` to make it)" if "feeds" in src else ")"
            print(f"  (no {src}: {name} left out{how}")
            continue
        with open(os.path.join(ROOT, src), "rb") as f:
            data = f.read()
        if src.endswith(".xz"):
            data = lzma.decompress(data)
        os.makedirs(os.path.dirname(os.path.join(dest, name)), exist_ok=True)
        with open(os.path.join(dest, name), "wb") as f:
            f.write(data)
        lines.append(f"{name} {len(data)} {zlib.crc32(data) & 0xffffffff:08x}")
    if manifest:
        with open(os.path.join(dest, "SYSFILES.TXT"), "w", newline="\n") as f:
            f.write("\n".join(lines) + "\n")
    return lines


# Threat lists for the firewall (src/firewall.rs). Renowned free sources:
#  - Spamhaus DROP: netblocks hijacked or leased by spam / cyber-crime operations
#    ("drop all traffic"). Terms: credit Spamhaus, keep the date and (c) text.
#  - abuse.ch Feodo Tracker: botnet command-and-control server addresses (recommended list).
#  - abuse.ch URLhaus and ThreatFox host files: names serving malware / used by malware.
# abuse.ch stopped keyless URLhaus downloads (HTTP 410, October 2026): with a free
# Auth-Key from auth.abuse.ch in ABUSECH_AUTH_KEY the keyed exports are used, else the
# malware-filter project's mirror of URLhaus (updated twice a day).
# Also (the owner chose 2026-12-14): Phishing.Database active domains (MIT) and The Block
# List Project's ransomware / scam / phishing / malware lists (Unlicense repo, MIT in
# the files). Not malware-filter's phishing-filter (it derives from OpenPhish/PhishTank).
# Each entry: (source, label (licence), url with {key} where the Auth-Key goes, kind).
# The first that works for a source wins. Domain lists are taken in this order until
# DN_CAP names. The domain file is written in a compact form (sorted 8-byte hashes, see
# write_name_hashes), so all ~3 million fit in ~24 MB and need no parsing at start-up.
# (Before: the Block List Project's malware
# list alone has 2.6 million, so it fills what room is left).
FEEDS_IP = [
    ("spamhaus", "Spamhaus DROP", "https://www.spamhaus.org/drop/drop_v4.json", "spamhaus-json"),
    ("spamhaus", "Spamhaus DROP", "https://www.spamhaus.org/drop/drop.txt", "plain"),
    ("feodo", "abuse.ch Feodo Tracker (CC0)", "https://feodotracker.abuse.ch/downloads/ipblocklist_recommended.txt", "plain"),
]
_BLP = "https://raw.githubusercontent.com/blocklistproject/Lists/master/alt-version/"
FEEDS_DN = [
    ("urlhaus", "abuse.ch URLhaus (CC0)", "https://urlhaus-api.abuse.ch/v2/files/exports/{key}/hostfile.txt", "hosts"),
    ("urlhaus", "URLhaus via malware-filter (CC0/MIT)", "https://malware-filter.gitlab.io/malware-filter/urlhaus-filter-hosts.txt", "hosts"),
    ("threatfox", "abuse.ch ThreatFox (CC0)", "https://threatfox-api.abuse.ch/v2/files/exports/{key}/hostfile.txt", "hosts"),
    ("blp-ransomware", "Block List Project ransomware (Unlicense/MIT)", _BLP + "ransomware-nl.txt", "domains"),
    ("blp-scam", "Block List Project scam (Unlicense/MIT)", _BLP + "scam-nl.txt", "domains"),
    ("phishdb", "Phishing.Database active (MIT)", "https://raw.githubusercontent.com/Phishing-Database/Phishing.Database/master/phishing-domains-ACTIVE/phishing-domains-ACTIVE.manifest.txt", "domains"),
    ("blp-phishing", "Block List Project phishing (Unlicense/MIT)", _BLP + "phishing-nl.txt", "domains"),
    ("blp-malware", "Block List Project malware (Unlicense/MIT)", _BLP + "malware-nl.txt", "domains"),
]
DN_CAP = 6_000_000

# Hosting services where anyone can have a site: never listed themselves, and a name
# under them blocks only that site. Keep in step with SHARED in src/firewall.rs.
SHARED_HOSTS = {
    "sites.google.com", "docs.google.com", "drive.google.com", "storage.googleapis.com", "translate.goog", "appspot.com",
    "blogspot.com", "github.io", "githubusercontent.com", "gitlab.io", "firebaseapp.com", "web.app", "pages.dev", "workers.dev",
    "r2.dev", "netlify.app", "vercel.app", "herokuapp.com", "glitch.me", "azurewebsites.net", "blob.core.windows.net",
    "web.core.windows.net", "s3.amazonaws.com", "cloudfront.net", "dropbox.com", "dl.dropboxusercontent.com", "onedrive.live.com",
    "1drv.ms", "sharepoint.com", "ipfs.io", "dweb.link", "cloudflare-ipfs.com", "gateway.pinata.cloud", "weebly.com",
    "weeblysite.com", "wixsite.com", "000webhostapp.com", "wordpress.com", "ngrok.io", "ngrok-free.app", "duckdns.org",
}
# Well-known services that threat lists named by mistake (Netflix's video servers,
# 2026-12-30): never written into the malware list. Keep in step with NEVER_MALWARE in
# src/firewall.rs, which also ignores them in lists already on the device.
NEVER_MALWARE = {"netflix.com", "netflix.net", "nflxvideo.net", "nflxso.net", "nflximg.net", "nflximg.com", "nflxext.com"}
_LABEL_OK = set("abcdefghijklmnopqrstuvwxyz0123456789-_")


def _valid_host(n):
    """Letters, digits, '-' and '_' labels, at least one dot; not a shared host or above one."""
    if len(n) > 253 or "." not in n:
        return False
    for label in n.split("."):
        if not label or len(label) > 63 or label[0] == "-" or label[-1] == "-" or not set(label) <= _LABEL_OK:
            return False
    if n.replace(".", "").isdigit():
        return False
    if any(n == g or n.endswith("." + g) for g in NEVER_MALWARE):
        return False
    return not any(s == n or s.endswith("." + n) for s in SHARED_HOSTS)


def write_name_hashes(path, head, names):
    """THREATDN.TXT compact form (read by src/firewall.rs): '# LZDH1' line, '# key: value'
    header lines, '#END', zero padding to a multiple of 8 bytes, then the sorted first 8
    bytes of SHA-1 of each name as little-endian 64-bit numbers."""
    import hashlib
    hashes = sorted({int.from_bytes(hashlib.sha1(n.encode()).digest()[:8], "little") for n in names})
    text = ("\n".join(["# LZDH1"] + head + [f"# count: {len(hashes)}", "#END"]) + "\n").encode()
    text += b"\0" * (-len(text) % 8)
    with open(path, "wb") as f:
        f.write(text)
        f.write(b"".join(h.to_bytes(8, "little") for h in hashes))
    return len(hashes)


def _fetch(url):
    import urllib.request
    req = urllib.request.Request(url, headers={"User-Agent": "ZarusOS-feeds/1"})
    key = os.environ.get("ABUSECH_AUTH_KEY")
    if key and "abuse.ch" in url:
        req.add_header("Auth-Key", key)
    with urllib.request.urlopen(req, timeout=60) as r:
        text = r.read().decode("utf-8", "replace")
    if url.endswith(".manifest.txt"):
        # A list split into parts (Phishing.Database since 2026): the manifest names
        # them, each beside it.
        base = url.rsplit("/", 1)[0] + "/"
        parts = dict.fromkeys(n.strip() for n in text.splitlines() if n.strip() and "/" not in n and ".." not in n)
        if not parts:
            raise ValueError("empty manifest")
        text = "\n".join(_fetch(base + n) for n in parts)
    return text


def _parse_feed(text, kind):
    import ipaddress
    import json
    out = []
    for line in text.splitlines():
        line = line.strip()
        if kind == "spamhaus-json":
            if not line.startswith("{"):
                continue
            try:
                cidr = json.loads(line).get("cidr")
            except ValueError:
                continue
            if cidr:
                out.append(cidr)
            continue
        line = line.split("#")[0].split(";")[0].strip()
        if not line:
            continue
        words = line.split()
        entry = words[1] if kind == "hosts" and len(words) > 1 and words[0] in ("0.0.0.0", "127.0.0.1") else words[0]
        if kind in ("hosts", "domains"):
            entry = entry.lower().rstrip(".")
            if _valid_host(entry):
                out.append(entry)
        else:
            try:
                net = ipaddress.ip_network(entry, strict=False)
            except ValueError:
                continue
            if net.version == 4:
                out.append(str(net))
    return out


def _strip_pe_debug(data):
    """Leave out a PE file's debug information (.debug_* sections and the COFF symbol
    table, which MinGW puts at the end) without touching anything that is loaded."""
    import struct
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe:pe + 4] != b"PE\0\0":
        return data
    nsec, = struct.unpack_from("<H", data, pe + 6)
    opt_size, = struct.unpack_from("<H", data, pe + 20)
    sec0 = pe + 24 + opt_size
    secs = [data[sec0 + 40 * i:sec0 + 40 * i + 40] for i in range(nsec)]
    # Long names (".debug_info") are "/N" references into the symbol string table.
    def debug(s):
        discardable = struct.unpack_from("<I", s, 36)[0] & 0x0200_0000
        return discardable and (s[:7] == b".debug_" or s[:1] == b"/")
    keep = nsec
    while keep and debug(secs[keep - 1]):
        keep -= 1
    if any(debug(s) for s in secs[:keep]):
        return data  # debug sections in the middle: leave the file as it is
    end = max((struct.unpack_from("<I", s, 20)[0] + struct.unpack_from("<I", s, 16)[0] for s in secs[:keep]), default=len(data))
    out = bytearray(data[:end])
    struct.pack_into("<H", out, pe + 6, keep)
    struct.pack_into("<II", out, pe + 12, 0, 0)  # PointerToSymbolTable, NumberOfSymbols
    for i in range(keep, nsec):
        out[sec0 + 40 * i:sec0 + 40 * i + 40] = bytes(40)
    if keep:
        last = secs[keep - 1]
        va, vsize = struct.unpack_from("<I", last, 12)[0], struct.unpack_from("<I", last, 8)[0]
        align = struct.unpack_from("<I", data, pe + 24 + 32)[0]
        struct.pack_into("<I", out, pe + 24 + 56, (va + vsize + align - 1) // align * align)  # SizeOfImage
    return bytes(out)


def _deb_data(deb):
    """The data.tar of a .deb (an ar archive), uncompressed."""
    import io
    assert deb[:8] == b"!<arch>\n", "not a .deb"
    at = 8
    while at < len(deb):
        name, size = deb[at:at + 16].decode().strip(), int(deb[at + 48:at + 58])
        body = deb[at + 60:at + 60 + size]
        at += 60 + size + (size & 1)
        if name.startswith("data.tar"):
            if name.endswith(".zst"):
                try:
                    from compression import zstd  # Python 3.14+
                    return zstd.decompress(body)
                except ImportError:
                    pass
                try:
                    import zstandard  # pip install zstandard
                    return zstandard.ZstdDecompressor().stream_reader(io.BytesIO(body)).read()
                except ImportError:
                    sys.exit("needs Python 3.14 or newer (or `pip install zstandard`) to unpack the package")
            if name.endswith(".xz"):
                import lzma
                return lzma.decompress(body)
            return body
    raise ValueError("no data.tar in the .deb")


def _fetch_deb(url, sha):
    import hashlib, io, tarfile, urllib.request
    print(f"downloading {url}")
    req = urllib.request.Request(url, headers={"User-Agent": "ZarusOS-wine/1"})
    with urllib.request.urlopen(req, timeout=120) as r:
        deb = r.read()
    if hashlib.sha256(deb).hexdigest() != sha:
        sys.exit("the download doesn't match the expected SHA-256: not used")
    return tarfile.open(fileobj=io.BytesIO(_deb_data(deb)))


def cmd_wine(args):
    """Download Wine's Windows DLLs into target/wine/ for the next `cycle` / `sysfiles`."""
    url, sha = WINE_DEB
    want = {f"usr/lib/x86_64-linux-gnu/wine/x86_64-windows/{d if '.' in d else d + '.dll'}": d if "." in d else f"{d}.dll"
            for d in WINE_DLLS}
    want.update({f"usr/share/wine/nls/{n}.nls": f"NLS/{n}.nls" for n in WINE_NLS})
    want["usr/share/doc/libwine/copyright"] = "COPYRIGHT.TXT"
    want32 = {f"usr/lib/i386-linux-gnu/wine/i386-windows/{f}": f"I386/{f}" for f in (d if "." in d else d + ".dll" for d in WINE_DLLS32)}
    zwant = {"usr/x86_64-w64-mingw32/lib/zlib1.dll": "zlib1.dll",
             "usr/i686-w64-mingw32/lib/zlib1.dll": "I386/zlib1.dll",
             "usr/share/doc/libz-mingw-w64/copyright": "ZLIB.TXT"}
    shutil.rmtree(WINE_DIR, ignore_errors=True)
    os.makedirs(os.path.join(WINE_DIR, "NLS"))
    os.makedirs(os.path.join(WINE_DIR, "fonts"))
    os.makedirs(os.path.join(WINE_DIR, "I386"))
    got = fonts = 0
    for (u, h), names in ((WINE_DEB, want), (WINE_DEB32, want32), (ZLIB_DEB, zwant), (FONTS_DEB, {})):
        tar = _fetch_deb(u, h)
        for m in tar.getmembers():
            name = m.name.lstrip("./")
            if not names and name.startswith("usr/share/wine/fonts/") and m.isfile():
                with open(os.path.join(WINE_DIR, "fonts", name.rsplit("/", 1)[1]), "wb") as f:
                    f.write(tar.extractfile(m).read())
                fonts += 1
                continue
            dest = names.get(name)
            if dest and m.isfile():
                data = tar.extractfile(m).read()
                if dest.endswith((".dll", ".drv", ".cpl")):
                    data = _strip_pe_debug(data)
                with open(os.path.join(WINE_DIR, dest), "wb") as f:
                    f.write(data)
                got += 1
    with open(os.path.join(WINE_DIR, "README.TXT"), "w", newline="\r\n") as f:
        f.write("These files are from Wine 9.0 (https://www.winehq.org), as packaged by Ubuntu\n"
                f"({url}).\nWine is free software under the GNU Lesser General Public License 2.1 or later;\n"
                "see COPYRIGHT.TXT. I386 holds the 32-bit DLLs (from\n"
                f"{WINE_DEB32[0]}).\nThe DLLs are unmodified apart from their debug information\n"
                "being left out. Wine's source code: https://gitlab.winehq.org/wine/wine (tag wine-9.0).\n"
                f"zlib1.dll is zlib 1.3.1 (https://zlib.net) as built by Ubuntu ({ZLIB_DEB[0]}),\n"
                "under the zlib licence: see ZLIB.TXT.\n"
                f"The fonts folder holds Wine's own fonts from {FONTS_DEB[0]}\n"
                "(Wine's designs under the same LGPL licence, not Microsoft's fonts).\n"
                "Zarus OS's own win32u.dll is Wine's win32u code built for Zarus OS (LGPL; the\n"
                "changes and build files are in the Zarus OS source, apps/winegui). It contains\n"
                "FreeType 2.13.2: portions of this software are copyright (C) The FreeType\n"
                "Project (www.freetype.org). All rights reserved.\n")
    total = len(want) + len(want32) + len(zwant)
    print(f"{got} of {total} files and {fonts} fonts in {WINE_DIR}; the next `cycle` copies them to \\ZARUS\\WINE")
    if got != total or fonts < 13:
        sys.exit("some files were missing from the packages")


# The browser's engine: CEF (Chromium, BSD licences) from its official NuGet package, and
# the files of it that apps/engine uses. libcef.dll goes last: the browser looks for it.
# (The public copy of the system comes without the browser.)
HAS_BROWSER = os.path.exists(os.path.join(ROOT, "apps", "bin", "browser.exe"))
CEF_PACKAGE = ("https://api.nuget.org/v3-flatcontainer/chromiumembeddedframework.runtime.win-x64/158.0.7/"
               "chromiumembeddedframework.runtime.win-x64.158.0.7.nupkg",
               "49fa6a4aab2520876c5c6de5b87b5af7f5e1eb0cc43b3cf75210a5491488e212")
# libcef.dll of that package: the one engine that may be given to others (tools/zstore.py).
CEF_DLL_SHA = "75d159c9ed66a0425742e417a9dbda917dc521f9a4275c51c6a9b1690cd23184"
CEF_FILES = [("LICENSE.txt", "LICENSE.txt"), ("CEF/win-x64/locales/en-US.pak", "locales/en-US.pak")] + [
    ("runtimes/win-x64/native/" + n, n)
    for n in ("chrome_elf.dll", "icudtl.dat", "resources.pak", "v8_context_snapshot.bin",
              "chrome_100_percent.pak", "chrome_200_percent.pak", "libcef.dll")]


def cmd_engine(args):
    """Download the browser's engine into target/engine/ for the next `cycle`."""
    if not HAS_BROWSER:
        print("The browser isn't part of this copy: zStore has it.")
        return 0
    import hashlib, tempfile, urllib.request
    url, sha = CEF_PACKAGE
    os.makedirs(ENGINE_DIR, exist_ok=True)
    print(f"downloading {url} (193 MB)")
    with tempfile.TemporaryFile(dir=ENGINE_DIR) as pkg:
        req = urllib.request.Request(url, headers={"User-Agent": "ZarusOS-engine/1"})
        h = hashlib.sha256()
        with urllib.request.urlopen(req, timeout=120) as r:
            while piece := r.read(1 << 20):
                h.update(piece)
                pkg.write(piece)
        if h.hexdigest() != sha:
            sys.exit("the download doesn't match the expected SHA-256: not used")
        with zipfile.ZipFile(pkg) as z:
            keep_engine(ENGINE_DIR, CEF_FILES, z.open)


def keep_engine(folder, files, read):
    """Put the engine's `files`, (source, name) each, into `folder`, with their list
    BIGFILES.TXT, which comes last."""
    import hashlib
    lines = []
    if os.path.exists(os.path.join(folder, "BIGFILES.TXT")):
        os.remove(os.path.join(folder, "BIGFILES.TXT"))
    for src, name in files:
        path = os.path.join(folder, *name.split("/"))
        os.makedirs(os.path.dirname(path), exist_ok=True)
        h, size = hashlib.sha256(), 0
        with read(src) as i, open(path, "wb") as o:
            while piece := i.read(1 << 20):
                h.update(piece)
                o.write(piece)
                size += len(piece)
        lines.append(f"ENGINE/{name} {size} {h.hexdigest()}")
    with open(os.path.join(folder, "BIGFILES.TXT"), "w", newline="\n") as f:
        f.write("\n".join(lines) + "\n")
    print(f"{len(lines)} files in {folder}; the next `cycle` copies them to \\ZARUS\\ENGINE")


def publish_engine(dest):
    """Put what `engine` or tools/buildengine.py made where the Surface fetches it
    (BIGFILES.TXT: `update` writes these to disk as they arrive). Returns how many files."""
    own = os.path.exists(os.path.join(OWN_ENGINE_DIR, "BIGFILES.TXT"))
    folder = OWN_ENGINE_DIR if own else ENGINE_DIR
    if own:
        print(f"the browser's engine is the one built here ({folder})")
    try:
        with open(os.path.join(folder, "BIGFILES.TXT")) as f:
            lines = f.read().split("\n")
    except OSError:
        return 0
    names = [line.split(" ")[0] for line in lines if line]
    for name in names:
        src = os.path.join(folder, *name.split("/")[1:])
        to = os.path.join(dest, *name.split("/"))
        os.makedirs(os.path.dirname(to), exist_ok=True)
        now = os.stat(src)
        if not os.path.exists(to) or (os.path.getsize(to), int(os.path.getmtime(to))) != (now.st_size, int(now.st_mtime)):
            shutil.copy2(src, to)
    shutil.copy(os.path.join(folder, "BIGFILES.TXT"), dest)
    return len(names)


def cmd_wine32(args):
    """Add any missing 32-bit DLLs (WINE_DLLS32) to target/wine/I386, downloading only
    the i386 package; everything else in target/wine is left as it is."""
    if not os.path.isdir(os.path.join(WINE_DIR, "I386")):
        sys.exit(f"{WINE_DIR}\\I386 isn't there: run `wine` first")
    names = {}
    for d in WINE_DLLS32:
        f = d if "." in d else d + ".dll"
        if not os.path.exists(os.path.join(WINE_DIR, "I386", f)):
            names[f"usr/lib/i386-linux-gnu/wine/i386-windows/{f}"] = f"I386/{f}"
    if not names:
        print("every 32-bit DLL is already there; nothing downloaded")
        return
    print("missing:", ", ".join(v[5:] for v in names.values()))
    tar = _fetch_deb(*WINE_DEB32)
    got = 0
    for m in tar.getmembers():
        dest = names.get(m.name.lstrip("./"))
        if dest and m.isfile():
            with open(os.path.join(WINE_DIR, dest), "wb") as f:
                f.write(_strip_pe_debug(tar.extractfile(m).read()))
            got += 1
    print(f"{got} of {len(names)} added to {os.path.join(WINE_DIR, 'I386')}; the next `cycle` copies them to \\ZARUS\\WINE\\I386")
    if got != len(names):
        sys.exit("some files were missing from the package")


# Left out of the lists that other people get: Spamhaus gives DROP away free of charge, but
# its terms (spamhaus.org/drop/terms) grant no licence and can be withdrawn at any time.
NOT_FOR_OTHERS = {"spamhaus"}


def cmd_feeds(args):
    """Download the threat lists into target/feeds/ for the next `cycle` / `sysfiles`.
    With args.public into target/protect/, and only those that may be passed on."""
    import datetime
    public = getattr(args, "public", False)
    dest = os.path.join(ROOT, "target", "protect" if public else "feeds")
    os.makedirs(dest, exist_ok=True)
    now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M")
    ok_all = True
    for fname, feeds in (("threatip.txt", FEEDS_IP), ("threatdn.txt", FEEDS_DN)):
        entries, used, got_names = [], [], set()
        key = os.environ.get("ABUSECH_AUTH_KEY", "").strip()
        for group, name, url, kind in feeds:
            if group in got_names or (public and group in NOT_FOR_OTHERS):
                continue  # a fallback of a source we already have
            if "{key}" in url:
                if not key:
                    print(f"  {name}: skipped (needs ABUSECH_AUTH_KEY, free at auth.abuse.ch)")
                    continue
                url = url.replace("{key}", key)
            try:
                got = _parse_feed(_fetch(url), kind)
            except Exception as e:  # noqa: BLE001 - report and go on with the others
                print(f"  {name}: {url.replace(key, '<key>') if key else url} failed: {str(e).replace(key, '<key>') if key else e}")
                continue
            if not got and not (public and fname == "threatip.txt"):
                print(f"  {name}: gave no entries")
                continue
            # (abuse.ch's list of command servers is empty on days when none is known.)
            got_names.add(group)
            if fname == "threatdn.txt":
                have = set(entries)
                fresh = [e for e in dict.fromkeys(got) if e not in have]
                room = DN_CAP - len(entries)
                if room <= 0:
                    print(f"  {name}: skipped, the list is full ({DN_CAP} names)")
                    continue
                if len(fresh) > room:
                    print(f"  {name}: {len(fresh)} new names, only the first {room} fit")
                    fresh = fresh[:room]
                    name += f" (first {room})"
                print(f"  {name}: {len(fresh)} new names")
                entries += fresh
            else:
                print(f"  {name}: {len(got)} entries")
                entries += got
            used.append(name)
        if not entries and not used:
            ok_all = False
            print(f"{fname}: nothing downloaded; keeping the old file" if os.path.exists(os.path.join(dest, fname)) else f"{fname}: nothing downloaded")
            continue
        entries = sorted(set(entries))
        head = [f"# source: {', '.join(used)}", f"# updated: {now}", ("" if public else "# Spamhaus DROP (c) The Spamhaus Project;\n") + "# abuse.ch data CC0; malware-filter CC0/MIT;",
                "# Phishing.Database MIT; The Block List Project Unlicense/MIT."]
        if fname == "threatdn.txt":
            n = write_name_hashes(os.path.join(dest, fname), head, entries)
            print(f"{fname}: {n} names (compact) -> {os.path.join(dest, fname)}")
            continue
        with open(os.path.join(dest, fname), "w", newline="\n") as f:
            f.write("\n".join(head + [""] + entries) + "\n")
        print(f"{fname}: {len(entries)} entries -> {os.path.join(dest, fname)}")
    if HAS_BROWSER and not public and not fetch_adlists(dest, now):
        ok_all = False
    if not cmd_malhash(dest, now, getattr(args, "malware_file", None)):
        ok_all = False
    if not public:
        print("Now run `python tools/zarus.py cycle` (or `sysfiles`) to put them on the stick.")
    return 0 if ok_all else 1


# What the browser blocks (apps/engine/guard.c): EasyList and EasyPrivacy, by the EasyList
# authors, licensed CC BY-SA 3.0 or later (or GPL v3 or later). Kept unchanged, with their
# headers; the copies are uBlock Origin's, which are whole and up to date.
ADLISTS = "https://raw.githubusercontent.com/uBlockOrigin/uAssets/master/thirdparties/easylist/"


def fetch_adlists(dest, now):
    out = os.path.join(dest, "adblock.txt")
    text = [f"! EasyList and EasyPrivacy (https://easylist.to, CC BY-SA 3.0), fetched {now} UTC"]
    for name in ("easylist.txt", "easyprivacy.txt"):
        try:
            got = _fetch(ADLISTS + name)
        except Exception as e:  # noqa: BLE001 - network, DNS, HTTP errors
            print(f"  {name}: failed ({e}); the browser keeps the lists it has")
            return False
        if not got.startswith("[Adblock") or got.count("\n") < 1000:
            print(f"  {name}: doesn't look like an ad list; the browser keeps the lists it has")
            return False
        text.append(got)
    with open(out, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(text))
    print(f"adblock.txt: {sum(t.count(chr(10)) for t in text)} lines -> {out}")
    return True


# Known-malware file fingerprints for the malware scanner (src/malscan.rs): the SHA-256
# of every sample in abuse.ch MalwareBazaar (CC0). Its full dumps need a free Auth-Key
# (auth.abuse.ch) in ABUSECH_AUTH_KEY, and are made once an hour: don't fetch more often.
# The first address that answers wins; or give a file downloaded by hand from
# https://bazaar.abuse.ch/export/ with --malware-file.
# MalwareBazaar exports (CC0). v2 = the Auth-Key in the path (abuse.ch API docs:
# /v2/files/exports/{api_key}/{file_name}); the keyless /export/ addresses answer 410.
# Names containing "full" are limited per account per UTC day, so the full dump is fetched
# at most every MALHASH_FULL_HOURS; in between, the recent list is added to what we have.
MALHASH_FULL = [
    "https://mb-api.abuse.ch/v2/files/exports/{key}/sha256_full.txt.zip",
    "https://mb-api.abuse.ch/v2/files/exports/{key}/full_sha256.txt",
]
MALHASH_RECENT = [
    "https://mb-api.abuse.ch/v2/files/exports/{key}/sha256_recent.txt",
    "https://mb-api.abuse.ch/v2/files/exports/{key}/recent.csv",
]
MALHASH_FULL_HOURS = 12


def _fetch_whole(url, tries=5, pause=5):
    """All of a large file. A connection cut on the way is taken up again where it broke
    off, if the server can do that and the file is still the same one; else from the start."""
    import http.client
    import time
    import urllib.error
    import urllib.request
    got, tag = b"", None
    for n in range(tries):
        h = {"User-Agent": "ZarusOS-feeds/1"}
        if got and tag:
            h.update({"Range": f"bytes={len(got)}-", "If-Range": tag})
        try:
            with urllib.request.urlopen(urllib.request.Request(url, headers=h), timeout=300) as r:
                if r.status != 206 or not (r.headers.get("Content-Range") or "").startswith(f"bytes {len(got)}-"):
                    got = b""  # (the whole file again)
                tag = r.headers.get("ETag")
                if not tag or tag.startswith("W/"):
                    tag = r.headers.get("Last-Modified")
                size = r.headers.get("Content-Length")
                want = len(got) + int(size) if size else None
                while True:
                    part = r.read(1 << 20)
                    if not part:
                        break
                    got += part
            if want is None or len(got) == want:
                return got
            why = f"{len(got)} of {want} bytes came"
        except urllib.error.HTTPError:
            raise  # (an answer, not a cut: asking again changes nothing)
        except http.client.IncompleteRead as e:
            got += e.partial
            why = "cut off"
        except OSError as e:
            why = type(e).__name__
        if n + 1 < tries:
            print(f"  (cut off after {len(got) >> 10} KiB, going on: {why})")
            time.sleep(pause)
    raise OSError(f"cut off {tries} times, the last time after {len(got) >> 10} KiB")


def _sha256_lines(raw):
    """Every 64-hex-digit word in a MalwareBazaar export (text, or a .zip holding it)."""
    import io
    import re
    import zipfile
    if raw[:2] == b"PK":
        with zipfile.ZipFile(io.BytesIO(raw)) as z:
            raw = b"\n".join(z.read(n) for n in z.namelist() if not n.endswith("/"))
    return {bytes.fromhex(h.decode()) for h in re.findall(rb"\b[0-9a-fA-F]{64}\b", raw)}


def write_malhash(path, head, digests):
    """MALHASH.BIN (read by src/malscan.rs): '# LZMH1' line, '# key: value' header lines,
    '#END', zero padding to a multiple of 8 bytes, then the sorted first 8 bytes of each
    SHA-256 as little-endian 64-bit numbers."""
    keys = sorted({int.from_bytes(d[:8], "little") for d in digests})
    text = ("\n".join(["# LZMH1"] + head + [f"# count: {len(keys)}", "#END"]) + "\n").encode()
    text += b"\0" * (-len(text) % 8)
    with open(path, "wb") as f:
        f.write(text)
        f.write(b"".join(k.to_bytes(8, "little") for k in keys))
    return len(keys)


def _malhash_read(path):
    """(header lines, set of 8-byte keys) from an existing MALHASH.BIN, or ([], set())."""
    try:
        with open(path, "rb") as f:
            raw = f.read()
        end = raw.index(b"#END\n") + 5
        head = raw[:end].decode("utf-8", "replace").splitlines()
        start = end + (-end % 8)
        keys = {raw[i:i + 8] for i in range(start, len(raw) - 7, 8)}
        return head, keys
    except (OSError, ValueError):
        return [], set()


def cmd_malhash(dest, now, local=None):
    import datetime
    out = os.path.join(dest, "malhash.bin")
    digests, used, full_at = set(), None, None
    if local:
        with open(local, "rb") as f:
            digests = _sha256_lines(f.read())
        used, full_at = f"abuse.ch MalwareBazaar (CC0), {os.path.basename(local)}", now
    else:
        key = os.environ.get("ABUSECH_AUTH_KEY", "").strip()
        if not key:
            print("  MalwareBazaar: needs ABUSECH_AUTH_KEY (free at auth.abuse.ch), or --malware-file FILE")
        head, old = _malhash_read(out)
        last_full = next((h[len("# full: "):] for h in head if h.startswith("# full: ")), None)
        try:
            age = datetime.datetime.now(datetime.timezone.utc) - datetime.datetime.strptime(last_full, "%Y-%m-%d %H:%M").replace(tzinfo=datetime.timezone.utc)
            need_full = age > datetime.timedelta(hours=MALHASH_FULL_HOURS) or not old
        except (TypeError, ValueError):
            need_full = True

        def get(urls):
            for url in urls:
                url = url.replace("{key}", key)
                shown = url.replace(key, "<key>")
                try:
                    found = _sha256_lines(_fetch_whole(url))
                except Exception as e:  # noqa: BLE001 - try the next address
                    print(f"  MalwareBazaar: {shown} failed: {str(e).replace(key, '<key>')}")
                    continue
                if found:
                    return found
                print(f"  MalwareBazaar: {shown} gave no fingerprints")
            return set()

        if key and need_full:
            digests = get(MALHASH_FULL)
            if digests:
                used, full_at = "abuse.ch MalwareBazaar (CC0), full list", now
        if key and not digests:
            recent = get(MALHASH_RECENT)
            if recent:
                # Add the last days' samples to the list we already have.
                digests = old | {d[:8] for d in recent}
                full_at = last_full
                used = "abuse.ch MalwareBazaar (CC0), recent samples added" + ("" if old else " (no full list yet)")
                print(f"  MalwareBazaar: {len(recent)} recent samples" + (f" added to {len(old)} (full list from {last_full} UTC)" if old else ""))
    if not digests:
        print("malhash.bin: nothing downloaded; keeping the old file" if os.path.exists(out) else "malhash.bin: nothing downloaded (the scanner still catches the EICAR test file)")
        return False
    head = [f"# source: {used}", f"# updated: {now}"] + ([f"# full: {full_at}"] if full_at else []) + ["# MalwareBazaar data (c) abuse.ch, CC0."]
    n = write_malhash(out, head, digests)
    print(f"malhash.bin: {n} known malware files ({os.path.getsize(out) // 1024} KiB) -> {out}")
    return True


# Malware pattern rules (src/yara.rs, made by tools/yarac.py). Open-licensed sets only:
#  - Neo23x0 signature-base: Detection Rule License 1.1 (keep each rule's author, the set's
#    address and the licence: the file header has them, block messages name the author).
#  - ReversingLabs YARA rules: MIT.
RULE_SETS = [
    ("signature-base", "https://github.com/Neo23x0/signature-base", "yara",
     "DRL 1.1 https://github.com/Neo23x0/signature-base/blob/master/LICENSE"),
    ("reversinglabs", "https://github.com/reversinglabs/reversinglabs-yara-rules", "yara",
     "MIT https://github.com/reversinglabs/reversinglabs-yara-rules/blob/develop/LICENSE"),
]


PROTECT_CREDITS = """Whose work the protection lists of Zarus OS are. Thank you to all of them.

THREATIP.TXT  addresses of servers that command infected computers
  abuse.ch Feodo Tracker (https://feodotracker.abuse.ch), CC0
THREATDN.TXT  sites that spread malware or steal passwords, as short hashes of their names
  abuse.ch URLhaus (https://urlhaus.abuse.ch) and ThreatFox (https://threatfox.abuse.ch), CC0
  malware-filter's copy of URLhaus (https://gitlab.com/malware-filter/urlhaus-filter), CC0 and MIT
  Phishing.Database (https://github.com/Phishing-Database/Phishing.Database), MIT,
    Copyright (c) 2018-2026 Mitchell Krog, Nissar Chababy, Phishing.Database Contributors
  The Block List Project (https://github.com/blocklistproject/Lists), Unlicense and MIT
MALHASH.BIN   known malware files, as short hashes
  abuse.ch MalwareBazaar (https://bazaar.abuse.ch), CC0
RULES.BIN     patterns of malware, made from the rules below; each keeps its author's name
  signature-base (https://github.com/Neo23x0/signature-base), Detection Rule License 1.1
  ReversingLabs (https://github.com/reversinglabs/reversinglabs-yara-rules), MIT

CC0: https://creativecommons.org/publicdomain/zero/1.0/
Some rules name CC BY 4.0 (https://creativecommons.org/licenses/by/4.0/), the Apache License 2.0
(LICENSE.TXT here) or the Open Government Licence 3.0 (https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/).

MIT License, for Phishing.Database, malware-filter and The Block List Project:
Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
associated documentation files (the "Software"), to deal in the Software without restriction,
including without limitation the rights to use, copy, modify, merge, publish, distribute,
sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions: The above copyright notice and this
permission notice shall be included in all copies or substantial portions of the Software.
THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT
NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""


def cmd_rules(args):
    """Fetch the rule sets (git) and make target/feeds/rules.bin for the next cycle.
    With args.public into target/protect/, only the rules that may be passed on, and with them
    LICENSES.TXT: whose work all the lists there are."""
    import datetime
    import subprocess
    try:
        import yara_x  # noqa: F401 - yarac checks every rule with real YARA-X
    except ImportError:
        sys.exit("needs YARA-X for Python: pip install yara-x")
    sys.path.insert(0, os.path.join(ROOT, "tools"))
    import yarac
    src_dir = os.path.join(ROOT, "target", "rulesrc")
    os.makedirs(src_dir, exist_ok=True)
    sources, credits = [], []
    for name, url, sub, licence in RULE_SETS:
        dest = os.path.join(src_dir, name)
        if os.path.isdir(os.path.join(dest, ".git")):
            cmd = ["git", "-C", dest, "pull", "-q", "--depth", "1"]
        else:
            cmd = ["git", "clone", "-q", "--depth", "1", url, dest]
        print(f"  {name}: {'updating' if 'pull' in cmd else 'downloading'} {url}")
        if subprocess.run(cmd).returncode != 0:
            print(f"  {name}: failed; using what's there" if os.path.isdir(dest) else f"  {name}: failed, left out")
            if not os.path.isdir(dest):
                continue
        sources.append((name, os.path.join(dest, sub)))
        credits.append(f"# {name}: {url} ({licence})")
    if not sources:
        sys.exit("no rule sets")
    now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M")
    public = getattr(args, "public", False)
    dest = os.path.join(ROOT, "target", "protect" if public else "feeds")
    os.makedirs(dest, exist_ok=True)
    head = [f"# source: {', '.join(n for n, _ in sources)}", f"# updated: {now}"] + credits
    texts = [] if public else None
    yarac.write(os.path.join(dest, "rules.bin"), head, sources, credits=texts)
    if public:
        for name, *_ in RULE_SETS:
            with open(os.path.join(src_dir, name, "LICENSE"), encoding="utf-8") as f:
                texts.insert(0, f"The rules of {name}:\n\n{f.read().strip()}")
        with open(os.path.join(dest, "licenses.txt"), "w", encoding="utf-8", newline="\n") as f:
            f.write(f"\n\n{'-' * 70}\n\n".join([PROTECT_CREDITS] + texts) + "\n")
        return
    print("Now run `python tools/zarus.py cycle` (or `sysfiles`) to put them on the stick.")


def cmd_protect(args):
    """target/protect/: the lists for the image and for everybody's Update Now
    (tools/zstore.py lists). All four, or it stops: an old one would be signed as new."""
    dest = os.path.join(ROOT, "target", "protect")
    # (The large list of malware files may be fetched only twice a day: what `feeds` got counts.)
    ours, theirs = (os.path.join(ROOT, "target", d, "malhash.bin") for d in ("feeds", "protect"))
    if os.path.exists(ours) and not (os.path.exists(theirs) and os.path.getmtime(theirs) > os.path.getmtime(ours)):
        os.makedirs(dest, exist_ok=True)
        with open(ours, "rb") as a, open(theirs, "wb") as b:
            b.write(a.read())
    args.public = True
    began = time.time()
    cmd_feeds(args)
    cmd_rules(args)
    old = [n for n in PROTECT.values() if not os.path.exists(os.path.join(dest, n)) or os.path.getmtime(os.path.join(dest, n)) < began - 2]
    if old:
        sys.exit("Not all lists came: " + ", ".join(old) + ". The lines above say why.")
    print(f"All lists are in {dest}.")


# What `protect` makes, by the names in \ZARUS\.
PROTECT = {"THREATIP.TXT": "threatip.txt", "THREATDN.TXT": "threatdn.txt", "MALHASH.BIN": "malhash.bin", "RULES.BIN": "rules.bin", "LISTS/LICENSES.TXT": "licenses.txt"}


CODE_SIGNING = "1.3.6.1.5.5.7.3.3"
TIME_STAMPING = "1.3.6.1.5.5.7.3.8"


def export_roots(quiet=True):
    """target/feeds/coderoot.bin for apps/scanner/src/codesign.rs, from this PC's Windows certificate
    store (no download): the roots Windows trusts for code signing or timestamping
    ('R' + purpose bits), its intermediate authorities ('I', to fill gaps in a file's
    own chain) and its Disallowed list ('D'). Format: "LZCR1\n", then per certificate
    kind, purposes, length (u32 LE), DER."""
    import ssl
    import struct
    out, counts = [b"LZCR1\n"], {"R": 0, "I": 0, "D": 0}
    seen = set()

    def add(kind, flags, der):
        if (kind, der) in seen:
            return
        seen.add((kind, der))
        out.append(bytes([ord(kind), flags]) + struct.pack("<I", len(der)) + der)
        counts[kind] += 1

    for der, enc, trust in ssl.enum_certificates("ROOT"):
        if enc != "x509_asn":
            continue
        flags = 3 if trust is True else (1 if CODE_SIGNING in trust else 0) | (2 if TIME_STAMPING in trust else 0)
        if flags:
            add("R", flags, der)
    for der, enc, _ in ssl.enum_certificates("CA"):
        if enc == "x509_asn":
            add("I", 0, der)
    try:
        for der, enc, _ in ssl.enum_certificates("Disallowed"):
            if enc == "x509_asn":
                add("D", 0, der)
    except OSError:
        pass
    dest = os.path.join(ROOT, "target", "feeds")
    os.makedirs(dest, exist_ok=True)
    with open(os.path.join(dest, "coderoot.bin"), "wb") as f:
        f.write(b"".join(out))
    if not quiet:
        print(f"trusted publishers: {counts['R']} root authorities, {counts['I']} intermediate, {counts['D']} on Windows' untrusted list")
    return counts


def cmd_roots(args):
    """Copy Windows' trusted code-signing roots for the install prompt's publisher check."""
    if os.name != "nt":
        sys.exit("needs Windows: the list comes from this PC's own certificate store")
    export_roots(quiet=False)
    print("Now run `python tools/zarus.py cycle` (or `sysfiles`) to put them on the stick.")


def cmd_publish(args):
    """The system files (with SYSFILES.TXT) into the folder `serve` answers from, as `cycle`
    does. `serve` runs it as a fresh process after new threat lists, so it always uses
    the newest list of files."""
    os.makedirs(TFTP_DIR, exist_ok=True)
    print(f"published {len(publish_sysfiles(TFTP_DIR))} system files")


def cmd_sysfiles(args):
    for line in publish_sysfiles(args.dest, manifest=False):
        print("  " + line)
    print(f"copied to {args.dest} (on a new stick this folder is \\ZARUS)")


def local_ip():
    """Our address on the network that leads to the internet (no packet is sent)."""
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        s.connect(("192.0.2.1", 9))
        return s.getsockname()[0]
    except OSError:
        return "0.0.0.0"
    finally:
        s.close()


def all_local_ips():
    ips = set()
    try:
        for info in socket.getaddrinfo(socket.gethostname(), None, socket.AF_INET):
            ips.add(info[4][0])
    except OSError:
        pass
    ips.add(local_ip())
    return [ip for ip in ips if not ip.startswith("127.") and ip != "0.0.0.0"]


# ---------------------------------------------------------------------------
# Network console
# ---------------------------------------------------------------------------

class Console:
    def __init__(self, host=None):
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
        self.sock.bind(("0.0.0.0", LOG_PORT))
        self.host = host
        self.offset = 0
        self.text = ""

    def send(self, command, host=None):
        data = command.encode()
        target = host or self.host
        if target:
            try:
                self.sock.sendto(data, (target, CMD_PORT))
                return
            except OSError:
                pass  # e.g. the Surface has no usable address yet: broadcast instead
        # Broadcast on every network we're on (the Surface accepts broadcast commands).
        for dest in ["255.255.255.255"] + [".".join(ip.split(".")[:3] + ["255"]) for ip in all_local_ips()]:
            try:
                self.sock.sendto(data, (dest, CMD_PORT))
            except OSError:
                pass

    def find(self, timeout):
        """Wait for the Surface to announce itself (or send log text)."""
        if self.host:
            return True
        end = time.time() + timeout
        while time.time() < end:
            self.sock.settimeout(max(0.1, end - time.time()))
            try:
                data, (ip, _) = self.sock.recvfrom(2048)
            except (socket.timeout, ConnectionResetError):
                continue
            if data.startswith(b"LZ"):
                # Before it has an address the Surface sends from 0.0.0.0: we can
                # still talk to it by broadcast, so remember nothing in that case.
                self.host = ip if ip != "0.0.0.0" and not ip.startswith("169.254.") else None
                if self.host is None and not getattr(self, "warned", False):
                    self.warned = True
                    print(f"(the Surface has no proper network address yet ({ip}); is `serve --direct` running?)")
                return True
        return False

    def hello(self):
        self.offset = 0
        self.text = ""
        self.send("hello")

    def pump(self, seconds, echo=True, until=None, until_restart=False):
        """Receive console text for `seconds` (or until `until` appears).

        With `until_restart`, also stop when the Surface has started anew. It announces
        itself every 5 s, but every 2 s while no PC has talked to it since its start."""
        end = time.time() + seconds
        last_hi, quick = 0, 0
        last_gap_request = 0
        gap_asks = 0
        while time.time() < end:
            self.sock.settimeout(0.2)
            try:
                data, (ip, _) = self.sock.recvfrom(4096)
            except (socket.timeout, ConnectionResetError):
                continue
            if self.host and ip != self.host:
                continue
            if self.host is None and ip not in ("0.0.0.0",) and not ip.startswith("169.254."):
                self.host = ip  # it got an address meanwhile
            if data.startswith(b"LZHI"):
                gap = time.time() - last_hi
                last_hi = time.time()
                quick = quick + 1 if 1 < gap < 3.5 else 0
                if until_restart and quick >= 3:
                    return True
                continue
            if not data.startswith(b"LZ") or len(data) < 6:
                continue
            off = struct.unpack("<I", data[2:6])[0]
            body = data[6:]
            if off > self.offset:
                # The Surface drops text the PC already had once its log fills: after
                # a few asks for text it no longer has, carry on from what it sends.
                if gap_asks >= 3:
                    self.offset = off
                    gap_asks = 0
                elif time.time() - last_gap_request > 0.5:
                    self.send(f"from {self.offset}")
                    last_gap_request = time.time()
                    gap_asks += 1
                    continue
                else:
                    continue
            gap_asks = 0
            new = body[self.offset - off:]
            if not new:
                continue
            self.offset += len(new)
            s = new.decode("utf-8", "replace").replace("\x08", "")
            self.text += s
            if echo:
                sys.stdout.write(s)
                sys.stdout.flush()
            if until and any(u in self.text for u in (until if isinstance(until, tuple) else (until,))):
                return True
        return False


def open_console(args):
    c = Console(args.host)
    c.send("hello")
    if not c.find(args.find_timeout):
        sys.exit("Surface not found on the network. Is it running Zarus OS with the "
                 "network adapter plugged in? (Or pass --host IP.)")
    c.hello()
    return c


def cmd_log(args):
    c = open_console(args)
    print(f"[connected to {c.host or 'the Surface (by broadcast)'}; Ctrl+C to stop]")
    try:
        while True:
            c.pump(3600)
    except KeyboardInterrupt:
        pass


def cmd_run(args):
    c = open_console(args)
    c.pump(1.5, echo=False)  # catch up on the log first
    start = len(c.text)
    c.send("run " + args.command)
    c.pump(args.wait, echo=False)
    print(c.text[start:], end="")


def cmd_acpidump(args):
    """Fetch the Surface's DSDT/SSDTs (`acpi dump` on the Surface) and save them as .aml files."""
    import base64
    c = open_console(args)
    c.pump(1.5, echo=False)
    start = len(c.text)
    c.send("run acpi dump")
    if not c.pump(args.wait, echo=False, until="@@AML END"):
        print(c.text[start:][-2000:])
        sys.exit("did not get the whole dump (see above)")
    tables = {}
    for line in c.text[start:].splitlines():
        if not line.startswith("@@AML ") or line.startswith("@@AML END"):
            continue
        _, name, off, total, data = line.split(" ", 4)
        t = tables.setdefault(name, [bytearray(int(total)), set()])
        chunk = base64.b64decode(data)
        t[0][int(off):int(off) + len(chunk)] = chunk
        t[1].add(int(off))
    os.makedirs(args.out, exist_ok=True)
    for name, (buf, offs) in sorted(tables.items()):
        missing = [o for o in range(0, len(buf), 192) if o not in offs]
        path = os.path.join(args.out, name + ".aml")
        with open(path, "wb") as f:
            f.write(buf)
        print(f"{path}: {len(buf)} bytes" + (f", MISSING {len(missing)} chunks" if missing else ""))


def cmd_getfile(args):
    """Fetch a file from the stick's top folder (`sendfile NAME` on the Surface)."""
    import base64
    c = open_console(args)
    c.pump(1.5, echo=False)
    start = len(c.text)
    # The console may send its log again from the start: wait for a NEW end marker.
    before = c.text.count("@@FILE END")
    c.send("run sendfile " + args.name)
    end = time.time() + args.wait
    while time.time() < end and c.text.count("@@FILE END") <= before:
        c.pump(1, echo=False)
    if c.text.count("@@FILE END") <= before:
        print(c.text[start:][-2000:])
        sys.exit("did not get the whole file (see above)")
    buf, offs = None, set()
    for line in c.text.splitlines():
        if not line.startswith("@@FILE ") or line.startswith("@@FILE END"):
            continue
        _, name, off, total, data = line.split(" ", 4)
        if name != args.name.upper():
            continue
        if buf is None:
            buf = bytearray(int(total))
        chunk = base64.b64decode(data)
        buf[int(off):int(off) + len(chunk)] = chunk
        offs.add(int(off))
    if buf is None:
        sys.exit("no file data received")
    missing = [o for o in range(0, len(buf), 192) if o not in offs]
    os.makedirs(args.out, exist_ok=True)
    path = os.path.join(args.out, args.name.upper())
    with open(path, "wb") as f:
        f.write(buf)
    print(f"{path}: {len(buf)} bytes" + (f", MISSING {len(missing)} chunks" if missing else ""))


def cmd_putfile(args):
    """Copy a PC file to \\Downloads on the stick: published for TFTP as PUT/NAME, then
    the Surface is asked to fetch it (`put NAME`, src/net.rs). Needs `serve` running."""
    name = os.path.basename(args.file)
    if not os.path.isfile(args.file):
        sys.exit(f"no such file: {args.file}")
    if any(ch in name for ch in '\\/:*?"<>|') or len(name) > 255:
        sys.exit("that name can't go on the stick")
    dest = os.path.join(TFTP_DIR, "PUT")
    os.makedirs(dest, exist_ok=True)
    shutil.copyfile(args.file, os.path.join(dest, name))
    c = open_console(args)
    c.pump(1.5, echo=False)
    start = len(c.text)
    c.send("put " + name)
    end = time.time() + args.wait
    while time.time() < end:
        c.pump(1, echo=False)
        new = c.text[start:]
        if f"saved Downloads\\{name}" in new:
            print(f"{name}: saved in \\Downloads on the stick")
            return
        if f"[put] {name}:" in new or "no PC known" in new:
            print(new[-1500:])
            sys.exit("the Surface couldn't fetch it (see above)")
    print(c.text[start:][-1500:])
    sys.exit("no answer from the Surface in time (is `serve` running, and the Surface on a build with `put`?)")


def cmd_putapp(args):
    """Install a Windows program on the Surface from a folder or .zip on the PC, unpacked
    here and sent file by file (PUT/NAME/...): the Surface writes each one to disk as it
    arrives, so programs too big for the Files installer (Brave: 268 MB zip, 333 MB DLL)
    fit. It lands in \\Apps\\NAME with an install record, so App Manager can remove it."""
    src = args.source
    name = args.name or os.path.splitext(os.path.basename(src.rstrip("/\\")))[0]
    if any(ch in name for ch in '\\/:*?"<>|') or not name.strip():
        sys.exit("that name can't go on the stick")
    dest = os.path.join(TFTP_DIR, "PUT", name)
    shutil.rmtree(dest, ignore_errors=True)
    if os.path.isdir(src):
        shutil.copytree(src, dest)
    elif zipfile.is_zipfile(src):
        with zipfile.ZipFile(src) as z:
            for info in z.infolist():
                parts = [p for p in info.filename.replace("\\", "/").split("/") if p not in ("", ".")]
                if any(p == ".." or ":" in p for p in parts):
                    sys.exit(f"unsafe name in the zip: {info.filename}")
            z.extractall(dest)
    else:
        sys.exit(f"not a folder or .zip: {src}")
    # A zip holding one top folder: install what is inside it.
    top = os.listdir(dest)
    if len(top) == 1 and os.path.isdir(os.path.join(dest, top[0])) and not args.keep_top:
        inner = os.path.join(dest, top[0])
        for n in os.listdir(inner):
            shutil.move(os.path.join(inner, n), dest)
        os.rmdir(inner)
    dirs, files = [], []
    for dp, dn, fn in os.walk(dest):
        rel = os.path.relpath(dp, dest)
        dn.sort()
        if rel != ".":
            dirs.append(rel.replace(os.sep, "\\"))
        for f in sorted(fn):
            files.append(os.path.join(rel, f).replace(os.sep, "\\").removeprefix(".\\"))
    exe = args.exe
    if not exe:
        exes = [f for f in files if "\\" not in f and f.lower().endswith(".exe")]
        if not exes:
            sys.exit("no .exe at the top: say which with --exe")
        exe = next((e for e in exes if e.lower().startswith(name.lower())), exes[0])
    total = sum(os.path.getsize(os.path.join(dest, f.replace("\\", os.sep))) for f in files)
    with open(os.path.join(dest, "LIST.TXT"), "w", encoding="utf-8") as f:
        f.write(f"exe {exe}\n")
        f.writelines(f"dir {d}\n" for d in dirs)
        f.writelines(f"file {x}\n" for x in files)
    print(f"{name}: {len(files)} files, {total >> 20} MiB, starts {exe}")
    c = open_console(args)
    c.pump(1.5, echo=False)
    start = len(c.text)
    c.send("putapp " + name)
    end = time.time() + args.wait
    while time.time() < end:
        c.pump(1, echo=False)
        new = c.text[start:]
        if f"[putapp] installed {name}" in new:
            print(f"{name}: installed on the Surface")
            shutil.rmtree(dest, ignore_errors=True)
            return
        if f"[putapp] {name}:" in new or "no PC known" in new:
            print(new[-1500:])
            sys.exit("the Surface couldn't install it (see above)")
    print(c.text[start:][-1500:])
    sys.exit("no answer from the Surface in time")


def cmd_reboot(args):
    c = open_console(args)
    c.send("reboot")
    print("reboot sent")


def ui_tests_before_install(args):
    """Run the automatic UI tests (tools/uitest.py) in QEMU before a build goes to the
    Surface. A failure stops the install; without QEMU on this PC they are skipped."""
    if args.skip_uitest:
        print("UI tests skipped (--skip-uitest)")
        return
    qemu = os.environ.get("QEMU") or shutil.which("qemu-system-x86_64") or next(
        (p for p in (r"C:\Program Files\qemu\qemu-system-x86_64.exe",) if os.path.exists(p)), None)
    if not qemu:
        print("UI tests skipped: QEMU isn't installed on this PC (see tools/uitest.py)")
        return
    print("running the UI tests in QEMU before installing...")
    env = dict(os.environ, QEMU=qemu)
    r = subprocess.run([sys.executable, os.path.join(ROOT, "tools", "uitest.py"), "--no-build"], cwd=ROOT, env=env)
    if r.returncode != 0:
        sys.exit("UI tests failed, so nothing was installed (report: target/uitest/report.html; "
                 "`cycle --skip-uitest` installs anyway)")


# What src/safeupdate.rs says at a start after an update.
FIRST_START = "first start of this build"
NEW_WORKS = "this build works"
WENT_BACK = "went back to this one"


def wait_for_shell(c, seconds):
    """Show the start-up log until the shell is ready. A start that crashed is followed by
    another, whose log begins anew."""
    given = c.host
    end = time.time() + seconds
    heard = time.time()
    while time.time() < end:
        if c.offset == 0 or time.time() - heard > 8:
            c.host = given  # its address can change on the way: ask everyone again
            c.hello()
            heard = time.time()
        before = c.offset
        if c.pump(2, echo=True, until=READY_TEXT):
            return True
        if c.offset > before:
            heard = time.time()
            if FIRST_START in c.text:
                end = max(end, heard + 240)
    return False


def cmd_cycle(args):
    if not args.no_build:
        print("building...")
        r = subprocess.run(["cargo", "build", "--release", "--features", "dev-console"], cwd=ROOT)
        if r.returncode != 0:
            sys.exit("build failed")
    ui_tests_before_install(args)
    os.makedirs(TFTP_DIR, exist_ok=True)
    shutil.copy(KERNEL, os.path.join(TFTP_DIR, BOOT_FILE))
    publish_sysfiles(TFTP_DIR)
    engine = publish_engine(TFTP_DIR)
    if engine:
        print(f"published the browser's engine ({engine} files)")
    print(f"published {os.path.join(TFTP_DIR, BOOT_FILE)} and {len(SYSFILES) + len(wine_sysfiles()) + len(models_sysfiles())} system files")
    # The Surface fetches the build from us over TFTP: serve it here unless
    # `serve` is already running in another window.
    srv = BootServer(args.host and "0.0.0.0" or "0.0.0.0", False, False)
    try:
        probe = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        probe.bind(("0.0.0.0", 69))
        probe.close()
        threading.Thread(target=srv.tftp_loop, daemon=True).start()
        time.sleep(0.2)
    except OSError:
        pass  # port taken: `serve` is running and will answer
    c = Console(args.host)
    c.send("hello")
    if c.find(5):
        c.hello()
        c.pump(1.0, echo=False)
        c.send("update")
        print(f"update sent to {c.host or 'the Surface'}: it downloads the build, writes it to its stick and restarts")
        start = len(c.text)
        # The browser's engine (345 MB) takes minutes the first time.
        # The line about restarting can get lost, so a new start counts as well.
        done = c.pump(1800 if engine else 120, until=("Restarting into the new build", "applied without restarting"), until_restart=True)
        progress = c.text[start:]
        if "applied without restarting" in progress:
            # Only system files changed: the Surface took them live, no restart.
            print("\n[update applied without a restart]")
            return
        if "Restarting into the new build" not in progress:
            # The console is UDP, so the line can get lost: carry on and see whether
            # the Surface comes back with the new build.
            if done:
                print("\n(it has restarted)")
            elif "failed" in progress.lower() or "error" in progress.lower():
                sys.exit("\nthe update didn't finish (see above)")
            else:
                print("\n(no 'Restarting' line seen; waiting for the Surface anyway)")
        old = c.host
        c.host = None
        time.sleep(3)
    else:
        print("Surface not running Zarus OS right now; switch it on and I'll wait.")
        old = None
    # Forget anything the old boot sent, then keep saying hello until the new boot
    # answers (it may take a while: the firmware tries other boot entries first).
    c.sock.settimeout(0)
    try:
        while True:
            c.sock.recvfrom(4096)
    except (BlockingIOError, socket.timeout, OSError):
        pass
    c.host, c.offset, c.text = args.host, 0, ""
    ok = wait_for_shell(c, args.timeout)
    # A new build is on trial (src/safeupdate.rs): stay until it has shown that it works,
    # or until the old one is back.
    while ok and FIRST_START in c.text and NEW_WORKS not in c.text and not c.pump(30, echo=True, until=NEW_WORKS):
        print("\n(it stopped answering: asking again)")
        c.host, c.offset, c.text = args.host, 0, ""
        ok = wait_for_shell(c, 240)
    if ok:
        c.pump(1, echo=True)  # the last few lines after the prompt
    print()
    if old and c.host and c.host != old:
        print(f"(new address {c.host})")
    if WENT_BACK in c.text:
        sys.exit("[the new build didn't start: the Surface went back to the one before]")
    print("[boot finished]" if ok else "[timed out: the Surface didn't come back with a shell prompt]")


# ---------------------------------------------------------------------------
# Network boot: DHCP (proxy or full) + TFTP
# ---------------------------------------------------------------------------

def dhcp_options(data):
    opts = {}
    i = 240
    while i < len(data) and data[i] != 255:
        if data[i] == 0:
            i += 1
            continue
        code, ln = data[i], data[i + 1]
        opts[code] = data[i + 2:i + 2 + ln]
        i += 2 + ln
    return opts


def dhcp_reply(req, kind, yiaddr, server_ip, extra_opts, boot=True):
    xid, flags, chaddr = req[4:8], req[10:12], req[28:44]
    p = bytearray(240)
    p[0], p[1], p[2] = 2, 1, 6
    p[4:8] = xid
    p[10:12] = flags
    p[16:20] = socket.inet_aton(yiaddr)
    p[20:24] = socket.inet_aton(server_ip)
    p[28:44] = chaddr
    if boot:
        p[108:108 + len(BOOT_FILE)] = BOOT_FILE.encode()
    p[236:240] = bytes([99, 130, 83, 99])
    o = bytearray([53, 1, kind, 54, 4]) + socket.inet_aton(server_ip)
    for code, val in extra_opts:
        o += bytes([code, len(val)]) + val
    o.append(255)
    return bytes(p + o)


class _JobOutput:
    """stdout for `serve`: everything still goes to the window; what the lists job
    prints is also kept, for the Surface to show (LZFEEDS/STATUS)."""

    def __init__(self, real, job):
        self.real, self.job = real, job

    def write(self, text):
        self.real.write(text)
        if threading.current_thread() is self.job.thread:
            self.job.take(text)
        return len(text)

    def flush(self):
        self.real.flush()


class ListsJob:
    """Settings > Firewall > Update Now on the Surface: Zarus OS can't download over
    HTTPS yet, so it asks `serve` (TFTP name LZFEEDS/START) to run `feeds` and `rules`
    here, polls LZFEEDS/STATUS ("running" / "done" / "failed", then the latest lines),
    and copies the new files listed in SYSFILES.TXT."""

    def __init__(self):
        self.state, self.lines, self.thread, self.finished = "idle", [], None, 0.0
        self.notes = []  # what went wrong, kept even when it scrolls out of `lines`
        self.partial = ""
        self.lock = threading.Lock()

    def take(self, text):
        with self.lock:
            self.partial += text
            *done, self.partial = self.partial.split("\n")
            self.lines += [line.rstrip() for line in done if line.strip()]
            self.lines = self.lines[-40:]
            for line in done:
                if any(w in line for w in ("needs ", "failed", "nothing downloaded")) and line.strip() not in self.notes:
                    self.notes.append(line.strip())

    def start(self):
        with self.lock:
            if self.state == "running":
                return "running\nalready downloading"
            # abuse.ch makes its full lists once an hour: don't fetch more often.
            if self.state == "done" and time.time() - self.finished < 3600:
                mins = int((time.time() - self.finished) / 60)
                self.lines.append(f"(the PC fetched them {mins} min ago; not again within the hour)")
                return "done\n" + "\n".join(self.notes + self.lines[-12:])
            self.state, self.lines, self.partial, self.notes = "running", ["starting"], "", []
            self.thread = threading.Thread(target=self.run, daemon=True)
            self.thread.start()
        return "running\nstarting"

    def status(self):
        with self.lock:
            return f"{self.state}\n" + "\n".join(self.notes + self.lines[-12:])

    def run(self):
        # Each step runs as a fresh `zarus.py`, read from disk now, so a `serve` that has
        # been open for days still uses today's list of files and feeds, with no restart.
        ok = True
        try:
            print("Surface asked for new threat lists: running `feeds`")
            if self.step("feeds") != 0:
                print("some lists failed (see above); the rest are used")
            print("pattern rules: running `rules`")
            if self.step("rules") != 0:
                print("pattern rules: not updated (see above)")
            if self.step("publish") != 0:
                raise RuntimeError("publishing the system files failed")
            print("lists ready for the Surface")
        except Exception as e:  # noqa: BLE001 - reported to the Surface
            ok = False
            print(f"failed: {e}")
        with self.lock:
            self.state, self.finished = ("done" if ok else "failed"), time.time()

    def step(self, cmd):
        """Run `zarus.py CMD` and pass on what it prints; returns its exit code."""
        env = dict(os.environ, PYTHONUNBUFFERED="1", PYTHONIOENCODING="utf-8")
        p = subprocess.Popen([sys.executable, os.path.abspath(__file__), cmd], cwd=ROOT, env=env,
                             stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                             encoding="utf-8", errors="replace")
        for line in p.stdout:
            print(line, end="")
        return p.wait()


LISTS_JOB = ListsJob()


class BootServer:
    def __init__(self, server_ip, direct, verbose):
        self.ip = server_ip
        self.direct = direct
        self.verbose = verbose
        self.leases = {}
        self.recent = {}
        base = server_ip.rsplit(".", 1)[0]
        self.pool = [f"{base}.{n}" for n in range(100, 200)]
        # Broadcast replies must leave through the interface facing the Surface, not
        # the PC's default one (e.g. Wi-Fi): send them from a socket bound to our IP.
        self.sender = None
        if server_ip != "0.0.0.0":
            try:
                snd = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
                snd.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                snd.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
                snd.bind((server_ip, 67))
                self.sender = snd
            except OSError as e:
                print(f"note: can't bind {server_ip}:67 for sending ({e}); using the default interface")

    def log(self, msg):
        print(time.strftime("%H:%M:%S"), msg, flush=True)

    def lease(self, mac):
        if mac not in self.leases:
            self.leases[mac] = self.pool[len(self.leases) % len(self.pool)]
        return self.leases[mac]

    def handle_dhcp(self, sock, data, src):
        if len(data) < 240 or data[0] != 1 or data[236:240] != bytes([99, 130, 83, 99]):
            return
        opts = dhcp_options(data)
        kind = opts.get(53, b"\0")[0]
        # The same broadcast can arrive on two of our sockets: answer it once.
        key = (bytes(data[4:8]), kind, src[1])
        now = time.time()
        if self.recent.get(key, 0) > now - 1:
            return
        self.recent = {k: t for k, t in self.recent.items() if t > now - 5}
        self.recent[key] = now
        vendor = opts.get(60, b"")
        pxe = vendor.startswith(b"PXEClient")
        mac = data[28:34].hex(":")
        if not pxe and not self.direct:
            return  # the router gives out addresses; we only add boot information
        extra = []
        if pxe:
            extra += [(60, b"PXEClient"), (43, bytes([6, 1, 8, 255]))]
            if 97 in opts:
                extra.append((97, opts[97]))
        extra += [(66, self.ip.encode()), (67, BOOT_FILE.encode())]
        if self.direct:
            yi = self.lease(mac)
            extra = [(1, socket.inet_aton("255.255.255.0")), (51, struct.pack(">I", 3600))] + extra
        else:
            yi = "0.0.0.0"
        if kind == 1:
            reply = dhcp_reply(data, 2, yi, self.ip, extra, boot=pxe)
            self.log(f"DHCP offer to {mac} ({'network boot' if pxe else 'Zarus OS'}){' ' + yi if self.direct else ''}")
        elif kind == 3:
            reply = dhcp_reply(data, 5, yi, self.ip, extra, boot=pxe)
            self.log(f"DHCP ack to {mac}")
        else:
            return
        dest = src if src[0] != "0.0.0.0" and src[1] == 68 and not self.direct else ("255.255.255.255", 68)
        if src[1] == 4011 or (src[0] != "0.0.0.0" and src[1] != 68):
            dest = src  # proxy DHCP request on port 4011: answer directly
        out = self.sender or sock
        try:
            out.sendto(reply, dest)
        except OSError as e:
            self.log(f"DHCP send failed: {e}")

    def dhcp_loop(self, port, sock=None):
        s = sock
        if s is None:
            s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            s.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
            try:
                s.bind(("0.0.0.0", port))
            except OSError as e:
                self.log(f"can't listen on UDP {port}: {e}")
                return
        while True:
            try:
                data, src = s.recvfrom(4096)
            except (ConnectionResetError, OSError):
                continue
            self.handle_dhcp(s, data, src)

    def tftp_loop(self):
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            s.bind(("0.0.0.0", 69))
        except OSError as e:
            self.log(f"can't listen on TFTP port 69: {e}")
            return
        busy = {}  # (client, request) -> its sending thread
        while True:
            try:
                data, src = s.recvfrom(2048)
            except (ConnectionResetError, OSError):
                continue
            if data[:2] == b"\0\1":
                # The same request again while we're still answering it (the Surface
                # resends after 1 s when we're slow, e.g. while `rules` compiles): the
                # first answer is on its way, so a second transfer would only confuse it.
                key = (src, data)
                busy = {k: t for k, t in busy.items() if t.is_alive()}
                if key in busy:
                    continue
                t = threading.Thread(target=self.tftp_send, args=(data, src), daemon=True)
                busy[key] = t
                t.start()

    def tftp_send(self, req, client):
        parts = req[2:].split(b"\0")
        name = parts[0].decode(errors="replace").lstrip("/\\")
        opts = {parts[i].decode().lower(): parts[i + 1].decode() for i in range(2, len(parts) - 1, 2) if parts[i]}
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.bind((self.ip if self.ip != "0.0.0.0" else "0.0.0.0", 0))
        s.settimeout(1.0)
        # Plain names, or WINE/NAME and WINE/NLS/NAME (folders under \ZARUS).
        parts = [p for p in name.replace("\\", "/").split("/")]
        if any(p in ("", ".", "..") or ":" in p for p in parts):
            parts = [os.path.basename(name)]
        path = os.path.join(TFTP_DIR, *parts)
        virtual = {"LZFEEDS/START": LISTS_JOB.start, "LZFEEDS/STATUS": LISTS_JOB.status}.get("/".join(parts).upper())
        if virtual:
            data = virtual().encode()
        elif not os.path.isfile(path):
            s.sendto(b"\0\5\0\1File not found\0", client)
            self.log(f"TFTP {client[0]} asked for missing {name}")
            return
        else:
            with open(path, "rb") as f:
                data = f.read()
        blksize = 512
        oack = []
        if "blksize" in opts:
            blksize = max(8, min(int(opts["blksize"]), 1468))
            oack.append(("blksize", str(blksize)))
        if "tsize" in opts:
            oack.append(("tsize", str(len(data))))

        def exchange(packet, want_block):
            for _ in range(8):
                s.sendto(packet, client)
                try:
                    while True:
                        ack, addr = s.recvfrom(1024)
                        if addr != client:
                            continue
                        if ack[:2] == b"\0\5":
                            return None  # client aborted (normal after a size query)
                        if ack[:2] == b"\0\4" and struct.unpack(">H", ack[2:4])[0] == want_block & 0xFFFF:
                            return True
                except socket.timeout:
                    continue
            return False

        if oack:
            pkt = b"\0\6" + b"".join(k.encode() + b"\0" + v.encode() + b"\0" for k, v in oack)
            r = exchange(pkt, 0)
            if not r:
                if r is None:
                    self.log(f"TFTP {client[0]}: size query for {name} ({len(data)} bytes)")
                return
        self.log(f"TFTP {client[0]}: sending {name} ({len(data)} bytes)")
        block = 1
        pos = 0
        start = time.time()
        while True:
            chunk = data[pos:pos + blksize]
            if not exchange(struct.pack(">HH", 3, block & 0xFFFF) + chunk, block):
                self.log(f"TFTP {client[0]}: transfer stopped at block {block}")
                return
            pos += len(chunk)
            block += 1
            if len(chunk) < blksize:
                break
        self.log(f"TFTP {client[0]}: done in {time.time() - start:.1f} s")


def cmd_serve(args):
    ip = args.ip or local_ip()
    os.makedirs(TFTP_DIR, exist_ok=True)
    target = os.path.join(TFTP_DIR, BOOT_FILE)
    if not os.path.exists(target) and os.path.exists(KERNEL):
        shutil.copy(KERNEL, target)
    print(f"Network boot server on {ip} ({'direct cable, giving out addresses' if args.direct else 'proxy, router gives addresses'})")
    print(f"Serving {target}")
    print("Keep this window open. Allow Python through the Windows firewall if asked.")
    sys.stdout = _JobOutput(sys.stdout, LISTS_JOB)
    srv = BootServer(ip, args.direct, args.verbose)
    threading.Thread(target=srv.dhcp_loop, args=(67,), daemon=True).start()
    threading.Thread(target=srv.dhcp_loop, args=(4011,), daemon=True).start()
    if srv.sender:
        # Requests may arrive on the interface-bound socket too (Windows delivers them there).
        threading.Thread(target=srv.dhcp_loop, args=(67, srv.sender), daemon=True).start()
    threading.Thread(target=srv.tftp_loop, daemon=True).start()
    try:
        while True:
            time.sleep(1)
    except KeyboardInterrupt:
        pass


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--host", help="the Surface's IP address (found automatically if left out)")
    ap.add_argument("--find-timeout", type=float, default=10, help="seconds to look for the Surface")
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("serve", help="network boot server")
    p.add_argument("--direct", action="store_true", help="Surface cabled straight to this PC: also give it an address")
    p.add_argument("--ip", help="this PC's address on the Surface's network")
    p.add_argument("--verbose", action="store_true")
    sub.add_parser("log", help="show the Surface's console live")
    p = sub.add_parser("run", help="type a command on the Surface")
    p.add_argument("command")
    p.add_argument("--wait", type=float, default=5, help="seconds of output to collect")
    sub.add_parser("reboot", help="restart the Surface")
    p = sub.add_parser("acpidump", help="save the Surface's ACPI tables (DSDT, SSDTs) as .aml files")
    p.add_argument("--out", default=os.path.join(ROOT, "hwdata", "acpi"), help="folder for the .aml files")
    p.add_argument("--wait", type=float, default=300, help="seconds to wait for the whole dump")
    p = sub.add_parser("getfile", help="copy a file from the stick's top folder (e.g. a screenshot) to the PC")
    p.add_argument("name")
    p.add_argument("--out", default="target/from-surface")
    p.add_argument("--wait", type=float, default=60)
    p = sub.add_parser("putfile", help="copy a file from the PC to \\Downloads on the stick (needs serve running)")
    p.add_argument("file")
    p.add_argument("--wait", type=float, default=300)
    p = sub.add_parser("putapp", help="install a big Windows program (folder or .zip) on the Surface, file by file (needs serve running)")
    p.add_argument("source")
    p.add_argument("--name")
    p.add_argument("--exe", help="the program to start, relative to its folder")
    p.add_argument("--keep-top", action="store_true", help="keep a zip's single top folder")
    p.add_argument("--wait", type=float, default=3600)
    sub.add_parser("publish", help="publish the system files (\\ZARUS) for the Surface's next update, without building")
    p = sub.add_parser("sysfiles", help="copy the system files (\\ZARUS) to a folder, e.g. on a new stick")
    p.add_argument("dest")
    sub.add_parser("wine32", help="add missing 32-bit Wine DLLs only (downloads Ubuntu's i386 libwine), for the next cycle")
    sub.add_parser("engine", help="download the browser's engine (CEF: Chromium, BSD) for the next cycle")
    sub.add_parser("models", help="download Face ID's face models (OpenCV Zoo YuNet + SFace) for the next cycle")
    sub.add_parser("wine", help="download Wine's Windows DLLs (LGPL) for `wine NAME.EXE` on the Surface, for the next cycle")
    p = sub.add_parser("feeds", help="download the firewall's threat lists and the malware fingerprints (abuse.ch) for the next cycle")
    p.add_argument("--malware-file", help="use this MalwareBazaar SHA-256 export (.txt or .zip, downloaded by hand) instead of downloading it")
    sub.add_parser("roots", help="copy the publishers this PC's Windows trusts (for the install prompt's signature check); also done on every cycle")
    sub.add_parser("rules", help="download the malware pattern rules (signature-base, ReversingLabs) and convert them for the next cycle")
    p = sub.add_parser("protect", help="download the same lists for other people (target/protect/): only what may be passed on")
    p.add_argument("--malware-file", help="as with feeds")
    p = sub.add_parser("cycle", help="build, publish, reboot, show the boot log")
    p.add_argument("--no-build", action="store_true")
    p.add_argument("--timeout", type=float, default=120)
    p.add_argument("--skip-uitest", action="store_true", help="install without running the UI tests in QEMU first")
    args = ap.parse_args()
    rc = {"serve": cmd_serve, "log": cmd_log, "run": cmd_run, "reboot": cmd_reboot, "acpidump": cmd_acpidump, "getfile": cmd_getfile, "putfile": cmd_putfile, "putapp": cmd_putapp, "cycle": cmd_cycle, "sysfiles": cmd_sysfiles, "publish": cmd_publish, "feeds": cmd_feeds, "protect": cmd_protect, "rules": cmd_rules, "roots": cmd_roots, "wine": cmd_wine, "wine32": cmd_wine32, "engine": cmd_engine, "models": cmd_models}[args.cmd](args)
    # `feeds` returns 1 when a list failed: an exit code `serve` can read when it runs it.
    if isinstance(rc, int) and not isinstance(rc, bool):
        sys.exit(min(rc, 1))


if __name__ == "__main__":
    main()
