//! Per-process WASAPI loopback. Captures rendered VRChat audio, never a microphone.
use crate::{queue::Queue, vrchat_audio::VrchatProcess, wasapi::Com};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    mem::ManuallyDrop,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, E_NOINTERFACE, E_POINTER, E_UNEXPECTED, HANDLE, S_OK, WAIT_OBJECT_0,
            WAIT_TIMEOUT,
        },
        Media::Audio::*,
        System::{
            Com::{BLOB, IAgileObject, StructuredStorage::*},
            Threading::*,
            Variant::VT_BLOB,
        },
    },
    core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface},
};

pub type GameAudioOutput = Arc<dyn Fn(&[f32], i64) -> Result<()> + Send + Sync>;
const QUEUE_BYTES: usize = 48_000 * 2 * 4 * 2; // Two seconds, independent of the encoder queue.
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(5);
const JOIN_TIMEOUT: Duration = Duration::from_secs(1);

struct Packet {
    samples: Vec<f32>,
    qpc_ns: i64,
}
#[derive(Default)]
struct Shared {
    error: Mutex<Option<String>>,
    running: AtomicBool,
    pid: AtomicU32,
    frames: AtomicU64,
    discontinuities: AtomicU64,
}
impl Shared {
    fn fail(&self, error: String) {
        let mut first = self.error.lock().unwrap();
        if first.is_none() {
            *first = Some(error);
        }
        self.running.store(false, Ordering::Release);
    }
}

pub struct GameAudioCapture {
    cancel: Arc<AtomicBool>,
    shared: Arc<Shared>,
    queue: Arc<Queue<Packet>>,
    workers: Vec<JoinHandle<()>>,
}
impl GameAudioCapture {
    /// Opens only the exact, single running VRChat.exe process tree. Activation
    /// errors are returned synchronously; no microphone or file is opened.
    pub fn start(output: GameAudioOutput) -> Result<Self> {
        let cancel = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared::default());
        let queue = Arc::new(Queue::new(QUEUE_BYTES));
        let mut this = Self {
            cancel,
            shared,
            queue,
            workers: Vec::new(),
        };
        let (ready, wait_ready) = mpsc::sync_channel(1);
        let (cancel, shared, queue) =
            (this.cancel.clone(), this.shared.clone(), this.queue.clone());
        this.workers.push(
            thread::Builder::new()
                .name("vsm-game-output".into())
                .spawn(move || {
                    while !cancel.load(Ordering::Acquire) {
                        let Some(packet) = queue.pop(Duration::from_millis(50)) else {
                            if queue.drained() {
                                break;
                            }
                            continue;
                        };
                        if cancel.load(Ordering::Acquire) {
                            break;
                        }
                        let result = catch_unwind(AssertUnwindSafe(|| {
                            output(&packet.samples, packet.qpc_ns)
                        }));
                        let error = match result {
                            Ok(Ok(())) => None,
                            Ok(Err(e)) => {
                                Some(format!("VRChat音声の保存先へ送信できません: {e:#}"))
                            }
                            Err(_) => Some("VRChat音声の送信処理が異常終了しました".into()),
                        };
                        if let Some(error) = error {
                            shared.fail(error);
                            cancel.store(true, Ordering::Release);
                            queue.close();
                            break;
                        }
                    }
                })?,
        );
        let (cancel, shared, queue) =
            (this.cancel.clone(), this.shared.clone(), this.queue.clone());
        this.workers.push(
            thread::Builder::new()
                .name("vsm-game-capture".into())
                .spawn(move || {
                    let result = capture(&cancel, &shared, &queue, &ready);
                    if let Err(error) = result {
                        let error = format!("{error:#}");
                        let _ = ready.try_send(Err(error.clone()));
                        shared.fail(error);
                        cancel.store(true, Ordering::Release);
                    }
                    shared.running.store(false, Ordering::Release);
                    queue.close();
                })?,
        );
        match wait_ready.recv_timeout(ACTIVATION_TIMEOUT + Duration::from_secs(1)) {
            Ok(Ok(())) => Ok(this),
            Ok(Err(error)) => bail!(error),
            Err(error) => bail!("VRChat音声の取得開始を確認できません: {error}"),
        }
    }
    pub fn failed(&self) -> bool {
        self.shared.error.lock().unwrap().is_some()
    }
    pub fn status(&self) -> Value {
        let error = self.shared.error.lock().unwrap().clone();
        json!({"state":if error.is_some(){"failed"}else if self.shared.running.load(Ordering::Acquire){"running"}else{"stopped"},
            "pid":self.shared.pid.load(Ordering::Relaxed),"sample_rate_hz":48000,"channels":2,
            "captured_frames":self.shared.frames.load(Ordering::Relaxed),
            "discontinuities":self.shared.discontinuities.load(Ordering::Relaxed),
            "queued_bytes":self.queue.bytes(),"error":error})
    }
}
impl Drop for GameAudioCapture {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.queue.close();
        let deadline = Instant::now() + JOIN_TIMEOUT;
        while self.workers.iter().any(|worker| !worker.is_finished()) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        for worker in self.workers.drain(..) {
            if worker.is_finished() {
                let _ = worker.join();
            }
            // A caller's blocked output callback must not freeze the UI. Each
            // worker owns its Arcs; detached completion cannot access Self.
        }
    }
}

// Audio activation completes on MTA. All use and release of this client occur
// inside that same multithreaded COM apartment, never on the UI/STA thread.
struct ActivatedClient(IAudioClient);
unsafe impl Send for ActivatedClient {}

// Minimal COM completion handler avoids adding a windows-core direct dependency
// solely for the implement macro. IAgileObject marks this thread-safe handler.
#[repr(C)]
struct Completion {
    vtable: *const IActivateAudioInterfaceCompletionHandler_Vtbl,
    refs: AtomicU32,
    result: mpsc::Sender<std::result::Result<ActivatedClient, String>>,
    // Keep the activation blob alive even if the OS callback arrives late.
    _params: Box<AUDIOCLIENT_ACTIVATION_PARAMS>,
}
impl Completion {
    fn create(
        pid: u32,
        result: mpsc::Sender<std::result::Result<ActivatedClient, String>>,
    ) -> (
        IActivateAudioInterfaceCompletionHandler,
        *const AUDIOCLIENT_ACTIVATION_PARAMS,
    ) {
        let params = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        });
        let pointer = &*params as *const _;
        let callback = Box::new(Self {
            vtable: &COMPLETION_VTABLE,
            refs: AtomicU32::new(1),
            result,
            _params: params,
        });
        (
            unsafe {
                IActivateAudioInterfaceCompletionHandler::from_raw(Box::into_raw(callback).cast())
            },
            pointer,
        )
    }
}
unsafe extern "system" fn query(
    this: *mut core::ffi::c_void,
    iid: *const GUID,
    out: *mut *mut core::ffi::c_void,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    unsafe {
        *out = ptr::null_mut();
    }
    let iid = unsafe { &*iid };
    if *iid == IUnknown::IID
        || *iid == IAgileObject::IID
        || *iid == IActivateAudioInterfaceCompletionHandler::IID
    {
        unsafe {
            add_ref(this);
            *out = this;
        }
        S_OK
    } else {
        E_NOINTERFACE
    }
}
unsafe extern "system" fn add_ref(this: *mut core::ffi::c_void) -> u32 {
    unsafe { &*this.cast::<Completion>() }
        .refs
        .fetch_add(1, Ordering::Relaxed)
        + 1
}
unsafe extern "system" fn release(this: *mut core::ffi::c_void) -> u32 {
    let remaining = unsafe { &*this.cast::<Completion>() }
        .refs
        .fetch_sub(1, Ordering::AcqRel)
        - 1;
    if remaining == 0 {
        unsafe {
            drop(Box::from_raw(this.cast::<Completion>()));
        }
    }
    remaining
}
unsafe extern "system" fn completed(
    this: *mut core::ffi::c_void,
    operation: *mut core::ffi::c_void,
) -> HRESULT {
    let this = unsafe { &*this.cast::<Completion>() };
    let result = (|| -> Result<ActivatedClient> {
        ensure!(!operation.is_null(), "Missing audio activation operation");
        let operation = ManuallyDrop::new(unsafe {
            IActivateAudioInterfaceAsyncOperation::from_raw(operation)
        });
        let (mut result, mut interface) = (E_UNEXPECTED, None);
        unsafe {
            operation.GetActivateResult(&mut result, &mut interface)?;
        }
        result.ok().context(
            "Windowsのアプリ別音声取得を有効にできません（対応OSはWindows build 20348以降です）",
        )?;
        let client = interface
            .context("Missing activated audio client")?
            .cast::<IAudioClient>()?;
        Ok(ActivatedClient(client))
    })()
    .map_err(|error| format!("{error:#}"));
    let _ = this.result.send(result);
    S_OK
}
static COMPLETION_VTABLE: IActivateAudioInterfaceCompletionHandler_Vtbl =
    IActivateAudioInterfaceCompletionHandler_Vtbl {
        base__: IUnknown_Vtbl {
            QueryInterface: query,
            AddRef: add_ref,
            Release: release,
        },
        ActivateCompleted: completed,
    };

fn borrowed_activation_variant(
    params: *const AUDIOCLIENT_ACTIVATION_PARAMS,
) -> ManuallyDrop<PROPVARIANT> {
    ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: params.cast_mut().cast(),
                    },
                },
                ..Default::default()
            }),
        },
    })
}

struct Loopback {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: HANDLE,
    started: bool,
    _com: Com,
}
impl Loopback {
    fn open(pid: u32, cancel: &AtomicBool) -> Result<Self> {
        let com = Com::new()?;
        let (send, receive) = mpsc::channel();
        let (completion, params) = Completion::create(pid, send);
        // windows-rs PROPVARIANT drops with PropVariantClear. The blob belongs
        // to Completion, which retains it even after an activation timeout.
        let variant = borrowed_activation_variant(params);
        let _activation = unsafe {
            ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&*variant),
                &completion,
            )
        }
        .context("WindowsのVRChat音声取得を開始できません")?;
        let deadline = Instant::now() + ACTIVATION_TIMEOUT;
        let client = loop {
            ensure!(
                !cancel.load(Ordering::Acquire),
                "VRChat音声の取得開始を中止しました"
            );
            match receive.recv_timeout(Duration::from_millis(25)) {
                Ok(Ok(client)) => break client.0,
                Ok(Err(error)) => bail!(error),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    bail!("Windowsの音声取得開始通知が切断されました")
                }
                Err(mpsc::RecvTimeoutError::Timeout) => ensure!(
                    Instant::now() < deadline,
                    "WindowsのVRChat音声取得開始がタイムアウトしました"
                ),
            }
        };
        let format = WAVEFORMATEX {
            wFormatTag: 3,
            nChannels: 2,
            nSamplesPerSec: 48000,
            nAvgBytesPerSec: 384000,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                0,
                0,
                &format,
                None,
            )?;
        }
        let capture: IAudioCaptureClient = unsafe { client.GetService()? };
        let event = unsafe { CreateEventW(None, false, false, None)? };
        let mut this = Self {
            client,
            capture,
            event,
            started: false,
            _com: com,
        };
        unsafe {
            this.client.SetEventHandle(event)?;
            this.client.Start()?;
        }
        this.started = true;
        Ok(this)
    }
}
impl Drop for Loopback {
    fn drop(&mut self) {
        unsafe {
            if self.started {
                let _ = self.client.Stop();
            }
            let _ = CloseHandle(self.event);
        }
    }
}
fn capture(
    cancel: &AtomicBool,
    shared: &Shared,
    queue: &Queue<Packet>,
    ready: &mpsc::SyncSender<std::result::Result<(), String>>,
) -> Result<()> {
    let process = VrchatProcess::find()?;
    shared.pid.store(process.pid, Ordering::Relaxed);
    let loopback = Loopback::open(process.pid, cancel)?;
    process.ensure_running()?;
    shared.running.store(true, Ordering::Release);
    ready
        .send(Ok(()))
        .context("VRChat音声の取得開始が取り消されました")?;
    let mut last_process_check = Instant::now();
    let mut last_qpc = None;
    while !cancel.load(Ordering::Acquire) {
        if last_process_check.elapsed() >= Duration::from_millis(100) {
            process.ensure_running().context("録音対象のVRChatが終了しました。再起動した別のVRChatへ自動で切り替えることはできません")?;
            last_process_check = Instant::now();
        }
        let wait = unsafe { WaitForSingleObject(loopback.event, 50) };
        ensure!(
            wait == WAIT_OBJECT_0 || wait == WAIT_TIMEOUT,
            "VRChat音声の待機に失敗しました"
        );
        while !cancel.load(Ordering::Acquire)
            && unsafe { loopback.capture.GetNextPacketSize()? } > 0
        {
            let (mut data, mut frames, mut flags, mut device, mut qpc) =
                (ptr::null_mut(), 0, 0, 0, 0);
            unsafe {
                loopback.capture.GetBuffer(
                    &mut data,
                    &mut frames,
                    &mut flags,
                    Some(&mut device),
                    Some(&mut qpc),
                )?;
            }
            // AUDCLNT_S_BUFFER_EMPTY is a successful HRESULT; a late event
            // can therefore yield zero frames rather than a capture error.
            if frames == 0 {
                unsafe {
                    loopback.capture.ReleaseBuffer(0)?;
                }
                break;
            }
            let decoded = (|| -> Result<Packet> {
                ensure!(frames <= 48_000, "VRChat音声パケットが上限を超えています");
                let bytes = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    None
                } else {
                    ensure!(!data.is_null(), "VRChat音声のバッファがありません");
                    Some(unsafe { std::slice::from_raw_parts(data, frames as usize * 8) })
                };
                decode_packet(bytes, frames, flags, qpc)
            })();
            unsafe {
                loopback.capture.ReleaseBuffer(frames)?;
            }
            let packet = decoded?;
            ensure!(
                last_qpc.is_none_or(|previous| packet.qpc_ns > previous),
                "VRChat音声の時刻が逆行しました"
            );
            last_qpc = Some(packet.qpc_ns);
            if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                shared.discontinuities.fetch_add(1, Ordering::Relaxed);
            }
            shared.frames.fetch_add(frames as u64, Ordering::Relaxed);
            if let Err(error) = enqueue(queue, packet) {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                return Err(error);
            }
        }
    }
    Ok(())
}
fn enqueue(queue: &Queue<Packet>, packet: Packet) -> Result<()> {
    let bytes = packet.samples.len() * 4 + 64;
    ensure!(
        queue.push(packet, bytes, false),
        "VRChat音声の送信キューが上限に達しました"
    );
    Ok(())
}
fn decode_packet(bytes: Option<&[u8]>, frames: u32, flags: u32, qpc: u64) -> Result<Packet> {
    ensure!(
        (1..=48_000).contains(&frames),
        "VRChat音声パケットの長さが不正です"
    );
    ensure!(
        flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0
            && qpc > 0
            && qpc <= i64::MAX as u64 / 100,
        "VRChat音声の正確な時刻を取得できません"
    );
    let samples = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
        vec![0.; frames as usize * 2]
    } else {
        let bytes = bytes.context("VRChat音声バッファがありません")?;
        ensure!(
            bytes.len() == frames as usize * 8,
            "VRChat音声バッファの長さが不正です"
        );
        bytes
            .chunks_exact(4)
            .map(|sample| f32::from_le_bytes(sample.try_into().unwrap()))
            .collect()
    };
    Ok(Packet {
        samples,
        qpc_ns: qpc as i64 * 100,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn silent_packets_are_zero_stereo_and_keep_capture_qpc() {
        let packet =
            decode_packet(None, 480, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32, 123_456_789).unwrap();
        assert_eq!(packet.samples, vec![0.; 960]);
        assert_eq!(packet.qpc_ns, 12_345_678_900); // No microphone delivery/monitor offset.
    }
    #[test]
    fn float_stereo_and_discontinuity_are_not_spatialized_or_muted() {
        let bytes: Vec<u8> = [0.25f32, -0.5, 0.75, 1.]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        let packet = decode_packet(
            Some(&bytes),
            2,
            AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32,
            1,
        )
        .unwrap();
        assert_eq!(packet.samples, [0.25, -0.5, 0.75, 1.]);
        assert_eq!(packet.qpc_ns, 100);
    }
    #[test]
    fn invalid_time_and_packet_bounds_fail_instead_of_inventing_sync() {
        assert!(decode_packet(None, 0, 2, 1).is_err());
        assert!(decode_packet(None, 48_001, 2, 1).is_err());
        assert!(decode_packet(None, 1, 2, 0).is_err());
        assert!(decode_packet(None, 1, 6, 1).is_err());
        assert!(decode_packet(None, 1, 2, u64::MAX).is_err());
        assert!(decode_packet(Some(&[0; 4]), 1, 0, 1).is_err());
    }
    #[test]
    fn slow_output_has_bounded_queue_with_explicit_failure() {
        let queue = Queue::new(80);
        enqueue(
            &queue,
            Packet {
                samples: vec![0.; 4],
                qpc_ns: 1,
            },
        )
        .unwrap();
        assert!(
            enqueue(
                &queue,
                Packet {
                    samples: vec![0.; 4],
                    qpc_ns: 2
                }
            )
            .is_err()
        );
        assert_eq!(queue.bytes(), 80);
    }
    #[test]
    fn borrowed_variant_does_not_free_the_callbacks_activation_blob() {
        let (send, _receive) = mpsc::channel();
        let (callback, params) = Completion::create(1234, send);
        {
            let variant = borrowed_activation_variant(params);
            assert_eq!(unsafe { variant.Anonymous.Anonymous.vt }, VT_BLOB);
            assert_eq!(
                unsafe { variant.Anonymous.Anonymous.Anonymous.blob.pBlobData },
                params.cast_mut().cast()
            );
        }
        // A plain PROPVARIANT would PropVariantClear the borrowed allocation
        // above, corrupting this access and double-freeing on callback release.
        assert_eq!(
            unsafe { (*params).Anonymous.ProcessLoopbackParams.TargetProcessId },
            1234
        );
        drop(callback);
    }
    #[test]
    fn completion_is_agile_and_preserves_process_tree_activation_blob() {
        let (send, _receive) = mpsc::channel();
        let (callback, params) = Completion::create(1234, send);
        assert!(callback.cast::<IAgileObject>().is_ok());
        assert!(callback.cast::<IUnknown>().is_ok());
        assert_eq!(
            unsafe { (*params).ActivationType },
            AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK
        );
        assert_eq!(
            unsafe { (*params).Anonymous.ProcessLoopbackParams.TargetProcessId },
            1234
        );
        assert_eq!(
            unsafe {
                (*params)
                    .Anonymous
                    .ProcessLoopbackParams
                    .ProcessLoopbackMode
            },
            PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
        );
    }
}
