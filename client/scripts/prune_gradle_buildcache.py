"""Bound the Gradle task outputs uploaded by the Android build on GitHub Actions."""
import os
from pathlib import Path
import re


def prune(directory, limit=450 * 1024 * 1024):
    # Gradle maintains access times separately in journal-1, which we don't restore.
    # Prefer new outputs, then fill the remaining space with recent restored entries.
    entries = []
    for path in directory.glob("*"):
        if re.fullmatch(r"[a-f0-9]{32}", path.name) and not path.is_symlink() and path.is_file():
            stat = path.stat()
            entries.append((stat.st_mtime_ns, path, stat.st_size))
    kept = removed = 0
    for _, path, size in sorted(entries, reverse=True):
        if kept + size <= limit:
            kept += size
        else:
            path.unlink()
            removed += size
    print(f"Gradle task cache: kept {kept / 2**20:.1f} MiB, removed {removed / 2**20:.1f} MiB")


if __name__ == "__main__":
    if os.environ.get("GITHUB_ACTIONS") != "true":
        raise SystemExit("Only run this on the ephemeral GitHub Actions runner.")
    prune(Path.home() / ".gradle/caches/build-cache-1")
