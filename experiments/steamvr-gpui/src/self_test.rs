//! Exercises the same GPUI hit-testing path used by OpenVR pointer events.
use crate::model::{Pointer, Shared};
use anyhow::{Context, Result, ensure};
use std::{sync::Arc, time::Instant};
use tauri::Manager;
pub struct Scenario {
    enabled: bool,
    stage: usize,
    next: u64,
    minimized_at: u64,
}
impl Scenario {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            stage: 0,
            next: 12,
            minimized_at: 0,
        }
    }
    fn check(shared: &Shared, name: &str, ok: bool) -> Result<()> {
        shared
            .metrics
            .lock()
            .unwrap()
            .assertions
            .push((name.into(), ok));
        ensure!(ok, "Self-test failed: {name}");
        Ok(())
    }
    fn click(shared: &Shared, id: &str) -> Result<()> {
        let [x, y, w, h] = shared
            .metrics
            .lock()
            .unwrap()
            .hitboxes
            .get(id)
            .copied()
            .context("Control hitbox not rendered")?;
        for kind in ["move", "down", "up"] {
            shared.enqueue(Pointer {
                kind: kind.into(),
                x: x + w / 2.,
                y: y + h / 2.,
                delta: 0.,
                received: Instant::now(),
            })?;
        }
        Ok(())
    }
    pub fn step(&mut self, shared: &Arc<Shared>, app: &tauri::AppHandle) -> Result<()> {
        if !self.enabled || self.stage > 9 {
            return Ok(());
        }
        let m = shared.metrics.lock().unwrap().clone();
        if m.frames < self.next {
            return Ok(());
        }
        match self.stage {
            0 => Self::click(shared, "input")?,
            1 => {
                Self::check(shared, "GPUI pointer enables input", m.input)?;
                Self::click(shared, "record")?;
            }
            2 => {
                Self::check(shared, "GPUI pointer starts mock recording", m.recording)?;
                Self::click(shared, "input")?;
                Self::click(shared, "mode")?;
                Self::click(shared, "gain")?;
            }
            3 => {
                Self::check(
                    shared,
                    "recording locks input mode and gain",
                    m.input && m.video && m.recording && m.gain_db == -18.,
                )?;
                Self::click(shared, "record")?;
            }
            4 => {
                Self::check(shared, "GPUI pointer stops mock recording", !m.recording)?;
                Self::click(shared, "mode")?;
            }
            5 => {
                Self::check(shared, "GPUI pointer switches audio and video", !m.video)?;
                let [x, y, w, h] = m.hitboxes["gain"];
                for (kind, fraction) in [("move", 0.2), ("down", 0.2), ("move", 0.85), ("up", 0.85)]
                {
                    shared.enqueue(Pointer {
                        kind: kind.into(),
                        x: x + w * fraction,
                        y: y + h / 2.,
                        delta: 0.,
                        received: Instant::now(),
                    })?;
                }
            }
            6 => {
                Self::check(
                    shared,
                    "GPUI slider drag sets gain",
                    (m.gain_db + 9.).abs() < 0.15,
                )?;
                Self::click(shared, "monitor")?;
            }
            7 => {
                Self::check(shared, "GPUI pointer toggles monitor", m.monitor)?;
                let [x, y, w, h] = m.hitboxes["gain"];
                shared.enqueue(Pointer {
                    kind: "scroll".into(),
                    x: x + w / 2.,
                    y: y + h / 2.,
                    delta: 1.,
                    received: Instant::now(),
                })?;
            }
            8 => {
                Self::check(
                    shared,
                    "GPUI scroll updates gain",
                    (m.gain_db + 8.).abs() < 0.15,
                )?;
                app.get_webview_window("main")
                    .context("Tauri host missing")?
                    .minimize()?;
                self.minimized_at = m.frames;
            }
            9 => {
                let minimized = app
                    .get_webview_window("main")
                    .context("Tauri host missing")?
                    .is_minimized()?;
                Self::check(
                    shared,
                    "hidden GPUI renders while Tauri is minimized",
                    minimized && m.frames >= self.minimized_at + 6 && m.hidden_frames > 0,
                )?;
                Self::check(
                    shared,
                    "Tauri WebView IPC stays responsive",
                    m.tauri_polls > 0,
                )?;
            }
            _ => return Ok(()),
        }
        self.stage += 1;
        self.next = m.frames + 8;
        Ok(())
    }
}
