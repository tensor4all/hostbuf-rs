#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
mkdir -p target
scratch=$(mktemp -d "$PWD/target/compile-fail.XXXXXX")
trap 'rm -rf "$scratch"' EXIT
cargo build --lib --target-dir "$scratch"
for source in tests/compile_fail/*.rs; do
    if rustc --edition=2021 --extern "hostbuf=$scratch/debug/libhostbuf.rlib" \
        --out-dir "$scratch" "$source" > "$scratch/diagnostics" 2>&1; then
        printf 'Unexpected compilation success: %s\n' "$source" >&2
        exit 1
    fi
    if ! grep -Fq 'error[E0277]' "$scratch/diagnostics"; then
        printf 'Wrong failure for %s\n' "$source" >&2
        exit 1
    fi
    printf 'Rejected as expected: %s\n' "$source"
done
