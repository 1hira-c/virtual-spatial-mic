use anyhow::{Context, Result, ensure};
use std::path::PathBuf;

pub(crate) fn running(names: &[&str]) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| {
                if entry.file_name().to_string_lossy().parse::<u32>().is_err() {
                    return false;
                }
                std::fs::read_link(entry.path().join("exe"))
                    .ok()
                    .and_then(|path| {
                        path.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                    })
                    .is_some_and(|name| names.contains(&name.as_str()))
            })
    }
    #[cfg(windows)]
    {
        use windows::Win32::{Foundation::CloseHandle, System::Diagnostics::ToolHelp::*};
        unsafe {
            let Ok(handle) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
                return false;
            };
            let mut entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut next = Process32FirstW(handle, &mut entry).is_ok();
            let mut found = false;
            while next {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|value| *value == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                if names
                    .iter()
                    .any(|candidate| name.eq_ignore_ascii_case(candidate))
                {
                    found = true;
                    break;
                }
                next = Process32NextW(handle, &mut entry).is_ok();
            }
            let _ = CloseHandle(handle);
            found
        }
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = names;
        false
    }
}

pub(crate) fn steamvr_library() -> Result<PathBuf> {
    ensure!(
        running(&["vrserver", "vrserver.exe"]) && running(&["vrcompositor", "vrcompositor.exe"]),
        "SteamVRの起動を待っています"
    );
    #[cfg(windows)]
    let config =
        PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA unavailable")?)
            .join("openvr/openvrpaths.vrpath");
    #[cfg(not(windows))]
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        })
        .join("openvr/openvrpaths.vrpath");
    let paths: serde_json::Value = serde_json::from_slice(&std::fs::read(config)?)?;
    let root = PathBuf::from(
        paths["runtime"][0]
            .as_str()
            .context("SteamVRのインストール先が登録されていません")?,
    );
    #[cfg(windows)]
    let path = root.join("bin/win64/openvr_api.dll");
    #[cfg(not(windows))]
    let path = root.join("bin/linux64/libopenvr_api.so");
    Ok(path.canonicalize()?)
}
