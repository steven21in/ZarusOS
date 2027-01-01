#!/usr/bin/env python3
"""Makes assets/words.bin (\\ZARUS\\WORDS.BIN on the disk): the English words behind the
on-screen keyboard's suggestions and corrections (apps/words reads it).

    pip download --no-deps symspellpy==6.10.2        (a .whl: how often words are used)
    apt-get download scowl                           (a .deb: which words there are)
    python3 tools/mkwords.py symspellpy-*.whl scowl_*.deb [assets/words.bin]

Which words are right, and which start with a capital, comes from SCOWL (American and
British spelling, both right). How often each is used, and which often follows which, comes
from SymSpell's lists, counted in Google Books. NOTICE has the credits and licences.

The file (all numbers little-endian):
    "LZWORDS1", nodes u32, forms u32, firsts u32, pairs u32
    nodes   6 bytes each, a tree of letters in the order of its levels:
              letter (0-25: a-z, 26: ') | 0x20 last of its siblings | 0x40 has children
              how often the word that ends here is used (0: none ends here; 6 a doubling)
              the most of any word that starts with this
              first child (18 bits; without children, where the next node's would be), then
              0x040000 it starts with a capital, 0x080000 written in a way of its own
              (forms), 0x100000 never suggested
    forms   node u32, 16 bytes of text ("YouTube"), by node
    firsts  node u32, its first pair u32, by node; one more at the end
    pairs   the word that follows (node, 3 bytes), how often (1 byte), best first
"""
import collections, io, math, os, re, struct, subprocess, sys, tempfile, zipfile

CAPITAL, FORM, NEVER = 0x040000, 0x080000, 0x100000
# Used about this often when SymSpell's list doesn't have it, by SCOWL's level.
UNKNOWN = {10: 30e6, 20: 10e6, 35: 2e6, 40: 1e6, 50: 400e3, 55: 200e3, 60: 100e3, 70: 0, 80: 0}
# Followers kept for a word (half the most frequent, half those that stand out most: good
# morning), and the rarest pair.
FOLLOWERS, RAREST = 12, 4_000_000

# Said all the time, but not counted in the lists (they split at the ').
SHORT = {"don't": 900e6, "i'm": 900e6, "it's": 900e6, "can't": 500e6, "didn't": 500e6, "i've": 400e6, "that's": 500e6, "you're": 400e6,
         "i'll": 400e6, "doesn't": 300e6, "i'd": 250e6, "won't": 250e6, "isn't": 250e6, "wasn't": 200e6, "couldn't": 200e6, "wouldn't": 200e6,
         "we're": 200e6, "they're": 200e6, "there's": 200e6, "what's": 200e6, "let's": 200e6, "he's": 200e6, "she's": 150e6, "we'll": 150e6,
         "you'll": 150e6, "you've": 150e6, "we've": 150e6, "haven't": 150e6, "aren't": 120e6, "shouldn't": 100e6, "hasn't": 100e6,
         "weren't": 100e6, "they've": 80e6, "they'll": 80e6, "you'd": 80e6, "he'd": 80e6, "she'd": 60e6, "we'd": 60e6, "they'd": 60e6,
         "he'll": 60e6, "she'll": 50e6, "hadn't": 60e6, "who's": 60e6, "where's": 50e6, "how's": 40e6, "here's": 60e6, "it'll": 40e6,
         "that'll": 20e6, "o'clock": 40e6, "y'all": 10e6}
# Newer than the lists.
EXTRA = {"ok": 60e6, "wifi": 60e6, "YouTube": 40e6, "WhatsApp": 20e6, "iPhone": 30e6, "iPad": 20e6, "Android": 30e6,
         "Kotlin": 3e6, "Zarus": 1e6, "GitHub": 8e6, "LinkedIn": 8e6, "PayPal": 8e6, "Netflix": 10e6, "Instagram": 15e6, "Facebook": 40e6,
         "Google": 80e6, "Bluetooth": 15e6, "selfie": 3e6, "emoji": 3e6, "blog": 30e6, "app": 60e6, "apps": 50e6, "login": 30e6, "smartphone": 10e6,
         "Diwali": 2e6, "Bengaluru": 2e6, "Mumbai": 8e6, "rupee": 3e6, "rupees": 6e6, "covid": 5e6, "etc": 60e6, "hashtag": 2e6, "chatbot": 2e6,
         "Hyderabad": 5e6, "Chennai": 5e6, "Kolkata": 4e6, "Pune": 4e6, "Kerala": 5e6, "Karnataka": 3e6, "Gujarat": 3e6, "Maharashtra": 3e6,
         "Hindi": 8e6, "Tamil": 6e6, "Telugu": 2e6, "Marathi": 2e6, "Python": 8e6, "Java": 20e6, "JavaScript": 10e6, "Linux": 20e6,
         "async": 1e6, "struct": 2e6, "config": 4e6, "repo": 2e6, "backend": 3e6, "frontend": 3e6, "localhost": 1e6, "stdio": 5e5, "malware": 3e6}
# Of the words of two letters with capitals, those people write.
SMALL = "Mr Ms Dr St UK US EU UN TV PC ID CD DJ AI PM AM".split()
# Said more than written in books.
SAID = {"good": "morning night evening", "happy": "birthday new", "how": "are", "see": "you", "thanks": "for a so", "let's": "go see do", "i'm": "not going sorry",
        "don't": "know think want", "can't": "wait believe", "i'll": "be call see", "talk": "to later", "on": "my the", "i": "am have was", "it's": "a not the",
        "you're": "welcome not right", "what's": "up the your", "sounds": "good like", "no": "problem", "happens": "when"}
# Right when typed, never offered and never put in by a correction (and what starts so).
NEVER_WORDS = """fuck shit cunt nigger nigga faggot fag dyke kike spic chink gook wetback paki tranny retard whore slut bitch bastard asshole arsehole
wank twat prick cock dick pussy tits titty titties boob piss dildo blowjob cum jizz porn rape raping rapist raped incest pedophile paedophile
coon darkie darky honky wop dago raghead towelhead spastic bollocks motherfucker clit penis vagina anal anus orgasm masturbat
erotic hentai milf hooker sex sexy sexual suicide""".split()
# Those of them that only count as a whole word (cocktail, Dickens, cumulative, analysis).
WHOLE = set("cock dick prick cum fag spic coon wop dago anal rape boob dyke chink gook paki piss tits sex sexy sexual hooker suicide pussy milf titty twat".split())


def usage(n):
    return max(1, min(255, round(6 * math.log2(n)))) if n >= 2 else 1


def never(w):
    return any(w in (n, n + "s", n + "es", n + "ed", n + "ing", n + "er", n + "ers") if n in WHOLE else w.startswith(n) for n in NEVER_WORDS)


def scowl(deb):
    """(word as written, level) of the lists used."""
    with tempfile.TemporaryDirectory() as d:
        subprocess.run(["dpkg", "-x", deb, d], check=True)
        at = os.path.join(d, "usr/share/dict/scowl")
        for kind, most in (("words", 70), ("contractions", 60), ("upper", 80), ("proper-names", 80)):
            for place in ("english", "american", "british"):
                for level in (10, 20, 35, 40, 50, 55, 60, 70, 80):
                    path = os.path.join(at, f"{place}-{kind}.{level}")
                    if level <= most and os.path.exists(path):
                        for w in open(path, encoding="latin-1").read().split():
                            yield w, level


def main():
    wheel, deb, *out = sys.argv[1:]
    z = zipfile.ZipFile(wheel)
    lines = lambda name: io.TextIOWrapper(z.open("symspellpy/" + name), encoding="utf-8-sig")
    counts = {w: int(n) for w, n in (l.split() for l in lines("frequency_dictionary_en_82_765.txt"))}

    # Lower-case word -> [how often, as written].
    words = {}
    def add(w, n):
        low = w.lower()
        if not re.fullmatch(r"[a-z]+('[a-z]+)*", low) or len(low) > 24 or len(low) == 1 and low not in "ai":
            return
        old = words.get(low)
        # (A word that is also a name stays small: may, bill, china.)
        if old is None or w == low:
            words[low] = [max(n, old[0] if old else 0), w]
        else:
            old[0] = max(old[0], n)
    for w, level in scowl(deb):
        low = w.lower()
        # (Whose: apps/words takes the 's off itself.)
        if low.endswith("'s") and low not in SHORT:
            continue
        n = SHORT.get(low) or counts.get(low, 0)
        # Rare words only where they are used at all: each one is a slip that isn't found.
        if level >= 70 and n < (300_000 if w == low else 2_000_000):
            continue
        # (Th, Ar, Sm: the elements and the like.)
        if len(w) == 2 and w != low and w not in SMALL:
            continue
        add(w, n or UNKNOWN[level])
    for w, n in SHORT.items():
        add("I" + w[1:] if w.startswith("i'") else w, n)
    for w, n in EXTRA.items():
        add(w, max(n, counts.get(w.lower(), 0)))
        if not w[1:].islower():
            words[w.lower()][1] = w
    words["i"] = [counts["i"], "I"]

    # The tree, level by level.
    root = {}
    for low in words:
        t = root
        for c in low:
            t = t.setdefault(c, {})
        t["$"] = low
    letter = lambda c: 26 if c == "'" else ord(c) - 97
    nodes, place = [], {}
    queue = collections.deque([(root, None)])
    while queue:
        t, parent = queue.popleft()
        kids = sorted((c for c in t if c != "$"), key=letter)
        if parent is not None:
            nodes[parent][3] = len(nodes)
        for i, c in enumerate(kids):
            k = t[c]
            w = k.get("$")
            flags = 0
            if w:
                place[w] = len(nodes)
                written = words[w][1]
                flags = 0 if written == w else CAPITAL if written == w[0].upper() + w[1:] else FORM
                flags |= NEVER if never(w) else 0
            has = any(x != "$" for x in k)
            nodes.append([letter(c) | (0x20 if i == len(kids) - 1 else 0) | (0x40 if has else 0), usage(words[w][0]) if w else 0, 0, 0, flags])
            queue.append((k, len(nodes) - 1))
    # (Without children the queue still gives a node the place where they would be.)
    assert len(nodes) < 1 << 18, len(nodes)
    assert all(a[3] <= b[3] for a, b in zip(nodes, nodes[1:]))
    for n in reversed(nodes):
        best = n[1] if not n[4] & NEVER else 0
        if n[0] & 0x40:
            k = n[3]
            while True:
                best = max(best, nodes[k][2])
                if nodes[k][0] & 0x20:
                    break
                k += 1
        n[2] = best
    forms = sorted((place[w], written) for w, (_, written) in words.items() if nodes[place[w]][4] & FORM)

    follow = collections.defaultdict(list)
    for l in lines("frequency_bigramdictionary_en_243_342.txt"):
        a, b, n = l.split()
        if int(n) >= RAREST and a in place and b in place and not never(a) and not never(b) and a != b:
            follow[place[a]].append((int(n), place[b]))
    for a, nexts in SAID.items():
        for i, b in enumerate(nexts.split()):
            follow[place[a]] = [p for p in follow[place[a]] if p[1] != place[b]] + [(int((900 - 100 * i) * 1e6), place[b])]
    firsts, pairs = [], []
    for a in sorted(follow):
        firsts.append((a, len(pairs)))
        most = sorted(follow[a], reverse=True)
        rest = most[FOLLOWERS // 2:]
        # (By how much more often than each word alone, but not the odd ones.)
        rest.sort(key=lambda p: usage(p[0]) * 1.5 - nodes[p[1]][1], reverse=True)
        pairs += most[:FOLLOWERS // 2] + sorted(rest[:FOLLOWERS // 2], reverse=True)
    firsts.append((0xFFFFFFFF, len(pairs)))

    f = bytearray(b"LZWORDS1" + struct.pack("<4I", len(nodes), len(forms), len(firsts), len(pairs)))
    for a, n, best, child, flags in nodes:
        f += bytes((a, n, best)) + (child | flags).to_bytes(3, "little")
    for n, w in forms:
        f += struct.pack("<I16s", n, w.encode())
    for a, at in firsts:
        f += struct.pack("<II", a, at)
    for n, b in pairs:
        f += b.to_bytes(3, "little") + bytes([usage(n)])
    to = out[0] if out else os.path.join(os.path.dirname(__file__), "../assets/words.bin")
    open(to, "wb").write(f)
    print(f"{len(words)} words, {len(nodes)} nodes, {len(forms)} forms, {len(firsts) - 1} words with followers, {len(pairs)} pairs: {len(f) >> 10} KB")


main()
