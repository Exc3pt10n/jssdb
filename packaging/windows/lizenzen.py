#!/usr/bin/env python3
"""Collect the license notices of everything that ends up in the program: lizenzen.py TARGET > FILE

Fails if a crate brings no license text and none is named here, so that nothing is left out silently."""
import json
import re
import subprocess
import sys
from pathlib import Path

LICENSE = re.compile(r"(licen[sc]e|copying|copyright|notice|unlicense)", re.I)
HERE = Path(__file__).resolve().parent
# Packages without a license file, and one that brings the same text: the first four are from one
# repository, the others are taken under the Apache license 2.0.
SAME = {"cranelift-assembler-x64": "cranelift-codegen", "cranelift-bitset": "cranelift-codegen",
        "wasmtime-internal-core": "cranelift-codegen", "wasmtime-internal-jit-icache-coherence": "cranelift-codegen",
        "profiling": "wgpu", "spirv": "wgpu"}


def cargo(*args):
    return subprocess.run(["cargo", *args], check=True, capture_output=True, text=True, cwd=HERE.parents[1]).stdout


def files(folder):
    """License files of the package and of C code it brings along."""
    found = [p for p in sorted(folder.rglob("*")) if p.is_file() and LICENSE.search(p.name)
             and p.suffix.lower() in ("", ".txt", ".md", ".mit", ".apache", ".bsd", ".apache-2.0", ".html")]
    skip = ("test", "tests", "fuzz", "examples", "benches")
    return [p for p in found if not set(p.relative_to(folder).parts[:-1]) & set(skip)]


def main():
    target = sys.argv[1]
    used = set()
    for line in cargo("tree", "--locked", "-p", "jssdb-cli", "-e", "normal", "--target", target, "--prefix", "none", "-f", "{p}").splitlines():
        name, version = line.split()[:2]
        if "(/" not in line and "(proc-macro)" not in line:
            used.add((name, version.removeprefix("v")))
    packages = {(p["name"], p["version"]): p for p in json.loads(cargo("metadata", "--locked", "--format-version", "1"))["packages"]}

    folders = {name: Path(packages[name, version]["manifest_path"]).parent for name, version in used}
    texts, missing = {}, []   # text -> packages, so that equal texts appear once
    for key in sorted(used):
        p = packages[key]
        label = f"{p['name']} {p['version']} ({p['license'] or 'siehe Text'})"
        found = files(folders[p["name"]])
        if not found and (other := folders.get(SAME.get(p["name"]))):
            found = [f for f in files(other) if "MIT" not in f.name]
        if not found:
            missing.append(f"{label}  {p['repository']}")
        for f in found:
            text = "\n".join(line.rstrip() for line in f.read_text(encoding="utf-8", errors="replace").strip().splitlines())
            texts.setdefault(text, []).append(label)
    if missing:
        sys.exit("no license text for:\n  " + "\n  ".join(missing))

    sysroot = Path(subprocess.run(["rustc", "--print", "sysroot"], check=True, capture_output=True, text=True).stdout.strip())
    toolchain = [("Rust-Standardbibliothek", sysroot / "share/doc/rust/COPYRIGHT-library.html")]
    if "windows" in target:
        toolchain += [
                 ("Laufzeit von mingw-w64 und winpthreads", Path("/usr/share/doc/mingw-w64-x86-64-dev/copyright")),
                 ("Laufzeit von GCC (libgcc), mit der GCC Runtime Library Exception", Path("/usr/share/doc/gcc-mingw-w64-base/copyright"))]
    out = ["Software anderer in JSSDB", "",
           f"{'jssdb.exe' if 'windows' in target else 'jssdb'} enthält die folgenden Bibliotheken. Jede behält ihre eigene Lizenz.", ""]
    out += [f"- {packages[k]['name']} {packages[k]['version']}: {packages[k]['license'] or 'siehe Text'}" for k in sorted(used)]
    out += [f"- {name}" for name, _ in toolchain]
    for text, names in texts.items():
        out += ["", "=" * 78, *dict.fromkeys(names), "-" * 78, text]
    for name, path in toolchain:
        text = path.read_text(encoding="utf-8")
        if path.suffix == ".html":
            text = re.sub(r"\n\s*\n+", "\n\n", re.sub(r"<[^>]+>", "", re.sub(r"(?s)<style.*?</style>", "", text)))
            for a, b in (("&lt;", "<"), ("&gt;", ">"), ("&quot;", '"'), ("&#39;", "'"), ("&amp;", "&")):
                text = text.replace(a, b)
        out += ["", "=" * 78, name, "-" * 78, text.strip()]
    print("\n".join(out))


main()
