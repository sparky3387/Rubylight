---
name: rubylight-feature-spec
description: Plan or review substantial Rubylight or Nightjar features and protocol changes.
---

# Feature design

Before coding, use `docs/architecture.md` and relevant code-map rows to confirm what remains, who owns each boundary and what must ship together. Get independent read-only review of architecture, compatibility and rollback. Repeat on the integrated diff before merge, checking for duplication.

In `docs/designs/<NN>-<slug>.md` cover these points. See `docs/encoder-focus-design.md` for depth.

- Describe player benefit, costs and failure states. Prefer measured defaults. No “Experimental”, mod names, stream-time blur or default latency.
- Reserve IDs, magics, serverinfo fields, launch parameters and features first in `docs/designs/00-protocol-reservations.md`. Require opt-in via `HostCapabilities`. Test unchanged stock behavior in `tests/host/tests/reconnect_tests/extension_tests.rs`.
- Keep pure decisions in `rust/core/` or `client/protocol/policy/`, OS/GPU access in `rust/windows/`, wiring in `rust/host/`. Keep desktop config, UI and media out of the thin binary. Read effective stream settings only via `stream/config.rs`.
- Specify transitions, reconnect, resume, roaming, second-device behavior and lock order. Journal PC mutations before applying them. Restore on every exit including crashes (`RecoveryJournalV2`).
- Name dependencies, disjoint files, one owner per catalog/registry and generated outputs, and one integrator. Identify focused unit, interop, visual and hardware checks. Update affected maps and run `python3 tools/code_map.py check`.
