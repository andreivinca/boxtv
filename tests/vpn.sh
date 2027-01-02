#!/usr/bin/env bash
# VPN-ul pentru torrente, cap la cap: un server WireGuard adevărat, BoxTV din arhivă și tcpdump care numără ce iese pe lângă VPN.
# KEEP=1 lasă containerele pornite (interfața: http://172.30.98.3:8790, ana / o parolă bună).
# Totul e în containere, pe o rețea fără internet. Folosește arhiva făcută de deploy/package.sh.
set -euo pipefail
cd "$(dirname "$0")/.."
ui=http://localhost:8790

if [[ ${1:-} == --server ]]; then
  # Serverul VPN, trackerele și singurul calculator care are filmul.
  cd /keys; umask 077
  for k in server client; do wg genkey >$k; wg pubkey <$k >$k.pub; done; wg genpsk >shared; umask 022
  ip addr add 10.88.0.1/32 dev lo; ip route add default dev lo src 10.88.0.1
  WG_PROCESS_FOREGROUND=1 wireguard-go -f wg0 >/tmp/wg.log 2>&1 & sleep 1
  wg set wg0 listen-port 51820 private-key server peer "$(<client.pub)" preshared-key shared allowed-ips 10.77.0.2/32
  ip addr add 10.77.0.1/24 dev wg0; ip link set wg0 mtu 1420 up
  printf '[Interface]\nPrivateKey = %s\nAddress = 10.77.0.2/32\nDNS = 10.88.0.1\n\n[Peer]\nPublicKey = %s\nPresharedKey = %s\nEndpoint = 172.30.98.2:51820\nAllowedIPs = 0.0.0.0/0, ::/0\n' \
    "$(<client)" "$(<server.pub)" "$(<shared)" >provider.conf
  mkdir -p /seed /s/torrents; cd /seed
  $APP/programe/ffmpeg -v error -f lavfi -i testsrc2=s=1280x720:d=40 -f lavfi -i sine=d=40 -c:v libx264 -preset ultrafast -b:v 24M -minrate 24M -bufsize 24M -x264-params nal-hrd=cbr -c:a aac -ac 2 Some.Movie.2020.mp4
  piece=262144 f=Some.Movie.2020.mp4 size=$(stat -c %s Some.Movie.2020.mp4)
  sums=$(split -b $piece --filter='sha1sum | cut -c1-40' $f | tr -d '\n')
  { printf 'd8:announce28:http://tracker.test/announce13:announce-listll28:http://tracker.test/announceel23:udp://tracker.test:6969ee4:infod6:lengthi%se4:name%s:%s12:piece lengthi%se6:pieces%s:' "$size" ${#f} $f $piece $((${#sums} / 2))
    printf '%s' "$sums" | xxd -r -p; printf 'ee'; } >/keys/film.torrent
  cp /keys/film.torrent /s/torrents/
  echo '{"download-dir":"/seed","incomplete-dir-enabled":false,"bind-address-ipv4":"10.88.0.1","dht-enabled":false,"lpd-enabled":false,"port-forwarding-enabled":false,"ratio-limit-enabled":false,"peer-port":51413,"speed-limit-up-enabled":true,"speed-limit-up":4000}' >/s/settings.json
  $APP/programe/transmission-daemon -f -g /s >/tmp/seed.log 2>&1 &
  python3 /src/tests/vpn/internet.py & touch /keys/ready
  wait
fi

if [[ ${1:-} == --client ]]; then
  fail() { echo "EȘEC: $*"; state; tail -n 20 /tmp/boxtv.log /root/.local/share/boxtv/*.log; exit 1; }
  check() { local what=$1; shift; "$@" >/dev/null 2>&1 || fail "$what"; echo "ok: $what"; }
  within() { local n=$1 what=$2; shift 2; for _ in $(seq $((n * 4))); do "$@" >/dev/null 2>&1 && { echo "ok: $what"; return; }; sleep .25; done; fail "$what"; }
  me=(-u 'ana:o parolă bună' -H 'X-BoxTV: 1')
  api() { curl -sS "${me[@]}" "$@"; }
  state() { api $ui/setari/securitate | sed -n 's/.*class="signal \([a-z]*\)".*<span>\([^<]*\).*/\1: \2/p'; }
  is() { [[ $(state) == *"$1"* ]]; }
  have() { find "/root/filme/.descarcari" -name 'Some.Movie*' -printf '%b\n' 2>/dev/null | head -1; }
  grows() { local a; a=$(have); sleep 2; [[ $(have) -gt ${a:-0} ]]; }
  outside() { tcpdump -n -r /tmp/out.pcap 2>/dev/null | wc -l; }
  only_vpn() { sleep 1; [[ $(outside) == 0 ]] || { tcpdump -n -r /tmp/out.pcap 2>/dev/null | head; return 1; }; }
  sockets() { ls -l /proc/"$(pgrep -x transmission-da)"/fd | sed -n 's/.*socket:\[\([0-9]*\)\].*/\1/p' | awk 'NR==FNR{net[$10];next} $1 in net' <(cat /proc/net/{tcp,udp,tcp6,udp6}) - | wc -l; }
  # Ca acasă, cu drum spre internet: altfel nimic nu ar avea pe unde scăpa.
  ip route add default via 172.30.98.2
  # Tot ce iese, în afară de pachetele către serverul VPN. Interfața BoxTV e pe lo.
  watch_exit() { pkill tcpdump || true; rm -f /tmp/out.pcap; tcpdump -i eth0 -n -U -Q out -w /tmp/out.pcap '(ip or ip6) and not icmp6 and not (host 172.30.98.2 and (icmp or udp port 51820))' 2>/dev/null & sleep 1; }
  env BOXTV_IMDB= BOXTV_MARGIN_GIB=0 BOXTV_DLNA_LISTEN=127.0.0.1:8792 BOXTV_ADDRESS_URL=http://tracker.test/trace $APP/boxtv >/tmp/boxtv.log 2>&1 & app=$!
  within 20 "BoxTV răspunde" curl -s $ui/static/icon.svg
  api --data-urlencode folder=/root/filme --data-urlencode 'password=o parolă bună' $ui/api/setup >/dev/null
  within 30 "interfața e gata" bash -c "curl -fsS -u 'ana:o parolă bună' $ui/setari/securitate | grep -q 'Adaugă VPN-ul tău'"

  echo "== Fișierul de la furnizor"
  put() { api --data-urlencode "file=$1" --data-urlencode "name=nl-1.conf" $ui/api/vpn/file; }
  check "alt fișier e refuzat" grep -q OpenVPN <<<"$(put 'remote x 1194')"
  check "VPN-ul nu poate porni fără fișier" grep -q error <<<"$(api -d value=1 $ui/api/vpn/on)"
  old=$(pgrep -x transmission-da)
  put "$(</keys/provider.conf)" >/dev/null
  within 30 "se conectează" is "ok: Conectat"
  within 20 "Transmission a fost repornit" bash -c "p=\$(pgrep -x transmission-da) && [[ \$p != $old ]] && curl -s http://127.0.0.1:8791/transmission/rpc"
  # De aici încolo nu mai are voie să iasă nimic; kernelul își ia rămas-bun de la grupurile multicast încă o secundă.
  sleep 2; watch_exit
  check "fișierul poate fi citit doar de utilizator" test "$(stat -c %a /root/.local/share/boxtv/vpn.conf)" = 600
  check "cheia privată nu ajunge în pagină sau în jurnale" bash -c "! grep -rqF '$(</keys/client)' /tmp/boxtv.log /root/.local/share/boxtv/*.log <(curl -fsS -u 'ana:o parolă bună' $ui/setari/securitate)"
  api -d x= $ui/api/vpn/check >/dev/null
  check "pagina arată adresa din VPN" grep -q '10.77.0.2 (NL)' <<<"$(api $ui/setari/securitate)"

  echo "== Descărcarea"
  check "până aici nimic pe lângă VPN" only_vpn
  api -F lang=none -F original=keep -F file=@/keys/film.torrent $ui/api/add >/dev/null
  within 40 "filmul se descarcă" grows
  check "Transmission nu are niciun socket de internet" test "$(sockets)" = 0
  touch /keys/stop; sleep 3; a=$(have)
  within 30 "pagina spune că VPN-ul a căzut" is "bad: Serverul VPN nu răspunde"
  check "cât e căzut nu se descarcă nimic" test "$(have)" = "$a"
  rm /keys/stop
  within 30 "VPN-ul revine singur" is "ok: Conectat"
  within 60 "descărcarea continuă" grows
  within 90 "filmul ajunge pe televizor" test -f "/root/filme/TV/Filme/Some Movie (2020)/Some Movie (2020).mp4"
  check "fișierul e identic" cmp /root/filme/.descarcari/Some.Movie.2020.mp4 /seed/Some.Movie.2020.mp4

  echo "== Repornire și oprire"
  check "VPN-ul pornit nu poate fi șters" grep -q error <<<"$(api -d x= $ui/api/vpn/delete)"
  kill -TERM $app; wait $app || fail "oprirea curată"
  sed -i 's/^PrivateKey.*/PrivateKey = stricat/' /root/.local/share/boxtv/vpn.conf
  start() { env BOXTV_IMDB= BOXTV_ADDRESS_URL=http://tracker.test/trace BOXTV_MARGIN_GIB=0 BOXTV_DLNA_LISTEN=127.0.0.1:8792 $APP/boxtv >>/tmp/boxtv.log 2>&1 & app=$!; }
  start; within 20 "cu fișierul stricat, interfața merge și spune de ce" is "bad: PrivateKey"
  sleep 3; check "dar Transmission nu pornește" bash -c "! pgrep -x transmission-da"
  put "$(</keys/provider.conf)" >/dev/null; within 30 "alt fișier repară" is "ok: Conectat"
  check "nimic nu a ieșit pe lângă VPN" only_vpn
  api -d value=0 $ui/api/vpn/on >/dev/null
  within 20 "oprit" is "off: Oprit"
  within 20 "Transmission revine pe conexiunea obișnuită" bash -c '[[ -n $(pgrep -x transmission-da) ]] && ! tr "\0" "\n" </proc/$(pgrep -x transmission-da)/environ | grep -q TR_TUNNEL'
  within 60 "iar tcpdump chiar vede ce iese fără VPN" bash -c '[[ $(tcpdump -n -r /tmp/out.pcap 2>/dev/null | wc -l) -gt 0 ]]'
  api -d x= $ui/api/vpn/delete >/dev/null
  check "fișierul se șterge" test ! -e /root/.local/share/boxtv/vpn.conf
  echo "== Toate verificările au trecut"; exit 0
fi

archive=$(realpath "target/pachet/boxtv-linux-$(uname -m).tar.gz") work=$PWD/target/vpn-test
cleanup() { docker rm -f boxtv-vpn-server boxtv-vpn-client >/dev/null 2>&1 || true; docker network rm boxtv-vpn >/dev/null 2>&1 || true; }
cleanup; trap cleanup EXIT
mkdir -p "$work"; tar xzf "$archive" -C "$work"
docker build -q -t boxtv-vpn-test - >/dev/null <<'X'
FROM alpine:3.25
RUN apk add -q bash coreutils curl findutils iproute2 procps python3 tcpdump util-linux wireguard-go wireguard-tools-wg xxd
X
docker network create --internal --subnet 172.30.98.0/24 boxtv-vpn >/dev/null
volume=$(docker volume create) film=$(docker volume create)
breaker=
trap '[[ -z $breaker ]] || kill $breaker; if [[ -z ${KEEP:-} ]]; then cleanup; docker volume rm "$volume" "$film" >/dev/null 2>&1 || true; fi' EXIT
run() { docker run -d --init --network boxtv-vpn --cpus 3 --cap-add NET_ADMIN --cap-add NET_RAW --cap-add SYS_PTRACE --device /dev/net/tun -e APP=/app/boxtv -v "$PWD:/src:ro" -v "$work:/app:ro" -v "$volume:/keys" -v "$film:/seed" "$@" >/dev/null; }
run --name boxtv-vpn-server --ip 172.30.98.2 boxtv-vpn-test bash /src/tests/vpn.sh --server
for _ in $(seq 120); do docker exec boxtv-vpn-server test -e /keys/ready && break; sleep .5; done
run --name boxtv-vpn-client --ip 172.30.98.3 boxtv-vpn-test sleep infinity
# Căderea VPN-ului, cerută de client: serverul se mută pe un port unde nu îl caută nimeni.
(while sleep .3; do docker exec boxtv-vpn-server bash -c 'port=51820; [[ ! -e /keys/stop ]] || port=51999; [[ $(wg show wg0 listen-port) == $port ]] || wg set wg0 listen-port $port' || exit 0; done) >/dev/null 2>&1 & breaker=$!
docker exec boxtv-vpn-client bash /src/tests/vpn.sh --client || { docker exec boxtv-vpn-server tail -n 5 /tmp/wg.log /tmp/seed.log /tmp/seen.log; exit 1; }
# Serverul trebuie să fi văzut numai adresa din VPN.
seen=$(docker exec boxtv-vpn-server sh -c "grep -v ' 10.77.0.2' /tmp/seen.log || true")
[[ -z $seen ]] || { echo "EȘEC: cereri din afara VPN-ului: $seen"; exit 1; }
for kind in dns udp http; do docker exec boxtv-vpn-server grep -q "^$kind 10.77.0.2" /tmp/seen.log || { echo "EȘEC: nicio cerere $kind prin VPN"; exit 1; }; done
echo "ok: DNS și trackerele văd doar adresa din VPN"
