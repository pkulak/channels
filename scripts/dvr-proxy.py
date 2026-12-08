"""A proxy to point the client at while testing it against the real DVR.

Reads pass through to the DVR. Writes (resume positions, watched state) are logged and
answered with 200 without reaching it. Live channel streams are refused, since each one
takes a tuner.

    nix develop -c python3 -I scripts/dvr-proxy.py [--port 8189] [--log FILE]

Then use `server = "http://127.0.0.1:8189"` in the test config.
"""

import argparse
import http.server
import re
import shutil
import sys
import time
import urllib.error
import urllib.request

LIVE = re.compile(r"^/devices/[^/]+/channels/")

parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
parser.add_argument("--upstream", default="https://tv.kulak.us")
parser.add_argument("--port", type=int, default=8189)
parser.add_argument("--log", help="file to log requests to (default: stderr)")
args = parser.parse_args()
log = open(args.log, "a", buffering=1) if args.log else sys.stderr


def note(text):
    log.write(f"{time.strftime('%H:%M:%S')} {text}\n")


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def reply(self, status, body=b""):
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def forward(self):
        range_ = self.headers.get("Range")
        note(f"{self.command} {self.path}" + (f" ({range_})" if range_ else ""))
        if LIVE.match(self.path):
            note("  refused: live streams take a tuner")
            return self.reply(403, b"live streams are blocked while testing\n")
        request = urllib.request.Request(args.upstream + self.path, method=self.command)
        for header in ("Range", "Accept"):
            if header in self.headers:
                request.add_header(header, self.headers[header])
        try:
            response = urllib.request.urlopen(request)
        except urllib.error.HTTPError as e:
            response = e
        with response:
            self.send_response(response.status)
            for name, value in response.headers.items():
                if name.lower() not in ("transfer-encoding", "connection"):
                    self.send_header(name, value)
            # the DVR ignores the end of a range, so a stream ends only when the client closes it
            self.send_header("Connection", "close")
            self.end_headers()
            if self.command == "GET":
                try:
                    shutil.copyfileobj(response, self.wfile, 64 * 1024)
                except (BrokenPipeError, ConnectionResetError):
                    pass

    def swallow(self):
        note(f"{self.command} {self.path} (not sent)")
        self.reply(200, b"{}")

    do_GET = do_HEAD = forward
    do_PUT = do_POST = do_DELETE = do_PATCH = swallow


note(f"proxying {args.upstream} at http://127.0.0.1:{args.port}")
http.server.ThreadingHTTPServer(("127.0.0.1", args.port), Handler).serve_forever()
