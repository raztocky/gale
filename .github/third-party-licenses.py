#!/usr/bin/env python3
"""Print the license texts of everything compiled into the release binary.

Run from the repository root; release.yml puts the output in the package.
Fails if a crate ships no license file and isn't listed in FALLBACK, so a new
dependency can't be released without its notice.
"""

import json
import pathlib
import re
import subprocess
import sys

LICENSE_FILE = re.compile(r"(un)?licen[cs]e|copying|notice|copyright", re.I)
TEXT = {"", ".txt", ".md", ".mit", ".apache", ".html"}

# Crates published without a license file: (crate that ships the same text,
# file, why). Boa is "Unlicense OR MIT"; Brickle takes it under the Unlicense.
BOA = ("memchr", "UNLICENSE", "Used under the Unlicense, one of the two licenses it offers.")
FALLBACK = {
    "alloc-stdlib": ("alloc-no-stdlib", "LICENSE", "Same project and license as alloc-no-stdlib."),
    **{name: BOA for name in (
        "boa_ast", "boa_engine", "boa_gc", "boa_interner", "boa_macros",
        "boa_parser", "boa_string", "small_btree", "tag_ptr",
    )},
}


def run(*cmd):
    return subprocess.run(cmd, stdout=subprocess.PIPE, text=True, check=True).stdout


def main():
    tree = run("cargo", "tree", "--locked", "-e", "normal,build", "--prefix", "none", "--format", "{p}")
    built = {tuple(line.split()[:2]) for line in tree.splitlines() if line}
    packages = {}
    for p in json.loads(run("cargo", "metadata", "--locked", "--format-version", "1"))["packages"]:
        if p["source"] and (p["name"], "v" + p["version"]) in built:
            packages.setdefault(p["name"], []).append(p)

    # Each different text once, with the crates it belongs to.
    texts, missing = {}, []
    for name, versions in sorted(packages.items()):
        for p in versions:
            root = pathlib.Path(p["manifest_path"]).parent
            files = [
                f for f in sorted(root.rglob("*"))
                if f.is_file() and LICENSE_FILE.match(f.name) and f.suffix.lower() in TEXT
            ]
            note = ""
            if not files and name in FALLBACK:
                other, file, note = FALLBACK[name]
                files = [pathlib.Path(packages[other][0]["manifest_path"]).parent / file]
            if not files:
                missing.append(f"{name} {p['version']} ({p['license']})")
            for f in files:
                text = f.read_text(encoding="utf-8", errors="replace").strip()
                texts.setdefault(text, {})[f"{name} {p['version']}"] = note
    if missing:
        sys.exit("no license file found for: " + ", ".join(missing))

    print("Brickle is built with the software below, each under its own license.")
    print("Every crate is used unmodified; its source is at the address shown.\n")
    for name, versions in sorted(packages.items()):
        for p in versions:
            print(f"{name} {p['version']}: {p['license']}, https://crates.io/crates/{name}/{p['version']}")
    for text, crates in texts.items():
        print("\n" + "=" * 78)
        for crate, note in crates.items():
            print(f"{crate}. {note}" if note else crate)
        print("=" * 78 + "\n")
        print(text)


main()
