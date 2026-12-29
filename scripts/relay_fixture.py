"""One isolated deployment of the real private relay binaries on Linux."""
import importlib.util
import json
import os
from pathlib import Path
import shutil
import socket
import ssl
import subprocess

from check_phase8 import cli
from relay_traffic import DEFAULT_PRESENCE

G, W, P, R, T = 1001, 1000, 1002, 1003, 1004
RELAY_PORT = 7443
PRESENCE = int(os.environ.get("SYMBIOTE_TEST_PRESENCE_SECONDS", DEFAULT_PRESENCE))
assert 5 <= PRESENCE <= 240


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
    proc.wait(timeout=5)


def write(path, data):
    path.write_text(data if isinstance(data, str) else json.dumps(data))
    path.chmod(0o600)
    uid = path.parent.stat().st_uid
    os.chown(path, uid, uid)


class Deployment:
    def __init__(self, root, offset=0):
        # The shared rehearsal keeps its CA and HTTPS transport in module
        # globals. Give each deployment its own client and credentials.
        spec = importlib.util.spec_from_file_location("fixture", Path(__file__).with_name("check-shared.py"))
        t = self.t = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(t)
        assert t.SEPARATE
        t.procs = []
        t.https, t.ws = 8443, 9443
        t.ORIGIN = f"https://{t.HOST}:{t.https}"
        self.root, self.offset = root, offset
        root.mkdir(exist_ok=True)
        root.chmod(0o711)
        t.gateway = self.directory("gateway", G)
        self.worker = self.directory("worker", W)
        self.provider = self.directory("provider", P)
        self.work = self.directory("src", W)
        self.links, self.pins = {}, {}

    def uid(self, role):
        return role if role in (0, R) else self.offset + role

    def directory(self, name, role):
        path = self.root / name
        path.mkdir()
        self.t.service_files(path, self.uid(role))
        return path

    def start(self, role, args, log="services"):
        with (self.root / log).open("ab") as output:
            proc = subprocess.Popen(self.t.as_uid(self.uid(role)) + args, stdout=output, stderr=output)
        self.t.procs.append(proc)
        return proc

    def binary(self, role):
        return {W: self.t.WORKER_BIN, P: self.t.PROVIDER_BIN}.get(role, self.t.BIN)

    def service(self, role, cmd, path, *args):
        return self.start(role, [self.binary(role), "shared", cmd, path, *args],
                          "coord.log" if role == R else "services")

    def admin(self, role, cmd, path, *args, success=True):
        args = self.t.as_uid(self.uid(role)) + [self.binary(role), "shared", cmd, path, *args]
        return cli(args, success).strip()

    def public(self, path):
        dest = self.root / (path.name + ".pem")
        shutil.copy(path / "identity.pem", dest)
        dest.chmod(0o644)
        return dest

    def register(self, relay, address, relay_pin, unknown=False):
        roles = [("agent", G), ("worker", W), ("provider", P), ("terminal", T)]
        if unknown:
            roles.append(("unknown", T))
        for role, user in roles:
            link = self.links[role] = self.directory("link-" + role, user)
            pin = self.pins[role] = self.admin(user, "relay-identity", link)
            agent = self.pins["agent"]
            route = dict(address=address, relay=relay_pin, agent=agent)
            if PRESENCE != DEFAULT_PRESENCE:
                route["presence_seconds"] = PRESENCE
            write(link / "link.json", route)
            write(link / "relay.pem", (relay / "identity.pem").read_text())
            pem = self.public(link)
            if role == "agent":
                self.admin(R, "relay-register", relay, pem, pin)
            else:
                write(link / "agent.pem", (self.links["agent"] / "identity.pem").read_text())
                self.admin(R, "relay-register", relay, pem, pin, agent)
                if role != "unknown":
                    self.admin(G, "relay-allow", self.links["agent"], "client" if user == T else "peer", pem, pin)

    def configure(self):
        t = self.t
        g, tls = t.gateway, self.root / "tls"
        self.issuer = self.admin(G, "identity", g, t.IP)
        self.admin(0, "identity", tls, t.HOST)
        for ext in ["key", "pem"]:
            write(g / ("https." + ext), (tls / ("identity." + ext)).read_text())
        t.context = ssl.create_default_context(cafile=str(g / "https.pem"))
        write(g / "gateway.json", dict(ip=t.IP, origin=t.ORIGIN, workers_port=t.ws,
                                      profiles=dict(mock=dict(owner=None, daily_runs=10))))
        return self.admin(G, "bootstrap", g, "ari")

    def via(self):
        sock = socket.socket(socket.AF_UNIX)
        sock.settimeout(5)
        sock.connect(str(self.links["terminal"] / "client.sock"))
        return sock

    def start_vendor(self):
        vendor = self.directory("vendor", P)
        self.admin(P, "identity", vendor, "127.0.0.1")
        self.start(P, ["python3", "/checks/phase7_vendor.py", vendor], "vendor.log")
        self.t.until(lambda: (vendor / "synthetic.key").exists())
        return vendor

    def enroll(self, vendor):
        g, w, p = self.t.gateway, self.worker, self.provider
        worker = self.admin(W, "identity", w, "desk")
        provider = self.admin(P, "provider-identity", p)
        uid = self.admin(G, "account-id", g, "ari")
        secrets = []
        for path, cmd, pin in [(w, "enroll", worker), (p, "enroll-provider", provider)]:
            ticket = self.admin(G, cmd, g, "desk", self.public(path), pin)
            secrets.append(ticket)
            write(path / "invite", ticket)
            write(path / "gateway.pem", (g / "identity.pem").read_text())
        self.admin(G, "grant", g, "ari", "lab", "desk",
                   "member,discover,read,history,output,approve,patch,model-mock,model-desk/chat")
        self.admin(G, "grant-provider", g, "desk", "ari")
        write(self.work / "example", "original\n")
        target = f"{self.t.IP}:{self.t.ws}"
        write(w / "worker.json", dict(worker="desk", gateway=target, fingerprint=self.issuer,
                                      workspace=str(self.work), patch=True, independent=True))
        secrets.append((vendor / "synthetic.key").read_text())
        write(p / "synthetic.key", secrets[-1])
        write(p / "vendor.pem", (vendor / "identity.pem").read_text())
        write(p / "profiles.json", dict(chat=dict(
            endpoint="https://127.0.0.1:8444/v1", destination="local", features=["patch", "usage"],
            ca_file=str(p / "vendor.pem"), secret_file=str(p / "synthetic.key"),
            context_tokens=4096, outbound="workspace", model="rehearsal")))
        write(p / "provider.json", dict(provider="desk", enabled=True, gateway=target,
            profiles=dict(chat=dict(owner=uid, billing_owner="ari")),
            grants=[dict(issuer=self.issuer, account=uid, profiles=dict(chat=["lab"]))]))
        return secrets
