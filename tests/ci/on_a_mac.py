"""Has the iPhone test run on a Mac of GitHub's, and says how it went.

GitHub gives up on a job that waits 15 minutes for a Mac, and Macs are rare. So this asks again, for
another kind of Mac each time, until one is free or the time is up. The test itself is the workflow
iphone-mac.yml. What it finds counts: this fails when the test failed, and never only because no Mac
was free. Then the output "tested" is "no", and the next run goes on from there.
"""

import json
import os
import subprocess
import sys
import time

REPO = os.environ["GITHUB_REPOSITORY"]
BRANCH = os.environ["GITHUB_REF_NAME"]
UNTIL = time.time() + 60 * float(os.environ.get("MINUTES", "330"))
TEST = "iphone-mac.yml"
MACS = ["macos-26", "macos-15"]


def api(path, *more):
    """An answer from GitHub, or None if it couldn't be had this time."""
    for pause in (2, 10, 30):
        done = subprocess.run(["gh", "api", f"repos/{REPO}/{path}", *more], capture_output=True, text=True)
        if done.returncode == 0:
            return json.loads(done.stdout) if done.stdout.strip() else {}
        print(done.stderr.strip()[:300], flush=True)
        time.sleep(pause)
    return None


def runs():
    return (api(f"actions/workflows/{TEST}/runs?branch={BRANCH}&per_page=30") or {}).get("workflow_runs", [])


def how(run):
    """'running', 'passed', 'failed', or 'nothing' if no Mac took it."""
    now = api(f"actions/runs/{run}")
    if not now or now["status"] != "completed":
        return "running"
    if now["conclusion"] == "success":
        return "passed"
    # Somebody stopped it, because there's something newer to test.
    if now["conclusion"] == "cancelled" and now["head_sha"] != newest():
        return "nothing"
    jobs = (api(f"actions/runs/{run}/jobs") or {}).get("jobs", [])
    # A job that ran on a machine and didn't pass has failed, also when it ran out of time.
    return "failed" if any(job.get("runner_name") for job in jobs) else "nothing"


def newest():
    return (api(f"commits/{BRANCH}") or {}).get("sha")


def say(tested, words):
    print(words, flush=True)
    with open(os.environ["GITHUB_OUTPUT"], "a") as out:
        out.write(f"tested={tested}\n")
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
        out.write(words + "\n")
    sys.exit(1 if tested == "failed" else 0)


def follow(run, sha):
    shown = ""
    while (state := how(run)) == "running":
        if time.time() > UNTIL:
            say("no", f"The test of {sha[:7]} is still running. The next run looks at it: {link(run)}")
        jobs = (api(f"actions/runs/{run}/jobs") or {}).get("jobs", [])
        steps = [step["name"] for job in jobs for step in job.get("steps", []) if step["status"] == "in_progress"]
        if steps and steps[-1] != shown:
            shown = steps[-1]
            print(time.strftime("%H:%M"), shown, flush=True)
        time.sleep(60)
    if state == "passed":
        say("yes", f"The whole test passed on an iPhone simulator, for {sha[:7]}: {link(run)}")
    if state == "failed":
        say("failed", f"The test failed on the iPhone simulator, for {sha[:7]}: {link(run)}")


def link(run):
    return f"https://github.com/{REPO}/actions/runs/{run}"


def main():
    # One at a time. Another one that waits for a Mac already does the same.
    mine = int(os.environ["GITHUB_RUN_ID"])
    others = (api(f"actions/workflows/iphone.yml/runs?branch={BRANCH}&per_page=20") or {}).get("workflow_runs", [])
    if any(one["id"] < mine and one["status"] in ("in_progress", "queued") for one in others):
        say("no", "An earlier run is still at it, so this one has nothing to do.")
    before = runs()
    for one in before:
        if one["status"] != "completed":
            print("Going on with a test that is under way")
            follow(one["id"], one["head_sha"])
    sha = newest()
    # What passed doesn't have to be tried again, and what failed neither: that was said already.
    done = [one for one in before if one["head_sha"] == sha and how(one["id"]) in ("passed", "failed")]
    if done and os.environ.get("AGAIN") != "true":
        say("no", f"{sha[:7]} was tested already: {link(done[0]['id'])}")
    tries = 0
    while time.time() < UNTIL:
        mac = MACS[tries % len(MACS)]
        tries += 1
        mark = f"{mine}-{tries}"
        api(f"actions/workflows/{TEST}/dispatches", "-X", "POST", "-f", f"ref={BRANCH}", "-f", f"inputs[mac]={mac}", "-f", f"inputs[mark]={mark}")
        run = None
        for _ in range(20):
            time.sleep(6)
            run = next((one for one in runs() if one["display_title"].endswith(mark)), None)
            if run:
                break
        if not run:
            print("The test didn't start")
            continue
        print(time.strftime("%H:%M"), "asked for", mac, link(run["id"]), flush=True)
        follow(run["id"], run["head_sha"])
        print(time.strftime("%H:%M"), "no free", mac, flush=True)
    say("no", "GitHub had no free Mac all this time, so nothing was tested. The next run asks again.")


main()
