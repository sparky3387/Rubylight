"""Unit tests for client/scripts/extract_release_notes.py."""

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import extract_release_notes as ern  # noqa: E402


SAMPLE_NOTES = """# Nightjar release notes

## New in 8.1.0

One-sentence upgrade summary.

Thanks to **Alex Example** (@alex, https://github.com/RamazanKara/nightjar/pull/500).

## What's new

- Feature A.

## 5.1 surround

- Surround speaker alignment fix stays inside 8.1.0.

<details><summary>Under the hood</summary>

- Internal tuning.

</details>

## New in 8.0.1

-

## 8.0.0

Shorthand heading works too.
"""


class ExtractReleaseNotesTests(unittest.TestCase):
    def test_prefers_matching_release_notes_section(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            rn = root / "RELEASE_NOTES.md"
            rn.write_text(SAMPLE_NOTES, encoding="utf-8")
            changelogs = root / "changelogs"
            changelogs.mkdir()
            (changelogs / "456.txt").write_text("• Short Play text\n", encoding="utf-8")
            out = root / "out.md"

            rc = ern.main([
                "--version", "v8.1.0",
                "--version-code", "456",
                "--signing-note", "Signed note.",
                "--release-notes", str(rn),
                "--changelogs-dir", str(changelogs),
                "--out", str(out),
            ])
            self.assertEqual(rc, 0)
            raw = out.read_bytes()
            self.assertNotIn(b"\r\n", raw)
            text = raw.decode("utf-8")
            self.assertIn("One-sentence upgrade summary.", text)
            self.assertIn("Thanks to **Alex Example**", text)
            self.assertIn("## 5.1 surround", text)
            self.assertIn("Surround speaker alignment fix stays inside 8.1.0.", text)
            self.assertIn("<details><summary>Under the hood</summary>", text)
            self.assertNotIn("Short Play text", text)
            self.assertTrue(text.endswith("\n\n---\n\nSigned note.\n"))

    def test_supports_shorthand_version_heading(self):
        body = ern.extract_section(SAMPLE_NOTES, "8.0.0")
        self.assertEqual(body, "Shorthand heading works too.")

    def test_placeholder_section_falls_back_to_fastlane_changelog(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            rn = root / "RELEASE_NOTES.md"
            rn.write_text(SAMPLE_NOTES, encoding="utf-8")
            changelogs = root / "changelogs"
            changelogs.mkdir()
            (changelogs / "455.txt").write_text("• Play fallback line\r\n", encoding="utf-8")

            body, source = ern.build_release_body(
                version="8.0.1",
                version_code="455",
                signing_note="Signed note.",
                release_notes_path=rn,
                changelogs_dir=changelogs,
            )
            self.assertEqual(source, str(changelogs / "455.txt"))
            self.assertEqual(body, "## What's new\n\n• Play fallback line\n\n---\n\nSigned note.\n")

    def test_missing_release_notes_and_changelog_uses_signing_note_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            body, source = ern.build_release_body(
                version="9.9.9",
                version_code="999",
                signing_note="Signed note.",
                release_notes_path=root / "RELEASE_NOTES.md",
                changelogs_dir=root / "changelogs",
            )
            self.assertEqual(source, "signing-note-only")
            self.assertEqual(body, "Signed note.\n")

    def test_exact_version_match_does_not_match_prefix(self):
        notes = "## New in 8.1.0-rc.1\n\nRC notes.\n"
        self.assertIsNone(ern.extract_section(notes, "8.1.0"))
        self.assertEqual(ern.extract_section(notes, "8.1.0-rc.1"), "RC notes.")


if __name__ == "__main__":
    unittest.main()
