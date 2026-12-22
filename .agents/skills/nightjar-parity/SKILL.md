---
name: nightjar-parity
description: Keep Nightjar features, input, UI, tokens and translations consistent across clients.
---

# Nightjar parity

Use `client/AGENTS.md` and the relevant row of `client/docs/code-map.md`. Ship Android and desktop together except touch/Virtual Controller Studio. Shared policy lives in `nightjar-policy`, engine logic in `nightjar-core`. Keep desktop config, UI and media in their respective crates.

- Edit `client/design/tokens.json` and align `client/design/README.md`. Run `python3 client/scripts/gen_design_tokens.py`, repeat with `--check`, then `python3 -m unittest client/scripts/test_gen_design_tokens.py`. Never hand-edit generated Android XML, Rust or site CSS.
- Remove blur windows on close. Persistent HUDs use blur-0. No extra layers, passes or GPU cost during playback with dialogs closed. Track blur, thermal and power changes. Fall back to baked/opaque surfaces without flashing, leaks or nested blur.
- Test 720p through 4K, ultrawide and foldables via `visual-ux-review`. Keep 48 dp targets (1.5× TV), text contrast ≥4.5:1 (7:1 high contrast), focus ≥3:1 over worst-case covers.
- Derive hints from the latest input via `client/protocol/policy/src/input_glyphs.rs` (retain Moonlight V+ credits). Support Xbox, PlayStation, Nintendo, keyboard and TV remote (OK/Hold OK). Hide hints for touch/mouse. Keep all actions accessible to controllers, remotes, keyboard, touch and screen readers.
- Use “Quit game”. No “Experimental” or mod names. Apply `tools/i18n.py` and its glossary across all 15 languages, including Android TV overrides and desktop JSONL. Use whole-word font fallback. For settings follow `add-setting`.
- Test from repo root with `python3 tools/dev.py cargo --client -- nextest run --profile local -p <crate> --locked`. Add player-facing changes to `client/notes.d/<topic>.md` under `## en` or `## desktop`.
