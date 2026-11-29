//! Monado/WiVRn discovery without changing the user's active runtime or the
//! environment of the multithreaded desktop/audio process.
use anyhow::{Context, Result, bail, ensure};
use openxr as xr;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CString, OsStr, OsString},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Environment,
    ActiveRuntime,
    Game,
    Client,
    Service,
}
#[derive(Debug)]
struct Runtime {
    manifest: PathBuf,
    library: PathBuf,
    negotiate: String,
    source: Source,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessKind {
    Game,
    Client,
    Service,
}
struct Process {
    kind: ProcessKind,
    executable: PathBuf,
    manifest: Option<PathBuf>,
}

fn manifest(path: &Path, source: Source) -> Result<Runtime> {
    let path = path
        .canonicalize()
        .with_context(|| format!("OpenXR設定を読み取れません: {}", path.display()))?;
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)
        .with_context(|| format!("OpenXR設定のJSONが不正です: {}", path.display()))?;
    let library = json["runtime"]["library_path"]
        .as_str()
        .filter(|value| !value.is_empty())
        .context("OpenXR設定にruntime.library_pathがありません")?;
    let name = json["runtime"]["name"]
        .as_str()
        .unwrap_or("")
        .to_lowercase();
    let filename = Path::new(library)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    ensure!(
        name.contains("monado")
            || name.contains("wivrn")
            || filename.contains("monado")
            || filename.contains("wivrn"),
        "指定されたOpenXRランタイムはMonado / WiVRnではありません: {}",
        path.display()
    );
    let soname = Path::new(library).components().count() == 1;
    let candidate = if Path::new(library).is_absolute() {
        PathBuf::from(library)
    } else {
        path.parent().unwrap().join(library)
    };
    let library = match candidate.canonicalize() {
        Ok(path) => path,
        Err(_) if soname => PathBuf::from(library),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "OpenXRライブラリーを読み取れません: {}",
                    candidate.display()
                )
            });
        }
    };
    let negotiate = json["runtime"]["functions"]["xrNegotiateLoaderRuntimeInterface"]
        .as_str()
        .unwrap_or("xrNegotiateLoaderRuntimeInterface")
        .to_owned();
    Ok(Runtime {
        manifest: path,
        library,
        negotiate,
        source,
    })
}

fn process_kind(executable: &Path, command: &[u8]) -> Option<ProcessKind> {
    let name = executable.file_name()?.to_string_lossy();
    let name = name.strip_suffix(" (deleted)").unwrap_or(&name);
    if matches!(name, "monado-service" | "wivrn-server") {
        return Some(ProcessKind::Service);
    }
    let program =
        String::from_utf8_lossy(command.split(|byte| *byte == 0).next().unwrap_or_default());
    if program
        .rsplit(['/', '\\'])
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("VRChat.exe"))
    {
        return Some(ProcessKind::Game);
    }
    if name == "wayvr" || name.starts_with("wayvr-") || name == "wlx-overlay-s" {
        return Some(ProcessKind::Client);
    }
    None
}
fn process_manifest(environment: &[u8]) -> Option<PathBuf> {
    environment.split(|byte| *byte == 0).find_map(|item| {
        item.strip_prefix(b"XR_RUNTIME_JSON=")
            .filter(|value| !value.is_empty())
            .map(|value| PathBuf::from(OsStr::from_bytes(value)))
    })
}
fn processes(root: &Path) -> Vec<Process> {
    let Ok(uid) = std::fs::metadata("/proc/self").map(|metadata| metadata.uid()) else {
        return Vec::new();
    };
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            if entry.file_name().to_string_lossy().parse::<u32>().is_err()
                || entry.metadata().ok()?.uid() != uid
            {
                return None;
            }
            let path = entry.path();
            let executable = std::fs::read_link(path.join("exe")).ok()?;
            let command = std::fs::read(path.join("cmdline")).unwrap_or_default();
            let kind = process_kind(&executable, &command)?;
            let runtime = std::fs::read(path.join("environ"))
                .ok()
                .and_then(|bytes| process_manifest(&bytes));
            Some(Process {
                kind,
                executable,
                manifest: runtime,
            })
        })
        .collect()
}
fn config_directories() -> Vec<PathBuf> {
    let mut directories = vec![
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
            }),
    ];
    directories.extend(std::env::split_paths(
        &std::env::var_os("XDG_CONFIG_DIRS")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "/etc/xdg".into()),
    ));
    directories.extend([
        PathBuf::from("/etc"),
        PathBuf::from("/usr/local/share"),
        PathBuf::from("/usr/share"),
    ]);
    directories
}
fn unique(paths: impl IntoIterator<Item = PathBuf>, source: Source) -> Result<Option<Runtime>> {
    let mut candidates = BTreeMap::new();
    for path in paths {
        if let Ok(runtime) = manifest(&path, source) {
            // Different manifests or symlinks for the same runtime library are
            // not competing runtime installations.
            candidates.entry(runtime.library.clone()).or_insert(runtime);
        }
    }
    ensure!(
        candidates.len() <= 1,
        "起動中のMonado / WiVRnの接続先が複数あります。VSM起動時にXR_RUNTIME_JSONを指定してください"
    );
    Ok(candidates.into_values().next())
}
fn select(
    override_path: Option<OsString>,
    directories: &[PathBuf],
    processes: &[Process],
) -> Result<Runtime> {
    ensure!(
        processes
            .iter()
            .any(|process| process.kind == ProcessKind::Service),
        "Monado / WiVRnの起動を待っています"
    );
    if let Some(path) = override_path.filter(|value| !value.is_empty()) {
        // An explicit user choice is authoritative, including errors in it.
        return manifest(Path::new(&path), Source::Environment);
    }
    if let Some(runtime) = unique(
        processes
            .iter()
            .filter(|process| process.kind == ProcessKind::Game)
            .filter_map(|process| process.manifest.clone()),
        Source::Game,
    )? {
        return Ok(runtime);
    }
    let active = directories
        .iter()
        .flat_map(|directory| {
            [
                directory.join("openxr/1/active_runtime.x86_64.json"),
                directory.join("openxr/1/active_runtime.json"),
            ]
        })
        .find(|path| path.exists());
    if let Some(path) = active
        && let Ok(runtime) = manifest(&path, Source::ActiveRuntime)
    {
        return Ok(runtime);
    }
    // Prefer the actual game's explicit selection to an unrelated overlay or
    // another installed runtime. No environment values are modified or copied.
    for (kind, source) in [
        (ProcessKind::Client, Source::Client),
        (ProcessKind::Service, Source::Service),
    ] {
        if let Some(runtime) = unique(
            processes
                .iter()
                .filter(|process| process.kind == kind)
                .filter_map(|process| process.manifest.clone()),
            source,
        )? {
            return Ok(runtime);
        }
    }
    let mut paths = BTreeSet::new();
    for process in processes
        .iter()
        .filter(|process| process.kind == ProcessKind::Service)
    {
        if let Some(parent) = process.executable.parent() {
            for directory in [Some(parent), parent.parent()].into_iter().flatten() {
                for name in ["openxr_wivrn-dev.json", "openxr_monado-dev.json"] {
                    paths.insert(directory.join(name));
                }
            }
            if let Some(prefix) = parent.parent() {
                for name in ["openxr_wivrn.json", "openxr_monado.json"] {
                    paths.insert(prefix.join("share/openxr/1").join(name));
                }
            }
        }
    }
    if let Some(runtime) = unique(paths, Source::Service)? {
        return Ok(runtime);
    }
    bail!(
        "起動中のMonado / WiVRnの接続先を確認できません。VSM起動時にXR_RUNTIME_JSONを指定してください"
    )
}

struct LoadedRuntime {
    entry: xr::Entry,
    _library: libloading::Library,
}
// Entry::from_get_instance_proc_addr does not own a library guard. Pin every
// successfully negotiated library for the process lifetime, including through
// reconnects and OpenXR child handles whose shutdown can outlive the worker.
static RUNTIMES: OnceLock<Mutex<BTreeMap<PathBuf, LoadedRuntime>>> = OnceLock::new();

impl Runtime {
    fn entry(&self) -> Result<xr::Entry> {
        if matches!(self.source, Source::Environment | Source::ActiveRuntime) {
            // Preserve normal loader/API-layer behavior for configured runtimes.
            return unsafe { xr::Entry::load(&()) }.context("OpenXR loaderを読み込めません");
        }
        let mut runtimes = RUNTIMES
            .get_or_init(Default::default)
            .lock()
            .map_err(|_| anyhow::anyhow!("OpenXR runtime cache poisoned"))?;
        if let Some(runtime) = runtimes.get(&self.library) {
            return Ok(runtime.entry.clone());
        }
        // SAFETY: the manifest was validated as Monado/WiVRn, library_path was
        // resolved relative to that manifest, and the negotiated ABI is checked.
        let library = unsafe { libloading::Library::new(&self.library) }.with_context(|| {
            format!(
                "OpenXRライブラリーを読み込めません: {}",
                self.library.display()
            )
        })?;
        let name = CString::new(self.negotiate.as_str())?;
        let negotiate: xr::sys::pfn::NegotiateLoaderRuntimeInterface =
            unsafe { *library.get(name.as_bytes_with_nul())? };
        let info = xr::sys::NegotiateLoaderInfo {
            struct_type: xr::sys::LoaderInterfaceStructs::LOADER_INFO,
            struct_version: xr::sys::LOADER_INFO_STRUCT_VERSION as u32,
            struct_size: size_of::<xr::sys::NegotiateLoaderInfo>(),
            min_interface_version: 1,
            max_interface_version: xr::sys::CURRENT_LOADER_RUNTIME_VERSION as u32,
            min_api_version: xr::Version::new(1, 0, 0),
            max_api_version: xr::sys::CURRENT_API_VERSION,
        };
        let mut request = xr::sys::NegotiateRuntimeRequest {
            struct_type: xr::sys::LoaderInterfaceStructs::RUNTIME_REQUEST,
            struct_version: xr::sys::RUNTIME_INFO_STRUCT_VERSION as u32,
            struct_size: size_of::<xr::sys::NegotiateRuntimeRequest>(),
            runtime_interface_version: 0,
            runtime_api_version: xr::Version::new(0, 0, 0),
            get_instance_proc_addr: None,
        };
        let result = unsafe { negotiate(&info, &mut request) };
        ensure!(
            result == xr::sys::Result::SUCCESS,
            "OpenXR runtime negotiation: {result}"
        );
        ensure!(
            (info.min_interface_version..=info.max_interface_version)
                .contains(&request.runtime_interface_version)
                && (info.min_api_version..=info.max_api_version)
                    .contains(&request.runtime_api_version),
            "OpenXRランタイムのABIが未対応です"
        );
        let get = request
            .get_instance_proc_addr
            .context("OpenXRランタイムにxrGetInstanceProcAddrがありません")?;
        let entry = unsafe { xr::Entry::from_get_instance_proc_addr(get, &()) }?;
        runtimes.insert(
            self.library.clone(),
            LoadedRuntime {
                entry: entry.clone(),
                _library: library,
            },
        );
        Ok(entry)
    }
}

pub(crate) fn entry() -> Result<xr::Entry> {
    let runtime = select(
        std::env::var_os("XR_RUNTIME_JSON"),
        &config_directories(),
        &processes(Path::new("/proc")),
    )?;
    runtime
        .entry()
        .with_context(|| format!("Monado接続先: {}", runtime.manifest.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "vsm-openxr-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn runtime(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("libopenxr_wivrn.so"), []).unwrap();
            let manifest = path.join("runtime.json");
            std::fs::write(
                &manifest,
                br#"{"runtime":{"name":"Monado","library_path":"libopenxr_wivrn.so"}}"#,
            )
            .unwrap();
            manifest
        }
        fn service(&self) -> Process {
            Process {
                kind: ProcessKind::Service,
                executable: self.0.join("server/wivrn-server"),
                manifest: None,
            }
        }
        fn game(&self, path: PathBuf) -> Process {
            Process {
                kind: ProcessKind::Game,
                executable: self.0.join("wine64-preloader"),
                manifest: Some(path),
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn resolves_games_runtime_without_global_registration_and_deduplicates_aliases() {
        let f = Fixture::new();
        let path = f.runtime("game");
        let alias = f.0.join("alias.json");
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        let result = select(
            None,
            &[],
            &[f.service(), f.game(path.clone()), f.game(alias)],
        )
        .unwrap();
        assert_eq!(result.source, Source::Game);
        assert_eq!(result.manifest, path);
        assert_eq!(result.library, f.0.join("game/libopenxr_wivrn.so"));
    }
    #[test]
    fn explicit_selection_is_authoritative_and_missing_override_is_not_silently_replaced() {
        let f = Fixture::new();
        let explicit = f.runtime("explicit");
        let game = f.runtime("game");
        let p = [f.service(), f.game(game)];
        assert_eq!(
            select(Some(explicit.clone().into_os_string()), &[], &p)
                .unwrap()
                .manifest,
            explicit
        );
        assert!(select(Some(f.0.join("missing.json").into_os_string()), &[], &p).is_err());
    }
    #[test]
    fn follows_active_xdg_runtime_and_can_use_running_game_when_default_is_foreign() {
        let f = Fixture::new();
        let active = f.runtime("active");
        let game = f.runtime("game");
        let config = f.0.join("config/openxr/1");
        std::fs::create_dir_all(&config).unwrap();
        let link = config.join("active_runtime.x86_64.json");
        std::os::unix::fs::symlink(&active, &link).unwrap();
        let dirs = [f.0.join("config")];
        assert_eq!(
            select(None, &dirs, &[f.service()]).unwrap().source,
            Source::ActiveRuntime
        );
        let p = [f.service(), f.game(game.clone())];
        assert_eq!(select(None, &dirs, &p).unwrap().manifest, game);
        std::fs::remove_file(link).unwrap();
        std::fs::write(
            config.join("active_runtime.json"),
            br#"{"runtime":{"library_path":"libsteamvr.so"}}"#,
        )
        .unwrap();
        assert_eq!(select(None, &dirs, &p).unwrap().manifest, game);
    }
    #[test]
    fn finds_manifest_next_to_running_service_and_refuses_ambiguous_games() {
        let f = Fixture::new();
        let service_runtime = f.runtime("service");
        let service = Process {
            kind: ProcessKind::Service,
            executable: f.0.join("service/server/wivrn-server"),
            manifest: None,
        };
        std::fs::rename(&service_runtime, f.0.join("service/openxr_wivrn-dev.json")).unwrap();
        assert_eq!(
            select(None, &[], &[service]).unwrap().source,
            Source::Service
        );
        let a = f.runtime("a");
        let b = f.runtime("b");
        assert!(
            select(None, &[], &[f.service(), f.game(a.clone()), f.game(b)])
                .unwrap_err()
                .to_string()
                .contains("複数")
        );
        assert!(
            select(None, &[], &[f.game(a)])
                .unwrap_err()
                .to_string()
                .contains("起動を待って")
        );
    }
    #[test]
    fn reads_only_the_runtime_value_and_matches_actual_game_not_wine_helpers() {
        let mut command = br"S:\games\VRChat\VRChat.exe".to_vec();
        command.extend_from_slice(b"\0--foo\0");
        assert_eq!(
            process_manifest(b"SOME_KEY=unused\0XR_RUNTIME_JSON=/runtime/monado.json\0"),
            Some(PathBuf::from("/runtime/monado.json"))
        );
        assert_eq!(
            process_kind(Path::new("/proton/wine64-preloader"), &command),
            Some(ProcessKind::Game)
        );
        assert!(
            process_kind(
                Path::new("/proton/wine64-preloader"),
                br"C:\windows\services.exe"
            )
            .is_none()
        );
    }
    #[test]
    #[ignore = "Read-only extension discovery against an already-running Monado/WiVRn service"]
    fn running_monado_runtime_can_be_enumerated_without_global_registration() {
        let runtime = select(None, &[], &processes(Path::new("/proc"))).unwrap();
        eprintln!(
            "Auto-detected {:?}: {}",
            runtime.source,
            runtime.manifest.display()
        );
        let entry = runtime.entry().unwrap();
        let extensions = entry.enumerate_extensions().unwrap();
        assert!(extensions.extx_overlay && extensions.khr_vulkan_enable2);
        eprintln!(
            "XR_EXTX_overlay and XR_KHR_vulkan_enable2 available; no instance/session created"
        );
    }
}
