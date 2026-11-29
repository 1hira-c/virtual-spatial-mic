//! Linux audio I/O. Source and presentation timestamps use CLOCK_MONOTONIC.
use crate::{capture::CapturedPacket, clock};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    io::Read,
    process::{Command, Stdio},
    ptr::NonNull,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use vsm_core::processor::AudioPacket;

unsafe extern "C" {
    fn vsm_audio_open(
        target: *const c_char,
        stream: c_int,
        error: *mut c_char,
        size: usize,
    ) -> *mut c_void;
    fn vsm_audio_next(
        handle: *mut c_void,
        samples: *mut *const f32,
        frames: *mut u32,
        at: *mut i64,
        flags: *mut u32,
        error: *mut c_char,
        size: usize,
    ) -> c_int;
    fn vsm_audio_set_render(
        handle: *mut c_void,
        render: unsafe extern "C" fn(*mut c_void, *mut f32, u32, i64),
        data: *mut c_void,
    );
    fn vsm_audio_set_capture(
        handle: *mut c_void,
        callback: unsafe extern "C" fn(*mut c_void, *const f32, u32, i64),
        data: *mut c_void,
    );
    fn vsm_audio_close(handle: *mut c_void);
    fn vsm_audio_game_streams(handle: *mut c_void) -> u32;
    fn vsm_audio_game_ready(handle: *mut c_void) -> c_int;
    fn vsm_audio_game_clock_correction(handle: *mut c_void) -> u64;
    #[cfg(test)]
    fn vsm_audio_game_matches(
        media: *const c_char,
        binary: *const c_char,
        name: *const c_char,
        node: *const c_char,
        prefix: *const c_char,
    ) -> c_int;
}
// Values match enum audio_stream in native/audio.c.
#[repr(i32)]
enum StreamKind {
    Microphone = 0,
    Monitor = 1,
    LibraryPlayback = 2,
    GameCapture = 3,
}
fn error(bytes: &[c_char]) -> anyhow::Error {
    anyhow::anyhow!(
        unsafe { CStr::from_ptr(bytes.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    )
}
pub(crate) struct Connection(NonNull<c_void>);
pub(crate) struct Packet {
    pub samples: Vec<f32>,
    pub at: i64,
    pub flags: u32,
}
impl Connection {
    pub(crate) fn open_game(node_prefix: &str) -> Result<Self> {
        Self::open(node_prefix, StreamKind::GameCapture)
    }
    pub(crate) fn game_streams(&self) -> u32 {
        unsafe { vsm_audio_game_streams(self.0.as_ptr()) }
    }
    pub(crate) fn game_ready(&self) -> bool {
        unsafe { vsm_audio_game_ready(self.0.as_ptr()) != 0 }
    }
    pub(crate) fn game_clock_correction(&self) -> u64 {
        unsafe { vsm_audio_game_clock_correction(self.0.as_ptr()) }
    }
    /// The callback and its data must outlive this connection and must not
    /// unwind. Dispatch happens synchronously on this thread inside next().
    pub(crate) unsafe fn set_game_output(
        &self,
        callback: unsafe extern "C" fn(*mut c_void, *const f32, u32, i64),
        data: *mut c_void,
    ) {
        unsafe { vsm_audio_set_capture(self.0.as_ptr(), callback, data) };
    }
    fn open(target: &str, stream: StreamKind) -> Result<Self> {
        let target = CString::new(target)?;
        let mut message = [0; 512];
        let ptr = unsafe {
            vsm_audio_open(
                target.as_ptr(),
                stream as c_int,
                message.as_mut_ptr(),
                message.len(),
            )
        };
        Ok(Self(NonNull::new(ptr).ok_or_else(|| error(&message))?))
    }
    pub(crate) fn next(&mut self) -> Result<Option<Packet>> {
        let (mut samples, mut frames, mut at, mut flags) = (std::ptr::null(), 0, 0, 0);
        let mut message = [0; 512];
        let result = unsafe {
            vsm_audio_next(
                self.0.as_ptr(),
                &mut samples,
                &mut frames,
                &mut at,
                &mut flags,
                message.as_mut_ptr(),
                message.len(),
            )
        };
        if result < 0 {
            return Err(error(&message));
        }
        if result == 0 {
            return Ok(None);
        }
        ensure!(
            frames <= 48000 && !samples.is_null(),
            "Invalid native audio buffer"
        );
        let samples = unsafe { std::slice::from_raw_parts(samples, frames as usize * 2) }.to_vec();
        Ok(Some(Packet { samples, at, flags }))
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        unsafe { vsm_audio_close(self.0.as_ptr()) };
    }
}
pub(crate) enum Output<'a> {
    Monitor(&'a str),
    Library,
}
pub(crate) fn play(
    output: Output<'_>,
    cancel: &AtomicBool,
    render: impl FnMut(&mut [f32], i64),
) -> Result<()> {
    struct State<F> {
        render: F,
        panic: bool,
        last: Instant,
    }
    unsafe extern "C" fn callback<F: FnMut(&mut [f32], i64)>(
        data: *mut c_void,
        samples: *mut f32,
        frames: u32,
        at: i64,
    ) {
        let state = unsafe { &mut *data.cast::<State<F>>() };
        let samples = unsafe { std::slice::from_raw_parts_mut(samples, frames as usize * 2) };
        samples.fill(0.);
        state.last = Instant::now();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (state.render)(samples, at)))
            .is_err()
        {
            samples.fill(0.);
            state.panic = true;
        }
    }
    // Callback, data, and connection all live on this thread. Rendering and
    // requeueing happen inside process(), avoiding a lost graph cycle.
    fn run<F: FnMut(&mut [f32], i64)>(
        output: Output<'_>,
        cancel: &AtomicBool,
        render: F,
    ) -> Result<()> {
        let mut state = State {
            render,
            panic: false,
            last: Instant::now(),
        };
        let mut connection = match output {
            Output::Monitor(endpoint) => Connection::open(endpoint, StreamKind::Monitor)?,
            Output::Library => Connection::open("", StreamKind::LibraryPlayback)?,
        };
        unsafe {
            vsm_audio_set_render(
                connection.0.as_ptr(),
                callback::<F>,
                (&mut state as *mut State<F>).cast(),
            )
        };
        while !cancel.load(Ordering::Relaxed) {
            connection.next()?;
            ensure!(!state.panic, "PipeWire render callback panicked");
            ensure!(
                state.last.elapsed() < Duration::from_secs(3),
                "音声出力からの応答が3秒停止しました"
            );
        }
        Ok(())
    }
    run(output, cancel, render)
}
pub fn capture(
    endpoint: &str,
    origin: i64,
    seconds: f64,
    cancel: &AtomicBool,
    mut format: impl FnMut(Value) -> Result<()>,
    mut accept: impl FnMut(CapturedPacket) -> Result<()>,
) -> Result<Value> {
    ensure!(!endpoint.is_empty(), "マイクを選んでください");
    let mut connection = Connection::open(endpoint, StreamKind::Microphone)?;
    format(
        json!({"sample_rate_hz":48000,"channels":2,"container_bits":32,"valid_bits":32,
        "channel_mask":3,"file_sample_format":"float32","hardware_path_format":"pipewire_converted_f32_stereo","block_align":8}),
    )?;
    let mut first = 0;
    let mut last = Instant::now();
    while !cancel.load(Ordering::Relaxed) && (seconds == 0. || first < (seconds * 48000.) as u64) {
        let Some(packet) = connection.next()? else {
            ensure!(
                last.elapsed() < Duration::from_secs(3),
                "PipeWire入力からの応答が3秒停止しました"
            );
            continue;
        };
        last = Instant::now();
        let mut samples = packet.samples;
        if seconds > 0. {
            samples.truncate(
                (((seconds * 48000.) as u64).saturating_sub(first) as usize * 2).min(samples.len()),
            );
        }
        let frames = (samples.len() / 2) as u32;
        if frames == 0 {
            continue;
        }
        let qpc = if packet.flags & 4 != 0 {
            0
        } else {
            (packet.at / 100).max(0) as u64
        };
        accept(CapturedPacket {
            audio: AudioPacket {
                samples,
                frames,
                channels: 2,
                flags: packet.flags,
                device: first,
                file: first,
                time: packet.at - origin,
            },
            qpc_100ns: qpc,
            receive_ticks: clock::ticks(),
        })?;
        first += frames as u64;
    }
    Ok(
        json!({"status":"stopped","backend":"pipewire","acquired_frames":first,"qpc_frequency_hz":clock::frequency(),
        "stop_reason":if cancel.load(Ordering::Relaxed){"cancelled"}else{"duration_limit"}}),
    )
}

/// pw-dump supplies device names and the session manager's actual link graph.
/// Drain stdout concurrently and bound the child lifetime and response size.
pub(crate) fn graph() -> Result<Vec<Value>> {
    let mut child = Command::new("pw-dump")
        .arg("--no-colors")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("pw-dump is required for Linux device discovery")?;
    let stdout = child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(16 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "pw-dump failed");
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            anyhow::bail!("PipeWire discovery timed out");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let bytes = reader
        .join()
        .map_err(|_| anyhow::anyhow!("PipeWire discovery reader panicked"))??;
    ensure!(
        bytes.len() <= 16 * 1024 * 1024,
        "PipeWire graph exceeds discovery limit"
    );
    Ok(serde_json::from_slice(&bytes)?)
}
fn props(node: &Value) -> &Value {
    &node["info"]["props"]
}
fn is_node(node: &Value) -> bool {
    node["type"] == "PipeWire:Interface:Node"
}
fn vrchat(node: &Value) -> bool {
    let p = props(node);
    let binary = p["application.process.binary"]
        .as_str()
        .unwrap_or("")
        .rsplit('/')
        .next()
        .unwrap_or("");
    binary.eq_ignore_ascii_case("VRChat.exe")
        || p["application.name"] == "VRChat"
        || p["application.name"] == "VRChat.exe"
}
pub fn devices() -> Result<Value> {
    let graph = graph()?;
    let mut result = json!({"inputs":[],"outputs":[]});
    for node in graph.iter().filter(|node| is_node(node)) {
        let p = props(node);
        let class = p["media.class"].as_str().unwrap_or("");
        let key = if class.starts_with("Audio/Source") {
            "inputs"
        } else if class == "Audio/Sink" {
            "outputs"
        } else {
            continue;
        };
        let Some(name) = p["node.name"].as_str() else {
            continue;
        };
        let description = p["node.description"].as_str().unwrap_or(name);
        result[key].as_array_mut().unwrap().push(json!({"endpoint_id":name,"name":description,"default":false,"supported":true,
            "shared_mix_format":{"sample_rate_hz":48000,"channels":2,"file_sample_format":"float32","hardware_path_format":"pipewire_conversion"}}));
    }
    result["vrchat_microphone"] =
        vrchat_microphone_from_graph(&graph).unwrap_or_else(|e| json!({"error":format!("{e:#}")}));
    Ok(result)
}
pub fn vrchat_microphone() -> Result<Value> {
    vrchat_microphone_from_graph(&graph()?)
}
fn vrchat_microphone_from_graph(graph: &[Value]) -> Result<Value> {
    let capture: Vec<_> = graph
        .iter()
        .filter(|n| is_node(n) && props(n)["media.class"] == "Stream/Input/Audio" && vrchat(n))
        .collect();
    ensure!(
        capture.len() == 1,
        "VRChatの入力ストリームを一意に特定できません。マイクを手動で選んでください"
    );
    let id = &capture[0]["id"];
    let sources: std::collections::BTreeSet<_> = graph
        .iter()
        .filter(|n| n["type"] == "PipeWire:Interface:Link" && n["info"]["input-node-id"] == *id)
        .filter_map(|n| n["info"]["output-node-id"].as_u64())
        .collect();
    let devices: Vec<_> = graph
        .iter()
        .filter(|n| {
            is_node(n)
                && n["id"].as_u64().is_some_and(|id| sources.contains(&id))
                && props(n)["media.class"]
                    .as_str()
                    .is_some_and(|c| c.starts_with("Audio/Source"))
        })
        .collect();
    ensure!(
        devices.len() == 1,
        "VRChatが使用している入力デバイスを一意に特定できません。マイクを手動で選んでください"
    );
    Ok(
        json!({"endpoint_id":props(devices[0])["node.name"],"name":props(devices[0])["node.description"],"method":"pipewire_vrchat_link"}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    fn node(id: u64, class: &str, binary: &str) -> Value {
        json!({"type":"PipeWire:Interface:Node","id":id,"info":{"props":{"media.class":class,"application.process.binary":binary,"object.serial":id+100,"node.name":format!("node.{id}")}}})
    }
    #[test]
    fn game_capture_matches_every_vrchat_playback_stream_and_scopes_probes() {
        fn matches(media: &str, binary: &str, name: &str, node: &str, prefix: &str) -> bool {
            let args = [media, binary, name, node, prefix].map(|s| CString::new(s).unwrap());
            unsafe {
                vsm_audio_game_matches(
                    args[0].as_ptr(),
                    args[1].as_ptr(),
                    args[2].as_ptr(),
                    args[3].as_ptr(),
                    args[4].as_ptr(),
                ) != 0
            }
        }
        for name in ["VRChat", "VRChat.exe"] {
            assert!(matches(
                "Stream/Output/Audio",
                "wine64-preloader",
                name,
                "VRChat.exe",
                ""
            ));
        }
        assert!(matches(
            "Stream/Output/Audio",
            "/game/VRChat.exe",
            "",
            "",
            ""
        ));
        assert!(!matches(
            "Stream/Output/Audio",
            "music",
            "Music",
            "VRChat.exe",
            ""
        ));
        assert!(!matches(
            "Stream/Output/Video",
            "VRChat.exe",
            "VRChat",
            "",
            ""
        ));
        assert!(!matches("Audio/Sink", "VRChat.exe", "VRChat", "", ""));
        assert!(matches(
            "Stream/Output/Audio",
            "pw-cat",
            "VRChat",
            "test.game.2",
            "test.game."
        ));
        assert!(matches(
            "Stream/Output/Audio",
            "pw-cat",
            "VSM fixture",
            "test.game.2",
            "test.game."
        ));
        assert!(!matches(
            "Stream/Output/Audio",
            "pw-cat",
            "VRChat",
            "VRChat.exe",
            "test.game."
        ));
    }
    #[test]
    fn microphone_follows_actual_vrchat_links_and_rejects_ambiguity() {
        let source = node(1, "Audio/Source", "driver");
        let capture = node(2, "Stream/Input/Audio", "VRChat.exe");
        let link =
            json!({"type":"PipeWire:Interface:Link","info":{"output-node-id":1,"input-node-id":2}});
        assert!(vrchat_microphone_from_graph(&[source.clone(), capture.clone()]).is_err());
        let mut graph = vec![source, capture, link];
        assert_eq!(
            vrchat_microphone_from_graph(&graph).unwrap()["endpoint_id"],
            "node.1"
        );
        graph.push(node(3, "Audio/Source", "driver"));
        graph.push(
            json!({"type":"PipeWire:Interface:Link","info":{"output-node-id":3,"input-node-id":2}}),
        );
        assert!(vrchat_microphone_from_graph(&graph).is_err());
    }
}
