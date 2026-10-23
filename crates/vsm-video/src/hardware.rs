//! DXGI-backed Media Foundation encoder input on the capture adapter.
use crate::VideoEncoderInfo;
use anyhow::{Context, Result, ensure};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::{
    Win32::{
        Foundation::{ERROR_NOT_FOUND, HMODULE},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        Media::MediaFoundation::*,
        System::Com::{CLSCTX_INPROC_SERVER, CoGetClassObject, CoTaskMemFree, IClassFactory},
    },
    core::Interface,
};

pub(super) struct Hardware {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    manager: IMFDXGIDeviceManager,
    adapter: DXGI_ADAPTER_DESC1,
    candidates: Vec<(String, String, windows::core::GUID)>,
    registration: Option<LocalRegistration>,
}
impl Hardware {
    pub fn open(capture_device: Option<&ID3D11Device>) -> Result<Self> {
        let adapters = if let Some(device) = capture_device {
            let dxgi: IDXGIDevice = device.cast()?;
            vec![unsafe { dxgi.GetAdapter()? }.cast::<IDXGIAdapter1>()?]
        } else {
            let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
            let mut adapters = Vec::new();
            for index in 0..16 {
                let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
                    break;
                };
                let desc = unsafe { adapter.GetDesc1()? };
                if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 {
                    adapters.push((desc.DedicatedVideoMemory, adapter));
                }
            }
            adapters.sort_by_key(|(memory, _)| std::cmp::Reverse(*memory));
            adapters.into_iter().map(|(_, adapter)| adapter).collect()
        };
        let mut failures = Vec::new();
        for adapter in adapters {
            let attempt = (|| -> Result<Self> {
                let desc = unsafe { adapter.GetDesc1()? };
                let candidates = enumerate(&desc)?;
                ensure!(
                    !candidates.is_empty(),
                    "No hardware H264 encoder on capture adapter"
                );
                let (mut device, mut context) = (None, None);
                unsafe {
                    D3D11CreateDevice(
                        &adapter,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )?;
                }
                let device = device.context("Missing encoder D3D11 device")?;
                let context = context.context("Missing encoder D3D11 context")?;
                let multithread: ID3D11Multithread = context.cast()?;
                unsafe {
                    let _ = multithread.SetMultithreadProtected(true);
                }
                let (mut token, mut manager) = (0, None);
                unsafe {
                    MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
                    manager
                        .as_ref()
                        .context("Missing DXGI device manager")?
                        .ResetDevice(&device, token)?;
                }
                let registration = LocalRegistration::new(&candidates[0].2, &candidates[0].1)?;
                Ok(Self {
                    device,
                    context,
                    manager: manager.unwrap(),
                    adapter: desc,
                    candidates,
                    registration: Some(registration),
                })
            })();
            match attempt {
                Ok(hardware) => return Ok(hardware),
                Err(error) => failures.push(format!("{error:#}")),
            }
        }
        anyhow::bail!("Hardware H264 setup: {}", failures.join("; "))
    }
    pub fn release_registration(&mut self) -> Result<()> {
        if let Some(registration) = &mut self.registration {
            registration.unregister()?;
        }
        self.registration.take();
        Ok(())
    }
    pub fn ensure_registration_available() -> Result<()> {
        ensure!(
            !REGISTRATION_UNCERTAIN.load(Ordering::Acquire),
            "映像エンコーダーのプロセス内登録を解除できませんでした。新しい録画を開始するにはVSMを再起動してください"
        );
        Ok(())
    }
    pub fn configure(&self, attributes: &IMFAttributes) -> Result<()> {
        unsafe {
            attributes.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &self.manager)?;
            attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            attributes.SetUINT32(&MF_READWRITE_D3D_OPTIONAL, 0)?;
            attributes.SetUINT32(&MF_LOW_LATENCY, 1)?;
        }
        Ok(())
    }
    pub fn info(&self, writer: &IMFSinkWriter, stream: u32) -> Result<VideoEncoderInfo> {
        let ex: IMFSinkWriterEx = writer.cast()?;
        for index in 0..8 {
            let mut transform = None;
            let mut category = windows::core::GUID::zeroed();
            if unsafe {
                ex.GetTransformForStream(stream, index, Some(&mut category), &mut transform)
            }
            .is_err()
            {
                break;
            }
            if category != MFT_CATEGORY_VIDEO_ENCODER {
                continue;
            }
            let attributes = unsafe {
                transform
                    .context("Missing video transform")?
                    .GetAttributes()?
            };
            let url = string(&attributes, &MFT_ENUM_HARDWARE_URL_Attribute)?;
            let name = self
                .candidates
                .iter()
                .find(|(candidate, _, _)| *candidate == url)
                .map(|(_, name, _)| name.clone())
                .context("Selected hardware encoder does not match the capture adapter")?;
            ensure!(
                unsafe { attributes.GetUINT32(&MF_SA_D3D11_AWARE) }.unwrap_or(0) == 1,
                "Selected hardware MFT does not support D3D11 input"
            );
            return Ok(VideoEncoderInfo {
                backend: "media_foundation_hardware",
                name,
                fallback_reason: None,
                adapter: Some(
                    String::from_utf16_lossy(&self.adapter.Description)
                        .trim_end_matches('\0')
                        .to_owned(),
                ),
                adapter_luid: Some(format!(
                    "{:08x}:{:08x}",
                    self.adapter.AdapterLuid.HighPart as u32, self.adapter.AdapterLuid.LowPart
                )),
            });
        }
        anyhow::bail!("Sink writer did not select a hardware video encoder")
    }

    pub fn sample(&self, bytes: &[u8], width: u32, height: u32) -> Result<IMFSample> {
        ensure!(
            bytes.len() == width as usize * height as usize * 3 / 2,
            "Malformed NV12 input"
        );
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_VIDEO_ENCODER.0 as u32,
            ..Default::default()
        };
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: bytes.as_ptr().cast(),
            SysMemPitch: width,
            SysMemSlicePitch: bytes.len() as u32,
        };
        let mut texture = None;
        unsafe {
            self.device
                .CreateTexture2D(&desc, Some(&data), Some(&mut texture))?;
            let texture = texture.context("Missing encoder NV12 texture")?;
            self.context.Flush();
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &texture, 0, false)?;
            buffer.SetCurrentLength(bytes.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            Ok(sample)
        }
    }
}

static REGISTRATION_UNCERTAIN: AtomicBool = AtomicBool::new(false);

struct LocalRegistration {
    factory: Option<IClassFactory>,
}
impl LocalRegistration {
    fn new(clsid: &windows::core::GUID, name: &str) -> Result<Self> {
        let wide: Vec<_> = name.encode_utf16().chain(Some(0)).collect();
        let input = [MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        }];
        let output = [MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        }];
        unsafe {
            let factory: IClassFactory = CoGetClassObject(clsid, CLSCTX_INPROC_SERVER, None)?;
            MFTRegisterLocal(
                &factory,
                &MFT_CATEGORY_VIDEO_ENCODER,
                windows::core::PCWSTR(wide.as_ptr()),
                MFT_ENUM_FLAG_HARDWARE.0 as u32,
                Some(&input),
                Some(&output),
            )?;
            Ok(Self {
                factory: Some(factory),
            })
        }
    }
}
impl LocalRegistration {
    fn unregister(&mut self) -> Result<()> {
        let Some(factory) = &self.factory else {
            return Ok(());
        };
        match unsafe { MFTUnregisterLocal(factory) } {
            Ok(()) => {}
            Err(error) if error.code() == windows::core::HRESULT::from_win32(ERROR_NOT_FOUND.0) => {
            }
            Err(error) => {
                // A local MFT can bypass the writer's hardware-disable flag.
                // Never call the fallback software until removal is certain.
                REGISTRATION_UNCERTAIN.store(true, Ordering::Release);
                return Err(error).context(
                    "映像エンコーダーのプロセス内登録を解除できません。VSMを再起動してください",
                );
            }
        }
        self.factory.take();
        Ok(())
    }
}
impl Drop for LocalRegistration {
    fn drop(&mut self) {
        let _ = self.unregister();
    }
}

pub(super) fn software_info(
    writer: &IMFSinkWriter,
    stream: u32,
    fallback_reason: Option<String>,
) -> Result<VideoEncoderInfo> {
    let ex: IMFSinkWriterEx = writer.cast()?;
    for index in 0..8 {
        let mut transform = None;
        let mut category = windows::core::GUID::zeroed();
        if unsafe { ex.GetTransformForStream(stream, index, Some(&mut category), &mut transform) }
            .is_err()
        {
            break;
        }
        if category != MFT_CATEGORY_VIDEO_ENCODER {
            continue;
        }
        let attributes = unsafe {
            transform
                .context("Missing software video transform")?
                .GetAttributes()?
        };
        match unsafe { attributes.GetItemType(&MFT_ENUM_HARDWARE_URL_Attribute) } {
            Err(error) if error.code() == MF_E_ATTRIBUTENOTFOUND => {
                return Ok(VideoEncoderInfo {
                    backend: "media_foundation_software",
                    name: "Media Foundation H.264 (software)".into(),
                    adapter: None,
                    adapter_luid: None,
                    fallback_reason,
                });
            }
            Ok(_) => anyhow::bail!("Software fallback unexpectedly selected a hardware encoder"),
            Err(error) => return Err(error).context("Could not classify the video encoder"),
        }
    }
    anyhow::bail!("Software video encoder was not found in the writer topology")
}
fn string(attributes: &IMFAttributes, key: &windows::core::GUID) -> Result<String> {
    unsafe {
        let length = attributes.GetStringLength(key)?;
        let mut value = vec![0u16; length as usize + 1];
        attributes.GetString(key, &mut value, None)?;
        Ok(String::from_utf16_lossy(&value[..length as usize]))
    }
}

fn enumerate(adapter: &DXGI_ADAPTER_DESC1) -> Result<Vec<(String, String, windows::core::GUID)>> {
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.unwrap();
        let luid = std::slice::from_raw_parts(
            (&adapter.AdapterLuid as *const windows::Win32::Foundation::LUID).cast::<u8>(),
            std::mem::size_of::<windows::Win32::Foundation::LUID>(),
        );
        attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, luid)?;
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let (mut list, mut count) = (std::ptr::null_mut(), 0);
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &attributes,
            &mut list,
            &mut count,
        )?;
        let activations: Vec<_> = if list.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts_mut(list, count as usize)
                .iter_mut()
                .filter_map(Option::take)
                .collect()
        };
        CoTaskMemFree(Some(list.cast()));
        let mut candidates = Vec::new();
        for activation in activations {
            let name = string(&activation, &MFT_FRIENDLY_NAME_Attribute)?;
            let url = string(&activation, &MFT_ENUM_HARDWARE_URL_Attribute)?;
            candidates.push((
                url,
                name,
                activation.GetGUID(&MFT_TRANSFORM_CLSID_Attribute)?,
            ));
        }
        Ok(candidates)
    }
}
