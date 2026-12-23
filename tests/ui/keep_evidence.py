#!/usr/bin/env python3
"""Keep the last end-to-end run in the repository, with small pictures.

    keep_evidence.py folder-of-the-run [docs/evidence/interface]
"""
import json, pathlib, shutil, subprocess, sys

HERE = pathlib.Path(__file__).resolve().parents[2]
run = pathlib.Path(sys.argv[1])
out = HERE / (sys.argv[2] if len(sys.argv) > 2 else "docs/evidence/interface")
result = json.loads((run / "result.json").read_text())
if result["failed"]:
    sys.exit(f"{result['failed']} steps failed, so there's nothing to keep")
shutil.rmtree(out, ignore_errors=True)
out.mkdir(parents=True)
for picture in sorted(run.glob("*.png")):
    subprocess.run(["ffmpeg", "-loglevel", "error", "-i", picture, "-quality", "72", out / f"{picture.stem}.webp"], check=True)
lines = [
    "# The last full run of the interface test",
    "",
    f"{result['at'][:16].replace('T', ' ')} UTC, {result['passed']} of {result['passed']} steps passed. "
    + result.get("where", "Two app sizes in Chromium (Electron) on Linux, with a local Synapse and LiveKit."),
    "A simulator or emulator is not a real phone." if result.get("where") else "It is **not** a run on a phone or in an emulator.",
    "",
    "| Items | Step | Seconds |",
    "|---|---|---|",
    *(f"| {' '.join(step['items'])} | {step['name']} | {step['seconds']} |" for step in result["steps"]),
    "",
    "Pictures: " + ", ".join(f"[{p.stem}]({p.name})" for p in sorted(out.glob("*.webp"))),
]
(out / "README.md").write_text("\n".join(lines) + "\n")
for extra in ("outsider.json", "forged-media.json", "result.json"):
    if (run / extra).exists():
        shutil.copy(run / extra, out / extra)
print(f"{result['passed']} steps, {sum(p.stat().st_size for p in out.iterdir()) // 1024} KB in {out.relative_to(HERE)}")
