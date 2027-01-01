"""Collects the licenses of the libraries inside the program into assets/licenses.txt.

Run it after changing dependencies. With --check it only fails when the file is out of date.
"""

import collections
import json
import pathlib
import re
import subprocess
import sys
import textwrap

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "assets" / "licenses.txt"
WIDTH = 100
TARGETS = ["x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu"]

MIT = """MIT License

Copyright (c) {holder}

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
associated documentation files (the "Software"), to deal in the Software without restriction,
including without limitation the rights to use, copy, modify, merge, publish, distribute,
sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or
substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT
NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT
OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""


def linked_packages():
    """Packages of every released platform. Asked together, cargo adds some that none of them has."""
    packages = {p["id"]: p for target in TARGETS for p in linked_packages_for(target)}
    return sorted(packages.values(), key=lambda p: (p["name"], p["version"]))


def linked_packages_for(target):
    """Packages compiled into the program: no build scripts, no macros, no test tools."""
    command = ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target]
    data = json.loads(subprocess.run(command, cwd=ROOT, capture_output=True, check=True).stdout)
    packages = {p["id"]: p for p in data["packages"]}
    nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
    root = data["resolve"]["root"]
    seen, queue = set(), [root]
    while queue:
        current = queue.pop()
        if current in seen or any("proc-macro" in t["kind"] for t in packages[current]["targets"]):
            continue
        seen.add(current)
        queue += [
            d["pkg"] for d in nodes[current]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])
        ]
    return [packages[i] for i in seen - {root}]


def license_files(package):
    folder = pathlib.Path(package["manifest_path"]).parent
    pattern = re.compile(r"(licen[sc]e|copying|unlicense|notice|copyright)", re.I)
    files = sorted(f for f in folder.iterdir() if f.is_file() and pattern.match(f.name))
    # Where MIT is one of the choices, it is the one taken; the long Apache text is not needed.
    apache = [f for f in files if "apache" in f.name.lower()]
    if any("mit" in f.name.lower() for f in files) and " AND " not in (package["license"] or ""):
        files = [f for f in files if f not in apache]
    return files


def tidy(text):
    lines = []
    for line in text.replace("\t", "    ").replace("\f", "").splitlines():
        line = line.rstrip()
        lines += textwrap.wrap(line, WIDTH, subsequent_indent=" " * (len(line) - len(line.lstrip()))) or [""]
    return "\n".join(lines).strip("\n")


def build():
    packages = linked_packages()
    users = collections.OrderedDict()
    without = []
    siblings = {}
    apache = None
    for package in packages:
        name = f"{package['name']} {package['version']}"
        texts = [tidy(f.read_text("utf-8", "replace")) for f in license_files(package)]
        apache = apache or next((t for t in texts if "Apache License" in t and "APPENDIX" in t), None)
        for text in filter(None, texts):
            users.setdefault(text, []).append(name)
        if any(texts):
            siblings.setdefault((package["repository"], package["license"]), texts)
        else:
            without.append((name, package))
    for name, package in without:
        license = package["license"] or ""
        if "MIT" in license:
            holder = ", ".join(re.sub(r"\s*<.*?>", "", a) for a in package["authors"])
            text = tidy(MIT.format(holder=holder or f"the {package['name']} authors"))
        elif "Apache-2.0" in license and apache:
            text = apache
        elif package["repository"] and (package["repository"], license) in siblings:
            # Another package of the same repository under the same license.
            text = next(filter(None, siblings[package["repository"], license]))
        else:
            sys.exit(f"{name} ({license}) has no license text")
        users.setdefault(text, []).append(name)

    rule = "=" * WIDTH
    out = [f"Библиотек: {len(packages)}. Сначала список, затем тексты лицензий.", ""]
    for package in packages:
        license = package["license"] or "см. текст лицензии"
        out.append(f"{package['name']} {package['version']}, {license}")
        if package["repository"]:
            out.append(f"    {package['repository']}")
    for text, names in users.items():
        out += ["", rule, *textwrap.wrap(", ".join(names), WIDTH), rule, "", text]
    return "\n".join(out) + "\n"


text = build()
if "--check" in sys.argv:
    if not OUTPUT.exists() or OUTPUT.read_text("utf-8") != text:
        sys.exit("assets/licenses.txt is out of date: run python tools/licenses.py")
else:
    OUTPUT.write_text(text, "utf-8", newline="\n")
    print(f"{OUTPUT.name}: {len(text.encode()) // 1024} KB")
