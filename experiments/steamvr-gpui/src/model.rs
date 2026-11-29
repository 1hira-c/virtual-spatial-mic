use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

pub const WIDTH: f32 = 1280.;
pub const HEIGHT: f32 = 800.;
#[derive(Clone, Debug, Deserialize)]
pub struct Pointer {
    pub kind: String,
    pub x: f32,
    pub y: f32,
    #[serde(default)]
    pub delta: f32,
    #[serde(skip, default = "Instant::now")]
    pub received: Instant,
}
impl Pointer {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            matches!(self.kind.as_str(), "move" | "down" | "up" | "scroll"),
            "Unknown pointer event"
        );
        ensure!(
            self.x.is_finite() && self.y.is_finite() && self.delta.is_finite(),
            "Nonfinite pointer"
        );
        ensure!(
            (0. ..=WIDTH).contains(&self.x) && (0. ..=HEIGHT).contains(&self.y),
            "Pointer outside panel"
        );
        ensure!(self.delta.abs() <= 120., "Scroll out of bounds");
        Ok(())
    }
}
pub fn vr_coordinates(x: f32, y: f32, width: u32, height: u32) -> Result<(f32, f32)> {
    ensure!(
        x.is_finite() && y.is_finite() && width > 0 && height > 0,
        "Invalid overlay coordinates"
    );
    Ok((
        (x / width as f32 * WIDTH).clamp(0., WIDTH),
        ((height as f32 - y) / height as f32 * HEIGHT).clamp(0., HEIGHT),
    ))
}
#[derive(Clone, Serialize)]
pub struct Metrics {
    pub pid: u32,
    pub gpui_thread: String,
    pub tauri_polls: u64,
    pub frames: u64,
    pub preview_frames: u64,
    pub texture_size: [u32; 2],
    pub frame_time_ms: Vec<f64>,
    pub pointer_latency_ms: Vec<f64>,
    pub commands: BTreeMap<String, u64>,
    pub hitboxes: BTreeMap<String, [f32; 4]>,
    pub input: bool,
    pub recording: bool,
    pub video: bool,
    pub monitor: bool,
    pub gain_db: f32,
    pub overlay: String,
    pub reconnects: u64,
    pub submitted_textures: u64,
    pub gpu_copies: u64,
    pub cpu_readbacks: u64,
    pub hidden_frames: u64,
    pub host_minimized_frames: u64,
    pub scale_factor: f32,
    pub assertions: Vec<(String, bool)>,
    pub errors: Vec<String>,
    pub finished: bool,
    pub elapsed_seconds: f64,
    pub memory_samples: Vec<[u64; 2]>,
    pub cpu_samples: Vec<[f64; 2]>,
    pub snapshots: Vec<String>,
}
impl Default for Metrics {
    fn default() -> Self {
        Self {
            pid: std::process::id(),
            gpui_thread: String::new(),
            tauri_polls: 0,
            frames: 0,
            preview_frames: 0,
            texture_size: [0, 0],
            frame_time_ms: Vec::new(),
            pointer_latency_ms: Vec::new(),
            commands: BTreeMap::new(),
            hitboxes: BTreeMap::new(),
            input: false,
            recording: false,
            video: true,
            monitor: false,
            gain_db: -18.,
            overlay: "disabled".into(),
            reconnects: 0,
            submitted_textures: 0,
            gpu_copies: 0,
            cpu_readbacks: 0,
            hidden_frames: 0,
            host_minimized_frames: 0,
            scale_factor: 1.,
            assertions: Vec::new(),
            errors: Vec::new(),
            finished: false,
            elapsed_seconds: 0.,
            memory_samples: Vec::new(),
            cpu_samples: Vec::new(),
            snapshots: Vec::new(),
        }
    }
}
pub struct Shared {
    pub metrics: Mutex<Metrics>,
    pub pointers: Mutex<VecDeque<Pointer>>,
    pub stop: AtomicBool,
    pub snapshot: AtomicBool,
    pub reset_vr: AtomicBool,
    pub started: Instant,
}
impl Shared {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            metrics: Mutex::new(Metrics::default()),
            pointers: Mutex::new(VecDeque::new()),
            stop: AtomicBool::new(false),
            snapshot: AtomicBool::new(false),
            reset_vr: AtomicBool::new(false),
            started: Instant::now(),
        })
    }
    pub fn enqueue(&self, event: Pointer) -> Result<()> {
        event.validate()?;
        let mut queue = self.pointers.lock().unwrap();
        ensure!(queue.len() < 128, "Pointer queue full");
        queue.push_back(event);
        Ok(())
    }
    pub fn command(&self, name: &str, value: f32) -> Result<()> {
        let mut m = self.metrics.lock().unwrap();
        match name {
            "input" => {
                ensure!(!m.recording, "Stop the mock take first");
                m.input = !m.input;
                if !m.input {
                    m.monitor = false;
                }
            }
            "record" => {
                ensure!(m.input, "Enable mock input first");
                m.recording = !m.recording;
            }
            "mode" => {
                ensure!(!m.recording, "Stop the mock take first");
                m.video = !m.video;
            }
            "monitor" => {
                ensure!(m.input, "Enable mock input first");
                m.monitor = !m.monitor;
            }
            "gain" => {
                ensure!(!m.recording, "Gain locked during mock recording");
                ensure!(
                    value.is_finite() && (-60. ..=0.).contains(&value),
                    "Invalid gain"
                );
                m.gain_db = value;
            }
            _ => bail!("Unknown mock command"),
        }
        *m.commands.entry(name.into()).or_default() += 1;
        Ok(())
    }
    pub fn error(&self, error: impl ToString) {
        let mut m = self.metrics.lock().unwrap();
        if m.errors.len() < 32 {
            m.errors.push(error.to_string());
        }
    }
    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn coordinate_corners_and_scale() -> Result<()> {
        assert_eq!(vr_coordinates(0., 0., 2560, 1600)?, (0., 800.));
        assert_eq!(vr_coordinates(1280., 800., 2560, 1600)?, (640., 400.));
        assert_eq!(vr_coordinates(2560., 1600., 2560, 1600)?, (1280., 0.));
        assert!(vr_coordinates(f32::NAN, 0., 1280, 800).is_err());
        Ok(())
    }
    #[test]
    fn mock_controls_preserve_recording_locks() -> Result<()> {
        let s = Shared::new();
        assert!(s.command("record", 0.).is_err());
        s.command("input", 0.)?;
        s.command("gain", -9.)?;
        s.command("record", 0.)?;
        for name in ["input", "gain", "mode"] {
            assert!(s.command(name, 0.).is_err());
        }
        s.command("monitor", 0.)?;
        s.command("record", 0.)?;
        s.command("input", 0.)?;
        assert!(!s.metrics.lock().unwrap().recording);
        Ok(())
    }
    #[test]
    fn bounded_pointer_queue_rejects_invalid_input() -> Result<()> {
        let s = Shared::new();
        let p = Pointer {
            kind: "move".into(),
            x: 20.,
            y: 20.,
            delta: 0.,
            received: Instant::now(),
        };
        for _ in 0..128 {
            s.enqueue(p.clone())?;
        }
        assert!(s.enqueue(p.clone()).is_err());
        assert!(
            Pointer {
                x: f32::INFINITY,
                ..p
            }
            .validate()
            .is_err()
        );
        Ok(())
    }
}
