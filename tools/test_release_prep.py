"""Unit tests for tools/release_prep.py."""

from __future__ import annotations

import json
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))
import release_prep  # noqa: E402


def _git(cwd: pathlib.Path, *args: str) -> str:
    res = subprocess.run(
        ["git", *args],
        cwd=str(cwd),
        check=True,
        capture_output=True,
        text=True,
        encoding="utf-8",
    )
    return res.stdout.strip()


def _init_fixture_repo(dest: pathlib.Path) -> tuple[str, int]:
    """Copy the minimal release files from ROOT into a temporary git repo."""
    files_to_copy = [
        "Cargo.toml",
        "Cargo.lock",
        "README.md",
        "NOTICE",
        "docs/README.md",
        "docs/getting-started.md",
        "rust/README.md",
        "rust/RELEASE_NOTES.md",
        "rust/release/bump.py",
        "rust/release/fragments.py",
        "rust/release/notes.d/README.md",
        "rust/release/service_inputs.py",
        "rust/service/Cargo.toml",
        "rust/service/inputs.txt",
        "rust/service/build.ps1",
        "rust/service/src/main.rs",
        "rust/core/src/update_recovery.rs",
        "rust/core/src/update_files.rs",
        "rust/core/src/state/file.rs",
        "rust/assets/version_info.rs",
        "rust/assets/butterpollo.ico",
        "rust/web/package.json",
        "rust/web/package-lock.json",
        "tools/nightjar_notes.py",
        "client/app/build.gradle",
        "client/notes.d/README.md",
        "client/scripts/extract_release_notes.py",
    ]
    # Copy all rust/service files so service_inputs.digest matches inputs.txt cleanly.
    for p in (ROOT / "rust/service").rglob("*"):
        if p.is_file() and "target" not in p.relative_to(ROOT / "rust/service").parts[:-1]:
            rel = p.relative_to(ROOT).as_posix()
            if rel not in files_to_copy:
                files_to_copy.append(rel)

    for rel in files_to_copy:
        src = ROOT / rel
        if not src.exists():
            continue
        dst = dest / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dst)

    # Copy workspace member Cargo.toml files needed by bump.py.
    ws = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["members"]
    for rel in ws:
        src = ROOT / rel / "Cargo.toml"
        dst = dest / rel / "Cargo.toml"
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dst)

    # Ensure clean notes.d directories (keep README.md only).
    for d in (dest / "rust/release/notes.d", dest / "client/notes.d"):
        for f in d.glob("*.md"):
            if f.name.lower() != "readme.md":
                f.unlink()

    # Remove any ## Unreleased block in RELEASE_NOTES.md for clean deterministic baseline.
    rn = dest / "rust/RELEASE_NOTES.md"
    rn_text = re.sub(
        r"(?ms)^## Unreleased\n.*?(?=^## )", "", rn.read_text(encoding="utf-8")
    )
    rn.write_text(rn_text, encoding="utf-8", newline="\n")

    # Initialize git repo and create previous stable tag matching current Cargo.toml version.
    # Normalize the fixture's Nightjar versionName to match cur_ver so client-only hotfix releases
    # (where client/app/build.gradle is ahead of Cargo.toml) keep the synthetic baseline clean.
    cur_ver = release_prep.read_cargo_version(dest)
    gradle_ver, cur_code = release_prep.read_gradle_version(dest)
    if gradle_ver != cur_ver:
        gradle = dest / "client/app/build.gradle"
        gradle.write_text(
            re.sub(
                r'^(\s*versionName\s+")[^"]+(")',
                rf'\g<1>{cur_ver}\2',
                gradle.read_text(encoding="utf-8"),
                count=1,
                flags=re.MULTILINE,
            ),
            encoding="utf-8",
            newline="\n",
        )
    _git(dest, "init", "-q")
    _git(dest, "config", "user.name", "RamazanKara")
    _git(dest, "config", "user.email", "mail@r-kara.de")
    _git(dest, "add", "-A")
    _git(dest, "commit", "-q", "-m", f"Release {cur_ver}")
    _git(dest, "tag", f"v{cur_ver}")
    return cur_ver, cur_code


def _next_patch(version: str) -> str:
    major, minor, patch = map(int, version.split("-", 1)[0].split("."))
    return f"{major}.{minor}.{patch + 1}"


def _ok_gates(_root: pathlib.Path) -> list[dict]:
    return [
        {"name": "i18n", "command": ["python3", "tools/i18n.py", "check"], "ok": True, "returncode": 0, "duration_s": 0.01, "output_tail": []},
        {"name": "git_diff_check", "command": ["git", "diff", "--check"], "ok": True, "returncode": 0, "duration_s": 0.01, "output_tail": []},
    ]


class ReleasePrepUnitTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = pathlib.Path(self.temp.name) / "repo"
        self.root.mkdir()
        self.scratch = pathlib.Path(self.temp.name) / "scratch"
        self.scratch.mkdir()
        self.manifest = self.scratch / "manifest.json"
        self.cur_ver, self.cur_code = _init_fixture_repo(self.root)
        self.next_ver = _next_patch(self.cur_ver)

    def _add_commit(
        self,
        rel_path: str,
        content: str,
        message: str,
        *,
        author_name: str = "RamazanKara",
        author_email: str = "mail@r-kara.de",
    ) -> str:
        p = self.root / rel_path
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(content, encoding="utf-8", newline="\n")
        _git(self.root, "add", rel_path)
        _git(
            self.root,
            "-c",
            f"user.name={author_name}",
            "-c",
            f"user.email={author_email}",
            "commit",
            "-q",
            "-m",
            message,
        )
        return _git(self.root, "rev-parse", "HEAD")

    def test_idempotent_full_prep_and_rerun_after_fragments_consumed(self):
        self._add_commit(
            "rust/release/notes.d/a-fix.md",
            "- **Virtual display.** Fixes stale scale on reconnect (#301).\n",
            "Fix virtual display scale on reconnect (#301)",
        )
        self._add_commit(
            "client/notes.d/a-ui.md",
            "## en\n- Faster game list scrolling on Android TV (nightjar#412).\n## desktop\n- Smoother cursor warping on Wayland.\n",
            "Speed up game list scrolling (nightjar#412)",
        )

        # First run: mutates Cargo.toml, RELEASE_NOTES.md, build.gradle, fastlane changelog, deletes fragments.
        res1 = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            no_gh=True,
            gate_runner=_ok_gates,
        )
        self.assertTrue(res1["ok"], res1["errors"])
        self.assertEqual(res1["steps"]["host_bump"]["status"], "bumped")
        self.assertEqual(res1["steps"]["nightjar_bump"]["status"], "bumped")
        self.assertEqual(res1["steps"]["nightjar_bump"]["to_code"], self.cur_code + 1)
        self.assertEqual(res1["steps"]["notes"]["nightjar_status"], "assembled")
        self.assertEqual(release_prep.read_cargo_version(self.root), self.next_ver)
        self.assertEqual(
            release_prep.read_gradle_version(self.root),
            (self.next_ver, self.cur_code + 1),
        )
        # Fragments consumed.
        self.assertEqual(
            [p.name for p in (self.root / "rust/release/notes.d").glob("*.md")],
            ["README.md"],
        )
        self.assertEqual(
            [p.name for p in (self.root / "client/notes.d").glob("*.md")],
            ["README.md"],
        )
        # Play changelog written and within 500 chars.
        play_file = (
            self.root
            / f"client/fastlane/metadata/android/en-US/changelogs/{self.cur_code + 1}.txt"
        )
        self.assertTrue(play_file.is_file())
        self.assertIn("Faster game list scrolling", play_file.read_text(encoding="utf-8"))
        # Manifest and review packet exist beside each other.
        self.assertTrue(self.manifest.is_file())
        packet_path = self.manifest.parent / "review-packet.json"
        self.assertTrue(packet_path.is_file())
        packet = json.loads(packet_path.read_text(encoding="utf-8"))
        self.assertEqual(packet["prev_tag"], f"v{self.cur_ver}")
        self.assertEqual(packet["commit_count"], 2)
        issue_keys = {(i["repo"], i["number"]) for i in packet["referenced_issues"]}
        self.assertIn(("Rubylight", 301), issue_keys)
        self.assertIn(("nightjar", 412), issue_keys)

        # Second run with the same manifest: 100% idempotent!
        res2 = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            no_gh=True,
            gate_runner=_ok_gates,
        )
        self.assertTrue(res2["ok"], res2["errors"])
        self.assertEqual(res2["steps"]["host_bump"]["status"], "skipped_already_bumped")
        self.assertEqual(res2["steps"]["nightjar_bump"]["status"], "skipped_already_bumped")
        # versionCode MUST NOT double-increment!
        self.assertEqual(
            release_prep.read_gradle_version(self.root),
            (self.next_ver, self.cur_code + 1),
        )
        self.assertEqual(res2["steps"]["notes"]["nightjar_status"], "skipped_already_assembled")

    def test_partial_failure_recovery_is_idempotent(self):
        self._add_commit(
            "rust/release/notes.d/a-feature.md",
            "- **New overlay.** Adds live FPS indicator.\n",
            "Add live FPS indicator",
        )

        def failing_gates(_root: pathlib.Path):
            return [
                {"name": "arch_check", "command": ["python3", "tools/arch_check.py"], "ok": False, "returncode": 1, "duration_s": 0.05, "output_tail": ["violation"]},
            ]

        res1 = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            no_gh=True,
            gate_runner=failing_gates,
        )
        self.assertFalse(res1["ok"])
        self.assertIn("gate arch_check failed", res1["errors"][0])
        # Fragments were consumed during bump.py, manifest recorded it.
        self.assertEqual(release_prep.read_cargo_version(self.root), self.next_ver)

        # Re-run after fixing the gate failure -> succeeds cleanly!
        res2 = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            no_gh=True,
            gate_runner=_ok_gates,
        )
        self.assertTrue(res2["ok"], res2["errors"])
        self.assertEqual(res2["steps"]["host_bump"]["status"], "skipped_already_bumped")
        self.assertEqual(
            release_prep.read_gradle_version(self.root),
            (self.next_ver, self.cur_code + 1),
        )

    def test_explicit_nightjar_code_override(self):
        explicit_code = self.cur_code + 5
        self._add_commit(
            "client/notes.d/a.md",
            "## en\n- Explicit code test.\n",
            "Add client note",
        )
        res = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            nightjar_code=explicit_code,
            manifest_path=self.manifest,
            no_gh=True,
            gate_runner=_ok_gates,
        )
        self.assertTrue(res["ok"], res["errors"])
        self.assertEqual(
            release_prep.read_gradle_version(self.root),
            (self.next_ver, explicit_code),
        )
        play_file = (
            self.root
            / f"client/fastlane/metadata/android/en-US/changelogs/{explicit_code}.txt"
        )
        self.assertTrue(play_file.is_file())

    def test_dry_run_and_audit_only_mutate_nothing(self):
        self._add_commit(
            "rust/release/notes.d/a.md",
            "- **Quick fix.** Fixes audio drift.\n",
            "Fix audio drift",
        )
        cargo_before = (self.root / "Cargo.toml").read_text(encoding="utf-8")
        gradle_before = (self.root / "client/app/build.gradle").read_text(encoding="utf-8")
        rn_before = (self.root / "rust/RELEASE_NOTES.md").read_text(encoding="utf-8")

        res_dry = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            dry_run=True,
            no_gh=True,
            gate_runner=_ok_gates,
        )
        self.assertTrue(res_dry["ok"], res_dry["errors"])
        self.assertEqual(res_dry["steps"]["host_bump"]["status"], "would_bump")
        self.assertEqual(res_dry["steps"]["nightjar_bump"]["status"], "would_bump")
        self.assertFalse(self.manifest.exists())
        self.assertEqual((self.root / "Cargo.toml").read_text(encoding="utf-8"), cargo_before)
        self.assertEqual((self.root / "client/app/build.gradle").read_text(encoding="utf-8"), gradle_before)
        self.assertEqual((self.root / "rust/RELEASE_NOTES.md").read_text(encoding="utf-8"), rn_before)
        self.assertTrue((self.root / "rust/release/notes.d/a.md").is_file())

        # Combining --audit-only and --dry-run must also write neither manifest nor review packet.
        res_both = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            dry_run=True,
            audit_only=True,
            no_gh=True,
            gate_runner=_ok_gates,
        )
        self.assertTrue(res_both["ok"], res_both["errors"])
        self.assertFalse(self.manifest.exists())
        self.assertFalse((self.manifest.parent / "review-packet.json").exists())
        self.assertIsNone(res_both["review_packet_path"])
        self.assertEqual((self.root / "Cargo.toml").read_text(encoding="utf-8"), cargo_before)

        res_audit = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            audit_only=True,
            no_gh=True,
            gate_runner=_ok_gates,
        )
        self.assertTrue(res_audit["ok"], res_audit["errors"])
        self.assertTrue((self.manifest.parent / "review-packet.json").is_file())
        self.assertEqual((self.root / "Cargo.toml").read_text(encoding="utf-8"), cargo_before)
        self.assertEqual((self.root / "client/app/build.gradle").read_text(encoding="utf-8"), gradle_before)
        self.assertTrue((self.root / "rust/release/notes.d/a.md").is_file())

    def test_service_inputs_invariant_violation_flags_error_and_risk(self):
        main_rs = self.root / "rust/service/src/main.rs"
        self._add_commit(
            "rust/service/src/main.rs",
            main_rs.read_text(encoding="utf-8") + "\n// touched without bump\n",
            "Modify service without version bump",
        )
        res = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            audit_only=True,
            no_gh=True,
            skip_gates=True,
        )
        self.assertFalse(res["ok"])
        self.assertFalse(res["steps"]["service_inputs"]["ok"])
        self.assertTrue(
            any("service_inputs:" in e and "did not" in e for e in res["errors"]),
            res["errors"],
        )
        risk_codes = {r["code"] for r in res["review_summary"]["risk_flags"]}
        self.assertIn("service_inputs_changed", risk_codes)

    def test_contributor_credit_audit_above_fold_vs_missing_vs_inside_details(self):
        sha = self._add_commit(
            "rust/core/media-policy/src/dummy.rs",
            "//! Dummy\n",
            "Improve encoder defaults (#310)",
            author_name="Alice Example",
            author_email="alice@example.test",
        )

        def fake_pr_fetcher(_root, _shas, _nums, _iso):
            return (
                True,
                [
                    {
                        "number": 310,
                        "title": "Improve encoder defaults",
                        "author_login": "alice",
                        "author_name": "Alice Example",
                        "merged_at": "2026-12-13T00:00:00Z",
                        "merge_commit": sha,
                        "is_external": True,
                        "source": "gh",
                    },
                    {
                        "number": 311,
                        "title": "Maintainer PR",
                        "author_login": "RamazanKara",
                        "author_name": "RamazanKara",
                        "merged_at": "2026-12-13T00:00:00Z",
                        "merge_commit": sha,
                        "is_external": False,
                        "source": "gh",
                    },
                ],
                None,
            )

        # Case 1: Missing credit -> FAIL.
        (self.root / "rust/release/notes.d/a.md").write_text(
            "- Improved encoder defaults.\n", encoding="utf-8"
        )
        res_missing = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            audit_only=True,
            skip_gates=True,
            pr_fetcher=fake_pr_fetcher,
        )
        self.assertFalse(res_missing["ok"])
        self.assertEqual(len(res_missing["steps"]["audit"]["contributor_credits"]["missing"]), 1)

        # Case 2: Credit placed inside <details> -> FAIL.
        audit_inside = release_prep.audit_contributor_credits(
            fake_pr_fetcher(self.root, set(), set(), None)[1],
            "#### Fixes\n\n- Something else.\n\n<details><summary>Under the hood</summary>\n\n"
            "- Improved defaults. Thanks to **Alice Example** (@alice, #310).\n\n</details>\n",
        )
        self.assertFalse(audit_inside["ok"])
        self.assertEqual(len(audit_inside["inside_details"]), 1)
        self.assertEqual(audit_inside["missing"], [])

        # Case 3: Credit above the fold -> PASS.
        (self.root / "rust/release/notes.d/a.md").write_text(
            "- Improved encoder defaults. Thanks to **Alice Example** (@alice, #310).\n",
            encoding="utf-8",
        )
        res_ok = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            audit_only=True,
            skip_gates=True,
            pr_fetcher=fake_pr_fetcher,
        )
        self.assertTrue(res_ok["ok"], res_ok["errors"])
        self.assertEqual(res_ok["steps"]["audit"]["contributor_credits"]["credited_above_fold"], [310])

    def test_port_credit_leak_audit_catches_leaks_and_passes_clean_repo_notes(self):
        # Real recent sections of rust/RELEASE_NOTES.md must have zero false positives.
        rn = (ROOT / "rust/RELEASE_NOTES.md").read_text(encoding="utf-8")
        for ver in ("7.8.9", "7.8.8", "7.8.7", "7.8.6"):
            sec = release_prep.extract_release_section(rn, ver)
            self.assertIsNotNone(sec, ver)
            leaks = release_prep.audit_port_credits({f"New in {ver}": sec}, ROOT)
            self.assertEqual(leaks, [], f"unexpected false positive in {ver}: {leaks}")

        # Leaked port credits MUST be caught.
        dirty = (
            "#### What's new\n\n"
            "- Added statistical FEC ported from AlkaidLab/foundation-sunshine.\n"
            "- Improved HDR metadata via Foundation Sunshine and dovi_tool.\n"
        )
        leaks = release_prep.audit_port_credits({"draft": dirty}, ROOT)
        matches = {leak["match"].lower() for leak in leaks}
        self.assertIn("ported from", matches)
        self.assertIn("alkaidlab/foundation-sunshine", matches)
        self.assertIn("foundation sunshine", matches)
        self.assertIn("dovi_tool", matches)

    def test_three_tier_draft_never_hides_contributor_credit_in_details(self):
        bullets = [
            "New protocol opcode 0x5599 for low-latency sync. Thanks to **Jane Doe** (@janedoe, #404).",
            "Refactored internal ring buffer pacing for lower jitter.",
            "Fixes crash on display reconnect.",
        ]
        draft = release_prep.build_three_tier_draft(bullets, "7.9.0", product="Rubylight", heading_level=4)
        above, below = release_prep.split_above_and_below_fold(draft)
        self.assertIn("Thanks to **Jane Doe** (@janedoe, #404).", above)
        self.assertNotIn("@janedoe", below)
        self.assertIn("ring buffer pacing", below)
        self.assertIn("#### Fixes", above)

    def test_play_changelog_over_500_chars_fails_safely_and_accepts_override(self):
        long_bullets = "## en\n" + "- A very long release note describing a streaming improvement.\n" * 15
        self._add_commit("client/notes.d/a-long.md", long_bullets, "Add long client notes")
        res = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            no_gh=True,
            gate_runner=_ok_gates,
        )
        self.assertFalse(res["ok"])
        self.assertEqual(res["steps"]["notes"]["nightjar_status"], "play_changelog_over_limit")
        # Fragments are preserved when over 500 chars!
        self.assertTrue((self.root / "client/notes.d/a-long.md").is_file())
        draft_play = self.manifest.parent / "play-changelog-en-draft.txt"
        self.assertTrue(draft_play.is_file())
        self.assertLessEqual(len(draft_play.read_text(encoding="utf-8").rstrip("\n")), 500)

        # Re-running with explicit --changelog-en succeeds idempotently!
        short_file = self.scratch / "short-play.txt"
        short_file.write_text("• Streaming improvements and bug fixes.\n", encoding="utf-8")
        res2 = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            changelog_en=short_file,
            no_gh=True,
            gate_runner=_ok_gates,
        )
        self.assertTrue(res2["ok"], res2["errors"])
        self.assertEqual(res2["steps"]["notes"]["nightjar_status"], "assembled")
        self.assertFalse((self.root / "client/notes.d/a-long.md").exists())

    def test_review_packet_risk_flags_and_cli_json(self):
        self._add_commit(
            "client/protocol/core/src/new_msg.rs",
            "//! msg\n",
            "Add protocol message (#320)",
        )
        self._add_commit(
            "rust/drivers/rubylight-vdisplay/src/lib.rs",
            "//! drv\n",
            "Update driver",
        )
        proc = subprocess.run(
            [
                sys.executable,
                str(ROOT / "tools/release_prep.py"),
                self.next_ver,
                "--root",
                str(self.root),
                "--manifest",
                str(self.manifest),
                "--audit-only",
                "--skip-gates",
                "--no-gh",
                "--json",
            ],
            capture_output=True,
            text=True,
            encoding="utf-8",
        )
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        data = json.loads(proc.stdout)
        self.assertTrue(data["ok"])
        self.assertTrue(data["audit_only"])
        self.assertTrue(data["steps"]["gates"]["skipped"])
        risk_codes = {r["code"] for r in data["review_summary"]["risk_flags"]}
        self.assertIn("protocol_changed", risk_codes)
        self.assertIn("drivers_changed", risk_codes)

    def test_merge_pull_request_commit_subject_is_parsed_without_crashing(self):
        self._add_commit(
            "rust/core/media-policy/src/merged_pr.rs",
            "//! merged pr\n",
            "Merge pull request #456 from bobdev/fix-audio",
        )
        self._add_commit(
            "rust/release/notes.d/a-bob.md",
            "- Fixes audio clipping. Thanks to **Bob Dev** (@bobdev, #456).\n",
            "Add release note for #456",
        )
        res = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            audit_only=True,
            dry_run=True,
            no_gh=True,
            skip_gates=True,
        )
        self.assertTrue(res["ok"], res["errors"])
        self.assertEqual(res["steps"]["audit"]["contributor_credits"]["external_pr_count"], 1)
        self.assertEqual(res["steps"]["audit"]["contributor_credits"]["credited_above_fold"], [456])
        self.assertFalse(self.manifest.exists())

    def test_client_release_notes_are_audited_for_credits_and_port_leaks(self):
        self._add_commit(
            "client/protocol/policy/src/fix.rs",
            "//! fix\n",
            "fix(nightjar): tweak (#789)",
            author_name="Alice Example",
            author_email="alice@example.com",
        )
        # Full cross-repo URL credit after a `## 5.1 surround` heading must be seen and pass.
        self._add_commit(
            "client/RELEASE_NOTES.md",
            (
                f"# Nightjar release notes\n\n## New in {self.next_ver}\n\n"
                "Summary.\n\n## 5.1 surround\n\n"
                "- Fixed tweak. Thanks to **Alice Example** "
                "(@alice, https://github.com/RamazanKara/Rubylight/pull/789).\n"
            ),
            "Add Nightjar release notes",
        )
        res = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            audit_only=True,
            dry_run=True,
            no_gh=True,
            skip_gates=True,
        )
        self.assertTrue(res["ok"], res["errors"])
        self.assertEqual(res["steps"]["audit"]["contributor_credits"]["credited_above_fold"], [789])
        risk_codes = {r["code"] for r in res["review_summary"]["risk_flags"]}
        self.assertNotIn("missing_nightjar_notes", risk_codes)

        # Retained draft / Play text must NOT mask a missing credit in finalized client/RELEASE_NOTES.md.
        self._add_commit(
            "client/notes.d/a-alice.md",
            "## en\n- Fixed tweak. Thanks to **Alice Example** (@alice, #789).\n",
            "Add fragment",
        )
        (self.root / "client/RELEASE_NOTES.md").write_text(
            f"# Nightjar release notes\n\n## New in {self.next_ver}\n\n"
            "- Fixed tweak without contributor credit.\n",
            encoding="utf-8",
        )
        res_uncredited = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            audit_only=True,
            dry_run=True,
            no_gh=True,
            skip_gates=True,
        )
        self.assertFalse(res_uncredited["ok"])
        self.assertEqual(len(res_uncredited["steps"]["audit"]["contributor_credits"]["missing"]), 1)

        # Explicit wrong-repo credit (`nightjar#789` or nightjar URL) must NOT satisfy a Rubylight PR.
        for wrong_ref in ("nightjar#789", "https://github.com/RamazanKara/nightjar/pull/789"):
            (self.root / "client/RELEASE_NOTES.md").write_text(
                f"# Nightjar release notes\n\n## New in {self.next_ver}\n\n"
                f"- Fixed tweak. Thanks to **Alice Example** (@alice, {wrong_ref}).\n",
                encoding="utf-8",
            )
            res_wrong_repo = release_prep.run_release_prep(
                root=self.root,
                version=self.next_ver,
                manifest_path=self.manifest,
                audit_only=True,
                dry_run=True,
                no_gh=True,
                skip_gates=True,
            )
            self.assertFalse(res_wrong_repo["ok"], wrong_ref)
            self.assertEqual(len(res_wrong_repo["steps"]["audit"]["contributor_credits"]["missing"]), 1, wrong_ref)

        # Port credit leaked into client/RELEASE_NOTES.md must fail audit.
        (self.root / "client/RELEASE_NOTES.md").write_text(
            f"# Nightjar release notes\n\n## New in {self.next_ver}\n\n"
            "- Ported from LizardByte Sunshine. Thanks to **Alice Example** "
            "(@alice, [Rubylight#789](https://github.com/RamazanKara/Rubylight/pull/789)).\n",
            encoding="utf-8",
        )
        res_leak = release_prep.run_release_prep(
            root=self.root,
            version=self.next_ver,
            manifest_path=self.manifest,
            audit_only=True,
            dry_run=True,
            no_gh=True,
            skip_gates=True,
        )
        self.assertFalse(res_leak["ok"])
        self.assertTrue(any("client/RELEASE_NOTES.md" in e for e in res_leak["errors"]))


if __name__ == "__main__":
    unittest.main()
