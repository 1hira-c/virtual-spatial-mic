"""Development-only preparation of an isolated, pinned GPUI cache."""
from __future__ import annotations
import json
import difflib
import re
import subprocess
import tomllib
from pathlib import Path

REVISION = "56934ec0560bce8929025497411de7f5322fb6ca"
ROOT = Path(__file__).resolve().parents[2]
CACHE = ROOT / ".deps/gpui-source"
GIT = ["git", "-c", f"safe.directory={CACHE.as_posix()}", "-C", str(CACHE)]

def run(*args):
    subprocess.run([*GIT, *args], check=True)

def original(path):
    return subprocess.check_output([*GIT, "show", f"{REVISION}:{path}"], text=True, encoding="utf-8")

def write(path, text):
    target = CACHE / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(text, encoding="utf-8", newline="\n")

def prepare():
    if not (CACHE / ".git").exists():
        CACHE.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["git", "clone", "--depth", "1", "--filter=blob:none", "--no-checkout", "https://github.com/zed-industries/zed.git", str(CACHE)], check=True)
    run("fetch", "--depth", "1", "origin", REVISION)
    run("sparse-checkout", "init", "--cone")
    run("sparse-checkout", "set", "crates")
    head = subprocess.check_output([*GIT, "rev-parse", "HEAD"], text=True).strip()
    if head != REVISION:
        if subprocess.check_output([*GIT, "status", "--porcelain"], text=True).strip():
            raise SystemExit("GPUI cache has changes at another revision; preserve it before continuing")
        run("checkout", "--detach", REVISION)
    source = original("Cargo.toml")
    workspace = tomllib.loads(source)["workspace"]
    shared = workspace["dependencies"]
    pending = ["crates/gpui", "crates/gpui_windows"]
    members = set()
    while pending:
        relative = pending.pop()
        if relative in members:
            continue
        members.add(relative)
        if not (CACHE / relative / "Cargo.toml").is_file():
            run("sparse-checkout", "add", relative)
        doc = tomllib.loads((CACHE / relative / "Cargo.toml").read_text(encoding="utf-8"))
        tables = [doc, *doc.get("target", {}).values()]
        for table in tables:
            for kind in ("dependencies", "build-dependencies", "dev-dependencies"):
                for name, spec in table.get(kind, {}).items():
                    if not isinstance(spec, dict):
                        continue
                    if spec.get("workspace"):
                        inherited = shared[name]
                        if isinstance(inherited, dict) and "path" in inherited:
                            pending.append(inherited["path"])
                    elif "path" in spec:
                        path = (CACHE / relative / spec["path"]).resolve()
                        pending.append(path.relative_to(CACHE.resolve()).as_posix())
    source = re.sub(r'(?ms)^members\s*=\s*\[.*?^\]', 'members = ' + json.dumps(sorted(members)), source, count=1)
    source = re.sub(r'(?m)^default-members\s*=.*$', 'default-members = ["crates/gpui", "crates/gpui_windows"]', source, count=1)
    write("Cargo.toml", source)
    for crate in ("gpui", "gpui_windows"):
        path = f"crates/{crate}/Cargo.toml"
        text = original(path)
        feature = 'vsm-overlay-probe = []' if crate == "gpui" else 'vsm-overlay-probe = ["gpui/vsm-overlay-probe"]'
        text = text.replace("[features]\n", "[features]\n" + feature + "\n", 1)
        write(path, text)
    path = "crates/gpui/src/window.rs"
    text = original(path)
    anchor = "    #[profiling::function]\n    fn present(&mut self) {"
    method = """    /// Render and present one frame for the development-only external texture sink.
    #[cfg(feature = "vsm-overlay-probe")]
    pub fn present_overlay_frame(&mut self, cx: &mut App) {
        self.refresh();
        let clear = self.draw(cx);
        self.present();
        clear.clear(cx);
    }

"""
    assert text.count(anchor) == 1
    write(path, text.replace(anchor, method + anchor, 1))
    path = "crates/gpui_windows/src/gpui_windows.rs"
    text = original(path).replace("mod clipboard;", '#[cfg(feature = "vsm-overlay-probe")]\npub mod overlay_probe;\n\nmod clipboard;', 1)
    write(path, text)
    path = "crates/gpui_windows/src/directx_renderer.rs"
    text = original(path)
    old = "        self.render(scene, background_appearance)?;\n        self.present()"
    new = """        self.render(scene, background_appearance)?;
        #[cfg(feature = "vsm-overlay-probe")]
        if crate::overlay_probe::has_sink() {
            let devices = self.devices.as_ref().context("GPU unavailable")?;
            let target = self.resources.as_ref().and_then(|r| r.render_target.as_ref()).context("Render target unavailable")?;
            return crate::overlay_probe::submit(&devices.device, &devices.device_context, target);
        }
        self.present()"""
    assert text.count(old) == 1
    write(path, text.replace(old, new, 1))
    write("crates/gpui_windows/src/overlay_probe.rs", """//! Development-only hook. Texture ownership never crosses UI threads.
use std::cell::RefCell;
use anyhow::Result;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D};
pub type Sink = Box<dyn FnMut(&ID3D11Device, &ID3D11DeviceContext, &ID3D11Texture2D) -> Result<()>>;
thread_local! { static SINK: RefCell<Option<Sink>> = RefCell::new(None); }
pub fn set_sink(sink: Option<Sink>) { SINK.with(|slot| *slot.borrow_mut() = sink); }
pub(crate) fn has_sink() -> bool { SINK.with(|slot| slot.borrow().is_some()) }
pub(crate) fn submit(device: &ID3D11Device, context: &ID3D11DeviceContext, texture: &ID3D11Texture2D) -> Result<()> {
    SINK.with(|slot| match slot.borrow_mut().as_mut() { Some(sink) => sink(device, context, texture), None => Ok(()) })
}
""")

    # Keep the reviewable patch identical to the source we actually compile.
    changed = ["crates/gpui/Cargo.toml", "crates/gpui/src/window.rs",
               "crates/gpui_windows/Cargo.toml", "crates/gpui_windows/src/gpui_windows.rs",
               "crates/gpui_windows/src/directx_renderer.rs", "crates/gpui_windows/src/overlay_probe.rs"]
    patch = []
    for path in changed:
        before = "" if path.endswith("/overlay_probe.rs") else original(path)
        after = (CACHE / path).read_text(encoding="utf-8")
        patch.extend(difflib.unified_diff(before.splitlines(True), after.splitlines(True),
                                        fromfile=f"a/{path}" if before else "/dev/null",
                                        tofile=f"b/{path}"))
    patches = Path(__file__).parent / "patches"
    patches.mkdir(exist_ok=True)
    (patches / "gpui-overlay.patch").write_text("".join(patch), encoding="utf-8", newline="\n")
    report = ROOT / "out/steamvr-gpui/source.json"
    report.parent.mkdir(parents=True, exist_ok=True)
    report.write_text(json.dumps({"revision": REVISION, "workspace_crates": len(members), "source": "https://github.com/zed-industries/zed", "product_toolchain_unchanged": True}, indent=2) + "\n", encoding="utf-8")
    print(f"Prepared GPUI {REVISION}: {len(members)} workspace packages; isolated overlay hook")

if __name__ == "__main__":
    prepare()
