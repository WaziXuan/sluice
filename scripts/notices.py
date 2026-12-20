"""Writes THIRD_PARTY_NOTICES.md: every crate inside the released programs, with its license.

    python scripts/notices.py

Plain Python; needs cargo and the crates' sources, which a build has already fetched.
"""

import json
import re
import subprocess
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGET = "x86_64-pc-windows-msvc"
SHIPPED = ["sluice-daemon", "sluice-window", "sluice-cli"]
NAMES = re.compile(r"^(licen[sc]e|copying|unlicense|notice)", re.I)


def cargo(*args):
    out = subprocess.run(["cargo", *args], cwd=ROOT, check=True, capture_output=True)
    return out.stdout.decode("utf-8")


def main():
    tree = ["tree", "--locked", "--target", TARGET, "-e", "normal", "--prefix", "none"]
    tree += ["-f", "{p}"] + [part for name in SHIPPED for part in ("-p", name)]
    used = set(re.findall(r"^(\S+) v(\S+)", cargo(*tree), re.M))
    meta = json.loads(
        cargo("metadata", "--locked", "--format-version", "1", "--filter-platform", TARGET)
    )
    crates, texts, bare = [], defaultdict(list), []
    for p in sorted(meta["packages"], key=lambda p: (p["name"], p["version"])):
        if p["source"] is None or (p["name"], p["version"]) not in used:
            continue
        label = f"{p['name']} {p['version']}"
        crates.append((label, p["license"] or "see its license file", p["repository"] or ""))
        folder = Path(p["manifest_path"]).parent
        # A C library inside a crate has its license next to its own sources.
        places = [folder, *(d for d in sorted(folder.iterdir()) if d.is_dir() and d.name == "quickjs")]
        files = [f for d in places for f in sorted(d.iterdir()) if f.is_file() and NAMES.match(f.name)]
        for file in files:
            text = file.read_text(encoding="utf-8", errors="replace").strip()
            lines = (line.rstrip() for line in text.splitlines())
            texts["\n".join(lines)].append(label)
        if not files:
            bare.append(label)
    out = [
        "# Third-party notices",
        "",
        "Sluice is built with the Rust crates below. Their licenses follow the list.",
        "Made by `scripts/notices.py`.",
        "",
        "| Crate | License | Source |",
        "|---|---|---|",
    ]
    out += [f"| {label} | {license} | {source} |" for label, license, source in crates]
    if bare:
        out += ["", "Without a license file of their own: " + ", ".join(bare) + "."]
    for text, owners in sorted(texts.items(), key=lambda t: (-len(t[1]), t[1])):
        # A longer fence than any inside the text.
        out += ["", "## " + ", ".join(sorted(set(owners))), "", "~~~~~~text", text, "~~~~~~"]
    data = "\n".join(out) + "\n"
    (ROOT / "THIRD_PARTY_NOTICES.md").write_text(data, encoding="utf-8", newline="\n")
    print(f"{len(crates)} crates, {len(texts)} texts, {len(bare)} without a file")
    for label, license, _ in crates:
        if not re.search(r"MIT|Apache|BSD|ISC|Zlib|Unlicense|BSL|CC0|Unicode|0BSD", license):
            print("look at:", label, license)


main()
