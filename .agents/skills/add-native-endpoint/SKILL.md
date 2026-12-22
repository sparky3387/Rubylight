---
name: add-native-endpoint
description: Add a paired HTTPS Native API v1 endpoint with permissions, fixtures and Nightjar support.
---

# Native API v1

Keep `/api/native/v1` additive. Preview `python3 tools/scaffold.py native-endpoint <name> --method get --permission list --dry-run` with the intended method and permission. Omit `--dry-run` to write.

1. Export types from `client/protocol/native-api/src/lib.rs`. Requests deny unknown fields. Responses ignore unknown fields and use snake_case enums with `#[serde(other)] Unknown`. Keep JSON fixtures under `client/protocol/native-api/tests/fixtures/`, LF only.
2. Keep pure validation and state projection in `rust/core/session/src/native.rs` or its modules. Put the handler under `rust/host/web/src/native_api/`. Register in `native_api.rs` (`router`, `capabilities`). Offload blocking I/O with `tokio::task::spawn_blocking`.
3. Authenticate only via the paired TLS certificate on streaming HTTPS (`caller(&h, &c)?`). No console auth, cookies or tokens. Recheck permissions and Host control on each request via `require`, `require_host_control` or `require_view_or_launch`. Cap POST at `MAX_BODY` (16 KiB). Accept JSON, text/plain or empty (`{}`). Return `application/json; charset=utf-8` and `Cache-Control: no-store`.
4. Advertise the feature via `rubylight_native_api::feature`. Wire `Feature` and `with_native` under `client/protocol/policy/src/http/`, Android `feature_key` and Java `HostCapabilities`. Add the call in `client/protocol/client/src/http/native.rs` and both apps.
5. Document contract, permissions and errors in `docs/native-api.md`. Register tests under `tests/host/tests/nvhttp_parity/native_tests/` for fixture bytes, no-store and 403 (`permission_required` or `host_control_required`).

Test `rubylight-native-api`, `nightjar-policy`, `nightjar-core` and `butterpollo-session`. On Windows test `butterpollo-web` and run `python tools/dev.py cargo -- nextest run --locked -p butterpollo-host-tests --test nvhttp_parity`.
