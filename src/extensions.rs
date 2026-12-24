//! DuckDB extensions carried inside the binary.
//!
//! DuckDB normally downloads an extension the first time it is used, which
//! a corporate firewall may block. When extension files were present at
//! build time (see `build.rs`), they are unpacked to a private folder at
//! start-up and DuckDB is told to look only there. They are DuckDB's own
//! signed builds, so DuckDB still verifies them when it loads them.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use duckdb::Connection;

use crate::sql;

pub struct Embedded {
    /// The DuckDB version the file was built for, e.g. `v2.0.1`.
    pub version: &'static str,
    pub name: &'static str,
    /// From AWS's own repository (signed with AWS's keys), not DuckDB's.
    pub aws: bool,
    pub gz: &'static [u8],
}

/// The name ucnb registers its carried copy of AWS's repository under.
pub const AWS_REPOSITORY: &str = "ucnb_aws";
/// Extensions that AWS publishes at aws.amazon.com, outside DuckDB's own repositories.
pub const AWS_EXTENSIONS: [&str; 2] = ["athena", "redshift"];

include!(concat!(env!("OUT_DIR"), "/embedded_extensions.rs"));

pub(crate) fn cache_root() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|h| h.join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("ucnb")
        .join("extensions")
}

/// Unpack `gz` to `target` unless an identical-length file is already there.
fn unpack(gz: &[u8], target: &Path) -> Result<()> {
    // gzip ends with the uncompressed length (mod 2^32), little-endian.
    let expected = gz
        .last_chunk::<4>()
        .map(|b| u64::from(u32::from_le_bytes(*b)));
    if let (Ok(meta), Some(len)) = (fs::metadata(target), expected)
        && meta.len() & 0xffff_ffff == len
    {
        return Ok(());
    }
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(gz).read_to_end(&mut bytes)?;
    // Write beside the target, then rename: a crash never leaves half a file.
    let tmp = target.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, target)?;
    Ok(())
}

/// Put `bytes` at `target` unless they are there already. Another ucnb starting at the
/// same moment shares this folder, so the file appears whole or not at all.
fn publish(target: &Path, bytes: &[u8]) -> Result<()> {
    if fs::read(target).is_ok_and(|have| have == bytes) {
        return Ok(());
    }
    // Unique per process and per call: engines opened side by side in one process too.
    static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = target.with_extension(format!("tmp{}-{call}", std::process::id()));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, target)?;
    Ok(())
}

/// Make the embedded extensions for this DuckDB available offline, using
/// `root` as the extension folder. Returns their names; empty in a build
/// that embeds none (DuckDB then downloads on demand, as usual).
pub fn install_from(
    conn: &Connection,
    embedded: &[Embedded],
    aws_keys: &[(&str, &str)],
    root: &Path,
) -> Result<Vec<&'static str>> {
    if embedded.is_empty() {
        return Ok(Vec::new());
    }
    let version: String =
        conn.query_row("SELECT library_version FROM pragma_version()", [], |r| {
            r.get(0)
        })?;
    let platform: String = conn.query_row("PRAGMA platform", [], |r| r.get(0))?;
    let mine: Vec<_> = embedded.iter().filter(|e| e.version == version).collect();
    if mine.is_empty() {
        let have: Vec<_> = embedded.iter().map(|e| e.version).collect();
        bail!(
            "this build embeds extensions for {have:?} but its DuckDB is {version}; rebuild with matching extension files"
        );
    }
    // The layout DuckDB itself uses under its extension folder.
    let dir = root.join(&version).join(&platform);
    fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // DuckDB loads code from here: nobody else may write to it.
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    }
    for e in mine.iter().filter(|e| !e.aws) {
        unpack(e.gz, &dir.join(format!("{}.duckdb_extension", e.name)))
            .with_context(|| format!("cannot unpack the {} extension", e.name))?;
    }
    let folder = root
        .to_str()
        .context("extension folder path is not valid UTF-8")?;
    conn.execute_batch(&format!(
        "SET extension_directory = {}; SET autoinstall_known_extensions = false;",
        sql::quote_lit(folder)
    ))?;

    // AWS's extensions are signed with AWS's keys, so DuckDB takes them only from a
    // registered repository: a folder here, laid out as one, with the keys fetched at build time.
    let theirs: Vec<_> = mine.iter().filter(|e| e.aws).collect();
    if !theirs.is_empty() {
        let keys = aws_keys
            .iter()
            .find(|(v, _)| *v == version)
            .context("this build embeds AWS extensions without their repository's keys")?
            .1;
        let repo = root.join("aws-repository");
        let files = repo.join(&version).join(&platform);
        fs::create_dir_all(&files)?;
        fs::create_dir_all(repo.join(".well-known"))?;
        publish(
            &repo.join(".well-known/duckdb-extension-repo.json"),
            keys.as_bytes(),
        )?;
        let mut batch = format!(
            "SET allow_extension_repositories = 'allowed'; \
             CREATE OR REPLACE EXTENSION REPOSITORY {AWS_REPOSITORY} WITH PREFIX {};",
            sql::quote_lit(
                repo.to_str()
                    .context("extension folder path is not valid UTF-8")?
            )
        );
        for e in &theirs {
            publish(&files.join(format!("{}.duckdb_extension.gz", e.name)), e.gz)?;
            batch.push_str(&format!(" INSTALL {} FROM {AWS_REPOSITORY};", e.name));
        }
        // shortcut: the setting stays 'allowed', because DuckDB stops trusting this repository's
        // keys at LOAD once it is tightened; load eagerly and forbid if that ever matters.
        conn.execute_batch(&batch)
            .context("cannot install the embedded AWS extensions")?;
    }
    Ok(mine.iter().map(|e| e.name).collect())
}

pub fn install(conn: &Connection) -> Result<Vec<&'static str>> {
    install_from(conn, EMBEDDED, AWS_KEYS, &cache_root())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn gz(bytes: &[u8]) -> &'static [u8] {
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(bytes).unwrap();
        enc.finish().unwrap().leak()
    }

    #[test]
    fn unpacks_matching_versions_into_duckdbs_layout() {
        let conn = Connection::open_in_memory().unwrap();
        let version: String = conn
            .query_row("SELECT library_version FROM pragma_version()", [], |r| {
                r.get(0)
            })
            .unwrap();
        let platform: String = conn.query_row("PRAGMA platform", [], |r| r.get(0)).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let embedded = [
            Embedded {
                version: version.clone().leak(),
                name: "fake",
                aws: false,
                gz: gz(b"extension bytes"),
            },
            Embedded {
                version: "v0.0.0",
                name: "old",
                aws: false,
                gz: gz(b"x"),
            },
        ];
        assert_eq!(
            install_from(&conn, &embedded, &[], dir.path()).unwrap(),
            ["fake"]
        );
        let file = dir
            .path()
            .join(&version)
            .join(&platform)
            .join("fake.duckdb_extension");
        assert_eq!(fs::read(&file).unwrap(), b"extension bytes");
        assert!(!dir.path().join("v0.0.0").exists());
        let (folder, auto): (String, bool) = conn
            .query_row("SELECT current_setting('extension_directory'), current_setting('autoinstall_known_extensions')", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(
            (folder.as_str(), auto),
            (dir.path().to_str().unwrap(), false)
        );

        // A second start leaves a good file alone and repairs a damaged one.
        let stamp = fs::metadata(&file).unwrap().modified().unwrap();
        install_from(&conn, &embedded, &[], dir.path()).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), stamp);
        fs::write(&file, b"cut short").unwrap();
        install_from(&conn, &embedded, &[], dir.path()).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"extension bytes");
    }

    #[test]
    fn aws_extensions_go_through_a_local_repository_with_their_keys() {
        let dir = tempfile::tempdir().unwrap();
        let conn = Connection::open_with_flags(
            ":memory:",
            duckdb::Config::default()
                .with(
                    "extension_repository_directory",
                    dir.path().join("definitions").to_str().unwrap(),
                )
                .unwrap(),
        )
        .unwrap();
        let version: String = conn
            .query_row("SELECT library_version FROM pragma_version()", [], |r| {
                r.get(0)
            })
            .unwrap();
        let theirs = [Embedded {
            version: version.clone().leak(),
            name: "athena",
            aws: true,
            gz: gz(b"not an extension"),
        }];
        // No keys, no install.
        assert!(install_from(&conn, &theirs, &[], dir.path()).is_err());
        // With keys the repository is registered and DuckDB reads our file: it is refused
        // only for not being an extension, which is DuckDB checking what it was given.
        let key = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAlxw9sMH9QozUinAwhL3oBarl+1l8/3qKH37RCbvC4GKBpkPz0z9FAZBKvp0V9+DutrxOjNfSqfpoMiHdjLVShaAUoHSwrfr5UrvZudCkDI++bPTHs0DdC1bSxMTTTv9Lkhrx7eHDHM/cjbB/eU7vwRQNVUYp1uXnPc68p3ltovBPvNigHBQfDveeoCZRvC9a452NmDPEy+3CrQ6RyJL3cC61v6L4/eyxfAhS31NkwuzOt+BvYp+blPyJFsH13FvxyxcTm2R2ETmR9Z/ATZiAZt/JwxN2/81Y1eCIA/jrv5AQPeZhH7OATQw4NmxIWOJvCxRdgTlbG5W9hEpAMh83vwIDAQAB";
        let metadata = format!(
            r#"{{"version": 1, "repository_url": "https://example.org", "signature_keys": ["{key}"]}}"#
        );
        let keys = [(&*version, &*metadata)];
        let err = format!(
            "{:#}",
            install_from(&conn, &theirs, &keys, dir.path()).unwrap_err()
        );
        assert!(err.contains("valid DuckDB extension"), "{err}");
        let registered: i64 = conn
            .query_row(
                "SELECT count(*) FROM duckdb_extension_repositories() WHERE repository_name = 'ucnb_aws'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(registered, 1);
    }

    #[test]
    fn wrong_version_is_refused_and_no_extensions_is_a_no_op() {
        let conn = Connection::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let stale = [Embedded {
            version: "v0.0.0",
            name: "old",
            aws: false,
            gz: gz(b"x"),
        }];
        let err = install_from(&conn, &stale, &[], dir.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains("v0.0.0") && err.contains("rebuild"), "{err}");
        assert!(
            install_from(&conn, &[], &[], dir.path())
                .unwrap()
                .is_empty()
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
