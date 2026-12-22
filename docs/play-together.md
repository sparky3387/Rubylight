# Play together

[Rubylight docs](README.md) › [Play together](README.md#play-together) · [Guests from other devices](multiclient.md) · [Guests in the browser](browser-guests.md) · [Co-op and background streaming](nucleus-coop.md)

Rubylight has several ways for more than one person to use the PC. They differ in who sees what and what each person needs.

## Pick the way that fits

| You want | Use | Everyone sees | They need |
| --- | --- | --- | --- |
| A friend joins the game you are playing, on their own device | [Guests from other devices](#guests-from-other-devices) | The same picture | A paired device with Nightjar or Moonlight |
| A friend far away plays along with Nightjar, with no PIN and no port forwarding | [Invite a friend over the internet](#invite-a-friend-over-the-internet) | The same picture | Nightjar and your link |
| A friend watches or plays along without installing anything | [Guests in the browser](#guests-in-the-browser) | The same picture | A browser and your link |
| Each player has their own picture in a split-screen game | [Co-op with Nucleus Co-op](#split-screen-co-op) | Their own instance of the game | A paired device each, and a Nucleus Co-op handler for the game |
| You play a supported game while someone else uses the PC | [Background streaming](#background-streaming) | You see the game and they see the desktop | A controller, paired device and the explicitly selected co-op helper |
| You move your game to another of your devices, or add a second screen | [Your own devices](#your-own-devices) | Your game | Your paired devices |

## Guests from other devices

A second paired device that joins the running game becomes a **guest** of the device playing: it sees the same picture, hears the same sound and gets a controller of its own as the next player. The keyboard and mouse stay with the player unless they hand them over.

1. Under **All settings → Games → Play together**, set **When another device joins the running game** to **Ask the player** (or **Let in without asking**). It is off by default, so your own devices move between each other without anyone answering.
2. The friend selects the running game in Nightjar and presses **Join**, or starts the running app in Moonlight.
3. You let them in from Nightjar or the console's **Home**, and can change what they may do, kick or block them at any time.

Each guest gets an encoder of its own, so every guest adds load on the GPU. Up to four guests can join, and if the session owner switches monitors live (`Ctrl+Alt+Shift+F1`–`F12`), joined guests follow automatically. [Guests from other devices](multiclient.md) has the details.

## Invite a friend over the internet

**Invite a friend** on the console's **Home**, or the **Guests** page of Nightjar's Control Center, makes a link such as `rubylight://invite#...` for one person. Their Nightjar opens it, or takes it pasted under **Add PC**, pairs as a guest without a PIN and finds your PC over the internet; you are asked before they join the game. The link works once and ends after a day by default, and the friend's device gets guest rights only and is unpaired when the invite ends. [Invite a friend over the internet](multiclient.md#invite-a-friend-over-the-internet) has what it needs and what it gives.

## Guests in the browser

While you stream a game in the console's **Stream** page, an invite link lets up to four friends watch in their browsers, view only or with a controller, or with keyboard and mouse if you allow it. They need no app, account or pairing, and connect straight to your PC with no relay in between. Tight 2-frame per-guest send queues keep a slow viewer from delaying your stream, 12-second handover grace with trickle ICE rides out brief Wi-Fi drops, late-joining guests get the current client-side cursor immediately, and **Kick** and **Revoke** end a guest's or a link's access.

It needs the WebRTC server on. For friends on the internet, pick **Guests are → On the internet** in the **Invite** dialog: Rubylight asks your router to forward the guest ports, puts your public address in the link and shows what the router did, so there is nothing to type. The friend's browser shows a certificate warning to accept once. [Guests in the browser](browser-guests.md) has the setup and what must be reachable.

## Split-screen co-op

For games that [Nucleus Co-op](https://github.com/SplitScreen-Me/splitscreenme-nucleus) supports, Rubylight runs one instance of the game for each player and streams each instance's picture, sound and controller to its own device, up to four players. You download Nucleus Co-op yourself; Rubylight shows the game with a **(Co-op)** entry once it has a handler, and **Home** shows who plays in which slot. A player who steps away keeps their slot for two minutes.

Every instance runs the whole game, so co-op needs a PC that can run the game several times at once. [Co-op and background streaming](nucleus-coop.md) has the setup and the limits.

## Background streaming

**Workstation** is the default background game mode. This build cannot verify isolated game audio and controllers, so it leaves the game closed. For a supported game, [select and save Co-op helper](nucleus-coop.md#background-streams) explicitly. Rubylight never switches automatically.

The helper runs one game instance with controller input. The person at the PC keeps the desktop, keyboard and mouse and sees a notification when the game starts. Audio may still play on the PC if no virtual playback device is available. Games with anti-cheat cannot use this mode. See [Background streaming](configuration.md#background-streaming).

## Couch Party Audio

When multiple Nightjar devices share a session, **Couch Party Audio** lets each player tune their own mix without changing what anyone else hears:

- **Game and voice balance.** Adjust game volume and party voice volume independently, and choose voice ducking (**Off**, **Subtle −6 dB** or **Clear −12 dB**) so game sound dips when someone speaks.
- **Per-guest mix.** Mute, scale or stereo-pan each guest individually; your own microphone is always excluded from your mix so you never hear echo. Solo streams at default settings bypass the mixer completely with zero added latency or allocations.
- **Play audio on this PC too.** The session owner can mirror game audio to the PC's physical speakers or AV receiver live from Nightjar's Party Audio controls, or turn on **Play audio on this PC too** (`play_audio_on_pc`) per game, per device or globally in the console (ignoring global virtual speakers when enabled). A crash-safe recovery journal (`party-audio-recovery.json`) restores Windows' default playback device cleanly when the stream ends or after a crash.

See [Couch Party Audio](native-api.md#couch-party-audio-audioparty) for the control protocol and native API details.

## Your own devices

- **Continue here** (Nightjar) moves the running game's stream to the device in your hand; the game keeps running.
- **Stream here too** (Nightjar) shows the running game on a second device as well.
- **Dual screen** (Nightjar) streams a second display of the PC to the same device.
- **Disconnect** on one device and starting the game on another resumes it there, with any Moonlight client.

See [Displays](features.md#displays) and [Control from a client](features.md#control-from-a-client).
