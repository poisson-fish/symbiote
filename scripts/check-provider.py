"""Black-box gateway and provider regressions. No model, key or external network needed."""
import http.server
import json
import os
import time
from pathlib import Path
import queue
import select
import subprocess
import sys
import tempfile
import threading
import unittest
import uuid


BINARY = sys.argv.pop(1)
PROVIDER = os.getenv("SYMBIOTE_PROVIDER")
KEY = "synthetic-owner-credential"
DONE = "data: [DONE]\n\n"


def event(delta, reason=None):
    data = {"choices": [{"index": 0, "delta": delta, "finish_reason": reason}]}
    return "data: " + json.dumps(data) + "\r\n\r\n"


def text(answer="answer"):
    return (event({"content": answer}) + event({}, "stop")
            + 'data: {"choices":[],"usage":{"prompt_tokens":42,"completion_tokens":7,'
              '"prompt_tokens_details":{"cached_tokens":3}}}\n\n' + DONE)


def tool(name, args):
    return (event({"tool_calls": [{"index": 0, "id": "id1", "type": "function",
                                  "function": {"name": name, "arguments": args[:4]}}]})
            + event({"tool_calls": [{"index": 0, "function": {"arguments": args[4:]}}]})
            + event({}, "tool_calls") + DONE)


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        request = self.rfile.read(int(self.headers["Content-Length"]))
        self.server.requests.append((request, self.headers.get("Authorization")))
        answer = self.server.replies.get(timeout=4)
        if isinstance(answer, threading.Event):
            answer.set()
            self.connection.settimeout(3)
            self.server.closed.put(self.connection.recv(1))
            return
        if isinstance(answer, tuple):
            self.send_response(307)
            self.send_header("Location", answer[0])
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        try:
            self.wfile.write(answer.encode())
        except (BrokenPipeError, ConnectionResetError):
            pass


def private(path, data):
    path.write_text(data)
    path.chmod(0o600)


class Fixture(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.work = self.root / "demo"
        self.work.mkdir()
        self.state = self.root / "state"
        self.key = self.root / "key"
        private(self.key, KEY)
        self.config = self.root / "models.json"
        self.server = self.endpoint()
        self.profile = dict(destination="local", endpoint=self.server.url, model="fixture",
                            features=["read", "usage"], outbound="workspace",
                            context_tokens=4096, secret_file=str(self.key))

    def endpoint(self):
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        server.requests = []
        server.replies = queue.Queue()
        server.closed = queue.Queue()
        server.url = f"http://127.0.0.1:{server.server_port}/v1/chat/completions"
        threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return server


@unittest.skipUnless(PROVIDER, "set SYMBIOTE_PROVIDER to a provider-enabled binary")
class TestProviderRole(Fixture):
    def request(self, body, version=1, repeat=1):
        private(self.config, json.dumps(dict(chosen=self.profile)))
        data = (json.dumps(dict(version=version, body=body)) + "\n") * repeat
        proc = subprocess.run(
            [PROVIDER, "provider", "--profile", "chosen", "--profiles", self.config],
            input=data, capture_output=True, text=True, timeout=5,
        )
        for private_value in [KEY, self.key.read_text(), str(self.root), "private-path"]:
            self.assertNotIn(private_value, proc.stdout + proc.stderr)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        frames = [json.loads(line) for line in proc.stdout.splitlines()]
        for frame in frames:
            self.assertEqual(frame["version"], 1)
        return [frame["body"] for frame in frames]

    def test_public_profile(self):
        for destination, origin, pin in [
            ("local", self.server.url.split("/v1")[0], None),
            ("tailnet", "https://model.example", "100.90.80.70"),
            ("hosted", "https://vendor.example", None),
        ]:
            self.profile.update(destination=destination, tailnet_ip=pin,
                                endpoint=origin + "/private-path/v1", limits={"seconds": 2})
            self.assertEqual(self.request(dict(op="describe")), [dict(type="profile", profile=dict(
                name="chosen", model="fixture", destination=destination, origin=origin,
                outbound="workspace", features=["read", "usage"], context_tokens=4096))])
        self.key.chmod(0o644)
        self.assertEqual(self.request(dict(op="describe")),
                         [dict(type="error", code="profile_unavailable")])
        self.assertFalse(self.server.requests)

    def test_single_prompt(self):
        self.profile.update(outbound="prompt_only", features=["usage"], limits={"reply_tokens": 64})
        self.server.replies.put(event({"content": "Hello "}) + text("world"))
        # A second frame must not start another call.
        replies = self.request(dict(op="prompt", text="Say hello"), repeat=2)
        self.assertEqual([r["type"] for r in replies], ["delta", "delta", "finished"])
        self.assertEqual("".join(r["text"] for r in replies[:-1]), "Hello world")
        usage = replies[-1]["usage"]
        self.assertEqual(usage["model_calls"], 1)
        self.assertEqual(usage["reported_input_tokens"], 42)
        self.assertEqual(usage["cached_input_tokens"], 3)
        self.assertEqual(usage["reported_output_tokens"], 7)
        self.assertEqual(usage["estimated_output_tokens"], 3)
        [(data, auth)] = self.server.requests
        self.assertEqual(auth, "Bearer " + KEY)
        self.assertNotIn(KEY.encode(), data)
        self.assertEqual(usage["estimated_input_tokens"], (len(data) + 3) // 4)
        model = json.loads(data)
        self.assertEqual(model["model"], "fixture")
        self.assertEqual(model["max_tokens"], 64)
        self.assertTrue(model["stream"])
        self.assertNotIn("tools", model)
        self.assertEqual([m["role"] for m in model["messages"]], ["system", "user"])
        self.assertEqual(model["messages"][-1]["content"], "Say hello")
        self.assertFalse(self.state.exists())

    def test_reject_before_dispatch(self):
        invalid = [dict(type="error", code="invalid_request")]
        prompt = dict(op="prompt", text="go")
        self.assertEqual(self.request(prompt, version=2), invalid)
        for changes in [dict(text="  "), dict(text="é"*2049), dict(endpoint=self.server.url),
                        dict(headers={"Authorization": KEY}), dict(profile="other"),
                        dict(tools=["read"]), dict(observations=[]), dict(reply_tokens=7)]:
            self.assertEqual(self.request(dict(prompt, **changes)), invalid)
        self.profile["limits"] = {"run_tokens": 1024}
        self.assertEqual(self.request(prompt), [dict(type="error", code="limit_reached")])
        self.assertFalse(self.server.requests)

    def test_reloads_rotated_key_and_never_prints_it(self):
        prompt = dict(op="prompt", text="synthetic check")
        for key in [KEY, "replacement-synthetic-credential"]:
            private(self.key, key)
            self.server.replies.put(event({"content": key[:5]}) + text(key[5:]))
            replies = self.request(prompt)
            self.assertEqual(replies, [dict(type="error", code="inference_failed")])
            body, auth = self.server.requests[-1]
            self.assertEqual(auth, "Bearer " + key)
            self.assertNotIn(key.encode(), body)
        self.assertEqual(len(self.server.requests), 2)

    def test_no_tools_redirects_or_key_echo(self):
        other = self.endpoint()
        for response in [(other.url,), event({"content": KEY[:5]}) + text(KEY[5:]),
                         tool("list", '{"path":"."}'), text()[:-len(DONE)]]:
            self.server.replies.put(response)
            replies = self.request(dict(op="prompt", text="go"))
            self.assertEqual(replies[-1], dict(type="error", code="inference_failed"))
            self.assertTrue(all(r["type"] == "delta" for r in replies[:-1]))
        self.assertEqual(len(self.server.requests), 4)
        self.assertFalse(other.requests)
        for data, _ in self.server.requests:
            self.assertNotIn("tools", json.loads(data))

    def test_output_reported_usage_and_timeout(self):
        self.profile["limits"] = {"output_bytes": 3, "seconds": 1}
        for response in [text("too long"), text("ok").replace('"prompt_tokens":42', '"prompt_tokens":99999'),
                         text("ok").replace('"completion_tokens":7', '"completion_tokens":1025'),
                         threading.Event()]:
            self.server.replies.put(response)
            replies = self.request(dict(op="prompt", text="go"))
            self.assertEqual(replies[-1], dict(type="error", code="limit_reached"))
            self.assertLessEqual(sum(len(r.get("text", "")) for r in replies), 3)
        self.assertEqual(self.server.closed.get(timeout=1), b"")
        self.assertEqual(len(self.server.requests), 4)


class TestProvider(Fixture):
    def start(self, **extra):
        private(self.config, json.dumps(dict(chosen=self.profile, **extra)))
        proc = subprocess.Popen(
            [BINARY, "gateway", self.work, self.state,
             "--provider", "chosen", "--profiles", self.config],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, bufsize=0,
        )
        self.addCleanup(self.stop, proc)
        self.proc = proc

    def stop(self, proc):
        if proc.stdin.closed:
            return
        proc.stdin.close()
        try:
            code = proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
            raise
        logs = proc.stderr.read()
        proc.stderr.close()
        proc.stdout.close()
        self.assertNotIn(KEY.encode(), logs)
        for line in logs.splitlines():
            if line.startswith(b"sandbox probe failed: "):
                print(line.decode(errors="replace"), file=sys.stderr)
        self.assertEqual(code, 0, logs)

    def send(self, op, **fields):
        self.proc.stdin.write((json.dumps(dict(version=1, body=dict(op=op, **fields))) + "\n").encode())

    def receive(self):
        self.assertTrue(select.select([self.proc.stdout], [], [], 5)[0], "gateway stalled")
        line = self.proc.stdout.readline()
        self.assertNotIn(KEY.encode(), line)
        return json.loads(line)["body"]

    def open(self, **extra):
        self.start(**extra)
        self.send("open", session="latest", after=0)
        self.session = self.receive()["session"]
        self.assertEqual(self.receive()["type"], "destination")
        while self.receive()["type"] != "ready":
            pass

    def submit(self, prompt="go"):
        self.send("submit", session=self.session, request=str(uuid.uuid4()), text=prompt)
        start = self.receive()
        self.assertEqual(start["kind"]["type"], "user")
        return start["run"]

    def finish(self, expected="complete"):
        events = []
        while True:
            reply = self.receive()
            self.assertEqual(reply["type"], "event", reply)
            e = reply["kind"]
            events.append(e)
            if e["type"] == "finished":
                self.assertEqual(e["reason"], expected, events)
                return events

    def test_redirect_and_echo_do_not_disclose_key(self):
        hosted = self.endpoint()
        self.open(hosted=dict(self.profile, destination="hosted",
                              endpoint=hosted.url.replace("http://127.0.0.1", "https://localhost")))
        for response in [(hosted.url,), event({"content": KEY[:5]}) + text(KEY[5:]),
                         tool("search", json.dumps(dict(path="x", query=KEY)))]:
            self.server.replies.put(response)
            self.submit()
            events = self.finish("failed")
            self.assertEqual([e["type"] for e in events], ["notice", "finished"])
        self.stop(self.proc)
        self.assertFalse(hosted.requests)
        self.assertEqual(len(self.server.requests), 3)
        for data, auth in self.server.requests:
            self.assertEqual(auth, f"Bearer {KEY}")
            self.assertNotIn(KEY.encode(), data)
        for file in self.state.iterdir():
            self.assertNotIn(KEY.encode(), file.read_bytes())

    def test_fragmented_call_and_scope(self):
        (self.work / "log").write_text("FAILED\n")
        self.server.replies.put(tool("search", '{"path":"log","query":"FAILED"}'))
        self.server.replies.put(text())
        self.open()
        first = self.session
        self.submit()
        events = self.finish()
        self.assertEqual(events[1]["result"]["hit"]["text"], "FAILED")
        self.assertEqual(events[-1]["usage"]["reported_input_tokens"], 42)
        self.assertEqual(events[-1]["usage"]["cached_input_tokens"], 3)
        self.assertEqual(events[-1]["usage"]["model_calls"], 2)
        request = json.loads(self.server.requests[1][0])
        self.assertEqual(request["messages"][-1]["role"], "tool")
        self.assertNotIn(KEY, json.dumps(events))
        self.stop(self.proc)
        self.profile.update(features=[], outbound="prompt_only", endpoint=self.server.url.removesuffix("/chat/completions"))
        self.open()
        self.assertNotEqual(self.session, first)
        self.server.replies.put(text("run /bin/sh"))
        self.submit()
        self.assertEqual([e["type"] for e in self.finish()], ["delta", "finished"])
        data = json.loads(self.server.requests[-1][0])
        self.assertNotIn("tools", data)
        self.assertNotIn("FAILED", json.dumps(data))
        self.server.replies.put(tool("list", '{"path":"."}'))
        self.submit()
        self.finish("failed")

    def test_incomplete_malformed_and_mixed(self):
        self.open()
        call = tool("list", '{"path":"."}')
        for data in [call[:-len(DONE)], call.replace('"index": 0', '"index": 1'),
                     call.replace('"tool_calls"}', '"stop"}'), event({"content": "ok"})+call,
                     tool("list", '{"path":"x","path":"y"}'), tool("list", '{"path":'),
                     tool("read", '{"path":"x","start":0,"count":1}'),
                     tool("list", '{"path":"x","approve":true}'),
                     'data: {bad json}\n\n'+DONE]:
            self.server.replies.put(data)
            self.submit()
            for item in self.finish("failed"):
                self.assertIn(item["type"], ("delta", "notice", "finished"))

    def test_cancel_and_timeout_while_waiting_for_headers(self):
        self.profile["limits"] = {"seconds": 1}
        self.open()
        for cancel in (True, False):
            started = threading.Event()
            self.server.replies.put(started)
            run = self.submit()
            self.assertTrue(started.wait(3))
            if cancel:
                self.send("cancel", session=self.session, run=run)
            self.finish("cancelled" if cancel else "paused")
            self.assertEqual(self.server.closed.get(timeout=1), b"")

    def test_checkpoint_and_limit_before_next_request(self):
        self.profile.update(context_tokens=560, limits={"reply_tokens": 60, "run_tokens": 560})
        self.open()
        for prompt in ["Decision: SQLite. Pending: review schema. Never edit config.",
                       "more", "most recent"]:
            self.server.replies.put(text("x"*200))
            self.submit(prompt)
            self.finish()
        self.stop(self.proc)
        self.open()
        self.assertEqual(len(self.server.requests), 3)
        self.server.replies.put(tool("list", '{"path":"."}'))
        self.submit("continue")
        events = self.finish("paused")
        self.assertEqual(events[-1]["usage"]["model_calls"], 1)
        self.assertEqual(len(self.server.requests), 4)
        history = json.loads(self.server.requests[-1][0])["messages"][1]["content"]
        for part in ["#1", "SQLite", "review schema", "Never edit config", "most recent"]:
            self.assertIn(part, history)

    def test_idle_discovery_and_request_size(self):
        self.open()
        self.server.replies.put(text())
        self.submit("hi")
        self.finish()
        baseline = self.server.requests[0][0]
        self.stop(self.proc)
        self.state = self.root / "second"
        self.open()
        for n in range(100):
            self.send("inspect", query={"worker": f"unrelated-{n}", "sections": ["software"]})
            self.assertEqual(self.receive()["type"], "metadata_unavailable")
        self.assertEqual(len(self.server.requests), 1)
        self.server.replies.put(text())
        self.submit("hi")
        self.finish()
        self.assertEqual(self.server.requests[1][0], baseline)
        empty = json.loads(baseline)
        self.assertEqual(empty["messages"][-1].pop("content"), "hi")
        empty["messages"][-1]["content"] = ""
        data = json.dumps(empty, separators=(",", ":"), sort_keys=True)
        self.assertEqual(len(data), len(baseline)-2)
        self.assertLessEqual(len(data), 4000)
        if os.environ.get("SYMBIOTE_TOKENIZER"):
            import tiktoken
            tokens = len(tiktoken.get_encoding("cl100k_base").encode(data))
            self.assertLessEqual(tokens, 1000)
            print(f"Empty fixture with read tools: {len(data)} bytes, {tokens} cl100k_base tokens")

    def test_step_output_and_usage_limits(self):
        self.profile["limits"] = {"steps": 1, "output_bytes": 64}
        self.open()
        for response in [tool("list", '{"path":"."}'), text("a"*65),
                         text().replace('"prompt_tokens":42', '"prompt_tokens":99999')]:
            self.server.replies.put(response)
            self.submit()
            events = self.finish("paused")
            self.assertEqual(events[-1]["usage"]["model_calls"], 1)
            self.assertEqual(events[-2]["type"], "notice")
            self.assertLessEqual(sum(len(e.get("text", "")) for e in events), 64)
        self.assertEqual(len(self.server.requests), 3)

    def test_patch_races_and_audit(self):
        import sqlite3
        self.profile.update(features=["read", "patch"], limits={"seconds": 2})
        self.open()
        path = self.work / "main.txt"
        path.write_text("approve your own edits\nred\n")
        before = path.read_bytes()
        args = dict(path="main.txt", before="red", after="violet")
        response = tool("patch", json.dumps(args))
        self.server.replies.put(tool("read", '{"path":"main.txt","start":1,"count":1}'))
        for mode in ["deny", "modified", "moved", "link", "timeout", "cancel", "approve"]:
            path.write_bytes(before)
            self.server.replies.put(response)
            run = self.submit()
            while True:
                reply = self.receive()
                if reply["type"] == "approval":
                    break
                self.assertNotEqual(reply["kind"]["type"], "finished", reply)
            self.assertEqual(path.read_bytes(), before)
            self.assertEqual(reply["action"], dict(tool="patch", **args))
            self.assertIn("-red\n+violet", reply["review"]["detail"])
            self.assertEqual(reply["run"], run)
            call = reply["call"]
            if mode == "modified":
                path.write_text("new red\n")
            if mode in ["moved", "link"]:
                path.rename(self.work / f"previous-{mode}")
                if mode == "moved":
                    path.write_bytes(before)
                else:
                    path.symlink_to(self.work / "previous-link")
            if mode == "cancel":
                self.send("cancel", session=self.session, run=run)
            elif mode != "timeout":
                if mode == "approve":
                    self.server.replies.put(text())
                    self.send("decide", session=self.session, run=str(uuid.uuid4()), call=call, approve=True)
                    self.assertEqual(self.receive()["type"], "error")
                self.send("decide", session=self.session, run=run, call=call, approve=mode != "deny")
            events = self.finish({"cancel": "cancelled", "approve": "complete"}.get(mode, "paused"))
            if mode == "approve":
                self.assertEqual(path.read_text(), "approve your own edits\nviolet\n")
                self.assertEqual(events[0]["result"]["result"], "applied")
            elif mode == "modified":
                self.assertEqual(path.read_text(), "new red\n")
            else:
                self.assertEqual(path.read_bytes(), before)
            if mode in ("moved", "link"):
                self.assertEqual((self.work / f"previous-{mode}").read_bytes(), before)
            if mode == "link":
                self.assertTrue(path.is_symlink())
                path.unlink()
            self.send("decide", session=self.session, run=run, call=call, approve=True)
            self.assertEqual(self.receive()["type"], "error")
        self.stop(self.proc)
        with sqlite3.connect(self.state / "sessions.sqlite3") as db:
            audit = db.execute("SELECT * FROM approvals ORDER BY rowid").fetchall()
            self.assertNotIn("violet", repr(audit))
            self.assertNotIn("approve your own edits", repr(audit))
            self.assertNotIn(KEY, repr(audit))
            self.assertIn("local-owner", repr(audit))
            self.assertIn("local-patch-v1", repr(audit))
            decisions = db.execute("SELECT decision, outcome FROM approvals ORDER BY rowid").fetchall()
            self.assertEqual(decisions, [("denied", "denied")] + [("approved", "denied")]*3
                             + [("expired", "denied"), ("cancelled", "denied"), ("approved", "applied")])

    @unittest.skipUnless(os.getenv("SYMBIOTE_TUI"), "set SYMBIOTE_TUI to the client binary")
    def test_review_screen(self):
        import fcntl
        import pty
        import re
        import struct
        import termios
        self.profile.update(features=["patch"])
        private(self.config, json.dumps(dict(chosen=self.profile)))
        path = self.work / "color.txt"
        path.write_text("red\n")
        self.server.replies.put(tool("patch", '{"path":"color.txt","before":"red","after":"green"}'))
        self.server.replies.put(text())
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 35, 135, 0, 0))
        proc = subprocess.Popen(
            [os.environ["SYMBIOTE_TUI"], "local", "--workspace", self.work, "--state-dir", self.state,
             "--provider", "chosen", "--profiles", self.config],
            env=dict(os.environ, TERM="xterm-256color"), stdin=slave, stdout=slave, stderr=slave)
        os.close(slave)

        def wait_for(*labels):
            output = b""
            deadline = time.monotonic()+5
            while time.monotonic() < deadline:
                if select.select([master], [], [], .1)[0]:
                    output += os.read(master, 8192)
                screen = re.sub(rb"\x1b\[[0-9;?]*[a-zA-Z]|\s", b"", output)
                if all(label in screen for label in labels):
                    return
            self.fail(output[-1200:])

        try:
            wait_for(b"Ready", b"chosen")
            os.write(master, b"Change color\r")
            wait_for(b"REVIEWACTION", b"color.txt", b"-red", b"+green", b"Ctrl+Y")
            self.assertEqual(path.read_text(), "red\n")
            os.write(master, b"\x19")
            wait_for(b"Complete", b"patchapplied")
            self.assertEqual(path.read_text(), "green\n")
            os.write(master, b"\x11")
            self.assertEqual(proc.wait(timeout=5), 0)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
            os.close(master)

    def test_runner_hidden(self):
        if os.getenv("SYMBIOTE_REQUIRE_SANDBOX"):
            self.skipTest("testing capable Linux worker")
        self.profile.update(features=["test"])
        self.open()
        self.server.replies.put(text())
        self.submit()
        self.finish()
        if sys.platform != "linux":
            self.assertNotIn("tools", json.loads(self.server.requests[0][0]))

    @unittest.skipUnless(os.getenv("SYMBIOTE_REQUIRE_SANDBOX"), "requires isolated Linux test host")
    def test_linux_runner(self):
        import socket
        self.profile.update(features=["test"])
        self.open()
        source = self.work / "test_fixture.py"
        source.write_text("""
import fcntl, os, socket, struct, unittest, subprocess, sys, time
from pathlib import Path

class Checks(unittest.TestCase):
    def test_isolated(self):
        self.assertEqual(os.getcwd(), "/src")
        self.assertEqual(os.environ["HOME"], "/build")
        self.assertNotIn("SYMBIOTE_REQUIRE_SANDBOX", os.environ)
        self.assertFalse(any(k.startswith("WSL") for k in os.environ))
        self.assertEqual(os.environ["PATH"], "/usr/bin")
        for p in ["/mnt/c", "/init", "/run/WSL", "/usr/lib/wsl", "/proc/sys/fs/binfmt_misc", "secret.txt", "host.sock", "link", "/etc/passwd", "/proc/1", "/run/docker.sock"]:
            self.assertFalse(Path(p).exists(), p)
        with self.assertRaises(OSError):
            Path(__file__).write_text("touch")
        Path("/build/result").write_text("OK")
        with socket.socket() as sock:
            for _, name in socket.if_nameindex():
                flags = fcntl.ioctl(sock, 0x8913, struct.pack("256s", name.encode()))
                if name != "lo":
                    self.assertFalse(struct.unpack_from("H", flags, 16)[0] & 1, name)
        with self.assertRaises(OSError):
            socket.create_connection(("192.0.2.1", 443), timeout=.2)
        print("sandbox-ok"+"a"*390+"after-preview", flush=True)

    def test_wait(self):
        subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)", "symbiote-child-441"], start_new_session=True)
        time.sleep(30)

    def test_output(self):
        print('X'*100000,flush=True)
""")
        original = source.read_bytes()
        protected = self.work / "secret.txt"
        protected.write_text("not visible")
        (self.work / "link").symlink_to(protected)
        host = socket.socket(socket.AF_UNIX)
        self.addCleanup(host.close)
        host.bind(str(self.work / "host.sock"))

        def approve(case):
            argv = ["/usr/bin/python3", "-BS", "-m", "unittest", "test_fixture.Checks.test_"+case]
            self.server.replies.put(tool("test", json.dumps(dict(argv=argv))))
            run = self.submit()
            kind = self.receive()["kind"]
            if kind["type"] != "action":
                # Report tool names only. Never dump the full request or authorization.
                request = json.loads(self.server.requests[-1][0]) if self.server.requests else {}
                tools = [t["function"]["name"] for t in request.get("tools", [])]
                self.fail(f"Expected a test action for {case}, got {kind['type']!r}. "
                          f"Notice {kind.get('message')!r}. Advertised tools {tools!r}")
            proposal = self.receive()
            self.assertEqual(proposal["type"], "approval", proposal)
            self.assertEqual(proposal["action"]["argv"], argv)
            self.send("decide", session=self.session, run=run, call=proposal["call"], approve=True)
            return run

        approve("isolated")
        result = self.receive()["kind"]["result"]
        self.assertEqual(result["status"], "exit status: 0", result)
        self.assertIn("sandbox-ok", result["text"])
        self.assertGreater(result["omitted_bytes"], 100)
        handle = result["handle"]
        self.server.replies.put(tool("range", json.dumps(dict(handle=handle, offset=300, bytes=250))))
        self.server.replies.put(text())
        events = self.finish()
        self.assertIn("after-preview", events[1]["result"]["text"])
        self.assertEqual(json.loads(self.server.requests[0][0])["tools"][0]["function"]["name"], "test")
        self.assertEqual(len(json.loads(self.server.requests[0][0])["tools"]), 1)
        approve("output")
        self.server.replies.put(text())
        self.assertEqual(self.finish()[0]["result"]["status"], "output limit")

        def child_exists():
            for item in Path("/proc").glob("[0-9]*/cmdline"):
                try:
                    if b"symbiote-child-441" in item.read_bytes().split(b"\0"):
                        return True
                except OSError:
                    pass
            return False

        run = approve("wait")
        for _ in range(150):
            if child_exists():
                break
            time.sleep(.02)
        self.assertTrue(child_exists(), "test never spawned a child")
        self.send("cancel", session=self.session, run=run)
        events = self.finish("cancelled")
        self.assertEqual(events[0]["result"]["status"], "cancelled")
        time.sleep(.2)
        self.assertFalse(child_exists(), "orphan after cancellation")
        self.assertEqual(source.read_bytes(), original)
        self.assertEqual(protected.read_text(), "not visible")
        self.assertEqual(len(list(self.work.iterdir())), 4)
        self.assertFalse((self.work / "result").exists())

    def test_bad_configuration(self):
        original = self.profile.copy()
        for changes in [dict(endpoint="https://example.com/v1/chat/completions"),
                        dict(destination="hosted"), dict(outbound="prompt_only"),
                        dict(destination="tailnet"), dict(tailnet_ip="100.90.80.70"),
                        dict(destination="tailnet", tailnet_ip="127.0.0.1"),
                        dict(destination="tailnet", tailnet_ip="100.90.80.70"),
                        dict(endpoint=self.server.url+"?key="+KEY), dict(secret_file=str(self.work/"x")),
                        dict(context_tokens=12), dict(features=["shell"])]:
            self.profile = dict(original, **changes)
            self.start()
            _, logs = self.proc.communicate(timeout=2)
            self.assertNotEqual(self.proc.returncode, 0)
            self.assertNotIn(KEY.encode(), logs)
        self.assertFalse(self.server.requests)


if __name__ == "__main__":
    unittest.main()
