---
name: offline-release
description: Produce a ucnb release binary with DuckDB and its extensions built in, so it runs behind a firewall with no downloads. Use when asked for a release build, an offline or air-gapped build, or when the DuckDB version changes.
---

# Offline release build

For a normal release, push a tag `vX.Y.Z`: `.github/workflows/release.yml`
does every step below for six platforms. Use the steps by hand for a
one-off or air-gapped build.

The release binary carries DuckDB (compiled in) and DuckDB's signed
extension files (embedded, unpacked on first start). See ADR-0008.

## Steps

1. Find the DuckDB version the build links. The `duckdb` crate version
   encodes it: `1.20001.x` is DuckDB `v2.0.1`.

2. Fetch the extensions for each target platform. The version must match
   exactly; ucnb refuses to start on a mismatch.

```zsh
scripts/fetch-extensions.sh v2.0.1 linux_amd64
```

   Platforms: `linux_amd64`, `linux_arm64`, `osx_amd64`, `osx_arm64`,
   `windows_amd64`. Add `azure` after the platform for Azure storage.
   Files land in `extensions/`, which is git-ignored.

3. Build on (or for) that platform.

```zsh
cargo build --release --features bundled
```

   The build prints one `embedding DuckDB extension ...` line per file.
   No such lines means nothing was embedded.

4. Verify with the network unplugged or blocked.

```zsh
target/release/ucnb --local --write sql "LOAD unity_catalog; SELECT extension_name FROM duckdb_extensions() WHERE loaded AND extension_name = 'unity_catalog'"
```

```zsh
UCNB_BIN=target/release/ucnb node tests/e2e-uc.mjs
```

   Both must succeed. `ldd target/release/ucnb` should list no DuckDB
   library.

## When the DuckDB version changes

Bump the `duckdb` crate, delete the old folder under `extensions/`, fetch
again, rebuild, and rerun step 4. Extensions for one DuckDB version do
not load in another.

## Known sizes

About 143 MB on Linux x86-64 with the three default extensions. First
start takes about three seconds to unpack; later starts about 50 ms.
