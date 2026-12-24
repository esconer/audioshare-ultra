/// Sink-input IDs this host moved into `AudioShare_Ultra`. Only these are
/// restored on `restore_all_apps_to_default_sink`; unrelated applications must
/// keep whatever output the user chose.
#[cfg(target_os = "linux")]
static ROUTED_SINK_INPUTS: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// Module ID of `AudioShare_Ultra` when created on-demand by per-app isolation
/// (Virtual Speaker OFF). Adopted by `VirtualSpeakerAndRadioGuard` if Virtual
/// Speaker is enabled later; otherwise unloaded when restoring Full System Audio.
#[cfg(target_os = "linux")]
static CREATED_APP_ROUTING_SINK_MODULE: std::sync::Mutex<Option<String>> =
    std::sync::Mutex::new(None);

/// Previous `@DEFAULT_SOURCE@` captured before `route_single_app_to_audioshare`
/// redirects it to `AudioShare_Ultra.monitor`, so `restore_all_apps_to_default_sink`
/// restores the user's real microphone instead of `<default_sink>.monitor`.
#[cfg(target_os = "linux")]
static PREV_DEFAULT_SOURCE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Serializes multi-step Linux `pactl` per-app routing and restore transactions
/// so concurrent route/restore calls cannot leak duplicate `module-null-sink`
/// instances or leave `@DEFAULT_SOURCE@` stranded on `AudioShare_Ultra.monitor`.
#[cfg(target_os = "linux")]
static LINUX_APP_ROUTE_OP_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(target_os = "linux")]
pub(crate) fn take_created_sink_module_id() -> Option<String> {
    CREATED_APP_ROUTING_SINK_MODULE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

#[cfg(target_os = "linux")]
pub(crate) fn restore_created_sink_module_id(module_id: String) {
    let mut slot = CREATED_APP_ROUTING_SINK_MODULE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        *slot = Some(module_id);
    }
}

/// True while one or more Linux applications are actively isolated onto
/// `AudioShare_Ultra`. Used by `VirtualSpeakerAndRadioGuard::deactivate` so
/// deactivating Virtual Speaker never clobbers `@DEFAULT_SOURCE@` while
/// per-app isolation owns `AudioShare_Ultra.monitor`.
#[cfg(target_os = "linux")]
static LINUX_ROUTE_IN_FLIGHT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(target_os = "linux")]
struct LinuxRouteInFlightGuard;

#[cfg(target_os = "linux")]
impl LinuxRouteInFlightGuard {
    fn enter() -> Self {
        LINUX_ROUTE_IN_FLIGHT.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self
    }
}

#[cfg(target_os = "linux")]
impl Drop for LinuxRouteInFlightGuard {
    fn drop(&mut self) {
        LINUX_ROUTE_IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn has_isolated_linux_apps() -> bool {
    if LINUX_ROUTE_IN_FLIGHT.load(std::sync::atomic::Ordering::Acquire) > 0 {
        return true;
    }
    !ROUTED_SINK_INPUTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_empty()
}

/// Drain tracked `ROUTED_SINK_INPUTS` and drop the lock before running
/// `fetch_live_inputs` (which invokes blocking `pactl` subprocess I/O),
/// merging any live sink-inputs found on `AudioShare_Ultra`.
#[cfg(target_os = "linux")]
fn take_routed_sink_inputs_merged_with(
    fetch_live_inputs: impl FnOnce() -> Vec<u32>,
) -> Vec<u32> {
    let mut ids = {
        let mut routed = ROUTED_SINK_INPUTS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *routed)
    };
    for id in fetch_live_inputs() {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// Seed `PREV_DEFAULT_SOURCE` from `VirtualSpeakerAndRadioGuard` when handing
/// off capture ownership to per-app isolation, so `restore_all_apps_to_default_sink`
/// can still restore the user's real microphone even if `@DEFAULT_SOURCE@` was
/// already `AudioShare_Ultra.monitor` during `route_single_app_to_audioshare`.
#[cfg(target_os = "linux")]
pub(crate) fn seed_prev_default_source_if_empty(source: &str) {
    let trimmed = source.trim();
    if trimmed.is_empty() || trimmed == "AudioShare_Ultra.monitor" {
        return;
    }
    let mut prev = PREV_DEFAULT_SOURCE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if prev.is_none() {
        *prev = Some(trimmed.to_string());
    }
}

/// Select a real (non-virtual) Linux playback sink to move non-isolated apps
/// onto. Refuses `AudioShare_Ultra` and `AudioShare_Phone_Mic_Sink` so
/// per-app isolation never leaves other applications muted on a null sink.
#[cfg(target_os = "linux")]
fn select_non_virtual_fallback_sink(
    default_sink: Option<&str>,
    short_sinks_output: &str,
) -> Option<String> {
    let is_virtual = |name: &str| {
        name.is_empty()
            || name == "AudioShare_Ultra"
            || name == "AudioShare_Phone_Mic_Sink"
    };
    if let Some(def) = default_sink.map(str::trim) {
        if !is_virtual(def) {
            return Some(def.to_string());
        }
    }
    let mut first_real: Option<String> = None;
    for line in short_sinks_output.lines() {
        let mut cols = line.split_whitespace();
        let _idx = cols.next();
        let Some(name) = cols.next() else {
            continue;
        };
        if is_virtual(name) {
            continue;
        }
        let state = cols.last().unwrap_or("");
        if state.eq_ignore_ascii_case("RUNNING") || state.eq_ignore_ascii_case("IDLE") {
            return Some(name.to_string());
        }
        if first_real.is_none() {
            first_real = Some(name.to_string());
        }
    }
    first_real
}

#[cfg(target_os = "linux")]
fn resolve_non_virtual_fallback_sink() -> (Option<String>, Option<String>) {
    let default_sink = crate::discovery_and_os::pactl_command()
        .arg("get-default-sink")
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                (!s.is_empty()).then_some(s)
            } else {
                None
            }
        });
    let short_sinks = crate::discovery_and_os::pactl_stdout(&["list", "short", "sinks"]).unwrap_or_default();
    let fallback = select_non_virtual_fallback_sink(default_sink.as_deref(), &short_sinks);
    (default_sink, fallback)
}

#[cfg(target_os = "windows")]
use crate::discovery_and_os::silent_command;

/// Native Win32 CoreAudio endpoint switching via `IMMDeviceEnumerator` +
/// `IPolicyConfig::SetDefaultEndpoint` (vtable slot 13). Works on stock
/// Windows 10/11 with zero PowerShell / third-party AudioDeviceCmdlets.
#[cfg(target_os = "windows")]
pub(crate) mod windows_endpoint_switch {
    use core::ffi::c_void;

    use crate::discovery_and_os::WindowsGuid as Guid;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PropertyKey {
        fmtid: Guid,
        pid: u32,
    }

    #[repr(C)]
    struct PropVariant {
        vt: u16,
        r1: u16,
        r2: u16,
        r3: u16,
        val: usize,
        extra: usize,
    }

    #[repr(C)]
    struct IUnknownVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }
    #[repr(C)]
    struct IMMDeviceEnumeratorVtbl {
        unk: IUnknownVtbl,
        enum_audio_endpoints:
            unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32,
        get_default_audio_endpoint:
            unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32,
    }
    #[repr(C)]
    struct IMMDeviceCollectionVtbl {
        unk: IUnknownVtbl,
        get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
        item: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32,
    }
    #[repr(C)]
    struct IMMDeviceVtbl {
        unk: IUnknownVtbl,
        activate: usize,
        open_property_store:
            unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32,
        get_id: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32,
    }
    #[repr(C)]
    struct IPropertyStoreVtbl {
        unk: IUnknownVtbl,
        get_count: usize,
        get_at: usize,
        get_value:
            unsafe extern "system" fn(*mut c_void, *const PropertyKey, *mut PropVariant) -> i32,
    }
    #[repr(C)]
    struct IPolicyConfigVtbl {
        unk: IUnknownVtbl,
        _slots_3_to_12: [usize; 10],
        set_default_endpoint:
            unsafe extern "system" fn(*mut c_void, *const u16, u32) -> i32,
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            p_unk_outer: *mut c_void,
            dw_cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> i32;
        fn CoTaskMemFree(pv: *mut c_void);
        fn PropVariantClear(pvar: *mut PropVariant) -> i32;
    }

    struct ComInit(bool);
    impl ComInit {
        fn new() -> Self {
            Self(unsafe { CoInitializeEx(core::ptr::null_mut(), 0) >= 0 })
        }
    }
    impl Drop for ComInit {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    const CLSID_MMDEVICE_ENUMERATOR: Guid = Guid {
        data1: 0xBCDE_0395, data2: 0xE52F, data3: 0x467C,
        data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
    };
    const IID_IMMDEVICE_ENUMERATOR: Guid = Guid {
        data1: 0xA956_64D2, data2: 0x9614, data3: 0x4F35,
        data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
    };
    const CLSID_POLICY_CONFIG_CLIENT: Guid = Guid {
        data1: 0x870A_F99C, data2: 0x171D, data3: 0x4F9E,
        data4: [0xAF, 0x0D, 0xE6, 0x3D, 0xF4, 0x0C, 0x2B, 0xC9],
    };
    const IID_IPOLICY_CONFIG: Guid = Guid {
        data1: 0xF867_9F50, data2: 0x850A, data3: 0x41CF,
        data4: [0x9C, 0x72, 0x43, 0x0F, 0x29, 0x02, 0x90, 0xC8],
    };
    const PKEY_DEVICE_FRIENDLY_NAME: PropertyKey = PropertyKey {
        fmtid: Guid {
            data1: 0xA45C_254E, data2: 0xDF1C, data3: 0x4EFD,
            data4: [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
        },
        pid: 14,
    };

    unsafe fn read_wide_z(ptr: *const u16) -> Vec<u16> {
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let mut v = Vec::with_capacity(len + 1);
        v.extend_from_slice(core::slice::from_raw_parts(ptr, len));
        v.push(0);
        v
    }

    unsafe fn device_id(dev: *mut c_void) -> Option<Vec<u16>> {
        let vtbl = *(dev as *const *const IMMDeviceVtbl);
        let mut raw_id: *mut u16 = core::ptr::null_mut();
        if ((*vtbl).get_id)(dev, &mut raw_id) < 0 || raw_id.is_null() {
            return None;
        }
        let id = read_wide_z(raw_id);
        CoTaskMemFree(raw_id as *mut c_void);
        Some(id)
    }

    unsafe fn device_friendly_name(dev: *mut c_void) -> Option<String> {
        let vtbl = *(dev as *const *const IMMDeviceVtbl);
        let mut store: *mut c_void = core::ptr::null_mut();
        if ((*vtbl).open_property_store)(dev, 0, &mut store) < 0 || store.is_null() {
            return None;
        }
        let store_vtbl = *(store as *const *const IPropertyStoreVtbl);
        let mut pv = PropVariant { vt: 0, r1: 0, r2: 0, r3: 0, val: 0, extra: 0 };
        let hr = ((*store_vtbl).get_value)(store, &PKEY_DEVICE_FRIENDLY_NAME, &mut pv);
        let result = if hr >= 0 && pv.vt == 31 && pv.val != 0 {
            let wide = read_wide_z(pv.val as *const u16);
            Some(String::from_utf16_lossy(&wide[..wide.len().saturating_sub(1)]))
        } else {
            None
        };
        let _ = PropVariantClear(&mut pv);
        ((*store_vtbl).unk.release)(store);
        result
    }

    pub fn default_playback_id() -> Option<Vec<u16>> {
        unsafe {
            let _com = ComInit::new();
            let mut en: *mut c_void = core::ptr::null_mut();
            if CoCreateInstance(&CLSID_MMDEVICE_ENUMERATOR, core::ptr::null_mut(), 1, &IID_IMMDEVICE_ENUMERATOR, &mut en) < 0 || en.is_null() {
                return None;
            }
            let en_vtbl = *(en as *const *const IMMDeviceEnumeratorVtbl);
            let mut dev: *mut c_void = core::ptr::null_mut();
            let hr = ((*en_vtbl).get_default_audio_endpoint)(en, 0, 0, &mut dev);
            ((*en_vtbl).unk.release)(en);
            if hr < 0 || dev.is_null() {
                return None;
            }
            let id = device_id(dev);
            let dev_vtbl = *(dev as *const *const IMMDeviceVtbl);
            ((*dev_vtbl).unk.release)(dev);
            id
        }
    }

    pub fn find_virtual_playback_id() -> Option<Vec<u16>> {
        unsafe {
            let _com = ComInit::new();
            let mut en: *mut c_void = core::ptr::null_mut();
            if CoCreateInstance(&CLSID_MMDEVICE_ENUMERATOR, core::ptr::null_mut(), 1, &IID_IMMDEVICE_ENUMERATOR, &mut en) < 0 || en.is_null() {
                return None;
            }
            let en_vtbl = *(en as *const *const IMMDeviceEnumeratorVtbl);
            let mut col: *mut c_void = core::ptr::null_mut();
            let hr = ((*en_vtbl).enum_audio_endpoints)(en, 0, 1, &mut col);
            ((*en_vtbl).unk.release)(en);
            if hr < 0 || col.is_null() {
                return None;
            }
            let col_vtbl = *(col as *const *const IMMDeviceCollectionVtbl);
            let mut count = 0u32;
            let _ = ((*col_vtbl).get_count)(col, &mut count);
            let mut best_preferred: Option<(u8, Vec<u16>)> = None;
            let mut fallback = None;
            for i in 0..count {
                let mut dev: *mut c_void = core::ptr::null_mut();
                if ((*col_vtbl).item)(col, i, &mut dev) >= 0 && !dev.is_null() {
                    if let Some(name) = device_friendly_name(dev) {
                        let lower = name.to_ascii_lowercase();
                        // Prioritize VB-Cable (including renamed "Speakers
                        // (VB-Audio Virtual Cable)" and "CABLE Input") and
                        // AudioShare virtual speakers over generic "virtual"
                        // devices so unrelated drivers never hijack VB-Cable.
                        let prio = if lower.contains("audioshare") {
                            Some(0u8)
                        } else {
                            crate::vbcable_output_match_priority(&name)
                        };
                        if let Some(p) = prio {
                            if best_preferred.as_ref().map(|(bp, _)| p < *bp).unwrap_or(true) {
                                if let Some(id) = device_id(dev) {
                                    best_preferred = Some((p, id));
                                }
                            }
                        } else if fallback.is_none() && lower.contains("virtual") {
                            fallback = device_id(dev);
                        }
                    }
                    let dev_vtbl = *(dev as *const *const IMMDeviceVtbl);
                    ((*dev_vtbl).unk.release)(dev);
                }
            }
            ((*col_vtbl).unk.release)(col);
            best_preferred.map(|(_, id)| id).or(fallback)
        }
    }

    pub fn set_default_endpoint(device_id: &[u16]) {
        if device_id.is_empty() {
            return;
        }
        unsafe {
            let _com = ComInit::new();
            let mut policy: *mut c_void = core::ptr::null_mut();
            if CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, core::ptr::null_mut(), 1, &IID_IPOLICY_CONFIG, &mut policy) < 0 || policy.is_null() {
                return;
            }
            let vtbl = *(policy as *const *const IPolicyConfigVtbl);
            for role in 0..3u32 {
                let _ = ((*vtbl).set_default_endpoint)(policy, device_id.as_ptr(), role);
            }
            ((*vtbl).unk.release)(policy);
        }
    }
}

static WINDOWS_TARGET_CAPTURE_PID: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

#[cfg(target_os = "windows")]
pub fn windows_target_capture_pid() -> u32 {
    WINDOWS_TARGET_CAPTURE_PID.load(std::sync::atomic::Ordering::Acquire)
}

/// Owning handle for a WASAPI Process Loopback capture thread.
#[cfg(target_os = "windows")]
pub struct WindowsProcessLoopbackStream {
    active: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "windows")]
impl Drop for WindowsProcessLoopbackStream {
    fn drop(&mut self) {
        self.active.store(false, std::sync::atomic::Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(target_os = "windows")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_windows_process_loopback(
    target_pid: u32,
    ring: std::sync::Arc<audioshare_protocol::dsp::BurstDecouplerRing>,
    wakeup: std::sync::Arc<crate::CaptureWakeup>,
    heartbeat_ms: std::sync::Arc<std::sync::atomic::AtomicU64>,
    stream_error: std::sync::Arc<std::sync::atomic::AtomicBool>,
    running: std::sync::Arc<std::sync::atomic::AtomicBool>,
    start_epoch: std::time::Instant,
) -> Result<WindowsProcessLoopbackStream, String> {
    use windows::core::{implement, IUnknown, Interface};
    use windows::core::PROPVARIANT;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::Media::Audio::{
        ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
        IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
        IAudioCaptureClient, IAudioClient, AUDCLNT_BUFFERFLAGS_SILENT,
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
        AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
        VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};

    /// RAII wrapper around a Win32 event HANDLE so late COM callbacks after a
    /// timeout never call `SetEvent` on a closed/recycled handle.
    struct OwnedHandle(HANDLE);
    unsafe impl Send for OwnedHandle {}
    unsafe impl Sync for OwnedHandle {}
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    // `windows-implement` 0.58 answers `IAgileObject` automatically in QI;
    // listing `IAgileObject` explicitly without `impl IAgileObject_Impl` fails compilation.
    #[implement(IActivateAudioInterfaceCompletionHandler)]
    struct CompletionHandler {
        event: std::sync::Arc<OwnedHandle>,
        result: std::sync::Arc<std::sync::Mutex<Option<Result<IAudioClient, String>>>>,
    }

    impl IActivateAudioInterfaceCompletionHandler_Impl for CompletionHandler_Impl {
        fn ActivateCompleted(
            &self,
            op: Option<&IActivateAudioInterfaceAsyncOperation>,
        ) -> windows::core::Result<()> {
            let res = (|| -> Result<IAudioClient, String> {
                let op = op.ok_or("Missing async operation")?;
                let mut hr = windows::core::HRESULT(0);
                let mut iface: Option<IUnknown> = None;
                unsafe { op.GetActivateResult(&mut hr, &mut iface) }
                    .map_err(|e| format!("GetActivateResult failed: {e}"))?;
                hr.ok().map_err(|e| format!("Activation HRESULT failed: {e}"))?;
                let unk = iface.ok_or("Null activated IAudioClient")?;
                unk.cast::<IAudioClient>()
                    .map_err(|e| format!("Cast to IAudioClient failed: {e}"))
            })();
            *self.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
            unsafe { let _ = SetEvent(self.event.0); }
            Ok(())
        }
    }

    let active = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let active_t = std::sync::Arc::clone(&active);
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    stream_error.store(false, std::sync::atomic::Ordering::Release);

    let handle = std::thread::Builder::new()
        .name("as-ultra-win-proc-loopback".into())
        .spawn(move || {
            let _rt = crate::RealtimeThreadGuard::enter();
            unsafe {
                let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                let mut started_ok = false;
                let res = (|| -> Result<(), String> {
                    let done_evt = std::sync::Arc::new(OwnedHandle(
                        CreateEventW(None, true, false, None)
                            .map_err(|e| format!("CreateEventW failed: {e}"))?,
                    ));
                    let result_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
                    let handler_impl = CompletionHandler {
                        event: std::sync::Arc::clone(&done_evt),
                        result: std::sync::Arc::clone(&result_slot),
                    };
                    let handler: IActivateAudioInterfaceCompletionHandler = handler_impl.into();

                    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
                        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
                        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                                TargetProcessId: target_pid,
                                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                            },
                        },
                    };
                    // ActivateAudioInterfaceAsync requires VT_BLOB (0x0041);
                    // InitPropVariantFromBuffer produces VT_VECTOR|VT_UI1 -> E_INVALIDARG.
                    #[repr(C)]
                    struct RawBlobPropVariant {
                        vt: u16,
                        r1: u16,
                        r2: u16,
                        r3: u16,
                        cb_size: u32,
                        p_blob_data: *mut u8,
                    }
                    const _: () = assert!(
                        core::mem::size_of::<RawBlobPropVariant>()
                            == core::mem::size_of::<PROPVARIANT>()
                    );
                    let raw_prop = RawBlobPropVariant {
                        vt: 0x0041, // VT_BLOB
                        r1: 0,
                        r2: 0,
                        r3: 0,
                        cb_size: core::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        p_blob_data: &mut params as *mut _ as *mut u8,
                    };

                    let _op = ActivateAudioInterfaceAsync(
                        VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                        &IAudioClient::IID,
                        Some(&raw_prop as *const RawBlobPropVariant as *const PROPVARIANT),
                        &handler,
                    )
                    .map_err(|e| format!("ActivateAudioInterfaceAsync failed: {e}"))?;

                    if WaitForSingleObject(done_evt.0, 3000) != WAIT_OBJECT_0 {
                        return Err("Process loopback activation timed out".into());
                    }
                    let client = result_slot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                        .ok_or("No activation result")??;
                    if !active_t.load(std::sync::atomic::Ordering::Acquire)
                        || !running.load(std::sync::atomic::Ordering::Relaxed)
                    {
                        return Ok(());
                    }

                    let fmt = WAVEFORMATEX {
                        wFormatTag: 3,
                        nChannels: 2,
                        nSamplesPerSec: audioshare_protocol::SAMPLE_RATE,
                        nAvgBytesPerSec: audioshare_protocol::SAMPLE_RATE * 8,
                        nBlockAlign: 8,
                        wBitsPerSample: 32,
                        cbSize: 0,
                    };
                    const WINDOWS_PROCESS_LOOPBACK_BUFFER_HNS: i64 = 100_000; // 10 ms
                    let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
                        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
                        | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
                    client.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        flags,
                        WINDOWS_PROCESS_LOOPBACK_BUFFER_HNS,
                        0,
                        &fmt,
                        None,
                    )
                        .map_err(|e| format!("IAudioClient::Initialize failed: {e}"))?;
                    let sample_evt = OwnedHandle(
                        CreateEventW(None, false, false, None)
                            .map_err(|e| format!("CreateEventW(sample) failed: {e}"))?,
                    );
                    client.SetEventHandle(sample_evt.0)
                        .map_err(|e| format!("SetEventHandle failed: {e}"))?;
                    let capture: IAudioCaptureClient = client
                        .GetService()
                        .map_err(|e| format!("GetService(IAudioCaptureClient) failed: {e}"))?;
                    if !active_t.load(std::sync::atomic::Ordering::Acquire)
                        || !running.load(std::sync::atomic::Ordering::Relaxed)
                    {
                        return Ok(());
                    }
                    client.Start().map_err(|e| format!("IAudioClient::Start failed: {e}"))?;
                    started_ok = true;
                    let _ = ready_tx.send(Ok(()));

                    let silence = [0.0f32; 2048];
                    let mut last_liveness_check = std::time::Instant::now();
                    'capture: while active_t.load(std::sync::atomic::Ordering::Acquire)
                        && running.load(std::sync::atomic::Ordering::Relaxed)
                    {
                        const WINDOWS_PROCESS_LOOPBACK_WAIT_MS: u32 = 10;
                        let _ = WaitForSingleObject(sample_evt.0, WINDOWS_PROCESS_LOOPBACK_WAIT_MS);
                        if last_liveness_check.elapsed() >= std::time::Duration::from_millis(500) {
                            last_liveness_check = std::time::Instant::now();
                            if !is_windows_pid_alive(target_pid) {
                                if clear_windows_target_capture_pid_if_matches(target_pid) {
                                    set_windows_app_isolation_error(Some(format!(
                                        "Isolated app (PID {target_pid}) exited — returned to Full System Audio"
                                    )));
                                    stream_error.store(true, std::sync::atomic::Ordering::Release);
                                }
                                break 'capture;
                            }
                        }
                        let mut pushed_any = false;
                        loop {
                            let pkt_frames = match capture.GetNextPacketSize() {
                                Ok(n) => n,
                                Err(_) => {
                                    // Endpoint/service invalidated: signal the
                                    // host watchdog so it rebinds cleanly
                                    // instead of spinning silently forever.
                                    stream_error.store(true, std::sync::atomic::Ordering::Release);
                                    break 'capture;
                                }
                            };
                            if pkt_frames == 0 {
                                break;
                            }
                            let mut data_ptr = core::ptr::null_mut();
                            let mut frames = 0u32;
                            let mut buf_flags = 0u32;
                            if capture.GetBuffer(&mut data_ptr, &mut frames, &mut buf_flags, None, None).is_err() {
                                stream_error.store(true, std::sync::atomic::Ordering::Release);
                                break 'capture;
                            }
                            heartbeat_ms.store(
                                start_epoch.elapsed().as_millis() as u64,
                                std::sync::atomic::Ordering::Relaxed,
                            );
                            let total_samples = (frames as usize) * 2;
                            if (buf_flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null() {
                                let mut rem = total_samples;
                                while rem > 0 {
                                    let chunk = rem.min(silence.len());
                                    ring.push_samples(&silence[..chunk]);
                                    rem -= chunk;
                                }
                            } else {
                                let slice = core::slice::from_raw_parts(data_ptr as *const f32, total_samples);
                                ring.push_samples(slice);
                            }
                            pushed_any = true;
                            let _ = capture.ReleaseBuffer(frames);
                        }
                        if pushed_any {
                            // Wake the TX loop once per WASAPI event after draining
                            // all queued packets into the ring.
                            wakeup.notify();
                        }
                    }
                    let _ = client.Stop();
                    Ok(())
                })();
                if let Err(err) = res {
                    audioshare_protocol::diagnostics::warn("win-proc-loopback", &err);
                    if !started_ok {
                        let _ = ready_tx.send(Err(err));
                    }
                    // Only flag `stream_error` if this stream was not already
                    // cancelled/timed-out by the host watchdog; otherwise a
                    // late timeout failure would poison the replacement stream.
                    if active_t.load(std::sync::atomic::Ordering::Acquire) {
                        stream_error.store(true, std::sync::atomic::Ordering::Release);
                    }
                }
                if com_ok { CoUninitialize(); }
            }
        })
        .map_err(|e| format!("Failed to spawn process loopback thread: {e}"))?;

    match ready_rx.recv_timeout(std::time::Duration::from_secs(4)) {
        Ok(Ok(())) => Ok(WindowsProcessLoopbackStream { active, handle: Some(handle) }),
        Ok(Err(err)) => {
            active.store(false, std::sync::atomic::Ordering::Release);
            let _ = handle.join();
            Err(err)
        }
        Err(_) => {
            active.store(false, std::sync::atomic::Ordering::Release);
            Err("Process loopback startup timed out".into())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioAppEntry {
    /// OS Sink-Input ID (Linux PipeWire/Pulse) or Process ID (Windows WASAPI Process Loopback)
    pub id: u32,
    pub pid: u32,
    pub name: String,
}

/// Enumerate active applications currently producing audio or running media sessions
pub fn list_active_audio_apps() -> Vec<AudioAppEntry> {
    #[cfg(target_os = "linux")]
    {
        list_linux_pipewire_sink_inputs()
    }
    #[cfg(target_os = "windows")]
    {
        list_windows_audio_processes()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Vec::new()
    }
}

/// Live sink-input IDs currently routed to `sink_name` (PipeWire/Pulse).
#[cfg(target_os = "linux")]
fn sink_inputs_on_sink(sink_name: &str) -> Vec<u32> {
    // Column 2 of `pactl list short sink-inputs` is the numeric sink index
    // (not the sink name), so resolve `sink_name` -> numeric index first.
    let target_sink_idx: Option<String> = crate::discovery_and_os::pactl_command()
        .args(["list", "short", "sinks"])
        .output()
        .ok()
        .and_then(|o| {
            let text = String::from_utf8_lossy(&o.stdout);
            text.lines().find_map(|line| {
                let mut fields = line.split_whitespace();
                let idx = fields.next()?;
                let name = fields.next()?;
                if name == sink_name {
                    Some(idx.to_string())
                } else {
                    None
                }
            })
        });

    let Ok(output) = crate::discovery_and_os::pactl_command()
        .args(["list", "short", "sink-inputs"])
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut ids = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(id) = fields.next().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if let Some(col2) = fields.next() {
            if col2 == sink_name || target_sink_idx.as_deref() == Some(col2) {
                ids.push(id);
            }
        }
    }
    ids
}

#[cfg(target_os = "linux")]
fn parse_linux_sink_inputs(text: &str, self_pid: u32) -> Vec<AudioAppEntry> {
    let mut apps = Vec::new();
    let mut current_id: Option<u32> = None;
    let mut current_pid: u32 = 0;
    let mut current_name: Option<String> = None;

    let mut push_entry = |id: Option<u32>, pid: u32, name: Option<String>| {
        if let (Some(id), Some(name)) = (id, name) {
            if pid == 0 || pid != self_pid {
                apps.push(AudioAppEntry { id, pid, name });
            }
        }
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Sink Input #") {
            push_entry(current_id.take(), current_pid, current_name.take());
            current_id = rest.parse::<u32>().ok();
            current_pid = 0;
        } else if let Some(rest) = trimmed.strip_prefix("application.name = ") {
            current_name = Some(rest.trim_matches('"').to_string());
        } else if let Some(rest) = trimmed.strip_prefix("application.process.id = ") {
            current_pid = rest.trim_matches('"').parse::<u32>().unwrap_or(0);
        }
    }

    push_entry(current_id, current_pid, current_name);
    apps
}

#[cfg(target_os = "linux")]
fn list_linux_pipewire_sink_inputs() -> Vec<AudioAppEntry> {
    let Ok(output) = crate::discovery_and_os::pactl_command()
        .args(["list", "sink-inputs"])
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    parse_linux_sink_inputs(&text, std::process::id())
}

#[cfg(target_os = "windows")]
fn list_windows_audio_processes() -> Vec<AudioAppEntry> {
    // Authoritative source: CoreAudio's own session enumerator. An app only
    // qualifies for WASAPI process loopback while it actually holds a render
    // session, which avoids the stale/guessed entries of a plain tasklist scan.
    let mut apps = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for pid in windows_audio_session_pids() {
        if pid == 0 || !seen.insert(pid) {
            continue; // dedup by PID: one process can own several sessions
        }
        let name = windows_process_image_name(pid).unwrap_or_else(|| format!("PID {pid}"));
        apps.push(AudioAppEntry {
            id: pid,
            pid,
            name,
        });
    }
    if !apps.is_empty() {
        return apps;
    }
    // Fallback for systems where COM enumeration is unavailable/empty.
    list_windows_audio_processes_tasklist()
}

/// Check whether a Windows process ID is still alive (`STILL_ACTIVE`).
#[cfg(target_os = "windows")]
fn is_windows_pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &mut code).is_ok();
        let _ = CloseHandle(handle);
        ok && code == STILL_ACTIVE.0 as u32
    }
}

static WINDOWS_APP_ISOLATION_ERROR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn set_windows_app_isolation_error(err: Option<String>) {
    if let Ok(mut guard) = WINDOWS_APP_ISOLATION_ERROR.lock() {
        *guard = err;
    }
}

pub fn take_windows_app_isolation_error() -> Option<String> {
    WINDOWS_APP_ISOLATION_ERROR
        .lock()
        .ok()
        .and_then(|mut g| g.take())
}

pub fn clear_windows_target_capture_pid() {
    WINDOWS_TARGET_CAPTURE_PID.store(0, std::sync::atomic::Ordering::Release);
}

#[inline]
fn clear_atomic_pid_if_matches(
    slot: &std::sync::atomic::AtomicU32,
    expected_pid: u32,
) -> bool {
    if expected_pid == 0 {
        return false;
    }
    slot.compare_exchange(
        expected_pid,
        0,
        std::sync::atomic::Ordering::SeqCst,
        std::sync::atomic::Ordering::Relaxed,
    )
    .is_ok()
}

/// Atomically clear `WINDOWS_TARGET_CAPTURE_PID` back to `0` only if it still
/// matches `expected_pid`, preventing an exiting old isolated app from
/// clobbering a newly selected target PID and leaking Full System Audio.
pub fn clear_windows_target_capture_pid_if_matches(expected_pid: u32) -> bool {
    clear_atomic_pid_if_matches(&WINDOWS_TARGET_CAPTURE_PID, expected_pid)
}

/// Enumerate the PIDs behind every active/inactive CoreAudio render session on
/// both the Multimedia and Communications default endpoints via
/// `IAudioSessionManager2::GetSessionEnumerator` ->
/// `IAudioSessionControl2::GetProcessId`. Filters out expired sessions,
/// System Sounds, and AudioShare's own process.
#[cfg(target_os = "windows")]
fn windows_audio_session_pids() -> Vec<u32> {
    use windows::core::Interface;
    use windows::Win32::Media::Audio::{
        eCommunications, eMultimedia, eRender, AudioSessionStateExpired, IAudioSessionControl2,
        IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    let self_pid = std::process::id();
    let mut pids = Vec::new();
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let enumerated = (|| -> windows::core::Result<()> {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            for role in [eMultimedia, eCommunications] {
                let Ok(endpoint) = enumerator.GetDefaultAudioEndpoint(eRender, role) else {
                    continue;
                };
                let Ok(manager) = endpoint.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)
                else {
                    continue;
                };
                let Ok(sessions) = manager.GetSessionEnumerator() else {
                    continue;
                };
                let Ok(count) = sessions.GetCount() else {
                    continue;
                };
                for index in 0..count {
                    if let Ok(control) = sessions.GetSession(index) {
                        if let Ok(state) = control.GetState() {
                            if state == AudioSessionStateExpired {
                                continue;
                            }
                        }
                        if let Ok(control2) = control.cast::<IAudioSessionControl2>() {
                            if control2.IsSystemSoundsSession() == windows::Win32::Foundation::S_OK {
                                continue;
                            }
                            if let Ok(pid) = control2.GetProcessId() {
                                if pid != 0 && pid != self_pid && is_windows_pid_alive(pid) {
                                    pids.push(pid);
                                }
                            }
                        }
                    }
                }
            }
            Ok(())
        })();
        let _ = enumerated;
        if com_ok {
            CoUninitialize();
        }
    }
    pids
}

/// Resolve a PID to its executable image name (file name only).
#[cfg(target_os = "windows")]
fn windows_process_image_name(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buffer.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 || len as usize > buffer.len() {
            return None;
        }
        let path = String::from_utf16_lossy(&buffer[..len as usize]);
        let name = path.rsplit(|c| c == '\\' || c == '/').next().unwrap_or(&path);
        if name.is_empty() {
            None
        } else {
            Some(name.to_string())
        }
    }
}

#[cfg(target_os = "windows")]
fn list_windows_audio_processes_tasklist() -> Vec<AudioAppEntry> {
    let mut apps = Vec::new();
    // Query active desktop apps with window titles (candidates for WASAPI Process Loopback)
    let Ok(output) = silent_command("tasklist")
        .args(["/FO", "CSV", "/NH"])
        .output()
    else {
        return apps;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let common_media = [
        "chrome.exe",
        "msedge.exe",
        "firefox.exe",
        "spotify.exe",
        "vlc.exe",
        "mpv.exe",
        "discord.exe",
        "brave.exe",
    ];

    for line in text.lines() {
        let parts: Vec<&str> = line.split(',').map(|s| s.trim_matches('"')).collect();
        if parts.len() >= 2 {
            let name = parts[0].to_lowercase();
            if common_media.iter().any(|&m| name == m) {
                if let Ok(pid) = parts[1].parse::<u32>() {
                    if pid == 0 {
                        continue;
                    }
                    apps.push(AudioAppEntry {
                        id: pid,
                        pid,
                        name: parts[0].to_string(),
                    });
                }
            }
        }
    }
    apps
}

/// Validates a target PID for Windows WASAPI Process Loopback isolation.
/// PID 0 is reserved as the sentinel for Full System Audio and must never be
/// accepted as a single-application isolation target.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn validate_windows_isolation_pid(pid: u32) -> Result<u32, String> {
    if pid == 0 {
        return Err("Invalid application PID 0 (reserved for Full System Audio)".into());
    }
    Ok(pid)
}

/// Route a specific application into the streamed AudioShare sink (Linux PipeWire/Pulse)
/// or prepare its PID for Windows Process Loopback (`VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK`).
pub fn route_single_app_to_audioshare(app: &AudioAppEntry) -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        let _op_guard = LINUX_APP_ROUTE_OP_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Ensure the sink that the host captures exists. Do not make it the
        // default output, so only explicitly routed apps are streamed.
        let mut created_module_id: Option<String> = None;
        if !crate::discovery_and_os::pactl_sink_exists("AudioShare_Ultra") {
            if let Some(id) = crate::discovery_and_os::load_audioshare_null_sink_module() {
                created_module_id = Some(id.clone());
                *CREATED_APP_ROUTING_SINK_MODULE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(id);
            }
        }

        // Refuse `@DEFAULT_SINK@ == AudioShare_Ultra`: if Virtual Speaker was
        // still active, moving other apps to `@DEFAULT_SINK@` would be a no-op
        // that leaves all other apps muted on the null sink. Restore
        // `@DEFAULT_SINK@` to a real physical sink first, or fail cleanly if
        // no non-virtual sink exists.
        let (current_default_sink, fallback_sink) = resolve_non_virtual_fallback_sink();
        let restore_target = if current_default_sink.as_deref() == Some("AudioShare_Ultra") {
            let Some(real_sink) = fallback_sink else {
                if let Some(id) = created_module_id {
                    let _ = crate::discovery_and_os::pactl_command()
                        .args(["unload-module", &id])
                        .output();
                    let mut slot = CREATED_APP_ROUTING_SINK_MODULE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if slot.as_deref() == Some(id.as_str()) {
                        *slot = None;
                    }
                }
                return Err(
                    "Refusing per-app isolation while @DEFAULT_SINK@ is AudioShare_Ultra and no physical fallback sink is available"
                        .into(),
                );
            };
            let _ = crate::discovery_and_os::pactl_command()
                .args(["set-default-sink", &real_sink])
                .output();
            real_sink
        } else {
            fallback_sink.unwrap_or_else(|| "@DEFAULT_SINK@".to_string())
        };

        // Return any previously isolated apps back to the physical sink before
        // isolating the newly selected app so switching App A -> App B never
        // leaves App A muted on the null sink.
        let _in_flight_guard = LinuxRouteInFlightGuard::enter();
        let prev_routed: Vec<u32> =
            take_routed_sink_inputs_merged_with(|| sink_inputs_on_sink("AudioShare_Ultra"));
        for id in prev_routed {
            if id != app.id {
                let _ = crate::discovery_and_os::pactl_command()
                    .args(["move-sink-input", &id.to_string(), &restore_target])
                    .output();
            }
        }

        let status = match crate::discovery_and_os::pactl_command()
            .args(["move-sink-input", &app.id.to_string(), "AudioShare_Ultra"])
            .status()
        {
            Ok(status) => status,
            Err(e) => {
                let _ = restore_all_apps_to_default_sink_locked();
                return Err(format!("Failed to move sink-input: {}", e));
            }
        };

        if status.success() {
            // Only switch the capture source AFTER move-sink-input succeeded so
            // a failed route never leaves @DEFAULT_SOURCE@ stranded on an empty
            // null sink monitor. Snapshot the user's real default source first.
            if let Ok(out) = crate::discovery_and_os::pactl_command()
                .arg("get-default-source")
                .output()
            {
                if out.status.success() {
                    let prev = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !prev.is_empty() && prev != "AudioShare_Ultra.monitor" {
                        *PREV_DEFAULT_SOURCE
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = Some(prev);
                    }
                }
            }
            let _ = crate::discovery_and_os::pactl_command()
                .args(["set-default-source", "AudioShare_Ultra.monitor"])
                .output();
            if let Ok(mut routed) = ROUTED_SINK_INPUTS.lock() {
                if !routed.contains(&app.id) {
                    routed.push(app.id);
                }
            }
            Ok(format!(
                "Routed '{}' (PID {}) -> AudioShare_Ultra",
                app.name, app.pid
            ))
        } else {
            // Previous isolated apps were already returned to @DEFAULT_SINK@ above;
            // restore @DEFAULT_SOURCE@ so the host does not capture an empty null sink.
            let _ = restore_all_apps_to_default_sink_locked();
            Err("pactl move-sink-input returned non-zero".into())
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        let target_pid = validate_windows_isolation_pid(app.pid)?;
        #[cfg(target_os = "windows")]
        {
            // HostEngine captures only this process tree via native Win10/11
            // WASAPI Process Loopback without muting any other application or
            // touching the PC's default playback device.
            WINDOWS_TARGET_CAPTURE_PID.store(
                target_pid,
                std::sync::atomic::Ordering::Release,
            );
        }
        Ok(format!(
            "WASAPI Process Loopback locked to '{}' (PID {})",
            app.name, target_pid
        ))
    }
}

/// Restores all isolated applications back to the default system speaker/sink
pub fn restore_all_apps_to_default_sink() -> String {
    #[cfg(target_os = "linux")]
    {
        let _op_guard = LINUX_APP_ROUTE_OP_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        restore_all_apps_to_default_sink_locked()
    }
    #[cfg(not(target_os = "linux"))]
    {
        #[cfg(target_os = "windows")]
        {
            WINDOWS_TARGET_CAPTURE_PID.store(0, std::sync::atomic::Ordering::Release);
        }
        "Restored: Capturing Full System Audio (All Applications)".into()
    }
}

#[cfg(target_os = "linux")]
fn restore_all_apps_to_default_sink_locked() -> String {
    {
        // Restore only what this host moved, plus any live input still parked
        // on AudioShare_Ultra (e.g. after a host restart lost the in-memory
        // record). Applications on their own output are left untouched.
        let to_restore =
            take_routed_sink_inputs_merged_with(|| sink_inputs_on_sink("AudioShare_Ultra"));
        let (_, fallback_sink) = resolve_non_virtual_fallback_sink();
        let restore_target = fallback_sink.unwrap_or_else(|| "@DEFAULT_SINK@".to_string());
        for id in &to_restore {
            let _ = crate::discovery_and_os::pactl_command()
                .args(["move-sink-input", &id.to_string(), &restore_target])
                .output();
        }
        let prev_source = PREV_DEFAULT_SOURCE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // Always restore `@DEFAULT_SOURCE@` to the previously snapshotted real
        // microphone if it is still pointing at `AudioShare_Ultra.monitor`, even
        // if the isolated app already exited (`to_restore.is_empty()`).
        let current_source_out = crate::discovery_and_os::pactl_command()
            .arg("get-default-source")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
        let mut clear_prev_source = false;
        if let Some(current_source) = current_source_out {
            if current_source == "AudioShare_Ultra.monitor" {
                if let Some(prev) =
                    prev_source.filter(|s| !s.is_empty() && s != "AudioShare_Ultra.monitor")
                {
                    if crate::discovery_and_os::pactl_command()
                        .args(["set-default-source", &prev])
                        .output()
                        .map(|o| o.status.success())
                        .unwrap_or(false)
                    {
                        clear_prev_source = true;
                    }
                } else if let Ok(out) = crate::discovery_and_os::pactl_command()
                    .arg("get-default-sink")
                    .output()
                {
                    let sink = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !sink.is_empty()
                        && sink != "AudioShare_Ultra"
                        && crate::discovery_and_os::pactl_command()
                            .args(["set-default-source", &format!("{}.monitor", sink)])
                            .output()
                            .map(|o| o.status.success())
                            .unwrap_or(false)
                    {
                        clear_prev_source = true;
                    }
                }
            } else {
                clear_prev_source = true;
            }
        }
        if clear_prev_source {
            *PREV_DEFAULT_SOURCE
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
        }
        if let Some(module_id) = take_created_sink_module_id() {
            let _ = crate::discovery_and_os::pactl_command()
                .args(["unload-module", &module_id])
                .output();
        }
        "Restored: Capturing Full System Audio (All Applications)".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_list_active_audio_apps_runs_without_panic() {
        let _ = list_active_audio_apps();
    }

    #[test]
    fn test_restore_all_apps_to_default_sink_runs_without_panic() {
        let res = restore_all_apps_to_default_sink();
        assert!(res.contains("Restored: Capturing Full System Audio"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_parse_linux_sink_inputs_skips_self_pid() {
        let pactl_out = "\
Sink Input #11
\tProperties:
\t\tapplication.name = \"AudioShare Ultra\"
\t\tapplication.process.id = \"4242\"
Sink Input #12
\tProperties:
\t\tapplication.name = \"Firefox\"
\t\tapplication.process.id = \"9001\"
Sink Input #13
\tProperties:
\t\tapplication.name = \"System Effect\"
";
        let apps = parse_linux_sink_inputs(pactl_out, 4242);
        assert_eq!(
            apps,
            vec![
                AudioAppEntry {
                    id: 12,
                    pid: 9001,
                    name: "Firefox".into(),
                },
                AudioAppEntry {
                    id: 13,
                    pid: 0,
                    name: "System Effect".into(),
                },
            ]
        );
    }

    #[test]
    fn test_clear_windows_target_capture_pid_if_matches_cas() {
        // Exercise the exact CAS helper on an isolated AtomicU32 so parallel
        // `HostEngine::stop()` calls in unrelated tests cannot race on the
        // process-global `WINDOWS_TARGET_CAPTURE_PID` static.
        let slot = std::sync::atomic::AtomicU32::new(2000);

        // Switching App A (1000) -> App B (2000): App A's late exit must NOT clear 2000.
        assert!(!clear_atomic_pid_if_matches(&slot, 1000));
        assert_eq!(slot.load(std::sync::atomic::Ordering::SeqCst), 2000);

        // Zero expected PID is never treated as a match (neither on isolated nor global wrapper).
        assert!(!clear_atomic_pid_if_matches(&slot, 0));
        assert!(!clear_windows_target_capture_pid_if_matches(0));
        assert_eq!(slot.load(std::sync::atomic::Ordering::SeqCst), 2000);

        // Matching PID (2000) clears atomically to 0 and returns true once.
        assert!(clear_atomic_pid_if_matches(&slot, 2000));
        assert_eq!(slot.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(!clear_atomic_pid_if_matches(&slot, 2000));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_linux_app_route_op_lock_blocks_concurrent_restore() {
        let guard = LINUX_APP_ROUTE_OP_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let finished_t = std::sync::Arc::clone(&finished);
        let handle = std::thread::spawn(move || {
            let _ = restore_all_apps_to_default_sink();
            finished_t.store(true, std::sync::atomic::Ordering::Release);
        });
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(
            !finished.load(std::sync::atomic::Ordering::Acquire),
            "restore_all_apps_to_default_sink must wait for LINUX_APP_ROUTE_OP_LOCK"
        );
        drop(guard);
        handle.join().unwrap();
        assert!(finished.load(std::sync::atomic::Ordering::Acquire));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_bug01_select_non_virtual_fallback_sink_refuses_audioshare_ultra() {
        let short_sinks = "42	AudioShare_Ultra	PipeWire	float32le 2ch 48000Hz	RUNNING
43	AudioShare_Phone_Mic_Sink	PipeWire	float32le 2ch 48000Hz	IDLE
51	alsa_output.pci-0000_00_1f.3.analog-stereo	PipeWire	s32le 2ch 48000Hz	SUSPENDED
52	alsa_output.usb-DAC-00.analog-stereo	PipeWire	s32le 2ch 48000Hz	RUNNING
";
        // When @DEFAULT_SINK@ is already a real physical sink, keep it.
        assert_eq!(
            select_non_virtual_fallback_sink(
                Some("alsa_output.pci-0000_00_1f.3.analog-stereo"),
                short_sinks
            ),
            Some("alsa_output.pci-0000_00_1f.3.analog-stereo".to_string())
        );

        // When @DEFAULT_SINK@ is AudioShare_Ultra, refuse it and pick the active physical sink.
        assert_eq!(
            select_non_virtual_fallback_sink(Some("AudioShare_Ultra"), short_sinks),
            Some("alsa_output.usb-DAC-00.analog-stereo".to_string())
        );

        // When ONLY virtual sinks exist and @DEFAULT_SINK@ is AudioShare_Ultra, return None (refuse).
        let virtual_only = "42	AudioShare_Ultra	PipeWire	float32le 2ch 48000Hz	RUNNING
43	AudioShare_Phone_Mic_Sink	PipeWire	float32le 2ch 48000Hz	IDLE
";
        assert_eq!(
            select_non_virtual_fallback_sink(Some("AudioShare_Ultra"), virtual_only),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_bug01_seed_prev_default_source_ignores_virtual_monitor_and_preserves_existing() {
        let _op_guard = LINUX_APP_ROUTE_OP_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *PREV_DEFAULT_SOURCE
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;

        // Virtual monitor must never be stored as the user's real default source.
        seed_prev_default_source_if_empty("AudioShare_Ultra.monitor");
        assert_eq!(
            *PREV_DEFAULT_SOURCE.lock().unwrap_or_else(|e| e.into_inner()),
            None
        );

        // Real hardware mic is seeded when empty.
        seed_prev_default_source_if_empty("alsa_input.usb-Mic.mono-fallback");
        assert_eq!(
            *PREV_DEFAULT_SOURCE.lock().unwrap_or_else(|e| e.into_inner()),
            Some("alsa_input.usb-Mic.mono-fallback".to_string())
        );

        // Existing snapshot is not overwritten by a second seed call.
        seed_prev_default_source_if_empty("alsa_input.pci-other");
        assert_eq!(
            *PREV_DEFAULT_SOURCE.lock().unwrap_or_else(|e| e.into_inner()),
            Some("alsa_input.usb-Mic.mono-fallback".to_string())
        );

        // Clean up global static after test.
        *PREV_DEFAULT_SOURCE
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_host_bug5_routed_sink_inputs_lock_dropped_before_live_query() {
        let _op_guard = LINUX_APP_ROUTE_OP_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        {
            let mut routed = ROUTED_SINK_INPUTS
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *routed = vec![101, 102];
        }
        let merged = take_routed_sink_inputs_merged_with(|| {
            // ROUTED_SINK_INPUTS must already be unlocked while external pactl I/O runs.
            assert!(
                ROUTED_SINK_INPUTS.try_lock().is_ok(),
                "ROUTED_SINK_INPUTS must not be held during live sink-input query"
            );
            assert!(!has_isolated_linux_apps());
            vec![102, 103]
        });
        assert_eq!(merged, vec![101, 102, 103]);
    }
}
