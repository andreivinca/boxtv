#!/usr/bin/env bash
# Instalează sau actualizează BoxTV pe boxdev, cu programele incluse, din arhiva făcută de deploy/package.sh.
# Cu GATA=1 folosește arhiva existentă, fără să compileze din nou.
set -euo pipefail
cd "$(dirname "$0")/.."
lib=$HOME/.local/lib/boxtv
[ -n "${GATA:-}" ] || deploy/package.sh
umask 077

rm -rf "$lib.new"; mkdir -p "$lib.new" "$HOME/.local/bin"
tar -C "$lib.new" --strip-components=1 -xzf "target/pachet/boxtv-linux-$(uname -m).tar.gz"
install -Dm644 -t "$HOME/.config/systemd/user" deploy/boxtv.service
systemctl --user daemon-reload
systemctl --user stop boxtv
rm -rf "$lib"; mv "$lib.new" "$lib"
ln -sfn "$lib/boxtv" "$HOME/.local/bin/boxtv"
systemctl --user enable boxtv
systemctl --user start boxtv
docker compose -f deploy/compose.yaml up -d
echo "BoxTV: http://192.168.1.141:9092"
