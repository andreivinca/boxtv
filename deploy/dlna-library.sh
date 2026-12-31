#!/usr/bin/env bash
# on: televizorul vede doar biblioteca pregătită (boxdev → Filme / Seriale).
# off: revine la toate descărcările. Rulează „on” după ce ai verificat redarea pe Philips.
set -euo pipefail
conf=${CONF:-$HOME/media/readymedia/minidlna.conf}
case ${1:-} in
  on) dirs=$'media_dir=V,/media/complete/TV' ;;
  off) dirs=$'media_dir=V,/media/complete\nmedia_dir=V,/media/incomplete' ;;
  *) echo "Folosire: $0 on|off"; exit 1 ;;
esac
new=$(grep -v '^media_dir=' "$conf"; echo "$dirs")
# Scriem în același fișier: containerul îl are montat direct.
printf '%s\n' "$new" >"$conf"
if [[ ${CONTAINER:-} ]]; then docker restart "$CONTAINER"; else docker compose -f "$HOME/media/compose.yaml" restart readymedia; fi
