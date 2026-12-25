#!/usr/bin/env bash
# Prints the CHANGELOG.md section for a tag, after checking that the tag matches the version in
# Cargo.toml. Usage: packaging/release-notes.sh v0.1.0
set -euo pipefail

cd "$(dirname "$0")/.."
version=${1#v}
declared=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)
if [[ $version != "$declared" ]]; then
  echo "Tag $1 does not match version $declared in Cargo.toml" >&2
  exit 1
fi
notes=$(awk -v heading="## $version" '
  index($0, "## ") == 1 { found = ($0 == heading || index($0, heading " ") == 1); next }
  found' CHANGELOG.md)
if [[ -z ${notes//[[:space:]]/} ]]; then
  echo "CHANGELOG.md has no section for $version" >&2
  exit 1
fi
echo "$notes"
