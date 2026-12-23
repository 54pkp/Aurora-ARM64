//! This is a standalone test build. The product never depends on this crate.
//! Select parent declarations by kind and identifier, not line numbers or comments.
use quote::ToTokens;
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
};
use syn::Item;

fn select(root: &Path, name: &str, required: &[(&str, &str)]) -> String {
    let path = root.join(name);
    println!("cargo:rerun-if-changed={}", path.display());
    let text = fs::read_to_string(&path).expect("production module");
    let file = syn::parse_file(&text).expect("Rust syntax");
    let mut used = BTreeSet::new();
    let mut code = String::new();
    for item in &file.items {
        let (kind, ident) = match item {
            Item::Const(x) => ("const", &x.ident),
            Item::Static(x) => ("static", &x.ident),
            Item::Struct(x) => ("struct", &x.ident),
            Item::Enum(x) => ("enum", &x.ident),
            Item::Fn(x) => ("fn", &x.sig.ident),
            _ => continue,
        };
        let key = ident.to_string();
        if required.contains(&(kind, key.as_str())) {
            assert!(used.insert((kind, key)), "ambiguous production declaration");
            code.push_str(&item.to_token_stream().to_string());
            code.push('\n');
        }
    }
    assert_eq!(used.len(), required.len(), "missing selection in {name}");
    // Deliberately leave the process gate, authentication, network connector
    // and real filesystem inventory outside the test executable.
    for forbidden in [
        "TcpStream",
        "authentication",
        "/proc",
        "/home",
        "127.0.0.1",
        "reqwest",
        "read_dir",
        "BaseDirs",
    ] {
        assert!(
            !code.contains(forbidden),
            "unexpected production access in selected declaration"
        );
    }
    code
}

fn main() {
    println!("cargo:rerun-if-env-changed=HOST_CHECK_ROOT");
    let repo = PathBuf::from(env::var_os("HOST_CHECK_ROOT").expect("use check.py"));
    let root = repo.join("apps/desktop/src/bigpicture/quick_access/decky");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for (name, visibility, path) in [
        ("runtime", "", "host/runtime.rs"),
        ("touch", "", "host/touch.rs"),
        ("real_renderer", "", "renderer.rs"),
        ("redaction", "", "redaction.rs"),
        ("standard", "pub(super) ", "loader/standard.rs"),
    ] {
        let path = root.join(path);
        assert!(path.symlink_metadata().unwrap().is_file());
        println!("cargo:rerun-if-changed={}", path.display());
        fs::write(
            out.join(format!("{name}_module.rs")),
            format!("#[path={path:?}] {visibility}mod {name};\n"),
        )
        .unwrap();
        if name == "runtime" {
            // A #[path]-loaded file resolves its child modules beside it, not
            // in a runtime/ directory. Copy the production pair flat into
            // OUT_DIR so the real `mod turnip_read_ingress;` resolves.
            let runtime_copy = out.join("runtime_module_body.rs");
            fs::copy(&path, &runtime_copy).unwrap();
            let ingress = root.join("host/runtime/turnip_read_ingress.rs");
            assert!(ingress.symlink_metadata().unwrap().is_file());
            println!("cargo:rerun-if-changed={}", ingress.display());
            fs::copy(&ingress, out.join("turnip_read_ingress.rs")).unwrap();
            fs::write(
                out.join("runtime_module.rs"),
                format!("#[path={runtime_copy:?}] {visibility}mod {name};\n"),
            )
            .unwrap();
        }
    }
    let process_guard = repo.join("apps/desktop/src/bigpicture/system/process_guard.rs");
    assert!(process_guard.symlink_metadata().unwrap().is_file());
    println!("cargo:rerun-if-changed={}", process_guard.display());
    fs::write(
        out.join("process_guard_module.rs"),
        format!("#[path={process_guard:?}] pub(crate) mod process_guard;\n"),
    )
    .unwrap();
    fs::write(
        out.join("parent.rs"),
        select(
            &root,
            "host.rs",
            &[
                ("enum", "Action"),
                ("enum", "Notice"),
                ("struct", "Review"),
                ("enum", "ReviewKind"),
            ],
        ),
    )
    .unwrap();
    fs::write(
        out.join("metadata.rs"),
        select(
            &root,
            "inventory.rs",
            &[
                ("enum", "Status"),
                ("struct", "Plugin"),
                ("fn", "valid_label"),
                ("fn", "displayable"),
            ],
        ),
    )
    .unwrap();
    fs::write(
        out.join("protocol.rs"),
        select(
            &root,
            "loader.rs",
            &[
                ("const", "LIMIT"),
                ("static", "CONNECTION"),
                ("struct", "Loaded"),
                ("enum", "Failure"),
                ("fn", "request_id"),
                ("fn", "inventory_call"),
                ("fn", "acknowledge"),
                ("fn", "decode_inventory"),
            ],
        ),
    )
    .unwrap();
}
