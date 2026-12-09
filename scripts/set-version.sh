#!/usr/bin/env bash
# Đặt version của crate kde-files trong Cargo.toml và Cargo.lock (dùng bởi CI / semantic-release).
set -euo pipefail
V="$1"
cd "$(dirname "$0")/.."
perl -0pi -e 's/^version = "[^"]*"/version = "'"$V"'"/m' Cargo.toml
perl -0pi -e 's/(name = "kde-files"\r?\nversion = ")[^"]*/${1}'"$V"'/' Cargo.lock
grep -m1 '^version' Cargo.toml
