---
name: visual-ux-review
description: Render and inspect UI, demos, websites and READMEs for visual and accessibility regressions.
---

# Visual review

Render each affected surface. Inspect every screenshot directly. Withhold approval for missing captures or defects. Report the screenshot, theme and viewport. Recheck fresh captures after fixes.

## Capture

- In `rust/web/`, run `node --test Tokens.test.mjs Components.test.mjs`, `node scripts/screenshots.cjs <out-dir> <label>` and `Design.browser.cjs`. Check live streaming, Workstations, displays, game profiles, QR, command palette, settings and design. Include Playwright states for /play, /guest and /work (join, active controls, stats, multi-window and takeover). Light/dark at 390 and 1440 px.
- Render Couch Menu focus, cards and sliders at 720p and 1080p. Capture Windows installer welcome, progress, gamepad, pairing and tray in both themes.
- In `client/design/prototype/`, run `node tokens-css.mjs`, `node check-tokens.mjs`, `node shoot.mjs` and `python check-contrast.py`. Cover Home, Control Center, settings and pairing across Night/Day/OLED/high contrast, reduced motion, German, remote/gamepad and lens/live/baked tiers.
- Desktop uses `client/protocol/desktop-ui/src/shot.rs` and UI tests at 1280×800, 720p and 4K. Include German and Japanese. Android uses `client/scripts/demo/capture-stills.ps1` and `client/scripts/emulator-smoke.py`. Check 393/412 dp, 1×/1.3×/2× fonts, both landscapes, cutouts, handheld, 1080p TV, virtual controls and overlay transitions.
- Websites at 360/768/1440 px, both themes. Run `python3 site/build.py` or `node client/site/preview.mjs` and `node client/site/check-links.mjs` (all pages including German, non-video assets <6 MB). For READMEs use `client/scripts/demo/readme-preview.ps1` at 393/1440 px.

## Reject

- Inconsistent typography/spacing, clipping, overlap, horizontal overflow, hidden rows or truncated German/CJK/large text.
- Contrast below 4.5:1 text (7:1 high contrast) or 3:1 focus on worst-case covers. Targets below 44 px square on web or 48 dp on Nightjar (1.5× TV). Missing focus, stale glyphs or touch/mouse hints.
- Nested blur, flicker, pulses despite reduced motion or residual blur, shadow or layers over closed-overlay video.
- “Experimental”, mod names, non-original game art, missing credits or synthetic stats without a DEMO label.
