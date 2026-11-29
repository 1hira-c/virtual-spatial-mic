//! Fixed OpenVR C function-table boundary, Windows x64 only.
use crate::model::{Pointer, Shared, vr_coordinates};
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::{CString, c_char, c_void},
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        Graphics::{
            Direct3D11::ID3D11Texture2D,
            Dxgi::{CreateDXGIFactory1, IDXGIFactory1},
        },
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            LibraryLoader::{
                GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
                LoadLibraryExW,
            },
        },
    },
    core::{Interface, PCSTR, PCWSTR},
};
mod abi {
    include!("openvr_abi.rs");
}

#[repr(C)]
struct Texture {
    handle: *mut c_void,
    kind: i32,
    color_space: i32,
}
#[repr(C)]
struct Vec2 {
    v: [f32; 2],
}
#[repr(C, align(8))]
#[derive(Default)]
struct Event {
    kind: u32,
    device: u32,
    age: f32,
    pad: u32,
    data: [u64; 6],
}
struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_invalid() {
                let _ = FreeLibrary(self.0);
            }
        }
    }
}
impl Library {
    unsafe fn symbol<T: Copy>(&self, name: &'static [u8]) -> Result<T> {
        let f = unsafe { GetProcAddress(self.0, PCSTR(name.as_ptr())) }
            .context("OpenVR export unavailable")?;
        Ok(unsafe { std::mem::transmute_copy(&f) })
    }
}
struct Runtime {
    _library: Library,
    shutdown: unsafe extern "C" fn(),
    initialized: bool,
}
impl Drop for Runtime {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { (self.shutdown)() }
        }
    }
}
struct Session {
    _runtime: Runtime,
    table: *const usize,
    main: u64,
    thumbnail: u64,
    mouse: std::cell::Cell<(f32, f32)>,
}
impl Session {
    unsafe fn function<T: Copy>(&self, index: usize) -> T {
        unsafe { std::mem::transmute_copy(&*self.table.add(index)) }
    }
    fn connect(expected_luid: Option<(u32, i32)>) -> Result<Self> {
        let root = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA unavailable")?;
        let config: serde_json::Value = serde_json::from_slice(&std::fs::read(
            PathBuf::from(root).join("openvr/openvrpaths.vrpath"),
        )?)?;
        let runtime = config["runtime"][0]
            .as_str()
            .context("SteamVR runtime path missing")?;
        let dll = PathBuf::from(runtime)
            .join("bin/win64/openvr_api.dll")
            .canonicalize()?;
        let wide: Vec<u16> = dll.as_os_str().encode_wide().chain(Some(0)).collect();
        use std::os::windows::ffi::OsStrExt;
        let library = Library(unsafe {
            LoadLibraryExW(
                PCWSTR(wide.as_ptr()),
                None,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )?
        });
        let init: unsafe extern "C" fn(*mut i32, i32) -> u32 =
            unsafe { library.symbol(b"VR_InitInternal\0")? };
        let shutdown = unsafe { library.symbol(b"VR_ShutdownInternal\0")? };
        let get: unsafe extern "C" fn(*const c_char, *mut i32) -> *const usize =
            unsafe { library.symbol(b"VR_GetGenericInterface\0")? };
        let mut runtime = Runtime {
            _library: library,
            shutdown,
            initialized: false,
        };
        let mut error = 0;
        unsafe { init(&mut error, 2) };
        ensure!(error == 0, "OpenVR overlay initialization error {error}");
        runtime.initialized = true;
        let version = CString::new(concat!("FnTable:", "IVROverlay_028"))?;
        let table = unsafe { get(version.as_ptr(), &mut error) };
        ensure!(
            error == 0 && !table.is_null(),
            "OpenVR overlay interface unavailable: {error}"
        );

        // Resolve the runtime's physical adapter before handing it a D3D11 texture.
        // Cross-adapter copy is deliberately outside this feasibility probe.
        let system_version = CString::new("FnTable:IVRSystem_026")?;
        let system = unsafe { get(system_version.as_ptr(), &mut error) };
        ensure!(
            error == 0 && !system.is_null(),
            "OpenVR system interface unavailable: {error}"
        );
        let output_info: unsafe extern "system" fn(*mut i32) =
            unsafe { std::mem::transmute_copy(&*system.add(abi::GET_DXGI_OUTPUT_INFO)) };
        let mut adapter_index = -1;
        unsafe { output_info(&mut adapter_index) };
        ensure!(
            adapter_index >= 0,
            "SteamVR did not identify a DXGI adapter"
        );
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
        let adapter = unsafe { factory.EnumAdapters1(adapter_index as u32)? };
        let desc = unsafe { adapter.GetDesc1()? };
        if let Some(expected) = expected_luid {
            ensure!(
                expected == (desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart),
                "GPUI and SteamVR use different GPUs; cross-adapter rendering is not implemented"
            );
        }
        let mut s = Self {
            _runtime: runtime,
            table,
            main: 0,
            thumbnail: 0,
            mouse: std::cell::Cell::new((0., 0.)),
        };
        let create: unsafe extern "system" fn(
            *const c_char,
            *const c_char,
            *mut u64,
            *mut u64,
        ) -> i32 = unsafe { s.function(abi::CREATE_DASHBOARD_OVERLAY) };
        let key = CString::new("net.1hira.vsm.gpui-probe")?;
        let name = CString::new("VSM GPUI Probe")?;
        check(unsafe { create(key.as_ptr(), name.as_ptr(), &mut s.main, &mut s.thumbnail) })?;
        let width: unsafe extern "system" fn(u64, f32) -> i32 =
            unsafe { s.function(abi::SET_OVERLAY_WIDTH_IN_METERS) };
        check(unsafe { width(s.main, 1.5) })?;
        let input: unsafe extern "system" fn(u64, i32) -> i32 =
            unsafe { s.function(abi::SET_OVERLAY_INPUT_METHOD) };
        check(unsafe { input(s.main, 1) })?;
        let icon = vec![180u8; 64 * 64 * 4];
        let raw: unsafe extern "system" fn(u64, *const c_void, u32, u32, u32) -> i32 =
            unsafe { s.function(abi::SET_OVERLAY_RAW) };
        check(unsafe { raw(s.thumbnail, icon.as_ptr().cast(), 64, 64, 4) })?;
        Ok(s)
    }
    fn visible(&self) -> bool {
        let f: unsafe extern "system" fn(u64) -> bool =
            unsafe { self.function(abi::IS_OVERLAY_VISIBLE) };
        unsafe { f(self.main) }
    }
    fn submit(&self, texture: &ID3D11Texture2D, size: [u32; 2]) -> Result<()> {
        let scale: unsafe extern "system" fn(u64, *const Vec2) -> i32 =
            unsafe { self.function(abi::SET_OVERLAY_MOUSE_SCALE) };
        check(unsafe {
            scale(
                self.main,
                &Vec2 {
                    v: [size[0] as f32, size[1] as f32],
                },
            )
        })?;
        let set: unsafe extern "system" fn(u64, *const Texture) -> i32 =
            unsafe { self.function(abi::SET_OVERLAY_TEXTURE) };
        check(unsafe {
            set(
                self.main,
                &Texture {
                    handle: texture.as_raw(),
                    kind: 0,
                    color_space: 1,
                },
            )
        })
    }
    fn poll(&self, size: [u32; 2]) -> Result<Vec<Pointer>> {
        let poll: unsafe extern "system" fn(u64, *mut Event, u32) -> bool =
            unsafe { self.function(abi::POLL_NEXT_OVERLAY_EVENT) };
        let mut events = Vec::new();
        for _ in 0..128 {
            let mut event = Event::default();
            if !unsafe { poll(self.main, &mut event, std::mem::size_of::<Event>() as u32) } {
                break;
            }
            if event.kind == 700 {
                bail!("SteamVR is shutting down");
            }
            // Focus leaving the overlay must cancel a held drag without
            // activating the last hovered button. The header origin has no control.
            if event.kind == 304 {
                self.mouse.set((0., 0.));
                events.push(Pointer {
                    kind: "up".into(),
                    x: 0.,
                    y: 0.,
                    delta: 0.,
                    received: Instant::now(),
                });
                continue;
            }
            let bytes = unsafe { std::slice::from_raw_parts(event.data.as_ptr().cast::<u8>(), 48) };
            let x = f32::from_ne_bytes(bytes[0..4].try_into()?);
            let y = f32::from_ne_bytes(bytes[4..8].try_into()?);
            let kind = match event.kind {
                300 => "move",
                301 => "down",
                302 => "up",
                305 | 309 => "scroll",
                _ => continue,
            };
            if matches!(kind, "down" | "up") && u32::from_ne_bytes(bytes[8..12].try_into()?) != 1 {
                continue;
            }
            let delta = if kind == "scroll" {
                y.clamp(-120., 120.)
            } else {
                0.
            };
            let (x, y) = if kind == "scroll" {
                self.mouse.get()
            } else {
                vr_coordinates(x, y, size[0], size[1])?
            };
            self.mouse.set((x, y));
            events.push(Pointer {
                kind: kind.into(),
                x,
                y,
                delta,
                received: Instant::now(),
            });
        }
        Ok(events)
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let destroy: unsafe extern "system" fn(u64) -> i32 =
            unsafe { self.function(abi::DESTROY_OVERLAY) };
        unsafe {
            if self.main != 0 {
                destroy(self.main);
            }
            if self.thumbnail != 0 {
                destroy(self.thumbnail);
            }
        }
    }
}
fn check(error: i32) -> Result<()> {
    ensure!(error == 0, "OpenVR overlay error {error}");
    Ok(())
}
fn running() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return false;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = false;
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|c| *c == 0)
                    .unwrap_or(entry.szExeFile.len());
                if String::from_utf16_lossy(&entry.szExeFile[..len])
                    .eq_ignore_ascii_case("vrserver.exe")
                {
                    found = true;
                    break;
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
        found
    }
}
pub struct Overlay {
    session: Option<Session>,
    enabled: bool,
    shared: Arc<Shared>,
    retry: Instant,
    size: [u32; 2],
    luid: Option<(u32, i32)>,
    server_check: Instant,
}
impl Overlay {
    pub fn new(enabled: bool, shared: Arc<Shared>) -> Self {
        Self {
            session: None,
            enabled,
            shared,
            retry: Instant::now(),
            size: [1280, 800],
            luid: None,
            server_check: Instant::now(),
        }
    }
    pub fn set_adapter_luid(&mut self, low: u32, high: i32) {
        if self.luid != Some((low, high)) {
            self.session = None;
            self.retry = Instant::now();
        }
        self.luid = Some((low, high));
    }
    pub fn visible(&self) -> bool {
        self.session.as_ref().is_some_and(Session::visible)
    }
    pub fn tick(&mut self) -> Vec<Pointer> {
        if !self.enabled {
            return Vec::new();
        }
        if self.luid.is_none() {
            self.shared.metrics.lock().unwrap().overlay = "waiting_for_gpu".into();
            return Vec::new();
        }
        if self.shared.reset_vr.swap(false, Ordering::Relaxed) {
            self.session = None;
            self.retry = Instant::now() + Duration::from_secs(2);
        }
        if self.session.is_some() && Instant::now() >= self.server_check {
            self.server_check = Instant::now() + Duration::from_secs(1);
            if !running() {
                self.session = None;
                self.shared.metrics.lock().unwrap().overlay = "waiting_for_steamvr".into();
            }
        }
        if self.session.is_none() && Instant::now() >= self.retry {
            self.retry = Instant::now() + Duration::from_secs(2);
            if running() {
                match Session::connect(self.luid) {
                    Ok(s) => {
                        self.session = Some(s);
                        let mut m = self.shared.metrics.lock().unwrap();
                        m.reconnects += 1;
                        m.overlay = "connected".into();
                    }
                    Err(e) => {
                        self.shared.metrics.lock().unwrap().overlay = format!("waiting: {e:#}");
                    }
                }
            } else {
                self.shared.metrics.lock().unwrap().overlay = "waiting_for_steamvr".into();
            }
        }
        if let Some(s) = &self.session {
            match s.poll(self.size) {
                Ok(events) => return events,
                Err(e) => {
                    self.shared.metrics.lock().unwrap().overlay = e.to_string();
                    self.session = None;
                }
            }
        }
        Vec::new()
    }
    pub fn submit(&mut self, texture: &ID3D11Texture2D, size: [u32; 2]) -> Result<()> {
        self.size = size;
        if let Some(s) = &self.session {
            if s.visible() {
                if let Err(error) = s.submit(texture, size) {
                    self.shared.metrics.lock().unwrap().overlay = error.to_string();
                    self.session = None;
                    return Ok(());
                }
                self.shared.metrics.lock().unwrap().submitted_textures += 1;
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_x64_event_abi() {
        assert_eq!(std::mem::size_of::<Event>(), 64);
        assert_eq!(std::mem::offset_of!(Event, data), 16);
        assert_eq!(std::mem::size_of::<Texture>(), 16);
        assert!(abi::POLL_NEXT_OVERLAY_EVENT < abi::FN_COUNT);
    }
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    static EVENTS: std::sync::Mutex<std::collections::VecDeque<Event>> =
        std::sync::Mutex::new(std::collections::VecDeque::new());
    static DESTROYED: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
    static SHUTDOWNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    unsafe extern "system" fn fake_poll(_: u64, event: *mut Event, size: u32) -> bool {
        assert_eq!(size, std::mem::size_of::<Event>() as u32);
        if let Some(next) = EVENTS.lock().unwrap().pop_front() {
            unsafe { event.write(next) };
            true
        } else {
            false
        }
    }
    unsafe extern "system" fn fake_destroy(handle: u64) -> i32 {
        DESTROYED.lock().unwrap().push(handle);
        0
    }
    unsafe extern "C" fn fake_shutdown() {
        SHUTDOWNS.fetch_add(1, Ordering::Relaxed);
    }
    fn fake_session(table: &mut [usize; abi::FN_COUNT], main: u64, thumbnail: u64) -> Session {
        table[abi::POLL_NEXT_OVERLAY_EVENT] = fake_poll as *const () as usize;
        table[abi::DESTROY_OVERLAY] = fake_destroy as *const () as usize;
        Session {
            _runtime: Runtime {
                _library: Library(HMODULE::default()),
                shutdown: fake_shutdown,
                initialized: true,
            },
            table: table.as_ptr(),
            main,
            thumbnail,
            mouse: std::cell::Cell::new((0., 0.)),
        }
    }
    fn mouse_event(kind: u32, x: f32, y: f32, button: u32) -> Event {
        let mut event = Event {
            kind,
            ..Default::default()
        };
        let bytes =
            unsafe { std::slice::from_raw_parts_mut(event.data.as_mut_ptr().cast::<u8>(), 48) };
        bytes[0..4].copy_from_slice(&x.to_ne_bytes());
        bytes[4..8].copy_from_slice(&y.to_ne_bytes());
        bytes[8..12].copy_from_slice(&button.to_ne_bytes());
        event
    }
    #[test]
    fn native_events_keep_scroll_position_and_filter_other_buttons() {
        let _serial = SERIAL.lock().unwrap();
        EVENTS.lock().unwrap().clear();
        let mut table = [0; abi::FN_COUNT];
        let session = fake_session(&mut table, 11, 12);
        EVENTS.lock().unwrap().extend([
            mouse_event(300, 960., 300., 0),
            mouse_event(301, 960., 300., 2), // right button must not activate controls
            mouse_event(301, 960., 300., 1),
        ]);
        let first = session.poll([1920, 1200]).unwrap();
        assert_eq!(first.len(), 2);
        assert_eq!(
            (&*first[0].kind, first[0].x, first[0].y),
            ("move", 640., 600.)
        );
        assert_eq!(&first[1].kind, "down");
        EVENTS
            .lock()
            .unwrap()
            .push_back(mouse_event(305, 0., -2., 0));
        let second = session.poll([1920, 1200]).unwrap();
        assert_eq!(
            (&*second[0].kind, second[0].x, second[0].y, second[0].delta),
            ("scroll", 640., 600., -2.)
        );
        EVENTS
            .lock()
            .unwrap()
            .push_back(mouse_event(304, 0., 0., 0));
        let leave = session.poll([1920, 1200]).unwrap();
        assert_eq!((&*leave[0].kind, leave[0].x, leave[0].y), ("up", 0., 0.));
        EVENTS
            .lock()
            .unwrap()
            .push_back(mouse_event(700, 0., 0., 0));
        assert!(
            session
                .poll([1920, 1200])
                .unwrap_err()
                .to_string()
                .contains("shutting down")
        );
    }
    #[test]
    fn partial_and_complete_overlay_cleanup_shutdown_once() {
        let _serial = SERIAL.lock().unwrap();
        DESTROYED.lock().unwrap().clear();
        SHUTDOWNS.store(0, Ordering::Relaxed);
        let mut table = [0; abi::FN_COUNT];
        drop(fake_session(&mut table, 21, 22));
        assert_eq!(*DESTROYED.lock().unwrap(), [21, 22]);
        assert_eq!(SHUTDOWNS.load(Ordering::Relaxed), 1);
        DESTROYED.lock().unwrap().clear();
        drop(fake_session(&mut table, 31, 0));
        assert_eq!(*DESTROYED.lock().unwrap(), [31]);
        assert_eq!(SHUTDOWNS.load(Ordering::Relaxed), 2);
        drop(Runtime {
            _library: Library(HMODULE::default()),
            shutdown: fake_shutdown,
            initialized: false,
        });
        assert_eq!(SHUTDOWNS.load(Ordering::Relaxed), 2);
    }
}
