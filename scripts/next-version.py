#!/usr/bin/env python3
"""Compute the next semantic version from Conventional Commits touching code paths.

Rules:
- Only commits that modify releasable code paths (`crates/`, `Cargo.toml`, `Cargo.lock`,
  `scripts/bootstrap.sh`) are considered. Non-code pushes never bump a version.
- Bump levels:
  - `major`: subject has `<type>!:` or `<type>(scope)!:`, or body has `BREAKING CHANGE:`
  - `minor`: subject starts with `feat:` or `feat(...):`
  - `patch`: subject starts with `fix:`, `perf:`, or `refactor:` (with optional scope)
  - `none`:  everything else (`docs:`, `chore:`, `ci:`, `test:`, `style:`, `build:`, etc.)
- If no `vX.Y.Z` tag exists yet and code commits qualify, release the current `Cargo.toml`
  workspace version as the initial tag (for example `v0.1.0`).
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
from pathlib import Path

CODE_PATHS = ("crates", "Cargo.toml", "Cargo.lock", "scripts/bootstrap.sh")
SEMVER_RE = re.compile(r"^v?(\d+)\.(\d+)\.(\d+)$")
BREAKING_SUBJECT_RE = re.compile(r"^[a-z]+(?:\([^)]+\))?!:")
FEAT_RE = re.compile(r"^feat(?:\([^)]+\))?:")
PATCH_RE = re.compile(r"^(?:fix|perf|refactor)(?:\([^)]+\))?:")
BUMP_ORDER = {"none": 0, "patch": 1, "minor": 2, "major": 3}


def parse_semver(raw: str) -> tuple[int, int, int]:
    match = SEMVER_RE.match(raw.strip())
    if not match:
        raise ValueError(f"invalid semver: {raw!r}")
    return int(match.group(1)), int(match.group(2)), int(match.group(3))


def apply_bump(version: tuple[int, int, int], bump: str) -> tuple[int, int, int]:
    major, minor, patch = version
    if bump == "major":
        return (major + 1, 0, 0)
    if bump == "minor":
        return (major, minor + 1, 0)
    if bump == "patch":
        return (major, minor, patch + 1)
    return version


def classify_commit(subject: str, body: str) -> str:
    subject = subject.strip()
    if not subject or subject.startswith("chore(release):"):
        return "none"
    if BREAKING_SUBJECT_RE.match(subject) or "BREAKING CHANGE:" in body:
        return "major"
    if FEAT_RE.match(subject):
        return "minor"
    if PATCH_RE.match(subject):
        return "patch"
    return "none"


def highest_bump(commits: list[tuple[str, str]]) -> str:
    best = "none"
    for subject, body in commits:
        level = classify_commit(subject, body)
        if BUMP_ORDER[level] > BUMP_ORDER[best]:
            best = level
    return best


def run_git(args: list[str], cwd: Path) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=cwd,
        check=True,
        text=True,
        capture_output=True,
    )
    return proc.stdout


def latest_semver_tag(cwd: Path) -> str | None:
    out = run_git(["tag", "--list", "v*", "--sort=-v:refname"], cwd)
    for line in out.splitlines():
        tag = line.strip()
        if SEMVER_RE.match(tag):
            return tag
    return None


def read_cargo_version(cwd: Path) -> str:
    cargo_toml = (cwd / "Cargo.toml").read_text(encoding="utf-8")
    in_pkg = False
    for line in cargo_toml.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_pkg = stripped in ("[workspace.package]", "[package]")
            continue
        if in_pkg:
            match = re.match(r'^version\s*=\s*"(\d+\.\d+\.\d+)"', stripped)
            if match:
                return match.group(1)
    raise RuntimeError("could not find workspace version in Cargo.toml")


def code_commits_since(tag: str | None, cwd: Path) -> list[tuple[str, str]]:
    rev_range = f"{tag}..HEAD" if tag else "HEAD"
    raw = run_git(
        [
            "log",
            "--no-merges",
            "--format=%x1e%s%x1f%b",
            rev_range,
            "--",
            *CODE_PATHS,
        ],
        cwd,
    )
    commits: list[tuple[str, str]] = []
    for record in raw.split("\x1e"):
        record = record.strip()
        if not record:
            continue
        if "\x1f" in record:
            subject, body = record.split("\x1f", 1)
        else:
            subject, body = record, ""
        commits.append((subject.strip(), body.strip()))
    return commits


def compute_release(cwd: Path, force_bump: str = "auto") -> dict[str, str]:
    head_subject = run_git(["log", "-1", "--format=%s"], cwd).strip()
    if force_bump == "auto" and head_subject.startswith("chore(release):"):
        return {
            "should_release": "false",
            "bump": "none",
            "previous_version": latest_semver_tag(cwd) or "",
            "version": "",
            "tag": "",
        }

    prev_tag = latest_semver_tag(cwd)
    if force_bump in ("patch", "minor", "major"):
        bump = force_bump
    else:
        commits = code_commits_since(prev_tag, cwd)
        bump = highest_bump(commits)

    if bump == "none":
        return {
            "should_release": "false",
            "bump": "none",
            "previous_version": prev_tag or "",
            "version": "",
            "tag": "",
        }

    if prev_tag is None:
        initial = read_cargo_version(cwd)
        if force_bump in ("patch", "minor", "major"):
            next_tuple = apply_bump(parse_semver(initial), force_bump)
            next_ver = f"{next_tuple[0]}.{next_tuple[1]}.{next_tuple[2]}"
        else:
            next_ver = initial
            bump = "initial"
        return {
            "should_release": "true",
            "bump": bump,
            "previous_version": "",
            "version": next_ver,
            "tag": f"v{next_ver}",
        }

    next_tuple = apply_bump(parse_semver(prev_tag), bump)
    next_ver = f"{next_tuple[0]}.{next_tuple[1]}.{next_tuple[2]}"
    return {
        "should_release": "true",
        "bump": bump,
        "previous_version": prev_tag.lstrip("v"),
        "version": next_ver,
        "tag": f"v{next_ver}",
    }


def run_self_test() -> None:
    assert classify_commit("docs: rewrite README", "") == "none"
    assert classify_commit("chore(deps): bump lock", "") == "none"
    assert classify_commit("ci: speed up cache", "") == "none"
    assert classify_commit("test: add snapshot", "") == "none"
    assert classify_commit("fix(cargo): compare git sha", "") == "patch"
    assert classify_commit("perf: batch brew info", "") == "patch"
    assert classify_commit("refactor(cli): split upgrade", "") == "patch"
    assert classify_commit("feat(upgrade): add --check", "") == "minor"
    assert classify_commit("feat!: change lock schema", "") == "major"
    assert classify_commit("fix: small change", "BREAKING CHANGE: drop old flag") == "major"
    assert classify_commit("chore(release): v0.2.0 [skip ci]", "") == "none"

    assert highest_bump([("docs: a", ""), ("chore: b", "")]) == "none"
    assert highest_bump([("fix: a", ""), ("docs: b", "")]) == "patch"
    assert highest_bump([("fix: a", ""), ("feat: b", "")]) == "minor"
    assert highest_bump([("feat: a", ""), ("fix!: b", "")]) == "major"

    assert apply_bump((0, 1, 0), "patch") == (0, 1, 1)
    assert apply_bump((0, 1, 3), "minor") == (0, 2, 0)
    assert apply_bump((0, 2, 1), "major") == (1, 0, 0)
    print("next-version.py self-test passed")


def main() -> int:
    parser = argparse.ArgumentParser(description="Compute next semver tag from git history.")
    parser.add_argument("--repo", default=".", help="Path to git repository")
    parser.add_argument(
        "--force-bump",
        choices=("auto", "patch", "minor", "major"),
        default="auto",
        help="Override commit-based bump calculation",
    )
    parser.add_argument(
        "--github-output",
        default=None,
        help="Optional path to GitHub Actions $GITHUB_OUTPUT file",
    )
    parser.add_argument("--self-test", action="store_true", help="Run built-in unit tests")
    args = parser.parse_args()

    if args.self_test:
        run_self_test()
        return 0

    result = compute_release(Path(args.repo).resolve(), args.force_bump)
    lines = [f"{k}={v}" for k, v in result.items()]
    for line in lines:
        print(line)

    if args.github_output:
        with open(args.github_output, "a", encoding="utf-8") as fh:
            for line in lines:
                fh.write(f"{line}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
