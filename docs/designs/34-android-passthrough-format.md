# Android passthrough format

On a Fire TV that reports both PCM and Dolby, a player can ask for the Dolby format their receiver decodes. Android alone has this direct playback path. Passthrough stays off. Under Audio → More, show the global format picker only with passthrough enabled on Android 10 or later. Automatic (including unknown values) keeps the native order of PCM, E-AC3, then AC3. Dolby adds about 30 ms before receiver buffering. Returning to Automatic or disabling passthrough takes effect next launch.

At each launch, resume or reconnect, use the actual audio renderer selected after PC and game overrides. Silent and input-only sessions send zero. For an explicit choice, intersect Android’s direct playback bits with just AC3 or just E-AC3 for stereo or 5.1, otherwise send zero. Both existing RTSP dialects retain their host capability and confirmation checks. No new wire fields, PC changes, locks or midstream switches. Roaming within a session keeps the negotiated codec. Other devices use their own settings.

After a successful start, check audio stats once for an explicit request. If Opus is active, explain whether the output or layout was incompatible or the PC did not confirm the requested codec. Renderer failures keep the existing startup error.

One Android change owns the catalog, generated outputs, UI, translations, launch path and JVM tests. Verify visibility, defaults, masks, overrides, reconnects and notices. The integrator checks native negotiation and the combined build. On Fire TV, check remote navigation and receiver format with both Dolby choices, then reconnect with an incompatible output.
