#!/bin/sh
set -eu
cd "$(dirname "$0")"
cargo test --offline --locked
python3 check.py
