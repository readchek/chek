#!/usr/bin/env python3
"""The last job of CI: one answer for the whole run.

Fails unless every job it needs succeeded. A job may only be skipped when the
"changes" job said it isn't needed, and never in the merge queue. A job in
ci.yml that "All checks" doesn't need fails it too, since nothing would notice
it failing.

It also prints what failed, from the failed jobs' own logs, so nobody has to
open them, and compares each job's run time with .github/ci-budgets.json: over
budget is a warning, and twice the budget or no budget fails. When the run is
a second try, it says which jobs failed before.

Reads NEEDS (toJSON(needs)), and GitHub's own GITHUB_* variables with
GH_TOKEN, which needs `actions: read`.
"""

import json
import os
import re
import secrets
import sys
import time
import urllib.request
from datetime import datetime
from http.client import HTTPException

LOG_LINES = 40
# The last thing a step printed, for a tool whose errors aren't known here.
LAST_LINES = 12
# Lines that say what went wrong, from the tools these jobs run.
TELLING = re.compile(
    r"##\[error\]|\berror(\[\w+\])?:|^\(fail\)|✘|✗|✖|^not ok|FAILED|FAILURE:|panicked at|"
    r"Expected:|Received:|^\+ |^e: |^\* What went wrong|warning: unused|Diff in |"
    r"is out of date|Format issues|timed out",
)
ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")


def verdict(needs, event):
    """What's wrong with the run, one line for each job. Empty when it's fine."""
    chosen = needs.get("changes", {}).get("outputs", {})
    problems = []
    for job, need in needs.items():
        result = need["result"]
        if result == "success":
            continue
        if result == "skipped":
            if event != "merge_group" and chosen.get(job) == "false":
                continue
            problems.append(f"{job} was skipped, and nothing said it could be")
        else:
            problems.append(f"{job}: {result}")
    if not needs:
        problems.append("no jobs to check")
    return problems


def unwatched(workflow, needs):
    """The jobs in the workflow that "All checks" doesn't wait for."""
    jobs = re.findall(r"^  ([^\s#][^:]*):", workflow.split("\njobs:", 1)[1], re.MULTILINE)
    return [f"{job} isn't in all-checks' needs" for job in jobs if job != "all-checks" and job not in needs]


def over_budget(jobs, budgets):
    """(warnings, failures) for successful jobs that took longer than allowed."""
    warnings, failures = [], []
    for job in jobs:
        if job["conclusion"] != "success":
            continue
        budget = budgets.get(re.sub(r" \(\d+/\d+\)$", "", job["name"]))
        if budget is None:
            if job["name"] != "All checks":
                failures.append(f"{job['name']} has no budget in .github/ci-budgets.json")
            continue
        began, ended = (datetime.fromisoformat(job[at].replace("Z", "+00:00")) for at in ("started_at", "completed_at"))
        took = (ended - began).total_seconds()
        line = f"{job['name']} took {took:.0f} s, and its budget is {budget} s"
        if took > 2 * budget:
            failures.append(line + ". Make it faster, or raise the budget and say why")
        elif took > budget:
            warnings.append(line)
    return warnings, failures


def telling(log):
    """The lines of a job's log that say what failed, and the last ones before it did."""
    lines = [ANSI.sub("", re.sub(r"^\ufeff?\S+Z ", "", line)).rstrip() for line in log.splitlines()]
    lines = [line for line in lines if line]
    # What follows the step's exit is only cleaning up.
    end = next((at for at, line in enumerate(lines) if "##[error]Process completed" in line), len(lines))
    found = [at for at in range(end) if TELLING.search(lines[at])]
    last = range(max(0, end - LAST_LINES), end)
    # Some tools list every failure again at the end.
    return list(dict.fromkeys(lines[at] for at in sorted({*found[-LOG_LINES:], *last})))


class NoAuthRedirect(urllib.request.HTTPRedirectHandler):
    """Logs are kept on another host, which refuses GitHub's token."""

    def redirect_request(self, *args):
        request = super().redirect_request(*args)
        if request:
            request.headers.pop("Authorization", None)
        return request


def get(path):
    request = urllib.request.Request(
        f"{os.environ['GITHUB_API_URL']}/repos/{os.environ['GITHUB_REPOSITORY']}/actions/{path}",
        headers={"Authorization": f"Bearer {os.environ['GH_TOKEN']}"},
    )
    opener = urllib.request.build_opener(NoAuthRedirect)
    for attempt in range(3):
        try:
            return opener.open(request, timeout=20).read().decode("utf-8", "replace")
        except OSError:
            if attempt == 2:
                raise
            time.sleep(2)


def main():
    needs = json.loads(os.environ["NEEDS"])
    problems = verdict(needs, os.environ["GITHUB_EVENT_NAME"])
    with open(".github/workflows/ci.yml") as file:
        problems += unwatched(file.read(), needs)
    with open(".github/ci-budgets.json") as file:
        budgets = json.load(file)
    # Logs and timings only explain the answer, so GitHub failing to hand
    # them over is said but doesn't change it.
    said, warnings = [], []
    try:
        run = f"runs/{os.environ['GITHUB_RUN_ID']}/attempts"
        this = int(os.environ["GITHUB_RUN_ATTEMPT"])
        jobs = json.loads(get(f"{run}/{this}/jobs?per_page=100"))["jobs"]
        jobs = [job for job in jobs if job["status"] == "completed"]
        for job in jobs:
            if job["conclusion"] not in ("failure", "timed_out"):
                continue
            step = next((s["name"] for s in job["steps"] if s["conclusion"] == "failure"), "no step")
            said.append(f"--- {job['name']}, at \"{step}\" {job['html_url']}")
            said += telling(get(f"jobs/{job['id']}/logs"))
        warnings, failures = over_budget(jobs, budgets)
        problems += failures
        for attempt in range(1, this):
            for job in json.loads(get(f"{run}/{attempt}/jobs?per_page=100"))["jobs"]:
                if job["conclusion"] in ("failure", "timed_out") and job["name"] != "All checks":
                    warnings.append(f"{job['name']} failed on try {attempt} of {this}: {job['html_url']}")
    except (OSError, HTTPException) as error:
        warnings.append(f"Couldn't read this run's logs and timings: {error}")
    for warning in warnings:
        print(f"::warning::{warning}")
    # A log can hold anything, so nothing in it may act as a command.
    resume = secrets.token_hex(16)
    print(f"::stop-commands::{resume}")
    print("\n".join(said))
    print(f"::{resume}::")
    for problem in problems:
        print(f"::error::{problem}")
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
        summary.write("\n".join(f"- {problem}" for problem in problems) or "Every check passed.")
        summary.write("".join(f"\n- Warning: {warning}" for warning in warnings))
        if said:
            summary.write("\n\n```text\n" + "\n".join(said).replace("```", "'''") + "\n```\n")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
