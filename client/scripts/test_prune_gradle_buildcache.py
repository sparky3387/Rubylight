"""Exercise the Android CI cache limit without touching the actual Gradle home."""
import os
from pathlib import Path
import tempfile
import unittest

if __package__:
    from .prune_gradle_buildcache import prune
else:
    from prune_gradle_buildcache import prune


class CacheLimitTests(unittest.TestCase):
    def test_limit_prefers_new_entries_and_preserves_metadata(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for i, size in enumerate([2, 4, 3, 10]):
                path = root / (str(i) * 32)
                path.write_bytes(b"x" * size)
                os.utime(path, (i, i))
            (root / "gc.properties").touch()
            (root / "build-cache-1.lock").touch()
            (root / ("d" * 32)).mkdir()
            prune(root, limit=5)
            self.assertEqual({p.name for p in root.iterdir()}, {
                "0" * 32, "2" * 32, "d" * 32, "gc.properties", "build-cache-1.lock",
            })

    def test_no_cache_created(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / "missing"
            prune(directory)
            self.assertFalse(directory.exists())


if __name__ == "__main__":
    unittest.main()
