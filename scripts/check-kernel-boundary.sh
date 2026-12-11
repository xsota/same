#!/usr/bin/env sh
set -eu
cd "$(dirname "$0")/.."
cargo test -p same-ext-quest --test kernel_boundary report_kernel_boundary -- --nocapture
