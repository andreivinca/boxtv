#!/usr/bin/env bash
# Instalează sau actualizează BoxTV. Transmission și ReadyMedia rulează din ~/boxtv/compose.yaml.
set -euo pipefail
cd "$(dirname "$0")/.."
units=$HOME/.config/systemd/user
cargo build --release
umask 077

install -Dm755 target/release/boxtv "$HOME/.local/bin/boxtv.new"
mv "$HOME/.local/bin/boxtv.new" "$HOME/.local/bin/boxtv"
install -Dm644 -t "$units" deploy/boxtv-{web,worker}.service
systemctl --user daemon-reload
systemctl --user enable boxtv-web boxtv-worker
systemctl --user restart boxtv-web boxtv-worker
docker compose -f deploy/compose.yaml up -d
echo "BoxTV: http://192.168.1.141:9092"
