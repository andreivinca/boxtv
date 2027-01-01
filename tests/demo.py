#!/usr/bin/env python3
"""Simulare: BoxTV separat, cu un Transmission fals, ca să se vadă interfața în toate stările.

Nu descarcă și nu convertește nimic. Imaginile se copiază din BoxTV-ul instalat.
O tură durează cam trei minute și se reia singură; „Adaugă” cu orice magnet o ia de la capăt.
Rulare: tests/demo.py [adresă:port]   (implicit 127.0.0.1:18791)
        tests/demo.py --live          în BoxTV-ul instalat, lângă titlurile reale

Cu --live, interfața trece temporar printr-un intermediar care adaugă torrentele simulate la cele reale.
La oprire (sau după două ore, ori când ștergi un torrent simulat) titlurile simulate dispar și totul revine.
"""
import json, os, shutil, sqlite3, subprocess, sys, tempfile, threading, time, urllib.error, urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GIB = 1 << 30
SHOW, FILM = "d" * 40, "f" * 40
NAMES = ["Începutul", "Drumul spre nord", "Semnalul", "Casa de pe deal", "Fără întoarcere", "Lumina"]
ERROR = "Codec video nesuportat (exemplu de eroare)"
STILLS = sorted((Path.home() / ".local/state/boxtv/stills").glob("*.jpg"))
DOWNLOAD, PREPARE, INDEX, HOLD = 12, 14, 6, 30

def plan():
    """(torrent, fișier) → momentele: început descărcare, gata descărcat, pregătire, indexare, gata."""
    jobs = [(SHOW, i, 4 + i * DOWNLOAD, 4 + (i + 1) * DOWNLOAD) for i in range(6)] + [(FILM, 0, 4, 44)]
    free, out = 0, {}
    for h, i, start, done in sorted(jobs, key=lambda j: j[3]):
        begin = max(free, done + 2)
        free = begin + PREPARE + INDEX
        out[h, i] = (start, done, begin, begin + PREPARE, free)
    return out, free + HOLD

PLAN, TOTAL = plan()
LIVE = "--live" in sys.argv
UPSTREAM = "http://127.0.0.1:9091/transmission/rpc"
finished = threading.Event()
started = time.time()
clock = lambda: time.time() - started
ratio = lambda t, a, b: min(1.0, max(0.0, (t - a) / (b - a)))

def torrent(h, t):
    files = [(k, v) for k, v in PLAN.items() if k[0] == h]
    size = 6 * GIB if h == SHOW else 14 * GIB
    done = [ratio(t, v[0], v[1]) for _, v in files]
    total, left = size * len(files), sum(size * (1 - d) for d in done)
    end = max(v[1] for _, v in files)
    return {
        "hashString": h, "name": "Serial.Demo.S01" if h == SHOW else "Film.Demo.2024",
        "status": 4 if left else 0, "percentDone": 1 - left / total, "leftUntilDone": int(left),
        "rateDownload": int(size / DOWNLOAD / 12) if left else 0, "eta": int((end - t) * 12) if left else -1,
        "error": 0, "errorString": "", "downloadDir": "/downloads", "sizeWhenDone": total,
        "metadataPercentComplete": 1, "addedDate": 2 if h == SHOW else 1, "peersSendingToUs": 14,
        "files": [{"name": f"{i}.mkv", "length": size, "bytesCompleted": int(size * d)} for i, d in enumerate(done)],
        "fileStats": [{"priority": 0, "wanted": True} for _ in files],
    }

class Rpc(BaseHTTPRequestHandler):
    def log_message(self, *_): pass
    def do_POST(self):
        global started
        raw = self.rfile.read(int(self.headers["Content-Length"]))
        q = json.loads(raw)
        args = {}
        if LIVE:
            return self.live(raw, q["method"], q["arguments"].get("ids"))
        if q["method"] == "torrent-get":
            ids = q["arguments"].get("ids", [SHOW, FILM])
            args = {"torrents": [torrent(h, clock()) for h in (SHOW, FILM) if h in ids]}
        elif q["method"] == "torrent-add":
            started = time.time()
            args = {"torrent-added": {"hashString": SHOW, "name": "Serial.Demo.S01"}}
        self.reply(200, json.dumps({"result": "success", "arguments": args}).encode())

    def live(self, raw, method, ids):
        mine = [h for h in (SHOW, FILM) if ids is None or h in ids]
        if ids and mine and method != "torrent-get":  # comenzile pentru torrentele simulate nu ajung la Transmission
            if method == "torrent-remove": finished.set()
            return self.reply(200, b'{"result":"success","arguments":{}}')
        session = self.headers.get("X-Transmission-Session-Id", "")
        try:
            with urllib.request.urlopen(urllib.request.Request(UPSTREAM, raw, {
                    "Content-Type": "application/json", "X-Transmission-Session-Id": session}), timeout=20) as r:
                body = r.read()
        except urllib.error.HTTPError as e:
            return self.reply(e.code, e.read(), e.headers.get("X-Transmission-Session-Id"))
        except OSError:
            return self.reply(502, b"")
        if method == "torrent-get":
            data = json.loads(body)
            data["arguments"]["torrents"] += [torrent(h, clock()) for h in mine]
            body = json.dumps(data).encode()
        self.reply(200, body)

    def reply(self, code, body, session=None):
        self.send_response(code)
        if session: self.send_header("X-Transmission-Session-Id", session)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

def state(key, t):
    _, done, begin, index, ready = PLAN[key]
    if key == (SHOW, 3) and index - 5 <= t < TOTAL - HOLD / 2:  # un episod eșuează, ca să se vadă și eroarea
        return "attention", 0, ERROR
    if t < done: return "new", 0, ""
    if t < begin: return "waiting", 0, ""
    if t < index: return "preparing", ratio(t, begin, index), ""
    return ("indexing" if t < ready else "ready"), 1, ""

def tick(db, stills):
    """Aduce titlurile simulate la momentul curent."""
    global started
    if clock() > TOTAL: started = time.time()
    t = clock()
    for n, key in enumerate(PLAN):
        h, i = key
        s, progress, note = state(key, t)
        show = h == SHOW
        size = 6 * GIB if show else 14 * GIB
        ready = s in ("indexing", "ready")
        still = stills / f"{h}-{i}.jpg"
        if s == "new": still.unlink(missing_ok=True)
        elif STILLS and not still.exists(): shutil.copy(STILLS[n % len(STILLS)], still)
        db.execute("""INSERT INTO media(hash,file_index,rel_path,size,kind,title,year,season,episode,ep_title)
            VALUES(?,?,?,?,?,?,?,?,?,?) ON CONFLICT DO NOTHING""",
            (h, i, f"{i}.mkv", size, "serial" if show else "film", "Serial demo" if show else "Film demo",
             None if show else 2024, int(show), i + 1 if show else 0, NAMES[i] if show else ""))
        # Fără `target`, workerul real nu caută și nu șterge nimic pentru aceste titluri.
        db.execute("UPDATE media SET state=?,progress=?,note=?,target_size=?,tv_path=? WHERE hash=? AND file_index=?",
            (s, progress, note, size if ready else 0, "Simulare" if ready else "", h, i))

def register(db):
    for h, name in [(SHOW, "Serial.Demo.S01"), (FILM, "Film.Demo.2024")]:
        db.execute("INSERT OR IGNORE INTO torrents(hash,name) VALUES(?,?)", (h, name))
    # Note inventate, ca workerul să nu caute titlurile simulate pe IMDb.
    notes = [("film", "Film demo", 2024, -1, -1, 7.4), ("serial", "Serial demo", 0, -1, -1, 8.2)]
    notes += [("serial", "Serial demo", 0, 1, i + 1, 7.9 + i / 10) for i in range(6)]
    db.executemany("INSERT OR REPLACE INTO imdb(kind,title,year,season,episode,rating) VALUES(?,?,?,?,?,?)", notes)

def live():
    global started
    home = Path.home() / ".local/state/boxtv"
    dropin = Path(os.environ["XDG_RUNTIME_DIR"]) / "systemd/user/boxtv-web.service.d/demo.conf"
    def restart():
        subprocess.run(["systemctl", "--user", "daemon-reload"], check=True)
        subprocess.run(["systemctl", "--user", "restart", "boxtv-web"], check=True)
    rpc = ThreadingHTTPServer(("127.0.0.1", 0), Rpc)
    threading.Thread(target=rpc.serve_forever, daemon=True).start()
    db = sqlite3.connect(home / "boxtv.db", timeout=15, isolation_level=None)
    try:
        dropin.parent.mkdir(parents=True, exist_ok=True)
        dropin.write_text(f"[Service]\nEnvironment=BOXTV_RPC=http://127.0.0.1:{rpc.server_port}/\n")
        restart()
        register(db)
        end, started = time.time() + 7200, time.time()
        while time.time() < end and not finished.wait(.5):
            tick(db, home / "stills")
    finally:
        dropin.unlink(missing_ok=True)
        restart()
        for table in ("media", "torrents"):
            db.execute(f"DELETE FROM {table} WHERE hash IN (?,?)", (SHOW, FILM))
        db.execute("DELETE FROM imdb WHERE title IN ('Serial demo','Film demo')")
        for h, i in PLAN: (home / f"stills/{h}-{i}.jpg").unlink(missing_ok=True)

def main():
    listen = sys.argv[1] if len(sys.argv) > 1 else "127.0.0.1:18791"
    tmp = Path(tempfile.mkdtemp(prefix="boxtv-demo-"))
    for folder in ("TV", "downloads"): (tmp / folder).mkdir(parents=True)
    (tmp / "state/stills").mkdir(parents=True)
    rpc = ThreadingHTTPServer(("127.0.0.1", 0), Rpc)
    threading.Thread(target=rpc.serve_forever, daemon=True).start()
    path = tmp / "state/boxtv.db"
    web = subprocess.Popen([os.environ.get("BOXTV_BIN", ROOT / "target/release/boxtv"), "web"], env={
        **os.environ, "BOXTV_MEDIA": str(tmp), "BOXTV_DB": str(path), "BOXTV_LISTEN": listen,
        "BOXTV_LEGACY_UNITS": "", "BOXTV_RPC": f"http://127.0.0.1:{rpc.server_port}/", "BOXTV_DLNA": "http://127.0.0.1:1"})
    try:
        time.sleep(1.5)
        db = sqlite3.connect(path, timeout=15, isolation_level=None)
        register(db)
        while web.poll() is None:
            tick(db, tmp / "state/stills")
            for key in ("transmission", "dlna", "legacy"):
                db.execute("INSERT OR REPLACE INTO status VALUES(?,'',?)", (key, int(time.time())))
            time.sleep(.5)
    finally:
        web.terminate(); web.wait()
        shutil.rmtree(tmp)

if __name__ == "__main__":
    import signal
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    live() if LIVE else main()
