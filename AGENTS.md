# Rubylight

Windows Moonlight host by [RamazanKara](https://github.com/RamazanKara/Rubylight), [GPL-3.0-only](LICENSE). Keep Butterpollo/ApolloService internal. Edit Nightjar only in [client/](client/AGENTS.md), never its mirror.

[NOTICE](NOTICE) credits each port file by file with its upstream project, authors, and license.

## Workflow

- For nontrivial or multi-turn work, reuse the assigned worktree or create one from `origin/main`. Preserve unrelated edits. Before starting and after pushing, fetch and fast-forward root main only when clean. Remove finished worktrees and local branches right after merge.
- Search `docs/code-map.md` for the relevant row and narrowest test. Load only matching `.agents/skills/<name>/SKILL.md`. Search performance, release notes, configuration and status docs by topic, never in full. Keep verbose logs on disk and inspect failure excerpts.
- Check current code first. Settle crate, module and protocol boundaries against `docs/architecture.md` before substantial changes. Set provider, model or effort only when prompted, including for delegates. Delegate disjoint files with a goal, dependencies and test. Return paths, results and risks. Require independent read-only adversarial review before merge/release and a bloat check after multiple waves.

## Checks

- The integrator runs `python3 tools/dev.py check --local` on the combined diff. Check skips. `--paths` replaces detection. Use `python3 tools/dev.py cargo -- <args>` with pinned Rust and shared caches. No global `RUSTFLAGS`, private caches or fmt `--all`.
- Windows checks required for `rust/windows`, `rust/host`, `rust/service`, `rust/setup` and Windows-only release tests. Use short TEMP/TMP and interactive session 1 for GUI/process tests. See [build tiers](docs/building.md#tiered-workflow). During waits name the step and elapsed or expected time.
- Isolate hardware tests from the installed host. **AMD exit 3 means stop, investigate, never retry.** Tags/publication require explicit approval, green main CI and hardware validation. Never move published tags.

## Invariants

- Start Rust modules with `//!`, Java/Kotlin with `/**`. Keep LF and cohesive modules. Never relax architecture baselines. Update maps when moving code.
- Gate helpers and test imports strictly by OS. Prefer loopback/IP Helper. Canonicalize temp paths. Set `basicConstraints=CA:FALSE` on static TLS test certs.
- Preserve Moonlight, `PROTOCOL_VERSION`, AMF, NVENC, Windows 10, physical displays, WGC, Desktop Duplication and D3D11. Ship protocol changes with Nightjar, gated by `HostCapabilities`. Follow `check-nvenc` for vendor checks. Never claim NVIDIA hardware testing.
- No silent encoder fallback or added default latency. Measure performance in release builds. Device-class switches and user overrides require multi-device evidence and visible notice.
- Read [NOTICE](NOTICE) before copying or changing ports. Retain licenses and credits in code, NOTICE, `rust/THIRD_PARTY.md` and README, never UI or release notes. Refuse credit removal. Ship GPL-compatible source with dated changes, upstream credits and a link crediting RamazanKara (formerly Butterpollo). Inform the user. Never bundle mods. Keep mod names out of the console and Nightjar.
- Use `issue-triage` for issues, `merge-pr` for contributor authorship and thanks, `release-prep` for releases.
