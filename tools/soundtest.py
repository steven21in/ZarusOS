#!/usr/bin/env python3
r"""Sound test for Zarus OS: boot it in QEMU with an HD Audio card, play test sounds and
check the recording QEMU makes of them (which side, which pitch, no holes).

    python tools/soundtest.py [--no-build] [--music]

With --music: the Music app instead, three songs from the drive, a pause and a jump.

Needs what tools/uitest.py needs, plus mtools for the WAV file check. The recording is
kept as target/soundtest/sound.wav.
"""

import array
import math
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import time
import wave

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import uitest  # noqa: E402

uitest.OUT = os.path.join(ROOT, "target", "soundtest")
RECORDING = os.path.join(uitest.OUT, "sound.wav")
PORT = 16677


def wav_file(path, hz, rate, seconds):
    """A mono 16-bit WAV of one tone, at a rate the mixer has to convert."""
    n = int(rate * seconds)
    pcm = array.array("h", (int(12000 * math.sin(2 * math.pi * hz * i / rate)) for i in range(n))).tobytes()
    with open(path, "wb") as f:
        f.write(b"RIFF" + struct.pack("<I", 36 + len(pcm)) + b"WAVEfmt " + struct.pack("<IHHIIHH", 16, 1, 1, rate, rate * 2, 2, 16))
        f.write(b"data" + struct.pack("<I", len(pcm)) + pcm)


def strength(x, hz, rate):
    """How much of `hz` is in samples `x` (Goertzel), as an amplitude."""
    c = 2 * math.cos(2 * math.pi * hz / rate)
    a = b = 0.0
    for v in x:
        a, b = v + c * a - b, a
    return 2 * math.sqrt(max(0.0, a * a + b * b - c * a * b)) / len(x)


def bursts(left, right, rate):
    """The stretches with sound: (start, end) in samples, split at 60 ms of silence."""
    step, out = rate // 100, []
    for i in range(0, len(left), step):
        if max(map(abs, left[i:i + step]), default=0) > 50 or max(map(abs, right[i:i + step]), default=0) > 50:
            if out and i - out[-1][1] <= 6 * step:
                out[-1][1] = i + step
            else:
                out.append([i, i + step])
    return out


def more_sounds(link, files):
    if files:
        link.run("sound play TONE.WAV", 60)
        time.sleep(2)
    # Two at once.
    link.run("later 0 sound tone 500 4000", 10)
    link.run("sound tone 700 1000", 30)
    time.sleep(5)
    # Asleep in the middle of a tone: it goes on after waking.
    # (The tone first: on a busy PC a second can pass between two commands, and then the
    # Surface would sleep before it is asked for the tone.)
    link.run("later 0 sound tone 880 3000", 10)
    link.run("later 800 sleep 3", 10)
    time.sleep(12)
    link.run("sound", 30)
    # The sound chip is switched off after 10 quiet seconds, and comes back for the next sound.
    time.sleep(11)
    link.run("sound tone 600 1000", 30)
    time.sleep(2)
    # The volume booster: a tone at half of full level, four times as large.
    link.run("sound booster on", 10)
    link.run("sound volume 200", 10)
    link.run("sound tone 400 1000", 30)
    time.sleep(2)
    link.run("sound booster off", 10)
    link.run("sound", 10)


def play_music(link):
    """Low Tide (4 s of 660 Hz), then by itself Paper Lanterns (20 s of 880 Hz): paused at
    about 2 s, then moved to a quarter before its end."""
    def tap(name):
        x, y = uitest.find_target(link.state(), name)
        link.run(f"tap {x} {y}")

    def wait(what, limit=30):
        end = time.time() + limit
        while not what(link.state().get("music") or {}):
            if time.time() > end:
                sys.exit(f"Music never got there: {link.state().get('music')}")
            time.sleep(0.2)

    link.run("sound volume 100", 10)
    link.run("uitest songs", 60)
    tap("@Dock:Music")
    wait(lambda m: m.get("songs") == "3" and m.get("scanning") == "0")
    tap("@Music:Song(1)")
    wait(lambda m: m.get("song") == "Paper Lanterns" and int(m["position"]) >= 2)
    tap("@Music:Do(Play)")
    time.sleep(2)
    tap("@Music:Do(Play)")
    time.sleep(3)
    left, y, wide, _ = next(t["rect"] for t in link.state()["targets"] if t.get("label") == "Seek")
    link.run(f"tap {left + wide * 3 // 4} {y + 8}")
    wait(lambda m: m.get("playing") == "0")
    time.sleep(1)
    link.run("sound", 10)


def music_checks(check, left, rate, found):
    """What the recording of `play_music` must hold; `found` without the start-up tune."""
    # (A pause is no sound: QEMU may leave it out of the recording.)
    a, b = found[0][0], found[-1][1]
    x = left[a:b]
    step = rate // 50
    low = [strength(x[i:i + step], 660, rate) > 6000 for i in range(0, len(x) - step, step)]
    high = [strength(x[i:i + step], 880, rate) > 6000 for i in range(0, len(x) - step, step)]
    turn = high.index(True)
    check(abs(turn / 50 - 4) < 0.1 and sum(low[:turn + 1]) >= turn - 2, f"first song: {turn / 50:.2f} s of 660 Hz, whole")
    near = x[turn * step - rate // 20:turn * step + rate // 20]
    quiet = min(max(map(abs, near[i:i + 96])) for i in range(0, len(near) - 96, 24))
    check(quiet > 11000, f"the next one follows without a gap (never below {quiet})")
    # (Without its last moment: the test songs stop in the middle of a wave.)
    jump = max(abs(x[i + 1] - x[i]) for i in range(len(x) - rate // 100))
    check(jump < 1600, f"no click at the change, the pause and the jump (largest step {jump})")
    played = sum(high) / 50
    # 2 s, about 3 s after the pause, then the last quarter: 5 s.
    check(9 < played < 14, f"second song: {played:.2f} s of 880 Hz heard around the pause and the jump")


def main():
    music = "--music" in sys.argv
    if "--no-build" not in sys.argv:
        subprocess.run(["cargo", "build", "--release", "--features", "dev-console"], cwd=ROOT, check=True)
    os.makedirs(uitest.OUT, exist_ok=True)
    files = bool(shutil.which("mcopy"))
    make_stick = uitest.make_stick

    def stick_with_wav(path, *a):
        args = make_stick(path, *a)
        if files:
            wav = os.path.join(uitest.OUT, "tone.wav")
            wav_file(wav, 1000, 44100, 1.5)
            if "--music" not in sys.argv:
                subprocess.run(["mcopy", "-i", path, wav, "::/TONE.WAV"], check=True)
            # The start-up tune follows the saved volume.
            prefs = os.path.join(uitest.OUT, "PREFS.TXT")
            with open(prefs, "w", encoding="ascii", newline="\n") as f:
                f.write("volume=80\n")
            subprocess.run(["mcopy", "-o", "-i", path, prefs, "::/PREFS.TXT"], check=True)
        return args

    uitest.make_stick = stick_with_wav
    # use-timer=off: with its timer QEMU throws 43 ms of sound away (its whole buffer) whenever
    # it was held up that long, as on a busy PC; the sound chip then asks when it needs more.
    os.environ["QEMU_EXTRA"] = (
        f"{os.environ.get('QEMU_EXTRA', '')} -audiodev wav,id=rec,path={RECORDING},out.frequency=48000 "
        "-device ich9-intel-hda -device hda-output,audiodev=rec,use-timer=off")
    link = uitest.Link("127.0.0.1", PORT)
    link.sock.close()
    link.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    link.sock.bind(("127.0.0.1", uitest.zarus.LOG_PORT))
    qemu = uitest.Qemu(PORT, None, False)
    try:
        why = uitest.boot(link, 180)
        if why:
            sys.exit(f"{why} (see target/soundtest/serial.log)")
        # The start-up tune (3.9 s) may still be playing: the desktop comes up fast with KVM.
        time.sleep(5)
        if music:
            play_music(link)
        for line in [] if music else ["sound", "sound chip", "sound volume 100", "sound test"]:
            link.run(line, 60)
            if line == "sound test":
                time.sleep(2)
        if not music:
            more_sounds(link, files)
    finally:
        qemu.close()
    # The serial log has every line (the network console may lose some).
    with open(os.path.join(uitest.OUT, "serial.log"), encoding="utf-8", errors="replace") as f:
        text = f.read()
    chime = re.search(r"Start-up tune: sound chip ready at (\d+) ms, tune from (\d+) ms", text)
    animation = re.search(r"Start-up animation:.*", text)
    text = text[text.index("> sound volume 100\n" if music else "> sound\n"):]
    print(text)
    print(chime.group(0) if chime else "no start-up tune", "|", animation.group(0) if animation else "no animation")

    data = open(RECORDING, "rb").read()
    pcm = array.array("h", data[44:44 + (len(data) - 44) // 4 * 4])
    left, right, rate = pcm[0::2], pcm[1::2], struct.unpack("<I", data[24:28])[0]
    found = bursts(left, right, rate)
    print("recorded:", ", ".join(f"{(b - a) / rate:.2f} s" for a, b in found) or "nothing")

    bad = []

    def check(ok, what):
        print(("ok    " if ok else "WRONG ") + what)
        if not ok:
            bad.append(what)

    if music:
        music_checks(check, left, rate, found[1:])
        check("gaps 0" in text.rsplit("volume ", 1)[-1], "the mixer was never late")
        sys.exit(1 if bad else 0)

    # A hole: 5 ms with next to nothing on either side, in the middle of a sound (not in the
    # tune, which has quiet moments).
    step = rate // 200
    holes = [i for a, b in found[1:] for i in range(a + step, b - 2 * step, step)
             if max(map(abs, left[i:i + step])) < 50 and max(map(abs, right[i:i + step])) < 50]
    check(not holes, f"no holes inside a sound ({len(holes) * 5} ms)")
    last = found.pop() if found else [0, 0]
    part = left[last[0] + rate // 10:last[1] - rate // 10] or [0]
    s, third, fifth = (strength(part, hz, rate) for hz in (400, 1200, 2000))
    top = max(map(abs, part))
    check(s > 33000 and 32000 < top <= 32768, f"with the volume booster: 400 Hz at {s:.0f}, highest {top}")
    # Its waves are rounded at the top, not cut off.
    check(third < s * 0.11 and fifth < s * 0.01, f"with the volume booster: overtones {third / s:.1%} and {fifth / s:.1%}")
    last = found.pop() if found else [0, 0]
    s = strength(left[last[0] + rate // 10:last[1] - rate // 10] or [0], 600, rate)
    check(abs((last[1] - last[0]) / rate - 1) < 0.05 and abs(s - 16000) < 800, f"after a rest: 600 Hz at {s:.0f}")
    # The start-up tune comes first, by itself.
    with wave.open(os.path.join(ROOT, "assets", "chime.wav")) as w:
        tune = array.array("h", w.readframes(w.getnframes()))[0::2]
    a, b = found.pop(0) if found else (0, 0)
    check(3 < (b - a) / rate < 4.3, f"start-up tune: {(b - a) / rate:.2f} s")
    # Compared from the first sample that is loud enough to hear in the recording.
    level = 0.8 * 0.8 if files else 0.5 * 0.5
    start = next(i for i, v in enumerate(tune) if abs(v) * level > 50.5)
    loud = [max(map(abs, tune[i:i + rate // 4])) * level for i in range(start, start + 3 * rate, rate // 4)]
    first = next((i for i in range(a, b) if abs(left[i]) > 50), a)
    heard = [max(map(abs, left[i:i + rate // 4]), default=0) for i in range(first, first + 3 * rate, rate // 4)]
    check(all(abs(x - y) < 30 for x, y in zip(loud, heard)), "start-up tune: as loud as the saved volume says, all along")
    # The three test tones follow each other without a pause: 600, 600 and 1500 ms.
    want = [("test: left", 440, 0.05, 0.55, True, False), ("test: right", 554, 0.65, 1.15, False, True),
            ("test: both", 440, 1.25, 2.65, True, False), ("test: both", 659, 1.25, 2.65, False, True)]
    check(len(found) == (4 if files else 3), "each sound is one piece")
    at = found[0][0] if found else 0
    if found:
        check(abs((found[0][1] - at) / rate - 2.7) < 0.05, "the test lasts 2.7 s")
    for name, hz, t0, t1, on_left, on_right in want:
        for side, x, on in (("left", left, on_left), ("right", right, on_right)):
            part = x[at + int(t0 * rate):at + int(t1 * rate)]
            s = strength(part, hz, rate) if part else 0
            check(abs(s - 16000) < 800 if on else s < 20, f"{name}: {hz} Hz on the {side} at {s:.0f}")
    if files and len(found) > 1:
        a, b = found[1]
        part = left[a + rate // 10:b - rate // 10]
        s = strength(part, 1000, rate)
        rms = math.sqrt(sum(v * v for v in part) / len(part))
        check(abs((b - a) / rate - 1.5) < 0.05 and abs(s - 12000) < 600, f"WAV file (44.1 kHz mono): 1.5 s of 1000 Hz at {s:.0f}")
        # A pure tone's RMS is its amplitude / sqrt 2; anything above is distortion.
        rest = math.sqrt(max(0.0, rms * rms - s * s / 2))
        check(rest < 60, f"WAV file: everything but the tone is quiet ({rest:.1f})")
    if len(found) == (4 if files else 3):
        (a, b), (c, d) = found[-2:]
        # The shorter one starts somewhere in the longer one: look where it is loudest.
        parts = [left[i:i + rate // 2] for i in range(a, b - rate // 2, rate // 10)]
        both = max(((strength(p, 700, rate), strength(p, 500, rate)) for p in parts), default=(0, 0))[::-1]
        check(all(abs(s - 16000) < 800 for s in both), f"two at once: 500 Hz at {both[0]:.0f} and 700 Hz at {both[1]:.0f}")
        # QEMU records nothing while the card is off, so sleep leaves no hole.
        check(2.8 < (d - c) / rate < 3.1, f"tone around sleep: {(d - c) / rate:.2f} s of 3 s heard")
        s = strength(left[d - rate // 2:d - rate // 10], 880, rate)
        check(abs(s - 16000) < 800, f"tone after waking: 880 Hz at {s:.0f}")
    check(chime and int(chime[2]) < 1000, "the start-up tune began within a second of the first picture")
    order = [text.find(t) for t in ("going to sleep", "power: awake", "tone: 880")]
    check(-1 not in order and order == sorted(order), "sleep and waking came in the middle of the tone")
    check("gaps 0" in text.rsplit("volume ", 1)[-1], "the mixer was never late")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
