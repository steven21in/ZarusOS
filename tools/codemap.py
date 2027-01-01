#!/usr/bin/env python3
"""Code map: a dependency graph of every kernel module in src/, as one HTML page.

Each module is a circle sized by its lines of code and coloured by subsystem; links are
`crate::`, `super::` and sibling-module paths, weighted by how often they appear. The page
also lists the busiest modules, the biggest files and the dependency loop.

Usage:
  python3 tools/codemap.py                      writes target/codemap/index.html and summary.json
  python3 tools/codemap.py --root DIR --out DIR scan another checkout (e.g. the PR's base)
  python3 tools/codemap.py --compare BASE.json  also writes changes.md: what changed since BASE

New modules go into a subsystem through CLUSTERS below; a module that no entry names takes
its parent's subsystem (`nt::new` joins `nt`), or shows as "Unsorted" until it is added.
Read-only: it never changes the source. Runs in CI on every pull request (.github/workflows/codemap.yml).
"""

import argparse
import html
import json
import os
import re
import subprocess
import sys

# Subsystem: colour, place on the page (x, y as fractions), rank (0 top: shell ... 4 kernel core), modules.
CLUSTERS = [
    ("Desktop shell", "#d9363e", (.5, .08), 0,
     "main ui desktop deskicons icons bootanim lockscreen appmenu floating spring editpill clipui winapp drawapp editapp musicapp storeapp progwin progopen "
     "shell shell::cmds shell::parse shell::regex shell::fs scrolllist uistate fieldui tips memkeep"),
    ("Built-in apps", "#f08c00", (.16, .17), 1,
     "settings setpages lookpage avpage advpage advanced wallpaper theme lightlook fwpage wifipw netapps apppage faceapp installui logapp cleanup "
     "filesapp fileitem camapp galleryapp drawing shotedit activity"),
    ("Windows apps", "#e64980", (.7, .19), 1,
     "user user::pe user::win32 user::gui user::applink user::draw user::edit user::gallery user::filescalls user::settingscalls user::settingsfacts user::storecalls user::getprog user::playnet user::sockets user::registry user::threads user::files "
     "user::modules user::faults user::extra user::helper user::sandbox install"),
    ("Wine NT layer", "#a61e4d", (.9, .36), 1,
     "nt nt::files nt::calls nt::afd nt::pipes nt::vm nt::process nt::prof nt::wow64 nt::registry "
     "nt::extras nt::atoms nt::thread nt::certs nt::kuser nt::iocp nt::profiles nt::win32k"),
    ("Security & privacy", "#2b8a3e", (.6, .36), 2, "firewall privacy accounts vault vaultfile malscan store sysupdate fwcfg avscan ransom signins user::scanner"),
    ("Face ID", "#5f3dc4", (.43, .28), 2, "face facenet user::faceprog floats photos"),
    ("Cameras & sensors", "#9c36b5", (.3, .4), 2, "camera camlink user::camprog ish probe mjpeg gif camsmart camlearn"),
    ("Networking", "#0ca678", (.1, .5), 2, "net usbnet inet wifi"),
    ("Bluetooth", "#3b8fd9", (.24, .6), 2, "bluetooth"),
    ("Storage & files", "#a0522d", (.77, .56), 2,
     "usbstorage fat fat::dirs nvme files sysfiles recycle clipboard disks bootdev ssdinstall prefs zones nettime version calendar"),
    ("Graphics (GPU)", "#1098ad", (.46, .58), 2, "gpu gpu_render gpu_eu gpu_layers gpu_frost gpu_progpic gpu_uses gpu_ctx gpu_drm gpu_vm gpu_vm_math"),
    ("Sound", "#c2255c", (.61, .7), 2, "sound hda levels"),
    ("Power", "#e0a800", (.93, .74), 2, "power battery idle resting ec"),
    ("Input", "#f76707", (.1, .8), 2, "touch i2c_hid hid input gesture field"),
    ("Buses & firmware tables", "#1d4f91", (.3, .76), 3, "xhci i2c pci acpi"),
    ("Kernel core", "#6b7480", (.6, .87), 4,
     "sched smp apic interrupts gdt memory memory::frames memory::heap memory::paging time framebuffer "
     "print serial crash swap syslog term drivers"),
    ("Embedded files", "#9aa3ad", (.9, .94), 3, ""),
    ("Unsorted", "#495057", (.5, .45), 2, ""),
]
CLUSTER_OF = {m: c[0] for c in CLUSTERS for m in c[4].split()}
RANK = {c[0]: c[3] for c in CLUSTERS}
SHELL = "Desktop shell"


def git(root, *args):
    try:
        return subprocess.run(["git", "-C", root, *args], capture_output=True, text=True, check=True).stdout
    except (OSError, subprocess.CalledProcessError):
        return ""


def module_name(rel):
    """src/user/mod.rs -> user, src/user/pe.rs -> user::pe."""
    rel = rel[:-3]
    if rel.endswith("/mod"):
        rel = rel[:-4]
    return rel.replace("/", "::")


def doc_paragraph(src):
    out, started = [], False
    for line in src.splitlines():
        if line.startswith("//!"):
            t = line[3:].strip()
            if not t:
                if started:
                    break
                continue
            started = True
            out.append(t)
        elif started:
            break
    return " ".join(out)[:420]


def cluster_for(name):
    if name in CLUSTER_OF:
        return CLUSTER_OF[name]
    parts = name.split("::")
    while len(parts) > 1:
        parts.pop()
        parent = "::".join(parts)
        if parent in CLUSTER_OF:
            return CLUSTER_OF[parent]
    return "Unsorted"


def scan(root):
    files = {}
    for d, _, fs in os.walk(os.path.join(root, "src")):
        for f in fs:
            if f.endswith(".rs"):
                p = os.path.join(d, f)
                files[module_name(os.path.relpath(p, os.path.join(root, "src")))] = p
    names = set(files)
    top = {n.split("::")[0] for n in names}

    def resolve(path):
        parts = path.split("::")
        for k in (3, 2, 1):
            c = "::".join(parts[:k])
            if c in names:
                return c
        return None

    churn = {}
    for line in git(root, "log", "--name-only", "--format=format:").splitlines():
        if line.startswith("src/") and line.endswith(".rs"):
            churn[line] = churn.get(line, 0) + 1

    nodes, edges, fnames, blobs = [], {}, {}, {}
    for name, path in sorted(files.items()):
        src = open(path, encoding="utf-8", errors="replace").read()
        code = re.sub(r"//.*", "", src)
        rel = os.path.relpath(path, root).replace(os.sep, "/")
        nodes.append(dict(
            id=name, file=rel, cluster=cluster_for(name), kind="module",
            loc=sum(1 for l in src.splitlines() if l.strip() and not l.strip().startswith("//")),
            fns=len(re.findall(r"\bfn\s+\w+", code)),
            unsafe=len(re.findall(r"\bunsafe\b", code)),
            statics=len(re.findall(r"\bstatic\s+(?:mut\s+)?[A-Z_]+", code)),
            asm=len(re.findall(r"\basm!", code)),
            churn=churn.get(rel, 0), doc=doc_paragraph(src)))
        refs = {}

        def add(target, fn=None):
            if not target or target == name or name.startswith(target + "::") or target.startswith(name + "::"):
                return
            refs[target] = refs.get(target, 0) + 1
            if fn and fn[0].islower():
                d = fnames.setdefault((name, target), {})
                d[fn] = d.get(fn, 0) + 1

        for m in re.finditer(r"crate::((?:\w+::)*\w+)", code):
            t = resolve(m.group(1))
            add(t, m.group(1).split("::")[-1])
        parent = name.rsplit("::", 1)[0] if "::" in name else ""
        for m in re.finditer(r"super::(\w+)", code):
            add(resolve((parent + "::" if parent else "") + m.group(1)))
        for m in re.finditer(r"(?<![\w:])([a-z_][a-z0-9_]*)::(\w+)", code):
            a = m.group(1)
            if a in top and a != name.split("::")[0]:
                add(resolve(a + "::" + m.group(2)) or a, m.group(2))
        for m in re.finditer(r"use\s+crate::\{([^}]*)\}", code, re.S):
            for it in re.split(r"[,\s]+", m.group(1)):
                if it.strip():
                    add(resolve(it.strip()))
        for t, c in refs.items():
            edges[(name, t)] = edges.get((name, t), 0) + c
        for m in re.finditer(r'include_bytes!\(\s*"([^"]+)"', code):
            folder = os.path.dirname(os.path.normpath(os.path.join(os.path.dirname(rel), m.group(1))))
            blobs.setdefault(folder.replace(os.sep, "/"), set()).add(name)

    out_edges = [dict(source=a, target=b, weight=w, kind="uses",
                      fns=sorted(fnames.get((a, b), {}), key=lambda f: -fnames[(a, b)][f])[:4])
                 for (a, b), w in sorted(edges.items())]
    for folder, users in sorted(blobs.items()):
        if folder.startswith("src") or folder.startswith("apps"):
            continue
        bid = folder.split("/")[-1] or folder
        nodes.append(dict(id=bid, file=folder, cluster="Embedded files", kind="blob", loc=0,
                          doc="Files baked into the kernel image with include_bytes."))
        for u in sorted(users):
            out_edges.append(dict(source=u, target=bid, weight=1, kind="embeds", fns=[]))
    return nodes, out_edges


def largest_loop(nodes, edges):
    adj = {}
    for e in edges:
        if e["kind"] == "uses":
            adj.setdefault(e["source"], []).append(e["target"])
    sys.setrecursionlimit(20000)
    idx, low, stack, on, comps, counter = {}, {}, [], set(), [], [0]

    def visit(v):
        idx[v] = low[v] = counter[0]
        counter[0] += 1
        stack.append(v)
        on.add(v)
        for w in adj.get(v, []):
            if w not in idx:
                visit(w)
                low[v] = min(low[v], low[w])
            elif w in on:
                low[v] = min(low[v], idx[w])
        if low[v] == idx[v]:
            comp = []
            while True:
                w = stack.pop()
                on.discard(w)
                comp.append(w)
                if w == v:
                    break
            comps.append(comp)

    for n in nodes:
        if n["id"] not in idx:
            visit(n["id"])
    return max(comps, key=len) if comps else []


def fmt(n):
    return f"{n:,}"


def summarise(root, nodes, edges):
    mods = [n for n in nodes if n["kind"] == "module"]
    uses = [e for e in edges if e["kind"] == "uses"]
    byid = {n["id"]: n for n in nodes}
    total = sum(n["loc"] for n in mods)
    ind, outd = {}, {}
    for e in uses:
        outd[e["source"]] = outd.get(e["source"], 0) + 1
        ind[e["target"]] = ind.get(e["target"], 0) + 1
    loop = largest_loop(nodes, edges)
    pairs = {(e["source"], e["target"]) for e in uses}
    mutual = len({tuple(sorted(p)) for p in pairs if (p[1], p[0]) in pairs})
    up = []
    for e in sorted(uses, key=lambda e: -e["weight"]):
        a, b = byid[e["source"]], byid[e["target"]]
        if b["cluster"] == SHELL and RANK.get(a["cluster"], 2) >= 2:
            up.append(dict(source=a["id"], target=b["id"], weight=e["weight"], fns=e["fns"]))
    clusters = {}
    for n in mods:
        c = clusters.setdefault(n["cluster"], [0, 0])
        c[0] += 1
        c[1] += n["loc"]
    commit = git(root, "rev-parse", "--short", "HEAD").strip() or "unknown"
    return dict(
        commit=commit, date=git(root, "log", "-1", "--format=%ad", "--date=short").strip(),
        commits=len(git(root, "rev-list", "HEAD").split()),
        modules=len(mods), lines=total, links=len(uses), loop=len(loop), loop_members=sorted(loop),
        mutual=mutual, indeg=ind, outdeg=outd,
        sizes={n["id"]: n["loc"] for n in mods}, clusters=clusters, up=up,
        unsorted=sorted(n["id"] for n in mods if n["cluster"] == "Unsorted"),
        edges=sorted(f"{e['source']}->{e['target']}" for e in uses))


def render(template, nodes, edges, s):
    mods = [n for n in nodes if n["kind"] == "module"]
    e = html.escape
    hubs = sorted(s["indeg"].items(), key=lambda x: -x[1])[:3]
    wide = max(mods, key=lambda n: s["outdeg"].get(n["id"], 0))
    big = sorted(mods, key=lambda n: -n["loc"])[:5]
    share = round(sum(n["loc"] for n in big) / max(1, s["lines"]) * 100)
    risky = [n for n in sorted(mods, key=lambda n: -n["unsafe"]) if n["unsafe"]][:5]
    cl = sorted(s["clusters"].items(), key=lambda x: -x[1][1])[:3]
    hot = [
        f"<b>Three hubs carry the kernel.</b> {e(hubs[0][0])} is used by {hubs[0][1]} modules, "
        f"{e(hubs[1][0])} by {hubs[1][1]} and {e(hubs[2][0])} by {hubs[2][1]}. A change to these touches almost everything.",
        f"<b>{e(wide['id'])} reaches furthest.</b> It uses {s['outdeg'].get(wide['id'], 0)} other modules, "
        f"holds {wide['statics']} statics and was changed in {wide['churn']} of {s['commits']} commits.",
        "<b>Big single files.</b> " + ", ".join(f"{e(n['id'])} ({fmt(n['loc'])})" for n in big)
        + f" together hold {share}% of the kernel.",
        "<b>Largest subsystems.</b> " + ", ".join(
            f"{e(c)}: {v[0]} modules, {fmt(v[1])} lines" for c, v in cl) + ".",
        "<b>Low-level risk.</b> unsafe appears most in "
        + ", ".join(f"{e(n['id'])} ({n['unsafe']})" for n in risky) + ".",
    ]
    if s["unsorted"]:
        hot.append(f"<b>Not sorted yet.</b> {', '.join(e(x) for x in s['unsorted'])}: add them to CLUSTERS in tools/codemap.py.")
    up_rows = [[u["source"], f"{u['target']}: {', '.join(u['fns']) or 'types'} ({u['weight']})"] for u in s["up"][:14]]
    meta = dict(
        colors={c[0]: c[1] for c in CLUSTERS}, anchors={c[0]: list(c[2]) for c in CLUSTERS},
        hubs=[h[0] for h in hubs], start=wide["id"], up=up_rows,
        figs=[[s["modules"], "modules in src/"], [fmt(s["lines"]), "lines of kernel code"],
              [s["links"], "module-to-module links"], [f"{s['loop']} of {s['modules']}", "modules in one loop"],
              [hubs[0][0], f"most used: by {hubs[0][1]}"]])
    used = [c[0] for c in CLUSTERS if any(n["cluster"] == c[0] for n in nodes)]
    data = json.dumps(dict(nodes=nodes, edges=edges, clusters=used, meta=meta), separators=(",", ":"))
    data = data.replace("</", "<\\/")
    loop_text = (
        f"<p>Following the links, {s['loop']} modules can all reach each other, with {s['mutual']} pairs calling "
        "each other directly. Most of the loop comes from lower-level code calling the desktop shell, listed in "
        "this table. Hooks the shell registers at boot, as src/input.rs does for keys, would cut these links.</p>")
    method = (
        f"Read-only scan of commit {e(s['commit'])} ({e(s['date'])}) by tools/codemap.py: every <code>crate::</code>, "
        "<code>super::</code> and sibling-module path in src/ counts as a reference from one module to another, "
        "weighted by how often it appears. Subsystems come from the CLUSTERS list in that script. Commit counts cover "
        f"the {s['commits']} commits in this checkout. Macros such as println! are not traced.")
    page = template
    for k, v in {
        "{{TITLE}}": f"Zarus OS: {s['modules']} modules, {s['loop']} of them tied into one loop around {e(wide['id'])}",
        "{{LEDE}}": f"A map of every module in the kernel at commit {e(s['commit'])} ({e(s['date'])}). Circles are modules "
                    "sized by lines of code and grouped by subsystem, from the desktop shell at the top to the kernel core "
                    "at the bottom; links are code references. Tap a circle to see what it uses and what uses it.",
        "{{HOTSPOTS}}": "".join(f"<li>{h}</li>" for h in hot),
        "{{LOOP_TITLE}}": f"{s['loop']} of {s['modules']} modules are in one dependency loop",
        "{{LOOP_TEXT}}": loop_text, "{{METHOD}}": method, "{{DATA}}": data,
    }.items():
        page = page.replace(k, v)
    return page


def changes(base, head):
    """Markdown: what this change does to the map."""
    rows = [("Modules", "modules"), ("Lines of kernel code", "lines"), ("Links between modules", "links"),
            ("Modules in the dependency loop", "loop")]
    out = [f"## Code map: {head['commit']} vs {base['commit']}", "",
           "| | Before | After | Change |", "|---|---:|---:|---:|"]
    for label, k in rows:
        d = head[k] - base[k]
        out.append(f"| {label} | {fmt(base[k])} | {fmt(head[k])} | {'+' if d > 0 else ''}{fmt(d) if d else '0'} |")
    added = sorted(set(head["sizes"]) - set(base["sizes"]))
    removed = sorted(set(base["sizes"]) - set(head["sizes"]))
    grew = sorted(((m, head["sizes"][m] - base["sizes"].get(m, 0)) for m in head["sizes"] if m in base["sizes"]),
                  key=lambda x: -abs(x[1]))
    grew = [g for g in grew if g[1]][:6]
    out.append("")
    if added:
        out.append("**New modules:** " + ", ".join(f"`{m}` ({head['sizes'][m]} lines)" for m in added))
    if removed:
        out.append("**Removed modules:** " + ", ".join(f"`{m}`" for m in removed))
    if grew:
        out.append("**Biggest changes in size:** " + ", ".join(f"`{m}` {'+' if d > 0 else ''}{d}" for m, d in grew))
    new_up = [u for u in head["up"] if f"{u['source']}->{u['target']}" not in set(base["edges"])]
    if new_up:
        out.append("**New calls from lower layers into the desktop shell** (these grow the loop): "
                   + ", ".join(f"`{u['source']}` → `{u['target']}` ({', '.join(u['fns']) or 'types'})" for u in new_up))
    joined = sorted(set(head["loop_members"]) - set(base["loop_members"]))
    if joined:
        out.append("**Joined the dependency loop:** " + ", ".join(f"`{m}`" for m in joined))
    if head["unsorted"]:
        out.append("**Not in a subsystem yet** (add to CLUSTERS in tools/codemap.py): "
                   + ", ".join(f"`{m}`" for m in head["unsorted"]))
    if not (added or removed or grew or new_up or joined):
        out.append("No module changes.")
    out += ["", "The full interactive map is in this run's **code-map** artifact (index.html)."]
    return "\n".join(out) + "\n"


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--root", default=os.path.dirname(here), help="checkout to scan (default: this repo)")
    ap.add_argument("--out", default=None, help="output folder (default: ROOT/target/codemap)")
    ap.add_argument("--compare", help="summary.json of the base, to write changes.md")
    a = ap.parse_args()
    out = a.out or os.path.join(a.root, "target", "codemap")
    os.makedirs(out, exist_ok=True)
    nodes, edges = scan(a.root)
    s = summarise(a.root, nodes, edges)
    with open(os.path.join(here, "codemap.html"), encoding="utf-8") as f:
        template = f.read()
    with open(os.path.join(out, "index.html"), "w", encoding="utf-8") as f:
        f.write(render(template, nodes, edges, s))
    with open(os.path.join(out, "summary.json"), "w", encoding="utf-8") as f:
        json.dump(s, f, indent=1)
    print(f"code map: {s['modules']} modules, {fmt(s['lines'])} lines, {s['links']} links, "
          f"loop {s['loop']}, unsorted {len(s['unsorted'])} -> {out}/index.html")
    if a.compare:
        with open(a.compare, encoding="utf-8") as f:
            base = json.load(f)
        with open(os.path.join(out, "changes.md"), "w", encoding="utf-8") as f:
            f.write(changes(base, s))


if __name__ == "__main__":
    main()
