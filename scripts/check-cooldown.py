#!/usr/bin/env python3
"""Fail if Cargo.lock uses a crate version that is yanked or too new.

Policy lives in cooldown.toml. Publish times and yank flags come from the
crates.io sparse index, so no API token or rate limit is involved.

    scripts/check-cooldown.py            check Cargo.lock
    scripts/check-cooldown.py --pin      move offending crates back to the
                                         newest version the policy allows
    scripts/check-cooldown.py --self-test
"""

import json
import subprocess
import sys
import tomllib
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from datetime import date, datetime, timedelta, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"


def index_path(name: str) -> str:
    """Where a crate lives in the sparse index."""
    n = name.lower()
    if len(n) <= 2:
        return f"{len(n)}/{n}"
    if len(n) == 3:
        return f"3/{n[0]}/{n}"
    return f"{n[:2]}/{n[2:4]}/{n}"


def fetch(name: str) -> dict[str, dict]:
    """Every published version of a crate, by version string."""
    req = urllib.request.Request(
        f"https://index.crates.io/{index_path(name)}", headers={"User-Agent": "ucnb-cooldown-check"}
    )
    with urllib.request.urlopen(req, timeout=30) as res:
        lines = res.read().decode().splitlines()
    return {v["vers"]: v for v in map(json.loads, lines)}


def judge(name, version, entry, policy, now):
    """None if this version may be used, else the reason it may not."""
    for ex in policy.get("exception", []):
        if ex["crate"] == name and ex["version"] == version:
            if date.fromisoformat(ex["expires"]) < now.date():
                return f"exception expired on {ex['expires']} ({ex['reason']})"
            if entry.get("yanked") and not ex.get("yanked"):
                break
            return None
    if entry.get("yanked"):
        return "yanked"
    if any(name.startswith(prefix) for prefix in policy.get("own", [])):
        return None
    published = entry.get("pubtime")
    if not published:
        # Versions older than the index's publish-time field: long past any cool-down.
        return None
    clears = datetime.fromisoformat(published.replace("Z", "+00:00")) + timedelta(hours=policy["hours"])
    if clears > now:
        return f"published {published}, usable from {clears:%Y-%m-%d %H:%M} UTC"
    return None


def compatible(a: str, b: str) -> bool:
    """Whether Cargo treats two versions as interchangeable (same leading non-zero part)."""
    pa, pb = a.split("."), b.split(".")
    return pa[0] == pb[0] and (pa[0] != "0" or pa[1] == pb[1])


def newest_allowed(name, version, versions, policy, now):
    """The latest-published compatible, stable version the policy accepts, if any."""
    ok = [
        v for v, e in versions.items()
        if v != version and "-" not in v and compatible(v, version) and judge(name, v, e, policy, now) is None
    ]
    # The index lists versions in the order they were published.
    return ok[-1] if ok else None


def self_test():
    assert compatible("1.2.3", "1.9.0") and not compatible("1.2.3", "2.0.0")
    assert compatible("0.4.1", "0.4.9") and not compatible("0.4.1", "0.5.0")
    assert index_path("a") == "1/a" and index_path("ab") == "2/ab"
    assert index_path("Syn") == "3/s/syn" and index_path("tokio") == "to/ki/tokio"
    now = datetime(2026, 12, 23, 12, 0, tzinfo=timezone.utc)
    policy = {"hours": 48, "own": ["community-databricks-"], "exception": [
        {"crate": "fix", "version": "1.0.1", "reason": "RUSTSEC", "expires": "2026-12-31"},
        {"crate": "old", "version": "1.0.0", "reason": "RUSTSEC", "expires": "2026-12-01"},
        {"crate": "gone", "version": "2.0.0", "reason": "no fix yet", "expires": "2026-12-31", "yanked": True},
    ]}
    fresh, aged = {"pubtime": "2026-12-22T12:00:01Z"}, {"pubtime": "2026-12-21T12:00:00Z"}
    assert "usable from 2026-12-24 12:00" in judge("x", "1", fresh, policy, now)
    assert judge("x", "1", aged, policy, now) is None, "exactly 48 hours old is allowed"
    assert judge("x", "1", {}, policy, now) is None
    assert judge("x", "1", {**aged, "yanked": True}, policy, now) == "yanked"
    assert judge("community-databricks-core", "9", fresh, policy, now) is None
    assert judge("community-databricks-core", "9", {**fresh, "yanked": True}, policy, now) == "yanked"
    assert judge("fix", "1.0.1", fresh, policy, now) is None
    assert judge("fix", "1.0.2", fresh, policy, now), "an exception covers one version only"
    assert "expired" in judge("old", "1.0.0", aged, policy, now)
    assert judge("fix", "1.0.1", {**fresh, "yanked": True}, policy, now) == "yanked"
    assert judge("gone", "2.0.0", {**aged, "yanked": True}, policy, now) is None
    history = {"1.0.0": aged, "1.1.0": {**aged, "yanked": True}, "1.2.0-rc.1": aged, "2.0.0": aged, "1.3.0": fresh}
    assert newest_allowed("x", "1.3.0", history, policy, now) == "1.0.0"
    assert newest_allowed("x", "1.3.0", {"1.3.0": fresh}, policy, now) is None
    print("self-test ok")


def main():
    if "--self-test" in sys.argv:
        return self_test()
    policy = tomllib.loads((ROOT / "cooldown.toml").read_text())
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text())
    used = sorted({(p["name"], p["version"]) for p in lock["package"] if p.get("source") == CRATES_IO})
    with ThreadPoolExecutor(max_workers=16) as pool:
        index = dict(zip({n for n, _ in used}, pool.map(fetch, {n for n, _ in used})))
    now = datetime.now(timezone.utc)
    problems = []
    for name, version in used:
        entry = index[name].get(version)
        why = "not found in the crates.io index" if entry is None else judge(name, version, entry, policy, now)
        if why and "--pin" in sys.argv:
            older = newest_allowed(name, version, index[name], policy, now)
            if older is None:
                why += " (no older version qualifies)"
            else:
                cmd = ["cargo", "update", "-p", f"{name}@{version}", "--precise", older]
                run = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True)
                why = f"pinned to {older}" if run.returncode == 0 else f"{why}; cannot pin to {older}: {run.stderr.strip().splitlines()[-1]}"
        if why:
            problems.append(f"  {name} {version}: {why}")
    if "--pin" in sys.argv:
        print("\n".join(problems) or "nothing to pin")
        print("Run the check again: pinning one crate can pull in another.")
        return
    if problems:
        print(f"{len(problems)} dependency version(s) break the cool-down policy (cooldown.toml):")
        print("\n".join(problems))
        print("Fix with: scripts/check-cooldown.py --pin")
        sys.exit(1)
    print(f"{len(used)} crate versions checked: none yanked, none newer than {policy['hours']} hours")


if __name__ == "__main__":
    main()
