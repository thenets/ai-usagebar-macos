#!/usr/bin/env python3
"""Print the licenses of the crates (and the Rust library) in the engine.

A release embeds the compiled engine, and those licenses ask for their text to
travel with it. Read from the locked dependency tree and Cargo's own copies.
"""

import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
TARGETS = ("aarch64-apple-darwin", "x86_64-apple-darwin")
LEGAL = re.compile(r"^(licen[cs]e|copying|copyright|notice|unlicense)([-._].*)?$", re.I)


def run(*args):
    return subprocess.check_output(args, cwd=ROOT, encoding="utf-8")


def main():
    used = set()
    for target in TARGETS:
        tree = run("cargo", "tree", "--locked", "--target", target, "-e", "normal",
                   "--prefix", "none", "--format", "{p}")
        used.update(tuple(line.split()[:2]) for line in tree.splitlines() if line.strip())

    texts = {}    # license text -> its number
    entries = []
    missing = []
    metadata = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1"))
    for crate in sorted(metadata["packages"], key=lambda c: (c["name"], c["version"])):
        if (crate["name"], "v" + crate["version"]) not in used or crate["source"] is None:
            continue
        folder = Path(crate["manifest_path"]).parent
        files = {f for f in folder.iterdir() if f.is_file() and LEGAL.match(f.name)}
        if crate["license_file"]:
            files.add(folder / crate["license_file"])
        numbers = [texts.setdefault(f.read_text(encoding="utf-8", errors="replace").strip(), len(texts) + 1)
                   for f in sorted(files)]
        if not crate["license"] and not numbers:
            sys.exit(f"{crate['name']} {crate['version']}: no license declared and no license file")
        if not numbers:
            missing.append(crate["name"])
        where = "text " + ", ".join(map(str, sorted(set(numbers)))) if numbers else "no license file in the package"
        entries.append(f"{crate['name']} {crate['version']} ({crate['license'] or 'see text'}): {where}\n"
                       f"  by {', '.join(re.sub(r' *<[^>]*>', '', a) for a in crate['authors']) or 'its contributors'}\n"
                       f"  https://crates.io/crates/{crate['name']}/{crate['version']}")

    print("Third-party code in the ai-usagebar engine\n")
    print("\n".join(entries))
    print("\nThe Rust standard library (MIT OR Apache-2.0): https://github.com/rust-lang/rust")
    library = Path(run("rustc", "--print", "sysroot").strip()) / "share/doc/rust/licenses"
    for name in ("MIT.txt", "Apache-2.0.txt"):
        number = texts.setdefault((library / name).read_text(encoding="utf-8").strip(), len(texts) + 1)
        print(f"  {name}: text {number}")
    for text, number in texts.items():
        print(f"\n---- text {number} ----\n\n{text}")
    print(f"{len(entries)} crates, {len(texts)} license texts; without a file: {', '.join(missing) or 'none'}",
          file=sys.stderr)


main()
