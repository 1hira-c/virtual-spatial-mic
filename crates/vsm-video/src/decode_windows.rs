use super::*;
use crate::mp4_tracks::MicrophoneView;
use anyhow::ensure;
#[path = "microphone_stream.rs"]
mod microphone_stream;
use windows::{
    Win32::{
        Media::MediaFoundation::*,
        System::Com::{
            COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, StructuredStorage::PROPVARIANT,
        },
    },
    core::PCWSTR,
};

struct Com;
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}
struct Media;
impl Drop for Media {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}
pub struct Decoder {
    reader: IMFSourceReader,
    stream: u32,
    audio: bool,
    duration: f64,
    _media: Media,
    _com: Com,
}
impl Decoder {
    pub fn open(path: &Path, audio: bool) -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        }
        let com = Com;
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        }
        let media = Media;
        use std::os::windows::ffi::OsStrExt;
        let wide_path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 2)?;
            let attributes = attributes.unwrap();
            attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            // Session paths can have a verbatim prefix. Open the local file directly
            // so the Media Foundation URL resolver does not interpret it as a host.
            let file = MFCreateFile(
                MF_ACCESSMODE_READ,
                MF_OPENMODE_FAIL_IF_NOT_EXIST,
                MF_FILEFLAGS_NONE,
                PCWSTR(wide_path.as_ptr()),
            )?;
            // Media Foundation can reorder audio streams and omit their labels.
            let view = if audio {
                MicrophoneView::for_path(path)
            } else {
                MicrophoneView::default()
            };
            let bytes = if view.hides_tracks() {
                microphone_stream::mask_tracks(&file, view)?
            } else {
                file
            };
            let reader = MFCreateSourceReaderFromByteStream(&bytes, &attributes)?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            let stream = if audio {
                MF_SOURCE_READER_FIRST_AUDIO_STREAM
            } else {
                MF_SOURCE_READER_FIRST_VIDEO_STREAM
            }
            .0 as u32;
            reader.SetStreamSelection(stream, true)?;
            let format = MFCreateMediaType()?;
            format.SetGUID(
                &MF_MT_MAJOR_TYPE,
                if audio {
                    &MFMediaType_Audio
                } else {
                    &MFMediaType_Video
                },
            )?;
            format.SetGUID(
                &MF_MT_SUBTYPE,
                if audio {
                    &MFAudioFormat_Float
                } else {
                    &MFVideoFormat_RGB32
                },
            )?;
            if audio {
                format.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 32)?;
                format.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
                format.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000)?;
            }
            reader.SetCurrentMediaType(stream, None, &format)?;
            let duration = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|value| u64::try_from(&value).ok())
                .unwrap_or(0) as f64
                / 1e7;
            Ok(Self {
                reader,
                stream,
                audio,
                duration,
                _media: media,
                _com: com,
            })
        }
    }
    pub fn duration(&self) -> f64 {
        self.duration
    }
    pub fn seek(&mut self, seconds: f64) -> Result<()> {
        ensure!(
            seconds.is_finite() && seconds >= 0.,
            "Invalid media position"
        );
        unsafe {
            self.reader.SetCurrentPosition(
                &windows::core::GUID::zeroed(),
                &PROPVARIANT::from((seconds * 1e7) as i64),
            )?;
        }
        Ok(())
    }
    pub fn next_frame(&mut self) -> Result<Option<DecodedFrame>> {
        unsafe {
            loop {
                let mut flags = 0;
                let mut time = 0;
                let mut sample = None;
                self.reader.ReadSample(
                    self.stream,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut time),
                    Some(&mut sample),
                )?;
                if let Some(sample) = sample {
                    let buffer = sample.ConvertToContiguousBuffer()?;
                    let mut pointer = std::ptr::null_mut();
                    let mut length = 0;
                    buffer.Lock(&mut pointer, None, Some(&mut length))?;
                    if length == 0 {
                        buffer.Unlock()?;
                        continue;
                    }
                    if pointer.is_null() || length > 64 * 1024 * 1024 {
                        buffer.Unlock()?;
                        anyhow::bail!("Invalid decoded media buffer");
                    }
                    let copied = std::slice::from_raw_parts(pointer, length as usize).to_vec();
                    buffer.Unlock()?;
                    let seconds = time as f64 / 1e7;
                    return Ok(Some(if self.audio {
                        ensure!(copied.len() % 8 == 0, "Invalid decoded PCM");
                        DecodedFrame::Audio {
                            seconds,
                            samples: copied
                                .chunks_exact(4)
                                .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
                                .collect(),
                        }
                    } else {
                        let format = self.reader.GetCurrentMediaType(self.stream)?;
                        let size = format.GetUINT64(&MF_MT_FRAME_SIZE)?;
                        let (width, height) = ((size >> 32) as u32, size as u32);
                        let stride =
                            format.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(width * 4) as i32;
                        ensure!(
                            width > 0 && height > 0 && width <= 16384 && height <= 16384,
                            "Invalid decoded video size"
                        );
                        let pitch = stride.unsigned_abs() as usize;
                        ensure!(
                            pitch >= width as usize * 4 && copied.len() >= pitch * height as usize,
                            "Invalid decoded video stride"
                        );
                        let factor = (960. / width.max(height) as f64).min(1.);
                        let (w, h) = (
                            ((width as f64 * factor) as u32).max(1),
                            ((height as f64 * factor) as u32).max(1),
                        );
                        let mut bgra = vec![0; (w * h * 4) as usize];
                        for y in 0..h {
                            for x in 0..w {
                                let row = y * height / h;
                                let row = if stride < 0 { height - 1 - row } else { row };
                                let from = row as usize * pitch + (x * width / w * 4) as usize;
                                let to = ((y * w + x) * 4) as usize;
                                bgra[to..to + 3].copy_from_slice(&copied[from..from + 3]);
                                bgra[to + 3] = 255;
                            }
                        }
                        super::video(seconds, w, h, bgra)
                    }));
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    return Ok(None);
                }
            }
        }
    }
}
