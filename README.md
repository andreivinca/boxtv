# BoxTV

Adaugi un torrent din browser și te uiți la film pe televizor, prin DLNA.

BoxTV descarcă fișierele cu Transmission, le pregătește pentru TV cu tot cu subtitrări, le aranjează pe filme și seriale și afișează notele IMDb. Primul episod e gata de văzut înainte să se termine tot sezonul.

![Pagina unui serial în BoxTV](docs/boxtv.jpg)

## Instalare (Linux)

Merge pe PC (x86_64) și ARM pe 64 de biți, de exemplu Raspberry Pi:

```sh
curl -fL https://github.com/andreivinca/boxtv/releases/latest/download/boxtv-linux-$(uname -m).tar.gz | tar xz boxtv
./boxtv
```

Deschide http://localhost:8790. Pagina „Pregătire” îți arată ce lipsește și comanda de instalare pentru sistemul tău, apoi alegi folderul și parola. BoxTV pornește singur Transmission și ReadyMedia, fără root.

| Sistem | Comanda |
| --- | --- |
| Ubuntu, Debian, Mint | `sudo apt update && sudo apt install ffmpeg transmission-daemon minidlna curl gzip` |
| Arch, Manjaro | `sudo pacman -Syu --needed ffmpeg transmission-cli minidlna curl gzip` |
| Alpine | `doas apk add ffmpeg transmission-daemon minidlna curl gzip` |
| Fedora, openSUSE Tumbleweed | au nevoie și de un depozit cu codecuri; comanda completă e în pagină |

Nu apare pe televizor? Permite în firewall porturile TCP 8790 și 8792 și UDP 1900, din rețeaua locală. Ai uitat parola? Rulează `boxtv parola` și repornește BoxTV, apoi alege alta.

## Televizorul tău

Din rotița din dreapta sus alegi televizorul pentru care se pregătesc filmele. Ai trei profiluri de pornire (Philips 4K, singurul testat pe televizorul real, un 4K obișnuit și un Full HD) și poți adăuga altele: bifezi formatele redate, iar pentru rest scrii sau alegi comanda FFmpeg de conversie. Comenzile sunt încercate la salvare. Tot acolo adaugi profiluri cu avatar, schimbi parolele și alegi dacă originalele se șterg după conversie.

Scris în Rust; din surse se instalează cu `cargo install --git https://github.com/andreivinca/boxtv`. Detalii în [docs.md](docs.md).

Information courtesy of IMDb (https://www.imdb.com). Used with permission.

## Licență

Codul e sub licența [MIT](LICENSE): îl poate folosi oricine. Fontul Onest are [licența lui](src/assets/onest-LICENSE.txt), iar cadrele din serialul Silo aparțin deținătorilor lor.
