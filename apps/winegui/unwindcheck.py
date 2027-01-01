"""Check a 64-bit DLL's exception table: sorted, no overlaps, readable unwind records.

    python3 unwindcheck.py FILE.dll      (exit code 1 when something is wrong)
"""
import struct
import sys


def check(data):
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    sections, opt_size = struct.unpack_from("<H", data, pe + 6)[0], struct.unpack_from("<H", data, pe + 20)[0]
    table, size = struct.unpack_from("<II", data, pe + 24 + 112 + 3 * 8)
    parts = [struct.unpack_from("<IIII", data, pe + 24 + opt_size + 40 * i + 8) for i in range(sections)]

    def at(rva):
        for _, start, length, offset in parts:
            if start <= rva < start + length:
                return offset + rva - start
        return None

    wrong, last = [], 0
    for i in range(size // 12):
        begin, end, info = struct.unpack_from("<III", data, at(table) + 12 * i)
        place = at(info & ~1)
        version = data[place] & 7 if place is not None else None
        if begin < last or end <= begin or version not in (1, 2):
            wrong.append(f"function {begin:#x}..{end:#x}: record {info:#x}, version {version}")
        last = end
    return size // 12, wrong


if __name__ == "__main__":
    count, wrong = check(open(sys.argv[1], "rb").read())
    print(f"{sys.argv[1]}: {count} functions, {len(wrong)} bad unwind records")
    print("\n".join(wrong[:10]))
    sys.exit(1 if wrong else 0)
