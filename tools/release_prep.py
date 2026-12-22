#!/usr/bin/env python3
"""Unified, idempotent release preparation orchestrator for Rubylight and Nightjar.

Coordinates release preparation behind a persistent JSON manifest so re-running
after a partial failure or after `rust/release/bump.py` consumed `notes.d`
fragments is 100% idempotent.

Usage:
    python3 tools/release_prep.py <version> [--nightjar-code <int>]
        [--manifest <path>] [--prev-tag <tag>] [--changelog-en <path>]
        [--skip-gates] [--json] [--dry-run] [--audit-only] [--no-gh]
"""

from __future__ import annotations

import argparse
import datetime as dt
import importlib.util
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import time
from typing import Any

ROOT = pathlib.Path(__file__).resolve().parents[1]
REPO_SLUG = "RamazanKara/Rubylight"
NIGHTJAR_REPO_SLUG = "RamazanKara/nightjar"
MAINTAINER_LOGIN = "ramazankara"
BOT_LOGINS = frozenset({
    "dependabot",
    "dependabot[bot]",
    "github-actions",
    "github-actions[bot]",
    "renovate",
    "renovate[bot]",
})

VERSION_RE = re.compile(r"^\d+\.\d+\.\d+(?:-(?:alpha|beta|rc)\.\d+)?$")
STABLE_TAG_RE = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
CARGO_VERSION_RE = re.compile(r'(?m)^version = "([^"]+)"')
GRADLE_VERSION_NAME_RE = re.compile(r'(?m)^([ \t]*versionName[ \t]+)"([^"]+)"')
GRADLE_VERSION_CODE_RE = re.compile(r"(?m)^([ \t]*versionCode[ \t]*=?[ \t]*)(\d+)")
DETAILS_BLOCK_RE = re.compile(r"(?is)<details\b[^>]*>.*?</details>")
THANKS_CREDIT_RE = re.compile(
    r"Thanks to \*\*([^*]+)\*\* \(@(?P<login>[A-Za-z0-9-]+),\s*"
    r"(?:\[[^\]]+\]\(https://github\.com/RamazanKara/(?P<md_repo>Rubylight|nightjar)/(?:pull|issues)/(?P<md_num>\d+)\)"
    r"|https://github\.com/RamazanKara/(?P<url_repo>Rubylight|nightjar)/(?:pull|issues)/(?P<url_num>\d+)"
    r"|(?:(?P<short_repo>Rubylight|nightjar))?#(?P<short_num>\d+))\)\.",
    re.IGNORECASE,
)
NIGHTJAR_VERSION_BOUNDARY_RE = (
    r"^## (?:(?:New in )?\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?|Unreleased)[ \t]*$"
)

# Static port-credit patterns that must stay out of release notes and UI
# (they belong in code comments, NOTICE, rust/THIRD_PARTY.md, and README credits).
PORT_ATTRIBUTION_PHRASE_RE = re.compile(
    r"\b(?:ported|adapted|derived|borrowed|taken)\s+from\b"
    r"|\bupstream\s+(?:port|credit|commit)\b"
    r"|\bcredits?\s+to\s+(?:upstream|foundation\s+sunshine|lizardbyte|nonary|alkaidlab|punktfunk|themaister|quietvoid|qiin2333)\b",
    re.IGNORECASE,
)
PORT_UPSTREAM_SLUGS = (
    "AlkaidLab/foundation-sunshine",
    "LizardByte/Sunshine",
    "Nonary/Vibepollo",
    "Nonary/vibeshine",
    "Nonary/moonlight-qt",
    "Nonary/libvirtualgamepad",
    "joemossjr16/artemis-android-pyrowave",
    "MoreOrLessSoftware/moonlight-android",
    "Themaister/pyrowave",
    "Themaister/Granite",
    "Alia5/VIIPER",
    "eqnx-emu/Solstice",
    "schmaldeo/DS4Windows",
    "qiin2333/moonlight-qt",
    "quietvoid/dovi_tool",
    "jlobue10/moonlight-android",
    "jlobue10/moonlight-qt-arm",
    "unom/punktfunk",
)
PORT_UPSTREAM_TOKENS = (
    "Foundation Sunshine",
    "Punktfunk",
    "dovi_tool",
    "libvirtualgamepad",
    "HIDMaestro",
    "AlkaidLab",
    "LizardByte",
    "Nonary",
    "Themaister",
    "qiin2333",
    "quietvoid",
    "Chase Payne",
    "Alia5",
    "VIIPER",
    "eqnx-emu",
    "schmaldeo",
    "jlobue10",
)

FIX_BULLET_RE = re.compile(
    r"\b(?:fix(?:es|ed|ing)?|no longer|crash(?:es|ed|ing)?|wedge[ds]?|hang(?:s|ing)?|"
    r"stall(?:s|ed|ing)?|recover(?:s|y|ing)?|restore[ds]?|prevent(?:s|ed)?|avoid(?:s|ed)?|"
    r"correct(?:s|ed)?|resolve[ds]?|regression|broken|stuck|freeze[ds]?|leak(?:s|ed|ing)?|"
    r"false\s+driver|choppy|flicker(?:s|ing)?)\b",
    re.IGNORECASE,
)
UNDER_THE_HOOD_RE = re.compile(
    r"\b(?:opcode|0x[0-9a-f]{4}|shader|hlsl|wgsl|rls|congestion|fec\b|buffer\s+sizing|"
    r"protocol\s+wire|wire\s+format|migration|telemetry|internal|pre-analysis|lookahead|"
    r"ring\s+buffer|pacer|pacing|descriptor|mutex|lock\s+contention|refactor)\b",
    re.IGNORECASE,
)

GITHUB_REPO_URL_RE = re.compile(
    r"github\.com/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)", re.IGNORECASE
)
ISSUE_URL_RE = re.compile(
    r"https?://github\.com/RamazanKara/(Rubylight|nightjar)/issues/(\d+)",
    re.IGNORECASE,
)
NIGHTJAR_ISSUE_RE = re.compile(
    r"\b(?:RamazanKara/)?nightjar#(\d+)\b", re.IGNORECASE
)
RUBYLIGHT_ISSUE_RE = re.compile(
    r"(?<![A-Za-z0-9_/@])#(\d+)\b"
)
FIXES_KEYWORD_RE = re.compile(
    r"\b(?:fix(?:es|ed)?|close[sd]?|resolve[sd]?|refs?|see)\s+#(\d+)\b",
    re.IGNORECASE,
)


def utc_now() -> str:
    return dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def normalize_version(raw: str) -> str:
    ver = raw.strip().removeprefix("v")
    if not VERSION_RE.fullmatch(ver):
        raise ValueError(
            f"invalid version {raw!r}; expected X.Y.Z or X.Y.Z-(alpha|beta|rc).N"
        )
    return ver


def release_label(version: str) -> str:
    m = re.fullmatch(r"2\.0\.0-(rc\.\d+)", version)
    return m[1] if m else version


def default_manifest_path(version: str) -> pathlib.Path:
    if sys.platform == "win32":
        base = pathlib.Path(
            os.environ.get("LOCALAPPDATA") or tempfile.gettempdir()
        ) / "ButterpolloRust" / "release-prep"
    else:
        xdg = os.environ.get("XDG_CACHE_HOME")
        cache = pathlib.Path(xdg) if xdg else (pathlib.Path.home() / ".cache")
        base = cache / "rubylight-release-prep"
    return base / version / "manifest.json"


def atomic_write_text(path: pathlib.Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(
        prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent)
    )
    tmp_path = pathlib.Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(content)
        os.replace(tmp_path, path)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise


def load_module(name: str, path: pathlib.Path):
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load module from {path}")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def run_cmd(
    cmd: list[str], cwd: pathlib.Path, timeout: int = 300
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        cwd=str(cwd),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
    )


def git_stdout(root: pathlib.Path, *args: str) -> tuple[int, str, str]:
    res = run_cmd(["git", "-c", "core.quotepath=off", *args], cwd=root)
    return res.returncode, res.stdout, res.stderr


def read_cargo_version(root: pathlib.Path) -> str:
    text = (root / "Cargo.toml").read_text(encoding="utf-8")
    m = CARGO_VERSION_RE.search(text)
    if not m:
        raise RuntimeError("no version found in Cargo.toml")
    return m.group(1)


def read_gradle_version(root: pathlib.Path) -> tuple[str, int]:
    gradle = (root / "client/app/build.gradle").read_text(encoding="utf-8")
    name_m = GRADLE_VERSION_NAME_RE.search(gradle)
    code_m = GRADLE_VERSION_CODE_RE.search(gradle)
    if not name_m or not code_m:
        raise RuntimeError(
            "could not find versionName/versionCode in client/app/build.gradle"
        )
    return name_m.group(2), int(code_m.group(2))


def write_gradle_version(
    root: pathlib.Path, version_name: str, version_code: int
) -> bool:
    """Atomically update versionName and versionCode in client/app/build.gradle.

    Returns True if the file was modified, False if already at those values.
    """
    path = root / "client/app/build.gradle"
    original = path.read_text(encoding="utf-8")
    updated, n_name = GRADLE_VERSION_NAME_RE.subn(
        lambda m: f'{m.group(1)}"{version_name}"', original, count=1
    )
    updated, n_code = GRADLE_VERSION_CODE_RE.subn(
        lambda m: f"{m.group(1)}{version_code}", updated, count=1
    )
    if n_name != 1 or n_code != 1:
        raise RuntimeError(
            "failed to update versionName/versionCode in client/app/build.gradle"
        )
    updated = updated.replace("\r\n", "\n")
    if updated == original.replace("\r\n", "\n"):
        return False
    atomic_write_text(path, updated)
    return True


def semver_core(version: str) -> tuple[int, int, int]:
    core = version.split("-", 1)[0]
    parts = core.split(".")
    return int(parts[0]), int(parts[1]), int(parts[2])


def find_prev_tag(
    root: pathlib.Path, target_version: str, override: str | None = None
) -> str | None:
    if override:
        return override
    rc, out, _ = git_stdout(root, "tag", "--list", "v*")
    if rc != 0:
        return None
    target_core = semver_core(target_version)
    target_is_pre = "-" in target_version
    candidates: list[tuple[tuple[int, int, int], str]] = []
    for raw in out.splitlines():
        tag = raw.strip()
        m = STABLE_TAG_RE.fullmatch(tag)
        if not m:
            continue
        ver_tuple = (int(m.group(1)), int(m.group(2)), int(m.group(3)))
        if tag == f"v{target_version}":
            continue
        if ver_tuple < target_core or (target_is_pre and ver_tuple <= target_core):
            candidates.append((ver_tuple, tag))
    if not candidates:
        return None
    candidates.sort(key=lambda item: item[0], reverse=True)
    # Prefer the highest stable tag that is an ancestor of HEAD.
    for _, tag in candidates:
        anc_rc, _, _ = git_stdout(root, "merge-base", "--is-ancestor", tag, "HEAD")
        if anc_rc == 0:
            return tag
    return candidates[0][1]


def extract_release_section(notes_text: str, version: str) -> str | None:
    label = release_label(version)
    m = re.search(
        r"(?ms)^## New in %s\s*\n(.*?)(?=^## |\Z)" % re.escape(label),
        notes_text,
    )
    if not m:
        return None
    return m.group(1).strip()


def extract_unreleased_bullets(notes_text: str) -> list[str]:
    m = re.search(r"(?ms)^## Unreleased\s*\n(.*?)(?=^## |\Z)", notes_text)
    if not m:
        return []
    return split_markdown_bullets(m.group(1))


def split_markdown_bullets(section_text: str) -> list[str]:
    """Collapse multi-line `- ` bullets into single strings."""
    bullets: list[str] = []
    for raw_line in section_text.splitlines():
        line = raw_line.rstrip()
        if not line.strip():
            continue
        if line.startswith("- "):
            bullets.append(line[2:].strip())
        elif line[:1].isspace() and bullets:
            bullets[-1] += " " + line.strip()
    return bullets


def build_three_tier_draft(
    bullets: list[str],
    version: str,
    *,
    product: str = "Rubylight",
    heading_level: int = 4,
    include_tested: bool = False,
) -> str:
    """Group flat bullets into 3-tier changelog structure.

    Contributor credits (`Thanks to **Name** (@login, #N).`) are NEVER placed
    inside `<details>` — they always stay visible above the fold.
    """
    prefix = "#" * heading_level
    whats_new: list[str] = []
    fixes: list[str] = []
    under_the_hood: list[str] = []

    for bullet in bullets:
        text = bullet.strip()
        if not text:
            continue
        has_credit = bool(THANKS_CREDIT_RE.search(text))
        is_fix = bool(FIX_BULLET_RE.search(text))
        is_internal = bool(UNDER_THE_HOOD_RE.search(text))
        if is_internal and not has_credit and not is_fix:
            under_the_hood.append(text)
        elif is_fix:
            fixes.append(text)
        else:
            whats_new.append(text)

    parts: list[str] = [
        f"{product} {version} — <1–2 sentence summary of what matters most to someone upgrading>."
    ]
    if whats_new:
        parts.append("")
        parts.append(f"{prefix} What's new")
        parts.append("")
        parts.extend(f"- {b}" for b in whats_new)
    if fixes:
        parts.append("")
        parts.append(f"{prefix} Fixes")
        parts.append("")
        parts.extend(f"- {b}" for b in fixes)
    if under_the_hood:
        parts.append("")
        parts.append("<details><summary>Under the hood</summary>")
        parts.append("")
        parts.extend(f"- {b}" for b in under_the_hood)
        parts.append("")
        parts.append("</details>")
    if include_tested:
        parts.append("")
        parts.append("**Tested.** ")
    return "\n".join(parts) + "\n"


def condense_play_changelog(
    bullets: list[str], plain_fn, limit: int = 500
) -> tuple[str, int, bool]:
    """Build Play Store plain-text changelog; return (text, raw_len, truncated)."""
    lines = ["• " + plain_fn(b) for b in bullets if b.strip()]
    full = ("\n".join(lines) + "\n") if lines else ""
    raw_len = len(full.rstrip("\n"))
    if raw_len <= limit:
        return full, raw_len, False
    # Build a clean <= limit char draft by picking bullets that fit.
    kept: list[str] = []
    cur = 0
    for line in lines:
        add = len(line) + (1 if kept else 0)
        if cur + add <= limit:
            kept.append(line)
            cur += add
        elif not kept:
            kept.append(line[: limit - 1].rstrip() + "…")
            break
    draft = ("\n".join(kept) + "\n") if kept else ""
    return draft, raw_len, True


def split_above_and_below_fold(text: str) -> tuple[str, str]:
    """Return (above_fold_text, inside_details_text)."""
    details_parts = [m.group(0) for m in DETAILS_BLOCK_RE.finditer(text)]
    above_fold = DETAILS_BLOCK_RE.sub("", text)
    return above_fold, "\n".join(details_parts)


def collect_notice_upstream_slugs(root: pathlib.Path) -> set[str]:
    slugs = {s.lower() for s in PORT_UPSTREAM_SLUGS}
    notice = root / "NOTICE"
    if notice.is_file():
        text = notice.read_text(encoding="utf-8", errors="replace")
        for m in GITHUB_REPO_URL_RE.finditer(text):
            slug = m.group(1).rstrip(".,);:")
            if not slug.lower().startswith("ramazankara/"):
                slugs.add(slug.lower())
    return slugs


def audit_port_credits(
    sources: dict[str, str], root: pathlib.Path
) -> list[dict[str, Any]]:
    """Detect leaked port credits across release notes texts."""
    upstream_slugs = collect_notice_upstream_slugs(root)
    token_re = re.compile(
        r"\b(?:" + "|".join(re.escape(tok) for tok in PORT_UPSTREAM_TOKENS) + r")\b",
        re.IGNORECASE,
    )
    findings: list[dict[str, Any]] = []
    seen: set[tuple[str, int, str]] = set()

    for source_name, text in sources.items():
        if not text:
            continue
        for lineno, line in enumerate(text.splitlines(), 1):
            stripped = line.strip()
            if not stripped:
                continue
            for m in PORT_ATTRIBUTION_PHRASE_RE.finditer(line):
                key = (source_name, lineno, m.group(0).lower())
                if key not in seen:
                    seen.add(key)
                    findings.append({
                        "source": source_name,
                        "line": lineno,
                        "match": m.group(0),
                        "reason": "port attribution phrasing in release notes",
                        "excerpt": stripped[:180],
                    })
            for m in token_re.finditer(line):
                key = (source_name, lineno, m.group(0).lower())
                if key not in seen:
                    seen.add(key)
                    findings.append({
                        "source": source_name,
                        "line": lineno,
                        "match": m.group(0),
                        "reason": "upstream port project/author name in release notes",
                        "excerpt": stripped[:180],
                    })
            lowered = line.lower()
            for slug in sorted(upstream_slugs):
                if slug in lowered:
                    key = (source_name, lineno, slug)
                    if key not in seen:
                        seen.add(key)
                        findings.append({
                            "source": source_name,
                            "line": lineno,
                            "match": slug,
                            "reason": "upstream repository slug from NOTICE in release notes",
                            "excerpt": stripped[:180],
                        })
    return findings


def is_maintainer_author(login: str | None, name: str | None, email: str | None = None) -> bool:
    if login and login.strip().lower() == MAINTAINER_LOGIN:
        return True
    if name and name.strip().lower().replace(" ", "") == MAINTAINER_LOGIN:
        return True
    if email and email.strip().lower() == "mail@r-kara.de":
        return True
    return False


def is_bot_author(login: str | None, name: str | None) -> bool:
    for val in (login, name):
        if val and (val.strip().lower() in BOT_LOGINS or val.strip().lower().endswith("[bot]")):
            return True
    return False


def fetch_merged_prs_via_gh(
    root: pathlib.Path,
    commit_shas: set[str],
    pr_numbers_in_range: set[int],
    prev_tag_iso: str | None,
) -> tuple[bool, list[dict[str, Any]], str | None]:
    """Query merged PRs via `gh pr list` and filter to those in the release range."""
    try:
        res = run_cmd(
            [
                "gh",
                "pr",
                "list",
                "-R",
                REPO_SLUG,
                "--state",
                "merged",
                "--limit",
                "200",
                "--json",
                "number,title,author,mergedAt,mergeCommit",
            ],
            cwd=root,
            timeout=30,
        )
    except FileNotFoundError:
        return False, [], "gh CLI not found"
    except subprocess.TimeoutExpired:
        return False, [], "gh pr list timed out"

    if res.returncode != 0:
        return False, [], (res.stderr.strip() or f"gh pr list exited {res.returncode}")

    try:
        raw_prs = json.loads(res.stdout or "[]")
    except json.JSONDecodeError as exc:
        return False, [], f"invalid JSON from gh pr list: {exc}"

    matched: list[dict[str, Any]] = []
    for pr in raw_prs:
        number = pr.get("number")
        merge_oid = (pr.get("mergeCommit") or {}).get("oid")
        merged_at = pr.get("mergedAt") or ""
        in_range = False
        if merge_oid and merge_oid in commit_shas:
            in_range = True
        elif number in pr_numbers_in_range:
            in_range = True
        elif prev_tag_iso and merged_at and merged_at > prev_tag_iso and not commit_shas:
            in_range = True
        if not in_range:
            continue
        author = pr.get("author") or {}
        login = author.get("login") or ""
        name = author.get("name") or login
        matched.append({
            "number": int(number),
            "title": pr.get("title") or "",
            "author_login": login,
            "author_name": name,
            "merged_at": merged_at,
            "merge_commit": merge_oid or "",
            "is_external": not is_maintainer_author(login, name) and not is_bot_author(login, name),
            "source": "gh",
        })
    matched.sort(key=lambda item: item["number"])
    return True, matched, None


def infer_merged_prs_from_commits(commits: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Fallback when `gh` is unavailable: detect PR references in commit range."""
    # Map non-maintainer commits by email/name and PR numbers in subjects.
    external_authors: list[tuple[str, str]] = []
    for c in commits:
        if not is_maintainer_author(None, c["author_name"], c["author_email"]) and not is_bot_author(
            None, c["author_name"]
        ):
            external_authors.append((c["author_name"], c["author_email"]))

    prs: dict[int, dict[str, Any]] = {}
    for c in commits:
        m = re.search(r"\(#(\d+)\)\s*$", c["subject"])
        if not m:
            m = re.search(r"Merge pull request #(\d+) from ([^/\s]+)/", c["subject"])
            if not m:
                continue
        num = int(m.group(1))
        login = m.group(2) if m.lastindex and m.lastindex >= 2 else ""
        author_name = c["author_name"]
        author_email = c["author_email"]
        if login:
            # GitHub merge commits are authored by the merger; judge PR authorship by the fork owner login.
            is_ext = not is_maintainer_author(login, None, None)
            if is_ext:
                author_name = login
        else:
            is_ext = not is_maintainer_author(None, author_name, author_email)
        if not is_ext and external_authors and re.search(r"\(#\d+\)\s*$", c["subject"]):
            # Squash/cherry-pick merge commits by maintainer may carry the contributor's commit nearby.
            # Keep track only if commit author itself is external or Co-authored-by is external.
            for line in c.get("body", "").splitlines():
                cm = re.match(r"(?i)^Co-authored-by:\s*([^<]+?)\s*<([^>]+)>", line.strip())
                if cm and not is_maintainer_author(None, cm.group(1), cm.group(2)):
                    author_name = cm.group(1).strip()
                    author_email = cm.group(2).strip()
                    is_ext = True
                    break
        if is_bot_author(login or None, author_name):
            is_ext = False
        prs[num] = {
            "number": num,
            "title": c["subject"],
            "author_login": login,
            "author_name": author_name,
            "merged_at": c["date"],
            "merge_commit": c["sha"],
            "is_external": is_ext,
            "source": "git",
        }
    return sorted(prs.values(), key=lambda item: item["number"])


def audit_contributor_credits(
    merged_prs: list[dict[str, Any]], combined_notes: str
) -> dict[str, Any]:
    """Audit that every external merged PR has `Thanks to **Name** (@login, #N).` above the fold."""
    above_fold, inside_details = split_above_and_below_fold(combined_notes)

    def find_credit(
        text: str, pr_number: int, login: str, expected_repo: str = "rubylight"
    ) -> bool:
        want_repo = expected_repo.lower()
        for m in THANKS_CREDIT_RE.finditer(text):
            c_login = m.group("login").lower()
            c_num = int(m.group("md_num") or m.group("url_num") or m.group("short_num"))
            c_repo = (
                m.group("md_repo") or m.group("url_repo") or m.group("short_repo") or ""
            ).lower()
            if c_num != pr_number:
                continue
            if c_repo and want_repo and c_repo != want_repo:
                continue
            if not login or c_login == login.lower():
                return True
        return False

    missing: list[dict[str, Any]] = []
    inside_only: list[dict[str, Any]] = []
    credited: list[dict[str, Any]] = []

    for pr in merged_prs:
        if not pr.get("is_external"):
            continue
        num = int(pr["number"])
        login = pr.get("author_login") or ""
        repo_name = str(pr.get("repo") or "rubylight").split("/")[-1]
        in_above = find_credit(above_fold, num, login, expected_repo=repo_name)
        in_details = find_credit(inside_details, num, login, expected_repo=repo_name)
        pr["credited_above_fold"] = in_above
        pr["credited_inside_details"] = in_details
        if in_above:
            credited.append(pr)
        elif in_details:
            inside_only.append({
                "number": num,
                "author_login": login,
                "author_name": pr.get("author_name") or login,
                "title": pr.get("title") or "",
                "reason": "contributor credit must be above the fold, never inside <details>",
            })
        else:
            expected_login = f"@{login}" if login else "@<login>"
            expected_name = pr.get("author_name") or login or "Name"
            missing.append({
                "number": num,
                "author_login": login,
                "author_name": expected_name,
                "title": pr.get("title") or "",
                "expected": f"Thanks to **{expected_name}** ({expected_login}, #{num}).",
            })

    return {
        "external_pr_count": sum(1 for pr in merged_prs if pr.get("is_external")),
        "credited_above_fold": [pr["number"] for pr in credited],
        "missing": missing,
        "inside_details": inside_only,
        "ok": not missing and not inside_only,
    }


def classify_area(path: str) -> str:
    p = path.replace("\\", "/")
    if p.startswith("rust/core/"):
        return "core"
    if p.startswith("rust/windows/"):
        return "windows"
    if p.startswith("rust/host/"):
        return "host"
    if p.startswith("rust/service/"):
        return "service"
    if p.startswith("rust/setup/"):
        return "setup"
    if p.startswith("rust/drivers/"):
        return "drivers"
    if p.startswith("rust/web/"):
        return "web"
    if p.startswith("rust/release/"):
        return "release"
    if p.startswith("client/protocol/desktop"):
        return "client-desktop"
    if p.startswith("client/protocol/"):
        return "client-protocol"
    if p.startswith("client/app/") or p.startswith("client/fastlane/"):
        return "client-android"
    if p.startswith("client/.github/workflows/") or p.startswith(".github/workflows/"):
        return "ci"
    if p.startswith("client/"):
        return "client-other"
    if p.startswith("tools/"):
        return "tools"
    if p.startswith("docs/") or p.endswith(".md"):
        return "docs"
    return "other"


def collect_git_range(
    root: pathlib.Path, prev_tag: str | None
) -> tuple[str, str | None, list[dict[str, Any]]]:
    """Return (head_sha, prev_tag_iso, commits) for prev_tag..HEAD."""
    _, head_out, _ = git_stdout(root, "rev-parse", "HEAD")
    head_sha = head_out.strip()
    prev_tag_iso: str | None = None
    if prev_tag:
        rc, iso_out, _ = git_stdout(root, "show", "-s", "--format=%cI", prev_tag)
        if rc == 0:
            prev_tag_iso = iso_out.strip()
    rev_spec = f"{prev_tag}..HEAD" if prev_tag else "HEAD"
    rc, raw, _ = git_stdout(
        root,
        "log",
        rev_spec,
        "--format=@@COMMIT@@%H%x1f%h%x1f%an%x1f%ae%x1f%cI%x1f%s%x1f%b%x1e",
        "--name-only",
    )
    if rc != 0:
        return head_sha, prev_tag_iso, []

    commits: list[dict[str, Any]] = []
    chunks = raw.split("@@COMMIT@@")
    for chunk in chunks:
        if not chunk.strip():
            continue
        header_part, _, files_part = chunk.partition("\x1e")
        fields = header_part.split("\x1f")
        if len(fields) < 7:
            continue
        sha, short_sha, aname, aemail, date_iso, subject, body = fields[:7]
        files = [f.strip() for f in files_part.splitlines() if f.strip()]
        areas = sorted({classify_area(f) for f in files})
        text_blob = f"{subject}\n{body}"
        pr_nums = sorted({
            int(m.group(1) or m.group(2))
            for m in re.finditer(r"(?:\(#(\d+)\)|Merge pull request #(\d+))", text_blob)
            if (m.group(1) or m.group(2))
        })
        issue_refs = extract_issue_refs(text_blob)
        commits.append({
            "sha": sha.strip(),
            "short_sha": short_sha.strip(),
            "author_name": aname.strip(),
            "author_email": aemail.strip(),
            "date": date_iso.strip(),
            "subject": subject.strip(),
            "body": body.strip(),
            "files": files,
            "areas": areas,
            "pr_numbers": pr_nums,
            "issue_refs": issue_refs,
        })
    return head_sha, prev_tag_iso, commits


def extract_issue_refs(text: str) -> list[dict[str, Any]]:
    refs: dict[tuple[str, int], dict[str, Any]] = {}
    for m in ISSUE_URL_RE.finditer(text):
        repo = "nightjar" if m.group(1).lower() == "nightjar" else "Rubylight"
        num = int(m.group(2))
        refs[(repo, num)] = {"repo": repo, "number": num}
    for m in NIGHTJAR_ISSUE_RE.finditer(text):
        num = int(m.group(1))
        refs[("nightjar", num)] = {"repo": "nightjar", "number": num}
    # Scrub nightjar#N and URLs so we don't double-count as Rubylight#N.
    scrubbed = ISSUE_URL_RE.sub("", text)
    scrubbed = NIGHTJAR_ISSUE_RE.sub("", scrubbed)
    for m in RUBYLIGHT_ISSUE_RE.finditer(scrubbed):
        num = int(m.group(1))
        refs.setdefault(("Rubylight", num), {"repo": "Rubylight", "number": num})
    return sorted(refs.values(), key=lambda r: (r["repo"], r["number"]))


def build_review_packet(
    *,
    version: str,
    prev_tag: str | None,
    head_sha: str,
    commits: list[dict[str, Any]],
    merged_prs: list[dict[str, Any]],
    service_input_files: set[str],
    combined_notes: str,
    has_host_notes: bool,
    has_nightjar_notes: bool,
) -> dict[str, Any]:
    touched_areas: dict[str, set[str]] = {}
    all_files: set[str] = set()
    issue_map: dict[tuple[str, int], set[str]] = {}
    confirmed_pr_numbers = {
        int(pr["number"]) for pr in merged_prs if pr.get("source") == "gh"
    }

    for c in commits:
        for f in c["files"]:
            all_files.add(f)
            touched_areas.setdefault(classify_area(f), set()).add(f)
        for ref in c["issue_refs"]:
            key = (ref["repo"], int(ref["number"]))
            # Skip confirmed Rubylight PR numbers when they only appeared as the commit's (#PR) suffix.
            if key[0] == "Rubylight" and key[1] in confirmed_pr_numbers and not FIXES_KEYWORD_RE.search(
                f"{c['subject']}\n{c['body']}"
            ):
                continue
            issue_map.setdefault(key, set()).add(c["short_sha"])

    for ref in extract_issue_refs(combined_notes):
        key = (ref["repo"], int(ref["number"]))
        if key[0] == "Rubylight" and key[1] in confirmed_pr_numbers:
            continue
        issue_map.setdefault(key, set()).add("release-notes")

    risk_flags: list[dict[str, str]] = []
    if all_files & service_input_files:
        risk_flags.append({
            "code": "service_inputs_changed",
            "severity": "high",
            "detail": "Files compiled into butterpollo-service.exe changed; verify rust/service/Cargo.toml version and inputs.txt.",
        })
    if any(f.startswith("client/protocol/core/") for f in all_files):
        risk_flags.append({
            "code": "protocol_changed",
            "severity": "high",
            "detail": "Shared wire protocol crates changed; confirm host/Nightjar compatibility and capability gating.",
        })
    if any(f.startswith("rust/drivers/") for f in all_files):
        risk_flags.append({
            "code": "drivers_changed",
            "severity": "high",
            "detail": "Windows driver sources changed; verify driver signing and installer repair paths.",
        })
    if any(
        f in {
            ".github/workflows/rust-windows.yml",
            "client/.github/workflows/release.yml",
            "client/app/build.gradle",
        }
        or f.startswith("rust/release/sign")
        for f in all_files
    ):
        risk_flags.append({
            "code": "release_or_signing_changed",
            "severity": "medium",
            "detail": "Release workflow, signing script, or Android build.gradle changed; verify signing invariants.",
        })
    if any(f.endswith("settings.toml") for f in all_files):
        risk_flags.append({
            "code": "settings_schema_changed",
            "severity": "medium",
            "detail": "Settings schema changed; confirm generated artifacts and migrations.",
        })
    if any(
        f.startswith("rust/core/crypto/")
        or "/pairing" in f
        or "/auth.rs" in f
        or f == "rust/host/web/src/web.rs"
        for f in all_files
    ):
        risk_flags.append({
            "code": "security_or_auth_changed",
            "severity": "high",
            "detail": "Crypto, pairing, or console auth files changed; audit security invariants.",
        })
    if len(commits) > 50:
        risk_flags.append({
            "code": "large_release_range",
            "severity": "info",
            "detail": f"{len(commits)} commits since {prev_tag or 'initial'}; verify 3-tier changelog summarizes key changes cleanly.",
        })
    host_areas = {"core", "windows", "host", "service", "setup", "drivers", "web"}
    client_areas = {"client-android", "client-protocol", "client-desktop", "client-other"}
    if (set(touched_areas) & host_areas) and not has_host_notes:
        risk_flags.append({
            "code": "missing_host_notes",
            "severity": "medium",
            "detail": "Host code changed in range but no host release notes were found.",
        })
    if (set(touched_areas) & client_areas) and not has_nightjar_notes:
        risk_flags.append({
            "code": "missing_nightjar_notes",
            "severity": "medium",
            "detail": "Nightjar client code changed in range but no Nightjar release notes were found.",
        })

    referenced_issues = [
        {
            "repo": repo,
            "number": number,
            "url": f"https://github.com/RamazanKara/{repo}/issues/{number}",
            "referenced_by": sorted(sources),
        }
        for (repo, number), sources in sorted(issue_map.items())
    ]

    return {
        "schema_version": 1,
        "generated_at": utc_now(),
        "version": version,
        "range": f"{prev_tag}..HEAD" if prev_tag else "HEAD",
        "prev_tag": prev_tag,
        "head_sha": head_sha,
        "commit_count": len(commits),
        "touched_areas": {
            area: {"file_count": len(files), "files": sorted(files)}
            for area, files in sorted(touched_areas.items())
        },
        "risk_flags": risk_flags,
        "merged_prs": merged_prs,
        "referenced_issues": referenced_issues,
        "commits": [
            {
                "sha": c["sha"],
                "short_sha": c["short_sha"],
                "author_name": c["author_name"],
                "date": c["date"],
                "subject": c["subject"],
                "areas": c["areas"],
                "file_count": len(c["files"]),
            }
            for c in commits
        ],
    }


def static_gate_specs() -> list[tuple[str, list[str]]]:
    py = sys.executable
    return [
        ("i18n", [py, "tools/i18n.py", "check"]),
        ("arch_check", [py, "tools/arch_check.py"]),
        ("code_map", [py, "tools/code_map.py", "check"]),
        ("generated_docs", [py, "tools/generated_docs.py", "--check"]),
        ("generate_settings", [py, "client/scripts/generate-settings.py", "--check"]),
        ("design_tokens", [py, "client/scripts/gen_design_tokens.py", "--check"]),
        ("git_diff_check", ["git", "diff", "--check"]),
    ]


def run_static_gates(root: pathlib.Path) -> list[dict[str, Any]]:
    results: list[dict[str, Any]] = []
    for name, cmd in static_gate_specs():
        start = time.monotonic()
        try:
            proc = run_cmd(cmd, cwd=root, timeout=300)
            combined = "\n".join(
                part for part in (proc.stdout.strip(), proc.stderr.strip()) if part
            )
            tail_lines = combined.splitlines()[-25:]
            results.append({
                "name": name,
                "command": cmd,
                "ok": proc.returncode == 0,
                "returncode": proc.returncode,
                "duration_s": round(time.monotonic() - start, 2),
                "output_tail": tail_lines if proc.returncode != 0 else tail_lines[-3:],
            })
        except (OSError, subprocess.TimeoutExpired) as exc:
            results.append({
                "name": name,
                "command": cmd,
                "ok": False,
                "returncode": -1,
                "duration_s": round(time.monotonic() - start, 2),
                "output_tail": [str(exc)],
            })
    return results


def load_manifest(path: pathlib.Path, version: str) -> dict[str, Any]:
    if path.is_file():
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
            if data.get("version") == version:
                return data
        except (OSError, json.JSONDecodeError):
            pass
    return {
        "schema_version": 1,
        "version": version,
        "tag": f"v{version}",
        "started_at": utc_now(),
        "updated_at": utc_now(),
        "steps": {
            "service_inputs": {},
            "host_bump": {},
            "nightjar_bump": {},
            "notes": {},
            "audit": {},
            "gates": {},
        },
    }


def save_manifest(path: pathlib.Path, manifest: dict[str, Any]) -> None:
    manifest["updated_at"] = utc_now()
    atomic_write_text(path, json.dumps(manifest, indent=2, ensure_ascii=False) + "\n")


def run_release_prep(
    *,
    root: pathlib.Path,
    version: str,
    nightjar_code: int | None = None,
    manifest_path: pathlib.Path | None = None,
    prev_tag_override: str | None = None,
    changelog_en: pathlib.Path | None = None,
    skip_gates: bool = False,
    dry_run: bool = False,
    audit_only: bool = False,
    no_gh: bool = False,
    pr_fetcher=None,
    gate_runner=None,
) -> dict[str, Any]:
    version = normalize_version(version)
    tag = f"v{version}"
    mutate = not dry_run and not audit_only
    m_path = manifest_path or default_manifest_path(version)
    m_dir = m_path.parent
    review_packet_path = m_dir / "review-packet.json"
    host_draft_path = m_dir / "host-changelog-draft.md"
    nightjar_draft_path = m_dir / "nightjar-changelog-draft.md"
    nightjar_whats_new_path = m_dir / "nightjar-whats-new.md"

    manifest = load_manifest(m_path, version)
    steps = manifest.setdefault("steps", {})
    errors: list[str] = []
    warnings: list[str] = []

    # ------------------------------------------------------------------
    # Step (a): Check rust/release/service_inputs.py invariant
    # ------------------------------------------------------------------
    service_inputs_mod = load_module(
        "rubylight_service_inputs", root / "rust/release/service_inputs.py"
    )
    svc_problems = service_inputs_mod.problems(root)
    svc_version = service_inputs_mod.version(root)
    svc_digest = service_inputs_mod.digest(root)
    svc_files = set(service_inputs_mod.files(root))
    steps["service_inputs"] = {
        "ok": not svc_problems,
        "service_version": svc_version,
        "digest": svc_digest,
        "problems": svc_problems,
    }
    for problem in svc_problems:
        errors.append(f"service_inputs: {problem}")

    # ------------------------------------------------------------------
    # Collect current notes state BEFORE bump.py consumes fragments
    # ------------------------------------------------------------------
    fragments_mod = load_module(
        "rubylight_fragments", root / "rust/release/fragments.py"
    )
    nightjar_notes_mod = load_module(
        "rubylight_nightjar_notes", root / "tools/nightjar_notes.py"
    )

    notes_step = steps.setdefault("notes", {})
    host_bump_step = steps.setdefault("host_bump", {})
    nightjar_bump_step = steps.setdefault("nightjar_bump", {})

    host_notes_path = root / "rust/RELEASE_NOTES.md"
    host_notes_before = host_notes_path.read_text(encoding="utf-8")
    unreleased_bullets = extract_unreleased_bullets(host_notes_before)
    host_frag_bullets_raw, host_frag_files = fragments_mod.read(
        root / fragments_mod.NOTES_D
    )
    host_frag_bullets = split_markdown_bullets("\n".join(host_frag_bullets_raw))
    host_frag_names = [p.name for p in host_frag_files]

    if unreleased_bullets or host_frag_bullets:
        captured_host_bullets = list(unreleased_bullets) + list(host_frag_bullets)
        if not host_bump_step.get("captured_bullets"):
            host_bump_step["captured_bullets"] = captured_host_bullets
    else:
        captured_host_bullets = list(host_bump_step.get("captured_bullets") or [])

    nj_bullets_raw, nj_frag_files = nightjar_notes_mod.read(
        root / nightjar_notes_mod.NOTES_D
    )
    nj_frag_names = [p.name for p in nj_frag_files]
    if nj_frag_files:
        nj_en_bullets = list(nj_bullets_raw.get("en", []))
        nj_desktop_bullets = list(nj_bullets_raw.get("desktop", []))
        notes_step["captured_nightjar_en"] = nj_en_bullets
        notes_step["captured_nightjar_desktop"] = nj_desktop_bullets
        notes_step["captured_nightjar_fragments"] = nj_frag_names
    else:
        nj_en_bullets = list(notes_step.get("captured_nightjar_en") or [])
        nj_desktop_bullets = list(notes_step.get("captured_nightjar_desktop") or [])

    # ------------------------------------------------------------------
    # Validate release bump / notes inputs BEFORE Step (b1) mutates files
    # ------------------------------------------------------------------
    cur_nj_ver, cur_nj_code = read_gradle_version(root)
    if nightjar_code is not None:
        if nightjar_code <= 0:
            errors.append(f"invalid --nightjar-code {nightjar_code}; must be positive")
        target_nj_code = nightjar_code
        if nightjar_code < cur_nj_code:
            warnings.append(
                f"--nightjar-code {nightjar_code} is lower than current versionCode {cur_nj_code}"
            )
    elif (
        nightjar_bump_step.get("done")
        and nightjar_bump_step.get("to_version") == version
        and nightjar_bump_step.get("to_code") == cur_nj_code
    ):
        target_nj_code = cur_nj_code
    elif cur_nj_ver == version:
        target_nj_code = cur_nj_code
    else:
        target_nj_code = cur_nj_code + 1

    changelog_en_text: str | None = None
    if changelog_en is not None:
        if not changelog_en.is_file():
            errors.append(f"--changelog-en file not found: {changelog_en}")
        else:
            changelog_en_text = (
                changelog_en.read_text(encoding="utf-8").replace("\r\n", "\n").strip("\n")
                + "\n"
            )

    # ------------------------------------------------------------------
    # Step (b1): Host bump via rust/release/bump.py (idempotent)
    # ------------------------------------------------------------------
    current_host_ver = read_cargo_version(root)
    existing_section_before = extract_release_section(host_notes_before, version)
    if current_host_ver == version and (
        host_bump_step.get("done") or existing_section_before is not None
    ):
        host_bump_step.update({
            "done": True,
            "status": "skipped_already_bumped",
            "from_version": host_bump_step.get("from_version", current_host_ver),
            "to_version": version,
        })
        if host_frag_names:
            warnings.append(
                f"Cargo.toml is already at {version} but unconsumed fragments remain in "
                f"rust/release/notes.d: {', '.join(host_frag_names)}"
            )
    elif current_host_ver == version:
        host_bump_step.update({
            "done": True,
            "status": "already_at_version",
            "from_version": current_host_ver,
            "to_version": version,
        })
    elif not mutate:
        host_bump_step.update({
            "done": bool(host_bump_step.get("done")),
            "status": "would_bump" if dry_run else "audit_only_skipped",
            "from_version": current_host_ver,
            "to_version": version,
            "fragments_pending": host_frag_names,
        })
    elif errors:
        host_bump_step.update({
            "done": bool(host_bump_step.get("done")),
            "status": "blocked_by_prior_errors",
            "from_version": current_host_ver,
            "to_version": version,
            "fragments_pending": host_frag_names,
        })
    else:
        bump_proc = run_cmd(
            [sys.executable, str(root / "rust/release/bump.py"), version],
            cwd=root,
        )
        if bump_proc.returncode != 0:
            err = (bump_proc.stderr or bump_proc.stdout).strip()
            host_bump_step.update({
                "done": False,
                "status": "failed",
                "from_version": current_host_ver,
                "to_version": version,
                "error": err,
            })
            errors.append(f"bump.py failed: {err}")
        else:
            host_bump_step.update({
                "done": True,
                "status": "bumped",
                "from_version": current_host_ver,
                "to_version": version,
                "fragments_consumed": host_frag_names,
                "stdout": bump_proc.stdout.strip(),
            })
            save_manifest(m_path, manifest)

    # ------------------------------------------------------------------
    # Step (b2): Atomic Nightjar client/app/build.gradle bump (idempotent)
    # ------------------------------------------------------------------
    if cur_nj_ver == version and cur_nj_code == target_nj_code:
        nightjar_bump_step.update({
            "done": True,
            "status": "skipped_already_bumped",
            "from_version": nightjar_bump_step.get("from_version", cur_nj_ver),
            "to_version": version,
            "from_code": nightjar_bump_step.get("from_code", cur_nj_code),
            "to_code": target_nj_code,
        })
    elif not mutate:
        nightjar_bump_step.update({
            "done": bool(nightjar_bump_step.get("done")),
            "status": "would_bump" if dry_run else "audit_only_skipped",
            "from_version": cur_nj_ver,
            "to_version": version,
            "from_code": cur_nj_code,
            "to_code": target_nj_code,
        })
    elif errors:
        nightjar_bump_step.update({
            "done": bool(nightjar_bump_step.get("done")),
            "status": "blocked_by_prior_errors",
            "from_version": cur_nj_ver,
            "to_version": version,
            "from_code": cur_nj_code,
            "to_code": target_nj_code,
        })
    else:
        changed = write_gradle_version(root, version, target_nj_code)
        nightjar_bump_step.update({
            "done": True,
            "status": "bumped" if changed else "skipped_already_bumped",
            "from_version": cur_nj_ver,
            "to_version": version,
            "from_code": cur_nj_code,
            "to_code": target_nj_code,
        })
        save_manifest(m_path, manifest)

    # ------------------------------------------------------------------
    # Step (c): Assemble 3-tier changelog drafts + 500-char Play changelog
    # ------------------------------------------------------------------
    host_notes_after = host_notes_path.read_text(encoding="utf-8")
    host_section_now = extract_release_section(host_notes_after, version)
    host_section_populated = (
        host_section_now is not None and host_section_now.strip() not in ("", "-")
    )

    if host_section_populated and (
        "#### " in host_section_now or "<details" in host_section_now
    ):
        host_draft_text = host_section_now + "\n"
        host_notes_source = "rust/RELEASE_NOTES.md"
    else:
        bullets_for_host = (
            split_markdown_bullets(host_section_now)
            if host_section_populated
            else captured_host_bullets
        )
        host_draft_text = (
            build_three_tier_draft(
                bullets_for_host, version, product="Rubylight", heading_level=4
            )
            if bullets_for_host
            else ""
        )
        host_notes_source = (
            "rust/RELEASE_NOTES.md"
            if host_section_populated
            else ("notes.d/manifest" if bullets_for_host else "none")
        )

    if host_draft_text and not dry_run:
        atomic_write_text(host_draft_path, host_draft_text)

    # Nightjar notes & Play Store changelog (<= 500 chars)
    play_changelog_rel = nightjar_notes_mod.CHANGELOGS.format(
        locale="en-US", code=target_nj_code
    )
    play_changelog_path = root / play_changelog_rel
    play_limit = nightjar_notes_mod.PLAY_LIMIT
    all_nj_bullets = nj_en_bullets + nj_desktop_bullets
    nightjar_draft_text = (
        build_three_tier_draft(
            all_nj_bullets,
            version,
            product="Nightjar",
            heading_level=2,
            include_tested=True,
        )
        if all_nj_bullets
        else ""
    )
    if nightjar_draft_text and not dry_run:
        atomic_write_text(nightjar_draft_path, nightjar_draft_text)

    play_text = ""
    play_raw_chars = 0
    play_over_limit = False
    nj_notes_status = "no_fragments"

    if changelog_en_text is not None:
        play_text = changelog_en_text
        play_raw_chars = len(play_text.rstrip("\n"))
        play_over_limit = play_raw_chars > play_limit
    elif nj_en_bullets:
        play_text, play_raw_chars, play_over_limit = condense_play_changelog(
            nj_en_bullets, nightjar_notes_mod.plain, limit=play_limit
        )
    elif play_changelog_path.is_file():
        play_text = play_changelog_path.read_text(encoding="utf-8").replace("\r\n", "\n")
        play_raw_chars = len(play_text.rstrip("\n"))
        play_over_limit = play_raw_chars > play_limit

    if nj_frag_files:
        if play_over_limit:
            nj_notes_status = "play_changelog_over_limit"
            errors.append(
                f"Nightjar Play Store changelog would be {play_raw_chars} characters "
                f"(limit {play_limit}); write a concise changelog and re-run with --changelog-en <file>"
            )
            if not dry_run:
                atomic_write_text(m_dir / "play-changelog-en-draft.txt", play_text)
        elif not mutate:
            nj_notes_status = "would_assemble" if dry_run else "audit_only_pending"
        elif errors:
            nj_notes_status = "blocked_by_prior_errors"
        else:
            nj_cmd = [
                sys.executable,
                str(root / "tools/nightjar_notes.py"),
                "--out",
                str(nightjar_whats_new_path),
                "--version-code",
                str(target_nj_code),
            ]
            if changelog_en is not None:
                nj_cmd += ["--changelog-en", str(changelog_en)]
            if notes_step.get("nightjar_consumed") and notes_step.get(
                "play_changelog_code"
            ) == target_nj_code:
                nj_cmd.append("--force")
            nightjar_whats_new_path.parent.mkdir(parents=True, exist_ok=True)
            nj_proc = run_cmd(nj_cmd, cwd=root)
            if nj_proc.returncode != 0:
                err = (nj_proc.stderr or nj_proc.stdout).strip()
                nj_notes_status = "failed"
                errors.append(f"nightjar_notes.py failed: {err}")
            else:
                nj_notes_status = "assembled"
                notes_step["nightjar_consumed"] = True
                notes_step["play_changelog_code"] = target_nj_code
                save_manifest(m_path, manifest)
    elif notes_step.get("nightjar_consumed"):
        nj_notes_status = "skipped_already_assembled"
    elif play_changelog_path.is_file():
        nj_notes_status = "existing_changelog"
        if play_over_limit:
            errors.append(
                f"{play_changelog_rel} is {play_raw_chars} characters, over Google Play's {play_limit} limit"
            )

    notes_step.update({
        "host_source": host_notes_source,
        "host_draft_path": str(host_draft_path) if host_draft_text else None,
        "nightjar_status": nj_notes_status,
        "nightjar_draft_path": str(nightjar_draft_path) if nightjar_draft_text else None,
        "nightjar_whats_new_path": (
            str(nightjar_whats_new_path) if nightjar_whats_new_path.is_file() else None
        ),
        "play_changelog_path": play_changelog_rel,
        "play_changelog_chars": play_raw_chars,
        "play_changelog_limit": play_limit,
        "play_changelog_ok": not play_over_limit,
    })

    # ------------------------------------------------------------------
    # Step (d): Git range, merged PRs, contributor/port audits, review packet
    # ------------------------------------------------------------------
    prev_tag = find_prev_tag(root, version, override=prev_tag_override)
    head_sha, prev_tag_iso, commits = collect_git_range(root, prev_tag)
    commit_shas = {c["sha"] for c in commits}
    pr_nums_in_range = {n for c in commits for n in c["pr_numbers"]}

    gh_used = False
    gh_note: str | None = None
    if pr_fetcher is not None:
        gh_used, merged_prs, gh_note = pr_fetcher(
            root, commit_shas, pr_nums_in_range, prev_tag_iso
        )
    elif no_gh:
        merged_prs = infer_merged_prs_from_commits(commits)
        gh_note = "gh disabled (--no-gh); inferred merged PRs from git history"
    else:
        gh_used, merged_prs, gh_note = fetch_merged_prs_via_gh(
            root, commit_shas, pr_nums_in_range, prev_tag_iso
        )
        if not gh_used:
            merged_prs = infer_merged_prs_from_commits(commits)
            warnings.append(
                f"GitHub PR query unavailable ({gh_note}); fell back to git log heuristics"
            )

    notes_sources: dict[str, str] = {}
    credit_sources: dict[str, str] = {}
    if host_section_populated:
        notes_sources["rust/RELEASE_NOTES.md"] = host_section_now
        credit_sources["rust/RELEASE_NOTES.md"] = host_section_now
    elif host_draft_text:
        notes_sources["host-changelog-draft.md"] = host_draft_text
        credit_sources["host-changelog-draft.md"] = host_draft_text

    nightjar_release_notes_path = root / "client/RELEASE_NOTES.md"
    nightjar_section_now = ""
    if nightjar_release_notes_path.is_file():
        nj_rn_text = nightjar_release_notes_path.read_text(encoding="utf-8").replace("\r\n", "\n")
        extractor_path = root / "client/scripts/extract_release_notes.py"
        if extractor_path.is_file():
            extractor_mod = load_module("rubylight_extract_release_notes", extractor_path)
            nightjar_section_now = extractor_mod.extract_section(nj_rn_text, version) or ""
        else:
            nj_sec_match = re.search(
                rf"(?ms)^## (?:New in )?{re.escape(version)}[ \t]*\n(.*?)(?={NIGHTJAR_VERSION_BOUNDARY_RE}|\Z)",
                nj_rn_text,
            )
            if nj_sec_match:
                candidate = nj_sec_match.group(1).strip()
                if candidate and candidate != "-":
                    nightjar_section_now = candidate

    if nightjar_section_now:
        # Finalized Nightjar release notes supersede scratch drafts for contributor auditing.
        notes_sources["client/RELEASE_NOTES.md"] = nightjar_section_now
        credit_sources["client/RELEASE_NOTES.md"] = nightjar_section_now
    else:
        if nightjar_draft_text:
            notes_sources["nightjar-changelog-draft.md"] = nightjar_draft_text
            credit_sources["nightjar-changelog-draft.md"] = nightjar_draft_text
        if nightjar_whats_new_path.is_file():
            whats_new = nightjar_whats_new_path.read_text(encoding="utf-8")
            notes_sources["nightjar-whats-new.md"] = whats_new
            credit_sources["nightjar-whats-new.md"] = whats_new
    if play_text:
        notes_sources[play_changelog_rel] = play_text
        if not nightjar_section_now and not nightjar_draft_text and not nightjar_whats_new_path.is_file():
            credit_sources[play_changelog_rel] = play_text

    combined_notes = "\n\n".join(credit_sources.values())
    contributor_audit = audit_contributor_credits(merged_prs, combined_notes)
    if contributor_audit["missing"]:
        for item in contributor_audit["missing"]:
            errors.append(
                f"missing contributor credit for PR #{item['number']} (@{item['author_login'] or '?'}): "
                f"add `{item['expected']}` above the fold"
            )
    if contributor_audit["inside_details"]:
        for item in contributor_audit["inside_details"]:
            errors.append(
                f"contributor credit for PR #{item['number']} (@{item['author_login'] or '?'}) "
                f"is inside <details>; move it above the fold"
            )

    port_credit_leaks = audit_port_credits(notes_sources, root)
    if port_credit_leaks:
        for leak in port_credit_leaks:
            errors.append(
                f"port credit leak in {leak['source']}:{leak['line']} ({leak['match']!r}): {leak['reason']}"
            )

    steps["audit"] = {
        "gh_used": gh_used,
        "gh_note": gh_note,
        "contributor_credits": contributor_audit,
        "port_credit_leaks": port_credit_leaks,
        "ok": contributor_audit["ok"] and not port_credit_leaks,
    }

    review_packet = build_review_packet(
        version=version,
        prev_tag=prev_tag,
        head_sha=head_sha,
        commits=commits,
        merged_prs=merged_prs,
        service_input_files=svc_files,
        combined_notes=combined_notes,
        has_host_notes=bool(host_section_populated or captured_host_bullets),
        has_nightjar_notes=bool(
            nightjar_section_now or all_nj_bullets or play_changelog_path.is_file()
        ),
    )
    if not dry_run:
        atomic_write_text(
            review_packet_path,
            json.dumps(review_packet, indent=2, ensure_ascii=False) + "\n",
        )

    # ------------------------------------------------------------------
    # Step (e): Local static/verification gates
    # ------------------------------------------------------------------
    if skip_gates:
        gate_results: list[dict[str, Any]] = []
        gates_ok = True
        steps["gates"] = {"skipped": True, "ok": True, "results": []}
    else:
        runner = gate_runner or run_static_gates
        gate_results = runner(root)
        gates_ok = all(g["ok"] for g in gate_results)
        steps["gates"] = {
            "skipped": False,
            "ok": gates_ok,
            "results": gate_results,
        }
        for g in gate_results:
            if not g["ok"]:
                errors.append(f"gate {g['name']} failed (rc={g['returncode']})")

    manifest["prev_tag"] = prev_tag
    manifest["head_sha"] = head_sha
    manifest["review_packet_path"] = str(review_packet_path)

    if not dry_run:
        save_manifest(m_path, manifest)

    ok = not errors
    return {
        "ok": ok,
        "version": version,
        "tag": tag,
        "prev_tag": prev_tag,
        "head_sha": head_sha,
        "dry_run": dry_run,
        "audit_only": audit_only,
        "manifest_path": str(m_path),
        "review_packet_path": str(review_packet_path) if not dry_run else None,
        "steps": steps,
        "review_summary": {
            "range": review_packet["range"],
            "commit_count": review_packet["commit_count"],
            "touched_areas": sorted(review_packet["touched_areas"].keys()),
            "risk_flags": review_packet["risk_flags"],
            "merged_pr_count": len(merged_prs),
            "referenced_issue_count": len(review_packet["referenced_issues"]),
            "referenced_issues": review_packet["referenced_issues"],
        },
        "warnings": warnings,
        "errors": errors,
    }


def format_human_summary(result: dict[str, Any]) -> str:
    lines: list[str] = []
    mode = "DRY-RUN" if result["dry_run"] else ("AUDIT-ONLY" if result["audit_only"] else "PREP")
    status = "OK" if result["ok"] else "FAILED"
    lines.append(
        f"release_prep [{mode}] {result['version']} ({result['tag']}) — {status}"
    )
    lines.append(
        f"  range: {result['review_summary']['range']} "
        f"({result['review_summary']['commit_count']} commits, "
        f"{result['review_summary']['merged_pr_count']} merged PRs, "
        f"{result['review_summary']['referenced_issue_count']} referenced issues)"
    )
    steps = result["steps"]
    svc = steps["service_inputs"]
    lines.append(
        f"  service_inputs: {'ok' if svc['ok'] else 'FAILED'} "
        f"(v{svc['service_version']})"
    )
    hb = steps["host_bump"]
    lines.append(
        f"  host_bump: {hb.get('status')} ({hb.get('from_version')} -> {hb.get('to_version')})"
    )
    nb = steps["nightjar_bump"]
    lines.append(
        f"  nightjar_bump: {nb.get('status')} "
        f"({nb.get('from_version')}/{nb.get('from_code')} -> {nb.get('to_version')}/{nb.get('to_code')})"
    )
    notes = steps["notes"]
    lines.append(
        f"  notes: host={notes.get('host_source')}, nightjar={notes.get('nightjar_status')}, "
        f"play={notes.get('play_changelog_chars')}/{notes.get('play_changelog_limit')} chars"
    )
    audit = steps["audit"]
    cc = audit["contributor_credits"]
    lines.append(
        f"  audit: {'ok' if audit['ok'] else 'FAILED'} "
        f"(external PRs={cc['external_pr_count']}, missing={len(cc['missing'])}, "
        f"inside_details={len(cc['inside_details'])}, port_leaks={len(audit['port_credit_leaks'])})"
    )
    gates = steps["gates"]
    if gates.get("skipped"):
        lines.append("  gates: skipped")
    else:
        passed = sum(1 for g in gates["results"] if g["ok"])
        total = len(gates["results"])
        lines.append(f"  gates: {passed}/{total} passed")
        for g in gates["results"]:
            if not g["ok"]:
                lines.append(f"    FAIL {g['name']} (rc={g['returncode']})")
                for tail in g.get("output_tail", [])[-5:]:
                    lines.append(f"      {tail}")
    if result["review_summary"]["risk_flags"]:
        flags = ", ".join(f["code"] for f in result["review_summary"]["risk_flags"])
        lines.append(f"  risks: {flags}")
    lines.append(f"  manifest: {result['manifest_path']}")
    if result["review_packet_path"]:
        lines.append(f"  review_packet: {result['review_packet_path']}")
    if result["warnings"]:
        lines.append("  warnings:")
        for w in result["warnings"]:
            lines.append(f"    - {w}")
    if result["errors"]:
        lines.append("  errors:")
        for e in result["errors"]:
            lines.append(f"    - {e}")
    return "\n".join(lines)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Idempotent release preparation orchestrator for Rubylight and Nightjar."
    )
    parser.add_argument(
        "version",
        nargs="?",
        help="Target release version (e.g. 7.9.0 or v7.9.0). Optional with --audit-only.",
    )
    parser.add_argument(
        "--nightjar-code",
        type=int,
        default=None,
        help="Explicit Android versionCode for client/app/build.gradle (default: auto-increment once).",
    )
    parser.add_argument(
        "--manifest",
        type=pathlib.Path,
        default=None,
        help="Path to the persistent JSON manifest (review packet and drafts are written beside it).",
    )
    parser.add_argument(
        "--prev-tag",
        default=None,
        help="Override previous release tag for the prev-tag..HEAD review range.",
    )
    parser.add_argument(
        "--changelog-en",
        type=pathlib.Path,
        default=None,
        help="Hand-written <=500-char en-US Play Store changelog file.",
    )
    parser.add_argument(
        "--skip-gates",
        action="store_true",
        help="Skip local static/verification gates.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Print structured JSON summary to stdout.",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Preview version bumps, audits, and gates without modifying any files.",
    )
    parser.add_argument(
        "--audit-only",
        action="store_true",
        help="Audit range, notes, contributor/port credits, and gates without mutating repo files.",
    )
    parser.add_argument(
        "--no-gh",
        action="store_true",
        help="Do not call GitHub CLI (`gh`) for merged PR discovery; use git log heuristics only.",
    )
    parser.add_argument(
        "--root",
        type=pathlib.Path,
        default=ROOT,
        help="Repository root path (defaults to this script's repo).",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    root = args.root.resolve()

    raw_version = args.version
    if not raw_version:
        if args.audit_only:
            raw_version = read_cargo_version(root)
        else:
            parser.error("version is required unless --audit-only is specified")

    try:
        result = run_release_prep(
            root=root,
            version=raw_version,
            nightjar_code=args.nightjar_code,
            manifest_path=args.manifest.resolve() if args.manifest else None,
            prev_tag_override=args.prev_tag,
            changelog_en=args.changelog_en.resolve() if args.changelog_en else None,
            skip_gates=args.skip_gates,
            dry_run=args.dry_run,
            audit_only=args.audit_only,
            no_gh=args.no_gh,
        )
    except ValueError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    if args.json:
        print(json.dumps(result, indent=2, ensure_ascii=False))
    else:
        print(format_human_summary(result))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
