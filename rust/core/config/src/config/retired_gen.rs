//! Generated tables of retired, renamed, removed, and folded host settings.
//! Generated from `rust/core/config/settings.toml` by `tools/generated_docs.py`; do not edit by hand.

/// Setting values Rubylight no longer offers, and what replaces each.
pub const RETIRED_VALUES: &[(&str, &str, &str)] = &[
    ("gamepad", "x360", "vhf_xbox_one"),
    ("gamepad", "ds4", "vhf_ds4"),
    ("capture", "wgcc", "wgc"),
];

/// Settings saved under an earlier name and the name the host reads now.
pub const RENAMED_KEYS: &[(&str, &str)] = &[
    ("rtss_path", "rtss_install_path"),
    ("nvenc_force_split_encode", "nvenc_split_encode"),
    ("rtx_hdr_peak_brightness", "hdr_peak_brightness"),
    (
        "frame_limiter_auto_virtual_framegen",
        "virtual_display_refresh",
    ),
];

/// Launchers whose sync options earlier releases kept under per-launcher keys.
pub const LIBRARY_PREFIXES: &[&str] = &[
    "steam",
    "epic",
    "battlenet",
    "microsoft",
    "ea",
    "ubisoft",
    "gog",
    "library_local",
    "playnite",
];

/// Launchers that record when a game was played.
pub const LIBRARY_HISTORY_PREFIXES: &[&str] = &["steam", "battlenet", "playnite"];

/// Shared Library sync options: `(name, default, prefixes)`.
pub const LIBRARY_SYNC_OPTIONS: &[(&str, &str, &[&str])] = &[
    ("auto_sync", "true", LIBRARY_PREFIXES),
    ("autosync_remove_uninstalled", "true", LIBRARY_PREFIXES),
    ("sync_all_installed", "true", LIBRARY_HISTORY_PREFIXES),
    ("recent_games", "10", LIBRARY_HISTORY_PREFIXES),
    ("recent_max_age_days", "30", LIBRARY_HISTORY_PREFIXES),
];

/// Settings of features Rubylight removed, dropped silently on load.
pub const REMOVED_KEYS: &[&str] = &[
    "adaptive_fec",
    "fec_max_percentage",
    "frame_limiter_disable_vsync",
    "rtss_disable_vsync_ullm",
    "dd_wa_dummy_plug_hdr10",
    "min_threads",
    "crf",
    "qp",
    "child_session_resolution",
    "child_session_scale",
    "child_session_port",
    "child_session_host",
    "dd_vdd_static_monitor_count",
    "dd_virtual_display_permanent_count",
    "touch_keyboard_digitizer",
    "host_adaptive_bitrate",
    "phase_lock_hold_at_stream_rate",
    "compute_queue_realtime",
    "amd_input_queue_size",
    "amd_lowlatency_mode",
    "amd_av1_cdf_update",
    "amd_av1_cdf_frame_end",
    "pyrowave_encode_overlap",
    "vdd_in_driver_encode",
    "amd_vpe",
    "amd_output_prediction",
    "amd_output_thread",
    "nvenc_output_event",
    "gamepad_feedback_fast_poll",
    "gamepad_driver_host_priority",
    "idd_push_fence_ring",
    "experimental_packed_444",
    "wgc_direct_encoder_input",
    "gpu_compute_conversion",
    "wgc_pacing_smoothing",
    "stream_reconfigure",
    "keyframe_loss_pacing",
    "nvenc_frame_budget_guard",
    "packed_444",
    "hdr_dolby_vision",
    "hdr_hlg",
    "client_roaming",
    "bandwidth_probe",
    "audio_passthrough",
    "audio_surround_714",
    "qr_pairing",
    "pyrowave",
    "frame_warp",
    "capture_predictive_poll",
    "wgc_slot_aligned_publish",
    "capture_poll_interval_us",
    "video_max_batch_size_kb",
    "video_slice_delivery",
    "webrtc_pacing",
    "webrtc_rtx",
    "webrtc_loss_permille",
    "vibeshine_file_state",
    "legacy_ordering",
    "envvar_compatibility_mode",
    "lossless_scaling_legacy_auto_detect",
    "playnite_focus_exit_on_first",
    "frame_limiter_provider",
    "rtss_allow_virtual_display_override",
    "absolute_left_release_delay",
    "dualsense_haptics_gain",
    "audio_haptics_curve",
    "audio_haptics_gate",
    "playnite_exit_wait_secs",
    "playnite_focus_attempts",
    "playnite_focus_timeout_secs",
    "dd_always_restore_from_golden",
    "dd_mode_remapping",
];

/// Prefixes of retired FFmpeg-only Quick Sync and software encoder knobs.
pub const REMOVED_PREFIXES: &[&str] = &["qsv_", "sw_"];

/// Settings folded into another setting.
pub const FOLDED_KEYS: &[&str] = &[
    "dd_hdr_request_override",
    "link_rate_adaptation",
    "congestion_control",
    "pacing_max_bitrate_kbps",
    "host_adaptive_pacing",
    "wireless_adaptive_pacing",
    "remote_monitor_disconnect_on_stream_end",
    "remote_monitor_disconnect_on_client_disconnect",
    "dd_config_revert_on_disconnect",
    "nvenc_enable_min_qp",
    "auto_update",
];

/// Minimum QP keys and their old defaults when the retired switch was on.
pub const MIN_QP: &[(&str, i64)] = &[
    ("nvenc_min_qp_h264", 19),
    ("nvenc_min_qp_hevc", 23),
    ("nvenc_min_qp_av1", 23),
];

/// App record keys Rubylight no longer reads.
pub const REMOVED_APP_KEYS: &[&str] = &["frame-gen-limiter-fix", "neural-anr", "neural-rendering"];

/// App switches saved under an earlier name.
pub const RENAMED_APP_SWITCHES: &[(&str, &str)] = &[("virtual-screen", "virtual-display")];
