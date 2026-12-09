#!/usr/bin/env bash
# Provides verified native libraries to the sherpa-onnx Rust crate's build script.
set -euo pipefail

version=2.0.3
case "$(uname -s):$(uname -m)" in
  Linux:x86_64) target=linux-x64; hash=f927e695d29b8c7ea3fda97eed215204b210fd57f9faf990a93377bac098ad57 ;;
  Darwin:arm64) target=osx-arm64; hash=c86468ad8f79b679550f0865cc1a67747f58b8cc8780623ed7d8367fd4b541a3 ;;
  Darwin:x86_64) target=osx-x64; hash=aa2669f175bc3b496788308e211e1bbb792ca7ba654f79db69bf20bef1d597a0 ;;
  *) echo '当前平台没有配置 sherpa-onnx 静态库' >&2; exit 1 ;;
esac
directory=${1:?请传入静态库缓存目录}
mkdir -p "$directory"
stem="sherpa-onnx-v$version-$target-static-lib"
archive="$directory/$stem.tar.bz2"
verify() {
  local actual
  if [[ "$(uname -s)" == Darwin ]]; then
    actual=$(shasum -a 256 "$1") || return 1
  else
    actual=$(sha256sum "$1") || return 1
  fi
  [[ "${actual%% *}" == "$hash" ]]
}
if [[ ! -f "$archive" ]] || ! verify "$archive"; then
  partial=$(mktemp "$directory/.native.XXXXXXXX")
  trap 'rm -f "$partial"' EXIT
  curl --fail --location --retry 3 --connect-timeout 15 --output "$partial" \
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/v$version/$stem.tar.bz2"
  verify "$partial"
  mv "$partial" "$archive"
fi
staging=$(mktemp -d "$directory/.extract.XXXXXXXX")
trap 'rm -rf "$staging"' EXIT
tar --no-same-owner -xjf "$archive" -C "$staging"
test -f "$staging/$stem/lib/libonnxruntime.a"
rm -rf "$directory/$stem"
mv "$staging/$stem" "$directory/$stem"
cd "$directory/$stem/lib"
pwd -P
