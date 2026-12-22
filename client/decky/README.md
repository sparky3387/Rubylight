# Nightjar Decky Loader Plugin

A native SteamOS Quick Access Panel plugin for [Decky Loader](https://decky.xyz/) that lets Steam Deck players manage and launch Nightjar streams without leaving Steam Gaming Mode.

## Features

- **Paired PC discovery** — Reads Nightjar's existing Flatpak config (`~/.var/app/io.github.ramazankara.nightjar/config/nightjar`) or native Linux config (`~/.config/nightjar`) without duplicating credentials or requiring a second pairing step.
- **Live reachability & running game status** — Queries paired PCs concurrently over pinned mutual-TLS HTTPS (`/serverinfo` and `/applist`, verifying each PC's pinned certificate SHA-256) with a short timeout and HTTP fallback so the Quick Access Panel never freezes.
- **Wake-on-LAN** — Sends standard 102-byte WoL magic packets using Nightjar's saved MAC addresses and subnet broadcasts for offline PCs.
- **One-tap launch & resume** — Starts Nightjar Flatpak directly into a running game (`flatpak run io.github.ramazankara.nightjar stream <host> <app>`), a PC's library (`--host <host>`), or the Nightjar launcher.
- **One-tap Flatpak update check & install** — Checks `flatpak remote-ls --updates` for `io.github.ramazankara.nightjar` and applies available updates non-interactively from the Quick Access Panel.

## Prerequisites

1. **SteamOS / Steam Deck** with [Decky Loader](https://decky.xyz/) installed.
2. **Nightjar Flatpak** (`io.github.ramazankara.nightjar`) installed and paired with at least one PC (see [Steam Deck guide](../docs/steam-deck.md)).

## Build

Requires Node.js 22.18+ or 23.6+ (for `npm test`) and npm:

```bash
cd client/decky
npm install
npm run build
```

This compiles `src/` into `dist/index.js` using `@decky/rollup`.

## Install on Steam Deck

Copy the plugin directory contents into Decky Loader's plugin folder (`~/homebrew/plugins/Nightjar/`):

```bash
mkdir -p ~/homebrew/plugins/Nightjar
cp plugin.json package.json main.py ~/homebrew/plugins/Nightjar/
cp -r dist py_modules ~/homebrew/plugins/Nightjar/
```

Then restart Decky Loader (or reload plugins from Decky's Developer menu):

```bash
sudo systemctl restart plugin_loader
```

Open the Steam Quick Access menu (`...` button), open the Decky plug icon, and select **Nightjar**.

In Gaming Mode, the plugin creates a Steam shortcut named **Nightjar (Decky)** on first launch so the stream opens in front of Steam. It updates that shortcut with your selected PC and game each time. If you rename or remove it, the plugin creates a new shortcut on the next launch.

## Development & Tests

Run the TypeScript check and Python backend unit tests:

```bash
cd client/decky
npm run typecheck
python3 -m unittest discover -s tests -v
```

## Architecture

- `main.py` — Decky Loader async `Plugin` entrypoint (`get_status`, `get_hosts`, `wake_host`, `launch_host`, `resume_game`, `check_flatpak_update`, `apply_flatpak_update`).
- `py_modules/nightjar_decky/` — Zero-dependency Python standard-library backend (`config.py`, `host_probe.py`, `wol.py`, `flatpak.py`, `launcher.py`).
- `src/` — React + TypeScript Quick Access Panel UI built against `@decky/api` and `@decky/ui`.

Architectural reference: [punktfunk/punktfunk](https://github.com/punktfunk/punktfunk) (`clients/decky`, MIT / Apache-2.0).
