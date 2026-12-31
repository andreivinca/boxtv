#!/usr/bin/env bash
# Oprește BoxTV și reactivează automatizarea veche. Descărcările și copiile rămân pe disc.
set -euo pipefail
cd "$(dirname "$0")/.."
media=$HOME/media backup=$HOME/media/backup-boxtv history=$HOME/media/tv-work/published.json
[[ -d $backup ]] || { echo "Lipsește $backup"; exit 1; }
systemctl --user disable --now boxtv-web boxtv-worker
docker compose -f deploy/compose.yaml down

# prepare.py nu cunoaște copiile făcute de BoxTV; i le trecem în istoric ca să nu le refacă.
[[ -e $history ]] || echo '{}' >"$history"
sqlite3 -separator $'\t' "$HOME/.local/state/boxtv/boxtv.db" \
  "SELECT rel_path, size, coalesce(target,'') FROM media WHERE state IN ('ready','indexing','deleted')" |
while IFS=$'\t' read -r rel size target; do
  for root in complete incomplete; do
    file=$media/downloads/$root/$rel
    [[ -f $file ]] || continue
    ns=$(stat -c %.9Y "$file"); ns=${ns//[.,]/}
    jq --arg k "$rel" --argjson s "$size" --argjson m "$ns" --arg n "${target%.mp4}" \
      'if has($k) then . else .[$k]={sig:[$s,$m],name:$n} end' "$history" >"$history.tmp"
    mv "$history.tmp" "$history"
    break
  done
done
cp -p "$backup/minidlna.conf" "$media/readymedia/minidlna.conf"
docker compose -f "$media/compose.yaml" restart readymedia
systemctl --user enable --now philips-tv.timer
echo "Automatizarea veche este activă."
