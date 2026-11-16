fn main() {
    println!("cargo:rerun-if-changed=native/audio.c");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux")
        || std::env::var_os("CARGO_FEATURE_LINUX_NATIVE").is_none()
    {
        return;
    }
    let library = pkg_config::Config::new()
        .probe("libpipewire-0.3")
        .expect("Linux audio requires PipeWire development files; see docs/linux.md");
    cc::Build::new()
        .file("native/audio.c")
        .includes(library.include_paths)
        .flag_if_supported("-std=gnu11")
        .compile("vsm_pipewire_audio");
}
