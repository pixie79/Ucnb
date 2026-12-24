//! Embeds DuckDB extension files, if any have been fetched, so the binary
//! never has to download them. See scripts/fetch-extensions.sh.
//!
//! Layout (the same as extensions.duckdb.org):
//!   extensions/<duckdb version>/<platform>/<name>.duckdb_extension.gz
//! and, for extensions AWS publishes in its own repository, with the
//! repository's signing keys beside them:
//!   extensions/<duckdb version>/<platform>/aws/<name>.duckdb_extension.gz
//!   extensions/<duckdb version>/<platform>/aws/duckdb-extension-repo.json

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
    if os == "macos" {
        // On macOS an extension finds DuckDB's functions in this binary by name, so none may be
        // dropped as unused: AWS's athena extension needs some that nothing else calls.
        println!("cargo:rustc-link-arg-bins=-Wl,-export_dynamic");
    }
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
    let mut keys = String::from("pub static AWS_KEYS: &[(&str, &str)] = &[\n");
    let versions = fs::read_dir(&root).into_iter().flatten().flatten();
    for version in versions {
        let dir = version.path().join(&platform);
        let aws = dir.join("aws");
        let metadata = aws.join("duckdb-extension-repo.json");
        if metadata.is_file() {
            writeln!(
                keys,
                "    ({:?}, include_str!({:?})),",
                version.file_name().to_string_lossy(),
                metadata.display().to_string()
            )
            .unwrap();
        }
        let files = [(&dir, false), (&aws, true)]
            .into_iter()
            .flat_map(|(d, aws)| {
                fs::read_dir(d)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(move |f| (f, aws))
            });
        for (file, aws) in files {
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
                "    Embedded {{ version: {:?}, name: {:?}, aws: {aws}, gz: include_bytes!({:?}) }},",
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
    keys.push_str("];\n");
    code.push_str(&keys);
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("embedded_extensions.rs"),
        code,
    )
    .unwrap();
}
