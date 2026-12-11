use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=assets/openapi.json");
    println!("cargo:rerun-if-changed=static");
    println!("cargo:rerun-if-changed=templates/index.html");
    embed_web_console();
}

/// Compile the web console into the binary.
///
/// An installed binary (`cargo install`) has no source tree next to it, so
/// serving `static/` from the working directory left the console at 404
/// everywhere except a checkout. The generated table maps each URL path under
/// `/static/` to its bytes; `templates/index.html` is the fallback page used
/// when the frontend bundle has not been built.
fn embed_web_console() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let mut files = Vec::new();
    collect(&root.join("static"), &root.join("static"), &mut files);
    files.sort();

    let mut out = String::from("pub static STATIC_FILES: &[(&str, &[u8])] = &[\n");
    for (relative, absolute) in &files {
        println!("cargo:rerun-if-changed={}", absolute.display());
        writeln!(
            out,
            "    ({relative:?}, include_bytes!({:?})),",
            absolute.display().to_string()
        )
        .unwrap();
    }
    out.push_str("];\n");
    let fallback = root.join("templates").join("index.html");
    if fallback.is_file() {
        writeln!(
            out,
            "pub static FALLBACK_INDEX: Option<&[u8]> = Some(include_bytes!({:?}));",
            fallback.display().to_string()
        )
        .unwrap();
    } else {
        out.push_str("pub static FALLBACK_INDEX: Option<&[u8]> = None;\n");
    }

    let dest = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("web_console.rs");
    std::fs::write(dest, out).unwrap();
}

fn collect(base: &Path, dir: &Path, files: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            println!("cargo:rerun-if-changed={}", path.display());
            collect(base, &path, files);
        } else if path.is_file() {
            let relative = path
                .strip_prefix(base)
                .unwrap()
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            files.push((relative, path));
        }
    }
}
