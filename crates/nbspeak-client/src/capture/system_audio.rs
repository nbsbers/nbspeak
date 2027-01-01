//! Windows WASAPI 进程级 loopback 系统声音采集（排除 nbspeak 自身进程树）。
//!
//! 使用 `ActivateAudioInterfaceAsync` + `AUDIOCLIENT_ACTIVATION_PARAMS`
//! （`AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`，
//! `PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE`，目标 PID 为当前进程）。
//! 仅支持 Windows 10 2004（build 19041）及以上；任何激活/初始化失败都返回
//! `"系统音频不可用"`，绝不降级为整机 loopback。
//!
//! 输出固定为 48 kHz 立体声 16-bit PCM，按 20ms（960 帧/声道，共 1920 个 i16）分块；
//! 无输出时自动补 [`SILENCE_FRAME`]。纯函数 [`PcmConverter`] /
//! [`convert_to_48k_stereo_i16`] 支持 f32/i16 任意采样率与声道的重采样/映射。

use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::audio::resample::Resampler;

use super::lifecycle::{CaptureLifecycle, ThreadedHandle};

/// 输出采样率。
pub const SYSTEM_AUDIO_SAMPLE_RATE: u32 = 48_000;
/// 输出声道数。
pub const SYSTEM_AUDIO_CHANNELS: u16 = 2;
/// 输出帧时长（毫秒）。
pub const SYSTEM_AUDIO_FRAME_MS: u32 = 20;
/// 每声道每帧采样数（20ms @ 48kHz）。
pub const SYSTEM_AUDIO_FRAME_SAMPLES: usize = 960;
/// 每帧交错 i16 样本总数（960 帧 × 2 声道）。
pub const SYSTEM_AUDIO_FRAME_I16_LEN: usize =
    SYSTEM_AUDIO_FRAME_SAMPLES * SYSTEM_AUDIO_CHANNELS as usize;

/// 一帧 20ms 静音数据（48 kHz 立体声 i16）。
pub const SILENCE_FRAME: [i16; SYSTEM_AUDIO_FRAME_I16_LEN] =
    [0i16; SYSTEM_AUDIO_FRAME_I16_LEN];

/// 可用错误消息（与设计约定一致）。
pub const SYSTEM_AUDIO_UNAVAILABLE: &str = "系统音频不可用";

/// 生成一帧静音数据。
pub fn silence_frame() -> Vec<i16> {
    SILENCE_FRAME.to_vec()
}

/// 输入 PCM 样本编码。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleEncoding {
    /// 16-bit little-endian signed PCM。
    I16,
    /// 32-bit little-endian IEEE float。
    F32,
}

/// PCM 格式描述。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub encoding: SampleEncoding,
}

/// 目标采集格式：48 kHz / 2 声道 / i16。
pub const TARGET_FORMAT: PcmFormat = PcmFormat {
    sample_rate: SYSTEM_AUDIO_SAMPLE_RATE,
    channels: SYSTEM_AUDIO_CHANNELS,
    encoding: SampleEncoding::I16,
};

/// 纯格式协商：返回固定的 48 kHz 立体声 i16 目标格式。
pub fn negotiate_output_format() -> PcmFormat {
    TARGET_FORMAT
}

/// 从候选格式中选择 48 kHz 立体声 i16（不存在则返回 `None`）。
pub fn choose_capture_format(supported: &[PcmFormat]) -> Option<PcmFormat> {
    supported
        .iter()
        .copied()
        .find(|format| *format == TARGET_FORMAT)
}

/// Windows build 是否支持进程级排除 loopback（Win10 2004 / 19041 及以上）。
pub fn build_supports_process_loopback(build: u32) -> bool {
    build >= 19_041
}

/// 当前系统是否支持进程级排除 loopback 系统声音采集。
pub fn system_audio_supported() -> bool {
    #[cfg(windows)]
    {
        imp::windows_build_number()
            .map(build_supports_process_loopback)
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn f32_to_i16(sample: f32) -> i16 {
    if !sample.is_finite() {
        return 0;
    }
    (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

/// 流式 PCM 转换器：任意输入格式（i16/f32、任意率/声道）→ 48 kHz 立体声 i16。
pub struct PcmConverter {
    format: PcmFormat,
    left: Resampler,
    right: Resampler,
}

impl PcmConverter {
    /// 创建转换器；采样率/声道为 0 时回退到安全值并在输出中截断无效数据。
    pub fn new(format: PcmFormat) -> Self {
        let in_rate = format.sample_rate.max(1);
        Self {
            format,
            left: Resampler::new(in_rate, SYSTEM_AUDIO_SAMPLE_RATE),
            right: Resampler::new(in_rate, SYSTEM_AUDIO_SAMPLE_RATE),
        }
    }

    /// 输入格式。
    pub fn format(&self) -> PcmFormat {
        self.format
    }

    fn decode_interleaved(&self, input: &[u8]) -> Vec<f32> {
        let channels = self.format.channels as usize;
        if channels == 0 {
            return Vec::new();
        }
        let sample_bytes = match self.format.encoding {
            SampleEncoding::I16 => 2usize,
            SampleEncoding::F32 => 4usize,
        };
        let frame_bytes = match channels.checked_mul(sample_bytes) {
            Some(value) if value > 0 => value,
            _ => return Vec::new(),
        };
        let frames = input.len() / frame_bytes;
        let mut out = Vec::with_capacity(frames);
        for frame in input.chunks_exact(frame_bytes) {
            let first = decode_sample(frame, self.format.encoding);
            let second = if channels == 1 {
                first
            } else {
                decode_sample(&frame[sample_bytes..sample_bytes * 2], self.format.encoding)
            };
            out.push(first);
            out.push(second);
        }
        out
    }

    /// 处理一段输入字节，返回 48 kHz 立体声交错 i16 输出。
    pub fn process(&mut self, input: &[u8]) -> Vec<i16> {
        let interleaved = self.decode_interleaved(input);
        if interleaved.is_empty() {
            return Vec::new();
        }
        let mut left_in = Vec::with_capacity(interleaved.len() / 2);
        let mut right_in = Vec::with_capacity(interleaved.len() / 2);
        let mut it = interleaved.chunks_exact(2);
        for pair in &mut it {
            left_in.push(pair[0]);
            right_in.push(pair[1]);
        }
        let mut left_out = Vec::new();
        let mut right_out = Vec::new();
        self.left.process_into(&left_in, &mut left_out);
        self.right.process_into(&right_in, &mut right_out);
        let frames = left_out.len().min(right_out.len());
        let mut out = Vec::with_capacity(frames * 2);
        for index in 0..frames {
            out.push(f32_to_i16(left_out[index]));
            out.push(f32_to_i16(right_out[index]));
        }
        out
    }
}

fn decode_sample(bytes: &[u8], encoding: SampleEncoding) -> f32 {
    match encoding {
        SampleEncoding::I16 => match bytes {
            [low, high, ..] => f32::from(i16::from_le_bytes([*low, *high])) / 32768.0,
            _ => 0.0,
        },
        SampleEncoding::F32 => match bytes {
            [a, b, c, d, ..] => f32::from_le_bytes([*a, *b, *c, *d]),
            _ => 0.0,
        },
    }
}

/// 一次性转换任意输入 PCM 字节为 48 kHz 立体声 i16。
pub fn convert_to_48k_stereo_i16(input: &[u8], format: PcmFormat) -> Vec<i16> {
    let mut converter = PcmConverter::new(format);
    converter.process(input)
}

/// 一帧系统声音数据（48 kHz 立体声 i16）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemAudioChunk {
    /// 交错 i16 样本（L,R,L,R...）。
    pub samples: Vec<i16>,
    /// 采样率（固定 48000）。
    pub sample_rate: u32,
    /// 声道数（固定 2）。
    pub channels: u16,
    /// 单调时间戳（微秒）。
    pub timestamp_us: u64,
}

impl SystemAudioChunk {
    /// 每声道帧数。
    pub fn frames(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.samples.len() / usize::from(self.channels)
        }
    }

    /// 是否全为静音。
    pub fn is_silent(&self) -> bool {
        self.samples.iter().all(|sample| *sample == 0)
    }
}

/// 系统声音采集停止句柄。
pub struct SystemAudioCaptureHandle {
    inner: ThreadedHandle,
}

impl SystemAudioCaptureHandle {
    /// 停止采集并 join 线程。可重复调用。
    pub fn stop(&self) {
        self.inner.stop();
    }

    /// 是否仍在运行。
    pub fn is_running(&self) -> bool {
        self.inner.is_running()
    }

    /// 最近一次错误状态。
    pub fn last_error(&self) -> Option<String> {
        self.inner.last_error()
    }

    /// 已交付的音频块数量。
    pub fn chunks_delivered(&self) -> u64 {
        self.inner.counter()
    }
}

impl Drop for SystemAudioCaptureHandle {
    fn drop(&mut self) {
        self.inner.stop();
    }
}

/// 兼容别名。
pub type AudioCaptureHandle = SystemAudioCaptureHandle;

/// 启动系统声音采集（排除当前进程树）。失败或不支持时返回 `"系统音频不可用"`。
pub fn start_system_audio(
    sink: impl FnMut(SystemAudioChunk) + Send + 'static,
) -> Result<SystemAudioCaptureHandle, String> {
    if !system_audio_supported() {
        return Err(SYSTEM_AUDIO_UNAVAILABLE.to_string());
    }
    let lifecycle = CaptureLifecycle::new();
    let (setup_tx, setup_rx) = mpsc::sync_channel(1);
    let worker_lifecycle = Arc::clone(&lifecycle);
    let handle = thread::Builder::new()
        .name("nbspeak-system-audio".into())
        .spawn(move || {
            imp::audio_worker(Box::new(sink), worker_lifecycle, setup_tx);
        })
        .map_err(|_| SYSTEM_AUDIO_UNAVAILABLE.to_string())?;
    lifecycle.register_thread(handle);

    match setup_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(SystemAudioCaptureHandle {
            inner: ThreadedHandle::new(lifecycle),
        }),
        Ok(Err(_)) => {
            lifecycle.stop();
            Err(SYSTEM_AUDIO_UNAVAILABLE.to_string())
        }
        Err(_) => {
            lifecycle.stop();
            Err(SYSTEM_AUDIO_UNAVAILABLE.to_string())
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub(super) fn windows_build_number() -> Option<u32> {
        None
    }

    pub(super) fn audio_worker(
        _sink: Box<dyn FnMut(SystemAudioChunk) + Send>,
        _lifecycle: Arc<CaptureLifecycle>,
        setup_tx: mpsc::SyncSender<Result<(), String>>,
    ) {
        let _ = setup_tx.send(Err(SYSTEM_AUDIO_UNAVAILABLE.to_string()));
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::time::Instant;

    use windows::core::{
        imp, Interface, PCWSTR, PROPVARIANT, GUID, HRESULT, IUnknown,
    };
    use windows::Win32::Media::Audio::{
        ActivateAudioInterfaceAsync, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK, AUDIOCLIENT_ACTIVATION_PARAMS,
        AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
        WAVEFORMATEX, WAVE_FORMAT_PCM,
    };
    use windows::Win32::Media::Audio::{
        IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
        IAudioCaptureClient, IAudioClient,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    use windows::Win32::System::Threading::GetCurrentProcessId;

    const AUDIO_BUFFER_DURATION_100NS: i64 = 2_000_000; // 200 ms
    const MAX_ACCUMULATED_I16: usize = SYSTEM_AUDIO_FRAME_I16_LEN * 10;
    const HANDLER_IID: GUID = GUID::from_u128(0x41d949ab_9862_444a_80f6_c261334da5eb);
    const AGILE_OBJECT_IID: GUID = GUID::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);
    const VIRTUAL_DEVICE_PROCESS_LOOPBACK: &str = "VAD\\Process_Loopback";
    const VT_BLOB: u16 = 65;
    const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002_u32 as i32);
    const E_POINTER: HRESULT = HRESULT(0x8000_4003_u32 as i32);
    const E_FAIL: HRESULT = HRESULT(0x8000_4005_u32 as i32);
    const RPC_E_CHANGED_MODE: HRESULT = HRESULT(0x8001_0106_u32 as i32);

    #[repr(C)]
    struct OsVersionInfoW {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform_id: u32,
        csd_version: [u16; 128],
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfoW) -> i32;
    }

    pub(super) fn windows_build_number() -> Option<u32> {
        let mut info = OsVersionInfoW {
            size: size_of::<OsVersionInfoW>() as u32,
            major: 0,
            minor: 0,
            build: 0,
            platform_id: 0,
            csd_version: [0; 128],
        };
        let status = unsafe { RtlGetVersion(&mut info) };
        if status == 0 {
            Some(info.build)
        } else {
            None
        }
    }

    struct ComGuard {
        needs_uninit: bool,
    }

    impl ComGuard {
        fn mta() -> Result<Self, String> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr.0 == 0 || hr.0 == 1 {
                Ok(Self { needs_uninit: true })
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self {
                    needs_uninit: false,
                })
            } else {
                Err(SYSTEM_AUDIO_UNAVAILABLE.to_string())
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.needs_uninit {
                unsafe { CoUninitialize() };
            }
        }
    }

    struct ActivationOutcome {
        hr: HRESULT,
        interface: Option<IUnknown>,
    }

    #[repr(C)]
    struct ActivationHandler {
        _vtbl: *const ActivationHandlerVtbl,
        refs: AtomicU32,
        outcome: Mutex<Option<ActivationOutcome>>,
        condvar: Condvar,
    }

    #[repr(C)]
    #[allow(non_snake_case)]
    struct ActivationHandlerVtbl {
        QueryInterface: unsafe extern "system" fn(
            *mut c_void,
            *const GUID,
            *mut *mut c_void,
        ) -> HRESULT,
        AddRef: unsafe extern "system" fn(*mut c_void) -> u32,
        Release: unsafe extern "system" fn(*mut c_void) -> u32,
        ActivateCompleted:
            unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    }

    unsafe extern "system" fn handler_query_interface(
        this: *mut c_void,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT {
        if iid.is_null() || out.is_null() {
            return E_POINTER;
        }
        let iid = unsafe { *iid };
        let unknown_iid = <IUnknown as Interface>::IID;
        if iid == unknown_iid || iid == HANDLER_IID || iid == AGILE_OBJECT_IID {
            if this.is_null() {
                return E_POINTER;
            }
            unsafe { handler_add_ref(this) };
            unsafe { *out = this };
            HRESULT(0)
        } else {
            unsafe { *out = ptr::null_mut() };
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn handler_add_ref(this: *mut c_void) -> u32 {
        if this.is_null() {
            return 0;
        }
        let handler = unsafe { &*(this as *const ActivationHandler) };
        handler.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn handler_release(this: *mut c_void) -> u32 {
        if this.is_null() {
            return 0;
        }
        let handler = unsafe { &*(this as *const ActivationHandler) };
        loop {
            let current = handler.refs.load(Ordering::Acquire);
            if current == 0 {
                return 0;
            }
            if handler
                .refs
                .compare_exchange(current, current - 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                if current == 1 {
                    unsafe { drop(Box::from_raw(this as *mut ActivationHandler)) };
                    return 0;
                }
                return current - 1;
            }
        }
    }

    unsafe extern "system" fn handler_activate_completed(
        this: *mut c_void,
        operation: *mut c_void,
    ) -> HRESULT {
        if this.is_null() {
            return E_POINTER;
        }
        let handler = unsafe { &*(this as *const ActivationHandler) };
        let outcome = if operation.is_null() {
            ActivationOutcome {
                hr: E_FAIL,
                interface: None,
            }
        } else {
            let raw = operation;
            match unsafe {
                IActivateAudioInterfaceAsyncOperation::from_raw_borrowed(&raw)
            } {
                Some(op) => {
                    let mut activate_hr = HRESULT(0);
                    let mut activated: Option<IUnknown> = None;
                    match unsafe {
                        op.GetActivateResult(&mut activate_hr, &mut activated)
                    } {
                        Ok(()) => ActivationOutcome {
                            hr: activate_hr,
                            interface: activated,
                        },
                        Err(err) => ActivationOutcome {
                            hr: err.code(),
                            interface: None,
                        },
                    }
                }
                None => ActivationOutcome {
                    hr: E_FAIL,
                    interface: None,
                },
            }
        };
        {
            let mut slot = handler.outcome.lock().unwrap_or_else(|e| e.into_inner());
            *slot = Some(outcome);
        }
        handler.condvar.notify_all();
        HRESULT(0)
    }

    static HANDLER_VTABLE: ActivationHandlerVtbl = ActivationHandlerVtbl {
        QueryInterface: handler_query_interface,
        AddRef: handler_add_ref,
        Release: handler_release,
        ActivateCompleted: handler_activate_completed,
    };

    fn wide_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn activate_process_loopback() -> Result<IAudioClient, String> {
        let pid = unsafe { GetCurrentProcessId() };
        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        let raw_pv = imp::PROPVARIANT {
            Anonymous: imp::PROPVARIANT_0 {
                Anonymous: imp::PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: imp::PROPVARIANT_0_0_0 {
                        blob: imp::BLOB {
                            cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                            pBlobData: (&raw mut params).cast::<u8>(),
                        },
                    },
                },
            },
        };
        let pv_ptr = (&raw const raw_pv).cast::<PROPVARIANT>();

        let handler_ptr = Box::into_raw(Box::new(ActivationHandler {
            _vtbl: &HANDLER_VTABLE,
            refs: AtomicU32::new(1),
            outcome: Mutex::new(None),
            condvar: Condvar::new(),
        })) as *mut c_void;

        let wide_device = wide_null(VIRTUAL_DEVICE_PROCESS_LOOPBACK);
        let borrowed = unsafe {
            IActivateAudioInterfaceCompletionHandler::from_raw_borrowed(&handler_ptr)
        }
        .ok_or_else(|| {
            unsafe { handler_release(handler_ptr) };
            SYSTEM_AUDIO_UNAVAILABLE.to_string()
        })?;

        let activation = unsafe {
            ActivateAudioInterfaceAsync(
                PCWSTR::from_raw(wide_device.as_ptr()),
                &<IAudioClient as Interface>::IID,
                Some(pv_ptr),
                borrowed,
            )
        };
        if let Err(_err) = activation {
            unsafe { handler_release(handler_ptr) };
            return Err(SYSTEM_AUDIO_UNAVAILABLE.to_string());
        }

        let outcome = {
            let handler = unsafe { &*(handler_ptr as *const ActivationHandler) };
            let mut slot = handler.outcome.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(outcome) = slot.take() {
                    break Some(outcome);
                }
                let (guard, wait) = handler
                    .condvar
                    .wait_timeout(slot, Duration::from_secs(5))
                    .unwrap_or_else(|e| e.into_inner());
                slot = guard;
                if wait.timed_out() && slot.is_none() {
                    break None;
                }
            }
        };

        let Some(outcome) = outcome else {
            // 超时后不释放初始引用：避免异步激活稍后回调时访问已释放内存（极小且罕见的泄漏）。
            return Err(SYSTEM_AUDIO_UNAVAILABLE.to_string());
        };
        unsafe { handler_release(handler_ptr) };

        if outcome.hr.0 < 0 {
            return Err(SYSTEM_AUDIO_UNAVAILABLE.to_string());
        }
        let unknown = outcome
            .interface
            .ok_or_else(|| SYSTEM_AUDIO_UNAVAILABLE.to_string())?;
        let client: IAudioClient = unknown
            .cast()
            .map_err(|_| SYSTEM_AUDIO_UNAVAILABLE.to_string())?;
        Ok(client)
    }

    fn create_capture_client() -> Result<(IAudioClient, IAudioCaptureClient), String> {
        let audio_client = activate_process_loopback()?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: SYSTEM_AUDIO_CHANNELS,
            nSamplesPerSec: SYSTEM_AUDIO_SAMPLE_RATE,
            nAvgBytesPerSec: SYSTEM_AUDIO_SAMPLE_RATE * 4,
            nBlockAlign: (SYSTEM_AUDIO_CHANNELS * 2) as u16,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        unsafe {
            audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                AUDIO_BUFFER_DURATION_100NS,
                0,
                &format,
                None,
            )
        }
        .map_err(|_| SYSTEM_AUDIO_UNAVAILABLE.to_string())?;
        let capture_client: IAudioCaptureClient = unsafe { audio_client.GetService() }
            .map_err(|_| SYSTEM_AUDIO_UNAVAILABLE.to_string())?;
        Ok((audio_client, capture_client))
    }

    pub(super) fn audio_worker(
        mut sink: Box<dyn FnMut(SystemAudioChunk) + Send>,
        lifecycle: Arc<CaptureLifecycle>,
        setup_tx: mpsc::SyncSender<Result<(), String>>,
    ) {
        let _com = match ComGuard::mta() {
            Ok(guard) => guard,
            Err(_) => {
                let _ = setup_tx.send(Err(SYSTEM_AUDIO_UNAVAILABLE.to_string()));
                return;
            }
        };
        let (audio_client, capture_client) = match create_capture_client() {
            Ok(clients) => clients,
            Err(_) => {
                let _ = setup_tx.send(Err(SYSTEM_AUDIO_UNAVAILABLE.to_string()));
                return;
            }
        };
        if unsafe { audio_client.Start() }.is_err() {
            let _ = setup_tx.send(Err(SYSTEM_AUDIO_UNAVAILABLE.to_string()));
            return;
        }
        if setup_tx.send(Ok(())).is_err() {
            let _ = unsafe { audio_client.Stop() };
            return;
        }

        let stop = lifecycle.stop_flag();
        let started = Instant::now();
        let mut accumulator: Vec<i16> = Vec::new();
        let mut next_silence_deadline = started + Duration::from_millis(20);
        while !stop.load(Ordering::Acquire) {
            // 排空所有可用 WASAPI 数据包。
            loop {
                let packet_frames = match unsafe { capture_client.GetNextPacketSize() } {
                    Ok(frames) => frames,
                    Err(_) => {
                        lifecycle.set_error(SYSTEM_AUDIO_UNAVAILABLE.to_string());
                        let _ = unsafe { audio_client.Stop() };
                        return;
                    }
                };
                if packet_frames == 0 {
                    break;
                }
                let mut data: *mut u8 = ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                if unsafe {
                    capture_client.GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                }
                .is_err()
                {
                    lifecycle.set_error(SYSTEM_AUDIO_UNAVAILABLE.to_string());
                    let _ = unsafe { audio_client.Stop() };
                    return;
                }
                let samples = frames as usize * SYSTEM_AUDIO_CHANNELS as usize;
                let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                if silent || data.is_null() {
                    accumulator.extend(std::iter::repeat_n(0i16, samples));
                } else {
                    let bytes = unsafe {
                        std::slice::from_raw_parts(
                            data.cast_const(),
                            samples.saturating_mul(2),
                        )
                    };
                    for pair in bytes.chunks_exact(2) {
                        accumulator.push(i16::from_le_bytes([pair[0], pair[1]]));
                    }
                }
                let _ = unsafe { capture_client.ReleaseBuffer(frames) };
            }

            if accumulator.len() > MAX_ACCUMULATED_I16 {
                let excess = accumulator.len() - MAX_ACCUMULATED_I16;
                accumulator.drain(..excess);
            }

            let mut emitted_audio = false;
            while accumulator.len() >= SYSTEM_AUDIO_FRAME_I16_LEN {
                let frame: Vec<i16> = accumulator
                    .drain(..SYSTEM_AUDIO_FRAME_I16_LEN)
                    .collect();
                emit_chunk(&mut sink, &lifecycle, started, frame);
                emitted_audio = true;
            }
            if emitted_audio {
                next_silence_deadline = Instant::now() + Duration::from_millis(20);
            }

            let now = Instant::now();
            if now >= next_silence_deadline {
                let frame = silence_frame();
                emit_chunk(&mut sink, &lifecycle, started, frame);
                next_silence_deadline = now + Duration::from_millis(20);
            }

            thread::sleep(Duration::from_millis(5));
        }

        let _ = unsafe { audio_client.Stop() };
        drop(capture_client);
        drop(audio_client);
    }

    fn emit_chunk(
        sink: &mut Box<dyn FnMut(SystemAudioChunk) + Send>,
        lifecycle: &CaptureLifecycle,
        started: Instant,
        samples: Vec<i16>,
    ) {
        lifecycle.inc_counter(1);
        let timestamp_us = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
        sink(SystemAudioChunk {
            samples,
            sample_rate: SYSTEM_AUDIO_SAMPLE_RATE,
            channels: SYSTEM_AUDIO_CHANNELS,
            timestamp_us,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiate_format_is_48k_stereo_i16() {
        let format = negotiate_output_format();
        assert_eq!(format.sample_rate, 48_000);
        assert_eq!(format.channels, 2);
        assert_eq!(format.encoding, SampleEncoding::I16);
        assert_eq!(choose_capture_format(&[format]), Some(TARGET_FORMAT));
        assert_eq!(
            choose_capture_format(&[PcmFormat {
                sample_rate: 44_100,
                channels: 2,
                encoding: SampleEncoding::F32,
            }]),
            None
        );
    }

    #[test]
    fn build_version_gate_requires_19041() {
        assert!(!build_supports_process_loopback(19_040));
        assert!(build_supports_process_loopback(19_041));
        assert!(build_supports_process_loopback(22_621));
        assert!(!build_supports_process_loopback(0));
    }

    #[test]
    fn silence_frame_is_20ms_stereo_zero() {
        let frame = silence_frame();
        assert_eq!(frame.len(), 960 * 2);
        assert_eq!(frame.len(), SYSTEM_AUDIO_FRAME_I16_LEN);
        assert!(frame.iter().all(|sample| *sample == 0));
    }

    #[test]
    fn convert_i16_stereo_passthrough_values() {
        let input: Vec<i16> = vec![0, 0, 16384, -16384, 32767, -32768];
        let bytes: Vec<u8> = input
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let out = convert_to_48k_stereo_i16(&bytes, TARGET_FORMAT);
        assert_eq!(out.len(), input.len());
        assert_eq!(out[0], 0);
        assert_eq!(out[1], 0);
        assert!((i32::from(out[2]) - 16384).abs() <= 1);
        assert!((i32::from(out[3]) + 16384).abs() <= 1);
        assert!((i32::from(out[4]) - 32767).abs() <= 1);
        assert!((i32::from(out[5]) + 32767).abs() <= 1);
    }

    #[test]
    fn convert_f32_mono_duplicates_to_stereo() {
        let format = PcmFormat {
            sample_rate: 48_000,
            channels: 1,
            encoding: SampleEncoding::F32,
        };
        let input: Vec<f32> = vec![0.5, -0.5, 1.0, 0.0];
        let bytes: Vec<u8> = input
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let out = convert_to_48k_stereo_i16(&bytes, format);
        assert_eq!(out.len(), 8);
        assert_eq!(out[0], out[1]);
        assert_eq!(out[2], out[3]);
        assert!((i32::from(out[0]) - 16384).abs() <= 1);
        assert!((i32::from(out[2]) + 16384).abs() <= 1);
        assert_eq!(out[4], 32767);
        assert_eq!(out[6], 0);
    }

    #[test]
    fn convert_resamples_24k_to_48k() {
        let format = PcmFormat {
            sample_rate: 24_000,
            channels: 1,
            encoding: SampleEncoding::I16,
        };
        let input: Vec<i16> = vec![1000; 2400];
        let bytes: Vec<u8> = input
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let out = convert_to_48k_stereo_i16(&bytes, format);
        // 0.1s 输入约产出 0.1s * 48k = 4800 帧（立体声 9600 样本）
        let frames = out.len() / 2;
        assert!((frames as i64 - 4800).abs() <= 16, "frames={frames}");
        assert!(out.iter().all(|sample| (*sample - 1000).abs() <= 4));
    }

    #[test]
    fn convert_resamples_44100_to_48000_continuous() {
        let format = PcmFormat {
            sample_rate: 44_100,
            channels: 2,
            encoding: SampleEncoding::I16,
        };
        let frames = 44_100usize;
        let mut input = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let value = ((i as f32 * 0.05).sin() * 10000.0) as i16;
            input.push(value);
            input.push(value);
        }
        let bytes: Vec<u8> = input
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let mut converter = PcmConverter::new(format);
        let out = converter.process(&bytes);
        let out_frames = out.len() / 2;
        assert!(
            (out_frames as i64 - 48_000).abs() <= 32,
            "out_frames={out_frames}"
        );
    }

    #[test]
    fn converter_handles_chunked_and_invalid_input() {
        let format = PcmFormat {
            sample_rate: 48_000,
            channels: 2,
            encoding: SampleEncoding::I16,
        };
        let mut converter = PcmConverter::new(format);
        assert!(converter.process(&[]).is_empty());
        assert!(converter.process(&[1, 2, 3]).is_empty());
        let bytes: Vec<u8> = vec![100i16; 8]
            .into_iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let out = converter.process(&bytes);
        assert_eq!(out.len(), 8);
        assert!(out.iter().all(|sample| *sample == 100));
    }

    #[test]
    fn start_system_audio_smoke_skipped_when_heavy_tests_disabled() {
        if std::env::var_os("NBSPEAK_SKIP_HEAVY_TESTS").is_some() {
            println!("跳过真实系统声音采集冒烟测试（NBSPEAK_SKIP_HEAVY_TESTS）");
            return;
        }
        match start_system_audio(|_chunk| {}) {
            Ok(handle) => {
                handle.stop();
                handle.stop();
                assert!(!handle.is_running());
            }
            Err(error) => assert_eq!(error, SYSTEM_AUDIO_UNAVAILABLE),
        }
    }
}
