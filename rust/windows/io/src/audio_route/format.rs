//! Shared-mode `WAVEFORMATEXTENSIBLE` builders and format matching helpers.
use super::{
    FormatChange, Journal, hooks,
    journal::partition_pending_formats,
    pending,
    policy::{Endpoint, Policy, SpeakerLayout, endpoints, full_range_mask},
    save,
};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use windows::{Win32::Media::Audio::*, core::GUID};

/// Minimal subset of `Policy` needed for format probing/application (mockable in tests).
pub(super) trait FormatPolicy {
    fn format(&self, id: &str) -> Result<Vec<u8>>;
    fn set_format(&self, id: &str, bytes: &[u8]) -> Result<()>;
    /// The endpoint's configured physical and full-range speaker masks, with `None` for any
    /// key Windows has not stored.
    fn speaker_layout(&self, _id: &str) -> Result<SpeakerLayout> {
        Ok(SpeakerLayout::default())
    }
    fn set_speakers(&self, _id: &str, _mask: u32) -> Result<()> {
        Ok(())
    }
    /// Restores both `PhysicalSpeakers` and `FullRangeSpeakers` verbatim (`Some(v)` -> `VT_UI4`,
    /// `None` -> `VT_EMPTY`).
    fn restore_speaker_layout(&self, _id: &str, _layout: SpeakerLayout) -> Result<()> {
        Ok(())
    }
}

impl FormatPolicy for Policy {
    fn format(&self, id: &str) -> Result<Vec<u8>> {
        Policy::format(self, id)
    }
    fn set_format(&self, id: &str, bytes: &[u8]) -> Result<()> {
        Policy::set_format(self, id, bytes)
    }
    fn speaker_layout(&self, id: &str) -> Result<SpeakerLayout> {
        Policy::speaker_layout(self, id)
    }
    fn set_speakers(&self, id: &str, mask: u32) -> Result<()> {
        Policy::set_speakers(self, id, mask)
    }
    fn restore_speaker_layout(&self, id: &str, layout: SpeakerLayout) -> Result<()> {
        Policy::restore_speaker_layout(self, id, layout)
    }
}

/// The speaker mask a format describes: an extensible format's own mask, else the
/// standard layout for its channel count. None when it has no known layout.
pub(super) fn channel_mask(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < size_of::<WAVEFORMATEX>() {
        return None;
    }
    // SAFETY: `bytes` was just checked to hold a whole WAVEFORMATEX, and the read is unaligned.
    let format = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<WAVEFORMATEX>()) };
    if format.wFormatTag == 65534 && bytes.len() >= size_of::<WAVEFORMATEXTENSIBLE>() {
        // SAFETY: `bytes` was just checked to hold a whole WAVEFORMATEXTENSIBLE, and the read is
        // unaligned.
        let mask =
            unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<WAVEFORMATEXTENSIBLE>()) }
                .dwChannelMask;
        if mask != 0 && mask.count_ones() == u32::from(format.nChannels) {
            return Some(mask);
        }
    }
    match format.nChannels {
        2 => Some(3),
        6 => Some(0x3f),
        8 => Some(0x63f),
        12 => Some(0x2d63f),
        _ => None,
    }
}

/// Writes `PhysicalSpeakers` (`mask`) and `FullRangeSpeakers` (`full_range_mask(mask)`) and
/// logs the transition from `previous`. Returns `true` when `set_speakers` succeeded.
pub(super) fn set_speakers_logged(
    policy: &dyn FormatPolicy,
    id: &str,
    previous: SpeakerLayout,
    mask: u32,
) -> bool {
    let expected_full_range = full_range_mask(mask);
    match policy.set_speakers(id, mask) {
        Ok(()) => {
            tracing::info!(
                previous_physical = ?previous.physical.map(|m| format!("{m:#x}")),
                previous_full_range = ?previous.full_range.map(|m| format!("{m:#x}")),
                mask = %format!("{mask:#x}"),
                full_range = %format!("{expected_full_range:#x}"),
                "virtual audio sink speaker layout set to match its format"
            );
            true
        }
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                mask = %format!("{mask:#x}"),
                "could not set the virtual audio sink's speaker layout; apps may render stereo into surround"
            );
            false
        }
    }
}

/// Makes the virtual sink's Windows speaker layout (`PhysicalSpeakers` and
/// `FullRangeSpeakers`) match its mix `format`. Steam's driver takes a 7.1 mix format while
/// its speaker setup stays stereo, and hosts upgrading from 7.9.7 may have `PhysicalSpeakers`
/// written without `FullRangeSpeakers`, so the speaker test and games render stereo into a
/// surround stream (#299). A sink whose physical and full-range masks both match is not
/// written. Returns `true` when the layout was updated; failure is logged and keeps the stream.
pub(super) fn align_speakers(policy: &dyn FormatPolicy, id: &str, format: &[u8]) -> bool {
    let Some(mask) = channel_mask(format) else {
        return false;
    };
    match policy.speaker_layout(id) {
        Ok(current) if current.matches(mask) => false,
        Ok(current) => set_speakers_logged(policy, id, current, mask),
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                "could not read the virtual audio sink's speaker layout"
            );
            false
        }
    }
}

/// Aligns the virtual sink's speaker layout to `format` and reloads the endpoint graph via
/// `set_format` when the layout changed so Windows' audio engine picks up the new speaker
/// configuration even on the format-match fast path (#299).
pub(super) fn align_speakers_and_reload(policy: &dyn FormatPolicy, id: &str, format: &[u8]) {
    if align_speakers(policy, id, format)
        && let Err(error) = policy.set_format(id, format)
    {
        tracing::warn!(
            error = %format!("{error:#}"),
            "could not reload virtual audio sink format after updating its speaker layout"
        );
    }
}

/// Surround channel-count fallback ladder (`12 -> 8 -> 6`; `8 -> 6`; `6`; `2`).
pub(super) fn fallback_channels(channels: usize) -> Result<&'static [usize]> {
    match channels {
        2 => Ok(&[2]),
        6 => Ok(&[6]),
        8 => Ok(&[8, 6]),
        12 => Ok(&[12, 8, 6]),
        _ => bail!("virtual audio requires stereo, 5.1, 7.1 or 7.1.4"),
    }
}

/// What Steam Streaming Microphone's driver copies between its pins as it is:
/// channels, rate, container and valid bits, and whether samples are float.
pub(super) fn sample_layout(bytes: &[u8]) -> (u16, u32, u16, u16, bool) {
    assert!(
        bytes.len() >= size_of::<WAVEFORMATEX>(),
        "audio format shorter than WAVEFORMATEX"
    );
    // SAFETY: `bytes` was just checked to hold a whole WAVEFORMATEX, and the read is unaligned.
    let format = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<WAVEFORMATEX>()) };
    let float = format.wFormatTag == 3
        || (format.wFormatTag == 65534
            && bytes.len() >= size_of::<WAVEFORMATEXTENSIBLE>()
            // SAFETY: `bytes` was just checked to hold a whole WAVEFORMATEXTENSIBLE, and the read
            // is unaligned.
            && unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<WAVEFORMATEXTENSIBLE>()) }
                .SubFormat
                .data1
                == 3);
    (
        format.nChannels,
        format.nSamplesPerSec,
        format.wBitsPerSample,
        valid_bits(bytes),
        float,
    )
}

/// "2 ch 48000 Hz 32-bit PCM", for the log.
pub(super) fn describe_format(bytes: &[u8]) -> String {
    let (channels, rate, bits, valid, float) = sample_layout(bytes);
    let depth = if valid == bits {
        format!("{bits}-bit")
    } else {
        format!("{valid}-in-{bits}-bit")
    };
    format!(
        "{channels} ch {rate} Hz {depth} {}",
        if float { "float" } else { "PCM" }
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sample {
    Float32,
    Pcm32,
    Pcm24In32,
    Pcm24,
    Pcm16,
}
impl Sample {
    pub(super) fn bits(self) -> (u16, u16) {
        match self {
            Self::Float32 | Self::Pcm32 => (32, 32),
            Self::Pcm24In32 => (32, 24),
            Self::Pcm24 => (24, 24),
            Self::Pcm16 => (16, 16),
        }
    }
}

const SUBFORMAT_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const SUBFORMAT_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

/// Whether `bytes` is already a usable 48 kHz standard PCM or IEEE float format
/// with `target_channels` channels (matching what `Loopback` captures cleanly).
pub(super) fn is_usable_virtual_format(bytes: &[u8], target_channels: usize) -> bool {
    if bytes.len() < size_of::<WAVEFORMATEX>() {
        return false;
    }
    // SAFETY: `bytes` was just checked to hold a whole WAVEFORMATEX, and the read is unaligned.
    let format = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<WAVEFORMATEX>()) };
    let channels = format.nChannels;
    let rate = format.nSamplesPerSec;
    let tag = format.wFormatTag;
    let bits = format.wBitsPerSample;
    let cb_size = format.cbSize;
    if usize::from(channels) != target_channels || rate != 48_000 {
        return false;
    }
    let (standard, float) = match tag {
        1 => (true, false),
        3 => (true, true),
        65534 if cb_size >= 22 && bytes.len() >= size_of::<WAVEFORMATEXTENSIBLE>() => {
            // SAFETY: `bytes` was just checked to hold a whole WAVEFORMATEXTENSIBLE, and the read
            // is unaligned.
            let extended =
                unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<WAVEFORMATEXTENSIBLE>()) };
            let subformat = extended.SubFormat;
            if subformat == SUBFORMAT_PCM {
                (true, false)
            } else if subformat == SUBFORMAT_IEEE_FLOAT {
                (true, true)
            } else {
                (false, false)
            }
        }
        _ => (false, false),
    };
    standard && matches!(bits, 16 | 24 | 32) && (!float || bits == 32)
}

pub(super) fn virtual_format(channels: usize, sample: Sample, side: bool) -> Vec<u8> {
    let (bits, valid_bits) = sample.bits();
    let format = WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: 65534,
            nChannels: channels as u16,
            nSamplesPerSec: 48000,
            nAvgBytesPerSec: 48000 * channels as u32 * u32::from(bits / 8),
            nBlockAlign: channels as u16 * (bits / 8),
            wBitsPerSample: bits,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: valid_bits,
        },
        dwChannelMask: match channels {
            6 if side => 0x60f,
            6 => 0x3f,
            8 => 0x63f,
            // 7.1.4: 7.1 and TFL TFR TBL TBR (`audio_ext::CHANNEL_MASK_714`).
            12 => 0x2d63f,
            _ => 3,
        },
        SubFormat: if sample == Sample::Float32 {
            SUBFORMAT_IEEE_FLOAT
        } else {
            SUBFORMAT_PCM
        },
    };
    // SAFETY: `format` is a live packed WAVEFORMATEXTENSIBLE with no padding, so all its bytes are
    // initialised.
    unsafe {
        std::slice::from_raw_parts(
            (&format as *const WAVEFORMATEXTENSIBLE).cast(),
            size_of::<WAVEFORMATEXTENSIBLE>(),
        )
        .to_vec()
    }
}

pub(super) fn valid_bits(bytes: &[u8]) -> u16 {
    // Policy::format has already checked the native format's allocation size.
    // SAFETY: callers pass bytes from Policy::format or virtual_format, which hold at least a whole
    // WAVEFORMATEX, and the read is unaligned.
    let format = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<WAVEFORMATEX>()) };
    if format.wFormatTag == 65534 && bytes.len() >= size_of::<WAVEFORMATEXTENSIBLE>() {
        // SAFETY: `bytes` was just checked to hold a whole WAVEFORMATEXTENSIBLE, and the read is
        // unaligned.
        let extended =
            unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<WAVEFORMATEXTENSIBLE>()) };
        // SAFETY: both fields of the union are u16, so any bits are a valid value.
        let bits = unsafe { extended.Samples.wValidBitsPerSample };
        if bits > 0 && bits <= format.wBitsPerSample {
            return bits;
        }
    }
    format.wBitsPerSample
}

pub(super) fn virtual_formats(channels: usize, preferred_bits: u16) -> Result<Vec<Vec<u8>>> {
    if !matches!(channels, 2 | 6 | 8 | 12) {
        bail!("virtual audio requires stereo, 5.1, 7.1 or 7.1.4");
    }
    let samples = if channels == 2 {
        // Retain the old host's stereo preference, including spatial audio.
        [
            Sample::Pcm24In32,
            Sample::Pcm24,
            Sample::Pcm16,
            Sample::Float32,
            Sample::Pcm32,
        ]
    } else {
        [
            Sample::Float32,
            Sample::Pcm32,
            Sample::Pcm24In32,
            Sample::Pcm24,
            Sample::Pcm16,
        ]
    };
    let mut output = Vec::new();
    // Match the playback device's valid depth first. A rejected format must
    // not prevent capturing an otherwise usable virtual speaker endpoint.
    for preferred in [true, false] {
        for sample in samples {
            if (sample.bits().1 == preferred_bits) != preferred {
                continue;
            }
            output.push(virtual_format(channels, sample, false));
            if channels == 6 {
                output.push(virtual_format(channels, sample, true));
            }
        }
    }
    Ok(output)
}

/// File in `directory` recording the host package version that last successfully ran
/// `SetDeviceFormat` on a host-owned virtual audio sink (#226).
const VIRTUAL_FORMAT_VERSION_FILE: &str = "virtual-audio-format-version.txt";

pub(super) fn virtual_format_version_path(directory: &Path) -> PathBuf {
    directory.join(VIRTUAL_FORMAT_VERSION_FILE)
}

/// Returns whether the persisted virtual-audio format version stamp matches `host_version`.
pub(super) fn virtual_format_version_matches(directory: &Path, host_version: &str) -> bool {
    let expected = host_version.trim();
    if expected.is_empty() {
        return false;
    }
    let Ok(contents) = std::fs::read_to_string(virtual_format_version_path(directory)) else {
        return false;
    };
    contents.trim() == expected
}

/// Persists `host_version` atomically in `directory` after `SetDeviceFormat` succeeded on a
/// host-owned virtual sink. Failures are logged and ignored so a missing or read-only directory
/// never breaks audio acquisition.
fn write_virtual_format_version(directory: &Path, host_version: &str) {
    if !directory.is_dir() {
        tracing::warn!(
            directory = %directory.display(),
            "skipping virtual audio format version stamp because the state directory does not exist"
        );
        return;
    }
    let stamp = virtual_format_version_path(directory);
    if let Err(error) =
        butterpollo_session::state::atomic_write(&stamp, host_version.trim().as_bytes())
    {
        tracing::warn!(
            path = %stamp.display(),
            error = %format!("{error:#}"),
            "could not persist virtual audio format version stamp"
        );
    }
}

/// Whether `directory` currently has an unrestored playback recovery journal on `id`
/// (for example a reconnect after teardown could not restore defaults off the virtual sink
/// while a game may still be running on it).
fn has_pending_route_on(directory: &Path, id: &str) -> bool {
    pending(directory).is_some_and(|pending| {
        pending.applied.eq_ignore_ascii_case(id)
            || pending
                .format
                .as_ref()
                .is_some_and(|format| format.id.eq_ignore_ascii_case(id))
            || pending
                .retired_formats
                .iter()
                .any(|format| format.id.eq_ignore_ascii_case(id))
    })
}

/// Returns whether `id` names a host-owned virtual playback sink in `available` (e.g. Steam
/// Streaming Speakers), whose 48 kHz mix format is retained across teardown.
pub(super) fn is_host_owned_virtual_sink_in(available: &[Endpoint], id: &str) -> bool {
    available.iter().any(|endpoint| {
        endpoint.id.eq_ignore_ascii_case(id)
            && (endpoint.virtual_sink
                || butterpollo_media_policy::audio_defaults::host_owned(
                    &endpoint.name,
                    &endpoint.adapter,
                ))
    })
}

fn is_host_owned_virtual_sink(id: &str) -> bool {
    endpoints().is_ok_and(|available| is_host_owned_virtual_sink_in(&available, id))
}

pub(super) fn apply_virtual_format(
    policy: &Policy,
    id: &str,
    channels: usize,
    bits: u16,
    directory: &Path,
    journal: &mut Journal,
) -> Result<usize> {
    let host_version = env!("CARGO_PKG_VERSION");
    let refresh_host_version = (journal
        .format
        .as_ref()
        .is_none_or(|fmt| !fmt.id.eq_ignore_ascii_case(id))
        && !journal
            .retired_formats
            .iter()
            .any(|fmt| fmt.id.eq_ignore_ascii_case(id))
        && !virtual_format_version_matches(directory, host_version)
        && !has_pending_route_on(directory, id)
        && is_host_owned_virtual_sink(id))
    .then_some(host_version);
    apply_virtual_format_with_version(
        policy,
        id,
        channels,
        bits,
        directory,
        journal,
        hooks::mark_audio,
        refresh_host_version,
    )
}

/// Try `channels` and lower surround channel counts (`12 -> 8 -> 6`) on `id`.
///
/// Snapshots `journal.format` before mutating it and restores + re-saves the
/// previous journal entry if every candidate is rejected, so teardown always
/// sees the last actually-applied format rather than a rejected candidate.
pub(super) fn apply_virtual_format_with(
    policy: &dyn FormatPolicy,
    id: &str,
    channels: usize,
    bits: u16,
    directory: &Path,
    journal: &mut Journal,
    mark_audio: impl Fn(bool) -> Result<()>,
) -> Result<usize> {
    apply_virtual_format_with_version(
        policy, id, channels, bits, directory, journal, mark_audio, None,
    )
}

/// Like [`apply_virtual_format_with`], and when `refresh_host_version` is `Some(version)` on a
/// fresh host-owned virtual-sink acquire whose persisted stamp does not match `version`, forces
/// a single one-shot `align_speakers` + `set_format` refresh even when the retained format and
/// speaker layout already match (#226). The stamp is written only after `set_format` succeeds.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_virtual_format_with_version(
    policy: &dyn FormatPolicy,
    id: &str,
    channels: usize,
    bits: u16,
    directory: &Path,
    journal: &mut Journal,
    mark_audio: impl Fn(bool) -> Result<()>,
    refresh_host_version: Option<&str>,
) -> Result<usize> {
    let counts = fallback_channels(channels)?;
    let previous = journal.format.clone();
    let previous_retired = journal.retired_formats.clone();
    let prev_disk_journal = pending(directory);
    let refresh_version = refresh_host_version.filter(|version| {
        journal
            .format
            .as_ref()
            .is_none_or(|fmt| !fmt.id.eq_ignore_ascii_case(id))
            && !journal
                .retired_formats
                .iter()
                .any(|fmt| fmt.id.eq_ignore_ascii_case(id))
            && !virtual_format_version_matches(directory, version)
            && !has_pending_route_on(directory, id)
    });
    let current = policy.format(id)?;
    // Partition any existing pending recoveries between `id` (`prev_for_id`, preserving
    // earliest `before`/`speakers_before`) and other endpoints (`retired_for_other`), so
    // negotiating `id` never overwrites an unrelated endpoint's pending rollback (#299).
    let (prev_for_id, retired_for_other) =
        partition_pending_formats(&previous_retired, previous.as_ref(), id);
    let prev_speakers = prev_for_id.as_ref().and_then(|prev| prev.speakers_before);
    let prev_speaker_rollback_pending = prev_for_id
        .as_ref()
        .is_some_and(|prev| prev.speaker_rollback_pending);
    let initial_speakers = match policy.speaker_layout(id) {
        Ok(layout) => Some(layout),
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                "could not read audio sink speaker layout before format update; skipping speaker layout mutation"
            );
            None
        }
    };
    let rollback_on_failure =
        |journal: &mut Journal, wrote_journal: bool, speakers_mutated: bool| {
            let mut speaker_rollback_failed = false;
            if speakers_mutated
                && let Some(layout) = initial_speakers
                && let Err(error) = policy.restore_speaker_layout(id, layout)
            {
                speaker_rollback_failed = true;
                tracing::warn!(
                    error = %format!("{error:#}"),
                    physical = ?layout.physical.map(|m| format!("{m:#x}")),
                    full_range = ?layout.full_range.map(|m| format!("{m:#x}")),
                    "failed to restore virtual audio sink speaker layout after rejected format"
                );
            }
            // Restore the previous applied format so an unapplied/rejected candidate
            // or stale `speakers_before` is never left in memory or `audio-recovery.json`.
            // When speaker rollback failed, keep a pending `FormatChange` carrying
            // `speakers_before` and `speaker_rollback_pending = true` so recovery retries
            // until `restore_speaker_layout` succeeds (even on host-owned virtual sinks),
            // while keeping unrelated endpoints' pending recoveries in `retired_formats`.
            if speaker_rollback_failed {
                journal.retired_formats = retired_for_other.clone();
                journal.format = Some(match prev_for_id.as_ref() {
                    Some(prev) => FormatChange {
                        id: prev.id.clone(),
                        before: prev.before.clone(),
                        applied: prev.applied.clone(),
                        speakers_before: prev.speakers_before.or(initial_speakers),
                        speaker_rollback_pending: true,
                    },
                    None => FormatChange {
                        id: id.to_owned(),
                        before: current.clone(),
                        applied: current.clone(),
                        speakers_before: prev_speakers.or(initial_speakers),
                        speaker_rollback_pending: true,
                    },
                });
            } else {
                journal.format = previous.clone();
                journal.retired_formats = previous_retired.clone();
            }
            let default_journal = Journal::default();
            if speaker_rollback_failed {
                if let Err(save_error) = save(directory, journal) {
                    tracing::warn!(
                        error = %format!("{save_error:#}"),
                        "failed to persist pending speaker rollback after rejected format"
                    );
                }
            } else if wrote_journal
                && let Err(save_error) = save(
                    directory,
                    prev_disk_journal.as_ref().unwrap_or(&default_journal),
                )
            {
                tracing::warn!(
                    error = %format!("{save_error:#}"),
                    "failed to restore audio recovery journal after rejected format"
                );
            }
        };
    journal.retired_formats = retired_for_other.clone();
    journal.format = Some(match prev_for_id.as_ref() {
        Some(prev) => prev.clone(),
        None => FormatChange {
            id: id.to_owned(),
            before: current.clone(),
            applied: Vec::new(),
            speakers_before: prev_speakers,
            speaker_rollback_pending: prev_speaker_rollback_pending,
        },
    });
    let mut last_error = None;
    let mut wrote_journal = false;
    let mut speakers_mutated = false;
    for &target in counts {
        // If the endpoint is already in a usable 48 kHz standard PCM/IEEE float
        // format with the target channel count, keep it without calling
        // `policy.set_format()` (re-setting an active endpoint can stall ~2 s
        // and invalidate running games' WASAPI clients, #226) while preserving
        // any existing journaled `before` format. If Windows' speaker layout
        // (physical or full-range) drifted from the format (#299), or this is
        // the first fresh acquire on a new host version (#226), reload once.
        if is_usable_virtual_format(&current, target) {
            // Reload `set_format` when Windows' speaker layout was already drifted
            // before this call (not merely mutated by a rejected higher-channel candidate
            // in an earlier loop iteration), or once after a host version upgrade.
            // Never mutate speakers without a verified pre-mutation snapshot (#299),
            // only populate `speakers_before` when Rubylight actually attempts a speaker
            // mutation (preserving any inherited `prev_speakers`), and always journal
            // `speakers_before` BEFORE calling `set_speakers` even when `before == applied`.
            let mask = channel_mask(&current);
            let drifted =
                initial_speakers.is_some_and(|layout| mask.is_some_and(|m| !layout.matches(m)));
            let current_speakers = if speakers_mutated {
                match policy.speaker_layout(id) {
                    Ok(layout) => Some(layout),
                    Err(error) => {
                        tracing::warn!(
                            error = %format!("{error:#}"),
                            "could not read the virtual audio sink's speaker layout"
                        );
                        None
                    }
                }
            } else {
                initial_speakers
            };
            let mutate_speakers = mask
                .zip(current_speakers)
                .filter(|&(m, layout)| !layout.matches(m));
            let rollback_read_failed = speakers_mutated && current_speakers.is_none();
            let speakers_before = if mutate_speakers.is_some() || rollback_read_failed {
                prev_speakers.or(initial_speakers)
            } else {
                prev_speakers
            };
            journal.format = Some(match prev_for_id.as_ref() {
                Some(prev) => FormatChange {
                    id: prev.id.clone(),
                    before: prev.before.clone(),
                    applied: current.clone(),
                    speakers_before,
                    speaker_rollback_pending: prev_speaker_rollback_pending || rollback_read_failed,
                },
                None => FormatChange {
                    id: id.to_owned(),
                    before: current.clone(),
                    applied: current.clone(),
                    speakers_before,
                    speaker_rollback_pending: rollback_read_failed,
                },
            });
            if wrote_journal || mutate_speakers.is_some() || rollback_read_failed {
                if let Err(error) = save(directory, journal) {
                    rollback_on_failure(journal, wrote_journal, speakers_mutated);
                    return Err(error);
                }
                wrote_journal = true;
            }
            if mutate_speakers.is_some()
                && let Err(error) = mark_audio(true)
            {
                rollback_on_failure(journal, wrote_journal, speakers_mutated);
                return Err(error);
            }
            let speakers_updated = mutate_speakers
                .is_some_and(|(mask, layout)| set_speakers_logged(policy, id, layout, mask));
            if mutate_speakers.is_some() {
                if speakers_updated && !drifted {
                    // Speakers returned cleanly to `initial_speakers` after a rejected
                    // higher-channel attempt; drop the temporary `speakers_before` when no
                    // prior pending speaker rollback existed on this endpoint.
                    if let Some(fmt) = journal.format.as_mut()
                        && !fmt.speaker_rollback_pending
                        && fmt.speakers_before != prev_speakers
                    {
                        fmt.speakers_before = prev_speakers;
                        save(directory, journal)?;
                    }
                } else if !speakers_updated && speakers_mutated {
                    // Failed to restore or write the fallback speaker layout after a rejected
                    // higher-channel attempt mutated speakers (even when `initial_speakers` had
                    // drifted from `current`): ALWAYS arm `speaker_rollback_pending` with
                    // `speakers_before` so host-owned teardown never discards the journal and
                    // leaves the rejected layout behind (#299).
                    if let Some(fmt) = journal.format.as_mut() {
                        if fmt.speakers_before.is_none() {
                            fmt.speakers_before = prev_speakers.or(initial_speakers);
                        }
                        fmt.speaker_rollback_pending = true;
                    }
                    save(directory, journal)?;
                }
            }
            let needs_speaker_reload = speakers_updated && drifted;
            if needs_speaker_reload || refresh_version.is_some() {
                if let Some(version) = refresh_version
                    && !needs_speaker_reload
                {
                    tracing::info!(
                        version,
                        target_channels = target,
                        format = %describe_format(&current),
                        "refreshing retained virtual audio sink format once for host version"
                    );
                }
                match policy.set_format(id, &current) {
                    Ok(()) => {
                        if let Some(version) = refresh_version {
                            write_virtual_format_version(directory, version);
                        }
                    }
                    Err(error) => {
                        tracing::warn!(
                            error = %format!("{error:#}"),
                            "could not reload virtual audio sink format"
                        );
                    }
                }
            } else {
                tracing::debug!(
                    target_channels = target,
                    format = %describe_format(&current),
                    "virtual audio sink already matches requested format; skipping set_format"
                );
            }
            return Ok(target);
        }
        let candidates = match virtual_formats(target, bits) {
            Ok(candidates) => candidates,
            Err(error) => {
                rollback_on_failure(journal, wrote_journal, speakers_mutated);
                return Err(error);
            }
        };
        for desired in candidates {
            let desired_mask = channel_mask(&desired);
            let current_speakers = if initial_speakers.is_none() {
                None
            } else if speakers_mutated {
                policy.speaker_layout(id).ok()
            } else {
                initial_speakers
            };
            let mutate_speakers = desired_mask
                .zip(current_speakers)
                .filter(|&(mask, layout)| !layout.matches(mask));
            {
                let fmt = journal
                    .format
                    .as_mut()
                    .context("virtual audio format is not owned")?;
                fmt.applied = desired.clone();
                if mutate_speakers.is_some() && fmt.speakers_before.is_none() {
                    fmt.speakers_before = prev_speakers.or(initial_speakers);
                }
            }
            if let Err(error) = save(directory, journal) {
                rollback_on_failure(journal, wrote_journal, speakers_mutated);
                return Err(error);
            }
            wrote_journal = true;
            if let Err(error) = mark_audio(true) {
                rollback_on_failure(journal, wrote_journal, speakers_mutated);
                return Err(error);
            }
            // Align PhysicalSpeakers + FullRangeSpeakers BEFORE SetDeviceFormat so
            // Windows' audio engine builds the endpoint graph for the new surround
            // speaker layout on the first switch (#299). Skip speaker mutation when
            // reading the pre-mutation speaker layout failed or speakers already match.
            if let Some((mask, layout)) = mutate_speakers {
                speakers_mutated |= set_speakers_logged(policy, id, layout, mask);
            }
            match policy.set_format(id, &desired) {
                Ok(()) => {
                    let applied = policy.format(id)?;
                    let applied_mask = channel_mask(&applied);
                    let final_speakers =
                        initial_speakers.and_then(|_| policy.speaker_layout(id).ok());
                    let post_needs_speakers = applied_mask
                        .zip(final_speakers)
                        .is_some_and(|(mask, layout)| !layout.matches(mask));
                    let rollback_unverified =
                        speakers_mutated && initial_speakers.is_some() && final_speakers.is_none();
                    {
                        let fmt = journal.format.as_mut().unwrap();
                        fmt.applied = applied.clone();
                        if (post_needs_speakers || rollback_unverified)
                            && fmt.speakers_before.is_none()
                        {
                            fmt.speakers_before = prev_speakers.or(initial_speakers);
                        }
                        if rollback_unverified {
                            fmt.speaker_rollback_pending = true;
                        }
                        if !post_needs_speakers
                            && prev_speakers.is_none()
                            && !fmt.speaker_rollback_pending
                            && initial_speakers.is_some()
                            && final_speakers == initial_speakers
                        {
                            // A rejected higher-channel candidate mutated speakers earlier,
                            // then a lower-channel format switch succeeded and returned the
                            // speaker layout back to `initial_speakers`; drop temporary
                            // `speakers_before` so non-virtual teardown preserves subsequent
                            // user speaker changes (#299).
                            fmt.speakers_before = None;
                        }
                    }
                    save(directory, journal)?;
                    if post_needs_speakers {
                        align_speakers_and_reload(policy, id, &applied);
                        let after_post = policy.speaker_layout(id).ok();
                        let still_mismatched = applied_mask.is_some_and(|mask| {
                            after_post.is_none_or(|layout| !layout.matches(mask))
                        });
                        let mut post_dirty = false;
                        if let Some(fmt) = journal.format.as_mut() {
                            if speakers_mutated
                                && still_mismatched
                                && after_post != initial_speakers
                            {
                                if !fmt.speaker_rollback_pending {
                                    fmt.speaker_rollback_pending = true;
                                    post_dirty = true;
                                }
                                if fmt.speakers_before.is_none() {
                                    fmt.speakers_before = prev_speakers.or(initial_speakers);
                                    post_dirty = true;
                                }
                            } else if prev_speakers.is_none()
                                && !fmt.speaker_rollback_pending
                                && initial_speakers.is_some()
                                && after_post == initial_speakers
                                && fmt.speakers_before.is_some()
                            {
                                fmt.speakers_before = None;
                                post_dirty = true;
                            }
                        }
                        if post_dirty {
                            save(directory, journal)?;
                        }
                    }
                    if let Some(version) = refresh_version {
                        write_virtual_format_version(directory, version);
                    }
                    return Ok(target);
                }
                Err(error) => last_error = Some(error),
            }
        }
    }
    rollback_on_failure(journal, wrote_journal, speakers_mutated);
    Err(last_error.context("no usable virtual audio format")?)
        .with_context(|| format!("setting {channels}-channel virtual speaker format"))
}

/// Gives the virtual sink `id` a `channels`-channel shared-mode format without touching any
/// default device, and returns the format it had, for `restore_sink_format`. For test tooling:
/// a stream's own route does this for itself, but it also takes over the defaults.
pub fn set_sink_channels(id: &str, channels: usize) -> Result<Vec<u8>> {
    let policy = Policy::new()?;
    let before = policy.format(id)?;
    let mut last_error = None;
    for desired in virtual_formats(channels, valid_bits(&before))? {
        match policy.set_format(id, &desired) {
            Ok(()) => return Ok(before),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.context("no usable virtual audio format")?)
        .with_context(|| format!("setting {channels}-channel virtual speaker format"))
}

/// Puts back what `set_sink_channels` returned.
pub fn restore_sink_format(id: &str, format: &[u8]) -> Result<()> {
    Policy::new()?.set_format(id, format)
}
