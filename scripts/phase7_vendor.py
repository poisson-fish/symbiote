"""Loopback-only recording HTTPS vendor for the manual Phase 7 rehearsal."""
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import secrets
import ssl
import sys

from check_phase7 import stream


class Vendor(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        size = int(self.headers.get("Content-Length", "0"))
        if self.path != "/v1/chat/completions" or not 0 < size <= 1024 * 1024:
            return self.send_error(400)
        if self.headers.get("Authorization") != "Bearer " + self.server.key:
            return self.send_error(401)
        body = json.loads(self.rfile.read(size))
        if body.get("model") != "rehearsal" or not body.get("stream"):
            return self.send_error(400)
        self.server.calls += 1
        # The private relay rehearsal can interrupt a partially delivered call.
        if self.server.hold.exists():
            self.server.hold.unlink()
            print("Authenticated request", self.server.calls, "partial", flush=True)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            self.wfile.write(b'data: {"choices":[{"index":0,"delta":{"content":"partial"}}]}\n\n')
            self.connection.settimeout(12)
            if not self.connection.recv(1):
                print("Closed partial", self.server.calls, flush=True)
            return
        if body["messages"][-1]["role"] == "tool":
            if json.loads(body["messages"][-1]["content"]) != {"result": "applied"}:
                return self.send_error(400)
            print("Authenticated request", self.server.calls, "applied result", flush=True)
            return stream(dict(content="Done"))(self)
        if "patch" not in {tool["function"]["name"] for tool in body.get("tools", [])}:
            return self.send_error(403)
        print("Authenticated request", self.server.calls, "patch proposal", flush=True)
        call = dict(index=0, id="one", type="function", function=dict(
            name="patch", arguments='{"path":"example","before":"original","after":"changed"}'))
        stream(dict(tool_calls=[call]), finish="tool_calls")(self)


if __name__ == "__main__":
    os.umask(0o077)
    root = Path(sys.argv[1])
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(root / "identity.pem", root / "identity.key")
    with HTTPServer(("127.0.0.1", 8444), Vendor) as vendor:
        vendor.socket = ctx.wrap_socket(vendor.socket, server_side=True)
        vendor.calls = 0
        vendor.hold = root / "hold-next"
        vendor.key = secrets.token_hex(32)
        with (root / "synthetic.key").open("x") as key:
            key.write(vendor.key)
        print("Ready on https://127.0.0.1:8444/v1", flush=True)
        try:
            vendor.serve_forever()
        except KeyboardInterrupt:
            print("Authenticated calls", vendor.calls)
