#!/usr/bin/env python3
"""Writes the lists of changed files in UPSTREAM.md, which the Apache licence asks for.

    python3 tests/upstream_list.py            writes them
    python3 tests/upstream_list.py --check    fails if they aren't up to date

Needs the commit that brought the two libraries in as they were."""
import pathlib, re, subprocess, sys

IMPORT = "f9f778b"
repo = pathlib.Path(__file__).resolve().parent.parent
page = repo / "UPSTREAM.md"


def lists(library):
    git = ["git", "-C", str(repo), "diff", "--no-renames", "--name-status", IMPORT, "--", f"core/{library}"]
    kinds = {"M": [], "A": [], "D": []}
    for line in subprocess.run(git, check=True, capture_output=True, text=True).stdout.splitlines():
        kind, name = line.split("\t")
        name = name.removeprefix(f"core/{library}/")
        # Whole folders that weren't there stand as one.
        name = re.sub(r"((?:^|/)(?:testdata|olm-v3-decryption)/).*", r"\1", name) if kind == "A" else name
        if f"- `{name}`" not in kinds[kind]:
            kinds[kind].append(f"- `{name}`")
    words = {"M": "Changed", "A": "Added", "D": "Removed"}
    return "\n\n".join(f"{words[kind]}:\n\n" + "\n".join(sorted(names)) for kind, names in kinds.items() if names)


text = page.read_text()
new = text
for library in ["vodozemac", "matrix-rust-sdk"]:
    head = f"## `core/{library}`\n\n"
    start = new.index(head) + len(head)
    end = re.compile(r"\n+(?=#)|\n*\Z").search(new, start).start()
    new = new[:start] + lists(library) + new[end:]
if "--check" in sys.argv:
    sys.exit(new != text and "UPSTREAM.md isn't up to date: run tests/upstream_list.py")
page.write_text(new)
