---
name: add-setting
description: Add, change, migrate or retire host or Nightjar settings.
---

# Settings

Prefer measured defaults, merge related switches and hide irrelevant ones. Explain benefit, cost and when to change in two short sentences, stream-breaking warnings first. No “Experimental”. Edit catalogs and regenerate outputs. Migrate or clear stored values and never reuse retired keys.

## Host

1. `python3 tools/scaffold.py setting <key> --type bool --default true --group "…" --label "…" --description "…" --dry-run` prints a template. Set `--extension`, `--settings-30`, `--override-allowed` or `--restart` as applicable.
2. In `rust/core/config/settings.toml` add `[[setting]]`, relevant `[[docs.sections]]` keys, web tiers/groups and Rust order lists (`settings_30_order`, `override_order`, `restart_order`). Use `[retired]` for removals/renames. Keep restart keys aligned with `rust/host/web/src/web/config.rs`. Prefer `rust_accessor` and `validate` to custom parsers.
3. Read effective settings via `rust/host/stream/src/stream/config.rs` only. Precedence is app+device, app, device, host, preset. Update tests in `catalog_parity.rs`, `settings30.rs` and `SettingsSchema.test.mjs`, including counts and extension/override lists.
4. Run `python3 tools/generated_docs.py`. Update topic prose in `docs/configuration.md` and add a fragment under `rust/release/notes.d/`. Test `butterpollo-config` and run `node --test SettingsSchema.test.mjs SettingsHome.test.mjs SettingsTiers.test.mjs` in `rust/web/`.

## Nightjar

1. Link `[[desktop_setting]]` and `[[android_setting]]` in `client/protocol/policy/settings.toml`. Keep shared logic in policy. Run `python3 client/scripts/generate-settings.py`.
2. Desktop needs a `Settings` field, an entry in `SECTION_KEYS` and UI row. Android needs `preferences.xml`, tiers, `PreferenceReader` and updated `ROWS_AT_DEFAULTS` if visible counts change.
3. For `[[retired]]` or `[[renamed]]` update `PreferenceMigrations` and desktop serde aliases or `config/migrate.rs`. Run policy `settings_catalog`, desktop `settings_catalog_parity` and UI tests, Android `SettingsKeysTest` and `SettingsRowCountTest`, and `python3 client/scripts/test_generate_settings.py`.

## Both

Preview `python3 tools/i18n.py apply <spec.json> --dry-run`, then apply across all affected locales including TV overrides and desktop JSONL. Run `python3 tools/i18n.py check`, verify generators with `--check` and run the applicable build tiers.
