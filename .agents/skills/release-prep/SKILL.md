---
name: release-prep
description: Prepare or audit releases, notes, signing, hardware validation, tags and Play uploads.
---

# Release checklist

**Never tag or publish without explicit maintainer approval, green main CI on the exact SHA and passing hardware validation.** Confirm an unspecified target version before bumping. Never move a published tag or promote an RC tag to stable.

## Prepare and audit

- Check `rust/release/service_inputs.py` for current inputs. On change, bump `rust/service/Cargo.toml` and run `python3 rust/release/service_inputs.py --update`. Otherwise preserve verified binary reuse via `previous_service.py`.
- From root run `python3 tools/release_prep.py <version>` (preview with `--dry-run`, optional `--nightjar-code <int>`). Reuse the same `--manifest <path>` after interruption. Check host and Android bumps, notes, credits, review packet and static gates. Polish both drafts and rerun with `--audit-only`.
- Use `rust/release/notes.d/` and `client/notes.d/` fragments. In each `RELEASE_NOTES.md` start `## New in <version>` with 1–2 sentences, up to six highlights if applicable and symptom-first fixes (group if >4). Host subsections use `####`, Nightjar uses `##` or `###`. Collapse technical detail under `<details><summary>Under the hood</summary>`. Omit internal-only work, port credits, “Experimental” and unmeasured claims.
- Verify [Git authorship and above-fold thanks](../merge-pr/SKILL.md) for all outside contributions since the previous tag. Check Nightjar PRs separately. Use full cross-repo URLs. Get independent read-only review of `<prev-tag>..<sha>` via `review-packet.json`, attribution and both release notes. Resolve findings.

## Gates

- Run `python3 tools/ci.py main --json`. Match the candidate SHA and verify host Windows and Nightjar Android/macOS/iOS results. On interactive Windows with short TEMP/TMP run static gates (locales, architecture, maps, generated docs, settings, tokens, diff), `python tools/dev.py test-suite` for both `tools` and `rust/release`, `cargo fmt -- --check` and `pwsh rust/build.ps1`.
- SignPath requires a fresh uncached build. Signing waits for test and lint to pass. Never reuse unsigned main builds for SignPath. With Certum, publish requires successful isolated `certum` in `release-signing`. Local signing leaves a draft for `sign-local.ps1`. The unsigned NVIDIA zip is nonblocking.
- Follow [device checks](../device-checks/SKILL.md). On idle hardware run `pwsh rust/release/check.ps1 <green-main-rc-tag> -NoInstall -NoUpload -VirtualHdr` after minimizing dark fullscreen windows. Without an RC, run the [isolated stream, protocol and short soak commands](../isolated-e2e/SKILL.md#pick-the-relevant-check) on the local package. Fast runs never qualify. **AMD exit 3 means stop and investigate, never retry.**

## Publish only after approval and gates

- Tag with `git push origin <green-main-sha>:refs/tags/v<version>`. Explicitly approved host verification runs `pwsh rust/release/check.ps1 v<version> -VirtualHdr` **which installs and uploads**, then `pwsh rust/release/smoke.ps1 -Version v<version>`. Verify remote `VALIDATION.json`, `REAL-CLIENT.json`, published notes and links.
- `nightjar-mirror.yml` mirrors `client/` (fallback `tools/mirror-nightjar.ps1`). Keep app ID and key fixed. Copy external `keystore.properties` into `client/` only for local release builds. Never print or commit it. Remove immediately. Verify `apksigner verify --print-certs` SHA-256 `312ed322c7c29d1aec4fae4a3979ebcb557af44d821d7f4746c0968548eb630b`.
- Check Play copy ≤500 characters via `tools/nightjar_notes.py`. Only stable tags can promote exact-SHA `dry_run=true` builds. If `PLAY_AUTO_UPLOAD=false`, dispatch `play.yml` in Nightjar with `tag=v<version>` only after production approval. Set `cancel_in_review=true` only to supersede an in-review release.
