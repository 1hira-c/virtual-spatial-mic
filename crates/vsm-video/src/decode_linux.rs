use super::*;
use anyhow::{Context, ensure};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::NonNull;
unsafe extern "C" {
    fn vsm_decoder_open(
        path: *const c_char,
        audio: c_int,
        audio_track_id: u32,
        duration: *mut f64,
        error: *mut c_char,
        size: usize,
    ) -> *mut c_void;
    fn vsm_decoder_close(decoder: *mut c_void);
    fn vsm_decoder_seek(
        decoder: *mut c_void,
        seconds: f64,
        error: *mut c_char,
        size: usize,
    ) -> c_int;
    fn vsm_decoder_next(
        decoder: *mut c_void,
        data: *mut *const u8,
        length: *mut u32,
        width: *mut c_int,
        height: *mut c_int,
        time: *mut f64,
        error: *mut c_char,
        size: usize,
    ) -> c_int;
}
pub struct Decoder {
    handle: NonNull<c_void>,
    audio: bool,
    duration: f64,
}
impl Decoder {
    pub fn open(path: &Path, audio: bool) -> Result<Self> {
        use std::os::unix::ffi::OsStrExt;
        let audio_track_id = if audio {
            crate::mp4_tracks::MicrophoneView::for_path(path).track_id()
        } else {
            0
        };
        let path = CString::new(path.as_os_str().as_bytes())?;
        let mut error = [0; 512];
        let mut duration = 0.;
        let pointer = unsafe {
            vsm_decoder_open(
                path.as_ptr(),
                audio as i32,
                audio_track_id,
                &mut duration,
                error.as_mut_ptr(),
                error.len(),
            )
        };
        let handle = NonNull::new(pointer).with_context(|| message(&error))?;
        Ok(Self {
            handle,
            audio,
            duration,
        })
    }
    pub fn duration(&self) -> f64 {
        self.duration
    }
    pub fn seek(&mut self, seconds: f64) -> Result<()> {
        ensure!(
            seconds.is_finite() && seconds >= 0.,
            "Invalid media position"
        );
        let mut error = [0; 512];
        let result = unsafe {
            vsm_decoder_seek(
                self.handle.as_ptr(),
                seconds,
                error.as_mut_ptr(),
                error.len(),
            )
        };
        ensure!(result >= 0, "{}", message(&error));
        Ok(())
    }
    pub fn next_frame(&mut self) -> Result<Option<DecodedFrame>> {
        let mut error = [0; 512];
        let mut data = std::ptr::null();
        let mut length = 0;
        let (mut width, mut height, mut seconds) = (0, 0, 0.);
        let result = unsafe {
            vsm_decoder_next(
                self.handle.as_ptr(),
                &mut data,
                &mut length,
                &mut width,
                &mut height,
                &mut seconds,
                error.as_mut_ptr(),
                error.len(),
            )
        };
        ensure!(result >= 0, "{}", message(&error));
        if result == 0 {
            return Ok(None);
        }
        ensure!(
            !data.is_null() && length <= 16 * 1024 * 1024,
            "Invalid decoded frame"
        );
        let bytes = unsafe { std::slice::from_raw_parts(data, length as usize) };
        Ok(Some(if self.audio {
            ensure!(bytes.len() % 8 == 0, "Invalid decoded PCM");
            DecodedFrame::Audio {
                seconds,
                samples: bytes
                    .chunks_exact(4)
                    .map(|b| f32::from_ne_bytes(b.try_into().unwrap()))
                    .collect(),
            }
        } else {
            super::video(seconds, width as u32, height as u32, bytes.to_vec())
        }))
    }
}
fn message(error: &[c_char]) -> String {
    unsafe { CStr::from_ptr(error.as_ptr()) }
        .to_string_lossy()
        .into()
}
impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { vsm_decoder_close(self.handle.as_ptr()) };
    }
}
