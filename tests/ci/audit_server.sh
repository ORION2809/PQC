#!/bin/bash
# Known weaknesses in what the server is made of.
#
# Two are left out, because nothing here reaches them and nobody has repaired them yet:
#   Pillow, CVE-2026-137940: in a part that Synapse doesn't use.
#   bleach, GHSA-g75f-g53v-794x: a long text without an address keeps linkify(parse_email=True) busy.
#     Synapse makes links only in the mails that it sends, without parse_email, and this server sends none.
# Each has to stay true. So this fails too as soon as there's a repaired version, or Synapse uses parse_email.
set -e
cd "$(dirname "$0")/../.."
python3 -m venv /tmp/v && /tmp/v/bin/pip install -q pip-audit==2.10.1
for file in hosting/server/requirements.txt hosting/oracle-requirements.txt; do
  /tmp/v/bin/pip-audit --disable-pip --require-hashes -r $file --ignore-vuln CVE-2026-137940 --ignore-vuln GHSA-g75f-g53v-794x || failed=1
done
/tmp/v/bin/python - hosting/server/requirements.txt <<'PYTHON' || failed=1
import io, json, re, sys, urllib.request, zipfile
pinned = dict(re.findall(r"^([A-Za-z0-9_.-]+)==([^ \\\n]+)", open(sys.argv[1]).read(), re.M))
pinned = {name.lower(): version for name, version in pinned.items()}
about = lambda name: json.load(urllib.request.urlopen(f"https://pypi.org/pypi/{name}/{pinned[name]}/json", timeout=60))
wrong = 0
for name, weakness in ("pillow", "CVE-2026-137940"), ("bleach", "GHSA-g75f-g53v-794x"):
    for one in about(name)["vulnerabilities"]:
        if weakness in [one["id"], *one["aliases"]] and one["fixed_in"]:
            print(f"{name}: {weakness} is repaired in {', '.join(one['fixed_in'])}. Take that version, and leave nothing out any more.")
            wrong = 1
wheels = [one["url"] for one in about("matrix-synapse")["urls"] if one["filename"].endswith("x86_64.whl")]
code = zipfile.ZipFile(io.BytesIO(urllib.request.urlopen(wheels[0], timeout=120).read()))
users = [name for name in code.namelist() if name.endswith(".py") and b"parse_email" in code.read(name)]
if users or not any(name.endswith("push/mailer.py") for name in code.namelist()):
    print("Synapse may use linkify(parse_email=True) by now:", users)
    wrong = 1
print("Left out, and rightly so" if not wrong else "Not to be left out")
sys.exit(wrong)
PYTHON
exit ${failed:-0}
