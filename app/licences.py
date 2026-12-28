#!/usr/bin/env python3
"""Collect the licences of everything the app ships into ui/public/licences.txt.

Reads what Cargo and npm have downloaded, so run it after the first build.
Fails when a part has no licence, or one that doesn't fit an Apache-2.0 app.
"""
import collections
import json
import pathlib
import re
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
FINE = {
    "Apache-2.0", "MIT", "MIT-0", "BSD-2-Clause", "BSD-3-Clause", "ISC", "Zlib", "Unicode-3.0", "0BSD",
    "CC0-1.0", "BSL-1.0", "Unlicense", "MPL-2.0", "MPL-2.0+", "OFL-1.1", "CDLA-Permissive-2.0", "bzip2-1.0.6", "OpenSSL",
    "NCSA",
}


def fits(expression: str) -> bool:
    """An OR needs one side that fits, an AND needs both."""
    text = re.sub(r"\s+WITH\s+\S+", "", expression.replace("/", " OR "))
    text = text.replace("(", " ( ").replace(")", " ) ")
    words = ["(" if w == "(" else ")" if w == ")" else w.lower() if w in ("OR", "AND") else str(w in FINE) for w in text.split()]
    return bool(eval(" ".join(words), {"__builtins__": {}}))  # only True, False, and, or, brackets


def texts(folder: pathlib.Path) -> list[str]:
    found = sorted(p for p in folder.glob("*") if p.is_file() and p.suffix != ".py" and re.match(r"(?i)(licen[cs]e|copying|notice|copyright)", p.name))
    return [p.read_text(errors="replace").strip() for p in found]


def cargo() -> list[tuple[str, str, list[str]]]:
    command = ["cargo", "metadata", "--format-version", "1", "--locked"]
    data = json.loads(subprocess.run(command, cwd=HERE, check=True, capture_output=True).stdout)
    packages = {package["id"]: package for package in data["packages"]}
    graph = {node["id"]: node for node in data["resolve"]["nodes"]}
    shipped, todo = set(), [i for i, p in packages.items() if p["name"] in ("nacre-engine", "nacre-app")]
    while todo:
        this = todo.pop()
        if this in shipped:
            continue
        shipped.add(this)
        for dep in graph[this]["deps"]:
            if any(kind["kind"] is None for kind in dep["dep_kinds"]):
                todo.append(dep["pkg"])
    parts = []
    for package in (packages[i] for i in shipped):
        folder = pathlib.Path(package["manifest_path"]).parent
        found = texts(folder)
        if not package["source"] and not found:  # our forks keep one licence at the top
            found = next((t for t in map(texts, folder.parents) if t), [])
        parts.append((f"{package['name']} {package['version']}", package["license"] or "", found))
    return parts


def npm() -> list[tuple[str, str, list[str]]]:
    lock = json.loads((HERE / "ui/package-lock.json").read_text())["packages"]
    parts = []
    for path, entry in lock.items():
        if path and not entry.get("dev") and (HERE / "ui" / path).exists():
            name = path.split("node_modules/")[-1]
            parts.append((f"{name} {entry['version']}", entry.get("license", ""), texts(HERE / "ui" / path)))
    return parts


def with_usual_texts(parts: list[tuple[str, str, list[str]]]) -> list[tuple[str, str, list[str]]]:
    """Some parts name their licence but come without its text. They get the usual one."""
    usual = {"Apache-2.0": (HERE.parent / "LICENSE").read_text().strip()}
    for _, licence, found in parts:
        if licence in FINE and len(found) == 1:
            # Without the lines that say whose the other part is.
            usual.setdefault(licence, re.sub(r"(?im)^.*(copyright (\(c\)|©|\d)|all rights reserved).*\n+", "", found[0]))

    def texts_for(name: str, licence: str) -> list[str]:
        names = [one for one in re.split(r"[\s/()]+", licence) if one in FINE]
        if " AND " not in licence:
            names = ["Apache-2.0"] if "Apache-2.0" in names else names[:1]
        lines = {
            one: "This part came without a copy of its licence. This is the usual text"
            + (".\n\n" if one in ("Apache-2.0", "MPL-2.0") else f", copyright by the authors of {name}.\n\n")
            for one in names
        }
        return [lines[one] + usual[one] for one in names]

    return [(name, licence, found or texts_for(name, licence)) for name, licence, found in parts]


def main() -> None:
    parts = sorted({part[0]: part for part in cargo() + npm()}.values(), key=lambda part: part[0].lower())
    bad = [f"{name}: {licence or 'none given'}" for name, licence, _ in parts if not licence or not fits(licence)]
    if bad:
        sys.exit("These licences need a look:\n  " + "\n  ".join(bad))
    by_text = collections.defaultdict(list)
    for name, _, found in with_usual_texts(parts):
        for text in found:
            by_text[text].append(name)
    lines = [f"{len(parts)} open source parts\n"]
    lines += [f"{name}  ({licence})" for name, licence, _ in parts]
    for text, names in sorted(by_text.items(), key=lambda pair: -len(pair[1])):
        lines += ["", "=" * 72, ", ".join(names), "", text]
    out = HERE / "ui/public/licences.txt"
    out.write_text("\n".join(lines) + "\n")
    print(f"{len(parts)} parts, {len(by_text)} licence texts, {out.stat().st_size // 1024} KB")


if __name__ == "__main__":
    main()
