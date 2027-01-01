#!/usr/bin/env python3
"""Televizor fals: primește comenzile AVTransport și citește începutul filmului, ca unul adevărat.

tests/tv.py PORT [NUME]; GET /log arată comenzile primite."""
import html, json, re, sys, threading, time, urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

port = int(sys.argv[1])
name = sys.argv[2] if len(sys.argv) > 2 else "TV de probă"
tv = {"state": "NO_MEDIA_PRESENT", "uri": "", "meta": "", "at": 0.0, "since": 0.0}
log = []
busy = [1]  # primul Play e refuzat cu 701, ca pe televizoarele care încă încarcă filmul

DESCRIPTION = f"""<?xml version="1.0"?><root xmlns="urn:schemas-upnp-org:device-1-0"><device>
<deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType><friendlyName>{name}(127.0.0.1)</friendlyName>
<UDN>uuid:fals-{port}</UDN><serviceList><service><serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
<controlURL>/avt</controlURL></service></serviceList></device></root>"""


def position():
    return tv["at"] + (time.time() - tv["since"] if tv["state"] == "PLAYING" else 0)


def clock(seconds):
    return f"{int(seconds) // 3600}:{int(seconds) // 60 % 60:02}:{int(seconds) % 60:02}"


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, text, code=200, kind='text/xml; charset="utf-8"'):
        body = text.encode()
        self.send_response(code)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/log":
            self.reply(json.dumps(log), kind="application/json")
        else:
            self.reply(DESCRIPTION)

    def refuse(self, code):
        self.reply(f'<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><s:Fault><detail><UPnPError><errorCode>{code}</errorCode></UPnPError></detail></s:Fault></s:Body></s:Envelope>', 500)

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"])).decode()
        action = self.headers["SOAPAction"].strip('"').split("#")[1]
        get = lambda tag: html.unescape((re.search(f"<{tag}>(.*?)</{tag}>", body, re.S) or [0, ""])[1])
        out = ""
        if not action.startswith("Get"):
            log.append(action)
        if action == "SetAVTransportURI":
            tv.update(uri=get("CurrentURI"), meta=get("CurrentURIMetaData"), state="STOPPED", at=0.0)
            with urllib.request.urlopen(urllib.request.Request(tv["uri"], headers={"Range": "bytes=0-65535"})) as film:
                log.append({"uri": tv["uri"], "code": film.status, "type": film.headers["Content-Type"], "bytes": len(film.read()), "meta": tv["meta"]})
        elif action == "Play":
            if busy and busy.pop():
                return self.refuse(701)
            tv.update(state="PLAYING", since=time.time())
        elif action == "Pause":
            if tv["state"] != "PLAYING":
                return self.refuse(701)
            tv.update(at=position(), state="PAUSED_PLAYBACK")
        elif action == "Stop":
            tv.update(state="STOPPED", at=0.0)
        elif action == "GetTransportInfo":
            out = f"<CurrentTransportState>{tv['state']}</CurrentTransportState>"
        elif action == "GetPositionInfo":
            out = f"<TrackDuration>0:45:10</TrackDuration><TrackMetaData>{html.escape(tv['meta'])}</TrackMetaData><TrackURI>{html.escape(tv['uri'])}</TrackURI><RelTime>{clock(position())}</RelTime>"
        self.reply(f'<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><u:{action}Response xmlns:u="urn:schemas-upnp-org:service:AVTransport:1">{out}</u:{action}Response></s:Body></s:Envelope>')


ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
