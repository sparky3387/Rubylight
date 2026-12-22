# Rubylight 7.0 design system

The console, `/play`, `/guest`, the scriptless console, the couch menu, tray and setup share a ruby accent. **Obsidian Studio** (dark) and **Alabaster Mineral** (light) provide the base colours. Home and account setup use a warmer background, the media palette stays dark over video, and every status includes a word alongside colour. Keep permanent surfaces flat with subtle dividers. Reserve depth for dialogs, menus and the illustrated devices.

- Tokens: [src/styles/tokens.css](src/styles/tokens.css). Checked by [Tokens.test.mjs](Tokens.test.mjs).
- Components: [src/components/](src/components/). Checked by [Components.test.mjs](Components.test.mjs) and, with Playwright, [Design.browser.cjs](Design.browser.cjs).
- Gallery: `npm run dev`, then open `/design.html` (dev only, not in the build).
- Screenshots: `PLAYWRIGHT_MODULE=<playwright> CHROMIUM_EXECUTABLE=<chrome.exe> node scripts/screenshots.cjs <dir> <label>` writes each page in light and dark, desktop and phone, against fixture data. It never contacts a host. `SHOT_THEMES=dark` and `SHOT_FORMS=360,768,1440` pick themes and widths (a width under 900 shoots the full page), `SHOT_PAGES=/,/devices` picks pages (`/design.html` is the gallery), `SHOT_FULL=1` shoots full desktop pages, `SHOT_AUTH=signed-out` or `SHOT_AUTH=setup` shows the sign-in or first-run setup page, `SHOT_CLICK=Select,"Select all"` clicks those buttons before each shot, `SHOT_CONFIG='{"amd_usage":"auto"}'` adds saved settings to the fixture, `SHOT_COOP=missing` (or `failed`, `blocked`, `notice`) sets Nucleus Co-op's folder state, `SHOT_SESSIONS=live` (or `empty`) puts a running stream on the Sessions page (or clears its history), and `SHOT_CLIPS=empty` (or `near-full`, `recording`, `off`, `pyrowave`) sets the Clips page's Stream DVR state.
- Use `SHOT_HOME=ready`, `fresh`, `fresh-off`, `paired-now` (with `SHOT_WAIT=7000`), `warning` or `streaming` to check Home. For matched fixture shots, set `SHOT_COVER` to a local PNG, JPEG or WebP path and `SHOT_GAME`, `SHOT_DEVICE` and `SHOT_HOST` to the corresponding names. Use `SHOT_CLICK="Stream details"` for charts.
- Nightjar has its own design numbers and amber palette: [client/design/tokens.json](../../client/design/tokens.json), generated into Android, Rust and CSS by `client/scripts/gen_design_tokens.py` ([client/design/README.md](../../client/design/README.md)).

## Tokens

`src/styles/tokens.css` is the only file with raw values. [RawCssValues.test.mjs](RawCssValues.test.mjs) reads every stylesheet, `<style>` block and inline style and fails on a raw colour, shadow, radius, layer or duration anywhere else. The host's other surfaces mirror the palette by value: `rust/host/web/src/console/style.css`, the couch menu's theme, the tray's `status.rs` and setup's `ui_theme.rs`, each with a test against this file.

| Group | Tokens | Rule |
|---|---|---|
| Type | `--text-xs` 13, `--text-sm` 14, `--text` 16, `--text-md` 18, `--text-lg` 22, `--text-xl` 28, `--text-2xl` 40, `--text-hero` 48 | Console controls and body 14, hints 13, touch inputs 16. Use 16–18 for lead text and up to 48 for the live title or pairing PIN. |
| Leading | `--leading-tight` 1.15, `--leading-snug` 1.4, `--leading` 1.5 | Headings tight, controls snug, prose normal. |
| Weight | `--weight-regular` 400, `--weight-medium` 560, `--weight-semibold` 600, `--weight-bold` 680 | Medium for labels and buttons, semibold for emphasis and badges, bold for headings. |
| Tracking | `--tracking-display`, `--tracking-tight`, `--tracking-label` | Console titles use −0.04em and sections −0.02em. The separate player layouts use −0.025em and −0.01em respectively. |
| Fonts | `--font`, `--font-display`, `--mono` | Segoe UI Variable; Cascadia Mono with tabular figures for addresses, paths, keys and numbers (`.num`). |
| Space | `--space-1`..`--space-8`: 4, 8, 12, 16, 24, 32, 48, 64 | Gaps inside a control 8, between fields 16-24, between panels 24, page margins 32-48. |
| Shape | `--radius-xs` 4, `--radius-sm` 8, `--radius` 12, `--radius-lg` 16, `--radius-xl` 24, `--radius-pill` | Key caps 4, chips 8, controls and notices 12, panels, cards and dialogs 16, stages 24, badges and switches pill. |
| Hit target | `--control-height` 44 | Every clickable thing is at least 44 x 44. |
| Shell | `--nav-width` 232 in the console, `--bar-height` 64 | [console.css](src/styles/console.css) scopes desktop dimensions and typography to the admin console and design gallery. |
| Depth | `--edge`, `--shadow`, `--shadow-raised`, `--shadow-pop`, `--shadow-accent` | Use a flat neutral surface for persistent panels and cards. Elevated elements include menus, dialogs and toasts. |
| Rings and marks | `--ring-accent`, `--ring-focus`, `--ring-hollow`, `--ring-media`, `--mark-accent`, `--mark-danger`, `--mark-tab`, `--rule-above`, `--rule-grid` | Fixed geometry in token colours, so a component never writes a shadow of its own. |
| Layers | `--z-below`, `--z-base`, `--z-raised`, `--z-bar`, `--z-sticky`, `--z-dock`, `--z-overlay`, `--z-toast`, `--z-skip` | Ascending in that order. |
| Focus | `--focus`, `--focus-width` 2, `--focus-offset` 2 | `:focus-visible` everywhere, never removed without a replacement. Over media use `--media-focus`. |
| Motion | `--duration-fast` 120 ms, `--duration-base` 200 ms, `--duration-slow` 320 ms; `--ease-standard`, `--ease-enter`, `--ease-exit`, `--ease-spring`; `--pulse-duration`, `--spin-duration`, `--dwell-duration` | Hover and toggles fast, reveals and dialogs base, page changes slow; spring only for switch knobs and focus frames. All durations are 0 under `prefers-reduced-motion`, and pulses and spinners stop. Animate opacity and transform only. |

### Colour

| Role | Tokens | Use |
|---|---|---|
| Surfaces | `--bg`, `--panel`, `--panel-raised`, `--sunken`, `--field` | Page, panels and cards, dialogs and menus, wells and hovers, text fields (paper in light, a recessed well in dark). |
| Home | `--home-bg`, `--home-ink`, `--home-line` | Home, account setup, sign-in and connection recovery in ivory or charcoal. Use the same accessible accent, focus and status colours as the console. |
| Text | `--ink`, `--ink-2`, `--muted` | Primary, secondary, hints and labels. |
| Lines | `--line`, `--line-strong` | Dividers and panel borders, control borders. |
| Accent | `--accent`, `--accent-strong`, `--accent-ink`, `--accent-soft`, `--accent-line`, `--accent-text` | Ruby: one primary action per view, selection, the on switch, the current page in the rail. Text in the accent colour uses `--accent-text`. |
| Status | `--ok`, `--warn`, `--danger`, each with `-soft` and `-line`; `--live` | Text and icons in the status colour on its soft tint with its line as the border, or on a surface. |
| Washes | `--wash`, `--wash-accent` | A panel that leads a page: a quiet vertical wash, or a ruby one from its top corner. |
| Media | `--media-bg`, `--media-panel`, `--media-panel-raised`, `--media-ink`, `--media-ink-2`, `--media-line`, `--media-idle`, `--media-ok`, `--media-warn`, `--media-danger`, `--media-accent` (+ `-strong`, `-ink`, `-text`), `--media-focus`, `--media-viz-1`..`-4`, `--media-scrim` (+ `-soft`, `-strong`), `--media-wash`, `--media-wash-side`, `--media-glow`, `--media-edge`, `--media-shadow`, `--media-black` | Dark media surfaces for `/play` and `/guest`, including controls drawn over video. |
| Brand | `--brand`, `--brand-ink` | The app icon's fixed ruby and the mark on it (`BrandMark`), the same in both themes. Actions use the accent, not these. |
| Fixed | `--qr-paper`, `--qr-ink`, `--mask-solid` | A QR code is black on white in both themes; the opaque stop of a fade mask. |
| Other | `--skeleton`, `--scrim` | Loading placeholders, dialog backdrops. |

Every text colour reaches 4.5:1 on every surface it is drawn on, in both themes and on the media planes; focus rings, control outlines and the `viz` colours reach 3:1. `Tokens.test.mjs` lists the pairs: add a pair there when you draw text on a new background. The `system` dark block must equal the `dark` block (the test checks it).

## Shell

The rail lists Home, Games, Workstations, Devices, Settings and Help. Advanced folds away the less frequent tools. The PC name, address, copy control, version and Sign out sit at the foot of the rail. The command bar offers Search (Ctrl+K), the live session link and the theme switch. Below 860 px a sticky bar holds the brand, Search and a menu with navigation and theme controls.

On Home, PC status opens readiness details. The first device gets a pairing code and PIN instructions. A paired, idle PC shows where to start play. A live session leads with the game, receiving device and connection health. Keep warnings visible, with short routes to pair a device, check Workstation setup and browse Games.

## Components

| Component | Use it for | Notes |
|---|---|---|
| `Button` | Actions. `primary` (one per view), `secondary`, `ghost`, `danger`; `busy`; `href` makes a link. | Label says the outcome ("Unpair", not "OK"). |
| `Panel` | A titled page section; `flush` for tables and lists, `collapsible` for advanced. | |
| `Card` | One item in a collection (device, app, check); `href` makes the whole card one link, `selected`, `media`, `footer`. | No other controls inside a linked card. |
| `Field` + `Input` / `Select` | A labelled control with hint or error. Give the control and the Field the same `id`; pass `invalid` and `describedby`. | Select is native for keyboard and touch. |
| `Toggle` | A labelled on/off setting (`role="switch"`). `settings/Switch` is the bare variant for setting rows. | |
| `StatusPill` | The state of one thing: idle, ready, streaming, busy, warning, error, offline. | Always shows a word; streaming and busy pulse. The tint carries its status line as the border. |
| `Badge` | Tags and counts that are not states ("HEVC", "Applies after a restart", "New"). | |
| `Banner` | A state or problem on a page or section, with its fix as `actions`. `live` announces it (`alert` for danger). | Toasts (`notify`) are for passing confirmations only. |
| `Dialog` | Confirmation and short focused tasks. Native modal: focus trapped, Escape closes, focus returns. `dismissible={false}` while saving. | For yes/no confirmations call `confirm()` from `lib/feedback`. |
| `Tabs` | Switching views inside one page. One tab stop; arrows, Home, End. | Links between pages use a nav with `aria-current`, like Settings categories. |
| `Table` | Data with columns. Scrolls in a named, focusable region on narrow screens; `numeric` cells align right. | Children are `<thead>` and `<tbody>`. |
| `EmptyState` | Nothing here yet: an icon, a title, one sentence and the next step. | |
| `PageHeader` | The page's h1, a one-line subtitle and up to two `actions`. | Actions sit on the title's line, centred on it; on a phone they go under the subtitle. |
| `BrandMark` | The app icon's mark (white R on `--brand`), the same as the tray, setup and favicon. | Decorative; the name sits beside it. |
| `AuthLayout` | Pages before the console: sign in, setup, cannot connect. One card under the mark. | |
| `Skeleton` | Content loading for more than a moment: text lines, a block or a circle. One `label` per region. | `LoadState` stays for load failures with Retry. |
| `Icon` | The console's 24-pixel stroke icons. | |
| `CopyButton` | Copies a value such as an address or a path and confirms it with a toast. `label` is read out and shown as the tooltip. | |
| `PathPicker` | Browses the host's folders for a program, a file or a folder and fills the text field it wraps. | Escape closes it, like a menu. |
| `overview/SessionDisplay` | An illustrated monitor with the idle landscape, or a monitor and handheld with a folded ruby bookmark during streaming. | Both screens render the same library cover. Never capture a stream frame or the Windows desktop. |
| `overview/LiveCommandStage` | The current game, receiving device and reported stream health in the selected console theme. | Stream details reveals charts for the active device. Session actions groups diagnostics, disconnect and available game controls. Show per-device controls when multiple streams are present. |
| `overview/TelemetrySparklines`, `overview/PipelineTimeline` | The stage's traces (frame rate, bitrate, host frame time) and the time a new picture spends in capture, convert, encode, and pace and send. | `Sparkline` takes `fit` (the values' own range, never narrower than a fifth of the top) and `area`. Match the theme using focus, success, warning and accent tokens. |
| `devices/PairingCinema` | The pairing flow's frame: a rail of three steps and one sentence for the current one, around `PairPanel`. | The step follows the host (`pairing-steps.ts`): a waiting PIN request, a device that paired. Never timed. |
| `devices/AccessChoice` | What a device may do, as tier cards: one radio group, the whole card is the radio. | The first device gets Everything, so the choice shows from the second on. Work access requires a separate permission in Workstations. |
| `QuickSwitcher` | The command palette (`Ctrl+K`, `⌘K`, Search in the bar): pages, host actions, diagnostics, games with covers, devices with their state, settings. | What it lists is `lib/quick-switch-70.ts`. An action that writes asks first (`confirm()`), or leads to the panel that does. |
| `devices/DisplayTopologyCanvas` | The display map: every display drawn to scale where Windows puts it, numbered, with a list beside it that carries the mode, scale, HDR, Primary, Virtual or Physical and the display a device streams. | Read-only in 7.0: it shows where Windows puts the displays and arranges nothing. There is no dragging, no keyboard arranging and nothing to save; arranging stays in Windows' display settings, and the map says so. Geometry is `display-topology.ts` over `/api/display-devices`; a host that reports no places gets a row of equal tiles and a note. The list is the accessible form, the map is `aria-hidden`. |
| `library/GameStudioHeader` | A small cover, launcher, game name, state, stream-profile badges, Launch and Edit cover. | Use the console theme. The art comes first in the document so the cover transition can find it. |
| `library/OverrideCascadeCards` | One card per overridable stream setting: the deciding layer's tag (`Custom for this device`, `App override`, `From Device`, `Inherited from Host`), the value, the chain of layers with each one's value, a control for the page's own layer and `Reset to inherited`. | Resolution is `override-cascade.ts`, in the host's order; keys come from the catalog's `override_allowed` (`schema/overrides.gen.ts`). The cards write nothing themselves: the page saves its layer. |
| `styles/media-plane.css` | `.media-plane` on a page's `<main>` points the theme tokens at the `--media-*` palette, so shared components draw on the dark stage in either theme. `/play` and `/guest` use it. | It goes on `main`, not on `html`: the theme selectors on `:root[data-theme]` would win there. |
| `play/PlayPairCard`, `play/PlayLibrary`, `play/PlayErrorCard` | The play page shows the PIN and pairing steps, a grid with small covers and a focus outline, or a failure with Try again. | Sized in `em` from the page's `clamp(18px, 1.5vw, 32px)`, inside a 5 % TV-safe margin. Everything a remote reaches carries `data-nav`. |
| `play/PlayDock` | The stream's controls on one deck at the bottom of the picture: Back to game, Full screen, Sound, Stats, then Disconnect and the one danger control, Quit game. Opened by holding Back, Escape or the pad's left centre button, or from the handle at the top edge. | Solid media surfaces over a plain scrim: no blur over video. Controls are 44 px or taller, toggles say On or Off and carry `aria-pressed`. |
| `play/PlayStatsCapsule` | FPS, Mbps, round trip and the picture received, top right over the stream. | The browser's own `getStats()` (`lib/webrtc/stats.ts`), asked once a second only while it shows; nothing from the host. Tabular figures, `aria-live="off"`. |
| `play/PlayGlyphBar` | The control hints of the input last used: Xbox, PlayStation or Nintendo glyphs, keyboard keys or a remote's OK and Back (`play-input-source.ts`). | Nothing for touch and mouse. Each hint is read out as one phrase ("Hold View: Menu"). |
| `guest/GuestJoinCard` | The guest page before the picture: name and Join, Joining, Waiting for the host, and the endings (You left, The stream stopped, This link no longer works). | Shows what the host said; a browser's own WebRTC error folds under Details. |
| `dvr/DvrLivePanel`, `dvr/ClipsPanel` | The Clips page's Stream DVR: the live state in a word with the replay buffer or recording timer, Save clip and Start or Stop recording; then the clips quota (`dvr/DvrMeter`, warning from 90 %), the clips folder and the saved clips (`dvr/ClipsTable`) with Preview (`dvr/ClipPreview`), Download and Delete. | Words in `dvr/dvr-view.ts`: each refusal reason is one plain sentence, and a disabled button keeps its place with that sentence as its tooltip. Off links to the Instant replay setting. |
| `settings/DisclosureMeta` | Pills after a folded group's title: `N settings`, `M customized` (accent), `K unsaved` (warn). | Passed to `Disclosure` as its `facts` snippet. |

## Rules

- States: every view that loads has a skeleton or loading line, an error with Retry (`LoadState` or a danger `Banner`) and an empty state with the next step.
- Plain language: say what happens and what to do ("No audio output. Turn on a speaker..."), not internal names. Config keys only behind "Show config keys".
- Keyboard: everything reachable with Tab, operable with Enter or Space, visible focus. Composite widgets use `rovingIndex` from `lib/design/keys.ts`.
- Labels: every control has a visible label or an `aria-label`; icons alone get `label`.
- Layout: the page column is at most 1500 px; prose and forms keep to 70 ch; two-column forms collapse below 760 px; no horizontal page scroll at 360 px. Use logical properties (`padding-inline`, `margin-inline-start`, `inset-inline-end`, `text-align: start`).
- Styling: tokens only (`RawCssValues.test.mjs`). Component styles stay scoped; shared classes live in `base.css` (`.num`, `.muted`, `.eyebrow`) and `forms.css` (`.input`, `.select`, `.table`, `.facts`, `.notice`, `.stack`, `.row`).
- Media: nothing but the media palette over game art and video, and no `backdrop-filter` over a playing video (`/play`, `/guest`): a blur there costs frames on the device that decodes.
- Notices: `.notice` is a paragraph, so links and code flow in the sentence. Built from parts (an icon or a `<span>` of text, then a button or link), it lines them up in a row.
- Disclosures: every `<summary>` gets the shared chevron after its label from `base.css` (turns when open, hover colour, focus ring). Don't restyle the marker per page; a summary with its own `<svg>` icon gets no chevron.
- Claims and labels follow the product rules: no "Experimental" anywhere in the UI, never hardware generations in hints.
