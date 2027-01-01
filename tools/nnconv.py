"""Convert a small ONNX vision model into Zarus OS's own network file (LZNN), read
by apps/faceid/src/nn.rs. Pure Python (no onnx or numpy needed), so `zarus.py models` works on
any PC with Python 3.

Only what Face ID's two models use is supported: Conv (incl. depthwise/grouped),
BatchNormalization (folded into the Conv before it, or into the Gemm after it), Relu,
PRelu, MaxPool 2x2, Resize (nearest, x2), Add, Flatten, Dropout, Gemm, and a
Sub/Mul of the input by scalars (kept as the input's mean and scale). Transpose,
Reshape and Sigmoid at the very end (YuNet's output heads) are dropped: the output is
the tensor before them, with a flag that says whether a sigmoid belongs on it.

LZNN layout (little endian):
  b"LZNN0001", u32 ops, u32 tensors, u32 outputs, f32 mean, f32 scale, u32 in_channels
  outputs x (u32 tensor, u32 flags: 1 = apply sigmoid)
  ops x (u32 kind, u32 a, u32 b, u32 out, u32 cin, cout, k, stride, pad, group, act,
         then the weights as f16: CONV  cout*(cin/group)*k*k, bias cout, [prelu cout]
                                  FC    cout*cin, bias cout)
  kinds: 1 CONV, 2 MAXPOOL2, 3 UP2 (nearest), 4 ADD, 5 FC;  act: 0 none, 1 relu, 2 prelu
"""

import math
import struct
import sys

CONV, MAXPOOL2, UP2, ADD, FC = 1, 2, 3, 4, 5


# ---- a minimal protobuf reader (just what ONNX needs) -------------------------------

def _varint(b, i):
    v = s = 0
    while True:
        c = b[i]
        i += 1
        v |= (c & 0x7F) << s
        s += 7
        if c < 0x80:
            return v, i


def _fields(b):
    """Yield (field number, wire type, value) of a protobuf message."""
    i, n = 0, len(b)
    while i < n:
        key, i = _varint(b, i)
        f, w = key >> 3, key & 7
        if w == 0:
            v, i = _varint(b, i)
        elif w == 1:
            v, i = b[i:i + 8], i + 8
        elif w == 2:
            ln, i = _varint(b, i)
            v, i = b[i:i + ln], i + ln
        elif w == 5:
            v, i = b[i:i + 4], i + 4
        else:
            raise ValueError(f"protobuf wire type {w} not supported")
        yield f, w, v


def _signed(v):
    return v - (1 << 64) if v >= 1 << 63 else v


def _ints(w, v):
    if w == 0:
        return [_signed(v)]
    out, i = [], 0
    while i < len(v):
        x, i = _varint(v, i)
        out.append(_signed(x))
    return out


def _tensor(b):
    dims, name, dtype, floats, raw = [], "", 1, [], None
    for f, w, v in _fields(b):
        if f == 1:
            dims += _ints(w, v)
        elif f == 2:
            dtype = v
        elif f == 4:
            floats += list(struct.unpack(f"<{len(v) // 4}f", v)) if w == 2 else list(struct.unpack("<f", v))
        elif f == 8:
            name = v.decode()
        elif f == 9:
            raw = v
        elif f == 14:
            raise ValueError("models with external data are not supported")
    if raw is not None:
        if dtype == 1:
            floats = list(struct.unpack(f"<{len(raw) // 4}f", raw))
        elif dtype == 7:
            floats = list(struct.unpack(f"<{len(raw) // 8}q", raw))
        else:
            floats = []
    return name, dims, floats


def _attr(b):
    name, val = "", None
    ints = []
    for f, w, v in _fields(b):
        if f == 1:
            name = v.decode()
        elif f == 2:
            val = struct.unpack("<f", v)[0]
        elif f == 3:
            val = _signed(v)
        elif f == 4:
            val = v.decode(errors="replace")
        elif f == 8:
            ints += _ints(w, v)
    return name, (ints if ints else val)


def _node(b):
    ins, outs, op, attrs = [], [], "", {}
    for f, w, v in _fields(b):
        if f == 1:
            ins.append(v.decode())
        elif f == 2:
            outs.append(v.decode())
        elif f == 4:
            op = v.decode()
        elif f == 5:
            k, a = _attr(v)
            attrs[k] = a
    return {"op": op, "in": ins, "out": outs, "a": attrs}


def _value_name(b):
    for f, w, v in _fields(b):
        if f == 1:
            return v.decode()
    return ""


def load_onnx(data):
    graph = next(v for f, w, v in _fields(data) if f == 7)
    nodes, init, inputs, outputs = [], {}, [], []
    for f, w, v in _fields(graph):
        if f == 1:
            nodes.append(_node(v))
        elif f == 5:
            n, dims, vals = _tensor(v)
            init[n] = (dims, vals)
        elif f == 11:
            inputs.append(_value_name(v))
        elif f == 12:
            outputs.append(_value_name(v))
    inputs = [i for i in inputs if i not in init]
    return nodes, init, inputs, outputs


# ---- conversion ----------------------------------------------------------------------

def convert(data):
    nodes, init, inputs, outputs = load_onnx(data)
    users = {}
    for n in nodes:
        for i in n["in"]:
            users.setdefault(i, []).append(n)
    producer = {o: n for n in nodes for o in n["out"]}
    ids = {inputs[0]: 0}
    alias = {}  # onnx tensor name -> the name whose id holds it (dropped no-op nodes)
    mean, scale = 0.0, 1.0
    ops = []
    pending_affine = {}  # tensor -> (scale[c], shift[c]) of a BatchNorm not yet folded
    in_channels = 3

    def tid(name):
        name = alias.get(name, name)
        if name not in ids:
            ids[name] = len(ids)
        return ids[name]

    def only_user(name, op):
        u = users.get(name, [])
        return u[0] if len(u) == 1 and u[0]["op"] == op else None

    def bn_params(n):
        g, b, m, v = (init[x][1] for x in n["in"][1:5])
        eps = n["a"].get("epsilon", 1e-5)
        s = [gi / math.sqrt(vi + eps) for gi, vi in zip(g, v)]
        t = [bi - mi * si for bi, mi, si in zip(b, m, s)]
        return s, t

    done = set()
    for n in nodes:
        if id(n) in done:
            continue
        op, a = n["op"], n["a"]
        if op in ("Sub", "Mul") and alias.get(n["in"][0], n["in"][0]) == inputs[0] and n["in"][1] in init:
            c = init[n["in"][1]][1][0]
            if op == "Sub":
                assert scale == 1.0, "Sub after Mul on the input"
                mean += c
            else:
                scale *= c
            alias[n["out"][0]] = alias.get(n["in"][0], n["in"][0])
            continue
        if op == "Conv":
            dims, w = init[n["in"][1]]
            cout, cin_g, k, k2 = dims
            assert k == k2, "square kernels only"
            group = a.get("group", 1)
            cin = cin_g * group
            if alias.get(n["in"][0], n["in"][0]) == inputs[0]:
                in_channels = cin
            bias = init[n["in"][2]][1] if len(n["in"]) > 2 else [0.0] * cout
            stride = a.get("strides", [1, 1])[0]
            pad = a.get("pads", [0, 0, 0, 0])[0]
            assert a.get("dilations", [1, 1]) == [1, 1]
            out = n["out"][0]
            bn = only_user(out, "BatchNormalization")
            if bn:
                s, t = bn_params(bn)
                per = len(w) // cout
                w = [w[o * per + j] * s[o] for o in range(cout) for j in range(per)]
                bias = [bias[o] * s[o] + t[o] for o in range(cout)]
                done.add(id(bn))
                out = bn["out"][0]
            act, slopes = 0, []
            r = only_user(out, "Relu")
            p = only_user(out, "PRelu")
            if r:
                act, out = 1, r["out"][0]
                done.add(id(r))
            elif p:
                act, slopes, out = 2, init[p["in"][1]][1], p["out"][0]
                assert len(slopes) == cout
                done.add(id(p))
            ops.append((CONV, tid(n["in"][0]), 0, tid(out), (cin, cout, k, stride, pad, group, act), w + bias + slopes))
            continue
        if op == "BatchNormalization":
            # A BatchNorm not after a Conv: fold it into the Gemm it leads to.
            pending_affine[n["out"][0]] = bn_params(n)
            alias[n["out"][0]] = alias.get(n["in"][0], n["in"][0])
            continue
        if op in ("Dropout", "Flatten", "Identity"):
            src = n["in"][0]
            alias[n["out"][0]] = alias.get(src, src)
            if src in pending_affine:
                pending_affine[n["out"][0]] = pending_affine.pop(src)
            continue
        if op == "Relu":
            raise ValueError("a Relu not after a Conv")
        if op == "MaxPool":
            assert a.get("kernel_shape") == [2, 2] and a.get("strides") == [2, 2]
            ops.append((MAXPOOL2, tid(n["in"][0]), 0, tid(n["out"][0]), (0,) * 7, []))
            continue
        if op == "Resize":
            assert a.get("mode") == "nearest"
            ops.append((UP2, tid(n["in"][0]), 0, tid(n["out"][0]), (0,) * 7, []))
            continue
        if op == "Add":
            ops.append((ADD, tid(n["in"][0]), tid(n["in"][1]), tid(n["out"][0]), (0,) * 7, []))
            continue
        if op == "Gemm":
            assert a.get("transB", 0) == 1 and a.get("transA", 0) == 0
            (nout, nin), w = init[n["in"][1]]
            bias = list(init[n["in"][2]][1]) if len(n["in"]) > 2 else [0.0] * nout
            src = n["in"][0]
            if src in pending_affine:
                s, t = pending_affine.pop(src)
                per = nin // len(s)
                w = list(w)
                for o in range(nout):
                    row = o * nin
                    acc = 0.0
                    for c in range(len(s)):
                        sc, sh = s[c], t[c]
                        base = row + c * per
                        for j in range(base, base + per):
                            acc += w[j] * sh
                            w[j] *= sc
                    bias[o] += acc
            out = n["out"][0]
            bn = only_user(out, "BatchNormalization")
            if bn:
                s, t = bn_params(bn)
                w = [w[o * nin + j] * s[o] for o in range(nout) for j in range(nin)]
                bias = [bias[o] * s[o] + t[o] for o in range(nout)]
                done.add(id(bn))
                out = bn["out"][0]
            ops.append((FC, tid(src), 0, tid(out), (nin, nout, 0, 0, 0, 0, 0), list(w) + bias))
            continue
        if op in ("Transpose", "Reshape", "Sigmoid"):
            continue  # output heads: handled below
        raise ValueError(f"ONNX operator {op} is not supported")

    outs = []
    for o in outputs:
        name, sig = o, 0
        while name not in ids or name in (inputs[0],):
            if name in alias:
                name = alias[name]
                continue
            p = producer[name]
            if p["op"] == "Sigmoid":
                sig = 1
            elif p["op"] not in ("Transpose", "Reshape"):
                break
            name = p["in"][0]
        outs.append((tid(name), sig))

    blob = bytearray(b"LZNN0001")
    blob += struct.pack("<IIIffI", len(ops), len(ids), len(outs), mean, scale, in_channels)
    for t, f in outs:
        blob += struct.pack("<II", t, f)
    for kind, x, y, z, p, w in ops:
        blob += struct.pack("<11I", kind, x, y, z, *p)
        blob += struct.pack(f"<{len(w)}e", *w)
    return bytes(blob)


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("usage: nnconv.py MODEL.onnx OUT.BIN")
    with open(sys.argv[1], "rb") as f:
        out = convert(f.read())
    with open(sys.argv[2], "wb") as f:
        f.write(out)
    print(f"{sys.argv[2]}: {len(out)} bytes")
