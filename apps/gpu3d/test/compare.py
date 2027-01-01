"""compare.py NAME LINUX1 LINUX2 WINDOWS: compare the dumps that shim/stub.c writes.

Where words already differ between two runs of the same Linux build, the driver copied
memory it never filled in (old stack contents behind a table in its dynamic state). Such
a 256-byte block of a buffer isn't compared; the command batches always are. The buffer
with Mesa's name and version in it differs by design."""
import sys

NAME_BUFFER = "effeffffe000"  # intel_debug_identifier.c, for error reports


def load(path):
    """{(submit, buffer, place): word} the buffers with their sizes, and which
    words are commands."""
    words, shape, batches, submit, buf = {}, [], set(), 0, ""
    for line in open(path):
        if line.startswith("submit"):
            submit += 1
            shape.append(line.strip())
        elif line.startswith("    +"):
            place, word = line.split()
            words[submit, buf, int(place[1:], 16)] = word
        elif line.startswith("  "):
            for word in line.split():
                words[submit, buf, len(batch) * 4] = word
                batches.add((submit, buf, len(batch) * 4))
                batch.append(word)
        elif line.strip():
            buf = line.split()[0]
            batch = []
            shape.append(line.split(" sum ")[0].strip())
    return words, shape, batches


def main(name, one, two, win):
    (a, sa, batches), (b, _, _), (w, sw, _) = load(one), load(two), load(win)
    if not a:
        sys.exit(f"{name}: nothing was submitted")
    if sa != sw:
        print(f"{name}: different buffers or submissions")
        print("\n".join(f"  {x}\n  {y}" for x, y in zip(sa, sw) if x != y))
        return 1
    unfilled = {(k[0], k[1], k[2] >> 8) for k in a.keys() | b.keys() if a.get(k) != b.get(k) and k not in batches}
    left_out = [k for k in a if (k[0], k[1], k[2] >> 8) in unfilled and k not in batches]
    wrong = sorted(k for k in a.keys() | w.keys() if a.get(k) != w.get(k) and k[1] != NAME_BUFFER
                   and (k in batches or (k[0], k[1], k[2] >> 8) not in unfilled))
    print(f"{name}: {len(sa)} buffers and submissions, {len(a)} words ({len(batches)} of commands), "
          f"{len(left_out)} left out as never filled in, {len(wrong)} wrong")
    if len(left_out) > len(a) // 100:
        sys.exit(f"{name}: too much left out to say anything")
    for k in wrong[:20]:
        print(f"  submit {k[0]} buffer {k[1]} +{k[2]:x}: Linux {a.get(k, '0')}, Windows {w.get(k, '0')}")
    return 1 if wrong else 0


sys.exit(main(*sys.argv[1:]))
