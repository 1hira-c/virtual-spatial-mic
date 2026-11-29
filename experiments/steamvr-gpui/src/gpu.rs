use crate::model::Shared;
use crate::openvr::Overlay;
use anyhow::{Context, Result};
use std::{
    fs::OpenOptions,
    io::Write,
    mem::size_of,
    path::Path,
    sync::{Arc, atomic::Ordering},
};
use windows::{
    Win32::{
        Graphics::{Direct3D11::*, Dxgi::IDXGIDevice},
        System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        System::Threading::GetCurrentProcess,
    },
    core::Interface,
};

pub struct Output {
    texture: Option<ID3D11Texture2D>,
    size: [u32; 2],
    device_id: usize,
    pub overlay: Overlay,
    pub shared: Arc<Shared>,
    pub snapshot_path: std::path::PathBuf,
}
impl Output {
    pub fn new(shared: Arc<Shared>, overlay: Overlay, snapshot_path: std::path::PathBuf) -> Self {
        Self {
            texture: None,
            size: [0, 0],
            device_id: 0,
            overlay,
            shared,
            snapshot_path,
        }
    }
    pub fn submit(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
    ) -> Result<()> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { source.GetDesc(&mut desc) };
        let scale = self.shared.metrics.lock().unwrap().scale_factor;
        let width = (crate::model::WIDTH * scale).round() as u32;
        let height = (crate::model::HEIGHT * scale).round() as u32;
        anyhow::ensure!(
            width > 0 && height > 0 && width <= desc.Width && height <= desc.Height,
            "Panel does not fit GPU target"
        );
        if self.texture.is_none()
            || self.size != [width, height]
            || self.device_id != device.as_raw() as usize
        {
            self.texture = None;
            let mut out = desc;
            out.Width = width;
            out.Height = height;
            out.Usage = D3D11_USAGE_DEFAULT;
            out.CPUAccessFlags = 0;
            out.BindFlags = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
            out.MiscFlags = D3D11_RESOURCE_MISC_SHARED.0 as u32;
            unsafe { device.CreateTexture2D(&out, None, Some(&mut self.texture))? };
            self.size = [width, height];
            self.device_id = device.as_raw() as usize;
            let gpu = device.cast::<IDXGIDevice>()?;
            let adapter = unsafe { gpu.GetAdapter()? };
            let adapter_desc = unsafe { adapter.GetDesc()? };
            self.overlay.set_adapter_luid(
                adapter_desc.AdapterLuid.LowPart,
                adapter_desc.AdapterLuid.HighPart,
            );
        }
        let target = self.texture.as_ref().context("Missing output texture")?;
        let region = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: width,
            bottom: height,
            back: 1,
        };
        unsafe {
            context.CopySubresourceRegion(target, 0, 0, 0, 0, source, 0, Some(&region));
            context.Flush();
        }
        {
            let mut m = self.shared.metrics.lock().unwrap();
            m.frames += 1;
            m.gpu_copies += 1;
            m.texture_size = self.size;
        }
        self.overlay.submit(target, self.size)?;
        if self.shared.snapshot.swap(false, Ordering::Relaxed) {
            let mut target_desc = desc;
            target_desc.Width = width;
            target_desc.Height = height;
            self.snapshot(device, context, target, &target_desc)?;
        }
        Ok(())
    }
    fn snapshot(
        &self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
    ) -> Result<()> {
        let mut staging = None;
        let mut d = *desc;
        d.Usage = D3D11_USAGE_STAGING;
        d.BindFlags = 0;
        d.MiscFlags = 0;
        d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        unsafe { device.CreateTexture2D(&d, None, Some(&mut staging))? };
        let staging = staging.context("Missing staging texture")?;
        unsafe { context.CopyResource(&staging, source) };
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))? };
        let result = (|| {
            let stride = desc.Width as usize * 4;
            let mut bgra = Vec::with_capacity(stride * desc.Height as usize);
            for row in 0..desc.Height as usize {
                let line = unsafe {
                    std::slice::from_raw_parts(
                        map.pData.cast::<u8>().add(row * map.RowPitch as usize),
                        stride,
                    )
                };
                bgra.extend_from_slice(line);
            }
            let path = if self.snapshot_path.exists() {
                let n = self.shared.metrics.lock().unwrap().frames;
                self.snapshot_path.with_file_name(format!(
                    "{}-{n}.bmp",
                    self.snapshot_path.file_stem().unwrap().to_string_lossy()
                ))
            } else {
                self.snapshot_path.clone()
            };
            save_bmp(&path, desc.Width, desc.Height, &bgra)?;
            self.shared
                .metrics
                .lock()
                .unwrap()
                .snapshots
                .push(path.file_name().unwrap().to_string_lossy().into_owned());
            Ok::<_, anyhow::Error>(())
        })();
        unsafe { context.Unmap(&staging, 0) };
        result?;
        self.shared.metrics.lock().unwrap().cpu_readbacks += 1;
        Ok(())
    }
}
fn save_bmp(path: &Path, width: u32, height: u32, bgra: &[u8]) -> Result<()> {
    let bytes = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .context("Image too large")?;
    let mut header = Vec::new();
    header.extend_from_slice(b"BM");
    header.extend_from_slice(&(54 + bytes).to_le_bytes());
    header.extend_from_slice(&[0; 4]);
    header.extend_from_slice(&54u32.to_le_bytes());
    header.extend_from_slice(&40u32.to_le_bytes());
    header.extend_from_slice(&(width as i32).to_le_bytes());
    header.extend_from_slice(&(-(height as i32)).to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes());
    header.extend_from_slice(&32u16.to_le_bytes());
    header.extend_from_slice(&[0; 24]);
    let mut f = OpenOptions::new().create_new(true).write(true).open(path)?;
    f.write_all(&header)?;
    f.write_all(bgra)?;
    Ok(())
}
pub fn memory_sample() -> Result<u64> {
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    counters.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )?
    };
    Ok(counters.WorkingSetSize as u64)
}

pub fn cpu_seconds() -> Result<f64> {
    use windows::Win32::{Foundation::FILETIME, System::Threading::GetProcessTimes};
    let mut creation = FILETIME::default();
    let mut end = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut end,
            &mut kernel,
            &mut user,
        )?
    };
    let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    Ok((ticks(kernel) + ticks(user)) as f64 / 10_000_000.)
}
