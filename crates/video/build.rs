// Build only our shim against verified, locally generated FFmpeg headers.
// Never link or distribute upstream libraries. The release package loads the
// fixed runtime SONAMEs from /usr/lib64; only isolated CI fixture builds use
// the explicitly built, matching SDK test libraries.
use std::path::PathBuf;

// Zig/Clang on a Windows host cannot consume the verbatim path returned
// by canonicalize as a C include directory. Derive a same-volume relative
// path from Cargo's actual crate working directory, then independently
// verify that it still resolves to the exact canonical SDK.
#[cfg(windows)]
fn compiler_include_root(sdk: &std::path::Path) -> PathBuf {
    use std::ffi::OsString;
    use std::path::{Component, Path, Prefix};

    fn disk_parts(path: &Path) -> (u8, Vec<OsString>) {
        let mut parts = path.components();
        let disk = match parts.next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(disk) | Prefix::VerbatimDisk(disk) => disk.to_ascii_uppercase(),
                _ => panic!("verified SDK and crate must be on an ordinary Windows drive"),
            },
            _ => panic!("expected absolute Windows drive path"),
        };
        assert!(matches!(parts.next(), Some(Component::RootDir)), "expected rooted drive");
        let normal = parts.map(|part| match part {
            Component::Normal(name) => name.to_os_string(),
            _ => panic!("unexpected component in canonical path"),
        }).collect();
        (disk, normal)
    }

    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR")
        .expect("Cargo manifest directory")).canonicalize().expect("canonical crate directory");
    let cwd = std::env::current_dir().expect("build working directory")
        .canonicalize().expect("canonical build working directory");
    assert_eq!(cwd, manifest, "compiler must run from the Cargo crate directory");

    let (manifest_disk, from) = disk_parts(&manifest);
    let (sdk_disk, to) = disk_parts(sdk);
    assert_eq!(manifest_disk, sdk_disk, "verified SDK must be on the same drive");
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut relative = PathBuf::new();
    for _ in common..from.len() { relative.push(".."); }
    for component in &to[common..] { relative.push(component); }
    if relative.as_os_str().is_empty() { relative.push("."); }
    let relative = PathBuf::from(relative.to_str().expect("SDK include path UTF-8").replace('\\', "/"));
    assert!(relative.is_relative(), "expected relative compiler include");
    assert_eq!(manifest.join(&relative).canonicalize()
        .expect("relative verified SDK path").as_path(), sdk, "SDK include root changed");
    relative
}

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
    #[cfg(windows)]
    let include_sdk = compiler_include_root(&sdk);
    #[cfg(not(windows))]
    let include_sdk = sdk.clone();
    let mut build=cc::Build::new();
    build.include(&include_sdk).file("src/local_playback_ffi.c").flag("-std=gnu11").flag("-Werror=implicit-function-declaration");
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
