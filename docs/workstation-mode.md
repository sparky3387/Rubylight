# Workstation Mode

[Rubylight docs](README.md) › [Everyday use](README.md#everyday-use) · [Getting started](getting-started.md) · [Configuration](configuration.md) · [Troubleshooting](troubleshooting.md)

Workstation Mode runs approved apps in a separate Windows child session while someone else uses the PC. A paired Nightjar device connects over mutual TLS 1.3 (`rubylight-work/1`). Invited browsers open `/work/` over HTTPS and stream over WebRTC. Both see only the applications or child desktop shared with them.

**On this page:** [Prerequisites](#prerequisites) · [Guided setup in the console](#guided-setup-in-the-console) · [Manage access and sessions](#manage-access-and-sessions) · [Browser access (`/work/`)](#browser-access-work) · [Limits in Rubylight 8.0](#limits-in-rubylight-80) · [FAQ](#faq)

## Prerequisites

Rubylight checks every requirement locally before opening the Workstation listener:

- **Windows edition:** verified **Windows Pro**, **Windows Education**, or **Windows Enterprise**. Home editions are not supported.
- **Installed service and local sign-in:** Rubylight must run as the installed Windows service (`SYSTEM`) while a user is signed in to the local console session. The unelevated portable host does not start Workstation Mode.
- **Windows child sessions:** child sessions must be enabled before local sign-in, with no leftover child session active.
- **Loopback RDP listener:** Windows Remote Desktop must own the loopback RDP listener.
- **Clipboard history and roaming off:** both **Clipboard history** and **Sync across your devices** must stay off under **Windows Settings → System → Clipboard** for isolated clipboard access.
- **Dedicated free TCP port:** choose an unused port outside Rubylight's streaming range (`47984–48010` by default). The guided setup defaults to **`55421`**.

Before opening the listener, Rubylight unwinds its recovery journal, opens an empty child session to verify the private display, encoder, input, audio, clipboard and device routes, then signs that child session out and confirms cleanup. If any check fails, Workstation stays off and **Workstations** in the console explains what needs attention.

## Guided setup in the console

Workstation Mode is off by default and configured directly from the local Rubylight web console (`https://localhost:47990`):

1. Open **Workstations** in the console navigation.
2. Review **Readiness and isolation checks**. Where Windows permits a safe fix, select **Repair** to review the exact change and apply it without touching unrelated system settings, then select **Refresh**.
3. Open **Setup**, enable Workstation Mode, and confirm or adjust:
   - **Port:** dedicated TCP port for the `rubylight-work/1` mutual TLS 1.3 listener (default `55421`).
   - **Approved applications:** add up to **32** local Windows executables (`.exe`) that Workstation sessions may launch. Paired devices can only launch or close apps from this local allowlist.
   - **Shared folders (optional):** add up to **32** local folders (read-only or read/write; drive roots are blocked) for verified file browsing and transfers.
   - **Audio playback, microphone and presentation options:** opt in to isolated audio playback (requires verified non-default virtual speakers), isolated microphone forwarding from controllers with Microphone permission, and optional **Full desktop** presentation inside the child session.
4. Select **Enable & verify Workstation Mode** (or **Save changes** once enabled; **Save draft** saves edits without enabling). Rubylight validates the paths, ACLs and port, saves the configuration atomically, and **hot-starts Workstation Mode immediately without restarting the Rubylight service**.

Shared-folder edits apply live while a workstation is running with an incremented policy revision. Port, application-list or capability changes wait until the workstation is idle so active work is never interrupted.

## Manage access and sessions

Open **Workstations** in the console to manage device grants, inspect live sessions and viewers, review workstation-scoped processes, set idle policies, and pick a resource profile (**Balanced**, **Protect local gaming**, **Workstation priority**, or **Custom**).

- **No access by default:** every device starts with **no** Workstation access, including existing paired devices, the first paired device, devices with **Everything**, and devices with **Host control**.
- **Explicit per-device grants:** select **Edit access** for a device and grant only the rights it should hold: **View**, **Control**, **Terminal** (limited-user shell inside the child session), **Clipboard read / write**, **Files read / write**, **Audio playback**, **Notifications**, **Internet (WAN) access**, and **Local approval**.
- **Multi-app and optional Full desktop:** launch, switch, and close multiple approved applications concurrently across independent windows on Nightjar Desktop and Android. Switching from app windows to **Full desktop** inside the child session requires explicit viewer consent whenever viewers are attached (either disconnect them or reauthorize the exact live audience).
- **Pinned input:** keyboard, pointer, native scroll wheel, and native stylus/pen input (`PT_PEN` pressure, tilt, barrel, and eraser) target only approved workstation surfaces inside the child session. On Nightjar Desktop, **`Ctrl+Alt+Shift+R`** always releases input locally.
- **Clipboard and shared folders** support text up to 1 MiB in UTF-16, images up to 32 MiB, and file offers. Shared folders also support browsing, uploads, downloads, SHA-256 verification and resuming interrupted transfers.
- **Display sizing and orientation:** resize, scale (`100–500%` DPI), or rotate (`0°`, `90°`, `180°`, `270°`) the child session display directly from Nightjar Desktop, Android, or `/work/`.

### Choose what happens when you step away

The default **Preserve indefinitely** keeps applications and background jobs running after the last device disconnects. **Auto-detach idle attachments** disconnects remote devices after the chosen period of inactivity and leaves those applications running.

**End workstation after idle timeout** signs out the child session. Its timer starts when the last controller or viewer leaves. Reconnecting stops the timer and the next disconnect starts a new one. Save your work before disconnecting if you enable this option.

### Send a file through the clipboard

On the controlling Nightjar device, open **Work → Files → Send file via clipboard** and choose a file. Rubylight requires both **Clipboard write** and **Files write** on that device. Nightjar sends only the selected file. Turning on text or image sync does not automatically send files.

In the other direction, copy a file in the workstation and accept its offer in Nightjar. Choose where to save it. The device needs both **Clipboard read** and **Files read**. Removing either required permission cancels the transfer.

### Invite a paired viewer

1. In the PC console, give the other paired device permission to view the workstation.
2. On the controlling device, open **Work → Overview** and choose **Invite viewer** (**Invite viewers** on Android). Choose **Invite** next to the device name. If it is missing, refresh the list and check the device’s view permission.
3. On the invited device, open the same PC in Nightjar and choose **Watch** within 60 seconds. Approve on the PC if prompted.

Viewers can watch the shared presentation. Only the controller can send input or transfer files. Choose **Remove** next to a viewer to end that visit. To prevent later invitations, turn off the device’s view permission in the PC console.

### Move between devices

- Choose **Disconnect** to leave applications running. Use **Resume** on a permitted device to return.
- To take over an active workstation, choose **Continue here** on the new device. It needs a **Control** grant. If the PC asks for approval, accept there. Once the handoff succeeds, input from the previous controller stops.
- **Hand off control** on the current controller releases control. The next permitted device can then use **Resume**. A viewer must disconnect before requesting control.
- **Emergency disconnect** on the PC cuts off all active streams and keeps saved permissions. To prevent a device from returning, revoke its access in the console.

## Browser access (`/work/`)

Workstation Mode can also be opened in a browser over an isolated WebRTC session at:

```text
https://<PC address>:47991/work/
```

`/work/` runs on the separate public/guest HTTPS listener (default TCP port `47991`, i.e. base port + 2), never on the admin console port (the console port returns `404` for `/work/`). It is isolated from the console, `/play/`, and `/guest/`: admin console cookies and gaming invite links cannot open it.

On the controlling Nightjar Desktop or Android device, open **Work → Overview → Invite browser**. Open the HTTPS address shown there on a trusted device, then choose **Create code** in Nightjar. Use **Show code** or **Copy code** to enter it on that page. Keep the code separate from the address. Nightjar hides the code until you ask to see it and excludes copied invitation codes from automatic Work and gaming clipboard sync.

The code works once. The visit expires up to one hour after the code was created. Viewing uses the invited presentation. Taking control requires approval on the PC. While the original controller is still connected, open **Browser access** and choose **End browser access** to cancel the code or disconnect the browser. Closing Nightjar alone can leave a browser viewer connected until expiry. After control moves to another device, use emergency disconnect on the PC if needed.

- Authorization uses single-use expiring invite codes via `/work/auth` and signaling via `/work/signal` (`rubylight.work.v1`).
- Supports scoped viewer and locally approved controller sessions with live video, isolated Opus audio playback, keyboard/pointer/scroll input, bidirectional text/image clipboard and file offers, shared-folder browsing and SHA-256 verified file transfer, single-panel display sizing, explicit viewer consent on Full desktop switches, and instant WebSocket cutoff on revocation.
- Open `/work/` over HTTPS so granted clipboard features run in a browser secure context.

## Limits in Rubylight 8.0

These limits apply to the Windows child session.

- **Displays.** You can change the resolution, scale (`100–500%`) and orientation of one virtual monitor while connected. You cannot add a second monitor.
- **Audio.** You can listen to approved apps when playback is enabled. When **Isolated microphone** is enabled in setup, a controller with **Microphone** permission can forward its microphone into the workstation through a private virtual capture endpoint; the host PC's physical microphone is never used.
- **Security keys.** WebAuthn and FIDO2 key forwarding is disabled pending verification with a physical key.

## FAQ

**Does Workstation Mode show my local desktop?**
No. It streams approved applications (or, when explicitly enabled and confirmed, the isolated child desktop) inside the verified Windows child session while someone else uses or plays on the local desktop. The ordinary **Desktop** entry under **Games** shares the current Windows session.

**Do I need to edit a JSON file or restart the service to turn it on?**
No. Configure Workstation Mode directly under **Workstations → Setup** in the Rubylight web console. Saving applies atomically and starts the Workstation listener without restarting the service.

**Why do isolation checks fail?**
Confirm you are on Windows Pro, Education, or Enterprise, running the installed Rubylight service (not portable), signed in locally with Windows child sessions enabled before sign-in, with no leftover child session, Windows Remote Desktop owning the loopback RDP listener, and both Windows clipboard history and roaming disabled. Use the guided **Repair** actions in **Workstations** where offered, then **Refresh**.

If a check stays blocked, record the check name and the message beside it. If the host log contains a `Workstation helper refused command` entry with `stage="open_err"`, include its `role` and `reason` with your report. For example, `owner_sign_in` points to Windows child sign-in, while `owner_microphone` points to the microphone route. A separate warning about shared audio devices can appear alongside a sign-in or display failure. You can share these fields without posting account names or the full log.

**Does background gaming use Workstation Mode?**
Workstation is the default background game mode. If Windows isolation checks fail (or isolated game audio and controllers remain unverified), the game stays closed rather than sharing the console desktop. For supported controller-only games, you can explicitly choose the **Co-op helper** in the game's settings ([background streams](nucleus-coop.md#background-streams)).
