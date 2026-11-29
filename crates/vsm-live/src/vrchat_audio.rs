//! Read-only VRChat input discovery. Never opens or starts an audio stream.
use crate::wasapi::{Com, devices, enum_devices};
use anyhow::{Context, Result, ensure};
use chrono::TimeZone;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
    time::{Duration, SystemTime},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_NO_MORE_FILES, FILETIME, HANDLE, S_OK},
        Media::Audio::{AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2},
        System::{Com::CLSCTX_ALL, Diagnostics::ToolHelp::*, Threading::*},
    },
    core::{HSTRING, Interface},
};

const LOG_TAIL_LIMIT: u64 = 8 * 1024 * 1024;
const MAX_LOGS: usize = 256;

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
pub(crate) struct VrchatProcess {
    pub(crate) pid: u32,
    handle: Handle,
    started: SystemTime,
}
impl VrchatProcess {
    pub(crate) fn find() -> Result<Self> {
        let snapshot = Handle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)? });
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = Vec::new();
        let mut next = unsafe { Process32FirstW(snapshot.0, &mut entry) };
        loop {
            if let Err(error) = next {
                ensure!(
                    error.code() == ERROR_NO_MORE_FILES.to_hresult(),
                    "VRChatのプロセス一覧を取得できません: {error}"
                );
                break;
            }
            let end = entry
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
            if name.eq_ignore_ascii_case("VRChat.exe") {
                found.push(entry.th32ProcessID);
            }
            next = unsafe { Process32NextW(snapshot.0, &mut entry) };
        }
        ensure!(
            !found.is_empty(),
            "VRChatが起動していません。VRChatを起動するか、マイクを手動で選んでください"
        );
        ensure!(
            found.len() == 1,
            "VRChatが複数起動しているため、使用中のマイクを特定できません"
        );
        let pid = found[0];
        let handle = Handle(
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
                .context("VRChatの実行情報を読み取れません。マイクを手動で選んでください")?,
        );
        let (mut created, mut exited, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        unsafe {
            GetProcessTimes(handle.0, &mut created, &mut exited, &mut kernel, &mut user)?;
        }
        let ticks = (created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64;
        let unix_ticks = ticks
            .checked_sub(116_444_736_000_000_000)
            .context("VRChatの起動時刻が不正です")?;
        let started = SystemTime::UNIX_EPOCH
            + Duration::from_nanos(
                unix_ticks
                    .checked_mul(100)
                    .context("VRChat起動時刻の範囲外です")?,
            );
        Ok(Self {
            pid,
            handle,
            started,
        })
    }
    pub(crate) fn ensure_running(&self) -> Result<()> {
        let mut code = 0;
        unsafe {
            GetExitCodeProcess(self.handle.0, &mut code)?;
        }
        ensure!(
            code == 259,
            "マイクの検出中にVRChatが終了しました。もう一度入力を有効にしてください"
        );
        Ok(())
    }
}

/// Select the actual capture endpoint used by the currently running VRChat.
pub(crate) fn microphone() -> Result<Value> {
    let process = VrchatProcess::find()?;
    let _com = Com::new()?;
    let inventory = devices()?;
    let inputs = inventory["inputs"]
        .as_array()
        .context("マイク一覧を取得できません")?;
    let enumerator = enum_devices()?;
    let mut active = BTreeSet::new();
    for input in inputs {
        let Some(endpoint) = input["endpoint_id"].as_str() else {
            continue;
        };
        let sessions = (|| -> Result<_> {
            let device = unsafe { enumerator.GetDevice(&HSTRING::from(endpoint))? };
            let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None)? };
            Ok(unsafe { manager.GetSessionEnumerator()? })
        })();
        let Ok(sessions) = sessions else {
            continue;
        };
        for i in 0..unsafe { sessions.GetCount()? } {
            let session = unsafe { sessions.GetSession(i)? };
            let Ok(control) = session.cast::<IAudioSessionControl2>() else {
                continue;
            };
            // The S_NO_SINGLE_PROCESS success code returns only a session's
            // creator PID; do not mistake a shared session for an exact match.
            let mut pid = 0;
            let hr = unsafe { (control.vtable().GetProcessId)(control.as_raw(), &mut pid) };
            if hr == S_OK
                && pid == process.pid
                && unsafe { session.GetState()? } == AudioSessionStateActive
            {
                active.insert(endpoint.to_owned());
            }
        }
    }
    let selected = if let Some(input) = select_active(inputs, &active)? {
        selected(input, "audio_session")?
    } else {
        let name = current_log_microphone(&process)?;
        selected(select_name(inputs, &name)?, "current_process_log")?
    };
    process.ensure_running()?;
    Ok(selected)
}

fn selected(input: &Value, method: &str) -> Result<Value> {
    ensure!(
        input["supported"] == true,
        "VRChatのマイク「{}」の形式は未対応です。共有48 kHz・float32のモノラルまたはステレオに設定してください",
        input["name"].as_str().unwrap_or("不明")
    );
    Ok(json!({"endpoint_id":input["endpoint_id"], "name":input["name"], "method":method}))
}
fn select_active<'a>(inputs: &'a [Value], active: &BTreeSet<String>) -> Result<Option<&'a Value>> {
    ensure!(
        active.len() <= 1,
        "VRChatが複数のマイクを使用中のため特定できません。マイクを手動で選んでください"
    );
    Ok(active.first().and_then(|id| {
        inputs
            .iter()
            .find(|row| row["endpoint_id"].as_str() == Some(id))
    }))
}
fn select_name<'a>(inputs: &'a [Value], name: &str) -> Result<&'a Value> {
    let matches: Vec<_> = inputs
        .iter()
        .filter(|row| row["name"].as_str() == Some(name))
        .collect();
    ensure!(
        !matches.is_empty(),
        "VRChatのマイク「{name}」が接続されていません。マイクを手動で選んでください"
    );
    ensure!(
        matches.len() == 1,
        "「{name}」という名前のマイクが複数あるため特定できません。マイクを手動で選んでください"
    );
    Ok(matches[0])
}

fn same_run(created: SystemTime, started: SystemTime) -> bool {
    created
        .duration_since(started)
        .is_ok_and(|age| age <= Duration::from_secs(60))
}
fn log_matches_run(name: &str, created: SystemTime, started: SystemTime) -> bool {
    let Some(stamp) = name
        .strip_prefix("output_log_")
        .and_then(|s| s.strip_suffix(".txt"))
    else {
        return false;
    };
    let Ok(stamp) = chrono::NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d_%H-%M-%S") else {
        return false;
    };
    let Some(stamp) = chrono::Local.from_local_datetime(&stamp).single() else {
        return false;
    };
    same_run(created, started) && same_run(stamp.into(), started)
}
fn current_log_microphone(process: &VrchatProcess) -> Result<String> {
    let profile = std::env::var_os("USERPROFILE").context("VRChatのログ保存先を取得できません")?;
    let directory = PathBuf::from(profile).join("AppData/LocalLow/VRChat/VRChat");
    let mut candidates = Vec::new();
    let mut logs = 0;
    for entry in fs::read_dir(directory)
        .context("VRChatのログを読み取れません。マイクを手動で選んでください")?
    {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("output_log_") || !name.ends_with(".txt") {
            continue;
        }
        logs += 1;
        ensure!(
            logs <= MAX_LOGS,
            "VRChatのログが多すぎるため実行中のログを特定できません。マイクを手動で選んでください"
        );
        let metadata = entry.metadata()?;
        if metadata.is_file() && log_matches_run(&name, metadata.created()?, process.started) {
            candidates.push(entry.path());
        }
    }
    ensure!(
        candidates.len() == 1,
        "実行中のVRChatに対応するログを特定できません。VRChatでマイクを選択するか、VSMで手動で選んでください"
    );
    let mut file = File::open(&candidates[0])?;
    let size = file.metadata()?.len();
    let offset = size.saturating_sub(LOG_TAIL_LIMIT);
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::with_capacity((size - offset) as usize);
    file.take(LOG_TAIL_LIMIT).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    // The bounded tail can begin in a partial line/UTF-8 character.
    let text = if offset > 0 {
        text.split_once('\n').map(|(_, rest)| rest).unwrap_or("")
    } else {
        &text
    };
    latest_started_microphone(text).context("VRChatの使用中マイクを確認できません。VRChatでマイクを選択するか、VSMで手動で選んでください")
}
fn latest_started_microphone(text: &str) -> Option<String> {
    let mut name = None;
    for line in text.lines() {
        if line.contains("Microphone device changing to ")
            || line.contains("uSpeak: SetInputDevice ")
        {
            name = None;
        }
        if let Some((prefix, selected)) = line.split_once("]: Start Microphone: ") {
            if prefix.contains("uSpeak [") && !selected.trim().is_empty() {
                name = Some(selected.trim().to_owned());
            }
        }
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;
    fn inputs() -> Vec<Value> {
        vec![
            json!({"endpoint_id":"a","name":"マイク (A)","supported":true}),
            json!({"endpoint_id":"b","name":"マイク (B)","supported":true}),
        ]
    }
    #[test]
    fn exact_session_selects_endpoint_not_default_or_name() {
        let devices = inputs();
        let active = BTreeSet::from(["b".to_owned()]);
        assert_eq!(
            selected(
                select_active(&devices, &active).unwrap().unwrap(),
                "audio_session"
            )
            .unwrap(),
            json!({"endpoint_id":"b","name":"マイク (B)","method":"audio_session"})
        );
        assert!(select_active(&devices, &BTreeSet::from(["a".into(), "b".into()])).is_err());
        assert!(select_active(&devices, &BTreeSet::new()).unwrap().is_none());
    }
    #[test]
    fn name_fallback_never_guesses_duplicates_or_substrings() {
        let mut devices = inputs();
        assert_eq!(
            select_name(&devices, "マイク (B)").unwrap()["endpoint_id"],
            "b"
        );
        assert!(select_name(&devices, "B").is_err());
        devices.push(json!({"endpoint_id":"c","name":"マイク (B)","supported":false}));
        assert!(select_name(&devices, "マイク (B)").is_err());
    }
    #[test]
    fn unsupported_actual_device_does_not_choose_other_supported_mic() {
        let mut devices = inputs();
        devices[1]["supported"] = json!(false);
        let actual = select_active(&devices, &BTreeSet::from(["b".into()]))
            .unwrap()
            .unwrap();
        assert!(selected(actual, "audio_session").is_err());
    }
    #[test]
    fn log_requires_successful_start_after_last_device_change() {
        let first = "2026.10.17 Debug - uSpeak [1][182]: Start Microphone: マイク (A)\n";
        assert_eq!(
            latest_started_microphone(first).as_deref(),
            Some("マイク (A)")
        );
        let changed = format!(
            "{first}Microphone device changing to 'System Default'\nuSpeak: SetInputDevice 0 (6 total) 'マイク (B)'\n"
        );
        assert_eq!(latest_started_microphone(&changed), None);
        assert_eq!(
            latest_started_microphone(&format!(
                "{changed}uSpeak [1][183]: Start Microphone: マイク (B)\n"
            ))
            .as_deref(),
            Some("マイク (B)")
        );
        assert_eq!(
            latest_started_microphone("unrelated ]: Start Microphone: fake"),
            None
        );
    }
    #[test]
    fn prior_or_unrelated_run_log_is_rejected() {
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        assert!(same_run(started + Duration::from_secs(4), started));
        assert!(!same_run(started - Duration::from_secs(1), started));
        assert!(!same_run(started + Duration::from_secs(61), started));
        let date = chrono::Local.timestamp_opt(1_760_000_000, 0).unwrap();
        let started: SystemTime = date.into();
        let filename = format!(
            "output_log_{}.txt",
            (date + chrono::Duration::seconds(4)).format("%Y-%m-%d_%H-%M-%S")
        );
        assert!(log_matches_run(
            &filename,
            started + Duration::from_secs(5),
            started
        ));
        assert!(!log_matches_run(
            "output_log_2020-01-01_00-00-00.txt",
            started + Duration::from_secs(5),
            started
        ));
    }
}
