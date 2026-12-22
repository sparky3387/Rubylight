#!/usr/bin/env python3
"""Build Nightjar's GitHub release body from RELEASE_NOTES.md or fastlane changelog.

Usage:
    python3 scripts/extract_release_notes.py \
        --version 8.0.0 --version-code 455 \
        --signing-note "..." --out release-notes.md

Resolution order:
1. Matching `## New in <version>` (or `## <version>`) section in `RELEASE_NOTES.md`
   when present and non-empty (not a placeholder `-`).
2. Plain-text Google Play changelog at
   `fastlane/metadata/android/en-US/changelogs/<version_code>.txt` wrapped under
   `## What's new`.
3. Signing note alone when neither file provides release text.
"""
from __future__ import annotations

import argparse
import pathlib
import re
import sys


VERSION_BOUNDARY_RE = r"^## (?:(?:New in )?\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?|Unreleased)[ \t]*$"


def extract_section(text: str, version: str) -> str | None:
    """Return the body of `## New in <version>` or `## <version>`, or None.

    Stops only at the next semver version-section heading (`## New in X.Y.Z...`,
    `## X.Y.Z...`, or `## Unreleased`) so nested headings like `## What's new`,
    `## Fixes`, or `## 5.1 surround` inside a release body stay intact.
    """
    normalized = text.replace("\r\n", "\n")
    pattern = re.compile(
        rf"(?ms)^## (?:New in )?{re.escape(version)}[ \t]*\n(.*?)(?={VERSION_BOUNDARY_RE}|\Z)"
    )
    match = pattern.search(normalized)
    if not match:
        return None
    body = match.group(1).strip()
    if not body or body == "-":
        return None
    return body


def build_release_body(
    *,
    version: str,
    version_code: str,
    signing_note: str,
    release_notes_path: pathlib.Path,
    changelogs_dir: pathlib.Path,
) -> tuple[str, str]:
    """Return `(markdown_body, source_label)` with LF line endings."""
    signing = signing_note.strip()
    if release_notes_path.is_file():
        section = extract_section(
            release_notes_path.read_text(encoding="utf-8"), version
        )
        if section:
            return f"{section}\n\n---\n\n{signing}\n", str(release_notes_path)

    if version_code:
        changelog_path = changelogs_dir / f"{version_code}.txt"
        if changelog_path.is_file():
            changelog = (
                changelog_path.read_text(encoding="utf-8")
                .replace("\r\n", "\n")
                .strip()
            )
            if changelog:
                return (
                    f"## What's new\n\n{changelog}\n\n---\n\n{signing}\n",
                    str(changelog_path),
                )

    return f"{signing}\n", "signing-note-only"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Build Nightjar GitHub release body with RELEASE_NOTES.md priority."
    )
    parser.add_argument("--version", required=True, help="Release version (without leading v)")
    parser.add_argument("--version-code", default="", help="Android versionCode for fastlane fallback")
    parser.add_argument("--signing-note", required=True, help="Footer signing and checksums note")
    parser.add_argument("--out", required=True, type=pathlib.Path, help="Output markdown path")
    parser.add_argument(
        "--release-notes",
        type=pathlib.Path,
        default=pathlib.Path("RELEASE_NOTES.md"),
        help="Path to RELEASE_NOTES.md (default: RELEASE_NOTES.md)",
    )
    parser.add_argument(
        "--changelogs-dir",
        type=pathlib.Path,
        default=pathlib.Path("fastlane/metadata/android/en-US/changelogs"),
        help="Directory containing <versionCode>.txt Play Store changelogs",
    )
    args = parser.parse_args(argv)
    version = args.version.removeprefix("v").strip()
    body, source = build_release_body(
        version=version,
        version_code=args.version_code.strip(),
        signing_note=args.signing_note,
        release_notes_path=args.release_notes,
        changelogs_dir=args.changelogs_dir,
    )
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(body, encoding="utf-8", newline="\n")
    print(f"Nightjar {version}: wrote {args.out} from {source}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
