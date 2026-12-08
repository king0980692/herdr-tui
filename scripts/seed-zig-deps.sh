#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../vendor/libghostty-vt"
expected='translate_c-0.0.0-Q_BUWhVNBwDOEcIqub4VFPJPB6D9dgwzUMHTX5KWr8Xr'
actual=$(zig fetch ../zig-deps/translate-c.tar.gz)
if [[ $actual != "$expected" ]]; then
    printf 'Unexpected translate-c package hash: %s\n' "$actual" >&2
    exit 1
fi
