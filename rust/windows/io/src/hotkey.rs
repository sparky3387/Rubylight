//! The display restore hotkey: a thread that owns the registration and
//! reports each press.

use anyhow::{Context, Result};
use std::sync::mpsc;
use windows::Win32::{
    Foundation::{LPARAM, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::KeyboardAndMouse::{
            HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
        },
        WindowsAndMessaging::{
            GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_HOTKEY, WM_QUIT,
        },
    },
};

const ID: i32 = 1;

pub struct Hotkey {
    thread: u32,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Hotkey {
    /// Register `key` (a virtual-key code) with `modifiers` (MOD_* bits) and
    /// call `pressed` on each press until the hotkey is dropped.
    pub fn register(key: u32, modifiers: u32, pressed: impl Fn() + Send + 'static) -> Result<Self> {
        let (ready, registered) = mpsc::channel();
        // SAFETY: `message` is a live local for every call, and the hotkey is registered and
        // unregistered on this one thread with no window.
        let worker = std::thread::Builder::new()
            .name("restore-hotkey".into())
            .spawn(move || unsafe {
                let mut message = MSG::default();
                // The thread needs a message queue before it registers.
                let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
                run_worker(
                    ready,
                    || {
                        RegisterHotKey(None, ID, HOT_KEY_MODIFIERS(modifiers) | MOD_NOREPEAT, key)
                            .map(|()| GetCurrentThreadId())
                    },
                    || {
                        let _ = UnregisterHotKey(None, ID);
                    },
                    || {
                        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                            if message.message == WM_HOTKEY && message.wParam.0 == ID as usize {
                                pressed();
                            }
                        }
                    },
                );
            })?;
        match registered.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(Ok(thread)) => Ok(Self {
                thread,
                worker: Some(worker),
            }),
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(error).context("another program may already use this key combination")
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // The worker never reached its registration report: waiting
                // longer would hang the caller, and joining could hang too.
                // The detached thread's send fails once it does register.
                anyhow::bail!("the restore-hotkey worker did not start within 10 s")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = worker.join();
                anyhow::bail!("the hotkey thread stopped")
            }
        }
    }
}
impl Drop for Hotkey {
    fn drop(&mut self) {
        // SAFETY: PostThreadMessageW only takes the worker's thread id and plain values; a stale id
        // fails.
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run_worker(
    ready: mpsc::Sender<windows::core::Result<u32>>,
    register_hotkey: impl FnOnce() -> windows::core::Result<u32>,
    unregister_hotkey: impl FnOnce(),
    pump: impl FnOnce(),
) {
    let result = register_hotkey();
    if result.is_err() {
        let _ = ready.send(result);
        return;
    }
    // If the caller timed out and dropped the receiver, unregister immediately
    // instead of leaking the global hotkey and message-loop thread.
    if ready.send(result).is_err() {
        unregister_hotkey();
        return;
    }
    pump();
    unregister_hotkey();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use windows::Win32::Foundation::ERROR_HOTKEY_ALREADY_REGISTERED;

    #[test]
    fn worker_unregisters_and_exits_when_caller_timed_out_before_ready_send() {
        let (tx, rx) = mpsc::channel();
        drop(rx);
        let unregistered = Arc::new(AtomicBool::new(false));
        let pumped = Arc::new(AtomicBool::new(false));
        run_worker(
            tx,
            || Ok(42),
            || unregistered.store(true, Ordering::SeqCst),
            || pumped.store(true, Ordering::SeqCst),
        );
        assert!(unregistered.load(Ordering::SeqCst));
        assert!(!pumped.load(Ordering::SeqCst));
    }

    #[test]
    fn worker_does_not_unregister_when_registration_fails() {
        let (tx, rx) = mpsc::channel();
        drop(rx);
        let unregistered = Arc::new(AtomicBool::new(false));
        run_worker(
            tx,
            || Err(ERROR_HOTKEY_ALREADY_REGISTERED.into()),
            || unregistered.store(true, Ordering::SeqCst),
            || panic!("pump must not run on failed registration"),
        );
        assert!(!unregistered.load(Ordering::SeqCst));
    }
}
