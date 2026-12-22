# Nightjar

Edit only `Rubylight/client/`. Follow Rubylight's root `AGENTS.md`. Search `docs/code-map.md` for the focused test.

- Keep Android and desktop in sync except touch controls. Share decisions in `protocol/policy` via JNI. Gate extras by `HostCapabilities`, never brand. Never work around third-party host bugs. See `nightjar-parity`.
- Gate Linux and Windows by `target_os`. Regenerate Metal after `.spv` changes with `protocol/desktop-media/src/metal/generate.py`.
- Prefer measured defaults. Follow `add-setting` for `protocol/policy/settings.toml`, migrations and translations. Regenerate outputs, never edit them. Verify design tokens with `python3 scripts/gen_design_tokens.py --check`.
- For debug arm64 builds use `-PabiFilters=arm64-v8a -PrustProfile=android-dev`. JVM tests support `-PtestShard=k/4`.
- Keep `com.butterpollo.client` and its signing key unchanged. Never print or commit signing secrets. Follow `release-prep` for signing and Play.
