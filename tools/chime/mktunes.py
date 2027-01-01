#!/usr/bin/env python3
r"""Compose the start-up tunes: every note is made here from sine waves, nothing sampled.

    python tools/chime/mktunes.py OUTDIR      (needs numpy)

Each is stereo, 48 kHz, 16 bits, about 4 seconds. The main chord lands LAND seconds in,
when the name appears in the Horizon animation. The Surface's speakers give little below
200 Hz, so every low note carries overtones above that.
"""
import os
import sys
import wave

import numpy as np

RATE = 48000
LONG = 4.2
LAND = 0.55
N = int(RATE * LONG)
T = np.arange(N) / RATE
RNG = np.random.default_rng(7)
NAMES = {n: i for i, n in enumerate("C C# D D# E F F# G G# A A# B".split())}


def hz(note):
    return 440 * 2 ** ((NAMES[note[:-1]] + 12 * (int(note[-1]) + 1) - 69) / 12)


def place(mix, x, at, pan=0.0, gain=1.0):
    i = int(at * RATE)
    x = x[:N - i] * gain
    a = (pan + 1) * np.pi / 4
    mix[0, i:i + len(x)] += x * np.cos(a) * 1.414
    mix[1, i:i + len(x)] += x * np.sin(a) * 1.414


def partials(note, table, attack):
    """table: (times the pitch, level, seconds to fall to a third)."""
    f, out = hz(note), np.zeros(N)
    for ratio, level, fall in table:
        if f * ratio < 16000:
            out += level * np.exp(-T / fall) * np.sin(2 * np.pi * f * ratio * T)
    return out * (1 - np.exp(-T / attack))


def bell(note):
    return partials(note, [(1, 1, 1.1), (2.003, .32, .7), (3.01, .13, .4), (4.17, .06, .22), (5.43, .03, .12)], .004)


def glass(note):
    return partials(note, [(1, 1, 1.3), (1.0025, .6, 1.2), (2.76, .10, .35), (4.07, .05, .2)], .012)


def felt(note):
    f = hz(note)
    return partials(note, [(k * (1 + 3e-4 * k * k) ** .5, .9 / k ** 1.7, 1.5 / (1 + .35 * k) * (300 / f) ** .3) for k in range(1, 9)], .006)


def wood(note):
    return partials(note, [(1, 1, .32), (3.93, .22, .07), (9.2, .05, .025)], .002)


def pad(notes, swell, hold, fall):
    """A soft chord: three slightly detuned voices a note, brighter as it swells."""
    env = np.clip(T / swell, 0, 1) ** 2 * (3 - 2 * np.clip(T / swell, 0, 1))
    env *= np.where(T > hold, np.exp(-(T - hold) / fall), 1)
    out = np.zeros((2, N))
    for note in notes:
        for d, side in ((-.0017, .25), (0, .5), (.0019, .75)):
            f, p = hz(note) * (1 + d), RNG.uniform(0, 6.28)
            x = sum((env ** (1 + .35 * k)) / k ** 1.8 * np.sin(2 * np.pi * f * k * T + p * k) for k in range(1, 7))
            out[0] += x * (1 - side)
            out[1] += x * side
    return out / len(notes) / 1.5


def room(mix, seconds, wet):
    """A quiet, soft-edged reverb: the sound folded with fading noise."""
    n = int(seconds * 2 * RATE)
    t = np.arange(n) / RATE
    out = np.zeros_like(mix)
    for c in range(2):
        h = RNG.standard_normal(n) * np.exp(-t / (seconds / 3)) * np.clip(t / .02, 0, 1)
        spec = np.fft.rfft(h, N + n)
        f = np.fft.rfftfreq(N + n, 1 / RATE)
        spec *= (f / (f + 180)) / (1 + (f / 3800) ** 2)
        wetx = np.fft.irfft(np.fft.rfft(mix[c], N + n) * spec, N + n)[:N]
        out[c] = mix[c] + wet * wetx * np.sqrt(np.mean(mix[c] ** 2) / (np.mean(wetx ** 2) + 1e-12))
    return out


def finish(mix):
    mix = mix * np.clip((LONG - T) / 1.2, 0, 1) ** 1.5     # ends in silence
    mix *= np.clip(T / .005, 0, 1)
    return mix / np.abs(mix).max() * .6                    # leaves headroom: start-up is no place to be loud


def sunrise():
    """Warm swell, four rising bells, a wide open chord."""
    m = pad(["E3", "B3", "E4", "G#4"], .8, 1.1, 1.0) * .8
    for i, (n, at) in enumerate([("B4", .10), ("E5", .25), ("F#5", .40)]):
        place(m, bell(n), at, -.3 + .3 * i, .20 + .04 * i)
    for n, p, g in (("G#5", .15, .34), ("B5", -.2, .16), ("E4", 0, .2)):
        place(m, bell(n), LAND, p, g)
    return finish(room(m, 2.4, .35))


def horizon():
    """Hushed minor, lifting to major as the sun comes up; one high glass note."""
    a = pad(["C#4", "E4", "G#4"], .35, .45, .22) * .55
    b = np.zeros((2, N))
    late = int((LAND - .15) * RATE)
    b[:, late:] = pad(["A3", "E4", "G#4", "C#5"], .30, .9, 1.1)[:, :N - late]
    m = a + b * .9
    place(m, glass("G#5"), .16, -.35, .16)
    place(m, glass("E6"), LAND, .3, .20)
    place(m, glass("C#6"), LAND + .22, -.1, .13)
    return finish(room(m, 3.0, .45))


def first_light():
    """Soft felt piano, rolled upwards, unhurried."""
    m = pad(["G3", "D4", "B4"], 1.0, 1.4, .9) * .22
    for n, at, p, g in (("D4", 0, -.3, .42), ("A4", .14, -.1, .42), ("B4", .28, .1, .46), ("F#5", .42, .25, .5),
                        ("G3", LAND, -.3, .55), ("D5", LAND + .01, .05, .5), ("A5", LAND + .03, .3, .46), ("D6", .95, .35, .16)):
        place(m, felt(n), at, p, g)
    return finish(room(m, 1.8, .25))


def awake():
    """Light and quick: wooden notes skipping up, then a clear chord."""
    m = pad(["F3", "C4", "A4"], .7, 1.0, .8) * .45
    for n, at, p, g in (("C5", 0, -.4, .42), ("F5", .13, -.1, .46), ("D5", .26, .2, .40), ("G5", .39, .4, .48),
                        ("A5", LAND, 0, .55), ("C5", LAND, -.3, .34), ("F4", LAND, .3, .34)):
        place(m, wood(n), at, p, g)
    place(m, bell("A5"), LAND, .1, .22)
    place(m, bell("C6"), LAND + .16, -.2, .10)
    return finish(room(m, 1.6, .28))


def harp(note):
    f = hz(note)
    return partials(note, [(k, abs(np.sin(k * np.pi * .23)) / k ** 1.5, 1.2 / k ** .6 * (300 / f) ** .4) for k in range(1, 12)], .002)


def voices(notes, swell, hold, fall):
    """A distant choir: the pad's overtones shaped like an open "ah"."""
    env = np.clip(T / swell, 0, 1) ** 1.5 * np.where(T > hold, np.exp(-(T - hold) / fall), 1)
    out = np.zeros((2, N))
    for note in notes:
        for side in (.15, .4, .6, .85):
            f = hz(note) * (1 + RNG.uniform(-.003, .003))
            wob = .0035 * f / 5.2 * np.sin(2 * np.pi * 5.2 * T + RNG.uniform(0, 6.28)) * np.clip(T - .3, 0, 1)
            x = np.zeros(N)
            for k in range(1, 13):
                h = f * k
                level = sum(g * np.exp(-((h - c) / w) ** 2) for c, w, g in ((620, 260, 1), (1080, 260, .6), (2600, 500, .16))) + .12 / k
                x += level * np.sin(2 * np.pi * k * (f * T + wob) + RNG.uniform(0, 6.28))
            out += np.array([x * (1 - side), x * side])
    return out * env / len(notes) / 2


def brass(notes, at, swell, hold, fall):
    """Horns: overtones open up as they get louder."""
    t = np.clip(T - at, 0, None)
    env = np.clip(t / swell, 0, 1) ** 1.3 * np.where(t > hold, np.exp(-(t - hold) / fall), 1)
    out = np.zeros((2, N))
    for note in notes:
        for d, side in ((-.0012, .35), (.0012, .65)):
            f = hz(note) * (1 + d)
            x = sum(env ** (1 + .45 * k) / k ** .9 * np.sin(2 * np.pi * f * k * T + k) for k in range(1, 13) if f * k < 9000)
            out += np.array([x * (1 - side), x * side])
    return out / len(notes) / 2


def hum(note, at, fall):
    """A deep note that small speakers can still suggest, by its overtones."""
    m = np.zeros((2, N))
    place(m, partials(note, [(1, 1, fall), (2, .8, fall * .8), (3, .55, fall * .6), (4, .3, fall * .45), (5, .15, fall * .3)], .02), at)
    return m


def dawn_choir():
    """Distant voices opening into light, one bell on top."""
    m = voices(["D4", "A4", "D5"], .6, .62, .3) * .7
    late = int(.45 * RATE)
    m[:, late:] += voices(["G3", "D4", "B4", "F#5"], .25, 1.0, .9)[:, :N - late]
    place(m, bell("D6"), LAND + .05, .2, .10)
    return finish(room(m, 3.2, .5))


def glide():
    """Modern and electronic: a glass chord built note by note, with an echo."""
    m = hum("B2", LAND, .9) * .22 + pad(["B3", "F#4"], .6, 1.0, .8) * .3
    for i, n in enumerate(("F#5", "B4", "C#5", "F#5", "D#6")):
        at = i * LAND / 4
        for echo, g in ((0, 1), (.21, .35), (.42, .13)):
            place(m, glass(n), at + echo, (.5 if i % 2 else -.5) * (1 if not echo else -1), .22 * g)
    return finish(room(m, 1.8, .28))


def ascent():
    """Noble horns, two chords. The most ceremonial."""
    m = brass(["A3", "E4", "A4"], 0, .28, .34, .10) * .8
    m += brass(["D3", "A3", "F#4", "E5"], LAND - .1, .22, .8, .7)
    m += hum("D3", LAND, .8) * .2
    place(m, bell("A5"), LAND, .15, .08)
    return finish(room(m, 2.4, .4))


def harp_sky():
    """A quick harp run up to a soft shimmer."""
    m = pad(["D#4", "G4", "A#4"], .8, 1.1, .9) * .5
    run = ("D#4", "G4", "A#4", "D5", "F5", "G5", "A#5")
    for i, n in enumerate(run):
        place(m, harp(n), i * LAND / 7, -.6 + .2 * i, .30 + .02 * i)
    place(m, harp("D6"), LAND, .4, .5)
    place(m, harp("D#4"), LAND, -.3, .5)
    place(m, harp("G5"), LAND + .02, 0, .4)
    return finish(room(m, 2.2, .35))


def deep_calm():
    """Low and wide, almost no melody: a slow breath in and out."""
    m = pad(["C3", "G3", "D4", "E4"], .75, .95, 1.0) + hum("C3", LAND, 1.2) * .35
    place(m, felt("G4"), LAND, -.2, .28)
    place(m, felt("D5"), LAND + .28, .2, .26)
    return finish(room(m, 3.0, .4))


def two_notes():
    """Just two notes and their echo. Short and easy to remember."""
    m = pad(["A3", "E4"], .7, .8, .5) * .28
    for n, at, p in (("E5", LAND - .24, -.15), ("B5", LAND, .15)):
        place(m, bell(n), at, p, .5)
        place(m, felt(n), at, p, .3)
        place(m, wood(n), at, p, .25)
    place(m, felt("A3"), LAND, 0, .4)
    return finish(room(m, 1.5, .28))


TUNES = {"A-sunrise": sunrise, "B-horizon": horizon, "C-first-light": first_light, "D-awake": awake,
         "E-dawn-choir": dawn_choir, "F-glide": glide, "G-ascent": ascent, "H-harp-sky": harp_sky,
         "I-deep-calm": deep_calm, "J-two-notes": two_notes}


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else "."
    for name, make in TUNES.items():
        pcm = (make().T * 32767).round().astype("<i2")
        with wave.open(os.path.join(out, name + ".wav"), "wb") as f:
            f.setnchannels(2)
            f.setsampwidth(2)
            f.setframerate(RATE)
            f.writeframes(pcm.tobytes())


if __name__ == "__main__":
    main()
