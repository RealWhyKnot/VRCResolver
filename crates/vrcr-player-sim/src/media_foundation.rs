use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use num_traits::ToPrimitive;
use windows::Win32::Foundation::{HMODULE, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    D3D11CreateDevice, ID3D11Device, ID3D11Multithread,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFAttributes, IMFDXGIDeviceManager, IMFMediaEngine,
    IMFMediaEngineClassFactory, IMFMediaEngineNotify, IMFMediaEngineNotify_Impl,
    MF_MEDIA_ENGINE_CALLBACK, MF_MEDIA_ENGINE_DXGI_MANAGER, MF_MEDIA_ENGINE_FORCEMUTE,
    MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MF_VERSION, MFCreateAttributes, MFCreateDXGIDeviceManager,
    MFSTARTUP_FULL, MFStartup,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows_core::{Interface, implement};

use crate::silence::Silence;

const TICKS_PER_SECOND: u64 = 10_000_000;
const CALLBACK_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

type MediaJob = Box<dyn FnOnce() + Send + 'static>;

struct MediaFoundationWorker {
    sender: Mutex<Sender<MediaJob>>,
}

impl MediaFoundationWorker {
    fn start() -> Result<Self, String> {
        let (startup_sender, startup_receiver) = mpsc::sync_channel::<Result<(), String>>(1);
        let (job_sender, job_receiver) = mpsc::channel::<MediaJob>();

        thread::Builder::new()
            .name("vrcr-mf-mta".to_owned())
            .spawn(move || {
                // SAFETY: Initializing COM on this dedicated OS thread with multithreaded apartment flags is valid with a null reserved pointer.
                let com_status = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                let owns_com = if com_status == RPC_E_CHANGED_MODE {
                    false
                } else if com_status.is_ok() {
                    true
                } else {
                    let _ = startup_sender
                        .send(Err(format!("initializing COM failed: {com_status:?}")));
                    return;
                };

                // SAFETY: MF_VERSION and MFSTARTUP_FULL are valid Media Foundation startup constants after COM initialization.
                if let Err(error) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) } {
                    if owns_com {
                        // SAFETY: CoInitializeEx succeeded on this thread and must be balanced before exiting on startup error.
                        unsafe { CoUninitialize() };
                    }
                    let _ = startup_sender
                        .send(Err(format!("starting Media Foundation failed: {error}")));
                    return;
                }

                let _ = startup_sender.send(Ok(()));

                while let Ok(job) = job_receiver.recv() {
                    job();
                }
            })
            .map_err(|error| format!("spawning Media Foundation worker thread failed: {error}"))?;

        startup_receiver.recv().map_err(|error| {
            format!("Media Foundation worker startup channel failed: {error}")
        })??;

        Ok(Self {
            sender: Mutex::new(job_sender),
        })
    }
}

static MEDIA_FOUNDATION_WORKER: OnceLock<Result<MediaFoundationWorker, String>> = OnceLock::new();

pub(crate) fn run_on_worker<Output, Work>(work: Work) -> Result<Output, String>
where
    Output: Send + 'static,
    Work: FnOnce() -> Output + Send + 'static,
{
    let worker = MEDIA_FOUNDATION_WORKER
        .get_or_init(MediaFoundationWorker::start)
        .as_ref()
        .map_err(Clone::clone)?;

    let (result_sender, result_receiver) = mpsc::sync_channel(1);
    let job: MediaJob = Box::new(move || {
        let output = work();
        let _ = result_sender.send(output);
    });

    let send_result = {
        let sender_guard = worker
            .sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sender_guard.send(job)
    };
    send_result.map_err(|error| format!("dispatching Media Foundation job failed: {error}"))?;

    result_receiver
        .recv()
        .map_err(|error| format!("receiving Media Foundation job result failed: {error}"))
}

pub(crate) fn unsigned_ticks_to_seconds(ticks: u64) -> f64 {
    let whole_seconds = ticks / TICKS_PER_SECOND;
    let fractional_ticks = ticks % TICKS_PER_SECOND;
    let whole = f64::from(u32::try_from(whole_seconds).unwrap_or(u32::MAX));
    let fraction = f64::from(u32::try_from(fractional_ticks).unwrap_or(0)) / 10_000_000.0;
    whole + fraction
}

pub(crate) fn signed_ticks_to_seconds(ticks: i64) -> f64 {
    let magnitude = unsigned_ticks_to_seconds(ticks.unsigned_abs());
    if ticks.is_negative() {
        -magnitude
    } else {
        magnitude
    }
}

pub(crate) fn seconds_to_ticks(seconds: f64) -> i64 {
    let clamped = if seconds.is_finite() && seconds > 0.0 {
        seconds
    } else {
        0.0
    };
    (clamped * 10_000_000.0).round().to_i64().unwrap_or(0)
}

pub(crate) fn elapsed_milliseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct EngineEvent {
    pub(crate) code: u32,
    pub(crate) first_parameter: usize,
    pub(crate) second_parameter: u32,
}

struct CallbackState {
    sender: Mutex<Option<Sender<EngineEvent>>>,
    released: Mutex<bool>,
    released_signal: Condvar,
}

#[implement(IMFMediaEngineNotify)]
struct MediaEngineCallback {
    state: Arc<CallbackState>,
}

impl Drop for MediaEngineCallback {
    fn drop(&mut self) {
        let mut released = self
            .state
            .released
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *released = true;
        drop(released);
        self.state.released_signal.notify_all();
    }
}

impl IMFMediaEngineNotify_Impl for MediaEngineCallback_Impl {
    fn EventNotify(
        &self,
        event: u32,
        first_parameter: usize,
        second_parameter: u32,
    ) -> windows_core::Result<()> {
        let sender_guard = self
            .state
            .sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(sender) = sender_guard.as_ref() {
            let _ = sender.send(EngineEvent {
                code: event,
                first_parameter,
                second_parameter,
            });
        }
        drop(sender_guard);
        Ok(())
    }
}

struct HeadlessVideoSupport {
    manager: IMFDXGIDeviceManager,
    _device: ID3D11Device,
}

struct MediaEngineGuard {
    engine: Option<IMFMediaEngine>,
    callback_state: Arc<CallbackState>,
    video_support: Option<HeadlessVideoSupport>,
    _silence: Silence,
}

impl Drop for MediaEngineGuard {
    fn drop(&mut self) {
        if let Some(engine) = self.engine.take() {
            // SAFETY: Pausing before shutdown quiets active frame-server playback cleanly.
            let _ = unsafe { engine.Pause() };
            // SAFETY: Shutting down IMFMediaEngine before releasing COM and D3D11 resources is required.
            let _ = unsafe { engine.Shutdown() };
            drop(engine);
        }
        {
            let mut sender_guard = self
                .callback_state
                .sender
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *sender_guard = None;
        }
        let deadline = Instant::now() + CALLBACK_DRAIN_TIMEOUT;
        let mut released = self
            .callback_state
            .released
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while !*released {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next_released, wait_result) = self
                .callback_state
                .released_signal
                .wait_timeout(released, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            released = next_released;
            if wait_result.timed_out() {
                break;
            }
        }
        drop(released);
        drop(self.video_support.take());
    }
}

pub(crate) fn with_media_engine<Output, Work>(work: Work) -> Result<Output, String>
where
    Work: FnOnce(&IMFMediaEngine, &Receiver<EngineEvent>) -> Output,
{
    let (sender, receiver) = mpsc::channel();
    let guard = create_media_engine(sender)?;
    let output = match guard.engine.as_ref() {
        Some(engine) => work(engine, &receiver),
        None => return Err("media engine was not initialized".to_owned()),
    };
    drop(guard);
    Ok(output)
}

fn create_media_engine(sender: Sender<EngineEvent>) -> Result<MediaEngineGuard, String> {
    let silence = Silence::keep()?;
    let mut attributes_option: Option<IMFAttributes> = None;
    // SAFETY: attributes_option is a valid writable output pointer for MFCreateAttributes.
    unsafe { MFCreateAttributes(&mut attributes_option, 4) }
        .map_err(|error| format!("creating media engine attributes failed: {error}"))?;
    let attributes = attributes_option
        .ok_or_else(|| "MFCreateAttributes returned no attributes object".to_owned())?;

    let callback_state = Arc::new(CallbackState {
        sender: Mutex::new(Some(sender)),
        released: Mutex::new(false),
        released_signal: Condvar::new(),
    });
    let callback: IMFMediaEngineNotify = MediaEngineCallback {
        state: Arc::clone(&callback_state),
    }
    .into();
    // SAFETY: callback is a valid IMFMediaEngineNotify COM object for MF_MEDIA_ENGINE_CALLBACK.
    unsafe { attributes.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &callback) }
        .map_err(|error| format!("attaching media engine notify callback failed: {error}"))?;

    let pixel_format = u32::try_from(DXGI_FORMAT_B8G8R8A8_UNORM.0).unwrap_or(87);
    // SAFETY: MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT expects a DXGI_FORMAT UINT32 value.
    unsafe { attributes.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, pixel_format) }
        .map_err(|error| format!("setting frame-server video output format failed: {error}"))?;

    let video_support = create_headless_video_support().ok();
    if let Some(support) = &video_support {
        // SAFETY: support.manager is a live IMFDXGIDeviceManager kept alive for the engine lifetime.
        let _ = unsafe { attributes.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &support.manager) };
    }

    // SAFETY: CLSID_MFMediaEngineClassFactory is an in-process Media Foundation COM class.
    let factory: IMFMediaEngineClassFactory =
        unsafe { CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("creating IMFMediaEngineClassFactory failed: {error}"))?;

    let force_mute = MF_MEDIA_ENGINE_FORCEMUTE.0.cast_unsigned();
    // SAFETY: Creating a frame-server media engine with configured attributes requires no HWND.
    let engine = unsafe { factory.CreateInstance(force_mute, &attributes) }
        .map_err(|error| format!("creating IMFMediaEngine instance failed: {error}"))?;

    drop(factory);
    drop(attributes);
    drop(callback);

    Ok(MediaEngineGuard {
        engine: Some(engine),
        callback_state,
        video_support,
        _silence: silence,
    })
}

fn create_headless_video_support() -> Result<HeadlessVideoSupport, String> {
    let mut device_option: Option<ID3D11Device> = None;
    let video_flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    let attempts = [
        (D3D_DRIVER_TYPE_HARDWARE, video_flags),
        (D3D_DRIVER_TYPE_WARP, video_flags),
        (D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_BGRA_SUPPORT),
    ];
    for (driver, flags) in attempts {
        let mut candidate: Option<ID3D11Device> = None;
        // SAFETY: Creating a headless offscreen D3D11 device with null adapter and null immediate context output is valid.
        let created = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut candidate),
                None,
                None,
            )
        };
        if created.is_ok() && candidate.is_some() {
            device_option = candidate;
            break;
        }
    }
    let device =
        device_option.ok_or_else(|| "creating offscreen D3D11 device failed".to_owned())?;
    if let Ok(multithread) = device.cast::<ID3D11Multithread>() {
        // SAFETY: Enabling multithread protection on the D3D11 device is required for Media Foundation sharing.
        let _ = unsafe { multithread.SetMultithreadProtected(true) };
    }

    let mut reset_token = 0u32;
    let mut manager_option: Option<IMFDXGIDeviceManager> = None;
    // SAFETY: reset_token and manager_option are distinct writable output pointers.
    unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut manager_option) }
        .map_err(|error| format!("creating DXGI device manager failed: {error}"))?;
    let manager =
        manager_option.ok_or_else(|| "MFCreateDXGIDeviceManager returned no manager".to_owned())?;
    // SAFETY: device is a valid D3D11 device and reset_token came from MFCreateDXGIDeviceManager.
    unsafe { manager.ResetDevice(&device, reset_token) }
        .map_err(|error| format!("binding D3D11 device to DXGI manager failed: {error}"))?;

    Ok(HeadlessVideoSupport {
        manager,
        _device: device,
    })
}
