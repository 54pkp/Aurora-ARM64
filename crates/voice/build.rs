fn main() {
    println!("cargo:rustc-check-cfg=cfg(aurora_pipewire_native)");
    println!("cargo:rerun-if-changed=src/audio/linux/pw_output.c");
    if std::env::var("CARGO_CFG_TARGET_OS").ok().as_deref() != Some("linux") {
        return;
    }
    // get_time_n includes the buffered-frame field from 0.3.50.
    // get_nsec, the actual comparable stream clock, is exported by official stable 1.0.5 (since 1.0.4).
    // pkg-config checks the target sysroot (never guess a host ABI).
    let Ok(lib) = pkg_config::Config::new()
        .cargo_metadata(false)
        .atleast_version("1.0.5")
        .probe("libpipewire-0.3")
    else {
        println!(
            "cargo:warning=voice: target PipeWire >= 1.0.5 SDK not available; ordinary pw-cat playback retained, no presented reference"
        );
        return;
    };
    let mut c = cc::Build::new();
    c.file("src/audio/linux/pw_output.c");
    for include in lib.include_paths {
        c.include(include);
    }
    for (name, value) in lib.defines {
        c.define(&name, value.as_deref());
    }
    c.flag_if_supported("-std=gnu11")
        .compile("aurora_pw_output");
    // Emit the SDK linkage after the static shim that references it.
    for path in lib.link_paths {
        println!("cargo:rustc-link-search=native={}", path.display());
    }
    for name in lib.libs {
        println!("cargo:rustc-link-lib={name}");
    }
    println!("cargo:rustc-cfg=aurora_pipewire_native");
}
