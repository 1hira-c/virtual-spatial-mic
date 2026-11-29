//! Linux OpenXR overlay session. Runtime discovery checks an existing service
//! before loading it; an app-specific WiVRn runtime does not need registration.
use super::{
    Hand, Panel, Run, Settings, SummonButton, gpu,
    input::{Button, Controller, DoubleTap, Interaction, PanelPose, Pointer},
};
use anyhow::{Context, Result, ensure};
use ash::{vk, vk::Handle};
use glam::{Quat, Vec3};
use openxr as xr;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use xr::sys::Handle as _;

fn graphics(instance: &xr::Instance, system: xr::SystemId) -> Result<Arc<gpu::Device>> {
    let requirements = instance.graphics_requirements::<xr::Vulkan>(system)?;
    let entry = unsafe { ash::Entry::load()? };
    let version = xr::Version::new(1, 1, 0)
        .max(requirements.min_api_version_supported)
        .min(requirements.max_api_version_supported);
    let api = vk::make_api_version(
        0,
        version.major().into(),
        version.minor().into(),
        version.patch(),
    );
    ensure!(
        api <= unsafe { entry.try_enumerate_instance_version()? }.unwrap_or(vk::API_VERSION_1_0),
        "Monadoが要求するVulkanの版を利用できません"
    );
    let app = vk::ApplicationInfo::default()
        .application_name(c"Virtual Spatial Mic")
        .api_version(api);
    let info = vk::InstanceCreateInfo::default().application_info(&app);
    let handle = unsafe {
        instance.create_vulkan_instance(
            system,
            std::mem::transmute::<
                vk::PFN_vkGetInstanceProcAddr,
                xr::sys::platform::VkGetInstanceProcAddr,
            >(entry.static_fn().get_instance_proc_addr),
            (&info as *const vk::InstanceCreateInfo<'_>).cast(),
        )?
    }
    .map_err(|error| anyhow::anyhow!("xrCreateVulkanInstanceKHR: {error}"))?;
    let raw =
        unsafe { ash::Instance::load(entry.static_fn(), vk::Instance::from_raw(handle as u64)) };
    let graphics = Arc::new(gpu::Instance { _entry: entry, raw });
    let physical = unsafe { instance.vulkan_graphics_device(system, handle)? };
    let physical = vk::PhysicalDevice::from_raw(physical as u64);
    let family = gpu::graphics_family(&graphics.raw, physical)?;
    let queues = [vk::DeviceQueueCreateInfo::default()
        .queue_family_index(family)
        .queue_priorities(&[1.])];
    let info = vk::DeviceCreateInfo::default().queue_create_infos(&queues);
    let handle = unsafe {
        instance.create_vulkan_device(
            system,
            std::mem::transmute::<
                vk::PFN_vkGetInstanceProcAddr,
                xr::sys::platform::VkGetInstanceProcAddr,
            >(graphics._entry.static_fn().get_instance_proc_addr),
            physical.as_raw() as _,
            (&info as *const vk::DeviceCreateInfo<'_>).cast(),
        )?
    }
    .map_err(|error| anyhow::anyhow!("xrCreateVulkanDeviceKHR: {error}"))?;
    let raw =
        unsafe { ash::Device::load(graphics.raw.fp_v1_0(), vk::Device::from_raw(handle as u64)) };
    Ok(gpu::Device::from_raw(graphics, physical, raw, family))
}
fn overlay_session(
    instance: &xr::Instance,
    system: xr::SystemId,
    gpu: Arc<gpu::Device>,
) -> Result<(
    xr::Session<xr::Vulkan>,
    xr::FrameWaiter,
    xr::FrameStream<xr::Vulkan>,
)> {
    let overlay = xr::sys::SessionCreateInfoOverlayEXTX {
        ty: xr::sys::SessionCreateInfoOverlayEXTX::TYPE,
        next: std::ptr::null(),
        create_flags: xr::OverlaySessionCreateFlagsEXTX::EMPTY,
        session_layers_placement: u32::MAX,
    };
    let binding = xr::sys::GraphicsBindingVulkanKHR {
        ty: xr::sys::GraphicsBindingVulkanKHR::TYPE,
        next: (&overlay as *const xr::sys::SessionCreateInfoOverlayEXTX).cast(),
        instance: gpu.instance.raw.handle().as_raw() as _,
        physical_device: gpu.physical.as_raw() as _,
        device: gpu.raw.handle().as_raw() as _,
        queue_family_index: gpu.family,
        queue_index: 0,
    };
    let info = xr::sys::SessionCreateInfo {
        ty: xr::sys::SessionCreateInfo::TYPE,
        next: (&binding as *const xr::sys::GraphicsBindingVulkanKHR).cast(),
        create_flags: xr::SessionCreateFlags::EMPTY,
        system_id: system,
    };
    let mut session = xr::sys::Session::NULL;
    let result = unsafe { (instance.fp().create_session)(instance.as_raw(), &info, &mut session) };
    ensure!(result.into_raw() >= 0, "Monado overlay session: {result}");
    // Keep the Vulkan instance/device alive through the final OpenXR child
    // handle, including error exits and cloned action/reference spaces.
    Ok(unsafe { xr::Session::from_raw(instance.clone(), session, Box::new(gpu)) })
}
const FRAME_EXTENSION: &[u8] = b"XR_VALVE_frame_controller_interaction";
const FRAME_PROFILE: &str = "valve/frame_controller_valve";

fn overlay_extensions(supported: &xr::ExtensionSet) -> Result<xr::ExtensionSet> {
    ensure!(
        supported.extx_overlay && supported.khr_vulkan_enable2,
        "MonadoにXR_EXTX_overlay / XR_KHR_vulkan_enable2が必要です"
    );
    let mut extensions = xr::ExtensionSet::default();
    extensions.extx_overlay = true;
    extensions.khr_vulkan_enable2 = true;
    // The runtime supports a newer extension than openxr-rs's generated API.
    if supported.other.iter().any(|name| name == FRAME_EXTENSION) {
        extensions.other.push(FRAME_EXTENSION.to_vec());
    }
    Ok(extensions)
}

struct Profile {
    name: &'static str,
    click: Option<&'static str>,
    trigger: Option<&'static str>,
    grab: Option<&'static str>,
    squeeze: Option<&'static str>,
    stick: Option<&'static str>,
}
const PROFILES: &[Profile] = &[
    Profile {
        name: FRAME_PROFILE,
        click: Some("trigger/click"),
        trigger: Some("trigger/value"),
        grab: Some("squeeze/click"),
        squeeze: Some("squeeze/value"),
        stick: Some("thumbstick"),
    },
    Profile {
        name: "khr/simple_controller",
        click: Some("select/click"),
        trigger: None,
        grab: None,
        squeeze: None,
        stick: None,
    },
    Profile {
        name: "oculus/touch_controller",
        click: None,
        trigger: Some("trigger/value"),
        grab: None,
        squeeze: Some("squeeze/value"),
        stick: Some("thumbstick"),
    },
    Profile {
        name: "valve/index_controller",
        click: Some("trigger/click"),
        trigger: Some("trigger/value"),
        grab: None,
        squeeze: Some("squeeze/value"),
        stick: Some("thumbstick"),
    },
    Profile {
        name: "htc/vive_controller",
        click: Some("trigger/click"),
        trigger: Some("trigger/value"),
        grab: Some("squeeze/click"),
        squeeze: None,
        stick: Some("trackpad"),
    },
    Profile {
        name: "microsoft/motion_controller",
        click: None,
        trigger: Some("trigger/value"),
        grab: Some("squeeze/click"),
        squeeze: None,
        stick: Some("thumbstick"),
    },
];
struct HandSpaces {
    aim: xr::Space,
    grip: xr::Space,
}
struct Input {
    set: xr::ActionSet,
    aim: xr::Action<xr::Posef>,
    click: xr::Action<bool>,
    trigger: xr::Action<f32>,
    grip: xr::Action<xr::Posef>,
    grab: xr::Action<bool>,
    squeeze: xr::Action<f32>,
    summon: xr::Action<bool>,
    scroll: xr::Action<xr::Vector2f>,
    paths: [xr::Path; 2],
    spaces: [HandSpaces; 2],
    buttons: [[Button; 2]; 2],
}
impl Input {
    fn new(
        instance: &xr::Instance,
        session: &xr::Session<xr::Vulkan>,
        settings: &Settings,
        frame_enabled: bool,
    ) -> Result<Self> {
        let set = instance.create_action_set("vsm_overlay", "VSM overlay", 0)?;
        let paths = [
            instance.string_to_path("/user/hand/left")?,
            instance.string_to_path("/user/hand/right")?,
        ];
        let aim = set.create_action::<xr::Posef>("aim", "Point at VSM", &paths)?;
        let grip = set.create_action::<xr::Posef>("grip", "Move VSM", &paths)?;
        let click = set.create_action::<bool>("click", "Operate VSM", &paths)?;
        let trigger = set.create_action::<f32>("trigger", "VSM trigger", &paths)?;
        let grab = set.create_action::<bool>("grab", "Grab VSM", &paths)?;
        let squeeze = set.create_action::<f32>("squeeze", "VSM grip pressure", &paths)?;
        let summon = set.create_action::<bool>("summon", "Show or hide VSM (double tap)", &[])?;
        let scroll = set.create_action::<xr::Vector2f>("scroll", "Scroll VSM", &paths)?;
        for profile in PROFILES {
            if profile.name == FRAME_PROFILE && !frame_enabled {
                continue;
            }
            let mut bindings = Vec::new();
            for hand in ["left", "right"] {
                let path = |component: &str| {
                    instance.string_to_path(&format!("/user/hand/{hand}/input/{component}"))
                };
                bindings.push(xr::Binding::new(&aim, path("aim/pose")?));
                bindings.push(xr::Binding::new(&grip, path("grip/pose")?));
                if let Some(component) = profile.click {
                    bindings.push(xr::Binding::new(&click, path(component)?));
                }
                if let Some(component) = profile.trigger {
                    bindings.push(xr::Binding::new(&trigger, path(component)?));
                }
                if let Some(component) = profile.grab {
                    bindings.push(xr::Binding::new(&grab, path(component)?));
                }
                if let Some(component) = profile.squeeze {
                    bindings.push(xr::Binding::new(&squeeze, path(component)?));
                }
                if let Some(component) = profile.stick {
                    bindings.push(xr::Binding::new(&scroll, path(component)?));
                }
            }
            if let Some(path) = summon_binding(profile.name, settings) {
                bindings.push(xr::Binding::new(&summon, instance.string_to_path(&path)?));
            }
            match instance.suggest_interaction_profile_bindings(
                instance.string_to_path(&format!("/interaction_profiles/{}", profile.name))?,
                &bindings,
            ) {
                Ok(()) | Err(xr::sys::Result::ERROR_PATH_UNSUPPORTED) => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("Controller bindings: {}", profile.name));
                }
            }
        }
        session.attach_action_sets(&[&set])?;
        let spaces = |path| -> Result<_> {
            Ok(HandSpaces {
                aim: aim.create_space(session, path, xr::Posef::IDENTITY)?,
                grip: grip.create_space(session, path, xr::Posef::IDENTITY)?,
            })
        };
        let spaces = [spaces(paths[0])?, spaces(paths[1])?];
        Ok(Self {
            set,
            aim,
            click,
            trigger,
            grip,
            grab,
            squeeze,
            summon,
            scroll,
            paths,
            spaces,
            buttons: Default::default(),
        })
    }
    fn controllers(
        &mut self,
        session: &xr::Session<xr::Vulkan>,
        local: &xr::Space,
        time: xr::Time,
        period: xr::Duration,
    ) -> Result<[Controller; 2]> {
        let mut hands = [Controller::default(); 2];
        for (i, hand) in hands.iter_mut().enumerate() {
            let path = self.paths[i];
            let tracked = xr::SpaceLocationFlags::POSITION_TRACKED
                | xr::SpaceLocationFlags::ORIENTATION_TRACKED;
            let locate = |action: &xr::Action<xr::Posef>, space: &xr::Space| -> Result<_> {
                if !action.is_active(session, path)? {
                    return Ok(None);
                }
                let location = space.locate(local, time)?;
                Ok(location
                    .location_flags
                    .contains(tracked)
                    .then(|| PanelPose {
                        position: position(location.pose),
                        orientation: orientation(location.pose),
                    }))
            };
            hand.aim = locate(&self.aim, &self.spaces[i].aim)?;
            hand.grip = locate(&self.grip, &self.spaces[i].grip)?;
            let click = self.click.state(session, path)?;
            let trigger = self.trigger.state(session, path)?;
            let grab = self.grab.state(session, path)?;
            let squeeze = self.squeeze.state(session, path)?;
            hand.click = self.buttons[i][0].update(
                click.is_active.then_some(click.current_state),
                trigger.is_active.then_some(trigger.current_state),
            );
            hand.grab = self.buttons[i][1].update(
                grab.is_active.then_some(grab.current_state),
                squeeze.is_active.then_some(squeeze.current_state),
            );
            let scroll = self.scroll.state(session, path)?;
            if scroll.is_active && scroll.current_state.y.is_finite() {
                hand.scroll = scroll.current_state.y
                    * 900.
                    * (period.as_nanos() as f32 / 1e9).clamp(0., 0.05);
            }
        }
        Ok(hands)
    }
}
fn summon_binding(profile: &str, settings: &Settings) -> Option<String> {
    let hand = if settings.hand == Hand::Left {
        "left"
    } else {
        "right"
    };
    let component = match (profile, settings.button) {
        (FRAME_PROFILE, SummonButton::SecondaryOrMenu | SummonButton::Menu) => {
            if settings.hand == Hand::Left {
                "view/click"
            } else {
                "menu/click"
            }
        }
        (FRAME_PROFILE, SummonButton::Primary) => {
            if settings.hand == Hand::Left {
                "dpad_up/click"
            } else {
                "a/click"
            }
        }
        ("oculus/touch_controller", SummonButton::Menu) => "menu/click",
        ("oculus/touch_controller", SummonButton::SecondaryOrMenu) => {
            if settings.hand == Hand::Left {
                "y/click"
            } else {
                "b/click"
            }
        }
        ("oculus/touch_controller", SummonButton::Primary) => {
            if settings.hand == Hand::Left {
                "x/click"
            } else {
                "a/click"
            }
        }
        ("valve/index_controller", SummonButton::Menu) => return None, // System is reserved to the runtime.
        ("valve/index_controller", SummonButton::SecondaryOrMenu) => "b/click",
        ("valve/index_controller", SummonButton::Primary) => "a/click",
        ("htc/vive_controller", SummonButton::Primary) => "trackpad/click",
        ("microsoft/motion_controller", SummonButton::Primary) => "thumbstick/click",
        _ => "menu/click",
    };
    Some(format!("/user/hand/{hand}/input/{component}"))
}
fn position(pose: xr::Posef) -> Vec3 {
    Vec3::new(pose.position.x, pose.position.y, pose.position.z)
}
fn orientation(pose: xr::Posef) -> Quat {
    Quat::from_xyzw(
        pose.orientation.x,
        pose.orientation.y,
        pose.orientation.z,
        pose.orientation.w,
    )
}
fn pose(panel: PanelPose) -> xr::Posef {
    xr::Posef {
        position: xr::Vector3f {
            x: panel.position.x,
            y: panel.position.y,
            z: panel.position.z,
        },
        orientation: xr::Quaternionf {
            x: panel.orientation.x,
            y: panel.orientation.y,
            z: panel.orientation.z,
            w: panel.orientation.w,
        },
    }
}

pub(super) fn run(run: &mut Run) -> Result<()> {
    let entry = super::openxr_runtime::entry()?;
    let supported = entry.enumerate_extensions()?;
    let extensions = overlay_extensions(&supported)?;
    let instance = entry.create_instance(
        &xr::ApplicationInfo {
            application_name: "Virtual Spatial Mic",
            application_version: 2,
            engine_name: "egui",
            engine_version: 36,
            ..Default::default()
        },
        &extensions,
        &[],
        &(),
    )?;
    let name = instance.properties()?.runtime_name;
    ensure!(
        name.to_lowercase().contains("monado") || name.to_lowercase().contains("wivrn"),
        "接続先がMonadoではありません: {name}"
    );
    let system = instance.system(xr::FormFactor::HEAD_MOUNTED_DISPLAY)?;
    let gpu = graphics(&instance, system)?;
    let (session, mut wait, mut stream) = overlay_session(&instance, system, gpu.clone())?;
    let formats = session.enumerate_swapchain_formats()?;
    let format = [
        vk::Format::R8G8B8A8_SRGB,
        vk::Format::B8G8R8A8_SRGB,
        vk::Format::R8G8B8A8_UNORM,
        vk::Format::B8G8R8A8_UNORM,
    ]
    .into_iter()
    .find(|format| formats.contains(&(format.as_raw() as u32)))
    .context("Monadoのカラー形式に対応できません")?;
    // Local destruction order: targets, swapchain, painter, session. The session
    // also retains a GPU guard, so runtime-owned images always die first.
    let mut painter = gpu::Painter::new(
        gpu.clone(),
        format,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        [super::WIDTH, super::FLOATING_HEIGHT],
    )?;
    let mut swapchain = session.create_swapchain(&xr::SwapchainCreateInfo {
        create_flags: xr::SwapchainCreateFlags::EMPTY,
        usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT | xr::SwapchainUsageFlags::SAMPLED,
        format: format.as_raw() as u32,
        sample_count: 1,
        width: super::WIDTH,
        height: super::FLOATING_HEIGHT,
        face_count: 1,
        array_size: 1,
        mip_count: 1,
    })?;
    let targets = swapchain
        .enumerate_images()?
        .into_iter()
        .map(|image| gpu::Target::swapchain(&painter, image))
        .collect::<Result<Vec<_>>>()?;
    let mut input = Input::new(
        &instance,
        &session,
        &run.settings,
        !extensions.other.is_empty(),
    )?;
    let local =
        session.create_reference_space(xr::ReferenceSpaceType::LOCAL, xr::Posef::IDENTITY)?;
    let head = session.create_reference_space(xr::ReferenceSpaceType::VIEW, xr::Posef::IDENTITY)?;
    let blend = instance
        .enumerate_environment_blend_modes(system, xr::ViewConfigurationType::PRIMARY_STEREO)?
        .into_iter()
        .next()
        .context("Monado blend mode unavailable")?;
    run.connected("Monadoに接続済み・ボタンの2回押しで呼び出せます", &gpu);
    let mut panel = Panel::new();
    panel.movable = true;
    let mut pointer = Pointer::default();
    let mut interaction = Interaction::default();
    let mut taps = DoubleTap::default();
    let mut anchor: Option<PanelPose> = None;
    let mut running = false;
    let mut events = xr::EventDataBuffer::new();
    let started = Instant::now();
    let mut pending_show = false;
    let mut pending_events = Vec::new();
    while run.alive() {
        while let Some(event) = instance.poll_event(&mut events)? {
            match event {
                xr::Event::SessionStateChanged(event) => match event.state() {
                    xr::SessionState::READY => {
                        session.begin(xr::ViewConfigurationType::PRIMARY_STEREO)?;
                        running = true;
                    }
                    xr::SessionState::STOPPING => {
                        session.end()?;
                        running = false;
                        anchor = None;
                    }
                    xr::SessionState::EXITING | xr::SessionState::LOSS_PENDING => {
                        anyhow::bail!("Monadoセッションが終了しました")
                    }
                    _ => {}
                },
                xr::Event::InstanceLossPending(_) => anyhow::bail!("Monadoとの接続が切れました"),
                xr::Event::ReferenceSpaceChangePending(_) => {
                    anchor = None;
                }
                _ => {}
            }
        }
        pending_show |= run.show_requested();
        if !running {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        let state = wait.wait()?;
        stream.begin()?;
        let time = state.predicted_display_time;
        session.sync_actions(&[(&input.set).into()])?;
        let summon = input.summon.state(&session, xr::Path::NULL)?;
        let toggle = taps.update(
            summon.is_active,
            summon.current_state,
            started.elapsed().as_secs_f64(),
            run.settings.double_tap_ms,
        );
        if toggle && anchor.is_some() {
            anchor = None;
            interaction.cancel();
        } else if toggle || pending_show {
            let head = head.locate(&local, time)?;
            let valid =
                xr::SpaceLocationFlags::POSITION_VALID | xr::SpaceLocationFlags::ORIENTATION_VALID;
            if head.location_flags.contains(valid) {
                anchor = Some(PanelPose::in_front(
                    position(head.pose),
                    orientation(head.pose),
                ));
                interaction.cancel();
                pending_show = false;
            }
        }
        if !state.should_render || anchor.is_none() {
            interaction.cancel();
            pending_events.extend(pointer.update(None, false, 0.));
            stream.end(time, blend, &[])?;
            continue;
        }
        let hands = input.controllers(&session, &local, time, state.predicted_display_period)?;
        let panel_pose = anchor.as_mut().unwrap();
        let pointer_state = interaction.update(
            panel_pose,
            hands,
            panel.ui.controls.get("move_panel").copied(),
        );
        panel.moving = interaction.moving();
        pending_events.extend(pointer.update(
            pointer_state.position,
            pointer_state.pressed,
            pointer_state.scroll,
        ));
        let output = panel.frame(&run.client, std::mem::take(&mut pending_events));
        let index = swapchain.acquire_image()? as usize;
        swapchain.wait_image(xr::Duration::INFINITE)?;
        let drawn = painter.draw(
            targets
                .get(index)
                .context("Invalid Monado swapchain index")?,
            &panel.context,
            output,
        );
        let released = swapchain.release_image();
        drawn?;
        released?;
        let quad = xr::CompositionLayerQuad::new()
            .layer_flags(xr::CompositionLayerFlags::BLEND_TEXTURE_SOURCE_ALPHA)
            .space(&local)
            .eye_visibility(xr::EyeVisibility::BOTH)
            .pose(pose(panel_pose.surface_pose()))
            .size(xr::Extent2Df {
                width: 1.,
                height: super::FLOATING_HEIGHT as f32 / super::WIDTH as f32,
            })
            .sub_image(
                xr::SwapchainSubImage::new()
                    .swapchain(&swapchain)
                    .image_array_index(0)
                    .image_rect(xr::Rect2Di {
                        offset: xr::Offset2Di { x: 0, y: 0 },
                        extent: xr::Extent2Di {
                            width: super::WIDTH as i32,
                            height: super::FLOATING_HEIGHT as i32,
                        },
                    }),
            );
        stream.end(time, blend, &[&quad])?;
    }
    if running {
        let _ = session.request_exit();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn steam_frame_extension_is_optional_and_native_buttons_match_each_hand() {
        let mut supported = xr::ExtensionSet::default();
        supported.extx_overlay = true;
        supported.khr_vulkan_enable2 = true;
        assert!(overlay_extensions(&supported).unwrap().other.is_empty());
        supported.other.push(FRAME_EXTENSION.to_vec());
        assert_eq!(
            overlay_extensions(&supported).unwrap().other,
            vec![FRAME_EXTENSION]
        );
        let mut settings = Settings::default();
        assert_eq!(
            summon_binding(FRAME_PROFILE, &settings).unwrap(),
            "/user/hand/left/input/view/click"
        );
        settings.hand = Hand::Right;
        assert_eq!(
            summon_binding(FRAME_PROFILE, &settings).unwrap(),
            "/user/hand/right/input/menu/click"
        );
        settings.button = SummonButton::Primary;
        assert_eq!(
            summon_binding(FRAME_PROFILE, &settings).unwrap(),
            "/user/hand/right/input/a/click"
        );
        settings.hand = Hand::Left;
        assert_eq!(
            summon_binding(FRAME_PROFILE, &settings).unwrap(),
            "/user/hand/left/input/dpad_up/click"
        );
    }
    #[test]
    #[ignore = "Explicit live check: read controller bindings and pace 90 empty overlay frames; no visible layer or input injection"]
    fn running_monado_resolves_controller_buttons_and_paces_empty_frames() -> Result<()> {
        let entry = super::super::openxr_runtime::entry()?;
        let extensions = overlay_extensions(&entry.enumerate_extensions()?)?;
        let instance = entry.create_instance(
            &xr::ApplicationInfo {
                application_name: "Virtual Spatial Mic input check",
                ..Default::default()
            },
            &extensions,
            &[],
            &(),
        )?;
        let system = instance.system(xr::FormFactor::HEAD_MOUNTED_DISPLAY)?;
        let gpu = graphics(&instance, system)?;
        let (session, mut wait, mut stream) = overlay_session(&instance, system, gpu)?;
        let input = Input::new(
            &instance,
            &session,
            &Settings::default(),
            !extensions.other.is_empty(),
        )?;
        let blend = instance
            .enumerate_environment_blend_modes(system, xr::ViewConfigurationType::PRIMARY_STEREO)?
            [0];
        let mut events = xr::EventDataBuffer::new();
        let started = Instant::now();
        let mut ready = false;
        while started.elapsed() < Duration::from_secs(5) && !ready {
            while let Some(event) = instance.poll_event(&mut events)? {
                if let xr::Event::SessionStateChanged(event) = event
                    && event.state() == xr::SessionState::READY
                {
                    ready = true;
                }
            }
            if !ready {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        ensure!(ready, "Overlay session did not become ready");
        session.begin(xr::ViewConfigurationType::PRIMARY_STEREO)?;
        let mut periods = Vec::new();
        let started = Instant::now();
        for _ in 0..90 {
            while let Some(event) = instance.poll_event(&mut events)? {
                if let xr::Event::SessionStateChanged(event) = event {
                    ensure!(
                        event.state() != xr::SessionState::STOPPING,
                        "Overlay session stopped during input check"
                    );
                }
            }
            let state = wait.wait()?;
            stream.begin()?;
            session.sync_actions(&[(&input.set).into()])?;
            periods.push(state.predicted_display_period.as_nanos() as f64 / 1e6);
            stream.end(state.predicted_display_time, blend, &[])?;
        }
        eprintln!(
            "Empty overlay pacing: {:.1} fps; predicted period {:.3} ms",
            90. / started.elapsed().as_secs_f64(),
            periods.iter().sum::<f64>() / periods.len() as f64
        );
        for (name, path) in ["left", "right"].into_iter().zip(input.paths) {
            let profile = session.current_interaction_profile(path)?;
            eprintln!(
                "{name} current profile: {}",
                if profile == xr::Path::NULL {
                    "(none)".into()
                } else {
                    instance.path_to_string(profile)?
                }
            );
        }
        for (name, sources) in [
            ("digital click", input.click.bound_sources(&session)?),
            ("analogue trigger", input.trigger.bound_sources(&session)?),
            ("digital grab", input.grab.bound_sources(&session)?),
            ("analogue squeeze", input.squeeze.bound_sources(&session)?),
            ("summon", input.summon.bound_sources(&session)?),
        ] {
            let paths = sources
                .into_iter()
                .map(|path| instance.path_to_string(path))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            eprintln!("{name}: {}", paths.join(", "));
        }
        ensure!(
            !input.click.bound_sources(&session)?.is_empty()
                || !input.trigger.bound_sources(&session)?.is_empty(),
            "No trigger source resolved on connected controllers"
        );
        ensure!(
            !input.grab.bound_sources(&session)?.is_empty()
                || !input.squeeze.bound_sources(&session)?.is_empty(),
            "No grab source resolved on connected controllers"
        );
        session.request_exit()?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Some(xr::Event::SessionStateChanged(event)) = instance.poll_event(&mut events)?
                && event.state() == xr::SessionState::STOPPING
            {
                session.end()?;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
    #[test]
    #[ignore = "Explicit live check: create and destroy a hidden overlay session; never begin or submit frames"]
    fn running_monado_accepts_hidden_vulkan_overlay_session() -> Result<()> {
        let entry = super::super::openxr_runtime::entry()?;
        let supported = entry.enumerate_extensions()?;
        ensure!(
            supported.extx_overlay && supported.khr_vulkan_enable2,
            "Required overlay extensions unavailable"
        );
        let extensions = overlay_extensions(&supported)?;
        let instance = entry.create_instance(
            &xr::ApplicationInfo {
                application_name: "Virtual Spatial Mic connection check",
                ..Default::default()
            },
            &extensions,
            &[],
            &(),
        )?;
        let system = instance.system(xr::FormFactor::HEAD_MOUNTED_DISPLAY)?;
        let gpu = graphics(&instance, system)?;
        eprintln!(
            "Runtime: {}; GPU: {}",
            instance.properties()?.runtime_name,
            gpu.name()
        );
        let (session, wait, stream) = overlay_session(&instance, system, gpu)?;
        eprintln!(
            "Steam Frame native interaction enabled: {}",
            !extensions.other.is_empty()
        );
        let input = Input::new(
            &instance,
            &session,
            &Settings::default(),
            !extensions.other.is_empty(),
        )?;
        drop(input);
        drop((stream, wait, session));
        eprintln!(
            "Hidden Vulkan overlay session and controller actions created and destroyed; no begin/frame submission"
        );
        Ok(())
    }
    #[test]
    fn default_summon_does_not_bind_reserved_system_buttons() {
        let settings = Settings::default();
        assert_eq!(
            summon_binding("oculus/touch_controller", &settings).unwrap(),
            "/user/hand/left/input/y/click"
        );
        assert!(
            summon_binding(
                "valve/index_controller",
                &Settings {
                    button: SummonButton::Menu,
                    ..settings
                }
            )
            .is_none()
        );
    }
}
