//! Read-only microphone view of a VSM MP4 for Media Foundation.
use crate::mp4_tracks::MicrophoneView;
use std::{ffi::c_void, sync::Mutex};
use windows::{
    Win32::{
        Foundation::{E_NOTIMPL, STG_E_ACCESSDENIED},
        Media::MediaFoundation::*,
        System::Com::*,
    },
    core::{HRESULT, Interface, PCWSTR, Ref, Result, implement, w},
};

pub(super) fn reader(
    path: PCWSTR,
    view: MicrophoneView,
    attributes: &IMFAttributes,
) -> Result<IMFSourceReader> {
    unsafe {
        let file = MFCreateFile(
            MF_ACCESSMODE_READ,
            MF_OPENMODE_FAIL_IF_NOT_EXIST,
            MF_FILEFLAGS_NONE,
            path,
        )?;
        let stream: IStream = MicrophoneStream {
            file: Mutex::new(MFCreateStreamOnMFByteStream(&file)?),
            view,
        }
        .into();
        let bytes = MFCreateMFByteStreamOnStream(&stream)?;
        bytes
            .cast::<IMFAttributes>()?
            .SetString(&MF_BYTESTREAM_CONTENT_TYPE, w!("video/mp4"))?;
        MFCreateSourceReaderFromByteStream(&bytes, attributes)
    }
}

#[implement(IStream)]
struct MicrophoneStream {
    file: Mutex<IStream>,
    view: MicrophoneView,
}

impl ISequentialStream_Impl for MicrophoneStream_Impl {
    fn Read(&self, buffer: *mut c_void, capacity: u32, read: *mut u32) -> HRESULT {
        let file = self.file.lock().unwrap();
        let mut position = 0;
        let mut length = 0;
        unsafe {
            if !read.is_null() {
                *read = 0;
            }
            if let Err(error) = file.Seek(0, STREAM_SEEK_CUR, Some(&mut position)) {
                return error.code();
            }
            let status = file.Read(buffer, capacity, Some(&mut length));
            if status.is_ok() {
                if length > 0 {
                    self.view.apply(
                        position,
                        std::slice::from_raw_parts_mut(buffer.cast::<u8>(), length as usize),
                    );
                }
                if !read.is_null() {
                    *read = length;
                }
            }
            status
        }
    }

    fn Write(&self, _: *const c_void, _: u32, written: *mut u32) -> HRESULT {
        if !written.is_null() {
            unsafe { *written = 0 };
        }
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for MicrophoneStream_Impl {
    fn Seek(&self, offset: i64, origin: STREAM_SEEK, position: *mut u64) -> Result<()> {
        unsafe {
            self.file
                .lock()
                .unwrap()
                .Seek(offset, origin, Some(position))
        }
    }
    fn Stat(&self, stat: *mut STATSTG, flags: &STATFLAG) -> Result<()> {
        unsafe { self.file.lock().unwrap().Stat(stat, *flags) }
    }
    fn Clone(&self) -> Result<IStream> {
        let file = unsafe { self.file.lock().unwrap().Clone()? };
        Ok(MicrophoneStream {
            file: Mutex::new(file),
            view: self.view.clone(),
        }
        .into())
    }
    fn SetSize(&self, _: u64) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }
    fn CopyTo(&self, _: Ref<'_, IStream>, _: u64, _: *mut u64, _: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }
    fn Revert(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}
