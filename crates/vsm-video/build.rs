fn main() {
    println!("cargo:rerun-if-changed=native");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux")
        || std::env::var_os("CARGO_FEATURE_LINUX_NATIVE").is_none()
    {
        return;
    }
    let mut build = cc::Build::new();
    build.files(["native/pipewire.c", "native/encode.c", "native/decode.c"]);
    build.flag_if_supported("-std=gnu11");
    for name in ["libpipewire-0.3", "libspa-0.2", "egl", "glesv2", "libdrm"] {
        let library = pkg_config::Config::new()
            .probe(name)
            .unwrap_or_else(|error| {
                panic!("Linux video requires {name}; see docs/linux.md: {error}")
            });
        build.includes(library.include_paths);
    }
    println!("cargo:rerun-if-env-changed=VSM_FFMPEG_PREFIX");
    let root = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let prefix = std::env::var_os("VSM_FFMPEG_PREFIX")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.join("../../.deps/ffmpeg-lgpl/install"));
    let prefix = prefix.canonicalize().expect(
        "Missing isolated LGPL FFmpeg. Run python3 tools/build-linux-ffmpeg.py; system GPL FFmpeg is not used",
    );
    let include = prefix.join("include");
    let lib = prefix.join("lib");
    println!("cargo::metadata=ffmpeg_lib_dir={}", lib.display());
    build.include(&include);
    for name in ["avformat", "avcodec", "avutil", "swscale", "swresample"] {
        let path = lib.join(format!("lib{name}-vsm.so"));
        assert!(path.exists(), "Missing {}", path.display());
        println!("cargo:rerun-if-changed={}", path.display());
        println!("cargo:rustc-link-lib=dylib={name}-vsm");
    }
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib.display());
    println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN/lib");
    if std::env::var("HOST").unwrap() == std::env::var("TARGET").unwrap() {
        let probe = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap())
            .join("check-codec-license");
        let status = build
            .get_compiler()
            .to_command()
            .arg("native/check_codecs.c")
            .arg(format!("-I{}", include.display()))
            .arg(format!("-L{}", lib.display()))
            .arg(format!("-Wl,-rpath,{}", lib.display()))
            .args([
                "-lavformat-vsm",
                "-lavcodec-vsm",
                "-lavutil-vsm",
                "-lswscale-vsm",
                "-lswresample-vsm",
            ])
            .arg("-o")
            .arg(&probe)
            .status()
            .expect("Compile FFmpeg license check");
        assert!(status.success(), "Compile FFmpeg license check failed");
        let result = std::process::Command::new(probe)
            .output()
            .expect("Run FFmpeg license check");
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    build.compile("vsm_linux_video");
}
