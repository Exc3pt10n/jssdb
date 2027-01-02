#!/usr/bin/env python3
"""Collect the license notices of everything that ends up in the program: lizenzen.py TARGET > FILE

Fails if a crate brings no license text and none is named here, so that nothing is left out silently.
With --liste COMMIT it writes the same libraries for programs that look for known holes, as CycloneDX 1.6."""
import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path

LICENSE = re.compile(r"(licen[sc]e|copying|copyright|notice|unlicense)", re.I)
HERE = Path(__file__).resolve().parent
# Packages without a license file, and one that brings the same text: the first four are from one
# repository, the others are taken under the Apache license 2.0.
SAME = {"cranelift-assembler-x64": "cranelift-codegen", "cranelift-bitset": "cranelift-codegen",
        "wasmtime-internal-core": "cranelift-codegen", "wasmtime-internal-jit-icache-coherence": "cranelift-codegen",
        "profiling": "wgpu", "spirv": "wgpu"}
# Zstandard comes under BSD or GPL 2, whichever one likes. JSSDB takes BSD, so the text of the GPL stays out.
NOT_TAKEN = {"zstd-sys": "COPYING"}
# What is no crate: data of others that are compiled into the program. Name, license, file in packaging/lizenzen.
DATA = [("Liste häufiger Passwörter aus SecLists", "MIT", "SecLists.txt"),
        ("Aufbau der Systemtabellen von PostgreSQL 16", "PostgreSQL", "PostgreSQL.txt")]


def cargo(*args):
    return subprocess.run(["cargo", *args], check=True, capture_output=True, text=True, cwd=HERE.parents[1]).stdout


def files(folder):
    """License files of the package and of C code it brings along."""
    found = [p for p in sorted(folder.rglob("*")) if p.is_file() and LICENSE.search(p.name)
             and p.suffix.lower() in ("", ".txt", ".md", ".mit", ".apache", ".bsd", ".apache-2.0", ".html")]
    skip = ("test", "tests", "fuzz", "examples", "benches")
    return [p for p in found if not set(p.relative_to(folder).parts[:-1]) & set(skip)]


def taken(name, folder):
    """The same without the license that JSSDB does not choose. Fails if that is gone, because the choice may be, too."""
    found = files(folder)
    if other := NOT_TAKEN.get(name):
        rest = [f for f in found if f.name != other]
        if len(rest) == len(found):
            sys.exit(f"{name} has no file {other} any more: look at its licenses again")
        return rest
    return found


def libraries(target):
    """Name and version of every crate in the program, and what cargo knows about all crates."""
    used = set()
    for line in cargo("tree", "--locked", "-p", "jssdb-cli", "-e", "normal", "--target", target, "--prefix", "none", "-f", "{p}").splitlines():
        name, version = line.split()[:2]
        if "(/" not in line and "(proc-macro)" not in line:
            used.add((name, version.removeprefix("v")))
    packages = {(p["name"], p["version"]): p for p in json.loads(cargo("metadata", "--locked", "--format-version", "1"))["packages"]}
    return used, packages


def bill(target, commit):
    used, packages = libraries(target)
    lock = tomllib.loads((HERE.parents[1] / "Cargo.lock").read_text(encoding="utf-8"))["package"]
    sums = {(p["name"], p["version"]): p["checksum"] for p in lock if "checksum" in p}
    parts = []
    for name, version in sorted(used):
        p, purl = packages[name, version], f"pkg:cargo/{name}@{version}"
        part = {"type": "library", "bom-ref": purl, "name": name, "version": version, "purl": purl,
                "hashes": [{"alg": "SHA-256", "content": sums[name, version]}]}
        if p["license"]:
            part["licenses"] = [{"expression": re.sub(r"\s*/\s*", " OR ", p["license"])}]
        parts.append(part)
    rust = subprocess.run(["rustc", "--version"], check=True, capture_output=True, text=True).stdout.split()[1]
    parts.append({"type": "library", "bom-ref": "rust-std", "name": "rust-std", "version": rust,
                  "licenses": [{"expression": "MIT OR Apache-2.0"}]})
    for name, license, _ in DATA:
        parts.append({"type": "data", "bom-ref": name, "name": name, "licenses": [{"expression": license}]})
    if "windows" in target:
        for name, package in (("mingw-w64", "mingw-w64-x86-64-dev"), ("libgcc", "gcc-mingw-w64-base")):
            version = subprocess.run(["dpkg-query", "-W", "-f", "${Version}", package], check=True, capture_output=True, text=True).stdout
            parts.append({"type": "library", "bom-ref": name, "name": name, "version": version})
    own = next(p for p in packages.values() if p["name"] == "jssdb-cli")
    print(json.dumps({
        "$schema": "http://cyclonedx.org/schema/bom-1.6.schema.json", "bomFormat": "CycloneDX", "specVersion": "1.6", "version": 1,
        "metadata": {"component": {
            "type": "application", "bom-ref": "jssdb", "name": "jssdb", "version": own["version"],
            "licenses": [{"expression": own["license"]}],
            "properties": [{"name": "jssdb:commit", "value": commit}, {"name": "jssdb:target", "value": target}]}},
        "components": parts,
        "dependencies": [{"ref": "jssdb", "dependsOn": [p["bom-ref"] for p in parts]}]}, indent=1))


def main():
    target = sys.argv[1]
    if sys.argv[2:3] == ["--liste"]:
        return bill(target, sys.argv[3])
    used, packages = libraries(target)
    # Some crates are there in two versions, and each has its own texts.
    folders = {key: Path(packages[key]["manifest_path"]).parent for key in sorted(used)}
    names = {name: folder for (name, _), folder in folders.items()}
    texts, missing = {}, []   # text -> packages, so that equal texts appear once
    for key in sorted(used):
        p = packages[key]
        label = f"{p['name']} {p['version']} ({p['license'] or 'siehe Text'})"
        found = taken(p["name"], folders[key])
        if not found and (other := names.get(SAME.get(p["name"]))):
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
           f"{'jssdb.exe' if 'windows' in target else 'jssdb'} enthält die folgenden Bibliotheken und Daten. Alle behalten ihre eigene Lizenz.", ""]
    out += [f"- {packages[k]['name']} {packages[k]['version']}: {packages[k]['license'] or 'siehe Text'}" for k in sorted(used)]
    out += [f"- {name}" for name, _ in toolchain]
    out += [f"- {name}: {license}" for name, license, _ in DATA]
    for text, names in texts.items():
        out += ["", "=" * 78, *dict.fromkeys(names), "-" * 78, text]
    for name, _, file in DATA:
        out += ["", "=" * 78, name, "-" * 78, (HERE.parent / "lizenzen" / file).read_text(encoding="utf-8").strip()]
    for name, path in toolchain:
        text = path.read_text(encoding="utf-8")
        if path.suffix == ".html":
            text = re.sub(r"\n\s*\n+", "\n\n", re.sub(r"<[^>]+>", "", re.sub(r"(?s)<style.*?</style>", "", text)))
            for a, b in (("&lt;", "<"), ("&gt;", ">"), ("&quot;", '"'), ("&#39;", "'"), ("&amp;", "&")):
                text = text.replace(a, b)
        out += ["", "=" * 78, name, "-" * 78, text.strip()]
    print("\n".join(out))


main()
