#!/usr/bin/env python3
r"""Bluetooth test for Zarus OS: boot it in QEMU with the pretend chip of tools/btsim.py,
pair its keyboard, then a speaker beside it, play sound there, and check that the sound is
right and the keyboard never drops.

    python tools/bttest.py [--no-build] [--shared]

--shared: the chip has one set of buffers for the keyboard and the speaker.
Needs what tools/uitest.py needs. Logs: target/bttest/.
"""

import math
import os
import re
import shutil
import socket
import subprocess
import sys
import threading
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import btsim  # noqa: E402
import sbcread  # noqa: E402
import uitest  # noqa: E402

SPEAKER = ":".join(f"{b:02X}" for b in btsim.Speaker.ADDR[::-1])


def free_port(kind):
    with socket.socket(socket.AF_INET, kind) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def strength(sound, hz):
    """How strong a tone is in one side, as its height."""
    a = sum(v * math.cos(2 * math.pi * hz * i / 48000) for i, v in enumerate(sound))
    b = sum(v * math.sin(2 * math.pi * hz * i / 48000) for i, v in enumerate(sound))
    return 2 * math.hypot(a, b) / max(len(sound), 1)


def heard(packets):
    """The samples in sound packets: [left], [right]."""
    reader, out = sbcread.Reader(), []
    for _, _, _, d in packets:
        while d:
            n, s = reader.frame(d)
            out += s
            d = d[n:]
    return [s[0] for s in out], [s[1] for s in out]


def loud(sound):
    """Where it is heard: (first, last) sample, and the longest quiet within (samples)."""
    at = [i for i, v in enumerate(sound) if abs(v) > 200]
    if not at:
        return 0, 0, 0  # (`strength` of nothing is 0)
    return at[0], at[-1], max((b - a for a, b in zip(at, at[1:])), default=0)


def main():
    shared = "--shared" in sys.argv
    uitest.OUT = os.path.join(ROOT, "target", "bttest" + ("-shared" if shared else ""))
    uitest.KERNEL = os.environ.get("KERNEL", uitest.KERNEL)
    if "--no-build" not in sys.argv:
        subprocess.run(["cargo", "build", "--release", "--features", "dev-console"], cwd=ROOT, check=True)
    os.makedirs(uitest.OUT, exist_ok=True)
    began = time.time()
    trace = open(os.path.join(uitest.OUT, "chip.log"), "w", buffering=1)
    port = free_port(socket.SOCK_STREAM)
    sim = btsim.Sim(port, shared, lambda s: print(f"{time.time() - began:8.3f} {s}", file=trace))
    kb, sp = sim.keyboard, sim.speaker
    os.environ["QEMU_EXTRA"] = (os.environ.get("QEMU_EXTRA", "") + f" -chardev socket,id=bt,host=127.0.0.1,port={port} -device usb-redir,chardev=bt,bus=xhci.0").strip()
    link = uitest.Link("127.0.0.1", free_port(socket.SOCK_DGRAM))
    qemu = uitest.Qemu(link.cmd_port, uitest.zarus.LOG_PORT, False)
    bad = []

    def check(ok, what):
        print(("ok    " if ok else "WRONG ") + what, flush=True)
        if not ok:
            bad.append(what)

    def serial():
        with open(os.path.join(uitest.OUT, "serial.log"), encoding="utf-8", errors="replace") as f:
            return f.read()

    def wait(what, words, limit=40):
        end = time.time() + limit
        while time.time() < end:
            if what():
                check(True, words)
                return True
            link.pump(0.1, echo=False)
        check(False, f"{words} (waited {limit} s)")
        return False

    def said(text):
        at = len(serial())
        return lambda: text in serial()[at:]

    def tap(code):
        x, y = uitest.find_target(link.state(), f"@Net({code})")
        link.run(f"tap {x} {y}")
        time.sleep(1)

    def picture(name):
        qemu.screenshot(os.path.join(uitest.OUT, "tmp.ppm")).save_png(os.path.join(uitest.OUT, name + ".png"))

    try:
        if not link.connect(180):
            sys.exit("Zarus OS didn't come up")
        wait(lambda: "Bluetooth ready" in serial(), "the chip starts", 60)

        done = said("Pairing saved")
        link.run("bt pair")
        wait(done, "the keyboard pairs")
        check(kb.handle is not None and kb.notify, "and is connected")
        lost = len(kb.links_lost)

        # The bug of 2026-12-30: adding a device dropped the keyboard.
        done = said("Bluetooth devices:")
        t = time.time()
        link.run("bt scan")
        time.sleep(1)
        check(kb.press(4), "a key during the scan arrives")
        wait(done, "a scan ends")
        check(time.time() - t < 20, f"within 20 s ({time.time() - t:.1f})")
        check("Pretend Speaker" in serial(), "it found the speaker's name")
        done = said("Pairing failed: no Bluetooth LE keyboard found")
        link.run("bt scan")
        link.run("bt pair")
        wait(done, "looking for a second keyboard during a scan finds none")
        check(len(kb.links_lost) == lost, "the keyboard stayed connected")

        done = said("Pretend Speaker is connected; it takes SBC, 48/44.1 kHz, stereo")
        # By hand: Settings > Bluetooth, Scan, the speaker in the list, Pair.
        link.run("settings bluetooth")
        # A room full of strong strangers, and a weak keyboard (2027-01-01: it was cut off
        # at the list's end).
        sim.crowd = [(bytes([i, 7, 7, 7, 7, 0xC7]), b"\x02\x01\x06", -40 - i) for i in range(20)]
        sim.crowd.append((bytes([0x55, 7, 7, 7, 7, 0xC7]), b"\x02\x01\x05\x03\x19\xc1\x03\x08\x09Far Key", -95))
        tap(3)
        wait(lambda: "Bluetooth devices:" in serial().rsplit("> bt scan", 1)[1], "Scan in the window")
        time.sleep(1.5)
        picture("1-scan")
        # (Row 100 is the paired keyboard; then what can be paired: the speaker, the far keyboard.)
        tap(102)
        picture("1b-far-keyboard")
        rows = lambda: {int(t["name"][4:-1]) for t in link.state()["targets"] if re.fullmatch(r"Net\(1\d\d\)", t["name"])}
        before = rows()
        check(102 in before and 125 not in before, f"more devices than fit {sorted(before)}")
        x, y = uitest.find_target(link.state(), "@Net(104)")
        for _ in range(8):
            link.run(f"tap {x} {y} {x} {y - 250}")
            time.sleep(1.5)
        picture("1c-scrolled")
        check(125 in rows() and 101 not in rows(), f"the list scrolls to its end {sorted(rows())}")
        for _ in range(8):
            link.run(f"tap {x} {y} {x} {y + 250}")
            time.sleep(1.5)
        check(101 in rows(), "and back")
        tap(101)
        picture("2-speaker")
        tap(410)
        wait(done, "the speaker pairs beside it")
        done = said("That speaker is connected or connecting already")
        link.run("bt speaker pair " + SPEAKER)
        wait(done, "a second tap isn't taken for another speaker")
        time.sleep(1.5)
        picture("3-paired")
        check(sp.encrypted and sp.key is not None, "with a key, encrypted")
        check(sp.records and all(w in sp.records for w in (b"\x19\x11\x0a", b"\x19\x01\x00\x09\x00\x19", b"\x19\x11\x0d")), "it looks up that this is a sound source")
        check(kb.press(5), "a key arrives while the speaker is connected")
        time.sleep(3)
        check(sp.handle is not None, "the speaker stays connected")
        link.run("bt")
        out = link.run("bt speaker")
        check("connected" in out, "the shell lists it: " + " ".join(out.split())[-90:])

        # Sound: a tone, whole and clean, and at the pace it is heard.
        def quiet():
            wait(lambda: sp.asked[-1:] == [9] and not sp.streaming, "it rests when nothing plays")

        check(sp.asked == [1, 2, 2, 3, 6], f"nothing was started without sound {sp.asked}")
        # Its own volume is the Surface's while it is there.
        wait(lambda: "sets its own volume, 50% now" in serial(), "it says how loud it is")
        check("volume 50," in link.run("sound"), "and the Surface shows that")
        link.run("sound volume 100")
        wait(lambda: sp.volume == 127, "the volume set here is set there")
        sp.turn(32)
        wait(lambda: "volume 25%, on the speaker" in serial(), "and the other way round")
        link.run("sound volume 30")
        wait(lambda: sp.volume == 39, "and back")
        done = said("tone: 1000 Hz")
        keys = []
        threading.Timer(1, lambda: keys.append((kb.press(7), sp.streaming))).start()  # (`run` waits for the tone)
        link.run("sound tone 1000 2000")
        check(keys == [(True, True)], "a key arrives while sound plays")
        check(1 in sp.told, "it was told that something plays")
        picture("4-playing")
        wait(done, "a tone plays")
        time.sleep(1)
        check(sp.streaming, "the speaker was started for it")
        left, right = heard(sp.sound)
        for name, side in ("left", left), ("right", right):
            a, b, gap = loud(side)
            check(abs(b - a - 96000) < 300, f"{name}: 2 s long ({(b - a) / 48000:.3f})")
            check(gap < 60, f"{name}: without a hole ({gap} samples)")
            mid = side[a + 4800:a + 9600]
            tone, power = strength(mid, 1000), sum(v * v for v in mid) / len(mid) if mid else 0
            rest = max(power - tone * tone / 2, 0)
            check(15000 < tone < 17000, f"{name}: the right tone, as loud as it should be ({tone:.0f})")
            check(rest < power / 1000, f"{name}: and nothing else ({100 * math.sqrt(rest / max(power, 1)):.2f}%)")
        # When each packet came, against when its sound is due.
        first = sp.sound[0]
        late = [t - first[0] - (at - first[2]) / 48000 for t, _, at, _ in sp.sound]
        print(f"      packets came {1000 * -min(late):.0f} ms early to {1000 * max(late):.0f} ms late")
        check(max(late) < 0.15, "none much too late")
        quiet()

        sp.sound.clear()
        done = said("sound test: left, right")
        link.run("sound test")
        wait(done, "left, then right")
        time.sleep(1)
        left, right = heard(sp.sound)
        a = loud(left)[0] + 9600
        check(strength(left[a:a + 9600], 440) > 14000 and loud(right[a:a + 9600])[1] == 0, "the left side is left")
        a += 28800
        check(strength(right[a:a + 9600], 554) > 14000 and loud(left[a:a + 9600])[1] == 0, "the right side is right")
        check(", 0 ms lost" in link.run("sound"), "nothing was lost on the way")
        quiet()

        check(sp.playing == 2, "and that nothing does")
        v = said("volume 40%")
        sp.button(0x41)
        wait(v, "its Louder button works here")
        check(sp.pressed == [(9, 0x41), (9, 0xC1)], f"and is answered {sp.pressed}")

        # The speaker's own button.
        n = len(sp.answers)
        sp.press(True)
        wait(lambda: sp.answers[n:] == [(2, 7)], "it may start by itself")
        sp.press(False)
        wait(lambda: sp.answers[n:] == [(2, 7), (2, 9)], "and rest")

        # It leaves in the middle of a sound, which then goes on here.
        sp.sound.clear()
        done = said("tone: 500 Hz")
        link.run("sound tone 500 4000")
        wait(lambda: len(sp.sound) > 40, "sound again")
        gone = said("Pretend Speaker disconnected: it went out of reach")
        sim.hang_up(sp, 0x08)
        wait(gone, "out of reach in the middle of it")
        wait(done, "the sound goes on without it")
        out = link.run("sound")
        check("Bluetooth speaker" not in out and "volume 50," in out, "on the Surface, with its own volume")

        # It comes back by itself, in both ways there are.
        for sp.leads, how in ((False, "waiting for us to begin"), (True, "and settles the sound itself")):
            wait(lambda: sim.listens, "the chip listens for it")
            done = said("Pretend Speaker is connected")
            volume = said("sets its own volume")
            check(sp.call(), "it calls")
            wait(done, f"and is connected, {how}")
            wait(volume, "with its volume")
            sp.sound.clear()
            done = said("tone: 700 Hz")
            link.run("sound tone 700 500")
            wait(done, "a tone")
            time.sleep(1)
            left, right = heard(sp.sound)
            a, b, gap = loud(left)
            check(abs(b - a - 24000) < 300 and gap < 80 and strength(left[a:b], 700) > 15000, f"arrives whole ({(b - a) / 48000:.3f} s, {gap}, {strength(left[a:b], 700):.0f})")
            if not sp.leads:
                gone = said("Pretend Speaker disconnected: it switched off")
                sim.hang_up(sp, 0x15)
                wait(gone, "it is switched off")
        sp.leads = False

        done = said("Pretend Speaker disconnected: disconnected here")
        link.run("bt speaker disconnect")
        wait(done, "it disconnects when asked")
        time.sleep(2)
        check(not sim.listens, "and isn't let in again by itself")
        done = said("Pretend Speaker is connected")
        link.run("bt speaker connect " + SPEAKER)
        wait(done, "and comes back with the saved key")
        done = said("Pretend Speaker disconnected: it switched off")
        sim.hang_up(sp, 0x15)
        sp.on = False
        wait(done, "it is told when it switches off")
        done = said("Pretend Speaker: it didn't answer. Is it on and close by?")
        link.run("bt speaker connect " + SPEAKER)
        wait(done, "a speaker that is off is told as such")
        sp.on, sp.key = True, None
        done = said("it doesn't know this Surface any more")
        link.run("bt speaker connect " + SPEAKER)
        wait(done, "a speaker that forgot us isn't paired again behind the person's back")
        check(sp.key is None, "no new key was made")
        sp.pairing, sp.mode = True, "pin"
        done = said("Pretend Speaker is connected")
        link.run("bt speaker pair " + SPEAKER)
        wait(done, "an old speaker with the PIN 0000 pairs")

        check(len(kb.links_lost) == lost, "through all of it the keyboard stayed connected")
        # The keyboard sleeps, and comes back while the speaker is connected.
        n = kb.connects
        kb.awake = False
        sim.hang_up(kb, 0x13)
        time.sleep(2)
        kb.awake = True
        wait(lambda: kb.connects > n and kb.handle is not None and kb.notify, "the keyboard reconnects beside the speaker")
        check(kb.press(6), "and its keys arrive")
        check(sp.handle is not None, "the speaker stayed")
        check(not sim.errors, f"the chip had nothing to complain about {sim.errors[:3]}")
        check("panicked" not in serial(), "no crash")
    finally:
        qemu.close()
    # What is remembered over a restart.
    if shutil.which("mcopy"):
        out = os.path.join(uitest.OUT, "BTSOUND.BIN")
        subprocess.run(["mcopy", "-n", "-o", "-i", os.path.join(uitest.OUT, "stick.img"), "::/BTSOUND.BIN", out], check=False)
        with open(out, "rb") as f:
            check(f.read() == b"LZSPKR1\0\1" + sp.ADDR + sp.key + bytes([len(sp.NAME)]) + sp.NAME, "the speaker's key and name are on the drive")
    m = re.findall(r"bt: buffers.*", serial())
    print(*m)
    sys.exit(f"{len(bad)} checks failed" if bad else 0)


if __name__ == "__main__":
    main()
