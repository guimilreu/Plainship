#!/usr/bin/env python3
"""Prints the licenses of everything that is compiled into the binary.

    .github/licenses.py <target>

The ones of the interface come from Vite, which writes web/dist/licenses.md.
"""

import json
import pathlib
import subprocess
import sys


def run(*command):
    return subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True).stdout


metadata = json.loads(
    run("cargo", "metadata", "--locked", "--format-version=1", "--filter-platform", sys.argv[1])
)
packages = {package["id"]: package for package in metadata["packages"]}
nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
used, waiting = set(), [metadata["resolve"]["root"]]
while waiting:
    package = waiting.pop()
    if package in used:
        continue
    used.add(package)
    for dependency in nodes[package]["deps"]:
        # What only tests and build scripts use is not in the binary.
        if any(kind["kind"] is None for kind in dependency["dep_kinds"]):
            waiting.append(dependency["pkg"])
used.remove(metadata["resolve"]["root"])

names_of = {}  # Many packages have the same text.
for package in sorted((packages[id] for id in used), key=lambda package: package["name"]):
    name = f"{package['name']} {package['version']} ({package['license']})"
    folder = pathlib.Path(package["manifest_path"]).parent
    files = sorted(
        file
        for file in folder.iterdir()
        if file.is_file()
        and file.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE", "COPYRIGHT"))
    )
    texts = [file.read_text(errors="replace").strip() for file in files]
    if not texts:
        texts = ["Its package has no text. The authors are " + (", ".join(package["authors"]) or "not named") + "."]
    for text in texts:
        names_of.setdefault(text, []).append(name)

print("Plainship is under the license in LICENSE. It contains the following.\n")
for text, names in names_of.items():
    print("=" * 80, *names, "-" * 80, text, "", sep="\n")

system = [
    pathlib.Path(run("rustc", "--print", "sysroot").strip()) / "share/doc/rust/COPYRIGHT-library.html",
    pathlib.Path("/usr/share/doc/musl-dev/copyright"),
    pathlib.Path("web/dist/licenses.md"),
]
for file in system:
    if not file.exists():
        sys.exit(f"error: {file} is missing")
    print("=" * 80, file.name, "-" * 80, file.read_text(errors="replace").strip(), "", sep="\n")
