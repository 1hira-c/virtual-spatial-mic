fn main() {
    if let Some(lib) = std::env::var_os("DEP_VSM_VIDEO_NATIVE_FFMPEG_LIB_DIR") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib.to_string_lossy());
        println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN/lib");
    }
    tauri_build::build();
}
