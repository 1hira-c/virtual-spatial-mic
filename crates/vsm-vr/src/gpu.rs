//! Offscreen Vulkan rendering. No desktop surface, frame readback, or shared
//! graphics context is used by the overlay.
use anyhow::{Result, ensure};
use ash::vk;
#[cfg(target_os = "linux")]
use ash::vk::Handle;
use std::{ffi::CString, sync::Arc};
use vsm_ui::egui;

pub(crate) struct Instance {
    pub _entry: ash::Entry,
    pub raw: ash::Instance,
}
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            self.raw.destroy_instance(None);
        }
    }
}
impl Instance {
    pub fn create(extensions: &[CString]) -> Result<Arc<Self>> {
        let entry = unsafe { ash::Entry::load()? };
        let names: Vec<_> = extensions.iter().map(|name| name.as_ptr()).collect();
        let app = vk::ApplicationInfo::default()
            .application_name(c"Virtual Spatial Mic")
            .api_version(vk::API_VERSION_1_1);
        let info = vk::InstanceCreateInfo::default()
            .application_info(&app)
            .enabled_extension_names(&names);
        let raw = unsafe { entry.create_instance(&info, None)? };
        Ok(Arc::new(Self { _entry: entry, raw }))
    }
}
pub(crate) struct Device {
    pub instance: Arc<Instance>,
    pub physical: vk::PhysicalDevice,
    pub raw: ash::Device,
    pub queue: vk::Queue,
    pub family: u32,
}
impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            let _ = self.raw.device_wait_idle();
            self.raw.destroy_device(None);
        }
    }
}
pub(crate) fn graphics_family(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
) -> Result<u32> {
    unsafe { instance.get_physical_device_queue_family_properties(physical) }
        .iter()
        .position(|family| family.queue_flags.contains(vk::QueueFlags::GRAPHICS))
        .map(|index| index as u32)
        .ok_or_else(|| anyhow::anyhow!("VR GPUにgraphics queueがありません"))
}
impl Device {
    pub fn create(
        instance: Arc<Instance>,
        physical: vk::PhysicalDevice,
        extensions: &[CString],
    ) -> Result<Arc<Self>> {
        let family = graphics_family(&instance.raw, physical)?;
        let names: Vec<_> = extensions.iter().map(|name| name.as_ptr()).collect();
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&[1.])];
        let info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_extension_names(&names);
        let raw = unsafe { instance.raw.create_device(physical, &info, None)? };
        Ok(Self::from_raw(instance, physical, raw, family))
    }
    pub fn from_raw(
        instance: Arc<Instance>,
        physical: vk::PhysicalDevice,
        raw: ash::Device,
        family: u32,
    ) -> Arc<Self> {
        let queue = unsafe { raw.get_device_queue(family, 0) };
        Arc::new(Self {
            instance,
            physical,
            raw,
            queue,
            family,
        })
    }
    pub fn name(&self) -> String {
        let properties = unsafe {
            self.instance
                .raw
                .get_physical_device_properties(self.physical)
        };
        unsafe { std::ffi::CStr::from_ptr(properties.device_name.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    }
}

pub(crate) struct Painter {
    pub gpu: Arc<Device>,
    pub pass: vk::RenderPass,
    pub format: vk::Format,
    pub size: [u32; 2],
    renderer: Option<egui_ash_renderer::Renderer<egui_ash_renderer::allocator::DefaultAllocator>>,
    pool: vk::CommandPool,
    command: vk::CommandBuffer,
    fence: vk::Fence,
    #[cfg(test)]
    pub timings: [std::time::Duration; 3],
}
impl Painter {
    #[cfg(test)]
    pub fn readback_for_test(&mut self, target: &Target) -> Result<Vec<u8>> {
        struct Staging {
            device: ash::Device,
            buffer: vk::Buffer,
            memory: vk::DeviceMemory,
        }
        impl Drop for Staging {
            fn drop(&mut self) {
                unsafe {
                    self.device.destroy_buffer(self.buffer, None);
                    self.device.free_memory(self.memory, None);
                }
            }
        }
        let device = &self.gpu.raw;
        let size = u64::from(self.size[0]) * u64::from(self.size[1]) * 4;
        let mut staging = Staging {
            device: device.clone(),
            buffer: vk::Buffer::null(),
            memory: vk::DeviceMemory::null(),
        };
        unsafe {
            staging.buffer = device.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size)
                    .usage(vk::BufferUsageFlags::TRANSFER_DST)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )?;
            let required = device.get_buffer_memory_requirements(staging.buffer);
            let types = self
                .gpu
                .instance
                .raw
                .get_physical_device_memory_properties(self.gpu.physical);
            let flags =
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let index = (0..types.memory_type_count)
                .find(|index| {
                    required.memory_type_bits & (1 << index) != 0
                        && types.memory_types[*index as usize]
                            .property_flags
                            .contains(flags)
                })
                .ok_or_else(|| anyhow::anyhow!("No coherent readback memory"))?;
            staging.memory = device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(required.size)
                    .memory_type_index(index),
                None,
            )?;
            device.bind_buffer_memory(staging.buffer, staging.memory, 0)?;
            device.reset_command_buffer(self.command, vk::CommandBufferResetFlags::empty())?;
            device.begin_command_buffer(
                self.command,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            let region = vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width: self.size[0],
                    height: self.size[1],
                    depth: 1,
                });
            device.cmd_copy_image_to_buffer(
                self.command,
                target.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                staging.buffer,
                &[region],
            );
            device.cmd_pipeline_barrier(
                self.command,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &[vk::MemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(vk::AccessFlags::HOST_READ)],
                &[],
                &[],
            );
            device.end_command_buffer(self.command)?;
            device.queue_submit(
                self.gpu.queue,
                &[vk::SubmitInfo::default().command_buffers(&[self.command])],
                vk::Fence::null(),
            )?;
            device.queue_wait_idle(self.gpu.queue)?;
            let mapped = device.map_memory(staging.memory, 0, size, vk::MemoryMapFlags::empty())?;
            let pixels = std::slice::from_raw_parts(mapped.cast::<u8>(), size as usize).to_vec();
            device.unmap_memory(staging.memory);
            Ok(pixels)
        }
    }
    pub fn new(
        gpu: Arc<Device>,
        format: vk::Format,
        final_layout: vk::ImageLayout,
        size: [u32; 2],
    ) -> Result<Self> {
        let mut painter = Self {
            gpu,
            pass: vk::RenderPass::null(),
            format,
            size,
            renderer: None,
            pool: vk::CommandPool::null(),
            command: vk::CommandBuffer::null(),
            fence: vk::Fence::null(),
            #[cfg(test)]
            timings: Default::default(),
        };
        let device = &painter.gpu.raw;
        let attachments = [vk::AttachmentDescription::default()
            .format(format)
            .samples(vk::SampleCountFlags::TYPE_1)
            .load_op(vk::AttachmentLoadOp::CLEAR)
            .store_op(vk::AttachmentStoreOp::STORE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .final_layout(final_layout)];
        let colors = [vk::AttachmentReference {
            attachment: 0,
            layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        }];
        let subpasses = [vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&colors)];
        let dependencies = [
            vk::SubpassDependency::default()
                .src_subpass(vk::SUBPASS_EXTERNAL)
                .dst_subpass(0)
                .src_stage_mask(vk::PipelineStageFlags::ALL_COMMANDS)
                .dst_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
                .src_access_mask(vk::AccessFlags::MEMORY_READ)
                .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE),
            vk::SubpassDependency::default()
                .src_subpass(0)
                .dst_subpass(vk::SUBPASS_EXTERNAL)
                .src_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
                .dst_stage_mask(vk::PipelineStageFlags::ALL_COMMANDS)
                .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                .dst_access_mask(vk::AccessFlags::MEMORY_READ),
        ];
        unsafe {
            painter.pass = device.create_render_pass(
                &vk::RenderPassCreateInfo::default()
                    .attachments(&attachments)
                    .subpasses(&subpasses)
                    .dependencies(&dependencies),
                None,
            )?;
            painter.pool = device.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(painter.gpu.family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )?;
            painter.command = device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(painter.pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )?[0];
            painter.fence = device.create_fence(
                &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                None,
            )?;
        }
        painter.renderer = Some(egui_ash_renderer::Renderer::with_default_allocator(
            &painter.gpu.instance.raw,
            painter.gpu.physical,
            device.clone(),
            egui_ash_renderer::RenderMode::RenderPass(painter.pass),
            egui_ash_renderer::Options {
                srgb_framebuffer: matches!(
                    format,
                    vk::Format::R8G8B8A8_SRGB | vk::Format::B8G8R8A8_SRGB
                ),
                ..Default::default()
            },
        )?);
        Ok(painter)
    }
    pub fn draw(
        &mut self,
        target: &Target,
        context: &egui::Context,
        mut output: egui::FullOutput,
    ) -> Result<()> {
        #[cfg(test)]
        let started = std::time::Instant::now();
        // Drain deltas even on an error, as egui owns no GPU resources and its
        // debug drop check otherwise hides the original Vulkan error.
        let updates = std::mem::take(&mut output.textures_delta.set);
        let frees: Vec<_> = output.textures_delta.free.drain().collect();
        let primitives = context.tessellate(output.shapes, output.pixels_per_point);
        #[cfg(test)]
        {
            self.timings[0] = started.elapsed();
        }
        let device = &self.gpu.raw;
        unsafe {
            device.wait_for_fences(&[self.fence], true, 5_000_000_000)?;
        }
        let renderer = self.renderer.as_mut().unwrap();
        for (id, deltas) in updates {
            for delta in deltas {
                renderer.set_texture(self.gpu.queue, self.pool, id, &delta)?;
            }
        }
        #[cfg(test)]
        {
            self.timings[1] = started.elapsed() - self.timings[0];
        }
        let extent = vk::Extent2D {
            width: self.size[0],
            height: self.size[1],
        };
        unsafe {
            device.reset_command_buffer(self.command, vk::CommandBufferResetFlags::empty())?;
            device.begin_command_buffer(
                self.command,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            let clear = [vk::ClearValue {
                color: vk::ClearColorValue {
                    float32: [0., 0., 0., 0.],
                },
            }];
            let info = vk::RenderPassBeginInfo::default()
                .render_pass(self.pass)
                .framebuffer(target.framebuffer)
                .render_area(vk::Rect2D {
                    offset: vk::Offset2D::default(),
                    extent,
                })
                .clear_values(&clear);
            device.cmd_begin_render_pass(self.command, &info, vk::SubpassContents::INLINE);
            renderer.cmd_draw(self.command, extent, output.pixels_per_point, &primitives)?;
            device.cmd_end_render_pass(self.command);
            device.end_command_buffer(self.command)?;
            device.reset_fences(&[self.fence])?;
            let buffers = [self.command];
            device.queue_submit(
                self.gpu.queue,
                &[vk::SubmitInfo::default().command_buffers(&buffers)],
                self.fence,
            )?;
            // A completed fence is required before handing a swapchain image
            // back to OpenXR, and before freeing egui's previous textures.
            device.wait_for_fences(&[self.fence], true, 5_000_000_000)?;
        }
        for id in frees {
            renderer.free_texture(id)?;
        }
        #[cfg(test)]
        {
            self.timings[2] = started.elapsed() - self.timings[0] - self.timings[1];
        }
        Ok(())
    }
}
impl Drop for Painter {
    fn drop(&mut self) {
        unsafe {
            let device = &self.gpu.raw;
            let _ = device.device_wait_idle();
            self.renderer.take();
            device.destroy_fence(self.fence, None);
            device.destroy_command_pool(self.pool, None);
            device.destroy_render_pass(self.pass, None);
        }
    }
}

pub(crate) struct Target {
    gpu: Arc<Device>,
    pub image: vk::Image,
    view: vk::ImageView,
    framebuffer: vk::Framebuffer,
    memory: Option<vk::DeviceMemory>,
}
impl Target {
    pub fn owned(painter: &Painter) -> Result<Self> {
        let gpu = painter.gpu.clone();
        let mut target = Self {
            gpu,
            image: vk::Image::null(),
            view: vk::ImageView::null(),
            framebuffer: vk::Framebuffer::null(),
            memory: Some(vk::DeviceMemory::null()),
        };
        unsafe {
            target.image = target.gpu.raw.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(painter.format)
                    .extent(vk::Extent3D {
                        width: painter.size[0],
                        height: painter.size[1],
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(
                        vk::ImageUsageFlags::COLOR_ATTACHMENT
                            | vk::ImageUsageFlags::SAMPLED
                            | vk::ImageUsageFlags::TRANSFER_SRC
                            | vk::ImageUsageFlags::TRANSFER_DST,
                    )
                    .sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .initial_layout(vk::ImageLayout::UNDEFINED),
                None,
            )?;
            let required = target.gpu.raw.get_image_memory_requirements(target.image);
            let memory = target
                .gpu
                .instance
                .raw
                .get_physical_device_memory_properties(target.gpu.physical);
            let index = (0..memory.memory_type_count).find(|index| {
                required.memory_type_bits & (1 << index) != 0
                    && memory.memory_types[*index as usize]
                        .property_flags
                        .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            });
            ensure!(index.is_some(), "VR texture GPU memory unavailable");
            target.memory = Some(
                target.gpu.raw.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(required.size)
                        .memory_type_index(index.unwrap()),
                    None,
                )?,
            );
            target
                .gpu
                .raw
                .bind_image_memory(target.image, target.memory.unwrap(), 0)?;
        }
        target.attach(painter)?;
        Ok(target)
    }
    #[cfg(target_os = "linux")]
    pub fn swapchain(painter: &Painter, image: u64) -> Result<Self> {
        let mut target = Self {
            gpu: painter.gpu.clone(),
            image: vk::Image::from_raw(image),
            view: vk::ImageView::null(),
            framebuffer: vk::Framebuffer::null(),
            memory: None,
        };
        target.attach(painter)?;
        Ok(target)
    }
    fn attach(&mut self, painter: &Painter) -> Result<()> {
        unsafe {
            self.view = self.gpu.raw.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(self.image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(painter.format)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    }),
                None,
            )?;
            self.framebuffer = self.gpu.raw.create_framebuffer(
                &vk::FramebufferCreateInfo::default()
                    .render_pass(painter.pass)
                    .attachments(&[self.view])
                    .width(painter.size[0])
                    .height(painter.size[1])
                    .layers(1),
                None,
            )?;
        }
        Ok(())
    }
}
impl Drop for Target {
    fn drop(&mut self) {
        unsafe {
            let _ = self.gpu.raw.device_wait_idle();
            self.gpu.raw.destroy_framebuffer(self.framebuffer, None);
            self.gpu.raw.destroy_image_view(self.view, None);
            if let Some(memory) = self.memory {
                self.gpu.raw.destroy_image(self.image, None);
                self.gpu.raw.free_memory(memory, None);
            }
        }
    }
}
