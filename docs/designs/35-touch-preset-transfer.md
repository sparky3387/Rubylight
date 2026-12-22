# Android touch preset transfer (Nightjar #433)

Players can move saved controls between Android installations without replacing settings or pairing keys. Backup and sync already owns the document picker, password dialogs and background I/O. Full restore replaces entire preference stores, including omitted sections. A partial schema-1 backup would therefore risk data loss.

## Boundaries and behavior

- Use the existing BackupCrypto envelope and a separate .njpresets document. Its only payload field, `touchPresetsV1`, holds rows of ID, name, update time, landscape and portrait. A missing orientation is null. Full restore requires schemaVersion and sections. Neither path accepts the other payload.
- Read only live PadNamedPresets metadata and exact orientation keys from osc_modern. The ordinary reader falls back to the other orientation and the broad key filter includes bindings, history and trash. Exclude active layouts, host and device identifiers, credentials and all other stores. Names and button labels are player text.
- Bound both directions to 8 MiB encrypted, 128 rows and 128 KiB per layout. Require canonical layouts, unique safe IDs and complete switch targets. Resolve both actions across the collection, including cycles, before offering any write.
- Preview additions and renamed conflicts. Allocate fresh IDs, reserve deleted IDs for Undo and recheck conflicts on approval. Commit additions together in one editor on the I/O worker. Report failures, including failed persistence. Android can expose in-memory changes even if the disk write fails. Cancellation or leaving the preview makes no changes.
- Keep the Android document actions. Stage the encrypted export in private cache before opening the system picker. Only an opaque random token goes in saved state so Android can recreate the activity while the picker is open. Delete staging on consumption, failure or cancellation and expire abandoned files.

## Direct transfer with a paired PC

- Backup and sync owns a foreground attempt. Use the Files online paired PC picker and native capabilities. Check the selected UUID, paired status, address and pinned identity again before queueing. Require only upload to send and only download to list and fetch. Leave busy Files transfers alone.
- Use one FileTransferController per attempt and private temporary ciphertext. Send the generated document name and report the PC’s final name, including any collision suffix. Never expose a share intent or accept a path. No host, protocol, catalog, vault, sync or streaming changes.
- Show only .njpresets files. Confirm the selection and check its metadata again. Reject empty or oversized entries before queueing. The existing Rust download_listed sink limits writes to the declared size. Require a matching DONE row and exact file length before asking for the password and showing the ordinary preview. Never apply automatically.
- Cancel on leaving or recreating the screen. Discard partial files and late callbacks. Retry starts a fresh selection. Test missing capabilities, changed identities and files, busy Files, bounds, collisions, cancellation, cleanup, single preview and document picker recreation.

## Verification and rollback

Run Android JVM tests for selection, both file types, passwords, bounds, malformed data, remapping, collisions, cancellation and store preservation. Check translations and architecture. Before release, exercise both pickers, cancellation and Files round-trip on Android. The integrator reviews the combined change. Reverting the Android actions, codec and translations leaves imported entries as ordinary editable presets. Players can delete them individually. Older versions cannot import the document.
