"""Reads SBC, the sound of Bluetooth speakers, for tools/bttest.py: it checks every frame's
header and checksum and gives the samples. Plain Python, so about as slow as the sound is
long. Written apart from src/bluetooth/sbc.rs, so that one's mistakes don't hide here.
"""

import math

C = [0, 1.56575398e-04, 3.43256425e-04, 5.54620202e-04, 8.23919506e-04, 1.13992507e-03, 1.47640169e-03, 1.78371725e-03,
     2.01182542e-03, 2.10371989e-03, 1.99454554e-03, 1.61656283e-03, 9.02154502e-04, -1.78805361e-04, -1.64973098e-03, -3.49717454e-03,
     5.65949473e-03, 8.02941163e-03, 1.04584443e-02, 1.27472335e-02, 1.46525263e-02, 1.59045603e-02, 1.62208471e-02, 1.53184106e-02,
     1.29371806e-02, 8.85757540e-03, 2.92408442e-03, -4.91578024e-03, -1.46404076e-02, -2.61098752e-02, -3.90751381e-02, -5.31873032e-02,
     6.79989431e-02, 8.29847578e-02, 9.75753918e-02, 1.11196689e-01, 1.23264548e-01, 1.33264415e-01, 1.40753505e-01, 1.45389847e-01,
     1.46955068e-01]
C += [C[80 - i] * (1 if i // 16 % 2 == (80 - i) // 16 % 2 else -1) for i in range(41, 80)]
N = [[math.cos((i + 0.5) * (k + 4) * math.pi / 8) for i in range(8)] for k in range(16)]
OFFSET = {2: [-4, 0, 0, 0, 0, 0, 1, 2], 3: [-4, 0, 0, 0, 0, 0, 1, 2]}


def bits_for(loud, pool, rate):
    need = [[-5 if s == 0 else (d // 2 if (d := s - OFFSET[rate][b]) > 0 else d) for b, s in enumerate(side)] for side in loud]
    flat = [n for side in need for n in side]
    count, more, line = 0, 0, max(flat) + 1
    while True:
        line -= 1
        count += more
        more = sum(1 if line + 1 < n < line + 16 else 2 if n == line + 1 else 0 for n in flat)
        if count + more >= pool:
            break
    if count + more == pool:
        count += more
        line -= 1
    bits = [[0 if n < line + 2 else min(n - line, 16) for n in side] for side in need]
    order = [(c, b) for b in range(8) for c in range(2)]
    for c, b in order:
        if count >= pool:
            break
        if 2 <= bits[c][b] < 16:
            bits[c][b] += 1
            count += 1
        elif need[c][b] == line + 1 and pool > count + 1:
            bits[c][b] = 2
            count += 2
    for c, b in order:
        if count >= pool:
            break
        if bits[c][b] < 16:
            bits[c][b] += 1
            count += 1
    return bits


class Reader:
    def __init__(self):
        self.v = [[0.0] * 160, [0.0] * 160]

    def frame(self, d):
        """One frame at the start of `d`: (its length, [(left, right)] * 128)."""
        assert d[0] == 0x9C, f"SBC: a frame starts with {d[0]:#x}"
        rate, blocks, mode, how, bands = d[1] >> 6, d[1] >> 4 & 3, d[1] >> 2 & 3, d[1] >> 1 & 1, d[1] & 1
        assert rate in (2, 3) and blocks == 3 and mode in (2, 3) and how == 0 and bands == 1, f"SBC: settings {d[1]:#x}"
        pool = d[2]
        joint = mode == 3
        size = 12 + (16 * pool + 8 * joint + 7) // 8
        assert len(d) >= size, "SBC: half a frame"
        whole, at = int.from_bytes(d[4:size], "big"), (size - 4) * 8

        def take(n):
            nonlocal at
            at -= n
            return whole >> at & (1 << n) - 1

        joined = [take(1) for _ in range(8)] if joint else [0] * 8
        loud = [[take(4) for _ in range(8)] for _ in range(2)]
        crc, head = 0x0F, 64 + 8 * joint
        checked = int.from_bytes(d[1:3], "big") << head | whole >> at
        for i in reversed(range(16 + head)):
            crc = (crc << 1 ^ (0x1D if crc >> 7 != checked >> i & 1 else 0)) & 0xFF
        assert crc == d[3], "SBC: wrong checksum"
        bits = bits_for(loud, pool, rate)
        out = []
        for _ in range(16):
            s = [[((take(n) * 2 + 1) / ((1 << n) - 1) - 1) * 2 ** (loud[c][b] + 1) if (n := bits[c][b]) else 0.0 for b in range(8)] for c in range(2)]
            for b in range(8):
                if joined[b]:
                    s[0][b], s[1][b] = s[0][b] + s[1][b], s[0][b] - s[1][b]
            sides = []
            for c in range(2):
                v = self.v[c] = [sum(x * y for x, y in zip(row, s[c])) for row in N] + self.v[c][:144]
                sides.append([-8 * sum(v[32 * i + j] * C[16 * i + j] + v[32 * i + 24 + j] * C[16 * i + 8 + j] for i in range(5)) for j in range(8)])
            out += zip(*sides)
        return size, out
