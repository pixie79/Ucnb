//! Embeds DuckDB extension files, if any have been fetched, so the binary
//! never has to download them. See scripts/fetch-extensions.sh.
//!
//! Layout (the same as extensions.duckdb.org):
//!   extensions/<duckdb version>/<platform>/<name>.duckdb_extension.gz

use std::fmt::Write as _;
use std::path::PathBuf;
use std::{env, fs};

fn main() {
    let root = env::var_os("UCNB_EXTENSIONS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("extensions")
        });
    println!("cargo:rerun-if-env-changed=UCNB_EXTENSIONS_DIR");
    println!("cargo:rerun-if-changed={}", root.display());

    let os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    // DuckDB's names for the platforms it publishes extensions for.
    let platform = format!(
        "{}_{}",
        match os.as_str() {
            "macos" => "osx",
            other => other,
        },
        match arch.as_str() {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            other => other,
        }
    );

    let mut code = String::from("pub static EMBEDDED: &[Embedded] = &[\n");
    let versions = fs::read_dir(&root).into_iter().flatten().flatten();
    for version in versions {
        let dir = version.path().join(&platform);
        for file in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = file.path();
            let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".duckdb_extension.gz"))
            else {
                continue;
            };
            writeln!(
                code,
                "    Embedded {{ version: {:?}, name: {:?}, gz: include_bytes!({:?}) }},",
                version.file_name().to_string_lossy(),
                name,
                path.display().to_string()
            )
            .unwrap();
            println!(
                "cargo:warning=embedding DuckDB extension {name} ({} {platform})",
                version.file_name().to_string_lossy()
            );
        }
    }
    code.push_str("];\n");
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("embedded_extensions.rs"),
        code,
    )
    .unwrap();
}
