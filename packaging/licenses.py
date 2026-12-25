#!/usr/bin/env python3
"""Licențele bibliotecilor Rust compilate în program, cu textele lor, adunate într-un singur fișier.

Multe cer ca textul să însoțească programul. Se rulează din rădăcina proiectului, după ce
dependențele au fost descărcate: packaging/licenses.py > THIRD-PARTY.txt
"""
import json
import pathlib
import platform
import subprocess
import sys

NAMES = ("licen", "copying", "notice", "copyright", "unlicense")
TARGET = f"{platform.machine()}-unknown-linux-gnu"

MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the Software without restriction, including without limitation the
rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit
persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the
Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE
WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""

meta = json.loads(subprocess.run(
    ["cargo", "metadata", "--format-version", "1", "--locked", "--offline", "--filter-platform", TARGET],
    check=True, stdout=subprocess.PIPE).stdout)
packages = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}

# Doar ce ajunge în program: nu testele și nu uneltele de compilare.
root = meta["resolve"]["root"]
found, left = set(), [root]
while left:
    here = left.pop()
    if here in found:
        continue
    found.add(here)
    left += [d["pkg"] for d in nodes[here]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
found.discard(root)

texts, missing = {}, []
crates = sorted((packages[i] for i in found), key=lambda p: (p["name"], p["version"]))
for crate in crates:
    folder = pathlib.Path(crate["manifest_path"]).parent
    # Unele aduc cu ele surse C cu licența lor, un dosar mai jos.
    files = [f for f in sorted([*folder.glob("*"), *folder.glob("*/*")]) if f.is_file()
             and (f.name.lower().startswith(NAMES) or f.parent.name.lower() == "licenses")
             and f.suffix.lower() in ("", ".md", ".txt", ".mit", ".apache", ".bsd", ".isc", ".zlib")]
    name = f"{crate['name']} {crate['version']}"
    if not files:
        assert "MIT" in (crate["license"] or ""), f"{name}: fără text de licență"
        missing.append((name, ", ".join(crate["authors"]) or "the authors of the library"))
    for file in files:
        text = "\n".join(line.rstrip() for line in file.read_text("utf-8", "replace").strip().splitlines())
        texts.setdefault(text, [])
        if name not in texts[text]:
            texts[text].append(name)

out = ["RimiMail contains the following Rust libraries. Each keeps its own licence.", ""]
for crate in crates:
    licence = crate["license"] or "see the licence text below"
    out.append(f"  {crate['name']} {crate['version']}: {licence}" + (f"  <{crate['repository']}>" if crate["repository"] else ""))
for text, names in texts.items():
    out += ["", "=" * 78, "Used by: " + ", ".join(names), "=" * 78, "", text]
if missing:
    out += ["", "=" * 78, "Published without a licence file, used under the MIT licence:", "=" * 78, ""]
    out += [f"  {name}, copyright {authors}" for name, authors in missing] + ["", MIT]
sys.stdout.reconfigure(encoding="utf-8")
print("\n".join(out))
