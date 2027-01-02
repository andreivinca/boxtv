# BoxTV — plan de dezvoltare

BoxTV va fi interfața web prin care adăugăm un film sau un sezon de pe laptop ori telefon și vedem când îl putem porni pe Philips. Serverul rulează pe `boxdev`. Televizorul folosește playerul DLNA existent, iar laptopul poate rămâne închis.

## Cum va funcționa

1. Deschid BoxTV și lipesc un magnet sau aleg un fișier `.torrent`. Pe laptop pot folosi și drag & drop.
2. Pentru un sezon, aleg episodul de la care vreau să încep și limba preferată pentru subtitrări. Implicit alegem primul episod și engleza.
3. Văd progresul pentru fiecare episod. Dacă episodul 1 e complet, îl pregătim imediat, chiar dacă restul sezonului încă se descarcă.
4. Când apare „Gata pe TV”, văd calea exactă din meniul televizorului, de exemplu `BoxTV → Seriale → Silo → Sezonul 03 → E01`.
5. După vizionare apăs „Șterge”: dispar fișierul și titlul. Dacă am ales să păstrez originalul, îl pot pregăti din nou.

## Ce funcționează deja pe boxdev

| Componentă | Rol actual |
| --- | --- |
| `boxtv.service` | Un singur serviciu de utilizator: interfața, procesarea, serverul DLNA și Transmission. Programul stă în `~/.local/lib/boxtv`, datele în `~/.local/state/boxtv`. |
| Transmission | API local la `http://127.0.0.1:8791/transmission/rpc`, pornit de BoxTV. Accesibil doar de pe `boxdev`; interfața web din rețea a fost scoasă, iar BoxTV o înlocuiește. |
| `~/boxtv/.descarcari` | Descărcările. Fișierele neterminate au extensia `.part`; un episod terminat se pregătește fără să aștepte restul sezonului, iar copia gata ajunge în `~/boxtv/TV`. |
| `~/boxtv/.lucru` | Conversiile în lucru. |
| Serverul DLNA din BoxTV (`src/dlna.rs`, `src/ssdp.rs`) | Publică fișierele în rețeaua locală sub numele `BoxTV`, pe portul TCP 8792 (`BOXTV_DLNA_LISTEN`; numele se schimbă cu `BOXTV_NAME`) și UDP 1900. Răspunsurile le urmează pe cele ale ReadyMedia, pe care l-a înlocuit. Confirmat pe Philips la 1 ianuarie 2027. Pe televizor apare doar biblioteca pregătită, `~/boxtv/TV`, direct cu Filme și Seriale. |
| Comenzile pentru televizoare (`src/players.rs`) | Interfața caută televizoarele din rețea (DLNA MediaRenderer) și le trimite redare, pauză și stop prin AVTransport. Cele găsite rămân în listă și când sunt stinse. `BOXTV_PLAYERS` (adrese de descriere, separate prin spațiu) înlocuiește căutarea; testele îl folosesc cu televizorul fals `tests/tv.py`. |

Pe Philips am confirmat redarea unui fragment MP4 4K HDR cu subtitrare engleză. Primul episod complet a fost publicat și verificat prin DLNA. Compatibilitatea altor formate trebuie testată separat.

## Prima versiune utilizabilă

- **Acasă** afișează câte un card pe film sau serial, gata sau în lucru, iar deasupra, doar când există, descărcările active. Titlurile în lucru stau lângă cele gata, cu imaginea alb-negru, starea și procentul; imaginea se colorează când titlul e gata pe TV. Spațiul liber e mereu în antet. Pe telefon, acțiunile principale trebuie să fie accesibile fără derulare orizontală.
- **Redarea**: butonul de pe fiecare film sau episod gata întreabă pe ce televizor sau „În browser”. Panoul din dreapta jos arată televizoarele pornite, ce redau și comenzile. Filmele pornite cu telecomanda apar ca „Pornit din meniul televizorului”, fără comenzi, dacă televizorul nu le raportează. În browser filmul merge neconvertit: dacă browserul nu știe formatul (de exemplu Dolby Vision profil 5), pagina o spune și oferă televizorul sau VLC.
- **Notele IMDb** (film, serial, episod) se încarcă o dată, când apare titlul, și se actualizează doar din „⋯”. Vin din fișierele publice IMDb (`BOXTV_IMDB`; gol = fără note), iar căutarea se face local, deci titlurile nu sunt trimise nicăieri. Nota apare și în titlul de pe televizor („Silo S01E02 - Holstons Pick · IMDb 8,1”), printr-un fișier `.nfo` de lângă film; cât televizorul redă ceva, schimbarea titlurilor așteaptă, ca să nu întrerupă redarea.
- Cardurile gata arată durata și o iconiță cu lista subtitrărilor din fișier.
- **Adaugă** acceptă magnet și fișier local. Afișează confirmarea de la Transmission, duplicatele sau eroarea concretă. Formularul păstrează datele dacă trimiterea eșuează.
- **Detalii sezon** afișează episoadele în ordine, progresul individual, prioritatea, limba subtitrării și calea de pe TV. Oferă pauză, reluare și alegerea episodului următor.
- **Pagina serialului** grupează episoadele pe sezoane. Permite corectarea titlului, reîncercarea unei procesări eșuate și ștergerea, cu dimensiunea afișată înainte de confirmare.

### Când este gata un episod

| Stare | Condiție |
| --- | --- |
| Se descarcă | Transmission încă primește date pentru fișier sau verifică integritatea. |
| În așteptare | Fișierul e complet și disponibil local. Așteaptă procesarea sau eliberarea spațiului. |
| Se pregătește | FFmpeg rulează. Progresul se calculează din timpul procesat și durata sursei. |
| Se publică | Copia a trecut verificarea cu FFprobe și e în bibliotecă. Verificăm că poate fi trimisă pe bucăți. |
| Gata pe TV | Titlul apare în catalogul DLNA și serverul răspunde la o cerere parțială pentru fișier. |
| Necesită atenție | Afișăm cauza și acțiunea disponibilă. Lipsa subtitrării preferate este un avertisment separat. |

„Gata pe TV” confirmă disponibilitatea în rețea. Doar redarea pe televizor confirmă compatibilitatea cu playerul Philips.

## Reguli de automatizare

1. Identificăm fiecare fișier prin hash-ul torrentului și indexul din Transmission.
2. Pentru seriale, ordonăm numeric după sezon și episod. Dăm prioritate mare următorului episod selectat. Când se termină, promovăm următorul. Respectăm fișierele deselectate și prioritățile manuale. Ordinea efectivă depinde și de disponibilitatea datelor la ceilalți participanți.
3. Procesăm doar fișiere complete, cu dimensiunea verificată. Ignorăm `.part`, mostrele și propriile rezultate. Evităm două conversii simultane pe server.
4. Inspectăm sursa cu FFprobe și o comparăm cu profilul televizorului ales în Setări: ce e acceptat se copiază, restul trece prin comanda de conversie a profilului. Comanda rulează fără shell, în dosarul temporar al lucrării, și nu poate conține căi; la salvare o încercăm pe o secundă de imagine generată. Dacă profilul nu are comandă pentru imagine, titlul cere atenție. Pentru profilul 4K testat copiem fluxul HEVC compatibil HDR10 în MP4 cu eticheta `hvc1`, eliminăm metadatele Dolby Vision și convertim sunetul în AAC stereo. Excepție: Dolby Vision profil 5 nu are strat HDR10, așa că îl păstrăm în MP4 cu eticheta `dvh1`, variantă care pornește pe Philips (ca MKV nu pornește). Dolby Vision fără strat compatibil nu se convertește, pentru că ar ieși cu culori greșite.
5. Preferăm subtitrarea engleză standard, apoi varianta SDH. Toate pistele text intră în MP4, ca să poată fi alese din televizor. Limba preferată este prima pistă și devine și fișierul `.srt` cu același nume. Semnalăm când nu există subtitrarea cerută.
6. Scriem temporar în afara bibliotecii. Verificăm durata și pistele, apoi publicăm subtitrarea și fișierul video. Pentru surse deja compatibile, evaluăm publicarea directă fără o copie suplimentară.
7. Afișăm avertizare sub 30 GiB liberi. Înainte de procesare rezervăm spațiu pentru descărcările rămase, rezultatul estimat și o marjă de 20 GiB. La spațiu insuficient, amânăm procesarea. Nu ștergem automat copii. După ce torrentul s-a descărcat complet, îl oprim și ștergem automat fiecare original a cărui copie este verificată și văzută în catalogul DLNA, apoi scoatem torrentul; opțiunea se poate dezactiva per torrent, iar valoarea pentru torrentele noi e în Setări → General.
8. „Șterge” elimină titlul și originalul lui, iar evidența dispare odată cu torrentul. Acțiunile asupra originalelor rămân separate. Nu facem seeding: torrentul se oprește imediat ce s-a descărcat.

## Arhitectură propusă

- **Aplicație web** în Rust cu Axum, pagini HTML randate pe server, CSS adaptiv și JavaScript simplu. Actualizăm progresul la câteva secunde cât pagina este deschisă.
- **Integrare Transmission** prin RPC local. Transmission rămâne sursa pentru progres, selecție și priorități. Browserul comunică doar cu BoxTV.
- **Procesare** prin `boxtv worker`, același binar Rust, care raportează progresul și reia lucrările după restart. Înlocuiește `prepare.py`. Un singur serviciu preia lucrări din coadă.
- **SQLite** pentru preferințe, asocierea sursă–copie, istoric, erori și starea procesării. Importăm istoricul existent înainte de schimbarea automatizării.
- **Publicare DLNA** prin serverul propriu. După validarea noii structuri, expunem pe TV doar biblioteca organizată pentru a evita duplicatele și originalele incompatibile.
- **Instalare** prin systemd pe `boxdev`, cu aplicația ascultând local în spatele unui proxy, și cu parolă proprie. Acces inițial din LAN. Păstrăm parolele în afara proiectului, validăm căile și nu înregistrăm în jurnale linkuri magnet complete sau chei private de tracker.

## Ordinea implementării

### Etapa 1 — Panou de control

- [x] Citim starea reală din Transmission, istoricul existent, catalogul DLNA și spațiul liber.
- [x] Construim lista de descărcări și pagina unui sezon pentru desktop și mobil.
- [x] Adăugăm importul de magnet și `.torrent`, cu mesaje explicite pentru erori și duplicate.

### Etapa 2 — Pregătire automată

- [x] Introducem prioritățile pe episoade, coada persistentă și progresul FFmpeg.
- [x] Importăm istoricul și verificăm că episodul deja publicat nu este refăcut.
- [x] Testăm mutarea unui sezon între foldere, restartul în timpul procesării și lipsa de spațiu.

### Etapa 3 — Bibliotecă pe televizor

- [x] Organizăm `Filme/Titlu (An)` și `Seriale/Titlu/Sezonul 03/E01 - Titlu`, cu opțiune de corectare manuală.
- [ ] Verificăm pe Philips imaginea, sunetul, subtitrarea și navigarea înainte de schimbarea folderelor DLNA.
- [x] Adăugăm ștergerea și refacerea unei copii fără afectarea torrentului.

### Ulterior

- [ ] Integrare Omarchy pentru linkuri magnet, notificări desktop și comanda `torrent`.
- Profilurile de redare sunt în Setări → Televizoare.

## VPN pentru torrente

Doar WireGuard, doar IPv4 și doar când BoxTV pornește singur Transmission (`boxtv`, nu `boxtv web` + `boxtv worker`).

- `src/vpn.rs` citește fișierul furnizorului, ținut în `vpn.conf` cu drepturi 0600, și hotărăște ce rulează. `src/tunnel.rs` e tunelul: WireGuard (boringtun) și TCP/UDP/DNS (smoltcp) în memorie, fără interfață de rețea și fără root.
- Transmission din arhivă e modificat (`programs/patches/transmission-tunnel.patch`): cu `TR_TUNNEL` toate conexiunile, trackerele, DHT și DNS trec prin socketurile locale din `vpn/`. Comenzile BoxTV ajung la el printr-un socket local.
- A doua protecție, independentă: Transmission pornește cu un filtru seccomp care îi refuză orice socket în afară de cele locale.
- Cât VPN-ul e pornit, dar nu merge, Transmission așteaptă sau nici nu pornește. Nu trece niciodată singur pe conexiunea obișnuită.
- Lipsesc: conexiunile TCP venite din afară (port forwarding), IPv6 prin tunel și OpenVPN.

## Test de acceptanță

Adaug de pe telefon un torrent de test cu două episoade. Închid browserul. Primul episod apare pe Philips cu sunet și subtitrare engleză în timp ce al doilea se descarcă. După terminarea sezonului și repornirea serviciilor, fiecare episod apare o singură dată. Șterg copia TV a primului episod și verific că originalul rămâne pe disc dacă am ales să-l păstrez.

## Operare

| Comandă | Efect |
| --- | --- |
| `deploy/install.sh` | Face arhiva, instalează sau actualizează BoxTV. Interfața: `http://192.168.1.141:9092`, cu parola BoxTV, schimbată din Setări → Securitate. Parolele stau în baza de date, doar ca rezumat (tabela `users`, câte un profil cu nume și avatar; numele gol e parola comună). Un dispozitiv rămâne conectat 400 de zile de la ultima folosire (tabela `sessions`). Fără nicio parolă se intră doar de pe acest calculator. |
| `boxtv` | Instalarea simplă: pagina „Pregătire” (`/pregatire`), Transmission pornit de BoxTV, serverul DLNA inclus, parolă proprie, schimbată din Setări → Securitate. Datele stau în `~/.local/share/boxtv` (`BOXTV_DATA`), portul se schimbă cu `BOXTV_LISTEN`. Pe boxdev rulează la fel, din `deploy/boxtv.service`. `boxtv web` și `boxtv worker` rămân pentru un Transmission administrat separat. |
| `deploy/package.sh` | Face arhiva completă, `target/pachet/boxtv-linux-*.tar.gz`. Programele incluse se compilează static din `programs/sources.txt`; cele neschimbate nu se refac. |
| `tests/setup.sh` | Instalarea arhivei de la zero, în containere curate cu Debian, Arch, Fedora și Alpine, în paralel. Pe ARM fără Arch, care nu are imagine oficială. |
| `tests/vpn.sh` | VPN-ul din arhivă, cu un server WireGuard adevărat, în containere fără internet: descărcare, cădere și revenire, fișier stricat, zero pachete pe lângă VPN. |
| `git tag v0.0.5 && git push origin v0.0.5` | Publică o versiune nouă pe GitHub, după ce schimbi `version` în `Cargo.toml`. |
| `tests/demo.py --live` | Simulează o descărcare în interfața instalată, lângă titlurile reale; la oprire dispare fără urme. Merge doar cu serviciile separate `boxtv-web` și `boxtv-worker`. |
| `cargo test`, `tests/e2e.sh` | Testele unitare și testul de acceptanță, pe containere izolate. |
| `journalctl --user -u boxtv -f` | Jurnalul BoxTV. |
