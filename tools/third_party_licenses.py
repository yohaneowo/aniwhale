"""Write THIRD-PARTY-LICENSES.txt: every Rust and npm package the app is built
from, with the licence texts its own package carries (equal texts once).

    python -I tools/third_party_licenses.py

A package without a licence file of its own takes its project's, kept in
tools/licenses (EXTRA); with neither, this stops.

Needs the packages on disk: `cargo fetch` and `pnpm install` (in web) first.
Run again whenever Cargo.lock or web/pnpm-lock.yaml changes.
"""
import collections
import json
import pathlib
import re
import subprocess

ROOT = pathlib.Path(__file__).resolve().parent.parent
LICENSES = ROOT / "tools" / "licenses"
EXTRA = {
    "alloc-stdlib": "alloc-stdlib.txt",
    "assert_cfg": "assert_cfg.txt",
    "governor": "governor.txt",
    "librqbit-": "librqbit.txt",
    "selectors": "mpl-2.0.txt",
    "tauri-plugin": "tauri-plugin.txt",
    "webview2-com": "webview2-com.txt",
}
APACHE = {"librqbit.txt"}  # upstream's file is the notice only: the licence itself goes with it
# build tools whose own code ends up in the window's files (Tailwind's base styles, Vite's loader)
BUILT_IN = ["tailwindcss", "vite"]
FILE = re.compile(r"^(licen[sc]e|copying|copyright|notice|unlicense)", re.I)


def texts(folder: pathlib.Path):
    for p in sorted(folder.iterdir()):
        if p.is_file() and FILE.match(p.name) and p.suffix.lower() not in (".rs", ".js", ".ts", ".html"):
            t = p.read_text("utf-8", errors="replace").replace("\r\n", "\n").strip()
            if t:
                yield "\n".join(line.rstrip() for line in t.split("\n"))


def rust():
    # what the Windows program is built from: no dev-dependencies, no other platform's packages
    meta = json.loads(subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", "x86_64-pc-windows-msvc"], cwd=ROOT, check=True, capture_output=True).stdout)
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    ours = set(meta["workspace_members"])
    todo, seen = list(ours), set(ours)
    while todo:
        for dep in nodes[todo.pop()]["deps"]:
            if dep["pkg"] not in seen and any(k["kind"] != "dev" for k in dep["dep_kinds"]):
                seen.add(dep["pkg"])
                todo.append(dep["pkg"])
    for i in seen - ours:
        p = packages[i]
        folder = pathlib.Path(p["manifest_path"]).parent
        source = p["source"]
        if source is None:
            path = folder.relative_to(ROOT).as_posix() if folder.is_relative_to(ROOT) else folder.name
            if folder.parent == ROOT / "third_party" and p["name"] == "librqbit":
                source = f"crates.io, modified locally in {path}"
            else:
                source = f"local path: {path}"
        elif source == "registry+https://github.com/rust-lang/crates.io-index":
            source = "crates.io"
        yield f"{p['name']} {p['version']} ({source})", p["license"] or "see text", folder


def npm():
    # The app keeps its shadcn components and CSS variants without the CLI.
    yield "shadcn/ui (vendored)", "MIT", ROOT / "web" / "src" / "shadcn"
    out = subprocess.run("pnpm licenses list --prod --json", cwd=ROOT / "web", check=True, capture_output=True, shell=True).stdout
    for licence, packages in json.loads(out).items():
        for p in packages:
            for version, path in zip(p["versions"], p["paths"]):
                yield f"{p['name']} {version} (npm)", licence, pathlib.Path(path)
    for name in BUILT_IN:
        folder = (ROOT / "web" / "node_modules" / name).resolve()
        p = json.loads((folder / "package.json").read_text("utf-8"))
        yield f"{name} {p['version']} (npm)", p["license"], folder


def kept(name):
    """The texts of tools/licenses for a package that carries none."""
    for start, file in EXTRA.items():
        if name.split(" ")[0] == start or (start.endswith(("-", "-com")) and name.startswith(start)):
            yield (LICENSES / file).read_text("utf-8").strip()
            if file in APACHE:
                yield (LICENSES / "apache-2.0.txt").read_text("utf-8").strip()


def main():
    listed, by_text, none = [], collections.defaultdict(list), []
    for name, licence, folder in sorted(set(rust()) | set(npm()), key=lambda x: x[0].lower()):
        listed.append(f"{name}: {licence}")
        found = list(dict.fromkeys(texts(folder))) or list(kept(name))
        for t in found:
            by_text[t].append(name)
        if not found:
            none.append(f"{name}: {licence}")
    if none:
        raise SystemExit("no licence text (add the project's to tools/licenses and EXTRA): " + ", ".join(none))
    line = "=" * 78
    parts = ["AniWhale is built from the packages below. Written by tools/third_party_licenses.py.", line, *listed, line]
    for t, users in sorted(by_text.items(), key=lambda x: x[1][0].lower()):
        parts += ["Used by: " + ", ".join(users), "", t, line]
    (ROOT / "THIRD-PARTY-LICENSES.txt").write_text("\n".join(parts) + "\n", "utf-8", newline="\n")
    print(f"{len(listed)} packages, {len(by_text)} texts")


if __name__ == "__main__":
    main()
