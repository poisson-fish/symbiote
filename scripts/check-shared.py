"""Phase 3 rehearsal with fresh keys, software passkeys and disposable state.
Use an address on this machine's tailnet or the isolated Linux check script.
"""
import base64
import hashlib
from http.client import HTTPSConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import queue
import shutil
import signal
import socket
import sqlite3
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import uuid

FIXTURE_ONLY = sys.argv[1] == "--phase4-model"
if not FIXTURE_ONLY:
    import cbor2
    from cryptography.hazmat.primitives import hashes
    from cryptography.hazmat.primitives.asymmetric import ec

BIN = Path(sys.argv[1]).resolve()
TUI = BIN.with_name("symbiote")
SPLIT = os.getenv("SYMBIOTE_TEST_SPLIT") == "1"
PROVIDER_BIN = BIN.with_name("provider") if SPLIT else BIN
WORKER_BIN = BIN.with_name("worker") if SPLIT else BIN
IP = sys.argv[2]
HOST = "symbiote.test"
# Only the disposable Linux container runs the harness as root. Each daemon
# drops to a separate, unprivileged account before opening its state.
SEPARATE = os.getenv("SYMBIOTE_TEST_UIDS") == "1"


def as_uid(uid):
    if not SEPARATE:
        return []
    return ["setpriv", "--reuid", str(uid), "--regid", str(uid), "--clear-groups",
            "--bounding-set=-all", "--"]


def private(path, data):
    path.write_text(data if isinstance(data, str) else json.dumps(data))
    path.chmod(0o600)


def port():
    with socket.socket() as s:
        s.bind((IP, 0))
        return s.getsockname()[1]


def until(check, seconds=6):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(0.04)
    raise AssertionError(f"timeout at {check.__code__.co_firstlineno}")


def b64(raw):
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()


def sha(raw):
    return hashlib.sha256(raw).digest()


class Authenticator:
    """ES256 virtual authenticator for the test origin, UV and UP set."""
    def __init__(self):
        self.key = ec.generate_private_key(ec.SECP256R1())
        self.id = os.urandom(32)
        self.counter = 0

    def credential(self, begin, register):
        options = begin["options"]["publicKey"]
        data = json.dumps(dict(type="webauthn.create" if register else "webauthn.get",
                               challenge=options["challenge"], origin=ORIGIN)).encode()
        self.counter += 1
        auth = sha(HOST.encode()) + bytes([69 if register else 5]) + self.counter.to_bytes(4, "big")
        response = dict(clientDataJSON=b64(data))
        if register:
            pt = self.key.public_key().public_numbers()
            key = {1: 2, 3: -7, -1: 1, -2: pt.x.to_bytes(32, "big"), -3: pt.y.to_bytes(32, "big")}
            auth += bytes(16) + b"\x00\x20" + self.id + cbor2.dumps(key)
            response["attestationObject"] = b64(cbor2.dumps(dict(fmt="none", attStmt={}, authData=auth)))
        else:
            sig = self.key.sign(auth + sha(data), ec.ECDSA(hashes.SHA256()))
            response.update(authenticatorData=b64(auth), signature=b64(sig), userHandle=None)
        return dict(id=b64(self.id), rawId=b64(self.id), type="public-key",
                    clientExtensionResults={}, response=response)


def phase4_reply(body):
    """One deterministic test request for the physical-device rehearsal."""
    if body["messages"][-1]["role"] == "tool":
        return "Fixture finished. Inspect the recorded test output."
    if not any(t["function"]["name"] == "test" for t in body.get("tools", [])):
        return "Test runner unavailable. Check the worker, sandbox and grants."
    return "test", dict(argv=["/usr/bin/python3", "-BS", "-m", "unittest", "test_example"])


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        size = int(self.headers.get("Content-Length", 0))
        if not 0 < size <= 1024 * 1024:
            return self.send_error(413)
        body = json.loads(self.rfile.read(size))
        if FIXTURE_ONLY:
            answer = phase4_reply(body)
        else:
            requests.append((body, self.headers.get("Authorization")))
            answer = replies.get(timeout=8)
            if answer is phase4_reply:
                answer = phase4_reply(body)
            elif callable(answer):
                return answer(self)
        if isinstance(answer, threading.Event):
            answer.set()
            self.connection.settimeout(4)
            closed.put(self.connection.recv(1))
            return
        if isinstance(answer, tuple):
            name, args = answer
            delta = dict(tool_calls=[dict(index=0, id="a", type="function",
                                         function=dict(name=name, arguments=json.dumps(args)))])
            reason = "tool_calls"
        else:
            delta, reason = dict(content=answer), "stop"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for d, finish in [(delta, None), ({}, reason)]:
            chunk = dict(choices=[dict(index=0, delta=d, finish_reason=finish)])
            self.wfile.write(("data: " + json.dumps(chunk) + "\n\n").encode())
        self.wfile.write(b"data: [DONE]\n\n")


def admin(cmd, *args, directory=None):
    location = directory or gateway
    prefix = as_uid(1001) if SEPARATE and location.exists() and location.stat().st_uid == 1001 else []
    binary = PROVIDER_BIN if cmd == "provider-identity" else BIN
    return subprocess.check_output(prefix + [binary, "shared", cmd, location, *args], text=True).strip()


def spawn(cmd, directory):
    uid = 1001 if cmd == "serve" else 1000
    binary = BIN if cmd == "serve" else WORKER_BIN
    args = as_uid(uid) + [binary, "shared", cmd, directory]
    if SEPARATE and os.getenv("SYMBIOTE_TEST_PROVIDER") == "1":
        with (root / "services.log").open("ab") as log:
            p = subprocess.Popen(args, stdout=log, stderr=log)
    else:
        p = subprocess.Popen(args)
    procs.append(p)
    return p


def service_files(directory, uid):
    if SEPARATE:
        for path in [directory, *directory.rglob("*")]:
            os.chown(path, uid, uid)


def start():
    service_files(gateway, 1001)
    server = spawn("serve", gateway)

    def up():
        assert server.poll() is None
        try:
            with socket.create_connection((IP, https), 0.4):
                return True
        except OSError:
            return False
    until(up)
    return server


def gateway_socket():
    return socket.create_connection((IP, https), 8)


def http(path, data=None, who=None, status=200, headers=None, stream=False):
    conn = HTTPSConnection(HOST, https, timeout=8, context=context)
    conn.sock = context.wrap_socket(gateway_socket(), server_hostname=HOST)
    h = {"Content-Type": "application/json", **(headers or {})}
    if who:
        h["Authorization"] = "Bearer " + who["token"]
    if data is not None and not isinstance(data, bytes):
        data = json.dumps(data).encode() + b"\n"
    conn.request("POST" if data is not None else "GET", path, data, h)
    r = conn.getresponse()
    assert r.status == status, (path, r.status, status, r.read()[:100])
    assert r.headers["Cache-Control"] == "no-store"
    if stream:
        return conn, r
    body = r.read()
    conn.close()
    if status != 200:
        return
    if path == "/auth" and r.headers.get("Set-Cookie"):
        return r.headers["Set-Cookie"].split(";")[0]
    return json.loads(body) if body else None


csrf_tokens = {}


def auth(op, cookie="", status=200, **args):
    headers = {"Origin": ORIGIN, "Cookie": cookie}
    if cookie in csrf_tokens:
        headers["X-Symbiote-CSRF"] = csrf_tokens[cookie]
    return http("/auth", dict(op=op, **args), status=status, headers=headers)


def login(user, authenticator, invite=None):
    begin = auth("begin", user=user, invite=invite)
    finish = dict(id=begin["id"], credential=authenticator.credential(begin, bool(invite)))
    cookie = auth("finish", **finish)
    csrf_tokens[cookie] = auth("session", cookie)["csrf"]
    auth("finish", status=401, **finish)
    if invite:
        auth("begin", user=user, invite=invite, status=401)
    return cookie


def pair(cookie, segment="lab"):
    secret = uuid.uuid4().hex
    code = auth("pair", proof=sha(secret.encode()).hex(), label="test", segment=segment)["code"]
    assert auth("preview", cookie, code=code)["segment"] == segment
    auth("confirm", cookie, code=code)
    auth("confirm", cookie, code=code, status=401)
    result = auth("claim", code=code, secret=secret)
    auth("claim", code=code, secret=secret, status=401)
    return result


def command(who, op, target="", status=200, **fields):
    value = http("/v1/command" + target, dict(version=1, body=dict(op=op, **fields)), who, status)
    if value:
        return value["body"]


def chat(who, worker="alpha", profile="mock", status=200):
    result = command(who, "open", f"?worker={worker}&profile={profile}", status,
                     session="new", after=0)
    if result:
        return result["session"]


def submit(who, session, text="investigate", status=200, request=None):
    return command(who, "submit", session=session, request=request or str(uuid.uuid4()),
                   text=text, status=status)


def events(who, session, after=0, status=200):
    return http(f"/v1/events?session={session}&after={after}", who=who, stream=status == 200, status=status)


def collect(who, session, after=0, stop="finished"):
    conn, response = events(who, session, after)
    found = []
    try:
        for line in response:
            if line.startswith(b"data:"):
                event = json.loads(line[5:])["body"]
                if event["type"] == "event":
                    assert event["sequence"] == after + 1
                    after += 1
                if event["type"] != "ready":
                    found.append(event)
                if event.get("kind", event)["type"] == stop:
                    return found
        raise AssertionError("early end of stream")
    finally:
        response.close()
        conn.close()


def discover(who, status=200):
    return http("/v1/discover", who=who, status=status)


def online(who, worker="alpha"):
    return any(w["worker"] == worker and w["online"] for w in discover(who)["workers"])


def make_node(worker, independent=False, gateway_port=None):
    node = root / worker
    work = root / (worker + "-src")
    work.mkdir()
    (work / "build.log").write_text("started\nFAILED sample\nend\n")
    (work / "example").write_text("original\n")
    (work / ".secret").write_text("unshared")
    pin = admin("identity", worker, directory=node)
    public = root / (worker + ".pem")
    shutil.copy(node / "identity.pem", public)
    public.chmod(0o644)
    invitation = admin("enroll", worker, public, pin)
    shutil.copy(gateway / "identity.pem", node / "gateway.pem")
    private(node / "invite", invitation)
    private(node / "worker.json", dict(worker=worker, gateway=f"{IP}:{gateway_port or ws}", fingerprint=gateway_pin,
                                       workspace=str(work), patch=True, test=True,
                                       execution="host" if worker == "alpha" else "disabled",
                                       approval="unattended" if worker == "alpha" else "ask",
                                       independent=independent, terminal=SEPARATE and worker=="alpha", sections=["system"]))
    service_files(node, 1000)
    service_files(work, 1000)
    return spawn("connect", node)


def setup():
    global gateway_pin, context, https, ws, ORIGIN, server, ari, sam, second, browser, ari_key
    https, ws = port(), port()
    ORIGIN = f"https://{HOST}:{https}"
    gateway_pin = admin("identity", IP)
    tls = root / "https"
    admin("identity", HOST, directory=tls)
    for ext in ["pem", "key"]:
        shutil.copy(tls / ("identity." + ext), gateway / ("https." + ext))
    context = ssl.create_default_context(cafile=str(gateway / "https.pem"))
    cfg = dict(ip=IP, origin=ORIGIN, workers_port=ws, profiles=dict(
        mock=dict(owner=None, daily_runs=100), fixture=dict(owner=None, daily_runs=100),
        mine=dict(owner="ari", daily_runs=1), short=dict(owner="ari", daily_runs=2)))
    private(gateway / "gateway.json", dict(cfg, ip="0.0.0.0"))
    assert subprocess.run([BIN, "shared", "serve", gateway], stderr=subprocess.PIPE, timeout=3).returncode
    private(gateway / "gateway.json", dict(cfg, ip="100.127.255.253" if IP != "100.127.255.253" else "100.127.255.252"))
    assert subprocess.run([BIN, "shared", "serve", gateway], stderr=subprocess.PIPE, timeout=3).returncode
    private(gateway / "gateway.json", cfg)
    profile = dict(destination="local", endpoint=f"http://127.0.0.1:{provider.server_port}/v1",
                   model="fixture", features=["read", "patch", "test", "host"], outbound="workspace",
                   context_tokens=8192)
    private(gateway / "model.key", "test-key")
    private(gateway / "profiles.json", dict(fixture=profile, short=dict(profile, limits=dict(seconds=2)), mine=dict(profile, secret_file=str(gateway / "model.key"))))
    invite = admin("bootstrap", "ari")
    other = admin("invite", "sam")
    server = start()
    http("/v1/discover", status=401, headers={"Tailscale-User-Login": "ari"})
    http("/auth", dict(op="begin", user="ari", invite=invite), status=403)
    http("/v1/command", b" " * 65537, status=413)
    ari_key = Authenticator()
    login("ari", ari_key, invite)
    browser = login("ari", ari_key)
    ari, second = pair(browser), pair(browser)
    sam = pair(login("sam", Authenticator(), other))
    assert not discover(ari)["workers"]
    bad = dict(op="open", session="new", after=0)
    http("/v1/command", dict(version=2, body=bad), ari, status=400)
    http("/v1/command", dict(version=1, body=dict(bad, actor="ari")), sam, status=400)
    print("PASS  private listeners, WebAuthn registration and sign-in, one-use TUI pairing", flush=True)
    admin("grant", "ari", "lab", "alpha",
          "member,discover,read,history,model-mock,model-fixture,model-mine,manage,output,patch,test,approve,inspect-system,inspect-tasks")
    admin("grant", "sam", "lab", "alpha",
          "member,discover,read,history,model-mock,model-fixture,model-mine,output")
    admin("grant", "ari", "personal", "beta",
          "member,discover,read,history,model-mock,model-fixture,model-short,output,approve,patch")
    make_node("alpha")
    make_node("beta", SEPARATE)
    personal = pair(browser, "personal")
    until(lambda: online(ari) and online(personal, "beta"))
    assert [x["worker"] for x in discover(sam)["workers"]] == ["alpha"]
    assert [x["worker"] for x in discover(ari)["workers"]] == ["alpha"]
    assert "mine" not in discover(sam)["workers"][0]["profiles"]
    chat(sam, "beta", status=403)
    chat(sam, profile="mine", status=403)
    print("PASS  two mTLS workers and two account scopes", flush=True)
    return personal


def terminal(session=None):
    """Pair the production CLI, detach in mid-turn, reopen from another client."""
    import fcntl
    import pty
    import re
    import select
    import struct
    import termios

    path = root / "client.json"
    proc = subprocess.Popen([TUI, "pair", "--client", path, "--ip", IP, "--origin", ORIGIN,
                             "--label", "terminal", "--segment", "lab", "--ca", gateway / "https.pem"],
                            stdout=subprocess.PIPE, text=True)
    procs.append(proc)
    assert select.select([proc.stdout], [], [], 6)[0]
    code = proc.stdout.readline().strip().split()[-1]
    assert auth("preview", browser, code=code)["label"] == "terminal"
    auth("confirm", browser, code=code)
    assert proc.wait(timeout=5) == 0
    listed = json.loads(subprocess.check_output([TUI, "shared", "--client", path, "--list"]))
    assert listed["actor"] == "ari" and len(listed["workers"]) == 1
    s = session or chat(ari)
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 120, 0, 0))
    proc = subprocess.Popen([TUI, "shared", "--client", path, "--session", s],
                            env=dict(os.environ, TERM="xterm-256color"), stdin=slave, stdout=slave, stderr=slave)
    procs.append(proc)
    os.close(slave)
    output = bytearray()

    def visible(word):
        if select.select([master], [], [], 0.03)[0]:
            output.extend(os.read(master, 65536))
        return word in re.sub(rb"\x1b\[[0-9;?]*[a-zA-Z]|\s", b"", output)
    try:
        until(lambda: visible(b"Ready"))
        assert visible(b"ari/lab") and visible(b"alpha")
        os.write(master, b"investigate\r")
        until(lambda: visible(b"REVIEWACTION" if session else b"Working"))
        os.write(master, b"\x11")
        assert proc.wait(timeout=4) == 0
        if session:
            return
        assert collect(second, s)[-1]["kind"]["reason"] == "complete"
    finally:
        os.close(master)
    print("PASS  terminal pairing, disconnect during a run and recovery on a second client", flush=True)


def share(session, role):
    http("/v1/share", dict(actor="sam", session=session, role=role), ari, 204)


def permissions(personal):
    before = len(requests)
    q = dict(worker="alpha", sections=["system"])
    assert command(ari, "inspect", query=q)["report"]["worker"] == "alpha"
    command(sam, "inspect", query=q, status=403)
    command(ari, "inspect", query=dict(q, sections=["system", "tasks"]), status=403)
    view = chat(ari)
    conn, stream = events(ari, view)
    assert b"ready" in stream.readline()
    time.sleep(0.2)
    admin("revoke", "ari", "lab", "alpha", "inspect-system")
    assert any(b"metadata_unavailable" in line for line in stream)
    stream.close()
    conn.close()
    command(ari, "inspect", query=q, status=403)
    assert len(requests) == before
    mine = chat(ari, profile="mine")
    replies.put("private answer")
    submit(ari, mine)
    collect(ari, mine)
    assert requests[-1][1] == "Bearer test-key"
    submit(ari, mine, status=403)
    assert len(requests) == before + 1
    s = chat(ari, profile="fixture")
    replies.put(("read", dict(path=".secret", start=1, count=1)))
    replies.put("deliberate marker")
    submit(ari, s)
    first = collect(ari, s)
    assert first[-1]["kind"]["reason"] == "complete"
    assert any(e["kind"].get("result") == {"result": "denied"} for e in first)
    assert "unshared" not in str(requests)
    subprocess.check_call([TUI, "share", "--client", root / "client.json", "--session", s,
                           "--actor", "sam", "--role", "view"], stdout=subprocess.DEVNULL)
    assert collect(sam, s) == first
    submit(sam, s, status=403)
    share(s, "contribute")
    replies.put(("read", dict(path="build.log", start=1, count=2)))
    replies.put("sam answer")
    submit(sam, s)
    last = collect(ari, s, first[-1]["sequence"])
    assert "FAILED sample" in str(last)
    tools = {t["function"]["name"] for t in requests[-1][0]["tools"]}
    assert "test" not in tools and "patch" not in tools
    artifact = next(e for e in last if e["kind"]["type"] == "tool_finished")
    path = f"/v1/artifact?session={s}&sequence={artifact['sequence']}"
    assert http(path, who=sam)["kind"] == artifact["kind"]
    # A provider asking for the absent runner cannot borrow the owner's grants.
    replies.put(("test", dict(argv=["/usr/bin/python3", "-BS", "-m", "unittest"])))
    submit(sam, s)
    last = collect(sam, s, last[-1]["sequence"])
    assert last[-1]["kind"]["reason"] == "failed"
    assert all(e["kind"]["type"] != "action" for e in last)
    conn, stream = events(sam, s, last[-1]["sequence"])
    assert b"ready" in stream.readline()
    admin("revoke", "sam", "lab", "alpha", "read")
    assert not stream.read().strip()
    conn.close()
    events(sam, s, status=403)
    http(path, who=sam, status=403)
    http(f"/v1/events?session={s}&export=true", who=sam, status=403)
    before = len(requests)
    submit(sam, s, status=403)
    assert len(requests) == before
    other = chat(personal, "beta", "fixture")
    replies.put("clean")
    submit(personal, other)
    collect(personal, other)
    assert "deliberate marker" not in str(requests[-1])
    waiting = threading.Event()
    replies.put(waiting)
    submit(ari, s)
    assert waiting.wait(4)
    admin("revoke", "ari", "lab", "alpha", "read")
    assert closed.get(timeout=3) == b""
    events(ari, s, status=403)
    admin("grant", "ari", "lab", "alpha", "read")
    assert collect(ari, s, last[-1]["sequence"])[-1]["kind"]["reason"] == "cancelled"
    print("PASS  section limits, per-user key, quota, sharing, source revocation and live cancellation", flush=True)


def propose(who, worker="alpha", tool=None, profile="fixture", **options):
    s = chat(who, worker, profile)
    replies.put(tool or ("patch", dict(path="example", before="original", after="changed")))
    command(who, "submit", session=s, request=str(uuid.uuid4()), text="investigate", **options)
    found = collect(who, s, stop="approval")
    assert found[-1]["action"]["tool"] == (tool[0] if tool else "patch")
    return found[-1]


def decide(who, approval, ok=True, status=200):
    command(who, "decide", session=approval["session"], run=approval["run"],
            call=approval["call"], approve=ok, status=status)


def consent(approve):
    content = subprocess.check_output(as_uid(1000) + [WORKER_BIN, "shared", "consent", root / "beta"],
                                      input=b"YES\n" if approve else b"N\n")
    assert b"original" in content and b"changed" in content


def effects(personal):
    src = root / "alpha-src/example"
    a = propose(ari)
    decide(sam, a, status=403)
    decide(second, a, False)
    decide(ari, a, status=403)
    assert collect(ari, a["session"])[-1]["kind"]["reason"] == "paused"
    assert src.read_text() == "original\n"
    a = propose(ari)
    src.write_text("competing edit\n")
    decide(second, a)
    assert collect(ari, a["session"])[-1]["kind"]["reason"] == "paused"
    assert src.read_text() == "competing edit\n"
    src.write_text("original\n")
    a = propose(ari)
    replies.put("updated")
    decide(second, a)
    assert collect(ari, a["session"])[-1]["kind"]["reason"] == "complete"
    decide(ari, a, status=403)
    assert src.read_text() == "changed\n"
    if not SEPARATE:
        print("PASS  stale revision and one-use patch (independent consent tested under separate Linux users)", flush=True)
        return
    a = propose(personal, "beta")
    decide(personal, a)
    sock = root / "beta/consent.sock"
    until(sock.exists)
    assert sock.stat().st_mode & 0o777 == 0o600
    consent(False)
    assert collect(personal, a["session"])[-1]["kind"]["reason"] == "paused"
    a = propose(personal, "beta", profile="short")
    decide(personal, a)
    until(sock.exists)
    until(lambda: not sock.exists())
    # Closing the consent socket precedes the gateway's final journal write.
    # Wait for that turn to finish before opening another session.
    assert collect(personal, a["session"])[-1]["kind"]["reason"] != "complete"
    assert (root / "beta-src/example").read_text() == "original\n"
    print("PASS  stale revisions, one-use patch, local veto and unattended confirmation expiry", flush=True)


def interrupt(personal, profile="fixture"):
    global server
    before = len(requests)
    stale = propose(personal, "beta", profile=profile)
    action = propose(personal, "beta", profile=profile)
    decide(personal, action)
    sock = root / "beta/consent.sock"
    until(sock.exists)
    # Freeze the gateway before the worker commits, then lose its result.
    server.send_signal(signal.SIGSTOP)
    consent(True)
    done = root / "beta/journal" / (action["call"] + ".done")
    until(done.exists)
    assert (root / "beta-src/example").read_text() == "changed\n"
    server.kill()
    server.wait()
    try:
        discover(ari)
        raise AssertionError("gateway still available")
    except OSError:
        pass
    standalone = root / "standalone"
    local = subprocess.run([BIN, "gateway", root / "beta-src", standalone],
                           input=b'{"version":1,"body":{"op":"open","session":"new","after":0}}\n',
                           stdout=subprocess.PIPE, check=True)
    assert action["session"].encode() not in local.stdout and b'"ready"' in local.stdout
    assert not (standalone / "shared.sqlite3").exists()
    server = start()
    until(lambda: online(personal, "beta") and online(ari))
    decide(personal, stale, status=403)
    until(lambda: action["call"] + " beta applied" in admin("outcomes"))
    assert collect(personal, action["session"])[-1]["kind"]["reason"] == "interrupted"
    assert not sock.exists()
    assert len(list((root / "beta/journal").glob("*.done"))) == 1
    assert len(requests) == before + 2
    assert admin("outcomes").count(action["call"] + " beta applied") == 1
    print("PASS  lost gateway, standalone isolation, stale approval and reconciliation after a write", flush=True)


def commands():
    marker = root / "alpha-src/command-log"
    tool = ("shell", dict(script="echo first >> command-log; printf 'command result'"))
    def grant(mode):
        admin("grant", "ari", "lab", "alpha", mode + "-host:fixture")

    assert "shell" not in discover(ari)["workers"][0]["tools"]
    grant("ask")
    assert "shell" in discover(ari)["workers"][0]["tools"]
    assert "shell" not in discover(sam)["workers"][0]["tools"]
    s = chat(sam, profile="fixture")
    replies.put(tool)
    submit(sam, s)
    assert collect(sam, s)[-1]["kind"]["reason"] == "failed"
    assert "shell" not in {t["function"]["name"] for t in requests[-1][0]["tools"]}
    a = propose(ari, tool=tool)
    assert a["review"]["policy"] == "command-ask"
    decide(ari, a, False)
    assert collect(ari, a["session"])[-1]["kind"]["reason"] == "paused"
    assert not marker.exists()

    grant("task")
    a = propose(ari, tool=tool)
    assert a["review"]["policy"] == "command-task"
    replies.put(("shell", dict(script="echo second >> command-log")))
    replies.put("finished task")
    decide(ari, a)
    first = collect(ari, a["session"])
    assert first[-1]["kind"]["reason"] == "complete", first
    assert "command result" in str(first)
    assert marker.read_text() == "first\nsecond\n"
    replies.put(tool)
    submit(ari, a["session"])
    again = collect(ari, a["session"], first[-1]["sequence"], stop="approval")[-1]
    assert again["run"] != a["run"]
    decide(ari, again, False)
    collect(ari, a["session"], first[-1]["sequence"])

    grant("unattended")
    s = chat(ari, profile="fixture")
    replies.put(tool)
    replies.put("unattended complete")
    submit(ari, s)
    assert collect(ari, s)[-1]["kind"]["reason"] == "complete"
    assert marker.read_text() == "first\nsecond\nfirst\n"
    with sqlite3.connect(gateway / "shared.sqlite3") as db:
        automatic = db.execute("SELECT policy FROM approvals WHERE tool='shell' AND decision='approved' AND policy LIKE '%-automatic'").fetchall()
        assert len(automatic) == 2, automatic

    # Revocation while a child is running cancels its lease and descendants.
    s = chat(ari, profile="fixture")
    replies.put(("shell", dict(script="echo started >> command-log; sleep 3; echo too-late >> command-log")))
    submit(ari, s)
    until(lambda: "started" in marker.read_text())
    admin("revoke", "ari", "lab", "alpha", "unattended-host:fixture")
    assert collect(ari, s)[-1]["kind"]["reason"] != "complete"
    assert "shell" not in discover(ari)["workers"][0]["tools"]
    time.sleep(3.1)
    assert "too-late" not in marker.read_text()
    marker.unlink()
    print("PASS  host commands, account scopes, single and per-task approvals, unattended audit and live revocation", flush=True)


def runner():
    global server
    alpha = discover(ari)["workers"][0]
    if "test" not in alpha["tools"]:
        assert not os.getenv("SYMBIOTE_REQUIRE_SANDBOX"), "test sandbox missing"
        print("SKIP  isolated command unavailable on this worker", flush=True)
        return
    fixture = root / "alpha-src/test_example.py"
    fixture.write_text("import unittest\nclass Example(unittest.TestCase):\n def test_it(self): pass\n")
    service_files(fixture.parent, 1000)
    tool = ("test", dict(argv=["/usr/bin/python3", "-BS", "-m", "unittest"]))
    a = propose(ari, tool=tool)
    replies.put("passed")
    decide(second, a)
    result = collect(ari, a["session"])
    assert "exit status: 0" in str(result), result
    fixture.write_text("import time\ntime.sleep(15)\n")
    a = propose(ari, tool=tool)
    decide(ari, a)
    marker = root / "alpha/journal" / a["call"]
    until(marker.exists)
    time.sleep(0.35)
    done = marker.with_suffix(".done")
    assert not done.exists()
    start_time = time.monotonic()
    server.send_signal(signal.SIGSTOP)
    until(done.exists, seconds=3)
    delay = time.monotonic() - start_time
    assert "cancelled" in done.read_text() and delay < 2.0, delay
    server.kill()
    server.wait()
    server = start()
    until(lambda: online(ari))
    assert collect(ari, a["session"])[-1]["kind"]["reason"] == "interrupted"
    print(f"PASS  approved Linux test and cancellation {delay:.3f} s after heartbeat loss (2 s lease)", flush=True)


def rotate():
    node = root / "alpha"
    new = root / "rotation"
    pin = admin("identity", "alpha", directory=new)
    public = root / "new.pem"
    shutil.copy(new / "identity.pem", public)
    public.chmod(0o644)
    invitation = admin("rotate", "alpha", public, pin)
    until(lambda: not online(ari))
    # The old key may no longer complete a TLS exchange.
    tls = ssl.create_default_context(cafile=str(gateway / "identity.pem"))
    tls.load_cert_chain(node / "identity.pem", node / "identity.key")
    try:
        with tls.wrap_socket(socket.create_connection((IP, ws), 2), server_hostname=IP) as sock:
            sock.sendall(b"GET /worker HTTP/1.1\r\nHost: test\r\n\r\n")
            assert not sock.recv(1)
    except (ssl.SSLError, ConnectionResetError):
        pass
    for ext in ["key", "pem"]:
        shutil.copy(new / ("identity." + ext), node / ("identity." + ext))
    private(node / "invite", invitation)
    service_files(node, 1000)
    until(lambda: online(ari) and not (node / "invite").exists())
    print("PASS  live worker key rotation and rejection of old identity", flush=True)


def revoke(personal):
    admin("revoke-client", second["client"])
    discover(second, status=401)
    assert online(ari)
    if SEPARATE:
        a = propose(personal, "beta", ("patch", dict(path="example", before="changed", after="again")))
        decide(personal, a)
        sock = root / "beta/consent.sock"
        until(sock.exists)
    admin("unpair", "beta")
    if SEPARATE:
        until(lambda: not sock.exists(), seconds=1.5)
        assert (root / "beta-src/example").read_text() == "changed\n"
    until(lambda: not online(personal, "beta"))
    pending = auth("begin", user="ari")
    invitation = admin("recover", "ari")
    auth("finish", id=pending["id"], credential=ari_key.credential(pending, False), status=401)
    discover(ari, status=401)
    discover(personal, status=401)
    auth("preview", browser, code="invalid", status=401)
    cookie = login("ari", Authenticator(), invitation)
    assert online(pair(cookie))
    assert online(sam)
    with sqlite3.connect(gateway / "shared.sqlite3") as db:
        assert not db.execute("SELECT 1 FROM approvals WHERE decision='pending'").fetchall()
    print("PASS  individual client revocation, worker unpairing and account recovery", flush=True)


def run():
    personal = setup()
    if SEPARATE and os.getenv("SYMBIOTE_TEST_PROVIDER") == "1":
        import check_phase7
        check_phase7.enrollment(sys.modules[__name__], personal)
        if SPLIT:
            return
    if os.getenv("SYMBIOTE_WEB"):
        import check_web
        return check_web.run(sys.modules[__name__])
    s = chat(ari)
    request = str(uuid.uuid4())
    submit(ari, s, request=request)
    assert submit(second, s, request=request)["type"] == "duplicate"
    result = collect(second, s)
    assert "FAILED sample" in "".join(e["kind"].get("text", "") for e in result)
    assert collect(ari, s, 2) == result[2:]
    events(sam, s, status=403)
    events(personal, s, status=403)
    print("PASS  remote reads, private history and exact SSE replay", flush=True)

    terminal()
    if SEPARATE:
        import check_phase6
        check_phase6.prompts(sys.modules[__name__])
        check_phase6.phones(sys.modules[__name__])
        check_phase6.terminals(sys.modules[__name__])
    commands()
    permissions(personal)
    effects(personal)
    if SEPARATE:
        interrupt(personal)
    runner()
    rotate()
    revoke(personal)

if __name__ == "__main__":
    if FIXTURE_ONLY:
        with ThreadingHTTPServer(("127.0.0.1", int(sys.argv[2])), Provider) as model:
            print("Synthetic test provider on loopback port", model.server_port, flush=True)
            model.serve_forever()
        sys.exit(0)
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        if SEPARATE:
            root.chmod(0o711)
        gateway = root / "gateway"
        procs, requests = [], []
        replies, closed = queue.Queue(), queue.Queue()
        provider = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
        threading.Thread(target=provider.serve_forever, daemon=True).start()
        try:
            run()
        finally:
            for p in procs:
                if p.poll() is None:
                    p.kill()
                p.wait()
            provider.shutdown()
            provider.server_close()
