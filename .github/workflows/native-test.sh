#!/usr/bin/env bash
set -euo pipefail
cd /home/builder/app
umask 077
cargo test --locked --offline --workspace
