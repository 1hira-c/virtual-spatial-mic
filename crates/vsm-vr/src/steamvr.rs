//! Pinned Valve C function-table ABI, shared by Windows x64 and Linux x86_64.
//! See openvr-abi.json and tools/check-openvr-abi.py.
use super::{Panel, Run, gpu};
mod abi {
    include!("openvr_abi.rs");
}
use anyhow::{Context, Result, ensure};
use ash::{vk, vk::Handle};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    sync::Arc,
    time::{Duration, Instant},
};
use vsm_ui::egui::Pos2;

#[repr(C)]
#[cfg_attr(windows, repr(align(8)))]
struct Event {
    kind: u32,
    device: u32,
    age: f32,
    #[cfg(windows)]
    padding: u32,
    data: [u8; 48],
}
impl Default for Event {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}
#[repr(C)]
struct Texture {
    handle: *mut c_void,
    kind: i32,
    color_space: i32,
}
#[repr(C)]
struct VulkanTexture {
    image: u64,
    device: *mut c_void,
    physical: *mut c_void,
    instance: *mut c_void,
    queue: *mut c_void,
    family: u32,
    width: u32,
    height: u32,
    format: u32,
    samples: u32,
}
struct Session {
    _library: libloading::Library,
    shutdown: unsafe extern "C" fn(),
    initialized: bool,
    overlay: *const usize,
    system: *const usize,
    compositor: *const usize,
    main: u64,
    thumbnail: u64,
    _graphics: Option<Arc<gpu::Device>>,
}
unsafe fn function<T: Copy>(table: *const usize, index: usize) -> T {
    unsafe { std::mem::transmute_copy(&*table.add(index)) }
}
fn checked(error: i32) -> Result<()> {
    ensure!(error == 0, "OpenVR overlay error {error}");
    Ok(())
}
impl Session {
    fn connect() -> Result<Self> {
        let path = super::presence::steamvr_library()?;
        let library = unsafe { libloading::Library::new(path)? };
        let init: unsafe extern "C" fn(*mut i32, i32) -> u32 =
            unsafe { *library.get(b"VR_InitInternal\0")? };
        let shutdown = unsafe { *library.get(b"VR_ShutdownInternal\0")? };
        let get: unsafe extern "C" fn(*const c_char, *mut i32) -> *const usize =
            unsafe { *library.get(b"VR_GetGenericInterface\0")? };
        let mut session = Self {
            _library: library,
            shutdown,
            initialized: false,
            overlay: std::ptr::null(),
            system: std::ptr::null(),
            compositor: std::ptr::null(),
            main: 0,
            thumbnail: 0,
            _graphics: None,
        };
        let mut error = 0;
        unsafe {
            init(&mut error, 2);
        } // VRApplication_Overlay, only after process presence checks.
        ensure!(error == 0, "OpenVR initialization error {error}");
        session.initialized = true;
        for (name, destination) in [
            (c"FnTable:IVROverlay_028", &mut session.overlay),
            (c"FnTable:IVRSystem_026", &mut session.system),
            (c"FnTable:IVRCompositor_029", &mut session.compositor),
        ] {
            *destination = unsafe { get(name.as_ptr(), &mut error) };
            ensure!(
                error == 0 && !destination.is_null(),
                "OpenVR interface unavailable: {name:?}, {error}"
            );
        }
        let create: unsafe extern "system" fn(
            *const c_char,
            *const c_char,
            *mut u64,
            *mut u64,
        ) -> i32 = unsafe { function(session.overlay, abi::CREATE_DASHBOARD_OVERLAY) };
        checked(unsafe {
            create(
                c"net.1hira.virtual-spatial-mic".as_ptr(),
                c"Virtual Spatial Mic".as_ptr(),
                &mut session.main,
                &mut session.thumbnail,
            )
        })?;
        let width: unsafe extern "system" fn(u64, f32) -> i32 =
            unsafe { function(session.overlay, abi::SET_OVERLAY_WIDTH_IN_METERS) };
        let input: unsafe extern "system" fn(u64, i32) -> i32 =
            unsafe { function(session.overlay, abi::SET_OVERLAY_INPUT_METHOD) };
        let scale: unsafe extern "system" fn(u64, *const [f32; 2]) -> i32 =
            unsafe { function(session.overlay, abi::SET_OVERLAY_MOUSE_SCALE) };
        let flag: unsafe extern "system" fn(u64, i32, bool) -> i32 =
            unsafe { function(session.overlay, abi::SET_OVERLAY_FLAG) };
        checked(unsafe { width(session.main, 1.2) })?;
        checked(unsafe { input(session.main, 1) })?;
        checked(unsafe { scale(session.main, &[super::WIDTH as f32, super::HEIGHT as f32]) })?;
        checked(unsafe { flag(session.main, 64, true) })?;
        let raw: unsafe extern "system" fn(u64, *const u8, u32, u32, u32) -> i32 =
            unsafe { function(session.overlay, abi::SET_OVERLAY_RAW) };
        let mut icon = vec![0_u8; 64 * 64 * 4];
        for y in 0..64 {
            for x in 0..64 {
                let v = (12..=46).contains(&y)
                    && ((x as i32 - (14 + (y - 12) / 2) as i32).abs() < 3
                        || (x as i32 - (50 - (y - 12) / 2) as i32).abs() < 3);
                icon[(y * 64 + x) * 4..(y * 64 + x) * 4 + 4].copy_from_slice(if v {
                    &[120, 230, 200, 255]
                } else {
                    &[20, 35, 48, 255]
                });
            }
        }
        checked(unsafe { raw(session.thumbnail, icon.as_ptr(), 64, 64, 4) })?;
        Ok(session)
    }
    fn extensions(&self, physical: Option<vk::PhysicalDevice>) -> Result<Vec<CString>> {
        let get = |buffer, capacity| unsafe {
            if let Some(physical) = physical {
                let function: unsafe extern "system" fn(*mut c_void, *mut c_char, u32) -> u32 =
                    function(self.compositor, abi::GET_VULKAN_DEVICE_EXTENSIONS_REQUIRED);
                function(physical.as_raw() as *mut _, buffer, capacity)
            } else {
                let function: unsafe extern "system" fn(*mut c_char, u32) -> u32 = function(
                    self.compositor,
                    abi::GET_VULKAN_INSTANCE_EXTENSIONS_REQUIRED,
                );
                function(buffer, capacity)
            }
        };
        let size = get(std::ptr::null_mut(), 0);
        ensure!(
            size > 0 && size <= 65536,
            "OpenVR Vulkan extensions unavailable"
        );
        let mut buffer = vec![0_u8; size as usize];
        ensure!(
            get(buffer.as_mut_ptr().cast(), size) <= size,
            "OpenVR extensions changed"
        );
        CStr::from_bytes_until_nul(&buffer)?
            .to_str()?
            .split_whitespace()
            .map(|name| CString::new(name).map_err(Into::into))
            .collect()
    }
    fn graphics(&mut self) -> Result<Arc<gpu::Device>> {
        let instance = gpu::Instance::create(&self.extensions(None)?)?;
        let get: unsafe extern "system" fn(*mut u64, i32, *mut c_void) =
            unsafe { function(self.system, abi::GET_OUTPUT_DEVICE) };
        let mut physical = 0;
        unsafe {
            get(&mut physical, 2, instance.raw.handle().as_raw() as *mut _);
        }
        ensure!(physical != 0, "SteamVRのVulkan GPUを取得できません");
        let physical = vk::PhysicalDevice::from_raw(physical);
        let gpu = gpu::Device::create(instance, physical, &self.extensions(Some(physical))?)?;
        self._graphics = Some(gpu.clone());
        Ok(gpu)
    }
    fn submit(&self, painter: &gpu::Painter, target: &gpu::Target) -> Result<()> {
        let gpu = &painter.gpu;
        let mut data = VulkanTexture {
            image: target.image.as_raw(),
            device: gpu.raw.handle().as_raw() as *mut _,
            physical: gpu.physical.as_raw() as *mut _,
            instance: gpu.instance.raw.handle().as_raw() as *mut _,
            queue: gpu.queue.as_raw() as *mut _,
            family: gpu.family,
            width: super::WIDTH,
            height: super::HEIGHT,
            format: painter.format.as_raw() as u32,
            samples: 1,
        };
        let mut texture = Texture {
            handle: (&mut data as *mut VulkanTexture).cast(),
            kind: 2,
            color_space: 1,
        };
        let submit: unsafe extern "system" fn(u64, *mut Texture) -> i32 =
            unsafe { function(self.overlay, abi::SET_OVERLAY_TEXTURE) };
        checked(unsafe { submit(self.main, &mut texture) })?;
        // SteamVR submits its copy to the provided queue. Its completion must
        // precede reusing the single overlay image on the next iteration.
        unsafe {
            gpu.raw.queue_wait_idle(gpu.queue)?;
        }
        Ok(())
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            if !self.overlay.is_null() {
                let destroy: unsafe extern "system" fn(u64) -> i32 =
                    function(self.overlay, abi::DESTROY_OVERLAY);
                if self.main != 0 {
                    destroy(self.main);
                }
                if self.thumbnail != 0 {
                    destroy(self.thumbnail);
                }
            }
            if self.initialized {
                (self.shutdown)();
            }
        }
    }
}
// Field order deliberately releases the runtime before its submitted image.
struct Connected {
    session: Session,
    target: gpu::Target,
    painter: gpu::Painter,
}
pub(super) fn run(run: &mut Run) -> Result<()> {
    let mut session = Session::connect()?;
    let gpu = session.graphics()?;
    let painter = gpu::Painter::new(
        gpu.clone(),
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        [super::WIDTH, super::HEIGHT],
    )?;
    let target = gpu::Target::owned(&painter)?;
    let mut connected = Connected {
        session,
        target,
        painter,
    };
    run.connected("SteamVRに接続済み・ダッシュボードからVSMを開けます", &gpu);
    let mut panel = Panel::new();
    let mut pointer = super::input::Pointer::default();
    let mut position = None;
    let mut down = false;
    let mut first = true;
    let mut present_check = Instant::now();
    while run.alive() {
        if present_check.elapsed() > Duration::from_secs(1) {
            ensure!(
                super::presence::running(&["vrserver", "vrserver.exe"]),
                "SteamVRとの接続が切れました"
            );
            present_check = Instant::now();
        }
        let session = &connected.session;
        if run.show_requested() {
            let show: unsafe extern "system" fn(*const c_char) =
                unsafe { function(session.overlay, abi::SHOW_DASHBOARD) };
            unsafe {
                show(c"net.1hira.virtual-spatial-mic".as_ptr());
            }
        }
        let visible: unsafe extern "system" fn(u64) -> bool =
            unsafe { function(session.overlay, abi::IS_OVERLAY_VISIBLE) };
        let poll: unsafe extern "system" fn(u64, *mut Event, u32) -> bool =
            unsafe { function(session.overlay, abi::POLL_NEXT_OVERLAY_EVENT) };
        let mut events = Vec::new();
        let mut event = Event::default();
        for _ in 0..256 {
            if !unsafe { poll(session.main, &mut event, size_of::<Event>() as u32) } {
                break;
            }
            let x = f32::from_ne_bytes(event.data[0..4].try_into().unwrap());
            let y = f32::from_ne_bytes(event.data[4..8].try_into().unwrap());
            match event.kind {
                300 => {
                    if x.is_finite() && y.is_finite() {
                        position = Some(Pos2::new(x, super::HEIGHT as f32 - y));
                    }
                    events.extend(pointer.update(position, down, 0.));
                }
                301 | 302 => {
                    if x.is_finite() && y.is_finite() {
                        position = Some(Pos2::new(x, super::HEIGHT as f32 - y));
                    }
                    let button = u32::from_ne_bytes(event.data[8..12].try_into().unwrap());
                    if button & 1 != 0 {
                        down = event.kind == 301;
                        events.extend(pointer.update(position, down, 0.));
                    }
                }
                304 | 501 => {
                    position = None;
                    down = false;
                    events.extend(pointer.update(None, false, 0.));
                }
                305 => events.extend(pointer.update(position, down, y * 45.)),
                700 => anyhow::bail!("SteamVRが終了しました"),
                _ => {}
            }
        }
        if unsafe { visible(session.main) } || first || !events.is_empty() {
            let output = panel.frame(&run.client, events);
            connected
                .painter
                .draw(&connected.target, &panel.context, output)
                .context("SteamVRパネルの描画")?;
            session.submit(&connected.painter, &connected.target)?;
            first = false;
        }
        thread_sleep();
    }
    Ok(())
}
fn thread_sleep() {
    std::thread::sleep(Duration::from_millis(33));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn valve_event_layout_matches_the_platform_abi() {
        #[cfg(windows)]
        {
            assert_eq!(size_of::<Event>(), 64);
            assert_eq!(std::mem::offset_of!(Event, data), 16);
        }
        #[cfg(not(windows))]
        {
            assert_eq!(size_of::<Event>(), 60);
            assert_eq!(std::mem::offset_of!(Event, data), 12);
        }
        assert_eq!(size_of::<VulkanTexture>(), 64);
    }
}
