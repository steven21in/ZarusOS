"""Turn YARA rules into Zarus OS's compact rule file (\\ZARUS\\RULES.BIN), which the
malware scanner (apps/scanner/src/yara.rs) runs on every program and installer.

The kernel has no room for a full YARA engine (YARA-X needs std and a JIT compiler), so
the PC does the heavy part: rules are parsed here, each text/hex pattern gets a short
"atom" (a few fixed bytes), and the atoms of all rules go into one Aho-Corasick
automaton, built here and stored ready to walk. The kernel only walks it, checks each
candidate against the full pattern and runs the rule's condition (small stack code).

Supported (most rules of the chosen sets): text strings with ascii/wide/nocase/fullword/
private, hex strings with ?? / nibble wildcards, ~ (not), jumps and alternatives;
conditions with and/or/not, comparisons and arithmetic, filesize, KB/MB, intN/uintN(be),
$a, #a, @a[i], !a[i], $a at X, $a in (X..Y), any/all/none/N/N% of (them | set), and
earlier rules by name. Left out (counted): regular expressions, modules (pe, math,
hash...), for loops, xor/base64 strings, external variables, global rules.

Every rule is first compiled with real YARA-X (`pip install yara-x`) when it is
installed, so only rules YARA-X accepts are converted.

Usage (normally through `python tools/zarus.py rules`):
    python tools/yarac.py OUT.BIN SOURCE_NAME=DIR [SOURCE_NAME=DIR ...]
"""

import os
import re
import struct
import sys

MAX_ATOM = 6
MAX_JUMP = 1 << 16  # unbounded jumps ([-], [n-]) are searched this far at most


class Skip(Exception):
    """This rule uses something the kernel's engine doesn't do."""


# ----------------------------------------------------------------------------- lexing

TOKEN = re.compile(r"""
    (?P<ws>\s+|//[^\n]*|/\*.*?\*/)
  | (?P<str>"(?:\\.|[^"\\\n])*")
  | (?P<num>0x[0-9a-fA-F]+|0o[0-7]+|\d+(?:\.\d+)?(?:KB|MB)?)
  | (?P<var>[$#@!][A-Za-z0-9_]*\*?)
  | (?P<id>[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)*)
  | (?P<op>\.\.|\.|<<|>>|<=|>=|==|!=|[-+*\\%&|^~<>(){}\[\],:=])
""", re.S | re.X)


def lex_condition(text):
    out, pos = [], 0
    while pos < len(text):
        m = TOKEN.match(text, pos)
        if not m:
            raise Skip(f"can't read condition near {text[pos:pos + 20]!r}")
        pos = m.end()
        if m.lastgroup != "ws":
            out.append((m.lastgroup, m.group()))
    return out


def unescape_text(s):
    out, i = bytearray(), 0
    while i < len(s):
        c = s[i]
        if c == "\\" and i + 1 < len(s):
            n = s[i + 1]
            if n == "x":
                out.append(int(s[i + 2:i + 4], 16))
                i += 4
                continue
            out.append({"n": 10, "t": 9, "r": 13, '"': 34, "\\": 92}.get(n, ord(n)))
            i += 2
            continue
        out.extend(c.encode("utf-8"))
        i += 1
    return bytes(out)


# ------------------------------------------------------------------- rule source split

def strip_comments(src):
    """Blank out // and /* */ comments, but not inside "strings" or /regexes/ (a text
    string such as "image/gif, */*" holds what looks like a comment start)."""
    out, i, n = list(src), 0, len(src)
    while i < n:
        c = src[i]
        if c == '"':
            i += 1
            while i < n and src[i] not in '"\n':
                i += 2 if src[i] == "\\" else 1
            i += 1
        elif src.startswith("//", i):
            while i < n and src[i] != "\n":
                out[i] = " "
                i += 1
        elif src.startswith("/*", i):
            end = src.find("*/", i + 2)
            end = n if end < 0 else end + 2
            for k in range(i, end):
                if out[k] != "\n":
                    out[k] = " "
            i = end
        elif c == "/" and re.search(r"=\s*$", src[max(0, i - 20):i]):
            i += 1
            while i < n and src[i] not in "/\n":
                i += 2 if src[i] == "\\" else 1
            i += 1
        else:
            i += 1
    return "".join(out)


def split_rules(src):
    """Yield (flags, name, meta, strings_text, condition_text) for each rule."""
    src = strip_comments(src)
    i = 0
    head = re.compile(r"((?:(?:private|global)\s+)*)rule\s+([A-Za-z_]\w*)\s*(?::[^{]*)?\{")
    while True:
        m = head.search(src, i)
        if not m:
            return
        # Find the rule's closing brace, skipping strings, hex blocks, regexes, comments.
        j, depth = m.end(), 1
        while j < len(src) and depth:
            c = src[j]
            if c == '"':
                j += 1
                while j < len(src) and src[j] != '"':
                    j += 2 if src[j] == "\\" else 1
            elif c == "/" and src[j:j + 2] == "//":
                j = src.find("\n", j)
                j = len(src) if j < 0 else j
                continue
            elif c == "/" and re.search(r"=\s*$", src[max(0, j - 20):j]):
                j += 1
                while j < len(src) and src[j] != "/":
                    j += 2 if src[j] == "\\" else 1
            elif c == "{":
                depth += 1
            elif c == "}":
                depth -= 1
            j += 1
        body = src[m.end():j - 1]
        i = j
        flags = m.group(1).split()
        parts = re.split(r"(?m)^\s*(meta|strings|condition)\s*:", body)
        sections = {parts[k]: parts[k + 1] for k in range(1, len(parts) - 1, 2)}
        meta = {}
        for line in sections.get("meta", "").splitlines():
            mm = re.match(r'\s*(\w+)\s*=\s*(".*"|\S+)', line)
            if mm:
                meta[mm.group(1)] = mm.group(2).strip('"')
        yield flags, m.group(2), meta, sections.get("strings", ""), sections.get("condition", "")


# ---------------------------------------------------------------------------- strings

def parse_hex(text):
    """Hex string body -> token list: ('b',v) ('m',v,mask) ('n',v,mask) ('j',lo,hi) ('alt',[seq])."""
    t = re.sub(r"//[^\n]*", "", text)
    pos = 0

    def seq(stop):
        nonlocal pos
        out = []
        while pos < len(t):
            c = t[pos]
            if c.isspace():
                pos += 1
            elif c in stop:
                return out
            elif c == "[":
                end = t.index("]", pos)
                r = t[pos + 1:end].replace(" ", "")
                pos = end + 1
                if "-" in r:
                    a, b = r.split("-")
                    lo, hi = int(a or 0), (int(b) if b else MAX_JUMP)
                else:
                    lo = hi = int(r)
                out.append(("j", lo, min(hi, MAX_JUMP)))
            elif c == "(":
                pos += 1
                alts = []
                while True:
                    alts.append(seq("|)"))
                    if t[pos] == ")":
                        pos += 1
                        break
                    pos += 1
                out.append(("alt", alts))
            else:
                neg = c == "~"
                if neg:
                    pos += 1
                h = t[pos:pos + 2]
                pos += 2
                if len(h) != 2 or not re.fullmatch(r"[0-9a-fA-F?]{2}", h):
                    raise Skip(f"odd hex {h!r}")
                v = int(h.replace("?", "0"), 16)
                mask = (0x00 if h[0] == "?" else 0xF0) | (0x00 if h[1] == "?" else 0x0F)
                if neg:
                    out.append(("n", v, mask))
                elif mask == 0xFF:
                    out.append(("b", v))
                else:
                    out.append(("m", v, mask))
        return out

    return seq("")


def parse_strings(text):
    """-> list of (name, kind, value, modifiers)."""
    out = []
    pos = 0
    pat = re.compile(r'\s*(\$\w*)\s*=\s*')
    while True:
        while pos < len(text) and text[pos].isspace():
            pos += 1
        if text.startswith("//", pos):
            pos = text.find("\n", pos)
            if pos < 0:
                break
            continue
        m = pat.match(text, pos)
        if not m:
            if text[pos:].strip():
                raise Skip(f"can't read strings near {text[pos:pos + 30]!r}")
            break
        name, pos = m.group(1), m.end()
        c = text[pos]
        if c == '"':
            j = pos + 1
            while text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            kind, value, pos = "text", unescape_text(text[pos + 1:j]), j + 1
        elif c == "{":
            j = text.index("}", pos)
            kind, value, pos = "hex", parse_hex(text[pos + 1:j]), j + 1
        elif c == "/":
            raise Skip("regular expression")
        else:
            raise Skip("unknown string kind")
        mm = re.match(r"[ \t]*((?:(?:ascii|wide|nocase|fullword|private|xor|base64|base64wide)(?:\([^)]*\))?[ \t]*)*)", text[pos:])
        mods = set(re.findall(r"[a-z0-9]+", re.sub(r"\([^)]*\)", "", mm.group(1))))
        pos += mm.end()
        if mods & {"xor", "base64", "base64wide"}:
            raise Skip("xor/base64 string")
        out.append((name, kind, value, mods))
    return out


def variants(kind, value, mods):
    """-> list of (tokens, nocase, fullword, wide)."""
    if kind == "hex":
        return [(value, False, False, False)]
    res = []
    nocase, full = "nocase" in mods, "fullword" in mods
    if "wide" in mods:
        res.append(([("b", b) for c in value for b in (c, 0)], nocase, full, True))
    if "ascii" in mods or "wide" not in mods:
        res.append(([("b", c) for c in value], nocase, full, False))
    return res


def fixed_len(seq):
    n = 0
    for t in seq:
        if t[0] in "bmn":
            n += 1
        elif t[0] == "j":
            if t[1] != t[2]:
                return None
            n += t[1]
        else:
            ls = {fixed_len(a) for a in t[1]}
            if len(ls) != 1 or None in ls:
                return None
            n += ls.pop()
    return n


def pick_atom(seq, nocase):
    """Best run of exact bytes at a fixed offset from the start -> (offset, bytes)."""
    runs, cur, off, start = [], [], 0, 0
    for t in seq:
        if t[0] == "b":
            if not cur:
                start = off
            cur.append(t[1])
            off += 1
            continue
        if cur:
            runs.append((start, bytes(cur)))
            cur = []
        if t[0] in "mn":
            off += 1
        elif t[0] == "j" and t[1] == t[2]:
            off += t[1]
        elif t[0] == "alt" and fixed_len([t]) is not None:
            off += fixed_len([t])
        else:
            break  # variable length from here: atoms must be at a known offset
    if cur:
        runs.append((start, bytes(cur)))
    best, best_q = None, -1
    for start, run in runs:
        for i in range(len(run)):
            for n in range(min(MAX_ATOM, len(run) - i), 1, -1):
                a = run[i:i + n]
                q = sum(0 if b in (0, 0xFF, 0x20, 0xCC, 0x90) else 2 for b in a) + len(set(a)) + n
                if q > best_q:
                    best, best_q = (start + i, a.lower() if nocase else a), q
                break  # the longest at this start is the best there
    if best is None or best_q < 4:
        raise Skip("no good atom")
    return best


def encode_tokens(seq):
    out = bytearray()
    for t in seq:
        if t[0] == "b":
            out += bytes([1, t[1]])
        elif t[0] == "m":
            out += bytes([2, t[1], t[2]])
        elif t[0] == "n":
            out += bytes([3, t[1], t[2]])
        elif t[0] == "j":
            out += bytes([4]) + struct.pack("<II", t[1], t[2])
        else:
            out += bytes([5, len(t[1])])
            for a in t[1]:
                e = encode_tokens(a)
                out += struct.pack("<H", len(e)) + e
    return bytes(out)


# ------------------------------------------------------------------------- conditions

OPS = {"PUSH": 0, "FILESIZE": 1, "MATCHED": 2, "COUNT": 3, "OFFSET": 4, "LENGTH": 5, "AT": 6, "IN": 7, "OF": 8, "RULE": 9,
       "INT": 10, "PEINT": 50, "PEFN": 51, "SIGANY": 52, "+": 20, "-": 21, "*": 22, "\\": 23, "%": 24, "&": 25, "|": 26, "^": 27, "<<": 28, ">>": 29,
       "==": 30, "!=": 31, "<": 32, "<=": 33, ">": 34, ">=": 35, "and": 36, "or": 37, "not": 38, "~": 39, "neg": 40}
INTFN = re.compile(r"^(u?)int(8|16|32)(be)?$")

# The `pe` module (src/yarape.rs): number fields (PEINT n), functions that give a number
# or true/false (PEFN kind), and `for any i in (0..pe.number_of_signatures): (...)`
# over the signers' certificates (SIGANY).
PE_INT = {"is_pe": 0, "machine": 1, "timestamp": 2, "characteristics": 3, "number_of_sections": 4, "subsystem": 5,
          "entry_point": 6, "entry_point_raw": 7, "number_of_exports": 8, "number_of_imports": 9,
          "number_of_imported_functions": 10, "number_of_signatures": 11}
PE_CALL = {"is_dll": 12, "is_32bit": 13, "is_64bit": 14}
PE_CONST = {
    "MACHINE_UNKNOWN": 0, "MACHINE_I386": 0x14C, "MACHINE_AMD64": 0x8664, "MACHINE_ARM": 0x1C0, "MACHINE_ARMNT": 0x1C4,
    "MACHINE_ARM64": 0xAA64, "MACHINE_IA64": 0x200, "MACHINE_THUMB": 0x1C2,
    "RELOCS_STRIPPED": 0x1, "EXECUTABLE_IMAGE": 0x2, "LINE_NUMS_STRIPPED": 0x4, "LOCAL_SYMS_STRIPPED": 0x8,
    "AGGRESIVE_WS_TRIM": 0x10, "LARGE_ADDRESS_AWARE": 0x20, "BYTES_REVERSED_LO": 0x80, "MACHINE_32BIT": 0x100,
    "DEBUG_STRIPPED": 0x200, "REMOVABLE_RUN_FROM_SWAP": 0x400, "NET_RUN_FROM_SWAP": 0x800, "SYSTEM": 0x1000,
    "DLL": 0x2000, "UP_SYSTEM_ONLY": 0x4000, "BYTES_REVERSED_HI": 0x8000,
    "SUBSYSTEM_UNKNOWN": 0, "SUBSYSTEM_NATIVE": 1, "SUBSYSTEM_WINDOWS_GUI": 2, "SUBSYSTEM_WINDOWS_CUI": 3,
    "SUBSYSTEM_OS2_CUI": 5, "SUBSYSTEM_POSIX_CUI": 7, "SUBSYSTEM_NATIVE_WINDOWS": 8, "SUBSYSTEM_WINDOWS_CE_GUI": 9,
    "SUBSYSTEM_EFI_APPLICATION": 10, "SUBSYSTEM_EFI_BOOT_SERVICE_DRIVER": 11, "SUBSYSTEM_EFI_RUNTIME_DRIVER": 12,
    "SUBSYSTEM_EFI_ROM_IMAGE": 13, "SUBSYSTEM_XBOX": 14, "SUBSYSTEM_WINDOWS_BOOT_APPLICATION": 16,
}
SIG_FIELD = {"subject": 0, "issuer": 1, "serial": 2, "not_before": 3, "not_after": 4}
SIG_STR_OP = {"==": 0, "!=": 1, "contains": 2, "icontains": 3, "startswith": 4, "endswith": 5, "iequals": 6,
              "istartswith": 7, "iendswith": 8}
SIG_INT_OP = {"==": 10, "!=": 11, "<": 12, "<=": 13, ">": 14, ">=": 15}
FLIP = {"<": ">", "<=": ">=", ">": "<", ">=": "<=", "==": "==", "!=": "!="}


class Cond:
    def __init__(self, toks, strings, rules):
        self.t, self.i, self.code = toks, 0, bytearray()
        self.strings, self.rules = strings, rules  # name -> global string id; rule name -> id

    def peek(self, k=0):
        return self.t[self.i + k] if self.i + k < len(self.t) else (None, None)

    def take(self, v=None):
        tok = self.peek()
        if tok[0] is None or (v is not None and tok[1] != v):
            raise Skip(f"expected {v!r}, got {tok[1]!r}")
        self.i += 1
        return tok

    def emit(self, op, *args):
        self.code.append(OPS[op])
        for fmt, a in args:
            self.code += struct.pack("<" + fmt, a)

    def parse(self):
        self.expr_or()
        if self.peek()[0] is not None:
            raise Skip(f"left over {self.peek()[1]!r}")
        return bytes(self.code)

    def expr_or(self):
        self.expr_and()
        while self.peek()[1] == "or":
            self.take()
            self.expr_and()
            self.emit("or")

    def expr_and(self):
        self.expr_not()
        while self.peek()[1] == "and":
            self.take()
            self.expr_not()
            self.emit("and")

    def expr_not(self):
        if self.peek()[1] == "not":
            self.take()
            self.expr_not()
            self.emit("not")
            return
        self.expr_cmp()

    def expr_cmp(self):
        self.binary(0)
        while self.peek()[1] in ("==", "!=", "<", "<=", ">", ">="):
            op = self.take()[1]
            self.binary(0)
            self.emit(op)
        if self.peek()[1] in ("contains", "icontains", "startswith", "endswith", "matches", "iequals"):
            raise Skip("string operator")

    LEVELS = [("|",), ("^",), ("&",), ("<<", ">>"), ("+", "-"), ("*", "\\", "%")]

    def binary(self, lvl):
        if lvl == len(self.LEVELS):
            return self.unary()
        self.binary(lvl + 1)
        while self.peek()[1] in self.LEVELS[lvl]:
            op = self.take()[1]
            self.binary(lvl + 1)
            self.emit(op)

    def unary(self):
        if self.peek()[1] == "-":
            self.take()
            self.unary()
            self.emit("neg")
        elif self.peek()[1] == "~":
            self.take()
            self.unary()
            self.emit("~")
        else:
            self.primary()

    def number(self, s):
        mult = 1
        if s.endswith("KB"):
            s, mult = s[:-2], 1024
        elif s.endswith("MB"):
            s, mult = s[:-2], 1 << 20
        if "." in s:
            raise Skip("float")
        return int(s, 0) * mult

    def string_set(self):
        """`them` or `($a, $b*)` -> list of string ids."""
        if self.peek()[1] == "them":
            self.take()
            ids = list(self.strings.values())
        else:
            self.take("(")
            ids = []
            while True:
                kind, v = self.take()
                if kind != "var" or not v.startswith("$"):
                    raise Skip("set of rules")
                if v.endswith("*"):
                    ids += [i for n, i in self.strings.items() if n.startswith(v[:-1])]
                else:
                    ids.append(self.sid(v))
                if self.peek()[1] == ")":
                    self.take()
                    break
                self.take(",")
        if not ids:
            raise Skip("empty set")
        return ids

    def sid(self, v):
        name = "$" + v[1:]
        if name not in self.strings:
            raise Skip(f"unknown string {v}")
        return self.strings[name]

    def of(self, kind, n_on_stack):
        ids = self.string_set()
        if self.peek()[1] in ("at", "in"):
            raise Skip("of ... at/in")
        self.code.append(OPS["OF"])
        self.code += struct.pack("<BH", kind, len(ids))
        for i in ids:
            self.code += struct.pack("<I", i)

    def primary(self):
        kind, v = self.peek()
        if v == "(":
            self.take()
            self.expr_or()
            self.take(")")
            return
        if kind == "num":
            self.take()
            n = self.number(v)
            if self.peek()[1] == "of":
                self.take()
                self.emit("PUSH", ("q", n))
                self.of(2, True)
                return
            if self.peek()[1] == "%":
                # N% of ...
                if self.peek(1)[1] == "of":
                    self.take()
                    self.take()
                    self.emit("PUSH", ("q", n))
                    self.of(3, True)
                    return
            self.emit("PUSH", ("q", n))
            return
        if v in ("any", "all", "none") and self.peek(1)[1] == "of":
            self.take()
            self.take()
            self.of({"any": 0, "all": 1, "none": 4}[v], False)
            return
        if v in ("true", "false"):
            self.take()
            self.emit("PUSH", ("q", 1 if v == "true" else 0))
            return
        if v == "filesize":
            self.take()
            self.emit("FILESIZE")
            return
        if kind == "var":
            self.take()
            p = v[0]
            if v.endswith("*") or len(v) == 1:
                raise Skip("anonymous/wildcard string in expression")
            s = self.sid(v)
            if p == "$":
                if self.peek()[1] == "at":
                    self.take()
                    self.binary(0)
                    self.emit("AT", ("I", s))
                elif self.peek()[1] == "in":
                    self.take()
                    self.take("(")
                    self.binary(0)
                    self.take("..")
                    self.binary(0)
                    self.take(")")
                    self.emit("IN", ("I", s))
                else:
                    self.emit("MATCHED", ("I", s))
            elif p == "#":
                if self.peek()[1] == "in":
                    raise Skip("#a in range")
                self.emit("COUNT", ("I", s))
            else:
                if self.peek()[1] == "[":
                    self.take()
                    self.expr_or()
                    self.take("]")
                else:
                    self.emit("PUSH", ("q", 1))
                self.emit("OFFSET" if p == "@" else "LENGTH", ("I", s))
            return
        if kind == "id" and (v == "for" or v.startswith("pe.")):
            return self.pe(v)
        if kind == "id":
            m = INTFN.match(v)
            if m and self.peek(1)[1] == "(":
                self.take()
                self.take("(")
                self.expr_or()
                self.take(")")
                size = int(m.group(2)) // 8
                self.code.append(OPS["INT"])
                self.code += struct.pack("<BBB", size, 1 if m.group(3) else 0, 0 if m.group(1) else 1)
                return
            if v in self.rules:
                self.take()
                self.emit("RULE", ("I", self.rules[v]))
                return
            raise Skip(f"unsupported name {v}")
        raise Skip(f"unsupported {v!r}")


    def text(self):
        kind, v = self.take()
        if kind != "str":
            raise Skip("pe call with a non-text argument")
        return unescape_text(v[1:-1])

    def pe(self, v):
        if v == "for":
            return self.sig_loop()
        name = v[3:]
        if name in PE_CONST:
            self.take()
            self.emit("PUSH", ("q", PE_CONST[name]))
            return
        if name in PE_INT and self.peek(1)[1] != "(":
            self.take()
            self.emit("PEINT", ("B", PE_INT[name]))
            return
        if name in PE_CALL and self.peek(1)[1] == "(":
            self.take()
            self.take("(")
            self.take(")")
            self.emit("PEINT", ("B", PE_CALL[name]))
            return
        if name == "imphash" and self.peek(1)[1] == "(":
            # pe.imphash() == "..." (or !=): one op giving true/false.
            self.take()
            self.take("(")
            self.take(")")
            op = self.take()[1]
            if op not in ("==", "!="):
                raise Skip("pe.imphash() used other than == / !=")
            h = self.text().lower()
            if not re.fullmatch(rb"[0-9a-f]{32}", h):
                raise Skip("bad imphash")
            self.pefn(0, bytes.fromhex(h.decode()))
            if op == "!=":
                self.emit("not")
            return
        if name in ("exports", "imports") and self.peek(1)[1] == "(":
            self.take()
            self.take("(")
            a = self.text()
            if name == "exports":
                self.take(")")
                self.pefn(1, a)
                return
            if self.peek()[1] == ",":
                self.take()
                b = self.text()
                self.take(")")
                self.pefn(3, a + b"\0" + b)
                return
            self.take(")")
            self.pefn(2, a)
            return
        raise Skip(f"unsupported name {v}")

    def pefn(self, kind, arg):
        self.code.append(OPS["PEFN"])
        self.code += struct.pack("<BH", kind, len(arg)) + arg

    def sig_loop(self):
        """for any i in (0..pe.number_of_signatures): ( pred and pred ... )"""
        self.take("for")
        if self.take()[1] != "any":
            raise Skip("for loop other than `for any`")
        var = self.take()[1]
        self.take("in")
        self.take("(")
        if self.take()[1] != "0":
            raise Skip("for loop range")
        self.take("..")
        if self.take()[1] != "pe.number_of_signatures":
            raise Skip("for loop range")
        self.take(")")
        self.take(":")
        self.take("(")
        body = bytearray()
        self.sig_or(var, body)
        self.take(")")
        # The body: checks (field, op, value) and 0xF0 and / 0xF1 or / 0xF2 not, in
        # postfix order, run for each signer.
        self.code.append(OPS["SIGANY"])
        self.code += struct.pack("<H", len(body)) + body

    def sig_or(self, var, out):
        self.sig_and(var, out)
        while self.peek()[1] == "or":
            self.take()
            self.sig_and(var, out)
            out.append(0xF1)

    def sig_and(self, var, out):
        self.sig_not(var, out)
        while self.peek()[1] == "and":
            self.take()
            self.sig_not(var, out)
            out.append(0xF0)

    def sig_not(self, var, out):
        if self.peek()[1] == "not":
            self.take()
            self.sig_not(var, out)
            out.append(0xF2)
        elif self.peek()[1] == "(":
            self.take()
            self.sig_or(var, out)
            self.take(")")
        else:
            out += self.sig_pred(var)

    def sig_field(self, var):
        if self.peek()[1] != "pe.signatures":
            return None
        self.take()
        self.take("[")
        if self.take()[1] != var:
            raise Skip("signature index")
        self.take("]")
        self.take(".")
        f = self.take()[1]
        if f not in SIG_FIELD:
            raise Skip(f"signature field {f}")
        return SIG_FIELD[f]

    def sig_const(self):
        kind, v = self.take()
        if kind == "str":
            return ("s", unescape_text(v[1:-1]))
        if kind == "num":
            return ("i", self.number(v))
        raise Skip("signature compared with an expression")

    def sig_pred(self, var):
        f = self.sig_field(var)
        if f is not None:
            op = self.take()[1]
            c = self.sig_const()
        else:
            c = self.sig_const()
            op = self.take()[1]
            if c[0] == "s":
                raise Skip("text before a signature field")
            op = FLIP.get(op, op)
            f = self.sig_field(var)
            if f is None:
                raise Skip("signature condition")
        if f in (3, 4):
            if c[0] != "i" or op not in SIG_INT_OP:
                raise Skip("signature time check")
            return struct.pack("<BBq", f, SIG_INT_OP[op], c[1])
        if c[0] != "s" or op not in SIG_STR_OP:
            raise Skip("signature text check")
        return struct.pack("<BBH", f, SIG_STR_OP[op], len(c[1])) + c[1]


# --------------------------------------------------------------------------- automaton

def build_automaton(atoms):
    """atoms: list of (bytes, variant id) -> (states, root table). Each state:
    (transitions dict, fail, outputs)."""
    goto, fail, out = [{}], [0], [[]]
    for a, vid in atoms:
        s = 0
        for b in a:
            if b not in goto[s]:
                goto.append({})
                fail.append(0)
                out.append([])
                goto[s][b] = len(goto) - 1
            s = goto[s][b]
        out[s].append(vid)
    from collections import deque
    q = deque()
    for b, s in goto[0].items():
        q.append(s)
    while q:
        r = q.popleft()
        for b, s in goto[r].items():
            q.append(s)
            f = fail[r]
            while f and b not in goto[f]:
                f = fail[f]
            fail[s] = goto[f][b] if b in goto[f] and goto[f][b] != s else 0
            out[s] = out[s] + out[fail[s]]
    return goto, fail, out


def pack_automaton(goto, fail, out):
    """States renumbered breadth first, so the root and the depth-1 states are 0..=d1;
    those get full 256-entry rows (fail links already followed): most bytes of a file
    are seen from them, so the kernel's walk is mostly one table lookup per byte."""
    from collections import deque
    order, q = [0], deque([0])
    while q:
        r = q.popleft()
        for _, t in sorted(goto[r].items()):
            order.append(t)
            q.append(t)
    new = {old: k for k, old in enumerate(order)}
    d1 = len(goto[0])

    def delta(s, b):
        while True:
            if b in goto[s]:
                return goto[s][b]
            if s == 0:
                return 0
            s = fail[s]

    dense = bytearray()
    for k in range(d1 + 1):
        old = order[k]
        for b in range(256):
            dense += struct.pack("<I", new[delta(old, b)])
    n = len(goto)
    states, keys, targets, outs = bytearray(), bytearray(), bytearray(), bytearray()
    tcount = ocount = 0
    for k in range(n):
        s = order[k]
        items = sorted(goto[s].items())
        states += struct.pack("<IIIHH", tcount, new[fail[s]], ocount, len(items), len(out[s]))
        for b, t in items:
            keys.append(b)
            targets += struct.pack("<I", new[t])
        tcount += len(items)
        for v in out[s]:
            outs += struct.pack("<I", v)
        ocount += len(out[s])
    keys += b"\0" * (-len(keys) % 4)
    return struct.pack("<IIIII", n, tcount, ocount, len(keys), d1) + b"\0" * 4 + bytes(dense) + bytes(states) + bytes(keys) + bytes(targets) + bytes(outs)


# ------------------------------------------------------------------------------ build

def wanted(source, path):
    """Which files of a rule set to take (signature-base: malware, threat actors and
    hacking tools; not webshells, log/exploit traces, 'suspicious' or vulnerable-software
    rules, which flag ordinary files)."""
    name = os.path.basename(path).lower()
    if source.startswith("signature-base"):
        return name.split("_")[0] in ("apt", "crime", "mal", "hktl", "spy", "threat", "gen") and "webshell" not in name and "thor" not in name
    return True


# ---- which rules may be given to other people ----

# What a rule's own "license" may say. (Most say nothing: then the set's licence counts.)
OPEN = re.compile(r"Detection[ -]Rule[ -]License|BSD|\bMIT\b|CC BY 4\.0|licenses/by/4\.0|open-government-licence|volexity/threat-intel", re.I)
# A licence's own words above the rules; these have to go along.
GRANT = re.compile(r"Redistribution and use in source and binary forms|Permission is hereby granted|Licensed under the Apache License, Version 2\.0")
CLOSED = re.compile(r"by-nc|non-?commercial|licen[sc]e\s*[:=]\s*\"?\s*GPL|GNU (Lesser |Affero )?General Public", re.I)


def notices(src):
    """The licence texts in a file of rules; None: not clear that it may be passed on."""
    out = []
    comments = re.findall(r"/\*.*?\*/", src, re.S) + re.findall(r"(?:^[ \t]*//[^\n]*\n)+", src, re.M)
    for c in comments:
        if CLOSED.search(c):
            return None
        if GRANT.search(c):
            out.append(re.sub(r"^[ \t]*(//|/?\*+/?)?[ \t]?", "", c, flags=re.M).replace("*/", "").strip())
        elif re.search(r"\bcopyright\b(?!.*Florian Roth)", re.sub(r"LegalCopyright.*", "", c), re.I) and not re.search(r"[{}$]", c):
            return None
    return list(dict.fromkeys(out))


def may_pass_on(meta):
    licence = meta.get("license", meta.get("License", ""))
    return bool(OPEN.search(licence)) if licence else not any(k.lower() == "copyright" for k in meta) and "(c)" not in meta.get("author", "")


def compile_sources(sources, log=print, credits=None):
    """`credits`: a list; then only rules that may be passed on are taken, and the licence
    texts that have to go with them are added to it."""
    import yara_x
    rules, strings, variants_out, names = [], [], [], bytearray()
    rule_ids = {}
    skipped = {}
    atoms_exact, atoms_nocase = [], []
    for source, root in sources:
        files = sorted(os.path.join(d, f) for d, _, fs in os.walk(root) for f in fs if f.endswith((".yar", ".yara")))
        for path in files:
            if not wanted(source, path):
                continue
            src = open(path, encoding="utf-8", errors="replace").read()
            texts = notices(src) if credits is not None else []
            if texts is None:
                skipped["file that may not be passed on"] = skipped.get("file that may not be passed on", 0) + 1
                continue
            before = len(rules)
            try:
                yara_x.compile(src)
            except Exception:  # noqa: BLE001 - needs externals, or YARA-X refuses it
                skipped["file YARA-X won't compile alone"] = skipped.get("file YARA-X won't compile alone", 0) + 1
                continue
            local_rules = {}
            for flags, name, meta, stext, ctext in split_rules(src):
                try:
                    if credits is not None and not may_pass_on(meta):
                        raise Skip("rule that may not be passed on")
                    if "global" in flags:
                        raise Skip("global rule")
                    parsed = parse_strings(stext)
                    sids, vs = {}, []
                    for k, (sname, kind, value, mods) in enumerate(parsed):
                        if sname == "$":
                            sname = f"$__anon{k}"
                        sids[sname] = len(strings) + k
                        for seq, nocase, full, wide in variants(kind, value, mods):
                            off, atom = pick_atom(seq, nocase)
                            if fixed_len(seq) == 0:
                                raise Skip("empty pattern")
                            vs.append((sids[sname], seq, nocase, full, wide, off, atom))
                    visible = {n: i for n, i in rule_ids.items() if n in local_rules}
                    code = Cond(lex_condition(ctext), sids, visible).parse()
                except (Skip, IndexError, ValueError) as e:
                    if not isinstance(e, Skip):
                        e = Skip("can't read rule")
                    reason = str(e).split(" near ")[0].split(" got ")[0]
                    reason = re.sub(r"unsupported name \S+", "module or external variable", reason)
                    skipped[reason] = skipped.get(reason, 0) + 1
                    continue
                rid = len(rules)
                author = meta.get("author", "")
                label = f"{name[:80]}|{source}|{author[:120]}".encode()
                for _ in parsed:
                    strings.append(rid)
                for sid, seq, nocase, full, wide, off, atom in vs:
                    vid = len(variants_out)
                    variants_out.append((sid, encode_tokens(seq), off, nocase, full, wide, len(atom)))
                    (atoms_nocase if nocase else atoms_exact).append((atom, vid))
                rules.append((code, len(names), len(label), "private" in flags))
                names += label
                rule_ids[name] = rid
                local_rules[name] = rid
            if texts and len(rules) > before:
                credits += [f"{source}, {os.path.basename(path)}:\n\n{t}" for t in texts]
    return rules, strings, variants_out, bytes(names), atoms_exact, atoms_nocase, skipped


def write(out_path, head, sources, log=print, credits=None):
    rules, strings, vs, names, ax, an, skipped = compile_sources(sources, log, credits)
    code_blob, tok_blob = bytearray(), bytearray()
    rule_tab = bytearray()
    for code, noff, nlen, private in rules:
        rule_tab += struct.pack("<IIIHH", len(code_blob), len(code), noff, nlen, 1 if private else 0)
        code_blob += code
    str_tab = b"".join(struct.pack("<I", r) for r in strings)
    var_tab = bytearray()
    for sid, toks, off, nocase, full, wide, alen in vs:
        var_tab += struct.pack("<IIHHI", sid, len(tok_blob), len(toks), off, (1 if nocase else 0) | (2 if full else 0) | (4 if wide else 0) | (alen << 8))
        tok_blob += toks
    auto_x = pack_automaton(*build_automaton(ax))
    auto_n = pack_automaton(*build_automaton(an))
    parts = [bytes(rule_tab), str_tab, bytes(var_tab), bytes(code_blob), bytes(tok_blob), names, auto_x, auto_n]
    body = struct.pack("<IIII", len(rules), len(strings), len(vs), len(parts))
    for p in parts:
        body += struct.pack("<I", len(p))
    for p in parts:
        body += p + b"\0" * (-len(p) % 8)
    text = ("\n".join(["# LZYR1"] + head + [f"# rules: {len(rules)}", "#END"]) + "\n").encode()
    text += b"\0" * (-len(text) % 8)
    with open(out_path, "wb") as f:
        f.write(text + body)
    left = sum(skipped.values())
    log(f"OK: rules.bin has {len(rules)} malware rules ({len(vs)} patterns, {os.path.getsize(out_path) // 1024} KiB).")
    log(f"  (Not an error: {left} rules need features Zarus OS's engine doesn't have yet and were skipped:")
    for k, v in sorted(skipped.items(), key=lambda x: -x[1]):
        log(f"    {v:5}  {k}")
    log("  )")
    return len(rules)


if __name__ == "__main__":
    out = sys.argv[1]
    srcs = [tuple(a.split("=", 1)) for a in sys.argv[2:]]
    write(out, [f"# source: {', '.join(s for s, _ in srcs)}"], srcs)
