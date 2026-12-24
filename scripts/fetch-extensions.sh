#!/usr/bin/env bash
# Download DuckDB extension files so the next build embeds them and the
# binary never needs to fetch them at run time.
#
#   scripts/fetch-extensions.sh v2.0.1 linux_amd64
#   scripts/fetch-extensions.sh v2.0.1 osx_arm64 unity_catalog delta httpfs azure
#
# The version must be exactly the DuckDB version the build links (ucnb
# refuses to start otherwise). Platforms: linux_amd64, linux_arm64,
# osx_amd64, osx_arm64, windows_amd64, windows_arm64. Run it once per
# platform you build.
set -euo pipefail

version="${1:?DuckDB version, e.g. v2.0.1}"
platform="${2:?platform, e.g. linux_amd64}"
shift 2
names=("$@")
if [ "${#names[@]}" -eq 0 ]; then
  names=(unity_catalog delta httpfs postgres_scanner avro iceberg)
fi

dir="$(dirname "$0")/../extensions/${version}/${platform}"
mkdir -p "$dir"
for name in "${names[@]}"; do
  url="http://extensions.duckdb.org/${version}/${platform}/${name}.duckdb_extension.gz"
  echo "fetching ${url}"
  curl --fail --silent --show-error --location "$url" --output "${dir}/${name}.duckdb_extension.gz"
  # A truncated download would be embedded as-is, so check it unpacks.
  gzip --test "${dir}/${name}.duckdb_extension.gz"
done
echo "done: $(ls "$dir" | wc -l) files in ${dir}"
