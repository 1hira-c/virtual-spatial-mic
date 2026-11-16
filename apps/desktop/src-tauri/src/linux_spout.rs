//! Diagnose the missing Proton bridge without inspecting unrelated processes.
use serde_json::{Value, json};
use std::{fs, io::Read, path::PathBuf};

struct Process {
    vrchat: bool,
    prefix: Option<PathBuf>,
}

fn wine_prefix(environment: &[u8]) -> Option<PathBuf> {
    let value = environment
        .split(|byte| *byte == 0)
        .find_map(|entry| entry.strip_prefix(b"WINEPREFIX="))?;
    if value.is_empty() {
        return None;
    }
    use std::os::unix::ffi::OsStrExt;
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(value));
    Some(path.canonicalize().unwrap_or(path))
}

fn diagnose(processes: &[Process]) -> (&'static str, &'static str) {
    let games: Vec<_> = processes.iter().filter(|process| process.vrchat).collect();
    if games.is_empty() {
        return (
            "vrchat_not_running",
            "VRChatをSpout2PW経由で起動し、カメラのSpout出力をONにしてください",
        );
    }
    if games.iter().any(|game| {
        game.prefix.as_ref().is_some_and(|prefix| {
            processes
                .iter()
                .any(|bridge| !bridge.vrchat && bridge.prefix.as_ref() == Some(prefix))
        })
    }) {
        return (
            "waiting",
            "Spout2PWは起動しています。VRChatのカメラを開き、Spout出力をONにしてください",
        );
    }
    if games.iter().any(|game| game.prefix.is_some()) {
        return (
            "bridge_missing",
            "VRChatと同じProton環境でSpout2PWが起動していません。Steamの起動オプションにSpout2PWランチャーを指定してください（Linux手順を参照）",
        );
    }
    (
        "waiting",
        "VRChatのSpout映像を待っています。Spout2PWを同じProton環境で起動していることも確認してください",
    )
}

pub fn waiting_status() -> Value {
    let processes = fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .as_encoded_bytes()
                .iter()
                .all(u8::is_ascii_digit)
        })
        .filter_map(|entry| {
            let name = fs::read_to_string(entry.path().join("comm")).ok()?;
            let vrchat = name.trim().eq_ignore_ascii_case("VRChat.exe");
            if !vrchat && !name.trim().eq_ignore_ascii_case("spout2pw.exe") {
                return None;
            }
            let mut environment = Vec::new();
            if let Ok(file) = fs::File::open(entry.path().join("environ")) {
                let _ = file.take(256 * 1024).read_to_end(&mut environment);
            }
            Some(Process {
                vrchat,
                prefix: wine_prefix(&environment),
            })
        })
        .collect::<Vec<_>>();
    let (state, hint) = diagnose(&processes);
    json!({"active":false,"state":state,"sender_name":"","error":hint,"hint":hint})
}

#[cfg(test)]
mod tests {
    use super::*;
    fn process(vrchat: bool, prefix: &str) -> Process {
        Process {
            vrchat,
            prefix: Some(PathBuf::from(prefix)),
        }
    }
    #[test]
    fn bridge_from_a_different_prefix_does_not_mask_missing_setup() {
        let game = process(true, "/game/pfx");
        let unrelated = process(false, "/sdk-test/pfx");
        assert_eq!(diagnose(&[game, unrelated]).0, "bridge_missing");
        assert_eq!(
            diagnose(&[process(true, "/game/pfx"), process(false, "/game/pfx")]).0,
            "waiting"
        );
    }
    #[test]
    fn unavailable_environment_is_not_reported_as_missing_bridge() {
        assert_eq!(diagnose(&[]).0, "vrchat_not_running");
        assert_eq!(
            diagnose(&[Process {
                vrchat: true,
                prefix: None
            }])
            .0,
            "waiting"
        );
    }
    #[test]
    fn only_the_exact_wine_prefix_variable_is_used() {
        assert_eq!(
            wine_prefix(b"OTHER=secret\0WINEPREFIX_EXTRA=/wrong\0"),
            None
        );
        assert_eq!(
            wine_prefix(b"OTHER=secret\0WINEPREFIX=/missing/game/pfx/\0"),
            Some(PathBuf::from("/missing/game/pfx"))
        );
    }
}
