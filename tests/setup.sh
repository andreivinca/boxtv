#!/usr/bin/env bash
# Instalarea de la zero, într-un container curat: pagina „Pregătire”, comanda afișată de ea, apoi primul torrent.
# tests/setup.sh debian | arch   (debian compilează în container, ca să verifice și sistemele mai vechi)
# BOXTV_BIN=cale folosește un executabil gata făcut.
set -euo pipefail
cd "$(dirname "$0")/.."
which=${1:-debian}
if [[ $which != --inside ]]; then
  case $which in
    debian) image=rust:1-trixie ;;
    arch) image=archlinux:latest; [[ ${BOXTV_BIN:-} ]] || cargo build -q --release ;;
    *) echo "Folosire: tests/setup.sh debian | arch"; exit 2 ;;
  esac
  mkdir -p target/setup; bin=()
  [[ ${BOXTV_BIN:-} ]] && bin=(-v "$(realpath "$BOXTV_BIN"):/boxtv:ro")
  exec docker run --rm --init --name "boxtv-setup-$which" -v "$PWD:/src:ro" -v "$PWD/target/setup:/build" "${bin[@]}" \
    -e OWNER="$(id -u):$(id -g)" "$image" bash /src/tests/setup.sh --inside "$which"
fi

which=$2 ui=http://localhost:8790 log=/tmp/boxtv.log app=''
trap 'chown -R "$OWNER" /build' EXIT
fail() { echo "EȘEC: $*"; tail -n 20 $log /home/ana/.local/share/boxtv/*.log 2>/dev/null; exit 1; }
check() { local what=$1; shift; "$@" >/dev/null 2>&1 || fail "$what"; echo "ok: $what"; }
until_ok() { local what=$1; shift; for _ in $(seq 180); do "$@" >/dev/null 2>&1 && { echo "ok: $what"; return; }; sleep .5; done; fail "$what"; }
bin=/src/target/release/boxtv
if [[ -e /boxtv ]]; then
  bin=/boxtv
elif [[ $which == debian ]]; then
  cargo build -q --release --manifest-path /src/Cargo.toml --target-dir /build/debian
  bin=/build/debian/release/boxtv
fi
install -m755 "$bin" /usr/local/bin/boxtv
useradd -m ana
as() { runuser -u ana -- "$@"; }
start() { as env HOME=/home/ana PATH=/usr/local/bin:/usr/bin:/bin BOXTV_IMDB= BOXTV_MARGIN_GIB=0 boxtv >>$log 2>&1 & app=$!; until_ok "BoxTV răspunde" curl -s "$ui/static/icon.svg"; }
code() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
html() { curl -fsS "$@" | sed 's/&amp;/\&/g; s/&#x2f;/\//g; s/&#x27;/'"'"'/g; s/&lt;/</g; s/&gt;/>/g'; }
start

echo "== Fără nimic instalat"
page=$(html $ui/)
check "pagina arată ce lipsește" grep -q 'class="missing"' <<<"$page"
check "formularul cere folderul și parola" grep -q 'name="folder"' <<<"$page"
ip=$(hostname -i 2>/dev/null || awk 'END{print $1}' /etc/hosts); ip=${ip%% *}
check "din rețea nu se intră fără cod" test "$(code "http://$ip:8790/")" = 401
secret=$(sed -n 's/.*codul: //p' $log)
check "din rețea se intră cu codul" test "$(code -u "x:$secret" "http://$ip:8790/")" = 200
check "alt site nu ajunge la pagină" test "$(code -H 'Host: rau.example' $ui/)" = 401
check "salvarea cere antetul propriu" test "$(code -d folder=/tmp/x -d password=12345678 $ui/api/setup)" = 403
check "folderul relativ e refuzat" test "$(code -H 'X-BoxTV: 1' -d folder=filme -d password=12345678 $ui/api/setup)" = 400
command=$(sed -n 's/.*<div class="command"><code>\(.*\)<\/code>.*/\1/p' <<<"$page" | head -1)
echo "Comanda afișată: $command"

echo "== Rulez comanda afișată"
yes='DEBIAN_FRONTEND=noninteractive '
command=${command//sudo /}; command=${command//apt install/apt-get install -y}; command=${command//apt update/apt-get update}
command=${command//pacman -Syu/pacman -Syu --noconfirm}
env $yes bash -c "$command" >/tmp/install.log 2>&1 || { tail /tmp/install.log; fail "instalarea"; }
until_ok "pagina vede instalarea, fără repornire" bash -c "! curl -fsS $ui/ | grep -q 'class=\"missing\"'"

echo "== Folderul și parola"
check "se salvează" test "$(code -H 'X-BoxTV: 1' --data-urlencode 'folder=~/Filmele mele' --data-urlencode 'password=o parolă bună' $ui/api/setup)" = 200
check "acum cere parola și local" test "$(code $ui/)" = 401
check "codul nu mai merge" test "$(code -u "x:$secret" $ui/)" = 401
me=(-u 'ana:o parolă bună')
until_ok "pornesc Transmission și ReadyMedia, apoi interfața" bash -c "curl -fsS -u 'ana:o parolă bună' $ui/ | grep -q 'href=\"/adauga\"'"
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
as mkdir -p "$f/.descarcari/complete"
as ffmpeg -v error -f lavfi -i testsrc2=s=640x360:d=5 -f lavfi -i sine=d=5 -c:v libx264 -pix_fmt yuv420p -c:a ac3 "$f/.descarcari/complete/Some.Movie.2020.mkv"
as transmission-create -o /tmp/film.torrent "$f/.descarcari/complete/Some.Movie.2020.mkv" >/dev/null
check "torrentul e primit" test "$(code "${me[@]}" -H 'X-BoxTV: 1' -F lang=none -F file=@/tmp/film.torrent $ui/api/add)" = 200
out="$f/TV/Filme/Some Movie (2020)/Some Movie (2020).mp4"
until_ok "filmul ajunge în biblioteca TV" test -f "$out"
until_ok "originalul și torrentul dispar după ce filmul e văzut prin DLNA" test ! -e "$f/.descarcari/complete/Some.Movie.2020.mkv"
check "copia rămâne" ffprobe -v error "$out"
check "ReadyMedia se numește BoxTV" bash -c "curl -fsS http://127.0.0.1:8792/rootDesc.xml | grep -q '<friendlyName>BoxTV'"

echo "== Repornire"
kill $(pgrep -x minidlnad | head -1)
until_ok "ReadyMedia oprit e pornit la loc" bash -c "sleep 6; curl -fsS http://127.0.0.1:8792/rootDesc.xml"
kill -TERM $(pgrep -x boxtv); wait $app || fail "oprirea curată"
check "nu rămân procese" bash -c "! pgrep -x 'transmission-da|minidlnad'"
start
until_ok "după repornire filmul e în bibliotecă" bash -c "curl -fsS -u 'ana:o parolă bună' $ui/ | grep -q 'Some Movie'"
kill -KILL $(pgrep -x boxtv); sleep 3
check "nici după o oprire forțată" bash -c "! pgrep -x 'transmission-da|minidlnad'"
echo "== Toate verificările au trecut"
