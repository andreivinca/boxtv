#!/usr/bin/env python3
"""Caută servere BoxTV ca un televizor: discover.py ADRESA_NOASTRĂ CÂTE SECUNDE. Reușește când răspund toate."""
import re, socket, sys, time, urllib.request

ours, wanted, limit = sys.argv[1], int(sys.argv[2]), time.time() + int(sys.argv[3])
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, socket.inet_aton(ours))
s.bind((ours, 0))
s.settimeout(1)
found = {}
while len(found) < wanted and time.time() < limit:
    s.sendto(b'M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: "ssdp:discover"\r\nMX: 1\r\n'
             b'ST: urn:schemas-upnp-org:device:MediaServer:1\r\n\r\n', ("239.255.255.250", 1900))
    until = time.time() + 1
    while time.time() < until:
        try:
            text, peer = s.recvfrom(2048)
        except TimeoutError:
            break
        url = re.search(rb"(?im)^location: *(\S+)", text)[1].decode()
        if peer[0] in found or peer[0] == ours:
            continue
        page = urllib.request.build_opener(urllib.request.ProxyHandler({})).open(url, timeout=5).read().decode()
        if "<friendlyName>BoxTV<" in page and peer[0] in url:
            found[peer[0]] = url
print("găsite:", *found.values())
sys.exit(len(found) < wanted)
