"""„Internetul” din spatele serverului VPN: DNS, trackere HTTP și UDP, pagina care spune adresa. Notează cine întreabă."""
import http.server, socket, struct, sys, threading

IP = "10.88.0.1"
PEER = socket.inet_aton(IP) + struct.pack("!H", 51413)
log = open("/tmp/seen.log", "a", buffering=1)
socket.getfqdn = lambda *_: "lab"


def bound(port):
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.bind((IP, port))
    return s


def dns():
    s = bound(53)
    while True:
        q, who = s.recvfrom(512)
        name, i = [], 12
        while q[i]:
            name.append(q[i + 1:i + 1 + q[i]].decode())
            i += q[i] + 1
        log.write(f"dns {who[0]} {'.'.join(name)}\n")
        ok = name[-1] == "test" and q[i + 2] == 1
        answer = b"\xc0\x0c\0\1\0\1\0\0\0\x3c\0\4" + socket.inet_aton(IP) if ok else b""
        s.sendto(q[:2] + (b"\x81\x80\0\1\0\1" if ok else b"\x81\x83\0\1\0\0") + b"\0\0\0\0" + q[12:i + 5] + answer, who)


def tracker():
    s = bound(6969)
    while True:
        p, who = s.recvfrom(2048)
        action, number = struct.unpack("!II", p[8:16])
        if action == 0:
            s.sendto(struct.pack("!IIQ", 0, number, 77), who)
        elif action == 1:
            log.write(f"udp {who[0]}\n")
            s.sendto(struct.pack("!IIIII", 1, number, 5, 1, 1) + PEER, who)


class Page(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        who = self.client_address[0]
        log.write(f"http {who} {self.path.split('?')[0]}\n")
        peers = PEER if self.path.startswith("/announce") else b""
        body = f"ip={who}\nloc=NL\n".encode() if self.path.startswith("/trace") else b"d8:intervali5e5:peers%d:%se" % (len(peers), peers)
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


for job in (dns, tracker):
    threading.Thread(target=job, daemon=True).start()
http.server.ThreadingHTTPServer((IP, 80), Page).serve_forever()
