use crate::{
    Options,
    gpu::{Output, cpu_seconds, memory_sample},
    model::{HEIGHT, Pointer, Shared, WIDTH},
    openvr::Overlay,
};
use anyhow::Result;
use gpui::*;
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use tauri::Manager;

struct Panel {
    shared: Arc<Shared>,
    image: Arc<RenderImage>,
}
fn hitbox(shared: Arc<Shared>, id: &'static str) -> impl IntoElement {
    canvas(
        move |bounds, _, _| {
            shared.metrics.lock().unwrap().hitboxes.insert(
                id.into(),
                [
                    bounds.origin.x.into(),
                    bounds.origin.y.into(),
                    bounds.size.width.into(),
                    bounds.size.height.into(),
                ],
            );
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}
impl Panel {
    fn button(
        &self,
        cx: &mut Context<Self>,
        id: &'static str,
        label: &str,
        active: bool,
        allowed: bool,
    ) -> AnyElement {
        div()
            .id(id)
            .relative()
            .w_full()
            .h(px(56.))
            .px_4()
            .flex()
            .items_center()
            .rounded(px(7.))
            .bg(rgb(if active { 0x3e444d } else { 0x292c32 }))
            .text_color(rgb(if allowed { 0xf0f0f0 } else { 0x777b83 }))
            .child(label.to_string())
            .child(hitbox(self.shared.clone(), id))
            .on_click(cx.listener(move |this, _, _, cx| {
                if allowed {
                    if let Err(error) = this.shared.command(id, 0.) {
                        this.shared.error(error);
                    }
                    cx.notify();
                }
            }))
            .into_any_element()
    }
    fn gain(&self, x: f32, cx: &mut Context<Self>) {
        let rect = {
            self.shared
                .metrics
                .lock()
                .unwrap()
                .hitboxes
                .get("gain")
                .copied()
        };
        if let Some([left, _, width, _]) = rect {
            let value = ((-60. + ((x - left) / width).clamp(0., 1.) * 60.) * 10.).round() / 10.;
            if !self.shared.metrics.lock().unwrap().recording {
                if let Err(error) = self.shared.command("gain", value) {
                    self.shared.error(error);
                }
                cx.notify();
            }
        }
    }
}
impl Render for Panel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let m = self.shared.metrics.lock().unwrap().clone();
        let t = m.preview_frames as f32 / 30.;
        let level = (0.15 + 0.65 * (t * 2.).sin().abs()).clamp(0., 1.);
        let meter = |name: &str, value: f32| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().w(px(50.)).child(name.to_string()))
                .child(
                    div()
                        .w(px(380.))
                        .h(px(12.))
                        .bg(rgb(0x303238))
                        .child(div().w(px(380. * value)).h_full().bg(rgb(0x919caa))),
                )
        };
        div()
            .font_family("Yu Gothic UI")
            .text_size(px(23.))
            .text_color(rgb(0xe7e8eb))
            .bg(rgb(0x17191e))
            .w(px(WIDTH))
            .h(px(HEIGHT))
            .p(px(24.))
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(
                div()
                    .h(px(44.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("VSM · SteamVR")
                    .child(
                        div()
                            .text_size(px(18.))
                            .text_color(rgb(0x9da2ac))
                            .child("GPUI接続検証 · 実録音はしません"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(px(24.))
                    .child(
                        div()
                            .w(px(960.))
                            .flex()
                            .flex_col()
                            .gap(px(16.))
                            .child(img(self.image.clone()).w(px(960.)).h(px(540.)))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(24.))
                                    .child(
                                        div()
                                            .w(px(456.))
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child("入力")
                                            .child(meter("MIC", level)),
                                    )
                                    .child(
                                        div()
                                            .w(px(456.))
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child("出力")
                                            .child(meter("L", level * 0.83))
                                            .child(meter("R", level * 0.62)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w(px(248.))
                            .flex()
                            .flex_col()
                            .gap(px(12.))
                            .child(self.button(
                                cx,
                                "mode",
                                if m.video {
                                    "動画収録"
                                } else {
                                    "音声収録"
                                },
                                m.video,
                                !m.recording,
                            ))
                            .child(self.button(
                                cx,
                                "input",
                                if m.input {
                                    "入力を無効にする"
                                } else {
                                    "入力を有効にする"
                                },
                                m.input,
                                !m.recording,
                            ))
                            .child(self.button(
                                cx,
                                "record",
                                if m.recording {
                                    "停止"
                                } else {
                                    "収録を開始"
                                },
                                m.recording,
                                m.input,
                            ))
                            .child(div().mt_2().child("出力ゲイン"))
                            .child(
                                div()
                                    .id("gain")
                                    .relative()
                                    .h(px(56.))
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .rounded(px(7.))
                                    .bg(rgb(0x292c32))
                                    .child(
                                        div()
                                            .absolute()
                                            .bottom(px(7.))
                                            .left(px(8.))
                                            .h(px(3.))
                                            .w(px(232. * (m.gain_db + 60.) / 60.))
                                            .bg(rgb(0x919caa)),
                                    )
                                    .child(div().px_4().child(format!("{:.1} dB", m.gain_db)))
                                    .child(hitbox(self.shared.clone(), "gain"))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                            this.gain(event.position.x.into(), cx)
                                        }),
                                    )
                                    .on_mouse_move(cx.listener(
                                        |this, event: &MouseMoveEvent, _, cx| {
                                            if event.dragging() {
                                                this.gain(event.position.x.into(), cx)
                                            }
                                        },
                                    ))
                                    .on_scroll_wheel(cx.listener(
                                        |this, event: &ScrollWheelEvent, _, cx| {
                                            let old = this.shared.metrics.lock().unwrap().gain_db;
                                            let d = match event.delta {
                                                ScrollDelta::Lines(p) => p.y,
                                                ScrollDelta::Pixels(p) => f32::from(p.y) / 24.,
                                            };
                                            if !this.shared.metrics.lock().unwrap().recording {
                                                let _ = this
                                                    .shared
                                                    .command("gain", (old + d).clamp(-60., 0.));
                                                cx.notify();
                                            }
                                        },
                                    )),
                            )
                            .child(self.button(
                                cx,
                                "monitor",
                                if m.monitor {
                                    "モニター ON"
                                } else {
                                    "モニター OFF"
                                },
                                m.monitor,
                                m.input,
                            ))
                            .child(div().mt_2().text_size(px(19.)).child(if m.recording {
                                "模擬収録中"
                            } else if m.input {
                                "入力待機中"
                            } else {
                                "入力は無効"
                            }))
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .text_color(rgb(0xa3a8b2))
                                    .child(format!(
                                        "{} frames · {:.1}s",
                                        m.frames, m.elapsed_seconds
                                    )),
                            ),
                    ),
            )
    }
}
fn preview(frame: u64) -> Arc<RenderImage> {
    let width = 960u32;
    let height = 540u32;
    let mut bytes = vec![0; (width * height * 4) as usize];
    let bar = (frame * 7 % width as u64) as u32;
    for y in 0..height {
        for x in 0..width {
            let i = ((y * width + x) * 4) as usize;
            let grid = x % 120 < 2 || y % 90 < 2;
            let active = x.abs_diff(bar) < 12;
            bytes[i] = if active {
                150
            } else if grid {
                64
            } else {
                32
            };
            bytes[i + 1] = if active {
                170
            } else if grid {
                69
            } else {
                35
            };
            bytes[i + 2] = if active {
                185
            } else if grid {
                75
            } else {
                38
            };
            bytes[i + 3] = 255;
        }
    }
    Arc::new(RenderImage::new([image::Frame::new(
        image::RgbaImage::from_raw(width, height, bytes).unwrap(),
    )]))
}
fn dispatch(window: &mut Window, cx: &mut App, event: Pointer, pressed: &mut bool) {
    let position = point(px(event.x), px(event.y));
    let e = match event.kind.as_str() {
        "down" => {
            *pressed = true;
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                click_count: 1,
                first_mouse: false,
                ..Default::default()
            })
        }
        "up" => {
            *pressed = false;
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                click_count: 1,
                ..Default::default()
            })
        }
        "scroll" => PlatformInput::ScrollWheel(ScrollWheelEvent {
            position,
            delta: ScrollDelta::Lines(point(0., event.delta)),
            ..Default::default()
        }),
        _ => PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button: pressed.then_some(MouseButton::Left),
            ..Default::default()
        }),
    };
    window.dispatch_event(e, cx);
}
pub fn run(shared: Arc<Shared>, options: Options, app: tauri::AppHandle) -> Result<()> {
    shared.metrics.lock().unwrap().gpui_thread = format!("{:?}", std::thread::current().id());
    let platform = gpui_windows::WindowsPlatform::new(false)?;
    let output = Rc::new(RefCell::new(Output::new(
        shared.clone(),
        Overlay::new(options.overlay, shared.clone()),
        options.snapshot_path.clone(),
    )));
    let sink = output.clone();
    gpui_windows::overlay_probe::set_sink(Some(Box::new(move |device, context, texture| {
        let result = sink.borrow_mut().submit(device, context, texture);
        if let Err(error) = &result {
            sink.borrow().shared.error(format!("{error:#}"));
        }
        result
    })));
    Application::with_platform(Rc::new(platform)).run(move |cx: &mut App| {
        let panel = cx.new(|_| Panel {
            shared: shared.clone(),
            image: preview(0),
        });
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: point(px(0.), px(0.)),
                    size: size(px(WIDTH), px(HEIGHT)),
                })),
                show: options.gpui_visible,
                focus: false,
                titlebar: None,
                is_resizable: false,
                ..Default::default()
            },
            |_, _| panel.clone(),
        );
        let window = match opened {
            Ok(window) => window,
            Err(error) => {
                shared.error(format!("{error:#}"));
                cx.quit();
                app.exit(1);
                return;
            }
        };
        cx.spawn(async move |cx| {
            let mut pressed = false;
            let mut last_memory = Instant::now();
            let mut snapshot_taken = false;
            let mut auto = crate::self_test::Scenario::new(options.self_test);
            let mut last_cpu = cpu_seconds().unwrap_or(0.);
            let mut last_cpu_at = Instant::now();
            let mut next_frame = Instant::now();
            loop {
                let now = Instant::now();
                if now < next_frame {
                    cx.background_executor().timer(next_frame - now).await;
                }
                next_frame += Duration::from_nanos(33_333_333);
                if next_frame < Instant::now() {
                    next_frame = Instant::now();
                }
                let quit = shared.stopping()
                    || (options.seconds > 0.
                        && shared.started.elapsed().as_secs_f64() >= options.seconds);
                if quit {
                    let _ = cx.update(|cx| cx.quit());
                    break;
                }
                if let Err(error) = auto.step(&shared, &app) {
                    shared.error(format!("{error:#}"));
                    let _ = cx.update(|cx| cx.quit());
                    break;
                }
                let events = output.borrow_mut().overlay.tick();
                for event in events {
                    if let Err(e) = shared.enqueue(event) {
                        shared.error(e);
                    }
                }
                let render = shared.metrics.lock().unwrap().frames == 0
                    || options.soak
                    || !options.overlay
                    || output.borrow().overlay.visible();
                if !render {
                    if pressed {
                        let _ = cx.update(|cx| {
                            cx.update_window(window.into(), |_, w, cx| {
                                dispatch(
                                    w,
                                    cx,
                                    Pointer {
                                        kind: "up".into(),
                                        x: 0.,
                                        y: 0.,
                                        delta: 0.,
                                        received: Instant::now(),
                                    },
                                    &mut pressed,
                                )
                            })
                        });
                    }
                    shared.pointers.lock().unwrap().clear();
                    shared.metrics.lock().unwrap().elapsed_seconds =
                        shared.started.elapsed().as_secs_f64();
                    cx.background_executor()
                        .timer(Duration::from_millis(200))
                        .await;
                    continue;
                }
                let started = Instant::now();
                let events: Vec<_> = shared.pointers.lock().unwrap().drain(..).collect();
                let result = cx.update(|cx| {
                    for event in events {
                        let ms = event.received.elapsed().as_secs_f64() * 1000.;
                        {
                            let mut m = shared.metrics.lock().unwrap();
                            if m.pointer_latency_ms.len() < 4096 {
                                m.pointer_latency_ms.push(ms);
                            }
                        }
                        cx.update_window(window.into(), |_, w, cx| {
                            dispatch(w, cx, event, &mut pressed)
                        })?;
                    }
                    let frame = {
                        let mut m = shared.metrics.lock().unwrap();
                        m.preview_frames += 1;
                        m.preview_frames
                    };
                    let old = panel.update(cx, |v, cx| {
                        let old = std::mem::replace(&mut v.image, preview(frame));
                        cx.notify();
                        old
                    });
                    cx.drop_image(old, None);
                    cx.update_window(window.into(), |_, w, cx| {
                        shared.metrics.lock().unwrap().scale_factor = w.scale_factor();
                        w.present_overlay_frame(cx)
                    })?;
                    Ok::<_, anyhow::Error>(())
                });
                if let Err(error) = result {
                    shared.error(format!("{error:#}"));
                    break;
                }
                let minimized = app
                    .get_webview_window("main")
                    .and_then(|w| w.is_minimized().ok())
                    .unwrap_or(false);
                let mut m = shared.metrics.lock().unwrap();
                if minimized {
                    m.host_minimized_frames += 1;
                }
                if m.frame_time_ms.len() < 32768 {
                    m.frame_time_ms
                        .push(started.elapsed().as_secs_f64() * 1000.);
                }
                m.elapsed_seconds = shared.started.elapsed().as_secs_f64();
                if !options.gpui_visible {
                    m.hidden_frames += 1;
                }
                if last_memory.elapsed() >= Duration::from_secs(5) {
                    if let Ok(bytes) = memory_sample() {
                        let t = m.elapsed_seconds as u64;
                        if m.memory_samples.len() >= 720 {
                            m.memory_samples.remove(0);
                        }
                        m.memory_samples.push([t, bytes]);
                    }
                    if let Ok(cpu) = cpu_seconds() {
                        let elapsed = last_cpu_at.elapsed().as_secs_f64();
                        let cores = std::thread::available_parallelism()
                            .map(|n| n.get())
                            .unwrap_or(1) as f64;
                        let t = m.elapsed_seconds;
                        if m.cpu_samples.len() >= 720 {
                            m.cpu_samples.remove(0);
                        }
                        m.cpu_samples
                            .push([t, (cpu - last_cpu) / elapsed / cores * 100.]);
                        last_cpu = cpu;
                        last_cpu_at = Instant::now();
                    }
                    last_memory = Instant::now();
                }
                if options.snapshot_after > 0
                    && m.frames >= options.snapshot_after
                    && !snapshot_taken
                {
                    shared.snapshot.store(true, Ordering::Relaxed);
                    snapshot_taken = true;
                }
            }
            gpui_windows::overlay_probe::set_sink(None);
            shared.metrics.lock().unwrap().finished = true;
            app.exit(0);
        })
        .detach();
    });
    gpui_windows::overlay_probe::set_sink(None);
    Ok(())
}
