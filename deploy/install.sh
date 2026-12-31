#!/usr/bin/env bash
# Instalează sau actualizează BoxTV. La prima rulare salvează configurația și preia rolul philips-tv.timer.
set -euo pipefail
cd "$(dirname "$0")/.."
media=$HOME/media units=$HOME/.config/systemd/user
cargo build --release
umask 077

if [[ ! -e $media/backup-boxtv ]]; then
  tmp=$(mktemp -d "$media/backup-boxtv.XXXX")
  cp -p "$media"/{compose.yaml,transmission.conf} "$media/readymedia/minidlna.conf" "$units"/philips-tv.{service,timer} "$media/tv-work/prepare.py" "$tmp/"
  [[ -e $media/tv-work/published.json ]] && cp -p "$media/tv-work/published.json" "$tmp/"
  mv "$tmp" "$media/backup-boxtv"
  echo "Configurația veche: $media/backup-boxtv"
fi

# Interfața poate porni oricând; workerul abia după ce conversia veche se termină.
install -Dm755 target/release/boxtv "$HOME/.local/bin/boxtv.new"
mv "$HOME/.local/bin/boxtv.new" "$HOME/.local/bin/boxtv"
install -Dm644 -t "$units" deploy/boxtv-{web,worker}.service
systemctl --user daemon-reload
systemctl --user enable boxtv-web boxtv-worker
systemctl --user restart boxtv-web
docker compose -f deploy/compose.yaml up -d

systemctl --user disable --now philips-tv.timer
while [[ $(systemctl --user show -p ActiveState --value philips-tv.service) == activating ]]; do
  echo "Aștept să se termine conversia veche…"; sleep 10
done
systemctl --user restart boxtv-worker
echo "BoxTV: http://192.168.1.141:9092"
