#!/bin/sh
# Clippy for the macOS (host) target: the merge-gate flags plus the allow list in
# tools/macos/clippy-allow.txt. CI and tools/macos/verify.sh both call this script, so the list
# lives in one place. Extra arguments go to cargo clippy (before the `--`).
cd "$(dirname "$0")/../.." || exit 1
allow=$(sed -e '/^[[:space:]]*#/d' -e '/^[[:space:]]*$/d' -e 's/^[[:space:]]*/-A /' tools/macos/clippy-allow.txt | tr '\n' ' ')
# shellcheck disable=SC2086
exec cargo clippy --workspace --all-targets --locked "$@" -- -D warnings $allow
