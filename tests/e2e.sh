#!/usr/bin/env bash
# Testul de acceptanță din docs.md, pe un Transmission izolat; serverul pentru televizor ascultă doar local.
# KEEP=1 lasă mediul pornit pentru inspecție (interfața: http://127.0.0.1:18790).
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build -q --release
bin=$PWD/target/release/boxtv root=$PWD/target/e2e
web='' worker='' player=''
cleanup() {
  [[ -n $web ]] && kill "$web" 2>/dev/null || true
  [[ -n $worker ]] && kill "$worker" 2>/dev/null || true
  [[ -n $player ]] && kill "$player" 2>/dev/null || true
  wait || true
  docker rm -f boxtv-e2e-transmission >/dev/null 2>&1 || true
}
cleanup; rm -rf "$root"
trap cleanup EXIT
media=$root/media; d=$media/downloads
mkdir -p "$d" "$media"/{TV,work,config} "$root"/{src/Show.S01.1080p,bin}

export BOXTV_MEDIA=$media BOXTV_DB=$root/state/boxtv.db BOXTV_LEGACY_UNITS='' BOXTV_LISTEN=127.0.0.1:18790 \
  BOXTV_RPC=http://127.0.0.1:19091/transmission/rpc BOXTV_DLNA_LISTEN=127.0.0.1:18200 BOXTV_IMDB=file://$root/imdb \
  BOXTV_PLAYERS=http://127.0.0.1:18300/desc.xml
ui=http://127.0.0.1:18790 tv=http://127.0.0.1:18200
say() { printf '\n== %s\n' "$*"; }
fail() { echo "EȘEC: $*"; tail -n 15 "$root"/*.log; sql "SELECT rel_path,state,note FROM media"; files | jq -c ".arguments.torrents[]|[.status,.fileStats]"; exit 1; }
until_ok() { local what=$1; shift; for _ in $(seq 120); do "$@" >/dev/null 2>&1 && { echo "ok: $what"; return; }; sleep .5; done; fail "$what"; }
check() { local what=$1; shift; "$@" >/dev/null || fail "$what"; echo "ok: $what"; }
sql() { sqlite3 -cmd '.timeout 5000' "$BOXTV_DB" "$1"; }
state() { [[ $(sql "SELECT state FROM media WHERE rel_path LIKE '%$1%'") == "$2" ]]; }
col() { sql "SELECT $2 FROM media WHERE rel_path LIKE '%$1%'"; }
mid() { sql "SELECT id FROM media WHERE rel_path LIKE '%$1%'"; }
api() { curl -sS -H 'X-BoxTV: 1' "$@"; }
session() { curl -m 3 -si "$BOXTV_RPC" | tr -d '\r' | awk 'tolower($1)=="x-transmission-session-id:"{print $2}'; }
rpc() { curl -m 10 -sS -H "X-Transmission-Session-Id: $(session)" "$BOXTV_RPC" -d "$1"; }
files() { rpc '{"method":"torrent-get","arguments":{"fields":["name","status","fileStats","files"]}}'; }
start_worker() { PATH=$root/bin:$PATH "$bin" worker >>"$root/worker.log" 2>&1 & worker=$!; }
stop_worker() { kill "$worker"; wait "$worker" || true; worker=''; }
dlna_titles() { curl -sS "$tv/ctl/ContentDir" -H 'Content-Type: text/xml' -H 'SOAPAction: "urn:schemas-upnp-org:service:ContentDirectory:1#Search"' \
  -d '<?xml version="1.0"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><u:Search xmlns:u="urn:schemas-upnp-org:service:ContentDirectory:1"><ContainerID>0</ContainerID><SearchCriteria>*</SearchCriteria><Filter>*</Filter><StartingIndex>0</StartingIndex><RequestedCount>0</RequestedCount><SortCriteria></SortCriteria></u:Search></s:Body></s:Envelope>' \
  | grep -o 'dc:title&gt;[^&]*' ; }

say "Pregătesc sursele"
# FFmpeg încetinit la cerere, ca să putem opri workerul în timpul unei conversii.
printf '#!/bin/sh\n[ -e "%s/slow" ] && exec /usr/bin/ffmpeg -readrate 1 "$@"\nexec /usr/bin/ffmpeg "$@"\n' "$root" >"$root/bin/ffmpeg"
chmod +x "$root/bin/ffmpeg"
printf '1\n00:00:01,000 --> 00:00:03,000\nHello\n\n2\n00:00:04,000 --> 00:00:05,000\nBye\n' >"$root/en.srt"
# Replici simultane, ca în unele subtitrări reale.
printf '1\n00:00:01,000 --> 00:00:03,000\nSalut\n\n2\n00:00:01,000 --> 00:00:03,000\nTot atunci\n\n3\n00:00:04,000 --> 00:00:05,000\nPa\n' >"$root/ro.srt"
s=$root/src/Show.S01.1080p
ffmpeg -v error -f lavfi -i testsrc2=s=1280x720:r=24:d=20 -f lavfi -i sine=d=20 -i "$root/en.srt" -i "$root/ro.srt" \
  -map 0 -map 1 -map 2 -map 3 -c:v libx265 -preset ultrafast -pix_fmt yuv420p10le \
  -x265-params log-level=error:hdr10=1:repeat-headers=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc \
  -c:a eac3 -ac 6 -c:s srt -metadata:s:a:0 language=eng -metadata:s:s:0 language=eng -metadata:s:s:1 language=rum \
  "$s/Show.S01E01.Pilot.1080p.mkv"
ffmpeg -v error -i "$s/Show.S01E01.Pilot.1080p.mkv" -map 0 -c copy -metadata comment=2 "$s/Show.S01E02.Second.1080p.mkv"
ffmpeg -v error -f lavfi -i testsrc2=s=320x180:d=4 -f lavfi -i sine=d=4 -c:v libvpx-vp9 -c:a libopus "$s/Show.S01E03.Bad.1080p.mkv"
ffmpeg -v error -f lavfi -i testsrc2=s=640x360:d=5 -f lavfi -i sine=d=5 -c:v libx264 -pix_fmt yuv420p -c:a aac -ac 2 \
  -metadata title="Alt titlu" "$root/src/Some.Movie.2020.1080p.mp4"

# Fișiere IMDb în miniatură.
mkdir "$root/imdb"
tsv() { { echo antet; printf '%b\n' "${@:2}"; } | gzip >"$root/imdb/title.$1.tsv.gz"; }
tsv basics 'tt1\ttvSeries\tShow\tShow\t0\t2020\t-\t-\t-' 'tt2\ttvSeries\tAlt Serial\tAlt Serial\t0\t2021\t-\t-\t-' 'tt3\tmovie\tSome Movie\tSome Movie\t0\t2020\t-\t-\t-'
tsv episode 'tt11\ttt1\t1\t1' 'tt21\ttt2\t1\t1'
tsv ratings 'tt1\t8.1\t100' 'tt11\t7.6\t50' 'tt2\t6.4\t100' 'tt21\t6.1\t50' 'tt3\t5.5\t9'

say "Pornesc serviciile izolate"
docker run -d --name boxtv-e2e-transmission --user "$(id -u):$(id -g)" --entrypoint transmission-daemon -v "$media/config:/config" -v "$d:/downloads" \
  -v "$root/src:/src:ro" -p 127.0.0.1:19091:9091 lscr.io/linuxserver/transmission:latest \
  -f -g /config -a '*' -T -w /downloads --no-incomplete-dir -O -Y >/dev/null
until_ok "Transmission pornit" eval '[[ -n $(session) ]]'
rpc '{"method":"session-set","arguments":{"rename-partial-files":true}}' >/dev/null
for x in Show.S01.1080p Some.Movie.2020.1080p.mp4; do
  docker exec boxtv-e2e-transmission transmission-create -o "/config/$x.torrent" "/src/$x" >/dev/null
done
"$bin" web >"$root/web.log" 2>&1 & web=$!
start_worker
until_ok "Interfața răspunde" curl -fsS "$ui/"

say "Adaug sezonul, cu doar primul episod complet"
mkdir "$d/Show.S01.1080p"
cp "$s/Show.S01E01.Pilot.1080p.mkv" "$d/Show.S01.1080p/"
# Bucata de la granița dintre episoade e comună, deci E02 trebuie să fie început.
head -c 1M "$s/Show.S01E02.Second.1080p.mkv" >"$d/Show.S01.1080p/Show.S01E02.Second.1080p.mkv.part"
reply=$(api -F original=keep -F lang=eng -F "file=@$media/config/Show.S01.1080p.torrent" "$ui/api/add"); echo "$reply"
hash=$(jq -r '.url | split("/")[2]' <<<"$reply")
check "duplicatul e recunoscut" jq -e .duplicate <<<"$(api -F lang=rum -F "file=@$media/config/Show.S01.1080p.torrent" "$ui/api/add")"
check "duplicatul nu schimbă limba" test "$(sql 'SELECT sub_lang FROM torrents')" = eng
rpc "{\"method\":\"torrent-verify\",\"arguments\":{\"ids\":[\"$hash\"]}}" >/dev/null
until_ok "E01 gata pe TV în timp ce E02 lipsește" state E01 ready
check "calea din meniul TV" test "$(sql "SELECT tv_path FROM media WHERE rel_path LIKE '%E01%'")" = "BoxTV → Seriale → Show → Sezonul 01 → Show S01E01 - Pilot · IMDb 7,6"
check "E02 nu e gata" state E02 new
check "E02 apare pe pagina serialului cât se descarcă" grep -q "Second" <<<"$(curl -fsS "$ui/serial/Show")"
until_ok "E02 are prioritate mare" jq -e '[.arguments.torrents[0].fileStats[].priority] | .[1]==1 and .[2]==0' <<<"$(files)"
out="$media/TV/Seriale/Show/Sezonul 01/E01 - Pilot.mp4"
info=$(ffprobe -v error -show_streams -of json "$out")
check "MP4: hvc1, AAC stereo, subtitrare engleză" jq -e '.streams | .[0].codec_tag_string=="hvc1" and .[0].color_transfer=="smpte2084" and .[1].codec_name=="aac" and .[1].channels==2 and ([.[2:][].tags.language]==["eng","rum"]) and .[2].disposition.default==1 and .[3].disposition.default==0' <<<"$info"
check "durata" test "$(col E01 duration)" = 20
check "lista subtitrărilor" test "$(col E01 "replace(subs, char(10), ',')")" = "eng|,rum|"
check "replicile simultane se păstrează" test "$(ffmpeg -v error -i "$out" -map 0:s:1 -f srt - | grep -cE "Salut|Tot atunci")" = 2
check "SRT lângă video" grep -q Hello "${out%.mp4}.srt"

say "Restul sezonului se termină, iar workerul e oprit în timpul conversiei"
touch "$root/slow"
rpc "{\"method\":\"torrent-stop\",\"arguments\":{\"ids\":[\"$hash\"]}}" >/dev/null
cp "$s"/Show.S01E0[23]* "$d/Show.S01.1080p/"; rm -f "$d"/Show.S01.1080p/*.part
rpc "{\"method\":\"torrent-verify\",\"arguments\":{\"ids\":[\"$hash\"]}}" >/dev/null
until_ok "verificare terminată" eval 'files | jq -e ".arguments.torrents[0] | [.files[]|.bytesCompleted==.length]|all"'
rpc "{\"method\":\"torrent-start\",\"arguments\":{\"ids\":[\"$hash\"]}}" >/dev/null
until_ok "E02 se pregătește" state E02 preparing
until_ok "progres raportat" eval '[[ $(col E02 "progress>0") == 1 ]]'
stop_worker
check "E02 revine în așteptare" state E02 waiting
check "fără resturi temporare" test -z "$(ls "$media/work" | grep boxtv-job || true)"
rm "$root/slow"
until_ok "sezonul e întreg în downloads" test -f "$d/Show.S01.1080p/Show.S01E02.Second.1080p.mkv"

say "Fără spațiu nu se procesează"
export BOXTV_MARGIN_GIB=1000000; start_worker
until_ok "E02 așteaptă spațiu" eval '[[ $(col E02 note) == Spațiu\ insuficient* ]]'
until_ok "imaginea apare înainte de conversie" curl -fsS "$ui/still/$hash/1"
stop_worker; unset BOXTV_MARGIN_GIB; start_worker
until_ok "E02 gata pe TV" state E02 ready
until_ok "E03 (VP9) cere atenție" state E03 attention
docker restart -t 2 boxtv-e2e-transmission >/dev/null; stop_worker; start_worker
until_ok "serverul pentru televizor a repornit" curl -fsS "$tv/rootDesc.xml"
until_ok "fiecare episod o singură dată" eval '[[ $(dlna_titles | grep -c "E01 - Pilot") == 1 && $(dlna_titles | grep -c "E02 - Second") == 1 ]]'

say "Șterg copia și o refac"
api -d '' "$ui/api/media/$(mid E01)/delete"; echo
check "copia a dispărut" test ! -e "$out"
check "originalul există" test -f "$d/Show.S01.1080p/Show.S01E01.Pilot.1080p.mkv"
check "fără seeding" jq -e '.arguments.torrents[0].status==0' <<<"$(files)"
stop_worker; start_worker; sleep 6
check "copia nu reapare singură" state E01 deleted
api --data-urlencode value=rum "$ui/api/torrent/$hash/lang" >/dev/null
api -d '' "$ui/api/media/$(mid E01)/redo"; echo
until_ok "copia refăcută, în română" eval 'state E01 ready && [[ $(col E01 sub_used) == rum ]]'

say "Corectez titlul"
api --data-urlencode "title=Alt Serial" "$ui/api/torrent/$hash/title"; echo
until_ok "episoadele mutate și în noul loc pe televizor" eval '[[ $(col E01 state,tv_path)$(col E02 state,tv_path) == ready*Alt\ Serial*ready*Alt\ Serial* ]]'
check "dosarul vechi a dispărut" test ! -e "$media/TV/Seriale/Show"

say "Film MP4 deja compatibil"
cp "$root/src/Some.Movie.2020.1080p.mp4" "$d/"
api -F original=keep -F lang=none -F "file=@$media/config/Some.Movie.2020.1080p.mp4.torrent" "$ui/api/add" >/dev/null
rpc "$(files | jq -c '{method:"torrent-verify"}')" >/dev/null
until_ok "filmul e gata pe TV" state Some.Movie ready
check "publicat prin legătură, fără copie" test "$d/Some.Movie.2020.1080p.mp4" -ef "$media/TV/Filme/Some Movie (2020)/Some Movie (2020).mp4"

say "Redare pe televizor și în browser"
# Un televizor fals; cu BOXTV_PLAYERS nu se caută în rețea, deci cele adevărate nu sunt atinse.
tests/tv.py 18300 Sufragerie & player=$!
until_ok "televizorul fals răspunde" curl -fsS http://127.0.0.1:18300/desc.xml
film=$(mid Some.Movie) e1=$(mid E01)
on_tv() { [[ $(api "$ui/api/players" | jq -r '.[0] | "\(.name) \(.online) \(.state) \(.title)"') == "Sufragerie $1" ]]; }
check "căutarea găsește televizorul" jq -e 'length==1 and .[0].online' <<<"$(api -d '' "$ui/api/players/search")"
api -d "media=$film" "$ui/api/players/fals-18300/play"; echo
until_ok "filmul merge pe televizor" on_tv "true play Some Movie (2020)"
check "televizorul a primit filmul, pe bucăți" jq -e '.[1].code==206 and .[1].bytes==65536 and .[1].type=="video/mp4"' <<<"$(curl -fsS http://127.0.0.1:18300/log)"
api -d '' "$ui/api/players/fals-18300/pause"; echo
until_ok "pauză" on_tv "true pause Some Movie (2020)"
api -d '' "$ui/api/players/fals-18300/play"; echo
until_ok "continuă" on_tv "true play Some Movie (2020)"
api -d '' "$ui/api/players/fals-18300/stop"; echo
until_ok "stop" on_tv "true  "
kill "$player"; wait "$player" || true; player=''
until_ok "televizorul stins rămâne în listă" on_tv "false  "
check "comanda către un televizor necunoscut e refuzată" test "$(curl -s -o /dev/null -w '%{http_code}' -H 'X-BoxTV: 1' -d '' "$ui/api/players/altul/stop")" -ge 400
check "pagina de redare, cu subtitrări" grep -q "<track" <<<"$(curl -fsS "$ui/reda/$e1")"
check "subtitrarea pentru browser" grep -q Hello <<<"$(curl -fsS "$ui/reda/$e1/subtitrare/0")$(curl -fsS "$ui/reda/$e1/subtitrare/1")"
check "browserul poate sări în film" test "$(curl -s -o /dev/null -w '%{http_code}%{size_download}' -H 'Range: bytes=1000-1999' "$ui/reda/$film/video")" = 2061000
check "film inexistent" test "$(curl -s -o /dev/null -w '%{http_code}' "$ui/reda/9999")" = 404

for p in / /adauga /setari /setari/televizoare /setari/televizoare/nou /setari/securitate "/torrent/$hash"; do check "pagina $p" curl -fsS "$ui$p"; done
check "torrentul descărcat nu mai apare pe Acasă" test "$(curl -fsS "$ui/" | grep -c "class=\"download\"")" = 0
check "meniul episodului trimite la torrent" grep -q "href=\"/torrent/$hash\"" <<<"$(curl -fsS "$ui/serial/Alt%20Serial")"
until_ok "imaginea episodului" curl -fsS "$ui/still/$hash/0"
check "pagina serialului" grep -q "Pilot" <<<"$(curl -fsS "$ui/serial/Alt%20Serial")"
check "Acasă trimite la serial" grep -q "href=\"/serial/Alt%20Serial\"" <<<"$(curl -fsS "$ui/")"
page() { curl -fsS "$ui$1" | grep "$2" >/dev/null; }
until_ok "nota IMDb a serialului, pe Acasă" page / "★</i>6,4"
check "nota filmului" page / "★</i>5,5"
check "nota episodului" page /serial/Alt%20Serial "★</i>6,1"
tsv ratings 'tt2\t6.9\t100' 'tt21\t7.2\t50' 'tt3\t5.5\t9'
api -d '' "$ui/api/media/$(mid E02)/rating"; echo
until_ok "nota actualizată din meniu" page /serial/Alt%20Serial "★</i>7,2"
until_ok "nota ajunge în titlul de pe televizor" eval 'dlna_titles | grep -q "Alt Serial S01E01 - Pilot · IMDb 7,2"'
until_ok "filmul are nota în titlu" eval 'dlna_titles | grep -q "Some Movie (2020) · IMDb 5,5"'
until_ok "calea afișată e cea de pe televizor" eval '[[ $(col E01 state,tv_path) == ready*IMDb\ 7,2 ]]'
check "serial inexistent → Acasă" test "$(curl -s -o /dev/null -w "%{http_code}" "$ui/serial/Nimic")" = 303
check "fără antet, cererea e respinsă" test "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$ui/api/media/1/delete")" = 403
say "Ștergerea originalelor"
check "originalele păstrate la cerere rămân" test -f "$d/Show.S01.1080p/Show.S01E01.Pilot.1080p.mkv"
check "filmul păstrat la cerere rămâne" test -f "$d/Some.Movie.2020.1080p.mp4"
movie=$(sql "SELECT hash FROM media WHERE kind='film'")
api -d value=delete "$ui/api/torrent/$movie/original" >/dev/null
until_ok "originalul filmului e șters automat" test ! -e "$d/Some.Movie.2020.1080p.mp4"
check "copia TV a filmului rămâne" ffprobe -v error "$media/TV/Filme/Some Movie (2020)/Some Movie (2020).mp4"
api -d value=delete "$ui/api/torrent/$hash/original" >/dev/null
until_ok "originalele E01 și E02 șterse automat" eval '[[ $(col E01 original_gone)$(col E02 original_gone) == 11 && $(ls "$d/Show.S01.1080p") == Show.S01E03.Bad.1080p.mkv ]]'
check "E03, neconvertit, își păstrează originalul" test "$(col E03 original_gone)" = 0
say "Alt televizor, cu conversia imaginii"
add_tv() { curl -s -o /dev/null -w '%{http_code}' -H 'X-BoxTV: 1' --data-urlencode "name=$1" --data-urlencode "video_command=$2" -d 'video.h264=1&height=1080&audio.ac3=1&channels=6' --data-urlencode "audio_command=$3" "$ui/api/tv/nou"; }
ac3='-c:a ac3 -b:a 640k'
check "comanda cu o cale e refuzată" test "$(add_tv Rau '-c:v libx264 /tmp/x.mp4' "$ac3")" = 400
check "comanda greșită e refuzată la salvare" test "$(add_tv Rau '-c:v libx264 -preset inexistent' "$ac3")" = 400
check "comanda care produce alt format e refuzată" test "$(add_tv Rau '-c:v libx265 -preset ultrafast' "$ac3")" = 400
check "televizorul se salvează" test "$(add_tv Proba '-c:v libx264 -preset veryfast -pix_fmt yuv420p' "$ac3")" = 200
check "nu rămân fișiere de probă" test ! -e "$media/work/boxtv-job-proba"
id=$(sql "SELECT id FROM tvs WHERE name='Proba'")
check "pagina televizorului" curl -fsS "$ui/setari/televizoare/$id"
api -d '' "$ui/api/tv/$id/use"; echo
check "cel ales nu poate fi șters" test "$(curl -s -o /dev/null -w '%{http_code}' -H 'X-BoxTV: 1' -d '' "$ui/api/tv/$id/delete")" = 404
api -d value=keep "$ui/api/torrent/$hash/original" >/dev/null
api -d '' "$ui/api/media/$(mid E03)/redo"; echo
until_ok "E03 (VP9) e convertit" state E03 ready
check "H.264 și AC-3" test "$(ffprobe -v error -show_entries stream=codec_name -of csv=p=0 "$media/TV/Seriale/Alt Serial/Sezonul 01/E03 - Bad.mp4" | tr '\n' ' ')" = "h264 ac3 "
api -d value=0 "$ui/api/settings/original" >/dev/null
check "opțiunea generală ajunge în formular" page /adauga 'value="keep" selected'

api -d '' "$ui/api/torrent/$hash/remove"; echo
until_ok "torrentul scos la cerere" test ! -e "$d/Show.S01.1080p"
check "copiile sezonului rămân" test "$(find "$media/TV/Seriale" -name '*.mp4' | wc -l)" = 3
sleep 5; check "filmul rămâne gata pe TV" state Some.Movie ready
api -d '' "$ui/api/media/$(mid Some.Movie)/delete"; echo
until_ok "titlul șters iese complet din evidență" eval '[[ -z $(mid Some.Movie) ]]'
check "fișierul și dosarul au dispărut" test ! -e "$media/TV/Filme"
say "Parole, în spatele unui proxy"
code() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
check "fără parolă, prin proxy nu se intră" test "$(code -H 'X-Forwarded-For: 192.168.1.9' "$ui/")" = 401
for u in ana ion; do sql "INSERT INTO users(name,password) VALUES('$u','$(openssl passwd -6 "parola $u")')"; done
check "cu parole, nici local nu se intră fără" test "$(code "$ui/")" = 401
check "parola adusă din nginx merge" test "$(code -u 'ana:parola ana' "$ui/")" = 200
check "parola altuia nu merge" test "$(code -u 'ana:parola ion' "$ui/")" = 401
check "pagina arată utilizatorul" grep -q 'aria-label="Profilul ana"' <<<"$(curl -fsS -u 'ana:parola ana' "$ui/setari/securitate")"
change() { code -u "ana:parola ana" -H 'X-BoxTV: 1' --data-urlencode "current=$1" -d 'password=alta parola&again=alta parola' "$ui/api/profile/1/password"; }
check "parola actuală greșită e refuzată" test "$(change gresita)" = 403
check "parola se schimbă" test "$(change 'parola ana')" = 200
check "merge doar cea nouă" test "$(code -u 'ana:parola ana' "$ui/")$(code -u 'ana:alta parola' "$ui/")" = 401200
check "profil nou, din pagină" test "$(code -u "ana:alta parola" -H "X-BoxTV: 1" -d "name=dan&avatar=robot&password=parola dan&again=parola dan" "$ui/api/profile/nou")$(code -u "dan:parola dan" "$ui/")" = 200200
check "celălalt utilizator nu e atins" test "$(code -u 'ion:parola ion' "$ui/")" = 200
login() { code -c "$root/$1" -H 'X-BoxTV: 1' --data-urlencode "username=$2" --data-urlencode "password=$3" "$ui/api/login"; }
check "pagina de intrare în locul ferestrei din browser" bash -c "curl -si '$ui/' | grep -q 'data-save=\"/api/login\"' && ! curl -si '$ui/' | grep -qi www-authenticate"
check "intrarea cu parolă greșită e refuzată" test "$(login telefon ana gresita)" = 403
check "intrarea cere antetul propriu" test "$(code -d 'username=ana&password=alta parola' "$ui/api/login")" = 403
check "intră o dată pe două dispozitive" test "$(login telefon ana 'alta parola')$(login laptop ana 'alta parola')" = 200200
web_pid=$web; kill "$web_pid"; wait "$web_pid" || true; "$bin" web >>"$root/web.log" 2>&1 & web=$!
until_ok "rămâne conectat și după repornirea BoxTV" curl -fsS -b "$root/telefon" "$ui/"
check "tokenul nu e în bază" test -z "$(sql "SELECT 1 FROM sessions WHERE token='$(awk '$6=="boxtv"{print $7}' "$root/telefon")'")"
check "schimb parola de pe telefon" test "$(code -b "$root/telefon" -c "$root/telefon" -H 'X-BoxTV: 1' -d 'current=alta parola&password=parola trei&again=parola trei' "$ui/api/profile/1/password")" = 200
check "telefonul rămâne, laptopul iese" test "$(code -b "$root/telefon" "$ui/")$(code -b "$root/laptop" "$ui/")" = 200401
check "ieșirea din cont" test "$(code -b "$root/telefon" -H 'X-BoxTV: 1' -d '' "$ui/api/settings/logout")$(code -b "$root/telefon" "$ui/")" = 200401
check "parola uitată se șterge din terminal" "$bin" parola
check "apoi se intră de pe acest calculator" test "$(code "$ui/")$(code -H 'Host: rau.example' "$ui/")" = 200401
say "Toate verificările au trecut"
if [[ ${KEEP:-} ]]; then echo "Mediul rămâne pornit; oprește cu Ctrl+C"; wait "$web"; fi
