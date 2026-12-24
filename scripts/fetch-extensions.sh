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
  names=(unity_catalog delta httpfs postgres_scanner avro iceberg athena redshift)
fi

dir="$(dirname "$0")/../extensions/${version}/${platform}"
mkdir -p "$dir"

fetch() {
  echo "fetching $1"
  curl --fail --silent --show-error --location "$1" --output "$2"
}

# AWS publishes these in its own repository and signs them with its own keys,
# so they are kept apart, with the repository's key file beside them.
aws_repo=""
aws_repository() {
  [ -n "$aws_repo" ] && return
  mkdir -p "${dir}/aws"
  meta="${dir}/aws/duckdb-extension-repo.json"
  fetch "https://aws.amazon.com/.well-known/duckdb-extension-repo.json" "$meta"
  aws_repo="$(tr -d '\n' < "$meta" | sed -n 's/.*"repository_url"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p')"
  case "$aws_repo" in
    https://*) ;;
    *) echo "no https repository_url in AWS's repository file" >&2; exit 1 ;;
  esac
  # The host's file may only point at the repository; the keys are then in the repository's own.
  if ! grep -q '"signature_keys"' "$meta"; then
    fetch "${aws_repo}/.well-known/duckdb-extension-repo.json" "$meta"
    grep -q '"signature_keys"' "$meta" || { echo "AWS's repository file has no signing keys" >&2; exit 1; }
  fi
}

for name in "${names[@]}"; do
  case "$name" in
    athena|redshift)
      aws_repository
      out="${dir}/aws/${name}.duckdb_extension.gz"
      fetch "${aws_repo}/${version}/${platform}/${name}.duckdb_extension.gz" "$out"
      ;;
    *)
      out="${dir}/${name}.duckdb_extension.gz"
      fetch "http://extensions.duckdb.org/${version}/${platform}/${name}.duckdb_extension.gz" "$out"
      ;;
  esac
  # A truncated download would be embedded as-is, so check it unpacks.
  gzip --test "$out"
done
echo "done: $(find "$dir" -name '*.duckdb_extension.gz' | wc -l) extensions in ${dir}"
