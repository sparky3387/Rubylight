//! Unit tests for virtual surround format negotiation, policy ABI validation, and Steam microphone routing.

use super::*;

struct SpeakerRestoreBackend {
    playback: Mutex<[Option<String>; 3]>,
    current_format: Mutex<Vec<u8>>,
    layout: Mutex<SpeakerLayout>,
    fail_read_layout: Mutex<bool>,
    fail_restore_layout: Mutex<bool>,
    set_format_calls: Mutex<Vec<Vec<u8>>>,
    restore_layout_calls: Mutex<Vec<SpeakerLayout>>,
}

impl SpeakerRestoreBackend {
    fn new(applied_id: &str, current_format: Vec<u8>, layout: SpeakerLayout) -> Self {
        Self {
            playback: Mutex::new(std::array::from_fn(|_| Some(applied_id.into()))),
            current_format: Mutex::new(current_format),
            layout: Mutex::new(layout),
            fail_read_layout: Mutex::new(false),
            fail_restore_layout: Mutex::new(false),
            set_format_calls: Mutex::new(Vec::new()),
            restore_layout_calls: Mutex::new(Vec::new()),
        }
    }

    fn current_format(&self) -> Vec<u8> {
        self.current_format.lock().unwrap().clone()
    }

    fn layout(&self) -> SpeakerLayout {
        *self.layout.lock().unwrap()
    }
}

impl RestoreBackend for SpeakerRestoreBackend {
    fn defaults_for(&self, flow: EDataFlow) -> Result<[Option<String>; 3]> {
        Ok(if flow == eRender {
            self.playback.lock().unwrap().clone()
        } else {
            Default::default()
        })
    }
    fn set_default(&self, id: &str, role: ERole) -> Result<()> {
        let index = ROLES.iter().position(|r| *r == role).unwrap();
        self.playback.lock().unwrap()[index] = Some(id.to_owned());
        Ok(())
    }
    fn format(&self, _id: &str) -> Result<Vec<u8>> {
        Ok(self.current_format())
    }
    fn set_format(&self, _id: &str, format: &[u8]) -> Result<()> {
        self.set_format_calls.lock().unwrap().push(format.to_vec());
        *self.current_format.lock().unwrap() = format.to_vec();
        Ok(())
    }
    fn speaker_layout(&self, _id: &str) -> Result<SpeakerLayout> {
        if *self.fail_read_layout.lock().unwrap() {
            bail!("speaker property read failed");
        }
        Ok(self.layout())
    }
    fn restore_speaker_layout(&self, _id: &str, layout: SpeakerLayout) -> Result<()> {
        self.restore_layout_calls.lock().unwrap().push(layout);
        if *self.fail_restore_layout.lock().unwrap() {
            bail!("speaker property write rejected");
        }
        *self.layout.lock().unwrap() = layout;
        Ok(())
    }
}

struct SpyFormatPolicy {
    inner: FakeFormatPolicy,
    dir: Option<PathBuf>,
    reads: std::cell::Cell<usize>,
    fail_first_read: std::cell::Cell<bool>,
    fail_read_layout: std::cell::Cell<bool>,
    fail_set_speakers: std::cell::Cell<bool>,
    fail_speaker_mask: Option<u32>,
    journal_at_set_speakers: std::cell::RefCell<Option<Journal>>,
    marked_at_set_speakers: std::cell::Cell<usize>,
    mark_count: std::rc::Rc<std::cell::Cell<usize>>,
}

impl SpyFormatPolicy {
    fn new(inner: FakeFormatPolicy) -> Self {
        Self {
            inner,
            dir: None,
            reads: std::cell::Cell::new(0),
            fail_first_read: std::cell::Cell::new(false),
            fail_read_layout: std::cell::Cell::new(false),
            fail_set_speakers: std::cell::Cell::new(false),
            fail_speaker_mask: None,
            journal_at_set_speakers: std::cell::RefCell::new(None),
            marked_at_set_speakers: std::cell::Cell::new(0),
            mark_count: std::rc::Rc::new(std::cell::Cell::new(0)),
        }
    }

    fn recording_journal(mut self, dir: &std::path::Path) -> Self {
        self.dir = Some(dir.to_path_buf());
        self
    }
}

impl FormatPolicy for SpyFormatPolicy {
    fn format(&self, id: &str) -> Result<Vec<u8>> {
        self.inner.format(id)
    }
    fn set_format(&self, id: &str, bytes: &[u8]) -> Result<()> {
        self.inner.set_format(id, bytes)
    }
    fn speaker_layout(&self, id: &str) -> Result<SpeakerLayout> {
        let n = self.reads.get();
        self.reads.set(n + 1);
        if (self.fail_first_read.get() && n == 0) || self.fail_read_layout.get() {
            bail!("transient speaker property read failure");
        }
        self.inner.speaker_layout(id)
    }
    fn set_speakers(&self, id: &str, mask: u32) -> Result<()> {
        if let Some(dir) = &self.dir {
            *self.journal_at_set_speakers.borrow_mut() = pending(dir);
        }
        self.marked_at_set_speakers.set(self.mark_count.get());
        if self.fail_set_speakers.get() || self.fail_speaker_mask == Some(mask) {
            bail!("speaker property write {mask:#x} rejected");
        }
        self.inner.set_speakers(id, mask)
    }
    fn restore_speaker_layout(&self, id: &str, layout: SpeakerLayout) -> Result<()> {
        self.inner.restore_speaker_layout(id, layout)
    }
}

fn physical_endpoint(id: &str, name: &str, adapter: &str) -> Endpoint {
    Endpoint {
        id: id.into(),
        name: name.into(),
        description: name.into(),
        adapter: adapter.into(),
        default: false,
        virtual_sink: false,
    }
}

fn speakers_endpoint() -> Endpoint {
    physical_endpoint("{speakers}", "Speakers", "Realtek")
}

fn hdmi_tv_endpoint() -> Endpoint {
    physical_endpoint("{hdmi-tv}", "LG TV", "AMD HDMI")
}

fn journal_for(before: &str, applied: &str) -> Journal {
    Journal {
        before: std::array::from_fn(|_| Some(before.into())),
        applied: applied.into(),
        ..Journal::default()
    }
}

fn policy_with_layout(
    initial: Vec<u8>,
    max_channels: usize,
    layout: SpeakerLayout,
) -> FakeFormatPolicy {
    let policy = FakeFormatPolicy::new(initial, max_channels);
    policy.speakers.replace(layout.physical);
    policy.full_range_speakers.replace(layout.full_range);
    policy
}

#[test]
fn microphone_journal_keeps_playback_restoration_out_of_recording_roles() -> Result<()> {
    let _active = ACTIVE.lock().unwrap();
    let directory = tempfile::tempdir()?;
    assert!(!microphone_owns_recording(directory.path()));
    let journal = butterpollo_media_policy::audio_defaults::MicrophoneDefaults::new(
        std::array::from_fn(|_| Some("physical-mic".into())),
        "steam-mic".into(),
        None,
    );
    butterpollo_session::state::write_json(&microphone_path(directory.path()), &Some(&journal))?;
    assert!(microphone_owns_recording(directory.path()));
    assert_eq!(
        microphone_pending(directory.path())?.unwrap().before,
        journal.before
    );
    // A corrupt JSON journal is quarantined to `.json.corrupt` instead of
    // permanently wedging eCapture recovery.
    std::fs::write(microphone_path(directory.path()), b"{")?;
    assert!(microphone_pending(directory.path()).is_err());
    assert!(!microphone_owns_recording(directory.path()));
    let mut corrupt = microphone_path(directory.path()).into_os_string();
    corrupt.push(".corrupt");
    assert!(std::path::PathBuf::from(corrupt).exists());
    std::fs::write(microphone_path(directory.path()), b"null")?;
    assert!(!microphone_owns_recording(directory.path()));
    Ok(())
}

#[test]
fn steam_microphone_playback_takes_the_recording_format() {
    // Steam's defaults: stereo 48 kHz float playback, mono 44.1 kHz float
    // recording, which the driver copies without converting (issue 56).
    let playback = device_format(2, 48000, Sample::Float32, 3);
    let recording = device_format(1, 44100, Sample::Float32, 4);
    assert_eq!(
        matching_playback_format(&playback, &recording),
        Some(recording.clone())
    );
    assert_eq!(describe_format(&playback), "2 ch 48000 Hz 32-bit float");
    assert_eq!(describe_format(&recording), "1 ch 44100 Hz 32-bit float");
    // Rate, channels or sample type alone differing is a mismatch too.
    for other in [
        device_format(1, 48000, Sample::Float32, 4),
        device_format(2, 44100, Sample::Float32, 3),
        device_format(1, 44100, Sample::Pcm32, 4),
        device_format(1, 44100, Sample::Pcm24In32, 4),
    ] {
        assert!(matching_playback_format(&other, &recording).is_some());
    }
    // The same samples with another speaker mask need no change.
    let same = device_format(1, 44100, Sample::Float32, 0);
    assert_eq!(matching_playback_format(&same, &recording), None);
    assert_eq!(matching_playback_format(&recording, &recording), None);
    assert_eq!(
        describe_format(&device_format(1, 44100, Sample::Pcm24In32, 4)),
        "1 ch 44100 Hz 24-in-32-bit PCM"
    );
}

#[test]
fn steam_microphone_never_adds_gain_to_a_client_voice() {
    // Its slider at 100% is +30 dB: the voice clipped into noise (issue 56).
    assert_eq!(unity_cap(30.0), Some(0.0));
    assert_eq!(unity_cap(1.5), Some(0.0));
    // Unity, within the endpoint's rounding, and any cut stay as they are.
    for level in [0.75, 0.0, -0.000_01, -12.0, -96.0] {
        assert_eq!(unity_cap(level), None, "{level}");
    }
}

#[test]
fn steam_microphone_formats_are_reported_and_a_kept_format_fails() {
    // The log names both sides whether or not the playback side changed
    // (issue 56: a user's log could not tell whether the match applied).
    let playback = device_format(2, 48000, Sample::Float32, 3);
    let recording = device_format(1, 44100, Sample::Pcm16, 4);
    let kept = MicrophoneFormats::new(&recording, &recording, &recording);
    assert!(!kept.changed());
    assert_eq!(kept.recording, "1 ch 44100 Hz 16-bit PCM");
    let set = MicrophoneFormats::new(&playback, &recording, &recording);
    assert!(set.changed());
    assert_eq!(
        (set.before.as_str(), set.after.as_str()),
        ("2 ch 48000 Hz 32-bit float", "1 ch 44100 Hz 16-bit PCM")
    );
    // Windows accepting the format but reading back the old one is an error.
    check_matched(&recording, &recording).unwrap();
    let error = check_matched(&playback, &recording)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("still 2 ch 48000 Hz 32-bit float")
            && error.contains("1 ch 44100 Hz 16-bit PCM"),
        "{error}"
    );
}

#[test]
fn the_steam_microphone_is_found_by_its_adapter_not_the_speakers() {
    let endpoint = |name: &str, adapter: &str| Endpoint {
        id: name.into(),
        name: name.into(),
        description: "Speakers".into(),
        adapter: adapter.into(),
        default: false,
        virtual_sink: false,
    };
    let endpoints = [
        endpoint(
            "Speakers (Steam Streaming Speakers)",
            "Steam Streaming Speakers",
        ),
        endpoint(
            "Speakers (Steam Streaming Microphone)",
            "Steam Streaming Microphone",
        ),
    ];
    assert_eq!(
        steam_microphone(&endpoints).unwrap().id,
        "Speakers (Steam Streaming Microphone)"
    );
    assert!(steam_microphone(&endpoints[..1]).is_none());
}

#[test]
fn virtual_speakers_preserve_valid_depth_and_offer_pcm_fallbacks() -> Result<()> {
    let formats = virtual_formats(2, 24)?;
    // SAFETY: `formats[0]` is a whole WAVEFORMATEXTENSIBLE from virtual_format, read unaligned.
    let first =
        unsafe { std::ptr::read_unaligned(formats[0].as_ptr().cast::<WAVEFORMATEXTENSIBLE>()) };
    let container_bits = first.Format.wBitsPerSample;
    let alignment = first.Format.nBlockAlign;
    assert_eq!(container_bits, 32);
    assert_eq!(valid_bits(&formats[0]), 24);
    assert_eq!(alignment, 8);
    let subformat = first.SubFormat;
    assert_eq!(
        subformat,
        GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71)
    );
    let formats = virtual_formats(2, 32)?;
    assert_eq!(formats.len(), 5);
    // SAFETY: `formats[1]` is a whole WAVEFORMATEXTENSIBLE from virtual_format, read unaligned.
    let pcm =
        unsafe { std::ptr::read_unaligned(formats[1].as_ptr().cast::<WAVEFORMATEXTENSIBLE>()) };
    let subformat = pcm.SubFormat;
    assert_eq!(
        subformat,
        GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71)
    );
    assert!(virtual_formats(4, 24).is_err());
    assert_eq!(virtual_formats(6, 16)?.len(), 10);
    assert_eq!(virtual_formats(8, 16)?.len(), 5);
    Ok(())
}

#[test]
fn policy_config_abi_and_surround_formats_match_windows_contract() {
    assert_eq!(
        std::mem::offset_of!(PolicyVtbl, default),
        13 * size_of::<usize>()
    );
    assert_eq!(
        std::mem::offset_of!(PolicyVtbl, visibility),
        14 * size_of::<usize>()
    );
    assert_eq!(full_range_mask(3), 3);
    assert_eq!(full_range_mask(0x3f), 0x37);
    assert_eq!(full_range_mask(0x63f), 0x637);
    assert_eq!(full_range_mask(0x2d63f), 0x2d637);
    for (channels, mask) in [(2, 3), (6, 0x3f), (8, 0x63f), (12, 0x2d63f)] {
        let bytes = virtual_format(channels, Sample::Pcm24, false);
        // SAFETY: `bytes` is a whole WAVEFORMATEXTENSIBLE from virtual_format, read unaligned.
        let format =
            unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<WAVEFORMATEXTENSIBLE>()) };
        let actual_mask = format.dwChannelMask;
        let rate = format.Format.nAvgBytesPerSec;
        assert_eq!(actual_mask, mask);
        assert_eq!(rate, 48000 * channels as u32 * 3);
    }
}

#[test]
fn surround_fallback_drops_714_to_71_and_rechecks_cleanly() -> Result<()> {
    assert_eq!(fallback_channels(12)?, &[12, 8, 6]);
    assert_eq!(fallback_channels(8)?, &[8, 6]);
    assert_eq!(fallback_channels(6)?, &[6]);
    assert_eq!(fallback_channels(2)?, &[2]);
    let dir = tempfile::tempdir()?;
    let orig = virtual_format(2, Sample::Pcm16, false);
    let policy = FakeFormatPolicy::new(orig.clone(), 8);
    let mut journal = Journal {
        applied: "{virtual}".into(),
        ..Journal::default()
    };
    let applied = apply_virtual_format_with(
        &policy,
        "{virtual}",
        12,
        16,
        dir.path(),
        &mut journal,
        |_| Ok(()),
    )?;
    assert_eq!(applied, 8);
    assert_eq!(sample_layout(&policy.format("{virtual}")?).0, 8);
    let saved: Journal = serde_json::from_slice(&std::fs::read(path(dir.path()))?)?;
    assert_eq!(saved.format.as_ref().unwrap().before, orig);
    assert_eq!(
        saved.format.as_ref().unwrap().applied,
        policy.format("{virtual}")?
    );
    // Subsequent set_channels(12) from stream/audio.rs falls back to 8 cleanly
    // without disturbing the active 8ch format or corrupting the journal.
    let mut active = Some(Active {
        directory: dir.path().to_path_buf(),
        sink: "{virtual}".into(),
        virtual_sink: true,
        host_audio: false,
        requested_sink: String::new(),
        owns_journal: true,
        users: 1,
        channels: BTreeMap::from([(1, 8)]),
    });
    let calls_before = policy.set_calls.borrow().len();
    let applied = set_channels_with(&mut active, 1, "{virtual}", dir.path(), 12, &policy, |_| {
        Ok(())
    })?;
    // The caller learns the sink took less than it asked for.
    assert_eq!(applied, 8);
    // Only tried 12ch candidates, then recognized 8ch is already active and applied.
    assert!(
        policy.set_calls.borrow()[calls_before..]
            .iter()
            .all(|&ch| ch == 12)
    );
    assert_eq!(active.as_ref().unwrap().channels[&1], 8);
    let saved_after: Journal = serde_json::from_slice(&std::fs::read(path(dir.path()))?)?;
    assert_eq!(
        saved_after.format.as_ref().unwrap().applied,
        policy.format("{virtual}")?
    );
    Ok(())
}

#[test]
fn failed_surround_preserves_journal_format_and_shared_channels_for_teardown() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // 1. Stereo-only sink refusing 8ch during acquire leaves journal.format None.
    let stereo_orig = virtual_format(2, Sample::Pcm16, false);
    let stereo_only = FakeFormatPolicy::new(stereo_orig.clone(), 2);
    let mut journal = Journal {
        applied: "{virtual}".into(),
        ..Journal::default()
    };
    assert!(
        apply_virtual_format_with(
            &stereo_only,
            "{virtual}",
            8,
            16,
            dir.path(),
            &mut journal,
            |_| Ok(()),
        )
        .is_err()
    );
    assert!(journal.format.is_none());
    let saved: Journal = serde_json::from_slice(&std::fs::read(path(dir.path()))?)?;
    assert!(saved.format.is_none());

    // 2. Previously applied 2ch format is preserved when a later set_channels(8) fails,
    // and shared.channels is NOT polluted with 8 so teardown restores `stereo_orig`.
    let applied_2ch = virtual_format(2, Sample::Pcm24In32, false);
    let policy = FakeFormatPolicy::new(applied_2ch.clone(), 2);
    let initial_journal = Journal {
        applied: "{virtual}".into(),
        format: Some(FormatChange {
            id: "{virtual}".into(),
            before: stereo_orig.clone(),
            applied: applied_2ch.clone(),
            speakers_before: None,
            speaker_rollback_pending: false,
        }),
        ..Journal::default()
    };
    save(dir.path(), &initial_journal)?;
    let mut active = Some(Active {
        directory: dir.path().to_path_buf(),
        sink: "{virtual}".into(),
        virtual_sink: true,
        host_audio: false,
        requested_sink: String::new(),
        owns_journal: true,
        users: 1,
        channels: BTreeMap::from([(1, 2)]),
    });
    assert!(
        set_channels_with(&mut active, 1, "{virtual}", dir.path(), 8, &policy, |_| {
            Ok(())
        })
        .is_err()
    );
    // shared.channels stays 2 (not 8).
    assert_eq!(active.as_ref().unwrap().channels[&1], 2);
    // audio-recovery.json still records applied_2ch (matching current format), NOT a rejected 6ch/8ch format.
    let saved: Journal = serde_json::from_slice(&std::fs::read(path(dir.path()))?)?;
    let fmt = saved.format.unwrap();
    assert_eq!(fmt.before, stereo_orig);
    assert_eq!(fmt.applied, applied_2ch);
    assert_eq!(fmt.applied, policy.format("{virtual}")?);
    Ok(())
}

#[test]
fn set_channels_refuses_to_alter_unclaimed_sink_format() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let stereo_orig = virtual_format(2, Sample::Pcm16, false);
    let policy = FakeFormatPolicy::new(stereo_orig.clone(), 8);
    let initial_journal = Journal {
        applied: "{virtual}".into(),
        format: None,
        ..Journal::default()
    };
    save(dir.path(), &initial_journal)?;
    let mut active = Some(Active {
        directory: dir.path().to_path_buf(),
        sink: "{virtual}".into(),
        virtual_sink: true,
        host_audio: false,
        requested_sink: String::new(),
        owns_journal: true,
        users: 1,
        channels: BTreeMap::from([(1, 2)]),
    });
    let err = set_channels_with(&mut active, 1, "{virtual}", dir.path(), 8, &policy, |_| {
        Ok(())
    })
    .unwrap_err();
    assert!(err.to_string().contains("not claimed"), "{err}");
    assert!(policy.set_calls.borrow().is_empty());
    assert_eq!(policy.format("{virtual}")?, stereo_orig);
    let saved: Journal = serde_json::from_slice(&std::fs::read(path(dir.path()))?)?;
    assert!(saved.format.is_none());
    Ok(())
}

#[test]
fn apply_virtual_format_skips_set_format_when_already_matching_48khz_and_preserves_journal()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let stereo_orig = virtual_format(2, Sample::Pcm16, false);
    let surround_6ch = virtual_format(6, Sample::Float32, false);

    // 1. Reconnect with pending journaled `before` format while virtual sink is
    // already 6-ch 48 kHz float: zero `set_format` calls, zero `mark_audio`
    // calls, and `before` stays `stereo_orig`.
    let policy = FakeFormatPolicy::new(surround_6ch.clone(), 6);
    let mut journal = Journal {
        applied: "{steam}".into(),
        format: Some(FormatChange {
            id: "{steam}".into(),
            before: stereo_orig.clone(),
            applied: surround_6ch.clone(),
            speakers_before: None,
            speaker_rollback_pending: false,
        }),
        ..Journal::default()
    };
    let marked = std::sync::atomic::AtomicUsize::new(0);
    let applied =
        apply_virtual_format_with(&policy, "{steam}", 6, 24, dir.path(), &mut journal, |_| {
            marked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        })?;
    assert_eq!(applied, 6);
    assert!(
        policy.set_calls.borrow().is_empty(),
        "already 6-ch 48 kHz sink must make zero set_format calls"
    );
    assert_eq!(marked.load(std::sync::atomic::Ordering::SeqCst), 0);
    let fmt = journal.format.as_ref().unwrap();
    assert_eq!(fmt.id, "{steam}");
    assert_eq!(fmt.before, stereo_orig);
    assert_eq!(fmt.applied, surround_6ch);

    // 2. Fresh acquire (no prior journal.format) when virtual sink is already
    // 6-ch 48 kHz PCM: zero `set_format` calls, and journal records
    // `before == applied == current` so later `set_channels` works while
    // teardown skips `set_format`.
    let surround_pcm = virtual_format(6, Sample::Pcm24In32, true);
    let policy_pcm = FakeFormatPolicy::new(surround_pcm.clone(), 8);
    let mut fresh_journal = Journal {
        applied: "{steam}".into(),
        format: None,
        ..Journal::default()
    };
    let applied = apply_virtual_format_with(
        &policy_pcm,
        "{steam}",
        6,
        16,
        dir.path(),
        &mut fresh_journal,
        |_| {
            marked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        },
    )?;
    assert_eq!(applied, 6);
    assert!(policy_pcm.set_calls.borrow().is_empty());
    assert_eq!(marked.load(std::sync::atomic::Ordering::SeqCst), 0);
    let fresh_fmt = fresh_journal.format.as_ref().unwrap();
    assert_eq!(fresh_fmt.before, surround_pcm);
    assert_eq!(fresh_fmt.applied, surround_pcm);

    // 3. Non-48 kHz 6-ch format (e.g. 44.1 kHz) or non-PCM/float subformat
    // is NOT accepted as-is and MUST call `set_format`.
    let surround_44k = device_format(6, 44_100, Sample::Float32, 0x3f);
    assert!(!is_usable_virtual_format(&surround_44k, 6));
    assert!(is_usable_virtual_format(&surround_6ch, 6));
    assert!(!is_usable_virtual_format(&surround_6ch, 8));
    let mut unknown_subformat = surround_6ch.clone();
    // Corrupt SubFormat GUID to a non-PCM/non-IEEE-float subtype.
    let subformat_offset = std::mem::offset_of!(WAVEFORMATEXTENSIBLE, SubFormat);
    unknown_subformat[subformat_offset] = 0x99;
    assert!(!is_usable_virtual_format(&unknown_subformat, 6));

    let policy_44k = FakeFormatPolicy::new(surround_44k.clone(), 6);
    let mut journal_44k = Journal {
        applied: "{steam}".into(),
        ..Journal::default()
    };
    let applied = apply_virtual_format_with(
        &policy_44k,
        "{steam}",
        6,
        32,
        dir.path(),
        &mut journal_44k,
        |_| Ok(()),
    )?;
    assert_eq!(applied, 6);
    assert_eq!(policy_44k.set_calls.borrow().as_slice(), &[6]);
    assert_eq!(journal_44k.format.as_ref().unwrap().before, surround_44k);
    assert_eq!(sample_layout(&policy_44k.format("{steam}")?).1, 48_000);
    Ok(())
}

#[test]
fn policy_validate_format_bytes_rejects_truncated_cb_size_and_extensible_blobs() {
    // Valid plain PCM WAVEFORMATEX (`cbSize = 0`).
    let pcm = WAVEFORMATEX {
        wFormatTag: 1,
        nChannels: 2,
        nSamplesPerSec: 48_000,
        nAvgBytesPerSec: 192_000,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    // SAFETY: `pcm` is a live packed `WAVEFORMATEX` with all bytes initialized.
    let pcm_bytes = unsafe {
        std::slice::from_raw_parts((&raw const pcm).cast::<u8>(), size_of::<WAVEFORMATEX>())
            .to_vec()
    };
    assert!(policy::validate_format_bytes(&pcm_bytes).is_ok());

    // Valid WAVEFORMATEXTENSIBLE (`cbSize = 22`).
    let ext = device_format(2, 48_000, Sample::Float32, 3);
    assert!(policy::validate_format_bytes(&ext).is_ok());

    // Corrupted `cbSize` exceeding slice length must be rejected before SetDeviceFormat.
    let mut inflated_cb = pcm;
    inflated_cb.cbSize = 22;
    // SAFETY: `inflated_cb` is a live `WAVEFORMATEX` with all bytes initialized.
    let mut short_bytes = unsafe {
        std::slice::from_raw_parts(
            (&raw const inflated_cb).cast::<u8>(),
            size_of::<WAVEFORMATEX>(),
        )
        .to_vec()
    };
    short_bytes.extend_from_slice(&[0u8; 4]);
    assert!(policy::validate_format_bytes(&short_bytes).is_err());

    // `WAVE_FORMAT_EXTENSIBLE` (`65534`) with `cbSize = 0` lacks `WAVEFORMATEXTENSIBLE` tail.
    let mut bad_ext = pcm;
    bad_ext.wFormatTag = 65534;
    // SAFETY: `bad_ext` is a live `WAVEFORMATEX` with all bytes initialized.
    let bad_ext_bytes = unsafe {
        std::slice::from_raw_parts((&raw const bad_ext).cast::<u8>(), size_of::<WAVEFORMATEX>())
            .to_vec()
    };
    assert!(policy::validate_format_bytes(&bad_ext_bytes).is_err());

    // Too short / too long blobs are also rejected.
    assert!(policy::validate_format_bytes(&pcm_bytes[..size_of::<WAVEFORMATEX>() - 1]).is_err());
    assert!(policy::validate_format_bytes(&vec![0u8; 4097]).is_err());
}

#[test]
fn apply_virtual_format_preserves_pending_capture_before_across_writes_and_merge() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let all = vec![
        Endpoint {
            id: "{hdmi-tv}".into(),
            name: "LG TV".into(),
            description: "LG TV".into(),
            adapter: "AMD HDMI".into(),
            default: false,
            virtual_sink: false,
        },
        steam_endpoint("{steam}"),
        Endpoint {
            id: "{steam-mic}".into(),
            name: "Microphone (Steam Streaming Microphone)".into(),
            description: "Microphone".into(),
            adapter: "Steam Streaming Microphone".into(),
            default: false,
            virtual_sink: false,
        },
        Endpoint {
            id: "{usb-mic}".into(),
            name: "USB Mic".into(),
            description: "Microphone".into(),
            adapter: "USB Audio".into(),
            default: false,
            virtual_sink: false,
        },
    ];
    let prior = Journal {
        before: [Some("{hdmi-tv}".into()), None, None],
        applied: "{steam}".into(),
        format: None,
        capture_before: [Some("{usb-mic}".into()), None, None],
        reenabled_endpoint: None,
        had_no_playback_endpoints: false,
        ..Journal::default()
    };
    save(dir.path(), &prior)?;
    let pending_before = pending(dir.path());

    // When microphone forwarding owns recording, seeding stays empty so MicrophoneRoute keeps ownership.
    assert_eq!(
        seed_capture_before(pending_before.as_ref(), true),
        [None, None, None]
    );

    // 1. Seeded `journal.capture_before` survives `apply_virtual_format_with` writing `audio-recovery.json`
    // and carries into the post-format merge even when `pre_display` is `None`.
    let stereo = virtual_format(2, Sample::Pcm16, false);
    let policy = FakeFormatPolicy::new(stereo, 6);
    let mut journal = Journal {
        before: prior.before.clone(),
        applied: "{steam}".into(),
        format: None,
        capture_before: seed_capture_before(pending_before.as_ref(), false),
        reenabled_endpoint: None,
        had_no_playback_endpoints: false,
        ..Journal::default()
    };
    let applied =
        apply_virtual_format_with(&policy, "{steam}", 6, 24, dir.path(), &mut journal, |_| {
            Ok(())
        })?;
    assert_eq!(applied, 6);
    let on_disk = pending(dir.path()).expect("journal must remain pending after format write");
    assert_eq!(
        on_disk.capture_before,
        [Some("{usb-mic}".into()), None, None]
    );

    let current_capture = [Some("{steam-mic}".into()), None, None];
    let merged = merge_capture_before(
        &all,
        current_capture.clone(),
        Some(&on_disk),
        pending_before.as_ref(),
        None,
    );
    assert_eq!(merged, [Some("{usb-mic}".into()), None, None]);

    // Even if `pending_now` were absent, `pending_before` still supplies the saved mic.
    let merged_fallback =
        merge_capture_before(&all, current_capture, None, pending_before.as_ref(), None);
    assert_eq!(merged_fallback, [Some("{usb-mic}".into()), None, None]);

    // 2. Rejected format setup rollback (`format.rs:328`) also preserves `capture_before` on disk.
    let stereo_only_format = virtual_format(2, Sample::Pcm16, false);
    let stereo_only = FakeFormatPolicy::new(stereo_only_format, 2);
    let mut rejected_journal = Journal {
        before: prior.before,
        applied: "{steam}".into(),
        format: None,
        capture_before: seed_capture_before(pending_before.as_ref(), false),
        reenabled_endpoint: None,
        had_no_playback_endpoints: false,
        ..Journal::default()
    };
    assert!(
        apply_virtual_format_with(
            &stereo_only,
            "{steam}",
            8,
            16,
            dir.path(),
            &mut rejected_journal,
            |_| Ok(()),
        )
        .is_err()
    );
    let after_reject = pending(dir.path()).expect("journal must remain pending after rejection");
    assert_eq!(
        after_reject.capture_before,
        [Some("{usb-mic}".into()), None, None]
    );
    Ok(())
}

#[test]
fn apply_virtual_format_save_never_repersists_capture_before_after_microphone_claims_recording()
-> Result<()> {
    use butterpollo_media_policy::audio_defaults::MicrophoneDefaults;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct RacingMicPolicy {
        current: std::cell::RefCell<Vec<u8>>,
        directory: PathBuf,
        fail_set_format: bool,
    }

    impl FormatPolicy for RacingMicPolicy {
        fn format(&self, _id: &str) -> Result<Vec<u8>> {
            Ok(self.current.borrow().clone())
        }
        fn set_format(&self, _id: &str, bytes: &[u8]) -> Result<()> {
            // Simulate concurrent MicrophoneRoute::acquire claiming recording ownership and
            // clearing pending `capture_before` while `apply_virtual_format` runs unlocked.
            let mic_journal = MicrophoneDefaults::new(
                [Some("{usb-mic}".into()), None, None],
                "{steam-mic}".into(),
                None,
            );
            butterpollo_session::state::write_json(
                &microphone_path(&self.directory),
                &Some(&mic_journal),
            )?;
            clear_pending_capture_before(&self.directory)?;
            if self.fail_set_format {
                bail!("set_format rejected");
            }
            *self.current.borrow_mut() = bytes.to_vec();
            Ok(())
        }
    }

    // 1. Success path (`format.rs:318` `save()`): stale `journal.capture_before` must be stripped
    // when persisted so it cannot overwrite the live MicrophoneRoute journal.
    let dir = tempfile::tempdir()?;
    let prior = Journal {
        before: [Some("{hdmi-tv}".into()), None, None],
        applied: "{steam}".into(),
        format: None,
        capture_before: [Some("{usb-mic}".into()), None, None],
        reenabled_endpoint: None,
        had_no_playback_endpoints: false,
        ..Journal::default()
    };
    save(dir.path(), &prior)?;
    let policy = RacingMicPolicy {
        current: std::cell::RefCell::new(virtual_format(2, Sample::Pcm16, false)),
        directory: dir.path().to_path_buf(),
        fail_set_format: false,
    };
    let mut journal = prior.clone();
    let applied =
        apply_virtual_format_with(&policy, "{steam}", 6, 24, dir.path(), &mut journal, |_| {
            Ok(())
        })?;
    assert_eq!(applied, 6);
    let saved_after_success = pending(dir.path()).expect("playback journal remains pending");
    assert_eq!(saved_after_success.capture_before, [None, None, None]);

    // 2. Rejected format rollback path (`format.rs:328` `save()`): also strips stale `capture_before`.
    let dir_reject = tempfile::tempdir()?;
    save(dir_reject.path(), &prior)?;
    let reject_policy = RacingMicPolicy {
        current: std::cell::RefCell::new(virtual_format(2, Sample::Pcm16, false)),
        directory: dir_reject.path().to_path_buf(),
        fail_set_format: true,
    };
    let mut reject_journal = prior.clone();
    assert!(
        apply_virtual_format_with(
            &reject_policy,
            "{steam}",
            6,
            24,
            dir_reject.path(),
            &mut reject_journal,
            |_| Ok(()),
        )
        .is_err()
    );
    let saved_after_reject = pending(dir_reject.path()).expect("playback journal remains pending");
    assert_eq!(saved_after_reject.capture_before, [None, None, None]);

    // 3. `MICROPHONE_ACTIVE` Acquire/Release check clears `capture_before` even before disk file exists.
    let dir_flag = tempfile::tempdir()?;
    let journal_file = Mutex::new(());
    let mic_active = AtomicBool::new(false);
    mic_active.store(true, Ordering::Release);
    save_with(&journal_file, &mic_active, dir_flag.path(), &prior)?;
    let saved_via_flag = pending(dir_flag.path()).expect("journal saved");
    assert_eq!(saved_via_flag.capture_before, [None, None, None]);
    Ok(())
}

#[test]
fn channel_mask_reads_extensible_masks_and_falls_back_to_standard_layouts() {
    assert_eq!(
        channel_mask(&virtual_format(8, Sample::Float32, false)),
        Some(0x63f)
    );
    assert_eq!(
        channel_mask(&virtual_format(6, Sample::Float32, true)),
        Some(0x60f)
    );
    assert_eq!(
        channel_mask(&virtual_format(12, Sample::Float32, false)),
        Some(0x2d63f)
    );
    assert_eq!(
        channel_mask(&virtual_format(2, Sample::Pcm16, false)),
        Some(3)
    );
    // A mask that does not match the channel count uses the standard layout.
    assert_eq!(
        channel_mask(&device_format(8, 48_000, Sample::Float32, 0x3)),
        Some(0x63f)
    );
    assert_eq!(channel_mask(&[0; 4]), None);
}

#[test]
fn surround_format_aligns_the_virtual_sinks_speaker_layout_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let policy = FakeFormatPolicy::new(virtual_format(2, Sample::Pcm16, false), 8);
    let mut journal = Journal::default();
    // Steam's sink took a 7.1 mix format, but Windows' speaker setup stayed stereo (#299).
    assert_eq!(
        apply_virtual_format_with(
            &policy,
            "{virtual}",
            8,
            16,
            dir.path(),
            &mut journal,
            |_| { Ok(()) }
        )?,
        8
    );
    assert_eq!(*policy.speaker_writes.borrow(), vec![0x63f]);
    // Already matching: neither the format nor the speaker layout is written again.
    align_speakers(&policy, "{virtual}", &policy.format("{virtual}")?);
    assert_eq!(*policy.speaker_writes.borrow(), vec![0x63f]);
    // Back to stereo: the layout follows.
    apply_virtual_format_with(
        &policy,
        "{virtual}",
        2,
        16,
        dir.path(),
        &mut journal,
        |_| Ok(()),
    )?;
    assert_eq!(*policy.speaker_writes.borrow(), vec![0x63f, 3]);
    Ok(())
}

#[test]
fn surround_format_aligns_speakers_before_set_format_and_reloads_when_drifted() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // 1. Switching 5.1 -> 7.1 writes PhysicalSpeakers + FullRangeSpeakers (0x63f) BEFORE
    // SetDeviceFormat so Windows' audio engine builds the endpoint graph for 7.1 on the first try (#299).
    let policy = FakeFormatPolicy::new(virtual_format(6, Sample::Float32, false), 8);
    let mut journal = Journal::default();
    assert_eq!(
        apply_virtual_format_with(
            &policy,
            "{virtual}",
            8,
            24,
            dir.path(),
            &mut journal,
            |_| Ok(()),
        )?,
        8
    );
    assert_eq!(
        *policy.events.borrow(),
        vec!["set_speakers:0x63f".to_owned(), "set_format:8".to_owned()]
    );

    // 2. Fast path with matching speakers: zero set_speakers and zero set_format calls (#226).
    policy.events.borrow_mut().clear();
    assert_eq!(
        apply_virtual_format_with(
            &policy,
            "{virtual}",
            8,
            24,
            dir.path(),
            &mut journal,
            |_| Ok(()),
        )?,
        8
    );
    assert!(policy.events.borrow().is_empty());

    // 3. Fast path where Windows left PhysicalSpeakers at stereo (0x3) while mix format was 7.1:
    // updates PhysicalSpeakers to 0x63f AND reloads set_format once so audiosrv picks up 7.1 (#299).
    policy.speakers.replace(Some(3));
    policy.events.borrow_mut().clear();
    assert_eq!(
        apply_virtual_format_with(
            &policy,
            "{virtual}",
            8,
            24,
            dir.path(),
            &mut journal,
            |_| Ok(()),
        )?,
        8
    );
    assert_eq!(
        *policy.events.borrow(),
        vec!["set_speakers:0x63f".to_owned(), "set_format:8".to_owned()]
    );

    // 4. All candidates rejected (stereo-only sink asked for 7.1): restores initial speaker mask.
    let stereo_only = FakeFormatPolicy::new(virtual_format(2, Sample::Pcm16, false), 2);
    let mut stereo_journal = Journal::default();
    assert!(
        apply_virtual_format_with(
            &stereo_only,
            "{stereo-only}",
            8,
            16,
            dir.path(),
            &mut stereo_journal,
            |_| Ok(()),
        )
        .is_err()
    );
    assert_eq!(*stereo_only.speakers.borrow(), Some(3));
    Ok(())
}

#[test]
fn surround_fast_path_repairs_missing_or_mismatched_full_range_speakers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    assert!(
        SpeakerLayout {
            physical: Some(0x63f),
            full_range: Some(0x637),
        }
        .matches(0x63f)
    );
    assert!(
        !SpeakerLayout {
            physical: Some(0x63f),
            full_range: None,
        }
        .matches(0x63f)
    );
    assert!(
        !SpeakerLayout {
            physical: Some(0x63f),
            full_range: Some(3),
        }
        .matches(0x63f)
    );

    // 1. 7.1 host upgraded from 7.9.7: PhysicalSpeakers already 0x63f, FullRangeSpeakers unset.
    // Fast path must write both keys AND reload set_format once so Windows picks up 7.1 (#299).
    let policy_71 = FakeFormatPolicy::new(virtual_format(8, Sample::Float32, false), 8);
    policy_71.full_range_speakers.replace(None);
    let mut journal_71 = Journal::default();
    assert_eq!(
        apply_virtual_format_with(
            &policy_71,
            "{steam}",
            8,
            24,
            dir.path(),
            &mut journal_71,
            |_| Ok(()),
        )?,
        8
    );
    assert_eq!(
        *policy_71.events.borrow(),
        vec!["set_speakers:0x63f".to_owned(), "set_format:8".to_owned()]
    );
    assert_eq!(*policy_71.speakers.borrow(), Some(0x63f));
    assert_eq!(*policy_71.full_range_speakers.borrow(), Some(0x637));

    // Once both PhysicalSpeakers and FullRangeSpeakers match, subsequent runs hit the 0 ms fast path.
    policy_71.events.borrow_mut().clear();
    assert_eq!(
        apply_virtual_format_with(
            &policy_71,
            "{steam}",
            8,
            24,
            dir.path(),
            &mut journal_71,
            |_| Ok(()),
        )?,
        8
    );
    assert!(policy_71.events.borrow().is_empty());

    // 2. 5.1 host upgraded from 7.9.7: PhysicalSpeakers already 0x3f, FullRangeSpeakers unset.
    let policy_51 = FakeFormatPolicy::new(virtual_format(6, Sample::Float32, false), 6);
    policy_51.full_range_speakers.replace(None);
    let mut journal_51 = Journal::default();
    assert_eq!(
        apply_virtual_format_with(
            &policy_51,
            "{steam}",
            6,
            24,
            dir.path(),
            &mut journal_51,
            |_| Ok(()),
        )?,
        6
    );
    assert_eq!(
        *policy_51.events.borrow(),
        vec!["set_speakers:0x3f".to_owned(), "set_format:6".to_owned()]
    );
    assert_eq!(*policy_51.speakers.borrow(), Some(0x3f));
    assert_eq!(*policy_51.full_range_speakers.borrow(), Some(0x37));

    // 3. Mismatched FullRangeSpeakers (stale stereo mask 0x3 with 7.1 PhysicalSpeakers 0x63f):
    // treated as drifted and repaired with a set_format reload.
    policy_71.full_range_speakers.replace(Some(3));
    policy_71.events.borrow_mut().clear();
    assert_eq!(
        apply_virtual_format_with(
            &policy_71,
            "{steam}",
            8,
            24,
            dir.path(),
            &mut journal_71,
            |_| Ok(()),
        )?,
        8
    );
    assert_eq!(
        *policy_71.events.borrow(),
        vec!["set_speakers:0x63f".to_owned(), "set_format:8".to_owned()]
    );
    assert_eq!(*policy_71.full_range_speakers.borrow(), Some(0x637));

    // 4. `align_speakers_and_reload` (used by `set_channels_with` when channel count matches)
    // also repairs missing FullRangeSpeakers and reloads set_format, then skips once aligned.
    let fmt_71 = policy_71.format("{steam}")?;
    policy_71.full_range_speakers.replace(None);
    policy_71.events.borrow_mut().clear();
    align_speakers_and_reload(&policy_71, "{steam}", &fmt_71);
    assert_eq!(
        *policy_71.events.borrow(),
        vec!["set_speakers:0x63f".to_owned(), "set_format:8".to_owned()]
    );
    policy_71.events.borrow_mut().clear();
    align_speakers_and_reload(&policy_71, "{steam}", &fmt_71);
    assert!(policy_71.events.borrow().is_empty());
    Ok(())
}

#[test]
fn virtual_format_version_stamp_forces_one_shot_refresh_after_host_update() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let surround_71 = virtual_format(8, Sample::Float32, false);
    let policy = FakeFormatPolicy::new(surround_71.clone(), 8);

    // Host-owned virtual sink classification excludes physical speakers and third-party sinks.
    let available = [
        steam_endpoint("{steam}"),
        Endpoint {
            id: "{hdmi-tv}".into(),
            name: "LG TV".into(),
            description: "LG TV".into(),
            adapter: "AMD HDMI".into(),
            default: false,
            virtual_sink: false,
        },
        user_sink_endpoint("{vb-cable}"),
    ];
    assert!(is_host_owned_virtual_sink_in(&available, "{steam}"));
    assert!(is_host_owned_virtual_sink_in(&available, "{STEAM}"));
    assert!(!is_host_owned_virtual_sink_in(&available, "{hdmi-tv}"));
    assert!(!is_host_owned_virtual_sink_in(&available, "{vb-cable}"));

    // 1. First fresh acquire on host version 8.0.0 with retained 7.1 format and matching
    // speakers: forces a single one-shot set_format refresh and writes the version stamp (#226).
    let mut journal = Journal {
        applied: "{steam}".into(),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with_version(
            &policy,
            "{steam}",
            8,
            24,
            dir.path(),
            &mut journal,
            |_| Ok(()),
            Some("8.0.0"),
        )?,
        8
    );
    assert_eq!(*policy.events.borrow(), vec!["set_format:8".to_owned()]);
    assert!(virtual_format_version_matches(dir.path(), "8.0.0"));
    assert_eq!(
        std::fs::read_to_string(virtual_format_version_path(dir.path()))?,
        "8.0.0"
    );

    // 2. Second fresh acquire on the same host version 8.0.0: 0 ms fast path (zero set_format).
    policy.events.borrow_mut().clear();
    let mut second_journal = Journal {
        applied: "{steam}".into(),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with_version(
            &policy,
            "{steam}",
            8,
            24,
            dir.path(),
            &mut second_journal,
            |_| Ok(()),
            Some("8.0.0"),
        )?,
        8
    );
    assert!(policy.events.borrow().is_empty());

    // 3. Host updates to 8.0.1: forces one-shot set_format again and updates the stamp.
    let mut upgraded_journal = Journal {
        applied: "{steam}".into(),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with_version(
            &policy,
            "{steam}",
            8,
            24,
            dir.path(),
            &mut upgraded_journal,
            |_| Ok(()),
            Some("8.0.1"),
        )?,
        8
    );
    assert_eq!(*policy.events.borrow(), vec!["set_format:8".to_owned()]);
    assert!(virtual_format_version_matches(dir.path(), "8.0.1"));

    // Subsequent session on 8.0.1 skips set_format.
    policy.events.borrow_mut().clear();
    let mut post_upgrade_journal = Journal {
        applied: "{steam}".into(),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with_version(
            &policy,
            "{steam}",
            8,
            24,
            dir.path(),
            &mut post_upgrade_journal,
            |_| Ok(()),
            Some("8.0.1"),
        )?,
        8
    );
    assert!(policy.events.borrow().is_empty());

    // 4. Failed set_format on 8.0.2 does NOT write the stamp and retries cleanly on the next run.
    policy.fail_set_format.set(true);
    let mut fail_journal = Journal {
        applied: "{steam}".into(),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with_version(
            &policy,
            "{steam}",
            8,
            24,
            dir.path(),
            &mut fail_journal,
            |_| Ok(()),
            Some("8.0.2"),
        )?,
        8
    );
    assert_eq!(*policy.events.borrow(), vec!["set_format:8".to_owned()]);
    assert!(
        !virtual_format_version_matches(dir.path(), "8.0.2"),
        "failed set_format must not advance the version stamp"
    );
    assert!(virtual_format_version_matches(dir.path(), "8.0.1"));

    policy.fail_set_format.set(false);
    policy.events.borrow_mut().clear();
    let mut retry_journal = Journal {
        applied: "{steam}".into(),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with_version(
            &policy,
            "{steam}",
            8,
            24,
            dir.path(),
            &mut retry_journal,
            |_| Ok(()),
            Some("8.0.2"),
        )?,
        8
    );
    assert_eq!(*policy.events.borrow(), vec!["set_format:8".to_owned()]);
    assert!(virtual_format_version_matches(dir.path(), "8.0.2"));

    // 5. Reconnect with a pending recovery journal on `{steam}` or an already-claimed
    // `journal.format` must NOT force set_format over a potentially running game.
    let pending_journal = Journal {
        before: std::array::from_fn(|_| Some("{hdmi-tv}".into())),
        applied: "{steam}".into(),
        format: None,
        capture_before: Default::default(),
        reenabled_endpoint: None,
        had_no_playback_endpoints: false,
        ..Journal::default()
    };
    save(dir.path(), &pending_journal)?;
    policy.events.borrow_mut().clear();
    let mut reconnect_journal = Journal {
        applied: "{steam}".into(),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with_version(
            &policy,
            "{steam}",
            8,
            24,
            dir.path(),
            &mut reconnect_journal,
            |_| Ok(()),
            Some("8.0.3"),
        )?,
        8
    );
    assert!(
        policy.events.borrow().is_empty(),
        "pending playback route on the same sink must not force set_format"
    );
    assert!(!virtual_format_version_matches(dir.path(), "8.0.3"));
    save(dir.path(), &Journal::default())?;

    let mut claimed_journal = Journal {
        applied: "{steam}".into(),
        format: Some(FormatChange {
            id: "{steam}".into(),
            before: virtual_format(2, Sample::Pcm16, false),
            applied: surround_71.clone(),
            speakers_before: None,
            speaker_rollback_pending: false,
        }),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with_version(
            &policy,
            "{steam}",
            8,
            24,
            dir.path(),
            &mut claimed_journal,
            |_| Ok(()),
            Some("8.0.3"),
        )?,
        8
    );
    assert!(
        policy.events.borrow().is_empty(),
        "already-claimed journal.format must not force set_format"
    );
    assert!(!virtual_format_version_matches(dir.path(), "8.0.3"));

    // 5b. Combined 7.9.7 -> 8.0.0 upgrade: missing FullRangeSpeakers (#299) AND missing stamp
    // (#226) runs set_speakers once and a SINGLE set_format reload (never twice), then stamps.
    let upgrade_dir = tempfile::tempdir()?;
    let upgrade_policy = FakeFormatPolicy::new(surround_71, 8);
    upgrade_policy.full_range_speakers.replace(None);
    let mut upgrade_journal = Journal {
        applied: "{steam}".into(),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with_version(
            &upgrade_policy,
            "{steam}",
            8,
            24,
            upgrade_dir.path(),
            &mut upgrade_journal,
            |_| Ok(()),
            Some("8.0.0"),
        )?,
        8
    );
    assert_eq!(
        *upgrade_policy.events.borrow(),
        vec!["set_speakers:0x63f".to_owned(), "set_format:8".to_owned()]
    );
    assert_eq!(*upgrade_policy.full_range_speakers.borrow(), Some(0x637));
    assert!(virtual_format_version_matches(upgrade_dir.path(), "8.0.0"));

    // 6. When a format switch (2ch -> 8ch) succeeds on a new version, it also writes the stamp
    // so the very next session hits the 0 ms fast path.
    let switch_policy = FakeFormatPolicy::new(virtual_format(2, Sample::Pcm16, false), 8);
    let mut switch_journal = Journal {
        applied: "{steam}".into(),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with_version(
            &switch_policy,
            "{steam}",
            8,
            24,
            dir.path(),
            &mut switch_journal,
            |_| Ok(()),
            Some("8.0.4"),
        )?,
        8
    );
    assert!(virtual_format_version_matches(dir.path(), "8.0.4"));
    switch_policy.events.borrow_mut().clear();
    let mut follow_up_journal = Journal {
        applied: "{steam}".into(),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with_version(
            &switch_policy,
            "{steam}",
            8,
            24,
            dir.path(),
            &mut follow_up_journal,
            |_| Ok(()),
            Some("8.0.4"),
        )?,
        8
    );
    assert!(switch_policy.events.borrow().is_empty());

    // 7. Missing directory or unwritable stamp target logs and falls back gracefully without
    // breaking audio acquisition.
    let missing_dir = dir.path().join("does-not-exist");
    policy.events.borrow_mut().clear();
    let mut missing_journal = Journal {
        applied: "{steam}".into(),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with_version(
            &policy,
            "{steam}",
            8,
            24,
            &missing_dir,
            &mut missing_journal,
            |_| Ok(()),
            Some("8.0.5"),
        )?,
        8
    );
    assert_eq!(*policy.events.borrow(), vec!["set_format:8".to_owned()]);
    assert!(!missing_dir.exists());

    let blocked_dir = tempfile::tempdir()?;
    std::fs::create_dir(virtual_format_version_path(blocked_dir.path()))?;
    policy.events.borrow_mut().clear();
    let mut blocked_journal = Journal {
        applied: "{steam}".into(),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with_version(
            &policy,
            "{steam}",
            8,
            24,
            blocked_dir.path(),
            &mut blocked_journal,
            |_| Ok(()),
            Some("8.0.5"),
        )?,
        8
    );
    assert_eq!(*policy.events.borrow(), vec!["set_format:8".to_owned()]);
    assert!(!virtual_format_version_matches(blocked_dir.path(), "8.0.5"));
    Ok(())
}

#[test]
fn rejected_surround_restores_exact_original_speaker_layout_verbatim_and_journals_it() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let stereo_orig = virtual_format(2, Sample::Pcm16, false);

    // 1. Original layout `(physical=Some(3), full_range=Some(0))` (non-full-range stereo):
    // when all 7.1/5.1 candidates are rejected, BOTH keys must be restored verbatim —
    // NOT recomputed to `(Some(3), Some(3))` (#299).
    let policy_small_speakers = FakeFormatPolicy::new(stereo_orig.clone(), 2);
    policy_small_speakers.speakers.replace(Some(3));
    policy_small_speakers.full_range_speakers.replace(Some(0));
    let mut journal = Journal::default();
    assert!(
        apply_virtual_format_with(
            &policy_small_speakers,
            "{stereo-only}",
            8,
            16,
            dir.path(),
            &mut journal,
            |_| Ok(()),
        )
        .is_err()
    );
    assert_eq!(
        policy_small_speakers.speaker_layout("{stereo-only}")?,
        SpeakerLayout {
            physical: Some(3),
            full_range: Some(0),
        }
    );

    // 2. Original layout `(physical=None, full_range=None)` (neither property existed):
    // when all surround candidates are rejected, BOTH keys must be cleared back to `None`
    // (VT_EMPTY) instead of skipping rollback and leaving surround masks behind (#299).
    let policy_unset = FakeFormatPolicy::new(stereo_orig.clone(), 2);
    policy_unset.speakers.replace(None);
    policy_unset.full_range_speakers.replace(None);
    let mut unset_journal = Journal::default();
    assert!(
        apply_virtual_format_with(
            &policy_unset,
            "{stereo-only}",
            8,
            16,
            dir.path(),
            &mut unset_journal,
            |_| Ok(()),
        )
        .is_err()
    );
    assert_eq!(
        policy_unset.speaker_layout("{stereo-only}")?,
        SpeakerLayout {
            physical: None,
            full_range: None,
        }
    );

    // 3. Original layout `(physical=Some(3), full_range=None)`: also restored verbatim.
    let policy_partial = FakeFormatPolicy::new(stereo_orig.clone(), 2);
    policy_partial.speakers.replace(Some(3));
    policy_partial.full_range_speakers.replace(None);
    let mut partial_journal = Journal::default();
    assert!(
        apply_virtual_format_with(
            &policy_partial,
            "{stereo-only}",
            8,
            16,
            dir.path(),
            &mut partial_journal,
            |_| Ok(()),
        )
        .is_err()
    );
    assert_eq!(
        policy_partial.speaker_layout("{stereo-only}")?,
        SpeakerLayout {
            physical: Some(3),
            full_range: None,
        }
    );

    // 4. Successful switch persists `speakers_before` in `audio-recovery.json`, and legacy
    // journal JSON lacking `speakers_before` still deserializes cleanly (`#[serde(default)]`).
    let surround_dir = tempfile::tempdir()?;
    let policy_ok = FakeFormatPolicy::new(stereo_orig.clone(), 8);
    policy_ok.speakers.replace(Some(3));
    policy_ok.full_range_speakers.replace(Some(0));
    let mut ok_journal = Journal {
        applied: "{vb-cable}".into(),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with(
            &policy_ok,
            "{vb-cable}",
            8,
            24,
            surround_dir.path(),
            &mut ok_journal,
            |_| Ok(()),
        )?,
        8
    );
    let persisted = read_journal(surround_dir.path())?;
    assert_eq!(
        persisted.format.as_ref().and_then(|f| f.speakers_before),
        Some(SpeakerLayout {
            physical: Some(3),
            full_range: Some(0),
        })
    );
    let legacy_json = r#"{"before":[null,null,null],"applied":"{vb-cable}","format":{"id":"{vb-cable}","before":[1,2],"applied":[3,4]}}"#;
    let decoded: Journal = serde_json::from_str(legacy_json)?;
    assert_eq!(
        decoded.format.as_ref().and_then(|f| f.speakers_before),
        None
    );
    assert_eq!(
        decoded.format.as_ref().map(|f| f.speaker_rollback_pending),
        Some(false)
    );

    // 5. Non-virtual recovery restores exact `speakers_before` verbatim on both normal
    // format recovery (`current == applied`) and crash recovery (`current == before`).
    let all = vec![speakers_endpoint(), user_sink_endpoint("{vb-cable}")];
    let surround_71 = virtual_format(8, Sample::Float32, false);
    for original_layout in [
        SpeakerLayout {
            physical: Some(3),
            full_range: Some(0),
        },
        SpeakerLayout {
            physical: None,
            full_range: None,
        },
    ] {
        // 5a. Normal teardown (`current == applied`) restores format + speaker layout verbatim.
        let rec_dir = tempfile::tempdir()?;
        let rec_journal = Journal {
            format: Some(FormatChange {
                id: "{vb-cable}".into(),
                before: stereo_orig.clone(),
                applied: surround_71.clone(),
                speakers_before: Some(original_layout),
                speaker_rollback_pending: false,
            }),
            ..journal_for("{speakers}", "{vb-cable}")
        };
        save(rec_dir.path(), &rec_journal)?;
        let backend = SpeakerRestoreBackend::new(
            "{vb-cable}",
            surround_71.clone(),
            SpeakerLayout {
                physical: Some(0x63f),
                full_range: Some(0x637),
            },
        );
        restore_with(rec_dir.path(), &all, false, &backend)?;
        assert_eq!(backend.current_format(), stereo_orig);
        assert_eq!(backend.layout(), original_layout);

        // 5b. Crash after mutating speakers before `set_format` succeeded (`current == before`):
        // speaker layout is still restored verbatim.
        save(rec_dir.path(), &rec_journal)?;
        *backend.current_format.lock().unwrap() = stereo_orig.clone();
        *backend.layout.lock().unwrap() = SpeakerLayout {
            physical: Some(0x63f),
            full_range: Some(0x637),
        };
        restore_with(rec_dir.path(), &all, false, &backend)?;
        assert_eq!(backend.layout(), original_layout);
    }
    Ok(())
}

#[test]
fn matching_format_speaker_change_is_journaled_before_mutation_and_restored_on_teardown()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let surround_71 = virtual_format(8, Sample::Float32, false);
    let orig_layout = SpeakerLayout {
        physical: Some(3),
        full_range: Some(0),
    };
    let policy = SpyFormatPolicy::new(policy_with_layout(surround_71.clone(), 8, orig_layout))
        .recording_journal(dir.path());
    let mut journal = journal_for("{speakers}", "{vb-cable}");
    let marked = std::sync::atomic::AtomicUsize::new(0);
    assert_eq!(
        apply_virtual_format_with(
            &policy,
            "{vb-cable}",
            8,
            24,
            dir.path(),
            &mut journal,
            |_| {
                marked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
        )?,
        8
    );
    assert_eq!(marked.load(std::sync::atomic::Ordering::SeqCst), 1);
    let seen_before_mutation = policy
        .journal_at_set_speakers
        .borrow()
        .clone()
        .expect("audio-recovery.json must be persisted BEFORE set_speakers mutates speakers");
    let fmt = seen_before_mutation
        .format
        .as_ref()
        .expect("FormatChange must be journaled before matching-format speaker mutation");
    assert_eq!(fmt.id, "{vb-cable}");
    assert_eq!(fmt.before, surround_71);
    assert_eq!(fmt.applied, surround_71);
    assert_eq!(fmt.speakers_before, Some(orig_layout));
    assert_eq!(
        policy.speaker_layout("{vb-cable}")?,
        SpeakerLayout {
            physical: Some(0x63f),
            full_range: Some(0x637),
        }
    );

    // Teardown on non-virtual endpoint MUST restore `speakers_before` even though
    // `before == applied`, without calling `set_format`.
    let all = vec![speakers_endpoint(), user_sink_endpoint("{vb-cable}")];
    let backend = SpeakerRestoreBackend::new(
        "{vb-cable}",
        surround_71,
        SpeakerLayout {
            physical: Some(0x63f),
            full_range: Some(0x637),
        },
    );
    restore_with(dir.path(), &all, false, &backend)?;
    assert_eq!(backend.layout(), orig_layout);
    assert!(backend.set_format_calls.lock().unwrap().is_empty());
    assert!(!has_pending_playback(dir.path()));
    Ok(())
}

#[test]
fn speaker_layout_read_failure_skips_mutation_and_failed_rollback_preserves_journal_until_retry()
-> Result<()> {
    // 1. If reading the original speaker layout fails once at start, speakers MUST NOT be
    // mutated even if a later read would have succeeded (both matching-format and switch paths).
    let stereo_orig = virtual_format(2, Sample::Pcm16, false);
    let surround_71 = virtual_format(8, Sample::Float32, false);
    let orig_layout = SpeakerLayout {
        physical: Some(3),
        full_range: Some(0),
    };

    // 1a. Format switch path (2ch -> 8ch): switches format cleanly, zero set_speakers calls.
    let dir_switch = tempfile::tempdir()?;
    let policy_switch =
        SpyFormatPolicy::new(policy_with_layout(stereo_orig.clone(), 8, orig_layout));
    policy_switch.fail_first_read.set(true);
    let mut journal_switch = Journal::default();
    assert_eq!(
        apply_virtual_format_with(
            &policy_switch,
            "{vb-cable}",
            8,
            24,
            dir_switch.path(),
            &mut journal_switch,
            |_| Ok(()),
        )?,
        8
    );
    assert!(
        policy_switch.inner.speaker_writes.borrow().is_empty(),
        "must not mutate speakers when initial speaker_layout snapshot failed"
    );

    // 1b. Matching-format drifted path (8ch -> 8ch with stereo speakers): zero set_speakers calls.
    let dir_match = tempfile::tempdir()?;
    let policy_match =
        SpyFormatPolicy::new(policy_with_layout(surround_71.clone(), 8, orig_layout));
    policy_match.fail_first_read.set(true);
    let mut journal_match = Journal::default();
    assert_eq!(
        apply_virtual_format_with(
            &policy_match,
            "{vb-cable}",
            8,
            24,
            dir_match.path(),
            &mut journal_match,
            |_| Ok(()),
        )?,
        8
    );
    assert!(
        policy_match.inner.speaker_writes.borrow().is_empty(),
        "must not mutate speakers on matching-format path when initial snapshot failed"
    );

    // 2. Failed speaker rollback during rejection preserves pending FormatChange in journal
    // and on disk, and recovery succeeds on retry.
    let all = vec![speakers_endpoint(), user_sink_endpoint("{vb-cable}")];

    let dir_reject = tempfile::tempdir()?;
    let reject_policy = policy_with_layout(stereo_orig.clone(), 2, orig_layout);
    reject_policy.fail_restore_speaker_layout.set(true);
    let mut reject_journal = Journal::default();
    assert!(
        apply_virtual_format_with(
            &reject_policy,
            "{vb-cable}",
            8,
            16,
            dir_reject.path(),
            &mut reject_journal,
            |_| Ok(()),
        )
        .is_err()
    );
    let fmt_in_mem = reject_journal
        .format
        .as_ref()
        .expect("failed rejection rollback must retain FormatChange in memory");
    assert_eq!(fmt_in_mem.before, stereo_orig);
    assert_eq!(fmt_in_mem.applied, stereo_orig);
    assert_eq!(fmt_in_mem.speakers_before, Some(orig_layout));
    let persisted_reject =
        pending(dir_reject.path()).expect("failed rejection rollback must keep journal pending");
    assert_eq!(
        persisted_reject
            .format
            .as_ref()
            .and_then(|f| f.speakers_before),
        Some(orig_layout)
    );
    let reject_backend = SpeakerRestoreBackend::new(
        "{speakers}",
        stereo_orig.clone(),
        SpeakerLayout {
            physical: Some(0x3f),
            full_range: Some(0x37),
        },
    );
    restore_with(dir_reject.path(), &all, false, &reject_backend)?;
    assert_eq!(reject_backend.layout(), orig_layout);
    assert!(!has_pending_playback(dir_reject.path()));

    // 3. Journal recovery (`current == applied`): failed `restore_speaker_layout` keeps journal
    // pending even after `set_format` restores `before`, and succeeds on retry.
    let dir_rec = tempfile::tempdir()?;
    let rec_journal = Journal {
        format: Some(FormatChange {
            id: "{vb-cable}".into(),
            before: stereo_orig.clone(),
            applied: surround_71.clone(),
            speakers_before: Some(orig_layout),
            speaker_rollback_pending: false,
        }),
        ..journal_for("{speakers}", "{vb-cable}")
    };
    save(dir_rec.path(), &rec_journal)?;
    let rec_backend = SpeakerRestoreBackend::new(
        "{vb-cable}",
        surround_71,
        SpeakerLayout {
            physical: Some(0x63f),
            full_range: Some(0x637),
        },
    );
    *rec_backend.fail_restore_layout.lock().unwrap() = true;
    assert!(restore_with(dir_rec.path(), &all, false, &rec_backend).is_err());
    assert_eq!(rec_backend.current_format(), stereo_orig);
    assert_eq!(
        rec_backend.layout(),
        SpeakerLayout {
            physical: Some(0x63f),
            full_range: Some(0x637),
        }
    );
    let still_pending =
        pending(dir_rec.path()).expect("failed speaker recovery must keep journal pending");
    assert_eq!(
        still_pending
            .format
            .as_ref()
            .and_then(|f| f.speakers_before),
        Some(orig_layout)
    );

    // Retry while `speaker_layout` read fails: still pending.
    *rec_backend.fail_read_layout.lock().unwrap() = true;
    assert!(restore_with(dir_rec.path(), &all, false, &rec_backend).is_err());
    assert!(has_pending_playback(dir_rec.path()));

    // Retry while `restore_speaker_layout` fails on `current == before`: still pending.
    *rec_backend.fail_read_layout.lock().unwrap() = false;
    assert!(restore_with(dir_rec.path(), &all, false, &rec_backend).is_err());
    assert!(has_pending_playback(dir_rec.path()));

    // Retry once property store succeeds: restores original layout and clears journal.
    *rec_backend.fail_restore_layout.lock().unwrap() = false;
    restore_with(dir_rec.path(), &all, false, &rec_backend)?;
    assert_eq!(rec_backend.layout(), orig_layout);
    assert!(!has_pending_playback(dir_rec.path()));
    Ok(())
}

#[test]
fn set_channels_matching_channel_journals_speakers_before_mutation_and_skips_on_failures()
-> Result<()> {
    let surround_71 = virtual_format(8, Sample::Float32, false);
    let orig_layout = SpeakerLayout {
        physical: Some(3),
        full_range: Some(0),
    };
    let all = vec![speakers_endpoint(), user_sink_endpoint("{vb-cable}")];

    // 1. After a transient initial layout-read failure during acquire leaves `speakers_before`
    // as `None`, matching-channel `set_channels_with` reads the layout, journals `speakers_before`
    // + arms `mark_audio(true)` BEFORE calling `set_speakers`, then reloads `set_format`.
    let dir = tempfile::tempdir()?;
    let policy = SpyFormatPolicy::new(policy_with_layout(surround_71.clone(), 8, orig_layout))
        .recording_journal(dir.path());
    policy.fail_read_layout.set(true);
    let mark_count = policy.mark_count.clone();
    let mut journal = journal_for("{speakers}", "{vb-cable}");
    assert_eq!(
        apply_virtual_format_with(
            &policy,
            "{vb-cable}",
            8,
            24,
            dir.path(),
            &mut journal,
            |_| Ok(()),
        )?,
        8
    );
    assert_eq!(
        journal.format.as_ref().and_then(|f| f.speakers_before),
        None
    );
    save(dir.path(), &journal)?;

    let mut active = Some(Active {
        directory: dir.path().to_path_buf(),
        sink: "{vb-cable}".into(),
        virtual_sink: true,
        host_audio: false,
        requested_sink: String::new(),
        owns_journal: true,
        users: 1,
        channels: BTreeMap::from([(1, 8)]),
    });

    // 1a. If layout read still fails in matching-channel `set_channels_with`, skip mutation cleanly.
    assert_eq!(
        set_channels_with(&mut active, 1, "{vb-cable}", dir.path(), 8, &policy, |_| {
            mark_count.set(mark_count.get() + 1);
            Ok(())
        },)?,
        8
    );
    assert!(policy.inner.speaker_writes.borrow().is_empty());
    assert_eq!(mark_count.get(), 0);

    // 1b. If `mark_audio(true)` fails before mutation, skip `set_speakers` and restore prior journal.
    policy.fail_read_layout.set(false);
    assert_eq!(
        set_channels_with(
            &mut active,
            1,
            "{vb-cable}",
            dir.path(),
            8,
            &policy,
            |_| bail!("hook arming failed"),
        )?,
        8
    );
    assert!(policy.inner.speaker_writes.borrow().is_empty());
    assert_eq!(
        pending(dir.path())
            .and_then(|j| j.format)
            .and_then(|f| f.speakers_before),
        None
    );

    // 1c. Once layout read and journaling succeed, `speakers_before` and `mark_audio(true)` are
    // both recorded BEFORE `set_speakers` runs, and teardown restores `orig_layout` verbatim.
    assert_eq!(
        set_channels_with(&mut active, 1, "{vb-cable}", dir.path(), 8, &policy, |_| {
            mark_count.set(mark_count.get() + 1);
            Ok(())
        },)?,
        8
    );
    assert_eq!(policy.marked_at_set_speakers.get(), 1);
    let seen_before_mutation = policy
        .journal_at_set_speakers
        .borrow()
        .clone()
        .expect("audio-recovery.json must be persisted BEFORE set_speakers runs");
    assert_eq!(
        seen_before_mutation
            .format
            .as_ref()
            .and_then(|f| f.speakers_before),
        Some(orig_layout)
    );
    assert_eq!(
        *policy.inner.events.borrow(),
        vec!["set_speakers:0x63f".to_owned(), "set_format:8".to_owned()]
    );
    let restore_backend = SpeakerRestoreBackend::new(
        "{vb-cable}",
        surround_71.clone(),
        SpeakerLayout {
            physical: Some(0x63f),
            full_range: Some(0x637),
        },
    );
    restore_with(dir.path(), &all, false, &restore_backend)?;
    assert_eq!(restore_backend.layout(), orig_layout);
    assert!(!has_pending_playback(dir.path()));

    // 2a. If `set_format` reload fails after journaling, `speakers_before` stays persisted in
    // `audio-recovery.json` so recovery rolls back cleanly.
    let dir_reload_fail = tempfile::tempdir()?;
    let inner_reload = policy_with_layout(surround_71.clone(), 8, orig_layout);
    inner_reload.fail_set_format.set(true);
    let policy_reload =
        SpyFormatPolicy::new(inner_reload).recording_journal(dir_reload_fail.path());
    save(
        dir_reload_fail.path(),
        &journal_for("{speakers}", "{vb-cable}"),
    )?;
    assert_eq!(
        set_channels_with(
            &mut active,
            1,
            "{vb-cable}",
            dir_reload_fail.path(),
            8,
            &policy_reload,
            |_| Ok(()),
        )?,
        8
    );
    let persisted_reload =
        pending(dir_reload_fail.path()).expect("pending rollback must survive reload failure");
    assert_eq!(
        persisted_reload
            .format
            .as_ref()
            .and_then(|f| f.speakers_before),
        Some(orig_layout)
    );

    // 2b. If `set_speakers` write itself fails after journaling, `speakers_before` stays
    // persisted in `audio-recovery.json` so recovery checks/restores cleanly.
    let dir_write_fail = tempfile::tempdir()?;
    let policy_write_fail =
        SpyFormatPolicy::new(policy_with_layout(surround_71.clone(), 8, orig_layout))
            .recording_journal(dir_write_fail.path());
    policy_write_fail.fail_set_speakers.set(true);
    save(
        dir_write_fail.path(),
        &journal_for("{speakers}", "{vb-cable}"),
    )?;
    assert_eq!(
        set_channels_with(
            &mut active,
            1,
            "{vb-cable}",
            dir_write_fail.path(),
            8,
            &policy_write_fail,
            |_| Ok(()),
        )?,
        8
    );
    let persisted_write_fail =
        pending(dir_write_fail.path()).expect("pending rollback must survive write failure");
    assert_eq!(
        persisted_write_fail
            .format
            .as_ref()
            .and_then(|f| f.speakers_before),
        Some(orig_layout)
    );

    // 3. When speakers already match `current`, matching-channel `set_channels_with` performs zero
    // speaker writes and leaves `speakers_before` as `None`.
    let dir_aligned = tempfile::tempdir()?;
    let aligned_policy = FakeFormatPolicy::new(surround_71.clone(), 8);
    save(
        dir_aligned.path(),
        &Journal {
            before: std::array::from_fn(|_| Some("{speakers}".into())),
            applied: "{vb-cable}".into(),
            format: Some(FormatChange {
                id: "{vb-cable}".into(),
                before: surround_71.clone(),
                applied: surround_71,
                speakers_before: None,
                speaker_rollback_pending: false,
            }),
            ..Journal::default()
        },
    )?;
    let marked_aligned = std::cell::Cell::new(0usize);
    assert_eq!(
        set_channels_with(
            &mut active,
            1,
            "{vb-cable}",
            dir_aligned.path(),
            8,
            &aligned_policy,
            |_| {
                marked_aligned.set(marked_aligned.get() + 1);
                Ok(())
            },
        )?,
        8
    );
    assert!(aligned_policy.events.borrow().is_empty());
    assert_eq!(marked_aligned.get(), 0);
    assert_eq!(
        pending(dir_aligned.path())
            .and_then(|j| j.format)
            .and_then(|f| f.speakers_before),
        None
    );
    Ok(())
}

#[test]
fn reacquisition_inherits_pending_speaker_recovery_when_format_already_returned_to_before()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let stereo = virtual_format(2, Sample::Pcm16, false);
    let surround_71 = virtual_format(8, Sample::Float32, false);
    let surround_51 = virtual_format(6, Sample::Float32, false);
    let orig_layout = SpeakerLayout {
        physical: Some(3),
        full_range: Some(0),
    };

    // Pending journal left by `journal.rs` when `set_format` already returned the sink to
    // `before` (`stereo`), while `restore_speaker_layout` failed (`applied != current`).
    let pending_journal = Journal {
        before: std::array::from_fn(|_| Some("{speakers}".into())),
        applied: "{vb-cable}".into(),
        format: Some(FormatChange {
            id: "{vb-cable}".into(),
            before: stereo.clone(),
            applied: surround_71.clone(),
            speakers_before: Some(orig_layout),
            speaker_rollback_pending: false,
        }),
        ..Journal::default()
    };

    // 1. Reacquisition on `{vb-cable}` with `current == before` inherits the pending
    // `FormatChange` (case-insensitively), preserving `speakers_before` and normalizing `applied`.
    let inherited = inherit_pending_format(Some(&pending_journal), "{VB-CABLE}", &stereo)
        .expect("pending speaker recovery must be inherited when before == current");
    assert_eq!(inherited.before, stereo);
    assert_eq!(inherited.applied, stereo);
    assert_eq!(inherited.speakers_before, Some(orig_layout));

    // Negative cases: no pending speaker rollback (`speakers_before == None`), unrelated current
    // format, or different endpoint must NOT inherit.
    let without_speakers = Journal {
        format: Some(FormatChange {
            id: "{vb-cable}".into(),
            before: stereo.clone(),
            applied: surround_71.clone(),
            speakers_before: None,
            speaker_rollback_pending: false,
        }),
        ..pending_journal.clone()
    };
    assert!(inherit_pending_format(Some(&without_speakers), "{vb-cable}", &stereo).is_none());
    assert!(inherit_pending_format(Some(&pending_journal), "{vb-cable}", &surround_51).is_none());
    assert!(inherit_pending_format(Some(&pending_journal), "{other}", &stereo).is_none());

    // 2. Across reconnects (both matching stereo and re-switching to 7.1 while speakers are still
    // stuck at 7.1), `apply_virtual_format_with` keeps the ORIGINAL `orig_layout` intact.
    let stereo_reconnect_policy = FakeFormatPolicy::new(stereo.clone(), 8);
    stereo_reconnect_policy.speakers.replace(Some(0x63f));
    stereo_reconnect_policy
        .full_range_speakers
        .replace(Some(0x637));
    let mut stereo_reconnect_journal = Journal {
        before: std::array::from_fn(|_| Some("{speakers}".into())),
        applied: "{vb-cable}".into(),
        format: Some(inherited.clone()),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with(
            &stereo_reconnect_policy,
            "{vb-cable}",
            2,
            16,
            dir.path(),
            &mut stereo_reconnect_journal,
            |_| Ok(()),
        )?,
        2
    );
    assert_eq!(
        stereo_reconnect_journal
            .format
            .as_ref()
            .and_then(|f| f.speakers_before),
        Some(orig_layout)
    );

    let policy = FakeFormatPolicy::new(stereo.clone(), 8);
    policy.speakers.replace(Some(0x63f));
    policy.full_range_speakers.replace(Some(0x637));
    let mut reconnect_journal = Journal {
        before: std::array::from_fn(|_| Some("{speakers}".into())),
        applied: "{vb-cable}".into(),
        format: Some(inherited),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with(
            &policy,
            "{vb-cable}",
            8,
            32,
            dir.path(),
            &mut reconnect_journal,
            |_| Ok(()),
        )?,
        8
    );
    let persisted = pending(dir.path()).expect("reconnect journal must remain pending");
    assert_eq!(
        persisted.format.as_ref().and_then(|f| f.speakers_before),
        Some(orig_layout)
    );
    assert_eq!(
        persisted.format.as_ref().map(|f| f.before.as_slice()),
        Some(stereo.as_slice())
    );
    assert_eq!(
        persisted.format.as_ref().map(|f| f.applied.as_slice()),
        Some(surround_71.as_slice())
    );

    // Final teardown restores BOTH `stereo` and original `(Some(3), Some(0))` verbatim.
    let all = vec![speakers_endpoint(), user_sink_endpoint("{vb-cable}")];
    let backend = SpeakerRestoreBackend::new(
        "{vb-cable}",
        surround_71,
        SpeakerLayout {
            physical: Some(0x63f),
            full_range: Some(0x637),
        },
    );
    restore_with(dir.path(), &all, false, &backend)?;
    assert_eq!(backend.current_format(), stereo);
    assert_eq!(backend.layout(), orig_layout);
    assert!(!has_pending_playback(dir.path()));
    Ok(())
}

#[test]
fn host_owned_virtual_sink_preserves_and_retries_failed_rejection_speaker_rollback() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let stereo = virtual_format(2, Sample::Pcm16, false);
    let orig_layout = SpeakerLayout {
        physical: Some(3),
        full_range: Some(0),
    };
    let all = vec![hdmi_tv_endpoint(), steam_endpoint("{steam}")];

    // 1. Stereo-only host-owned virtual sink rejects 7.1/5.1 AND fails speaker rollback:
    // `format.rs` must persist `speaker_rollback_pending = true` with `speakers_before`.
    let policy = policy_with_layout(stereo.clone(), 2, orig_layout);
    policy.fail_restore_speaker_layout.set(true);
    let mut journal = journal_for("{hdmi-tv}", "{steam}");
    assert!(
        apply_virtual_format_with(&policy, "{steam}", 8, 16, dir.path(), &mut journal, |_| {
            Ok(())
        })
        .is_err()
    );
    let fmt = journal
        .format
        .as_ref()
        .expect("failed rejection rollback must keep FormatChange pending");
    assert_eq!(fmt.speakers_before, Some(orig_layout));
    assert!(fmt.speaker_rollback_pending);
    let persisted = pending(dir.path()).expect("journal must remain pending on disk");
    assert!(
        persisted
            .format
            .as_ref()
            .is_some_and(|f| f.speaker_rollback_pending && f.speakers_before == Some(orig_layout))
    );

    // 2. Teardown on host-owned `{steam}` MUST NOT discard the pending speaker rollback while
    // `restore_speaker_layout` fails; once it succeeds, restores `orig_layout` with zero
    // `set_format` calls and clears the journal.
    let backend = SpeakerRestoreBackend::new(
        "{steam}",
        stereo.clone(),
        SpeakerLayout {
            physical: Some(0x3f),
            full_range: Some(0x37),
        },
    );
    *backend.fail_restore_layout.lock().unwrap() = true;
    assert!(restore_with(dir.path(), &all, false, &backend).is_err());
    assert!(backend.set_format_calls.lock().unwrap().is_empty());
    assert_eq!(
        *backend.restore_layout_calls.lock().unwrap(),
        vec![orig_layout]
    );
    let still_pending =
        pending(dir.path()).expect("failed speaker restore on host-owned sink must keep pending");
    assert!(
        still_pending.format.as_ref().is_some_and(|f| {
            f.speaker_rollback_pending && f.speakers_before == Some(orig_layout)
        })
    );

    *backend.fail_restore_layout.lock().unwrap() = false;
    restore_with(dir.path(), &all, false, &backend)?;
    assert!(backend.set_format_calls.lock().unwrap().is_empty());
    assert_eq!(backend.layout(), orig_layout);
    assert!(!has_pending_playback(dir.path()));

    // 3. Normal host-owned teardown (`speaker_rollback_pending == false`) still retains the
    // 48 kHz surround format and speakers without touching `restore_speaker_layout`.
    let surround_71 = virtual_format(8, Sample::Float32, false);
    save(
        dir.path(),
        &Journal {
            format: Some(FormatChange {
                id: "{steam}".into(),
                before: stereo,
                applied: surround_71.clone(),
                speakers_before: Some(orig_layout),
                speaker_rollback_pending: false,
            }),
            ..journal_for("{hdmi-tv}", "{steam}")
        },
    )?;
    *backend.playback.lock().unwrap() = std::array::from_fn(|_| Some("{steam}".into()));
    *backend.current_format.lock().unwrap() = surround_71;
    *backend.layout.lock().unwrap() = SpeakerLayout {
        physical: Some(0x63f),
        full_range: Some(0x637),
    };
    backend.restore_layout_calls.lock().unwrap().clear();
    restore_with(dir.path(), &all, false, &backend)?;
    assert!(backend.restore_layout_calls.lock().unwrap().is_empty());
    assert!(backend.set_format_calls.lock().unwrap().is_empty());
    assert_eq!(
        backend.layout(),
        SpeakerLayout {
            physical: Some(0x63f),
            full_range: Some(0x637),
        }
    );
    assert!(!has_pending_playback(dir.path()));
    Ok(())
}

#[test]
fn unmutated_speakers_leave_speakers_before_none_and_preserve_user_changes_on_teardown()
-> Result<()> {
    let all = vec![speakers_endpoint(), user_sink_endpoint("{vb-cable}")];

    // 1. Matching-format fast path where speakers already match: `speakers_before` stays `None`,
    // so a speaker layout change made by the user during streaming is NOT overwritten on teardown.
    let dir_match = tempfile::tempdir()?;
    let surround_71 = virtual_format(8, Sample::Float32, false);
    let policy_match = FakeFormatPolicy::new(surround_71.clone(), 8);
    let mut journal_match = journal_for("{speakers}", "{vb-cable}");
    assert_eq!(
        apply_virtual_format_with(
            &policy_match,
            "{vb-cable}",
            8,
            24,
            dir_match.path(),
            &mut journal_match,
            |_| Ok(()),
        )?,
        8
    );
    assert!(policy_match.speaker_writes.borrow().is_empty());
    assert_eq!(
        journal_match
            .format
            .as_ref()
            .and_then(|f| f.speakers_before),
        None
    );
    save(dir_match.path(), &journal_match)?;

    let user_choice = SpeakerLayout {
        physical: Some(0x3f),
        full_range: Some(0),
    };
    let backend_match = SpeakerRestoreBackend::new("{vb-cable}", surround_71.clone(), user_choice);
    restore_with(dir_match.path(), &all, false, &backend_match)?;
    assert!(
        backend_match
            .restore_layout_calls
            .lock()
            .unwrap()
            .is_empty()
    );
    assert_eq!(backend_match.layout(), user_choice);
    assert!(!has_pending_playback(dir_match.path()));

    // 2. Format switch (44.1 kHz stereo -> 48 kHz stereo) where stereo speakers already matched:
    // `set_speakers` is never called, `speakers_before` stays `None`, and teardown restores only
    // the 44.1 kHz mix format without overwriting the user's mid-stream speaker change.
    let dir_switch = tempfile::tempdir()?;
    let stereo_44k = device_format(2, 44_100, Sample::Pcm16, 3);
    let policy_switch = FakeFormatPolicy::new(stereo_44k.clone(), 8);
    let mut journal_switch = journal_for("{speakers}", "{vb-cable}");
    assert_eq!(
        apply_virtual_format_with(
            &policy_switch,
            "{vb-cable}",
            2,
            16,
            dir_switch.path(),
            &mut journal_switch,
            |_| Ok(()),
        )?,
        2
    );
    assert!(policy_switch.speaker_writes.borrow().is_empty());
    assert_eq!(
        journal_switch
            .format
            .as_ref()
            .and_then(|f| f.speakers_before),
        None
    );
    assert_eq!(
        pending(dir_switch.path())
            .and_then(|j| j.format)
            .and_then(|f| f.speakers_before),
        None
    );

    let applied_48k = policy_switch.format("{vb-cable}")?;
    let user_stereo_choice = SpeakerLayout {
        physical: Some(3),
        full_range: Some(0),
    };
    let backend_switch = SpeakerRestoreBackend::new("{vb-cable}", applied_48k, user_stereo_choice);
    restore_with(dir_switch.path(), &all, false, &backend_switch)?;
    assert!(
        backend_switch
            .restore_layout_calls
            .lock()
            .unwrap()
            .is_empty()
    );
    assert_eq!(backend_switch.current_format(), stereo_44k);
    assert_eq!(backend_switch.layout(), user_stereo_choice);
    assert!(!has_pending_playback(dir_switch.path()));

    // 3. Reconnect with an inherited `speakers_before` from a prior pending journal still
    // preserves it even when the new acquire does not mutate speakers itself.
    let prior_orig = SpeakerLayout {
        physical: Some(3),
        full_range: Some(0),
    };
    let mut inherited_journal = Journal {
        format: Some(FormatChange {
            id: "{vb-cable}".into(),
            before: stereo_44k,
            applied: surround_71,
            speakers_before: Some(prior_orig),
            speaker_rollback_pending: false,
        }),
        ..journal_for("{speakers}", "{vb-cable}")
    };
    assert_eq!(
        apply_virtual_format_with(
            &policy_match,
            "{vb-cable}",
            8,
            24,
            dir_match.path(),
            &mut inherited_journal,
            |_| Ok(()),
        )?,
        8
    );
    assert!(policy_match.speaker_writes.borrow().is_empty());
    assert_eq!(
        inherited_journal
            .format
            .as_ref()
            .and_then(|f| f.speakers_before),
        Some(prior_orig)
    );
    Ok(())
}

#[test]
fn reacquisition_preserves_pending_speaker_recovery_when_managed_virtual_is_false() -> Result<()> {
    let stereo = virtual_format(2, Sample::Pcm16, false);
    let surround_71 = virtual_format(8, Sample::Float32, false);
    let orig_layout = SpeakerLayout {
        physical: Some(3),
        full_range: Some(0),
    };
    let all = vec![
        speakers_endpoint(),
        user_sink_endpoint("{vb-cable}"),
        steam_endpoint("{steam}"),
    ];

    // 1. Reconnect with `host_audio = true` (`managed_virtual == false`) selecting the
    // previously managed custom sink `{vb-cable}` whose format already returned to `before`
    // (`stereo`) while `speakers_before` restoration is still pending: `seed_acquire_format`
    // inherits the pending recovery BEFORE `apply_acquire_defaults` / `save` overwrite the
    // journal, and final teardown restores `orig_layout` verbatim.
    let dir_same = tempfile::tempdir()?;
    let pending_same = Journal {
        format: Some(FormatChange {
            id: "{vb-cable}".into(),
            before: stereo.clone(),
            applied: surround_71,
            speakers_before: Some(orig_layout),
            speaker_rollback_pending: false,
        }),
        ..journal_for("{speakers}", "{vb-cable}")
    };
    save(dir_same.path(), &pending_same)?;
    let pending_before = pending(dir_same.path());
    let seeded_same = seed_acquire_format(pending_before.as_ref(), "{VB-CABLE}", || {
        Some(stereo.clone())
    })
    .expect("non-virtual reacquisition on target endpoint must inherit pending speaker recovery");
    assert_eq!(seeded_same.before, stereo);
    assert_eq!(seeded_same.applied, stereo);
    assert_eq!(seeded_same.speakers_before, Some(orig_layout));

    let journal_same = Journal {
        format: Some(seeded_same),
        ..journal_for("{speakers}", "{vb-cable}")
    };
    let defaults_same = std::array::from_fn(|_| Some("{vb-cable}".into()));
    apply_acquire_defaults(
        dir_same.path(),
        "{vb-cable}",
        &defaults_same,
        &journal_same,
        |_, _| Ok(()),
        |_| Ok(()),
    )?;
    save(dir_same.path(), &journal_same)?;
    let persisted_same = pending(dir_same.path()).expect("journal must remain pending on disk");
    assert_eq!(
        persisted_same
            .format
            .as_ref()
            .and_then(|f| f.speakers_before),
        Some(orig_layout)
    );
    let backend_same = SpeakerRestoreBackend::new(
        "{vb-cable}",
        stereo.clone(),
        SpeakerLayout {
            physical: Some(0x63f),
            full_range: Some(0x637),
        },
    );
    restore_with(dir_same.path(), &all, false, &backend_same)?;
    assert_eq!(backend_same.layout(), orig_layout);
    assert!(!has_pending_playback(dir_same.path()));

    // 1b. If reading `policy.format` fails on the target endpoint, pending recovery is still
    // preserved conservatively instead of being discarded.
    let seeded_unreadable = seed_acquire_format(pending_before.as_ref(), "{vb-cable}", || None)
        .expect("format read error must not drop pending speaker recovery");
    assert_eq!(seeded_unreadable.speakers_before, Some(orig_layout));

    // 2. Reconnect with `host_audio = true` (`managed_virtual == false`) selecting a DIFFERENT
    // endpoint `{speakers}` while host-owned `{steam}` still has `speaker_rollback_pending`:
    // `seed_acquire_format` preserves `{steam}`'s `FormatChange` without even probing
    // `{speakers}`'s format, and teardown restores `{steam}`'s speakers verbatim.
    let dir_other = tempfile::tempdir()?;
    let pending_steam = Journal {
        format: Some(FormatChange {
            id: "{steam}".into(),
            before: stereo.clone(),
            applied: stereo.clone(),
            speakers_before: Some(orig_layout),
            speaker_rollback_pending: true,
        }),
        ..journal_for("{speakers}", "{steam}")
    };
    save(dir_other.path(), &pending_steam)?;
    let pending_other = pending(dir_other.path());
    let mut probed_selected = false;
    let seeded_other = seed_acquire_format(pending_other.as_ref(), "{speakers}", || {
        probed_selected = true;
        Some(stereo.clone())
    })
    .expect("pending speaker rollback on another endpoint must be preserved");
    assert!(
        !probed_selected,
        "preserving another endpoint's FormatChange must not probe selected_id's format"
    );
    assert_eq!(seeded_other.id, "{steam}");
    assert_eq!(seeded_other.speakers_before, Some(orig_layout));
    assert!(seeded_other.speaker_rollback_pending);

    let journal_other = Journal {
        format: Some(seeded_other),
        ..journal_for("{speakers}", "{speakers}")
    };
    save(dir_other.path(), &journal_other)?;
    let backend_other = SpeakerRestoreBackend::new(
        "{speakers}",
        stereo.clone(),
        SpeakerLayout {
            physical: Some(0x63f),
            full_range: Some(0x637),
        },
    );
    restore_with(dir_other.path(), &all, false, &backend_other)?;
    assert_eq!(backend_other.layout(), orig_layout);
    assert!(!has_pending_playback(dir_other.path()));

    // 3. A no-op `FormatChange` on another endpoint (`before == applied`, no `speakers_before`,
    // no `speaker_rollback_pending`) is not carried onto `{speakers}`.
    let noop_other = Journal {
        format: Some(FormatChange {
            id: "{vb-cable}".into(),
            before: stereo.clone(),
            applied: stereo,
            speakers_before: None,
            speaker_rollback_pending: false,
        }),
        ..Journal::default()
    };
    assert!(seed_acquire_format(Some(&noop_other), "{speakers}", || None).is_none());
    Ok(())
}

#[test]
fn drifted_fallback_arms_speaker_rollback_pending_when_fallback_speaker_write_fails() -> Result<()>
{
    // 1. Start on host-owned `{steam}` with 5.1 mix format + stereo speaker properties
    // (`drifted == true`). Requesting 7.1 mutates speakers to 7.1 (`0x63f`), 7.1 `set_format`
    // is rejected (max 6ch), and writing the fallback 5.1 speaker mask (`0x3f`) fails.
    // Even though `drifted == true`, `speaker_rollback_pending` MUST be armed so host-owned
    // teardown restores `initial_speakers` instead of discarding the journal and leaving 7.1.
    let dir = tempfile::tempdir()?;
    let surround_51 = virtual_format(6, Sample::Float32, false);
    let initial_stereo = SpeakerLayout {
        physical: Some(3),
        full_range: Some(0),
    };
    let mut policy =
        SpyFormatPolicy::new(policy_with_layout(surround_51.clone(), 6, initial_stereo));
    policy.fail_speaker_mask = Some(0x3f);
    let mut journal = journal_for("{hdmi-tv}", "{steam}");
    let applied =
        apply_virtual_format_with(&policy, "{steam}", 8, 24, dir.path(), &mut journal, |_| {
            Ok(())
        })?;
    assert_eq!(applied, 6);
    assert_eq!(
        policy.speaker_layout("{steam}")?,
        SpeakerLayout {
            physical: Some(0x63f),
            full_range: Some(0x637),
        }
    );
    let fmt = journal
        .format
        .as_ref()
        .expect("FormatChange must remain armed");
    assert!(
        fmt.speaker_rollback_pending,
        "failed fallback speaker write after rejected 7.1 must arm speaker_rollback_pending even when drifted == true"
    );
    assert_eq!(fmt.speakers_before, Some(initial_stereo));
    let persisted = pending(dir.path()).expect("journal must remain pending on disk");
    assert!(persisted.format.as_ref().is_some_and(|f| {
        f.speaker_rollback_pending && f.speakers_before == Some(initial_stereo)
    }));

    // Host-owned `{steam}` teardown retries until `restore_speaker_layout` succeeds and
    // restores `initial_stereo` verbatim without touching `set_format`.
    let all = vec![hdmi_tv_endpoint(), steam_endpoint("{steam}")];
    let backend = SpeakerRestoreBackend::new(
        "{steam}",
        surround_51.clone(),
        SpeakerLayout {
            physical: Some(0x63f),
            full_range: Some(0x637),
        },
    );
    *backend.fail_restore_layout.lock().unwrap() = true;
    assert!(restore_with(dir.path(), &all, false, &backend).is_err());
    assert!(has_pending_playback(dir.path()));
    *backend.fail_restore_layout.lock().unwrap() = false;
    restore_with(dir.path(), &all, false, &backend)?;
    assert_eq!(backend.layout(), initial_stereo);
    assert!(backend.set_format_calls.lock().unwrap().is_empty());
    assert!(!has_pending_playback(dir.path()));

    // 2. When an inherited `prev_speakers` already existed, failed drifted fallback preserves
    // `prev_speakers` (instead of overwriting it with `initial_stereo`) and arms rollback.
    let dir_inherited = tempfile::tempdir()?;
    let inherited_orig = SpeakerLayout {
        physical: None,
        full_range: None,
    };
    let mut policy_inherited =
        SpyFormatPolicy::new(policy_with_layout(surround_51.clone(), 6, initial_stereo));
    policy_inherited.fail_speaker_mask = Some(0x3f);
    let mut journal_inherited = Journal {
        format: Some(FormatChange {
            id: "{steam}".into(),
            before: surround_51.clone(),
            applied: surround_51,
            speakers_before: Some(inherited_orig),
            speaker_rollback_pending: false,
        }),
        ..journal_for("{hdmi-tv}", "{steam}")
    };
    assert_eq!(
        apply_virtual_format_with(
            &policy_inherited,
            "{steam}",
            8,
            24,
            dir_inherited.path(),
            &mut journal_inherited,
            |_| Ok(()),
        )?,
        6
    );
    let fmt_inherited = journal_inherited.format.as_ref().unwrap();
    assert!(fmt_inherited.speaker_rollback_pending);
    assert_eq!(fmt_inherited.speakers_before, Some(inherited_orig));
    Ok(())
}

#[test]
fn mark_audio_hook_failure_restores_previous_journal_on_both_negotiation_paths() -> Result<()> {
    let stereo = virtual_format(2, Sample::Pcm16, false);
    let surround_51 = virtual_format(6, Sample::Float32, false);
    let surround_71 = virtual_format(8, Sample::Float32, false);
    let orig_layout = SpeakerLayout {
        physical: Some(3),
        full_range: Some(0),
    };

    // 1. Matching-format drifted path (`format.rs:586-593`): fresh acquire with `format = None`
    // where `mark_audio(true)` fails before any speaker mutation. Both in-memory `journal.format`
    // and on-disk `audio-recovery.json` must be restored cleanly so catching surround errors
    // never saves a stale `speakers_before`.
    let dir_match = tempfile::tempdir()?;
    let drifted_policy = FakeFormatPolicy::new(surround_71, 8);
    drifted_policy.speakers.replace(orig_layout.physical);
    drifted_policy
        .full_range_speakers
        .replace(orig_layout.full_range);
    let mut match_journal = Journal {
        before: std::array::from_fn(|_| Some("{speakers}".into())),
        applied: "{vb-cable}".into(),
        format: None,
        ..Journal::default()
    };
    assert!(
        apply_virtual_format_with(
            &drifted_policy,
            "{vb-cable}",
            8,
            24,
            dir_match.path(),
            &mut match_journal,
            |_| bail!("hook arming failed"),
        )
        .is_err()
    );
    assert!(drifted_policy.speaker_writes.borrow().is_empty());
    assert!(drifted_policy.set_calls.borrow().is_empty());
    assert!(
        match_journal.format.is_none(),
        "in-memory journal.format must be restored to None when mark_audio(true) fails"
    );
    assert!(
        !has_pending_playback(dir_match.path()),
        "on-disk journal must be cleared when no journal was pending before mark_audio(true) failed"
    );

    // 2. Format-switch path (`format.rs:665-678`): fresh acquire switching 2ch -> 8ch where
    // `mark_audio(true)` fails before any speaker or format mutation.
    let dir_switch = tempfile::tempdir()?;
    let switch_policy = FakeFormatPolicy::new(stereo.clone(), 8);
    switch_policy.speakers.replace(orig_layout.physical);
    switch_policy
        .full_range_speakers
        .replace(orig_layout.full_range);
    let mut switch_journal = Journal {
        before: std::array::from_fn(|_| Some("{speakers}".into())),
        applied: "{vb-cable}".into(),
        format: None,
        ..Journal::default()
    };
    assert!(
        apply_virtual_format_with(
            &switch_policy,
            "{vb-cable}",
            8,
            24,
            dir_switch.path(),
            &mut switch_journal,
            |_| bail!("hook arming failed"),
        )
        .is_err()
    );
    assert!(switch_policy.speaker_writes.borrow().is_empty());
    assert!(switch_policy.set_calls.borrow().is_empty());
    assert!(switch_journal.format.is_none());
    assert!(!has_pending_playback(dir_switch.path()));

    // 3. Existing prior journal on disk (`prev_format = Some(...)`) on both paths: failing
    // `mark_audio(true)` restores the exact prior `FormatChange` in memory and on disk.
    let dir_prev = tempfile::tempdir()?;
    let prev_fmt = FormatChange {
        id: "{vb-cable}".into(),
        before: stereo.clone(),
        applied: surround_51.clone(),
        speakers_before: Some(orig_layout),
        speaker_rollback_pending: false,
    };
    let prev_disk = Journal {
        before: std::array::from_fn(|_| Some("{speakers}".into())),
        applied: "{vb-cable}".into(),
        format: Some(prev_fmt),
        ..Journal::default()
    };
    save(dir_prev.path(), &prev_disk)?;
    let prev_policy = FakeFormatPolicy::new(surround_51.clone(), 8);
    let mut prev_journal = prev_disk;
    assert!(
        apply_virtual_format_with(
            &prev_policy,
            "{vb-cable}",
            8,
            24,
            dir_prev.path(),
            &mut prev_journal,
            |_| bail!("hook arming failed"),
        )
        .is_err()
    );
    assert!(prev_policy.speaker_writes.borrow().is_empty());
    let mem_fmt = prev_journal.format.as_ref().unwrap();
    assert_eq!(mem_fmt.before, stereo);
    assert_eq!(mem_fmt.applied, surround_51);
    assert_eq!(mem_fmt.speakers_before, Some(orig_layout));
    let disk_fmt = read_journal(dir_prev.path())?.format.unwrap();
    assert_eq!(disk_fmt.before, stereo);
    assert_eq!(disk_fmt.applied, surround_51);
    assert_eq!(disk_fmt.speakers_before, Some(orig_layout));

    // 3b. Matching-format drifted path with existing prior journal (`speakers_before: None`):
    // failing `mark_audio(true)` restores the exact prior `FormatChange` (reverting the
    // newly-written `speakers_before` back to `None`) in memory and on disk.
    let dir_prev_match = tempfile::tempdir()?;
    let prev_match_disk = Journal {
        before: std::array::from_fn(|_| Some("{speakers}".into())),
        applied: "{vb-cable}".into(),
        format: Some(FormatChange {
            id: "{vb-cable}".into(),
            before: stereo.clone(),
            applied: surround_51.clone(),
            speakers_before: None,
            speaker_rollback_pending: false,
        }),
        ..Journal::default()
    };
    save(dir_prev_match.path(), &prev_match_disk)?;
    let prev_match_policy = FakeFormatPolicy::new(surround_51.clone(), 8);
    prev_match_policy.speakers.replace(orig_layout.physical);
    prev_match_policy
        .full_range_speakers
        .replace(orig_layout.full_range);
    let mut prev_match_journal = prev_match_disk;
    assert!(
        apply_virtual_format_with(
            &prev_match_policy,
            "{vb-cable}",
            6,
            24,
            dir_prev_match.path(),
            &mut prev_match_journal,
            |_| bail!("hook arming failed"),
        )
        .is_err()
    );
    assert!(prev_match_policy.speaker_writes.borrow().is_empty());
    let mem_match_fmt = prev_match_journal.format.as_ref().unwrap();
    assert_eq!(mem_match_fmt.before, stereo);
    assert_eq!(mem_match_fmt.applied, surround_51);
    assert_eq!(mem_match_fmt.speakers_before, None);
    let disk_match_fmt = read_journal(dir_prev_match.path())?.format.unwrap();
    assert_eq!(disk_match_fmt.before, stereo);
    assert_eq!(disk_match_fmt.applied, surround_51);
    assert_eq!(disk_match_fmt.speakers_before, None);

    // 4. Mid-fallback hook failure AFTER candidate 1 (7.1) already mutated speakers: rolls
    // speakers back to `initial_speakers` verbatim and restores `journal.format` cleanly.
    let dir_mid = tempfile::tempdir()?;
    let mid_policy = FakeFormatPolicy::new(stereo, 6);
    mid_policy.speakers.replace(orig_layout.physical);
    mid_policy
        .full_range_speakers
        .replace(orig_layout.full_range);
    let hook_calls = std::cell::Cell::new(0usize);
    let mut mid_journal = Journal {
        before: std::array::from_fn(|_| Some("{speakers}".into())),
        applied: "{vb-cable}".into(),
        format: None,
        ..Journal::default()
    };
    assert!(
        apply_virtual_format_with(
            &mid_policy,
            "{vb-cable}",
            8,
            24,
            dir_mid.path(),
            &mut mid_journal,
            |_| {
                let n = hook_calls.get();
                hook_calls.set(n + 1);
                if n == 0 {
                    Ok(())
                } else {
                    bail!("transient hook failure on second candidate")
                }
            },
        )
        .is_err()
    );
    assert_eq!(mid_policy.speaker_layout("{vb-cable}")?, orig_layout);
    assert!(mid_journal.format.is_none());
    assert!(!has_pending_playback(dir_mid.path()));
    Ok(())
}

#[test]
fn lower_format_fallback_returning_to_initial_speakers_clears_temporary_speakers_before()
-> Result<()> {
    let all = vec![speakers_endpoint(), user_sink_endpoint("{vb-cable}")];
    let surround_51_44k = device_format(6, 44_100, Sample::Float32, 0x3f);
    let initial_51_speakers = SpeakerLayout {
        physical: Some(0x3f),
        full_range: Some(0x37),
    };

    // 1. Starting at 44.1 kHz 5.1 with matching 5.1 speakers (`prev_speakers == None`),
    // rejecting 7.1 and succeeding on 48 kHz 5.1 returns speakers back to `initial_speakers`:
    // temporary `speakers_before` MUST be cleared to `None` so non-virtual teardown restores
    // only the 44.1 kHz mix format without overwriting subsequent user speaker changes.
    let dir = tempfile::tempdir()?;
    let policy = FakeFormatPolicy::new(surround_51_44k.clone(), 6);
    let mut journal = journal_for("{speakers}", "{vb-cable}");
    let applied = apply_virtual_format_with(
        &policy,
        "{vb-cable}",
        8,
        24,
        dir.path(),
        &mut journal,
        |_| Ok(()),
    )?;
    assert_eq!(applied, 6);
    assert_eq!(*policy.speaker_writes.borrow(), vec![0x63f, 0x3f]);
    assert_eq!(policy.speaker_layout("{vb-cable}")?, initial_51_speakers);
    let fmt = journal.format.as_ref().unwrap();
    assert_eq!(fmt.before, surround_51_44k);
    assert_eq!(sample_layout(&fmt.applied).0, 6);
    assert_eq!(sample_layout(&fmt.applied).1, 48_000);
    assert_eq!(
        fmt.speakers_before, None,
        "temporary speakers_before must be cleared once lower-format fallback returns to initial_speakers"
    );
    let persisted = pending(dir.path()).expect("journal must stay pending for 44.1 kHz restore");
    assert_eq!(
        persisted.format.as_ref().and_then(|f| f.speakers_before),
        None
    );

    let user_midstream_layout = SpeakerLayout {
        physical: Some(3),
        full_range: Some(0),
    };
    let backend = SpeakerRestoreBackend::new(
        "{vb-cable}",
        policy.format("{vb-cable}")?,
        user_midstream_layout,
    );
    restore_with(dir.path(), &all, false, &backend)?;
    assert_eq!(backend.current_format(), surround_51_44k);
    assert!(
        backend.restore_layout_calls.lock().unwrap().is_empty(),
        "teardown must not overwrite subsequent user speaker changes"
    );
    assert_eq!(backend.layout(), user_midstream_layout);
    assert!(!has_pending_playback(dir.path()));

    // 2. When an inherited `prev_speakers` existed, the same fallback MUST preserve it.
    let dir_inherited = tempfile::tempdir()?;
    let inherited_orig = SpeakerLayout {
        physical: Some(3),
        full_range: Some(0),
    };
    let policy_inherited = FakeFormatPolicy::new(surround_51_44k.clone(), 6);
    let mut journal_inherited = Journal {
        before: std::array::from_fn(|_| Some("{speakers}".into())),
        applied: "{vb-cable}".into(),
        format: Some(FormatChange {
            id: "{vb-cable}".into(),
            before: surround_51_44k.clone(),
            applied: surround_51_44k.clone(),
            speakers_before: Some(inherited_orig),
            speaker_rollback_pending: false,
        }),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with(
            &policy_inherited,
            "{vb-cable}",
            8,
            24,
            dir_inherited.path(),
            &mut journal_inherited,
            |_| Ok(()),
        )?,
        6
    );
    assert_eq!(
        journal_inherited
            .format
            .as_ref()
            .and_then(|f| f.speakers_before),
        Some(inherited_orig)
    );
    assert_eq!(
        pending(dir_inherited.path())
            .and_then(|j| j.format)
            .and_then(|f| f.speakers_before),
        Some(inherited_orig)
    );

    // 3. When initial 5.1 speakers were non-full-range (`full_range: Some(0)`), the fallback
    // writes full-range 5.1 (`full_range: Some(0x37)`) != `initial_speakers`, so
    // `speakers_before` MUST be retained for teardown.
    let dir_small = tempfile::tempdir()?;
    let non_full_range_51 = SpeakerLayout {
        physical: Some(0x3f),
        full_range: Some(0),
    };
    let policy_small = FakeFormatPolicy::new(surround_51_44k, 6);
    policy_small.speakers.replace(non_full_range_51.physical);
    policy_small
        .full_range_speakers
        .replace(non_full_range_51.full_range);
    let mut journal_small = Journal {
        before: std::array::from_fn(|_| Some("{speakers}".into())),
        applied: "{vb-cable}".into(),
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with(
            &policy_small,
            "{vb-cable}",
            8,
            24,
            dir_small.path(),
            &mut journal_small,
            |_| Ok(()),
        )?,
        6
    );
    assert_eq!(
        journal_small
            .format
            .as_ref()
            .and_then(|f| f.speakers_before),
        Some(non_full_range_51)
    );
    Ok(())
}

#[test]
fn managed_reacquisition_on_different_endpoint_preserves_and_restores_retired_formats() -> Result<()>
{
    use std::collections::BTreeMap as Map;

    struct MultiEndpointRestoreBackend {
        playback: Mutex<[Option<String>; 3]>,
        formats: Mutex<Map<String, Vec<u8>>>,
        layouts: Mutex<Map<String, SpeakerLayout>>,
        fail_restore_layout_for: Mutex<Vec<String>>,
        set_format_calls: Mutex<Vec<(String, Vec<u8>)>>,
        restore_layout_calls: Mutex<Vec<(String, SpeakerLayout)>>,
    }

    impl RestoreBackend for MultiEndpointRestoreBackend {
        fn defaults_for(&self, flow: EDataFlow) -> Result<[Option<String>; 3]> {
            Ok(if flow == eRender {
                self.playback.lock().unwrap().clone()
            } else {
                Default::default()
            })
        }
        fn set_default(&self, id: &str, role: ERole) -> Result<()> {
            let index = ROLES.iter().position(|r| *r == role).unwrap();
            self.playback.lock().unwrap()[index] = Some(id.to_owned());
            Ok(())
        }
        fn format(&self, id: &str) -> Result<Vec<u8>> {
            self.formats
                .lock()
                .unwrap()
                .get(&id.to_ascii_lowercase())
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("unknown endpoint format {id}"))
        }
        fn set_format(&self, id: &str, format: &[u8]) -> Result<()> {
            self.set_format_calls
                .lock()
                .unwrap()
                .push((id.to_owned(), format.to_vec()));
            self.formats
                .lock()
                .unwrap()
                .insert(id.to_ascii_lowercase(), format.to_vec());
            Ok(())
        }
        fn speaker_layout(&self, id: &str) -> Result<SpeakerLayout> {
            self.layouts
                .lock()
                .unwrap()
                .get(&id.to_ascii_lowercase())
                .copied()
                .ok_or_else(|| anyhow::anyhow!("unknown endpoint layout {id}"))
        }
        fn restore_speaker_layout(&self, id: &str, layout: SpeakerLayout) -> Result<()> {
            if self
                .fail_restore_layout_for
                .lock()
                .unwrap()
                .iter()
                .any(|blocked| blocked.eq_ignore_ascii_case(id))
            {
                bail!("speaker property write rejected for {id}");
            }
            self.restore_layout_calls
                .lock()
                .unwrap()
                .push((id.to_owned(), layout));
            self.layouts
                .lock()
                .unwrap()
                .insert(id.to_ascii_lowercase(), layout);
            Ok(())
        }
    }

    let stereo = virtual_format(2, Sample::Pcm16, false);
    let surround_51 = virtual_format(6, Sample::Float32, false);
    let surround_71 = virtual_format(8, Sample::Float32, false);
    let orig_a = SpeakerLayout {
        physical: Some(3),
        full_range: Some(0),
    };
    let orig_b = SpeakerLayout {
        physical: Some(3),
        full_range: Some(3),
    };
    let all = vec![
        speakers_endpoint(),
        user_sink_endpoint("{vb-cable-a}"),
        user_sink_endpoint("{vb-cable-b}"),
        steam_endpoint("{steam}"),
    ];

    // 1. Endpoint A (`{vb-cable-a}`) has a pending format + speaker recovery; managed virtual
    // reacquisition negotiates a DIFFERENT endpoint B (`{vb-cable-b}`) to 7.1 (succeeding and
    // persisting). A must be moved into `retired_formats` instead of overwritten, survive
    // partial teardown failure when A's speaker restore fails while B succeeds, and clear only
    // once A is restored too.
    let dir = tempfile::tempdir()?;
    let pending_a = Journal {
        before: std::array::from_fn(|_| Some("{speakers}".into())),
        applied: "{vb-cable-a}".into(),
        format: Some(FormatChange {
            id: "{vb-cable-a}".into(),
            before: stereo.clone(),
            applied: surround_51.clone(),
            speakers_before: Some(orig_a),
            speaker_rollback_pending: false,
        }),
        ..Journal::default()
    };
    save(dir.path(), &pending_a)?;
    let pending_before = pending(dir.path());
    let (seeded_fmt, seeded_retired) =
        preserve_pending_formats(pending_before.as_ref(), "{vb-cable-b}", Some(&stereo));
    assert!(seeded_fmt.is_none());
    assert_eq!(seeded_retired.len(), 1);
    assert_eq!(seeded_retired[0].id, "{vb-cable-a}");

    let policy_b = FakeFormatPolicy::new(stereo.clone(), 8);
    policy_b.speakers.replace(orig_b.physical);
    policy_b.full_range_speakers.replace(orig_b.full_range);
    let mut journal_b = Journal {
        before: std::array::from_fn(|_| Some("{speakers}".into())),
        applied: "{vb-cable-b}".into(),
        format: seeded_fmt,
        retired_formats: seeded_retired,
        ..Journal::default()
    };
    assert_eq!(
        apply_virtual_format_with(
            &policy_b,
            "{vb-cable-b}",
            8,
            32,
            dir.path(),
            &mut journal_b,
            |_| Ok(()),
        )?,
        8
    );
    let persisted = pending(dir.path()).expect("journal must remain pending on disk");
    let fmt_b = persisted
        .format
        .as_ref()
        .expect("endpoint B must own journal.format");
    assert_eq!(fmt_b.id, "{vb-cable-b}");
    assert_eq!(fmt_b.before, stereo);
    assert_eq!(fmt_b.applied, surround_71);
    assert_eq!(fmt_b.speakers_before, Some(orig_b));
    assert_eq!(
        persisted.retired_formats.len(),
        1,
        "endpoint A's pending recovery must remain in retired_formats after B persists"
    );
    assert_eq!(persisted.retired_formats[0].id, "{vb-cable-a}");
    assert_eq!(persisted.retired_formats[0].before, stereo);
    assert_eq!(persisted.retired_formats[0].applied, surround_51);
    assert_eq!(persisted.retired_formats[0].speakers_before, Some(orig_a));

    // Teardown pass 1: B restores cleanly while A's speaker layout restore fails (A's mix format
    // returns to stereo). B must be cleared from `journal.format`, while A stays pending in
    // `retired_formats` on disk for retry.
    let backend = MultiEndpointRestoreBackend {
        playback: Mutex::new(std::array::from_fn(|_| Some("{vb-cable-b}".into()))),
        formats: Mutex::new(Map::from([
            ("{vb-cable-a}".to_owned(), surround_51.clone()),
            ("{vb-cable-b}".to_owned(), surround_71.clone()),
        ])),
        layouts: Mutex::new(Map::from([
            (
                "{vb-cable-a}".to_owned(),
                SpeakerLayout {
                    physical: Some(0x3f),
                    full_range: Some(0x37),
                },
            ),
            (
                "{vb-cable-b}".to_owned(),
                SpeakerLayout {
                    physical: Some(0x63f),
                    full_range: Some(0x637),
                },
            ),
        ])),
        fail_restore_layout_for: Mutex::new(vec!["{vb-cable-a}".into()]),
        set_format_calls: Mutex::new(Vec::new()),
        restore_layout_calls: Mutex::new(Vec::new()),
    };
    assert!(restore_with(dir.path(), &all, false, &backend).is_err());
    assert_eq!(backend.format("{vb-cable-b}")?, stereo);
    assert_eq!(backend.speaker_layout("{vb-cable-b}")?, orig_b);
    assert_eq!(backend.format("{vb-cable-a}")?, stereo);
    let partial = pending(dir.path()).expect("journal must remain pending until A recovers");
    assert!(
        partial.format.is_none(),
        "recovered endpoint B must be cleared from journal.format on partial failure"
    );
    assert_eq!(partial.retired_formats.len(), 1);
    assert_eq!(partial.retired_formats[0].id, "{vb-cable-a}");

    // Teardown pass 2: A's speaker property store succeeds -> A restores `orig_a` without
    // touching B again, and `audio-recovery.json` clears completely.
    backend.fail_restore_layout_for.lock().unwrap().clear();
    let b_format_calls_before = backend.set_format_calls.lock().unwrap().len();
    restore_with(dir.path(), &all, false, &backend)?;
    assert_eq!(backend.speaker_layout("{vb-cable-a}")?, orig_a);
    assert_eq!(
        backend.set_format_calls.lock().unwrap().len(),
        b_format_calls_before,
        "retry must not re-set mix formats after both already returned to before"
    );
    assert!(!has_pending_playback(dir.path()));

    // 2. Direct call to `apply_virtual_format_with` when `journal.format` still holds a
    // different endpoint A (`{steam}` with `speaker_rollback_pending = true`) also retires A
    // cleanly into `retired_formats` when negotiating B (`{vb-cable-b}`), and teardown restores
    // `{steam}`'s speakers without touching `{steam}`'s mix format while restoring B's format and
    // speakers.
    let dir_direct = tempfile::tempdir()?;
    let orig_steam = SpeakerLayout {
        physical: Some(3),
        full_range: Some(0),
    };
    let mut direct_journal = Journal {
        before: std::array::from_fn(|_| Some("{speakers}".into())),
        applied: "{vb-cable-b}".into(),
        format: Some(FormatChange {
            id: "{steam}".into(),
            before: surround_51.clone(),
            applied: surround_51.clone(),
            speakers_before: Some(orig_steam),
            speaker_rollback_pending: true,
        }),
        ..Journal::default()
    };
    let policy_direct = FakeFormatPolicy::new(stereo.clone(), 8);
    policy_direct.speakers.replace(orig_b.physical);
    policy_direct.full_range_speakers.replace(orig_b.full_range);
    assert_eq!(
        apply_virtual_format_with(
            &policy_direct,
            "{vb-cable-b}",
            8,
            32,
            dir_direct.path(),
            &mut direct_journal,
            |_| Ok(()),
        )?,
        8
    );
    let direct_persisted = pending(dir_direct.path()).expect("direct journal must be pending");
    assert_eq!(
        direct_persisted.format.as_ref().map(|f| f.id.as_str()),
        Some("{vb-cable-b}")
    );
    assert_eq!(direct_persisted.retired_formats.len(), 1);
    assert_eq!(direct_persisted.retired_formats[0].id, "{steam}");
    assert!(direct_persisted.retired_formats[0].speaker_rollback_pending);

    let steam_backend = MultiEndpointRestoreBackend {
        playback: Mutex::new(std::array::from_fn(|_| Some("{vb-cable-b}".into()))),
        formats: Mutex::new(Map::from([
            ("{steam}".to_owned(), surround_51.clone()),
            ("{vb-cable-b}".to_owned(), surround_71.clone()),
        ])),
        layouts: Mutex::new(Map::from([
            (
                "{steam}".to_owned(),
                SpeakerLayout {
                    physical: Some(0x63f),
                    full_range: Some(0x637),
                },
            ),
            (
                "{vb-cable-b}".to_owned(),
                SpeakerLayout {
                    physical: Some(0x63f),
                    full_range: Some(0x637),
                },
            ),
        ])),
        fail_restore_layout_for: Mutex::new(Vec::new()),
        set_format_calls: Mutex::new(Vec::new()),
        restore_layout_calls: Mutex::new(Vec::new()),
    };
    restore_with(dir_direct.path(), &all, false, &steam_backend)?;
    assert_eq!(steam_backend.speaker_layout("{steam}")?, orig_steam);
    assert_eq!(steam_backend.format("{steam}")?, surround_51);
    assert_eq!(steam_backend.format("{vb-cable-b}")?, stereo);
    assert_eq!(steam_backend.speaker_layout("{vb-cable-b}")?, orig_b);
    assert!(
        !steam_backend
            .set_format_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(id, _)| id.eq_ignore_ascii_case("{steam}")),
        "host-owned virtual sink in retired_formats must restore speakers without calling set_format"
    );
    assert!(!has_pending_playback(dir_direct.path()));

    // 3. Round-trip reacquisition `A -> B -> A` promotes A back out of `retired_formats`
    // (preserving A's earliest `before` and `speakers_before`), retires B without duplicating A,
    // and non-virtual `seed_acquire_formats` preserves BOTH entries without probing `{speakers}`.
    let roundtrip_pending = Journal {
        before: std::array::from_fn(|_| Some("{speakers}".into())),
        applied: "{vb-cable-b}".into(),
        format: Some(FormatChange {
            id: "{vb-cable-b}".into(),
            before: stereo.clone(),
            applied: surround_71.clone(),
            speakers_before: Some(orig_b),
            speaker_rollback_pending: false,
        }),
        retired_formats: vec![FormatChange {
            id: "{vb-cable-a}".into(),
            before: stereo.clone(),
            applied: surround_51.clone(),
            speakers_before: Some(orig_a),
            speaker_rollback_pending: false,
        }],
        ..Journal::default()
    };
    let (promoted_a, retired_after_a) =
        preserve_pending_formats(Some(&roundtrip_pending), "{VB-CABLE-A}", Some(&surround_51));
    let promoted_a = promoted_a.expect("round-trip reacquisition must promote A from retired");
    assert_eq!(promoted_a.id, "{vb-cable-a}");
    assert_eq!(promoted_a.before, stereo);
    assert_eq!(promoted_a.speakers_before, Some(orig_a));
    assert_eq!(retired_after_a.len(), 1);
    assert_eq!(retired_after_a[0].id, "{vb-cable-b}");

    let mut probed_speakers = false;
    let (nv_fmt, nv_retired) = seed_acquire_formats(Some(&roundtrip_pending), "{speakers}", || {
        probed_speakers = true;
        Some(stereo.clone())
    });
    assert!(!probed_speakers);
    assert_eq!(nv_fmt.as_ref().map(|f| f.id.as_str()), Some("{vb-cable-b}"));
    assert_eq!(nv_retired.len(), 1);
    assert_eq!(nv_retired[0].id, "{vb-cable-a}");

    // 4. Failed speaker rollback on B while A is pending preserves BOTH B (with
    // `speaker_rollback_pending = true` in `journal.format`) and A (in `retired_formats`).
    let dir_fail_b = tempfile::tempdir()?;
    let policy_fail_b = FakeFormatPolicy::new(stereo.clone(), 2);
    policy_fail_b.speakers.replace(orig_b.physical);
    policy_fail_b.full_range_speakers.replace(orig_b.full_range);
    policy_fail_b.fail_restore_speaker_layout.set(true);
    let mut journal_fail_b = Journal {
        before: std::array::from_fn(|_| Some("{speakers}".into())),
        applied: "{vb-cable-b}".into(),
        format: Some(FormatChange {
            id: "{vb-cable-a}".into(),
            before: stereo.clone(),
            applied: surround_51,
            speakers_before: Some(orig_a),
            speaker_rollback_pending: false,
        }),
        ..Journal::default()
    };
    assert!(
        apply_virtual_format_with(
            &policy_fail_b,
            "{vb-cable-b}",
            8,
            32,
            dir_fail_b.path(),
            &mut journal_fail_b,
            |_| Ok(()),
        )
        .is_err()
    );
    let fail_b_persisted = pending(dir_fail_b.path()).expect("both A and B must stay pending");
    let fail_b_fmt = fail_b_persisted.format.as_ref().unwrap();
    assert_eq!(fail_b_fmt.id, "{vb-cable-b}");
    assert!(fail_b_fmt.speaker_rollback_pending);
    assert_eq!(fail_b_fmt.speakers_before, Some(orig_b));
    assert_eq!(fail_b_persisted.retired_formats.len(), 1);
    assert_eq!(fail_b_persisted.retired_formats[0].id, "{vb-cable-a}");

    // 5. Backward compatibility: legacy JSON without `retired_formats` deserializes cleanly,
    // empty `retired_formats` is omitted from serialized JSON, and a journal with ONLY
    // `retired_formats` still reports `pending() == true`.
    let legacy_json = r#"{"before":[null,null,null],"applied":"{steam}","format":null}"#;
    let decoded: Journal = serde_json::from_str(legacy_json)?;
    assert!(decoded.retired_formats.is_empty());
    let serialized = serde_json::to_string(&decoded)?;
    assert!(
        !serialized.contains("retired_formats"),
        "empty retired_formats must be omitted from JSON: {serialized}"
    );
    let retired_only = Journal {
        retired_formats: vec![FormatChange {
            id: "{vb-cable-a}".into(),
            before: stereo.clone(),
            applied: stereo,
            speakers_before: Some(orig_a),
            speaker_rollback_pending: false,
        }],
        ..Journal::default()
    };
    assert!(retired_only.pending());
    Ok(())
}
