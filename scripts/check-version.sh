#!/usr/bin/env bash
# Fails when a release tag and the versions written in the project disagree.
# Usage: check-version.sh v0.1.5
set -euo pipefail
cd "$(dirname "$0")/.."

expected="${1#v}"
status=0
check() {
  if [ "$2" != "$expected" ]; then
    echo "$1 has version '$2', expected '$expected'" >&2
    status=1
  fi
}

json_version() {
  sed -n 's/^  "version": "\(.*\)",$/\1/p' "$1" | head -n 1
}

check package.json "$(json_version package.json)"
check package-lock.json "$(json_version package-lock.json)"
check src-tauri/tauri.conf.json "$(json_version src-tauri/tauri.conf.json)"
check src-tauri/Cargo.toml "$(sed -n 's/^version = "\(.*\)"$/\1/p' src-tauri/Cargo.toml | head -n 1)"
check src-tauri/Cargo.lock "$(grep -A 1 '^name = "specloupe-app"$' src-tauri/Cargo.lock | sed -n 's/^version = "\(.*\)"$/\1/p')"
check src/i18n/en.ts "$(sed -n 's/^ *version: "v\(.*\)",$/\1/p' src/i18n/en.ts)"

[ "$status" -eq 0 ] && echo "All versions are $expected"
exit "$status"
