use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
    ISimpleAudioVolume, MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows_core::Interface;

const CHECK_EVERY: Duration = Duration::from_millis(5);

pub(crate) struct Silence {
    is_done: Arc<AtomicBool>,
    watcher: Option<JoinHandle<()>>,
}

impl Silence {
    pub(crate) fn keep() -> Result<Self, String> {
        mute_own_sessions()
            .map_err(|error| format!("muting this process in Windows failed: {error}"))?;
        let is_done = Arc::new(AtomicBool::new(false));
        let watcher = thread::spawn({
            let is_done = Arc::clone(&is_done);
            move || watch(&is_done)
        });
        Ok(Self {
            is_done,
            watcher: Some(watcher),
        })
    }
}

impl Drop for Silence {
    fn drop(&mut self) {
        self.is_done.store(true, Ordering::Release);
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
    }
}

fn watch(is_done: &AtomicBool) {
    // SAFETY: This thread owns its COM setup and undoes it below.
    let setup = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    while !is_done.load(Ordering::Acquire) {
        if let Err(error) = mute_own_sessions() {
            let _ = writeln!(
                std::io::stderr(),
                "stopping, because muting this process failed: {error}"
            );
            std::process::abort();
        }
        thread::sleep(CHECK_EVERY);
    }
    if setup.is_ok() {
        // SAFETY: Balances the successful CoInitializeEx call on this thread.
        unsafe { CoUninitialize() };
    }
}

fn mute_own_sessions() -> windows_core::Result<()> {
    // SAFETY: MMDeviceEnumerator is an in-process COM class and COM is set up on this thread.
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }?;
    // SAFETY: The enumerator is a live COM object and both arguments are plain values.
    let outputs = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }?;
    // SAFETY: The collection is a live COM object.
    for output_index in 0..unsafe { outputs.GetCount() }? {
        // SAFETY: The index stays below the collection's own count.
        let output = unsafe { outputs.Item(output_index) }?;
        // SAFETY: The device is live and Activate checks the requested interface.
        let manager: IAudioSessionManager2 = unsafe { output.Activate(CLSCTX_ALL, None) }?;
        // SAFETY: The session manager is a live COM object.
        let sessions = unsafe { manager.GetSessionEnumerator() }?;
        // SAFETY: The session list is a live COM object.
        for session_index in 0..unsafe { sessions.GetCount() }? {
            // SAFETY: The index stays below the list's own count.
            let session = unsafe { sessions.GetSession(session_index) }?;
            let control: IAudioSessionControl2 = session.cast()?;
            // SAFETY: The session control is a live COM object.
            if unsafe { control.GetProcessId() }.is_ok_and(|owner| owner == std::process::id()) {
                let volume: ISimpleAudioVolume = session.cast()?;
                // SAFETY: The volume control is live and a null event context is allowed.
                unsafe { volume.SetMute(true, std::ptr::null()) }?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_the_guard_stops_its_watcher() {
        // SAFETY: The test thread owns its COM setup for the whole test.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .expect("COM starts on the test thread");
        let silence = Silence::keep().expect("Windows lets this process mute itself");
        let is_done = Arc::clone(&silence.is_done);
        thread::sleep(CHECK_EVERY * 4);
        assert_eq!(Arc::strong_count(&is_done), 3, "the watcher is running");
        drop(silence);
        assert_eq!(Arc::strong_count(&is_done), 1, "the watcher has stopped");
    }
}
