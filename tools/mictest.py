#!/usr/bin/env python3
r"""Microphone test for Zarus OS: boot it in QEMU with a microphone that hears a known sound
(a different note on each side), record a WAV file there and check what is in it.

    python tools/mictest.py [--no-build]

Needs what tools/soundtest.py needs, plus PulseAudio (a private one is started; the
computer's own sound isn't touched). The recording is kept as target/mictest/voice.wav.
"""

import array
import math
import os
import re
import socket
import subprocess
import sys
import tempfile
import time
import wave

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import soundtest  # noqa: E402
import uitest  # noqa: E402

ROOT = soundtest.ROOT
OUT = os.path.join(ROOT, "target", "mictest")
PORT = 16679
RATE = 48000
# (Neither fits the driver's ring of 16384 frames a whole number of times, so old sound read
# again shows.)
LEFT, RIGHT, LOUD = 500, 840, 6000


def main():
    if "--no-build" not in sys.argv:
        subprocess.run(["cargo", "build", "--release", "--features", "dev-console"], cwd=ROOT, check=True)
    uitest.OUT = OUT
    os.makedirs(OUT, exist_ok=True)
    tone = os.path.join(OUT, "heard.wav")
    pcm = array.array("h")
    # Both notes fit a second exactly, so one second, again and again, has no seam.
    for i in range(RATE):
        pcm.extend(int(LOUD * math.sin(2 * math.pi * hz * i / RATE)) for hz in (LEFT, RIGHT))
    with wave.open(tone, "wb") as w:
        w.setnchannels(2)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(pcm.tobytes() * 150)

    make_stick = uitest.make_stick
    stick = []

    def stick_with_prefs(path, *a):
        args = make_stick(path, *a)
        prefs = os.path.join(OUT, "PREFS.TXT")
        with open(prefs, "w", encoding="ascii", newline="\n") as f:
            f.write("start-up-tune=0\n")
        subprocess.run(["mcopy", "-o", "-i", path, prefs, "::/PREFS.TXT"], check=True)
        stick.append(path)
        return args

    uitest.make_stick = stick_with_prefs
    with tempfile.TemporaryDirectory() as run:
        env = {**os.environ, "XDG_RUNTIME_DIR": run, "HOME": run, "PULSE_SERVER": f"unix:{run}/sound"}
        pulse = subprocess.Popen(
            ["pulseaudio", "-n", "--daemonize=no", "--exit-idle-time=-1", "--disallow-exit",
             "-L", f"module-native-protocol-unix socket={run}/sound auth-anonymous=1",
             "-L", "module-null-sink sink_name=voice rate=48000 channels=2",
             "-L", "module-null-sink sink_name=speakers rate=48000 channels=2"],
            env=env, stdout=open(os.path.join(OUT, "pulse.log"), "w"), stderr=subprocess.STDOUT)
        player = qemu = None
        try:
            for _ in range(50):
                if os.path.exists(f"{run}/sound"):
                    break
                time.sleep(0.1)
            player = subprocess.Popen(["paplay", "--device=voice", tone], env=env)
            os.environ["QEMU_EXTRA"] = (
                f"{os.environ.get('QEMU_EXTRA', '')} -audiodev pa,id=room,server=unix:{run}/sound,in.name=voice.monitor,out.name=speakers "
                "-device ich9-intel-hda -device hda-micro,audiodev=room")
            link = uitest.Link("127.0.0.1", PORT)
            link.sock.close()
            link.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            link.sock.bind(("127.0.0.1", uitest.zarus.LOG_PORT))
            qemu = uitest.Qemu(PORT, None, False)
            why = uitest.boot(link, 180)
            if why:
                sys.exit(f"{why} (see target/mictest/serial.log)")
            for line in ["sound chip", "sound mic level 25", "sound record VOICE.WAV 3", "sound mic 1", "sound"]:
                link.run(line, 60)
            time.sleep(2)
        finally:
            for p in (qemu, player, pulse):
                if p is qemu and qemu:
                    qemu.close()
                elif p:
                    p.terminate()
                    p.wait()
    with open(os.path.join(OUT, "serial.log"), encoding="utf-8", errors="replace") as f:
        text = f.read()
    print(text[text.index("> sound chip"):])
    voice = os.path.join(OUT, "voice.wav")
    subprocess.run(["mcopy", "-o", "-i", stick[0], "::/VOICE.WAV", voice], check=True)

    bad = []

    def check(ok, what):
        print(("ok    " if ok else "WRONG ") + what)
        if not ok:
            bad.append(what)

    with wave.open(voice) as w:
        pcm = array.array("h", w.readframes(w.getnframes()))
        check((w.getframerate(), w.getnchannels()) == (RATE, 2), "48 kHz stereo WAV file")
    seconds = len(pcm) / 2 / RATE
    check(2.99 < seconds < 3.01, f"3 seconds recorded: {seconds:.2f} s")
    went = re.search(r"([\d.]+) s lost; .*saved as VOICE.WAV", text)
    lost = float(went[1]) if went else 9
    check(lost < 0.2, f"{lost:.2f} s of it came and was lost")
    # The best half second: a PC without KVM can't always keep up with the microphone.
    parts = range(RATE // 5, len(pcm) // 2 - RATE // 2, RATE // 10)
    for side, x, here, other in (("left", pcm[0::2], LEFT, RIGHT), ("right", pcm[1::2], RIGHT, LEFT)):
        good = [(soundtest.strength(x[i:i + RATE // 2], here, RATE), soundtest.strength(x[i:i + RATE // 2], other, RATE)) for i in parts]
        s, o = max(good, default=(0, 0))
        check(abs(s - LOUD) < 300 and o < 60, f"{side}: {here} Hz at {s:.0f}, {other} Hz at {o:.0f}")
        clean = sum(abs(a - LOUD) < 300 for a, _ in good)
        # The notes tell the time better than a clock: on a busy PC QEMU hands over late sound in
        # a rush, whole all the same. Sound left out, taken twice or at a wrong speed breaks
        # every stretch it is in; a single such place breaks five.
        check(clean >= len(good) * 3 / 4, f"{side}: {clean} of {len(good)} stretches are whole")
    check("that was the microphone" in text, "recorded once more and played back")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
