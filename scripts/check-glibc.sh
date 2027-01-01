#!/usr/bin/env bash
# Fails when a package needs a newer glibc than allowed.
# Usage: check-glibc.sh <max-version> <directory with the .deb and .AppImage>
set -euo pipefail
export LC_ALL=C

max="$1"
packages="$(realpath "$2")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# Newest glibc version required by any program or library below a directory.
newest_glibc() {
  find "$1" -type f \( -perm -u+x -o -name '*.so*' \) -exec readelf -VW {} + 2>/dev/null |
    grep -oE 'Name: GLIBC_[0-9.]+' | sed 's/.*GLIBC_//' | sort -uV | tail -n 1
}

mkdir "$work/deb" "$work/appimage"
dpkg-deb -x "$packages"/*.deb "$work/deb"
appimage=("$packages"/*.AppImage)
(cd "$work/appimage" && "${appimage[0]}" --appimage-extract > /dev/null)

status=0
for package in deb appimage; do
  # readelf fails on every script it is given; an empty result is what matters here.
  needed="$(newest_glibc "$work/$package" || true)"
  if [ -z "$needed" ]; then
    echo "$package: no glibc requirement found, the check is broken" >&2
    status=1
  elif [ "$(printf '%s\n' "$needed" "$max" | sort -V | tail -n 1)" != "$max" ]; then
    echo "$package: needs glibc $needed, the limit is $max" >&2
    status=1
  else
    echo "$package: needs glibc $needed (limit $max)"
  fi
done
exit "$status"
