# Contributing to Rubylight

Rubylight is a Windows Moonlight host for AMD Radeon and NVIDIA GPUs. Changes that make streaming faster, smoother or more reliable on them are the priority; for other GPUs, [Vibepollo](https://github.com/Nonary/Vibepollo) is the better home.

## Reporting problems

Search the existing issues first, then use the bug or crash form. Attach the support bundle from the console (**Logs → Download support bundle**); it holds the logs and diagnostics needed to reproduce most problems. [Troubleshooting](../docs/troubleshooting.md) covers the common cases.

## Layout

| Path | What it is |
| --- | --- |
| `rust/core` | Portable protocol, state and policy. No vendor SDKs; builds and tests on any OS. |
| `rust/windows` | Windows platform layer: capture, GPU compute, the AMF, NVENC and PyroWave encoders, displays, input, audio. |
| `rust/host` | The `butterpollo` executables: HTTP, RTSP and stream servers, sessions and the console API. |
| `rust/setup` | The installer. |
| `rust/service` | The Windows service, a Cargo workspace of its own with its own version. |
| `rust/drivers` | Rubylight's virtual display driver and its protocol crate, outside the workspace. |
| `rust/vulkan-layer` | The Vulkan layer that offers HDR formats on virtual displays. |
| `rust/web` | The Svelte web console. |
| `rust/tests`, `rust/release` | Hand-run harnesses (independent Moonlight client, soak, release checks). |

[Architecture](../docs/architecture.md) follows a frame through these pieces. `cargo doc --workspace --no-deps --open` builds the API reference.

## Building and checking

[Build Rubylight](../docs/building.md) lists the prerequisites and the SDK environment. The first build fetches and verifies the pinned SDKs:

```powershell
.\rust\build.ps1 -FetchDependencies
```

Before sending a change, run the checks CI runs, in the same shell. Both stages check formatting; Test runs the tests and Lint runs Clippy with warnings denied, for the workspace and the service:

```powershell
.\rust\build.ps1 -FetchDependencies -Stage Test
.\rust\build.ps1 -FetchDependencies -Stage Lint
```

For console changes, also run `npm ci`, `npm run check` and `node --test "*.test.mjs"` in `rust/web`. Changes confined to `rust/core` can be checked anywhere with the subcrate that owns them, for example `cargo test -p butterpollo-media-policy` (the others are `butterpollo-config`, `butterpollo-session`, `butterpollo-input-policy` and `butterpollo-crypto`).

## Expectations for a change

- **Measure latency changes.** Anything on the frame path (capture, colour conversion, encoding, packetization, send) needs before and after numbers from real hardware, recorded in [PERFORMANCE.md](../rust/PERFORMANCE.md). A change does not ship on reasoning alone.
- **Hardware tests are opt-in.** Tests that need a GPU, a display or a controller are `#[ignore]` with a reason; run them with `--ignored` on a suitable machine. Passing ordinary tests is not a hardware result.
- **Never test against the installed service.** Run a development host with `--config-dir` on its own profile and port, as the [Rust guide](../rust/README.md) shows.
- **Keep the crates layered.** Decisions that do not need Windows go in `core`, where they can be tested on any OS; Windows calls go in `windows`; `host` wires them together and has no `unsafe`.
- **Document unsafe code.** Each `unsafe` block says which invariant it relies on in a `// SAFETY:` comment.
- **Update the docs with the behaviour.** User-visible changes update `docs/` and the current section of [RELEASE_NOTES.md](../rust/RELEASE_NOTES.md); new features also go in [docs/features.md](../docs/features.md). Versions change only through `rust/release/bump.py`.

AI-assisted changes are welcome on the same terms: you understand every line, and the tests and measurements above back the claims.

## Pull requests

Keep each pull request to one change with a clear description of what a user would notice, link the issue it fixes, and include screenshots for console changes. Contributions are GPL-3.0-only, like the rest of the project.
