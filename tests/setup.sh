#!/usr/bin/env bash
# Instalarea de la zero, în containere curate: dezarhivare, pagina „Pregătire”, apoi primul torrent.
# tests/setup.sh [debian | arch | fedora | alpine]...   (implicit toate, în paralel)
# Folosește arhiva făcută de deploy/package.sh.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ ${1:-} != --inside ]]; then
  archive=$(realpath "target/pachet/boxtv-linux-$(uname -m).tar.gz") jobs=()
  if [[ $# -eq 0 ]]; then
    set -- debian fedora alpine
    # Arch nu are imagine oficială pentru ARM.
    if [[ $(uname -m) == x86_64 ]]; then set -- "$@" arch; else echo "sărit: arch, fără imagine pentru $(uname -m)"; fi
  fi
  mkdir -p target/setup
  for which in "$@"; do
    # Doar uneltele testului; nimic din ce folosește BoxTV.
    case $which in
      debian) image=debian:stable tools='apt-get update && apt-get install -y curl procps' ;;
      arch) image=archlinux:latest tools='pacman -Sy --noconfirm --needed curl procps-ng' ;;
      fedora) image=fedora:latest tools='dnf install -y curl procps-ng util-linux' ;;
      alpine) image=alpine:latest tools='apk add bash coreutils curl procps runuser shadow' ;;
      *) echo "Folosire: tests/setup.sh [debian | arch | fedora | alpine]..."; exit 2 ;;
    esac
    docker run --rm --init --name "boxtv-setup-$which" -v "$PWD:/src:ro" -v "$archive:/boxtv.tar.gz:ro" "$image" \
      sh -c "($tools) >/tmp/tools.log 2>&1 || { tail /tmp/tools.log; exit 1; }; exec bash /src/tests/setup.sh --inside" \
      >"target/setup/$which.log" 2>&1 & jobs+=("$!:$which")
  done
  failed=0
  # Cât rulează, fiecare trebuie găsit din afara containerului, așa cum l-ar găsi televizorul.
  bridge=$(docker network inspect bridge --format '{{(index .IPAM.Config 0).Gateway}}')
  python3 tests/discover.py "$bridge" $# 240 || { echo "== EȘEC: descoperirea în rețea"; failed=1; }
  for j in "${jobs[@]}"; do
    if wait "${j%%:*}"; then echo "ok: ${j#*:}"; else echo "== EȘEC: ${j#*:}"; tail -n 40 "target/setup/${j#*:}.log"; failed=1; fi
  done
  exit $failed
fi

ui=http://localhost:8790 log=/tmp/boxtv.log app=''
fail() { echo "EȘEC: $*"; tail -n 20 $log /home/ana/.local/share/boxtv/*.log 2>/dev/null; exit 1; }
check() { local what=$1; shift; "$@" >/dev/null 2>&1 || fail "$what"; echo "ok: $what"; }
until_ok() { local what=$1; shift; for _ in $(seq 180); do "$@" >/dev/null 2>&1 && { echo "ok: $what"; return; }; sleep .5; done; fail "$what"; }
useradd -m ana
as() { runuser -u ana -- "$@"; }
as tar xzf /boxtv.tar.gz -C /home/ana
app_dir=/home/ana/boxtv
start() { as env HOME=/home/ana PATH=/usr/local/bin:/usr/bin:/bin BOXTV_IMDB= BOXTV_MARGIN_GIB=0 $app_dir/boxtv >>$log 2>&1 & app=$!; until_ok "BoxTV răspunde" curl -s "$ui/static/icon.svg"; }
code() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
html() { curl -fsS "$@" | sed 's/&amp;/\&/g; s/&#x2f;/\//g; s/&#x27;/'"'"'/g; s/&lt;/</g; s/&gt;/>/g'; }
start

echo "== Fără nimic instalat"
page=$(html $ui/)
check "nu lipsește nimic" bash -c '! grep -q "class=\"missing\"" <<<"$1"' _ "$page"
check "sistemul chiar nu are programele" bash -c '! command -v ffmpeg minidlnad transmission-daemon'
check "formularul cere folderul și parola" grep -q 'name="folder"' <<<"$page"
ip=$(hostname -i 2>/dev/null || awk 'END{print $1}' /etc/hosts); ip=${ip%% *}
check "din rețea nu se intră fără cod" test "$(code "http://$ip:8790/")" = 401
secret=$(sed -n 's/.*codul: //p' $log)
check "din rețea se intră cu codul" test "$(code -u "x:$secret" "http://$ip:8790/")" = 200
check "alt site nu ajunge la pagină" test "$(code -H 'Host: rau.example' $ui/)" = 401
check "salvarea cere antetul propriu" test "$(code -d folder=/tmp/x -d password=12345678 $ui/api/setup)" = 403
check "folderul relativ e refuzat" test "$(code -H 'X-BoxTV: 1' -d folder=filme -d password=12345678 $ui/api/setup)" = 400

echo "== Folderul și parola"
check "se salvează" test "$(code -H 'X-BoxTV: 1' --data-urlencode 'folder=~/Filmele mele' --data-urlencode 'password=o parolă bună' $ui/api/setup)" = 200
check "acum cere parola și local" test "$(code $ui/)" = 401
check "codul nu mai merge" test "$(code -u "x:$secret" $ui/)" = 401
me=(-u 'ana:o parolă bună')
until_ok "pornește Transmission, apoi interfața" bash -c "curl -fsS -u 'ana:o parolă bună' $ui/ | grep -q 'href=\"/adauga\"'"
check "Pregătire rămâne disponibilă, cu tot gata" bash -c "curl -fsS -u 'ana:o parolă bună' $ui/pregatire | grep -q 'Totul e pregătit'"

echo "== Schimbarea parolei"
change() { code -u "ana:$1" -H 'X-BoxTV: 1' --data-urlencode "current=$2" --data-urlencode "password=$3" --data-urlencode "again=$3" $ui/api/profile/1/password; }
check "pagina are formularul" bash -c "curl -fsS -u 'ana:o parolă bună' $ui/setari/securitate/1 | grep -q 'name=\"again\"'"
check "parola actuală greșită e refuzată" test "$(change 'o parolă bună' gresita 'altă parolă')" = 403
check "parola se schimbă" test "$(change 'o parolă bună' 'o parolă bună' 'altă parolă')" = 200
check "cea veche nu mai merge" test "$(code "${me[@]}" $ui/)" = 401
check "se schimbă la loc" test "$(change 'altă parolă' 'altă parolă' 'o parolă bună')" = 200

check "parola nu e în settings.json" bash -c "! grep -q password /home/ana/.local/share/boxtv/settings.json"

echo "== Primul film"
f="/home/ana/Filmele mele"
as mkdir -p "$f/.descarcari"
as $app_dir/programe/ffmpeg -v error -f lavfi -i testsrc2=s=640x360:d=5 -f lavfi -i sine=d=5 -c:v libx264 -pix_fmt yuv420p -c:a ac3 "$f/.descarcari/Some.Movie.2020.mkv"
# Torrentul, scris direct: o singură piesă pentru fiecare 256 KiB.
piece=262144 movie=$f/.descarcari/Some.Movie.2020.mkv
size=$(stat -c %s "$movie") sums=$(split -b $piece --filter='sha1sum | cut -c1-40' "$movie" | tr -d '\n')
{ printf 'd4:infod6:lengthi%se4:name19:Some.Movie.2020.mkv12:piece lengthi%se6:pieces%s:' "$size" $piece $((${#sums} / 2))
  printf "$(sed 's/../\\x&/g' <<<"$sums")"; printf 'ee'; } >/tmp/film.torrent
check "torrentul e primit" test "$(code "${me[@]}" -H 'X-BoxTV: 1' -F lang=none -F file=@/tmp/film.torrent $ui/api/add)" = 200
out="$f/TV/Filme/Some Movie (2020)/Some Movie (2020).mp4"
until_ok "filmul ajunge în biblioteca TV" test -f "$out"
until_ok "originalul și torrentul dispar după ce filmul e văzut prin DLNA" test ! -e "$f/.descarcari/Some.Movie.2020.mkv"
check "copia rămâne" $app_dir/programe/ffprobe -v error "$out"
check "televizorul vede serverul BoxTV" bash -c "curl -fsS http://127.0.0.1:8792/rootDesc.xml | grep -q '<friendlyName>BoxTV'"

echo "== Repornire"
kill $(pgrep -x transmission-da | head -1)
until_ok "Transmission oprit e pornit la loc" bash -c "sleep 6; pgrep -x transmission-da && curl -s http://127.0.0.1:8791/transmission/rpc"
kill -TERM $(pgrep -x boxtv); wait $app || fail "oprirea curată"
check "nu rămân procese" bash -c "! pgrep -x transmission-da"
start
until_ok "după repornire filmul e în bibliotecă" bash -c "curl -fsS -u 'ana:o parolă bună' $ui/ | grep -q 'Some Movie'"
kill -KILL $(pgrep -x boxtv); sleep 3
check "nici după o oprire forțată" bash -c "! pgrep -x transmission-da"
echo "== Toate verificările au trecut"
