# BoxTV

Adaugi un torrent din browser și te uiți la film pe televizor, prin DLNA.

BoxTV descarcă fișierele cu Transmission, le pregătește pentru TV cu tot cu subtitrări, le aranjează pe filme și seriale și afișează notele IMDb. Primul episod e gata de văzut înainte să se termine tot sezonul.

![Pagina unui serial în BoxTV](docs/boxtv.jpg)

## Instalare (Linux)

Merge pe PC (x86_64) și ARM pe 64 de biți, de exemplu Raspberry Pi:

```sh
curl -fL https://github.com/andreivinca/boxtv/releases/latest/download/boxtv-linux-$(uname -m).tar.gz | tar xz
./boxtv/boxtv
```

Nu trebuie instalat nimic altceva: FFmpeg și Transmission vin în arhivă, iar serverul DLNA face parte din BoxTV. Nu e nevoie de root. Deschide http://localhost:8790 și alege folderul și parola.

Nu apare pe televizor? Permite în firewall porturile TCP 8790 și 8792 și UDP 1900, din rețeaua locală. Ai uitat parola? Rulează `./boxtv/boxtv parola` și repornește BoxTV, apoi alege alta.

## Televizorul tău

Butonul de redare de pe fiecare film te întreabă pe ce televizor din rețea să pornească sau dacă îl vrei în browser, cu subtitrări. Cât se redă pe televizor, pui pauză sau oprești din panoul din dreapta jos.

Din rotița din dreapta sus alegi televizorul pentru care se pregătesc filmele. Ai trei profiluri de pornire (Philips 4K, singurul testat pe televizorul real, un 4K obișnuit și un Full HD) și poți adăuga altele: bifezi formatele redate, iar pentru rest scrii sau alegi comanda FFmpeg de conversie. Comenzile sunt încercate la salvare. Tot acolo adaugi profiluri cu avatar, schimbi parolele și alegi dacă originalele se șterg după conversie.

## VPN pentru torrente

În Setări → Securitate încarci fișierul WireGuard (`.conf`) de la furnizorul tău. BoxTV ține singur legătura, fără root și fără să schimbe rețeaua calculatorului: doar torrentele trec prin VPN. Dacă VPN-ul cade, descărcările așteaptă până revine.

Scris în Rust; din surse se instalează cu `cargo install --git https://github.com/andreivinca/boxtv`, iar atunci FFmpeg și Transmission trebuie să fie în sistem. Conversia pe placa video (NVIDIA, Intel, AMD) folosește tot FFmpeg-ul din sistem. Detalii în [docs.md](docs.md).

Information courtesy of IMDb (https://www.imdb.com). Used with permission.

## Licență

Codul e sub licența [MIT](LICENSE): îl poate folosi oricine. Fontul Onest are [licența lui](src/assets/onest-LICENSE.txt), iar cadrele din serialul Silo aparțin deținătorilor lor.

Arhiva include și programe separate, cu licențele lor în `licente/`: FFmpeg și Transmission, sub GPL. Sursele exacte sunt la fiecare versiune, în `boxtv-surse-programe.tar`.
