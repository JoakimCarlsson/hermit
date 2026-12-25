#!/usr/bin/env bash
# fetch-cef.sh: installs the pinned CEF runtime with the proprietary codecs
# (H.264, AAC) where the cef-dll-sys build script looks for it, so that the
# script does not download the official build, which has none.
#
# Environment:
#   CEF_PATH  root of the CEF runtimes (required); the runtime goes to
#             $CEF_PATH/<cef-version>/cef_<os>_<arch>/, the crate's own layout.
#
# Output: one line naming the runtime directory. A runtime that is already
# installed is left alone.
#
# Exit status: 0 on success, 1 on an unsupported platform, a version that
# differs from the one Cargo.lock pins, another CEF build in the way, or a
# failed download or checksum.
#
# To move to another CEF build, change `release` and the checksums in
# select_platform. Written for bash 3.2, the /bin/bash of macOS.

set -euo pipefail

repository="JoakimCarlsson/hermit-cef"
release="158.0.7+g8900448+chromium-158.0.8127.108"
version="${release%%+*}"

# fail: prints its arguments to stderr and exits with status 1.
fail() {
  echo "fetch-cef.sh: $*" >&2
  exit 1
}

# select_platform: sets `platform` (name in the archive), `directory` (name the
# crate gives the runtime) and `sha256` (the archive's) for this machine.
# Fails on a platform without a pinned archive.
select_platform() {
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64)
      platform=linux64 directory=cef_linux_x86_64
      sha256=94d7f077a7d2fc670cbe81eb08ea1e110c599e45bc0b3cb60bebadddc9454eb5 ;;
    Linux-aarch64)
      platform=linuxarm64 directory=cef_linux_aarch64
      sha256=a0edb8b903dab50faa0575f1b76e666418296b87e30addd8f3d533499e347a16 ;;
    Darwin-arm64)
      platform=macosarm64 directory=cef_macos_aarch64
      sha256=bcd59887fdaa68a152cbe5d20ce1d155aa0549f1c8ba5ad1f3ce620a873b4f87 ;;
    Darwin-x86_64)
      platform=macosx64 directory=cef_macos_x86_64
      sha256=e70b8d9e804d8f73667221eaeffed357b3e2768d9b211994292f2b2476a67275 ;;
    MINGW*-x86_64 | MSYS*-x86_64)
      platform=windows64 directory=cef_windows_x86_64
      sha256=8f6d24770a882c538dd10e50f4ee11821a72a5942aab699a720f8c86297d05bd ;;
    *) fail "no codec-enabled CEF build for $(uname -s) $(uname -m)" ;;
  esac
}

# digest: prints the hash of a file in hexadecimal.
#   $1 algorithm, 1 or 256; $2 path of the file.
digest() {
  if command -v "sha${1}sum" >/dev/null; then
    "sha${1}sum" <"$2" | cut -d' ' -f1
  else
    shasum -a "$1" <"$2" | cut -d' ' -f1
  fi
}

# check_pin: fails unless Cargo.lock pins the CEF version this script installs.
check_pin() {
  local lock pinned
  lock="$(dirname "${BASH_SOURCE[0]}")/../Cargo.lock"
  pinned="$(tr -d '\r' <"$lock" | sed -n '/^name = "cef-dll-sys"$/{n;s/^version = ".*+\(.*\)"$/\1/p;}')"
  [ "$pinned" = "$version" ] ||
    fail "Cargo.lock pins CEF $pinned, this script installs $version; update its release and checksums"
}

# install_runtime: downloads, checks and unpacks the archive.
#   $1 directory to create; it appears only once it is complete.
install_runtime() {
  local target="$1" name archive actual item
  name="cef_binary_${release}_${platform}_minimal"
  stage="$target.part"
  archive="$stage/$name.tar.bz2"
  trap 'rm -rf "$stage"' EXIT
  rm -rf "$stage"
  mkdir -p "$stage/runtime"
  curl -fsSL --retry 3 -o "$archive" \
    "https://github.com/$repository/releases/download/${release//+/%2B}/${name//+/%2B}.tar.bz2"
  actual="$(digest 256 "$archive")"
  [ "$actual" = "$sha256" ] || fail "$name.tar.bz2 has SHA-256 $actual, expected $sha256"
  tar -xjf "$archive" -C "$stage"
  mv "$stage/$name/Release/"* "$stage/runtime/"
  case "$platform" in
    macos*) ;;
    *) mv "$stage/$name/Resources/"* "$stage/runtime/" ;;
  esac
  for item in CMakeLists.txt cmake include libcef_dll CREDITS.html; do
    mv "$stage/$name/$item" "$stage/runtime/"
  done
  printf '{\n  "type": "minimal",\n  "name": "%s",\n  "sha1": "%s",\n  "sha256": "%s"\n}\n' \
    "$name.tar.bz2" "$(digest 1 "$archive")" "$sha256" >"$stage/runtime/archive.json"
  mv "$stage/runtime" "$target"
}

root="${CEF_PATH:?set CEF_PATH to the root of the CEF runtimes}"
if command -v cygpath >/dev/null; then
  root="$(cygpath -u "$root")"
fi
select_platform
check_pin
runtime="$root/$version/$directory"
if [ ! -e "$runtime" ]; then
  install_runtime "$runtime"
elif ! grep -q "$sha256" "$runtime/archive.json" 2>/dev/null; then
  fail "$runtime is not the pinned build of $repository; remove it or set CEF_PATH to another directory"
fi
echo "CEF $version with codecs: $runtime"
