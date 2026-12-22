use super::*;
#[test]
fn paced_lead_follows_lateness_and_stays_bounded() {
    assert_eq!(paced_lead(300, 300), 300);
    assert_eq!(paced_lead(0, 800), 100);
    assert_eq!(paced_lead(800, 0), 700);
    // One long stall moves the lead by at most an eighth of the cap.
    assert_eq!(paced_lead(0, u32::MAX), PACED_LEAD_MAX_US / 8);
    let mut lead = 0;
    for _ in 0..200 {
        lead = paced_lead(lead, u32::MAX);
    }
    assert!(lead <= PACED_LEAD_MAX_US);
}
#[test]
fn paced_waits_return_no_earlier_than_their_lead() -> Result<()> {
    let timer = Timer::new()?;
    for _ in 0..20 {
        let deadline = Instant::now() + Duration::from_millis(2);
        timer.until_paced(deadline);
        let lead = Duration::from_micros(u64::from(PACED_LEAD_MAX_US));
        assert!(Instant::now() + lead >= deadline);
    }
    // An expired deadline returns at once.
    let start = Instant::now();
    timer.until_paced(start);
    assert!(start.elapsed() < Duration::from_millis(1));
    Ok(())
}
#[test]
fn interrupted_paced_waits_preserve_the_adaptive_lead() -> Result<()> {
    let timer = Timer::new()?;
    let signal = Signal::new()?;
    for _ in 0..20 {
        let deadline = Instant::now() + Duration::from_millis(2);
        assert!(!timer.until_paced_or_signal(deadline, &signal)?);
        let lead = Duration::from_micros(u64::from(PACED_LEAD_MAX_US));
        assert!(Instant::now() + lead >= deadline);
    }
    let lead = timer.1.load(Ordering::Relaxed);
    signal.set()?;
    let start = Instant::now();
    assert!(timer.until_paced_or_signal(start + Duration::from_secs(2), &signal)?);
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(timer.1.load(Ordering::Relaxed), lead);
    Ok(())
}
#[test]
fn precise_waits_end_on_the_signal_or_at_the_deadline() -> Result<()> {
    let timer = Timer::new()?;
    let signal = Signal::new()?;
    let deadline = Instant::now() + Duration::from_millis(2);
    assert!(!timer.until_or_signal_precise(deadline, &signal)?);
    assert!(Instant::now() >= deadline);
    signal.set()?;
    let start = Instant::now();
    assert!(timer.until_or_signal_precise(start + Duration::from_secs(2), &signal)?);
    assert!(start.elapsed() < Duration::from_secs(1));
    // An already-expired precise wait returns at once, reporting a signal
    // that was already published.
    signal.reset()?;
    let expired = Instant::now() - Duration::from_millis(1);
    assert!(!timer.until_or_signal_precise(expired, &signal)?);
    signal.set()?;
    assert!(timer.until_or_signal_precise(expired, &signal)?);
    // A signal published before the tail is seen inside the spin (the timer
    // is not armed this close to the deadline), which reports it at once.
    let start = Instant::now();
    assert!(timer.until_or_signal_precise(start + Duration::from_micros(200), &signal)?);
    // The no-signal tail ends at the deadline, never before, and within the
    // timer's coarse overshoot.
    signal.reset()?;
    let start = Instant::now();
    let deadline = start + Duration::from_micros(900);
    assert!(!timer.until_or_signal_precise(deadline, &signal)?);
    assert!(Instant::now() >= deadline);
    assert!(start.elapsed() < Duration::from_millis(5));
    Ok(())
}
#[test]
fn short_and_expired_deadlines_do_not_return_early() -> Result<()> {
    let timer = Timer::new()?;
    for wait in [
        Duration::ZERO,
        Duration::from_micros(25),
        Duration::from_millis(2),
    ] {
        let deadline = Instant::now() + wait;
        timer.until_precise(deadline);
        assert!(Instant::now() >= deadline);
    }
    Ok(())
}
#[test]
fn unavailable_timer_falls_back_to_a_deadline_wait() -> Result<()> {
    let timer = Timer::new()?;
    let deadline = Instant::now() + Duration::from_millis(2);
    assert!(!timer.wait_until(deadline, &[], |_, _| {
        Err(windows::core::Error::from_hresult(E_FAIL))
    })?);
    assert!(Instant::now() >= deadline);
    Ok(())
}
#[test]
fn unavailable_timer_still_allows_recovery_to_interrupt() -> Result<()> {
    let timer = Timer::new()?;
    let signal = std::sync::Arc::new(Signal::new()?);
    let publisher = signal.clone();
    let worker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(2));
        publisher.set().unwrap();
    });
    let notified = timer.wait_until(
        Instant::now() + Duration::from_secs(2),
        &[&*signal],
        |_, _| Err(windows::core::Error::from_hresult(E_FAIL)),
    )?;
    worker.join().unwrap();
    assert!(notified);
    signal.reset()?;
    let deadline = Instant::now() + Duration::from_micros(250);
    assert!(!timer.wait_until(deadline, &[&*signal], |_, _| {
        Err(windows::core::Error::from_hresult(E_FAIL))
    })?);
    assert!(Instant::now() >= deadline);
    Ok(())
}
#[test]
fn an_extra_event_ends_a_wait_as_the_capture_signal_does() -> Result<()> {
    let timer = Timer::new()?;
    let capture = Signal::new()?;
    let output = Signal::new()?;
    output.set()?;
    let started = Instant::now();
    assert!(timer.until_or_signals(started + Duration::from_secs(2), &capture, Some(&output))?);
    assert!(timer.until_or_event(started + Duration::from_secs(2), Some(&output))?);
    assert!(started.elapsed() < Duration::from_secs(1));
    capture.set()?;
    assert!(timer.until_or_signals(started + Duration::from_secs(2), &capture, Some(&output))?);
    output.reset()?;
    capture.reset()?;
    let deadline = Instant::now() + Duration::from_micros(500);
    assert!(!timer.until_or_signals(deadline, &capture, Some(&output))?);
    assert!(Instant::now() >= deadline);
    let deadline = Instant::now() + Duration::from_micros(500);
    assert!(!timer.until_or_event(deadline, None)?);
    assert!(Instant::now() >= deadline);
    Ok(())
}
#[test]
fn console_session_decision_requires_a_real_console_match() {
    // No console session (MAX) never counts as the console session, not
    // even for a process reporting MAX itself.
    assert!(!is_console_session(0, u32::MAX));
    assert!(!is_console_session(1, u32::MAX));
    assert!(!is_console_session(u32::MAX, u32::MAX));
    // A different (e.g. Remote Desktop) session is not the console session.
    assert!(!is_console_session(1, 0));
    assert!(!is_console_session(0, 1));
    // Matching real session ids are the console session.
    assert!(is_console_session(0, 0));
    assert!(is_console_session(7, 7));
}
#[test]
#[ignore = "temporarily keeps the interactive display awake"]
fn display_awake_preserves_and_restores_thread_power_requirements() -> Result<()> {
    // SAFETY: SetThreadExecutionState takes only flags and affects only this test's thread.
    let previous = unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
    anyhow::ensure!(previous.0 != 0, "cannot set test execution state");
    let restore = DisplayAwake {
        previous,
        _thread: std::marker::PhantomData,
    };
    let before = ES_CONTINUOUS | ES_SYSTEM_REQUIRED;
    let required = before | ES_DISPLAY_REQUIRED;
    let first = DisplayAwake::enter()?;
    // SAFETY: SetThreadExecutionState takes only flags and affects only this test's thread.
    assert_eq!(unsafe { SetThreadExecutionState(required) }, required);
    let second = DisplayAwake::enter()?;
    drop(second);
    // SAFETY: SetThreadExecutionState takes only flags and affects only this test's thread.
    assert_eq!(unsafe { SetThreadExecutionState(required) }, required);
    drop(first);
    // SAFETY: SetThreadExecutionState takes only flags and affects only this test's thread.
    assert_eq!(unsafe { SetThreadExecutionState(before) }, before);
    drop(restore);
    Ok(())
}
#[test]
#[ignore = "requires a GPU and briefly changes process scheduling and Wi-Fi streaming mode"]
fn native_streaming_scope_is_restored_after_the_last_stream() -> Result<()> {
    let power = || -> Result<(u32, u32)> {
        let mut state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ..Default::default()
        };
        // SAFETY: The process pseudo handle and initialized output with its exact size are valid.
        unsafe {
            GetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                (&mut state as *mut PROCESS_POWER_THROTTLING_STATE).cast(),
                size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )?;
        }
        Ok((state.ControlMask, state.StateMask))
    };
    let directory = std::env::var_os("SystemRoot").unwrap();
    // SAFETY: The absolute system library and the documented export signature are used;
    // the library outlives the symbol and every call.
    let library = unsafe {
        libloading::Library::new(std::path::PathBuf::from(directory).join("System32/gdi32.dll"))?
    };
    // SAFETY: The optional export has the documented D3DKMT query signature.
    let get = unsafe {
        library
            .get::<unsafe extern "system" fn(*mut core::ffi::c_void, *mut i32) -> i32>(
                b"D3DKMTGetProcessSchedulingPriorityClass\0",
            )
            .ok()
    };
    let gpu_priority = || {
        let get = get.as_ref()?;
        let mut priority = 0;
        // SAFETY: The symbol has the documented signature; priority remains live for the call.
        (unsafe { get(GetCurrentProcess().0, &mut priority) } >= 0).then_some(priority)
    };
    let original_power = power()?;
    let original_gpu = gpu_priority();
    // SAFETY: The pseudo handle is always valid for this process.
    let original_priority = unsafe { GetPriorityClass(GetCurrentProcess()) };
    let first = StreamingScope::enter();
    // SAFETY: The pseudo handle is always valid for this process.
    let active_priority = unsafe { GetPriorityClass(GetCurrentProcess()) };
    assert_eq!(active_priority, HIGH_PRIORITY_CLASS.0);
    let gpu = crate::capture::Device::new("")?;
    crate::gpu_priority::configure(&gpu, &Default::default())?;
    let active_power = power()?;
    let active_gpu = gpu_priority();
    let second = StreamingScope::enter();
    assert_eq!(STREAMS.lock().unwrap().count, 2);
    drop(second);
    assert_eq!(power()?, active_power);
    assert_eq!(gpu_priority(), active_gpu);
    drop(first);
    assert_eq!(power()?, original_power);
    // SAFETY: The pseudo handle is always valid; the last stream restores the original class.
    let restored_priority = unsafe { GetPriorityClass(GetCurrentProcess()) };
    assert_eq!(restored_priority, original_priority);
    if original_gpu.is_some() {
        assert_eq!(gpu_priority(), original_gpu);
    }
    // Capture is still alive, so reconnect must restore its configured GPU priority itself.
    let reconnect = StreamingScope::enter();
    assert_eq!(gpu_priority(), active_gpu);
    drop(reconnect);
    if original_gpu.is_some() {
        assert_eq!(gpu_priority(), original_gpu);
    }
    let streams = STREAMS.lock().unwrap();
    assert_eq!(streams.count, 0);
    assert!(streams.wlan.is_none());
    assert!(streams.mouse_keys.is_none());
    drop(streams);

    // A standalone ProcessPriorityScope (controller-only / mic-only sessions) must
    // raise priority on its own and overlap cleanly with StreamingScope without early reset.
    let control = ProcessPriorityScope::enter();
    // SAFETY: The pseudo handle is always valid for this process.
    let control_priority = unsafe { GetPriorityClass(GetCurrentProcess()) };
    assert_eq!(control_priority, HIGH_PRIORITY_CLASS.0);
    assert_eq!(ProcessPriorityScope::active(), 1);
    let media = StreamingScope::enter();
    assert_eq!(ProcessPriorityScope::active(), 2);
    drop(media);
    // SAFETY: The pseudo handle is always valid; control scope still holds elevated priority.
    let overlap_priority = unsafe { GetPriorityClass(GetCurrentProcess()) };
    assert_eq!(overlap_priority, HIGH_PRIORITY_CLASS.0);
    assert_eq!(ProcessPriorityScope::active(), 1);
    drop(control);
    // SAFETY: The pseudo handle is always valid; all scopes dropped so original priority returns.
    let final_priority = unsafe { GetPriorityClass(GetCurrentProcess()) };
    assert_eq!(final_priority, original_priority);
    assert_eq!(ProcessPriorityScope::active(), 0);
    Ok(())
}
#[test]
fn capture_before_wait_is_retained_and_each_consumer_has_its_own_wake() -> Result<()> {
    let timer = Timer::new()?;
    let first = Signal::new()?;
    let second = Signal::new()?;
    first.set()?;
    second.set()?;
    first.reset()?;
    // One consumer resetting its event must leave the other ready.
    assert!(timer.until_or_signal(Instant::now() + Duration::from_secs(1), &second)?);
    let due = Instant::now() + Duration::from_millis(2);
    assert!(!timer.until_or_signal(due, &first)?);
    assert!(Instant::now() >= due);
    // Reusing the same timer must not retain its previous expiration.
    second.reset()?;
    let due = Instant::now() + Duration::from_millis(2);
    assert!(!timer.until_or_signal(due, &second)?);
    assert!(Instant::now() >= due);
    Ok(())
}
#[test]
fn capture_can_interrupt_a_later_static_repeat_deadline() -> Result<()> {
    let timer = Timer::new()?;
    let signal = std::sync::Arc::new(Signal::new()?);
    let publisher = signal.clone();
    let worker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(2));
        publisher.set().unwrap();
    });
    assert!(timer.until_or_signal(Instant::now() + Duration::from_secs(1), &signal)?);
    worker.join().unwrap();
    Ok(())
}
#[test]
fn disable_power_throttling_falls_back_to_execution_speed_on_win10() {
    // Win11+: combined flag call succeeds in one shot.
    let mut masks = Vec::new();
    let applied = disable_power_throttling_with(|state| {
        assert_eq!(state.Version, PROCESS_POWER_THROTTLING_CURRENT_VERSION);
        assert_eq!(state.StateMask, 0);
        masks.push(state.ControlMask);
        Ok::<(), &'static str>(())
    })
    .unwrap();
    let combined =
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
    assert_eq!(applied, combined);
    assert_eq!(masks, [combined]);

    // Windows 10: rejects IGNORE_TIMER_RESOLUTION (0x4); retries EXECUTION_SPEED (0x1) alone.
    let mut masks = Vec::new();
    let applied = disable_power_throttling_with(|state| {
        assert_eq!(state.Version, PROCESS_POWER_THROTTLING_CURRENT_VERSION);
        assert_eq!(state.StateMask, 0);
        masks.push(state.ControlMask);
        if state.ControlMask & PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION != 0 {
            Err("ERROR_INVALID_PARAMETER")
        } else {
            Ok(())
        }
    })
    .unwrap();
    assert_eq!(applied, PROCESS_POWER_THROTTLING_EXECUTION_SPEED);
    assert_eq!(masks, [combined, PROCESS_POWER_THROTTLING_EXECUTION_SPEED]);

    // Both rejected: surfaces the error after both attempts.
    let mut attempts = 0;
    let err = disable_power_throttling_with(|_| {
        attempts += 1;
        Err("unsupported")
    })
    .unwrap_err();
    assert_eq!(err, "unsupported");
    assert_eq!(attempts, 2);
}

#[test]
fn wait_paced_skips_sub_lead_waits_and_decays_latched_lead_over_accumulated_deadlines() -> Result<()>
{
    // Regression test for Rubylight #211: sub-lead deadlines (~194 µs batches at 2.375 Gbps)
    // must return immediately without arming Windows' ~500 µs waitable timer on every batch;
    // once accumulated deadlines exceed the lead, the timer sleeps and decays a spiked lead.
    let timer = Timer::new()?;
    timer.1.store(PACED_LEAD_MAX_US, Ordering::Relaxed);

    // Sub-lead waits return immediately without sleeping or mutating the latched lead.
    let skip_start = Instant::now();
    for _ in 0..24 {
        timer.until_paced(Instant::now() + Duration::from_micros(194));
    }
    assert!(
        skip_start.elapsed() < Duration::from_millis(5),
        "24 sub-lead waits slept unexpectedly: {:?}",
        skip_start.elapsed()
    );
    assert_eq!(timer.1.load(Ordering::Relaxed), PACED_LEAD_MAX_US);

    // Deterministic decay check: any wake with overshoot below PACED_LEAD_MAX_US decays the lead.
    assert!(
        paced_lead(PACED_LEAD_MAX_US, PACED_LEAD_MAX_US - 100) < PACED_LEAD_MAX_US,
        "paced_lead must decay below PACED_LEAD_MAX_US once wake overshoot drops"
    );

    // Accumulated deadlines: even if a shared CI VM preempts a single kernel wait past 1 ms,
    // sub-lead batches must not multiply into 24 separate ~500 µs kernel waits.
    let start = Instant::now();
    let interval = Duration::from_micros(194);
    let mut due = start;
    let mut saw_timely_wake = false;
    for _ in 0..24 {
        due += interval;
        let now = Instant::now();
        if due > now {
            let lead = Duration::from_micros(u64::from(timer.1.load(Ordering::Relaxed)));
            let target = due.checked_sub(lead);
            timer.until_paced(due);
            if let Some(target) = target
                && target > now
                && Instant::now().saturating_duration_since(target)
                    < Duration::from_micros(u64::from(PACED_LEAD_MAX_US))
            {
                saw_timely_wake = true;
            }
        }
    }
    let elapsed = start.elapsed();
    // 24 * 194 µs = 4.656 ms target; forcing a 500 µs kernel wait per batch took ~12 ms.
    assert!(
        elapsed < Duration::from_millis(10) || saw_timely_wake,
        "24x194 µs paced waits took {elapsed:?}; sub-lead waits should not sleep on every batch"
    );
    if saw_timely_wake {
        assert!(
            timer.1.load(Ordering::Relaxed) < PACED_LEAD_MAX_US,
            "latched lead did not decay once accumulated deadlines exceeded it: {}",
            timer.1.load(Ordering::Relaxed)
        );
    }
    Ok(())
}

#[test]
fn mouse_keys_spi_calls_pass_struct_size_instead_of_zero() {
    use windows::Win32::UI::Accessibility::MOUSEKEYS;
    assert_eq!(mouse_keys_spi_size(), size_of::<MOUSEKEYS>() as u32);
    assert!(mouse_keys_spi_size() > 0);
    // Guard against regressions back to `uiParam = 0` on SPI_GETMOUSEKEYS / SPI_SETMOUSEKEYS.
    let src = include_str!("../timing.rs");
    assert!(
        !src.contains("SPI_GETMOUSEKEYS,\n            0,"),
        "SPI_GETMOUSEKEYS must pass size_of::<MOUSEKEYS>()"
    );
    assert!(
        !src.contains("SPI_SETMOUSEKEYS,\n                0,")
            && !src.contains("SPI_SETMOUSEKEYS,\n                    0,"),
        "SPI_SETMOUSEKEYS must pass size_of::<MOUSEKEYS>()"
    );
}
