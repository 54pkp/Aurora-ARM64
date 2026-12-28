// Build only our shim against verified, locally generated FFmpeg headers.
// Never link or distribute upstream libraries. The release package loads the
// fixed runtime SONAMEs from /usr/lib64; only isolated CI fixture builds use
// the explicitly built, matching SDK test libraries.
use std::path::PathBuf;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(aurora_local_codec)");
    println!("cargo:rustc-check-cfg=cfg(aurora_codec_fixture)");
    println!("cargo:rerun-if-changed=src/local_playback_ffi.c");
    println!("cargo:rerun-if-env-changed=AURORA_FFMPEG_SDK");
    println!("cargo:rerun-if-env-changed=AURORA_CODEC_TEST_LIBDIR");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") { return; }
    let arch=std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let Some(sdk)=std::env::var_os("AURORA_FFMPEG_SDK").map(PathBuf::from) else {
        assert_ne!(arch,"aarch64","native ARM64 build requires a verified FFmpeg 8.1.4 SDK (AURORA_FFMPEG_SDK)");
        return;
    };
    let sdk=sdk.canonicalize().expect("verified configured SDK root");
    for file in ["libavcodec/avcodec.h","libavutil/avconfig.h","libavutil/version.h",
                 "libswscale/swscale.h","libswresample/swresample.h"] {
        assert!(sdk.join(file).is_file(),"missing generated SDK header: {file}");
        println!("cargo:rerun-if-changed={}", sdk.join(file).display());
    }
    let mut build=cc::Build::new();
    build.include(&sdk).file("src/local_playback_ffi.c").flag("-std=gnu11").flag("-Werror=implicit-function-declaration");
    if let Some(path)=std::env::var_os("AURORA_CODEC_TEST_LIBDIR") {
        let root=PathBuf::from(path).canonicalize().expect("fixture runtime directory");
        // Explicitly segregate nonproduction fixture build. No test path is
        // read at runtime, and no production artifact may use this setting.
        let path=root.to_str().expect("fixture path UTF-8");
        assert!(path.starts_with('/') && !path.contains(['"', '\\', '\n', '\r']));
        let quoted=format!("\"{path}\"");
        build.define("AURORA_CODEC_TEST_LIBDIR",Some(quoted.as_str()));
        println!("cargo:rustc-cfg=aurora_codec_fixture");
    }
    build.compile("aurora_local_codec");
    println!("cargo:rustc-link-lib=dl");
    println!("cargo:rustc-cfg=aurora_local_codec");
}
