"""Black-box gateway and provider regressions. No model, key or external network needed."""
from contextlib import closing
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
        self.server.native = (self.path, self.headers.get("x-api-key"), self.headers.get("anthropic-version"))
        answer = self.server.replies.get(timeout=4)
        if callable(answer):
            answer = answer(json.loads(request))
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
        self.assertEqual(model["max_tokens"], 4096 - usage["estimated_input_tokens"])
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
        self.profile["limits"] = {"run_tokens": 2}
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
        for response in [text("x"*16385), text("ok").replace('"prompt_tokens":42', '"prompt_tokens":99999'),
                         text("ok").replace('"completion_tokens":7', '"completion_tokens":4097'),
                         threading.Event()]:
            self.server.replies.put(response)
            replies = self.request(dict(op="prompt", text="go"))
            self.assertEqual(replies[-1], dict(type="error", code="limit_reached"))
            self.assertLessEqual(sum(len(r.get("text", "")) for r in replies), 3)
        self.assertEqual(self.server.closed.get(timeout=1), b"")
        self.assertEqual(len(self.server.requests), 4)


class TestProvider(Fixture):
    def start(self, metadata=None, **extra):
        private(self.config, json.dumps(dict(chosen=self.profile, **extra)))
        proc = subprocess.Popen(
            [BINARY, "gateway", self.work, self.state,
             "--provider", "chosen", "--profiles", self.config,
             *(["--metadata", metadata] if metadata else [])],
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

    def submit(self, prompt="go", **options):
        self.send("submit", session=self.session, request=str(uuid.uuid4()), text=prompt, **options)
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

    def test_native_messages_tool_and_terminal_boundary(self):
        def frame(kind, **fields):
            return f"event: {kind}\ndata: {json.dumps(dict(type=kind, **fields))}\n\n"

        def response(action=False):
            start = frame("message_start", message=dict(role="assistant", usage=dict(
                input_tokens=12, cache_creation_input_tokens=4, cache_read_input_tokens=5)))
            start += frame("content_block_start", index=0, content_block=dict(type="text", text=""))
            start += frame("content_block_delta", index=0,
                           delta=dict(type="text_delta", text="Look." if action else "Finished."))
            start += frame("content_block_stop", index=0)
            if action:
                start += frame("content_block_start", index=1,
                               content_block=dict(type="tool_use", id="toolu_123", name="list", input={}))
                for piece in ('{"pa', 'th":"."}'):
                    start += frame("content_block_delta", index=1,
                                   delta=dict(type="input_json_delta", partial_json=piece))
                start += frame("content_block_stop", index=1)
            return start + frame("message_delta", usage=dict(output_tokens=7),
                                 delta=dict(stop_reason="tool_use" if action else "end_turn"))

        self.profile.update(endpoint=self.server.url.removesuffix("/chat/completions") + "/messages",
                            limits=dict(steps=2))
        stop = frame("message_stop")
        self.server.replies.put(response(True) + stop)
        self.server.replies.put(response() + stop)
        self.open()
        self.submit()
        events = self.finish()
        self.assertEqual(events[-1]["usage"]["reported_input_tokens"], 42)
        self.assertEqual(events[-1]["usage"]["cached_input_tokens"], 10)
        self.assertEqual(self.server.native, ("/v1/messages", KEY, "2023-06-01"))
        self.assertIsNone(self.server.requests[0][1])
        first, last = [json.loads(data) for data, _ in self.server.requests]
        self.assertTrue(first["system"])
        self.assertTrue(first["tool_choice"]["disable_parallel_tool_use"])
        self.assertTrue(first["tools"][0]["input_schema"])
        self.assertNotIn("tools", last)
        action, result = last["messages"][-2:]
        self.assertEqual(action["content"][0]["text"], "Look.")
        self.assertEqual(action["content"][1], dict(type="tool_use", name="list",
                                                    id="toolu_123", input=dict(path=".")))
        self.assertEqual(result["content"][0]["tool_use_id"], "toolu_123")
        self.server.replies.put(response(True))  # EOF after message_delta
        self.submit()
        self.assertFalse(any(e["type"] == "tool" for e in self.finish("failed")))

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
        self.assertEqual(request["messages"][-2]["tool_calls"][0]["id"], "id1")
        self.assertEqual(request["messages"][-1]["tool_call_id"], "id1")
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

    def test_continuations_stay_in_the_originating_inference_turn(self):
        self.profile["features"].append("replay")
        self.open()
        # Two dialects on the compatibility endpoint, both using fragmented
        # arguments. Extra vendor fields must never be forwarded wholesale.
        args = '{"path": "."}'
        private = ["private-signature", "private-thought", "vendor-id", "other-id"]
        self.server.replies.put(event({"content": "Looking."})
            + event({"tool_calls": [{"index": 0, "id": "vendor-id", "type": "function",
                "extra_content": {"google": {"thought_signature": "private-signature"},
                                  "unexpected": "ignored"},
                "function": {"name": "list", "arguments": args[:4]}}]})
            + event({"tool_calls": [{"index": 0, "function": {"arguments": args[4:]}}]})
            + event({}, "tool_calls") + DONE)
        self.server.replies.put(event({"reasoning_content": "private-"})
            + event({"reasoning_content": "thought"})
            + tool("list", args).replace('"id1"', '"other-id"'))
        self.server.replies.put(text("Finished."))
        self.submit()
        events = self.finish()
        self.assertEqual([e["text"] for e in events if e["type"] == "delta"],
                         ["Looking.", "Finished."])
        messages = json.loads(self.server.requests[2][0])["messages"]
        first, result, second, result2 = messages[-4:]
        self.assertEqual(first["content"], "Looking.")
        self.assertEqual(first["tool_calls"][0], {"id": "vendor-id", "type": "function",
            "extra_content": {"google": {"thought_signature": "private-signature"}},
            "function": {"name": "list", "arguments": args}})
        self.assertEqual(result["tool_call_id"], "vendor-id")
        self.assertEqual(second["reasoning_content"], "private-thought")
        self.assertEqual(result2["tool_call_id"], "other-id")
        self.server.replies.put(text("OK"))
        self.submit("Another turn")
        self.finish()
        self.stop(self.proc)
        for value in private:
            self.assertNotIn(value, json.dumps(events))
            self.assertNotIn(value.encode(), self.server.requests[-1][0])
            for path in self.state.iterdir():
                self.assertNotIn(value.encode(), path.read_bytes())

    def test_incomplete_malformed_and_mixed(self):
        self.open()
        call = tool("list", '{"path":"."}')
        for data in [call[:-len(DONE)], call.replace('"index": 0', '"index": 1'),
                     call.replace('"tool_calls"}', '"stop"}'), event({"content": "ok"})+call,
                     tool("list", '{"path":"x","path":"y"}'), tool("list", '{"path":'),
                     tool("list", '{"path":"x","approve":true}'),
                     'data: {bad json}\n\n'+DONE]:
            self.server.replies.put(data)
            self.submit()
            for item in self.finish("failed"):
                self.assertIn(item["type"], ("delta", "notice", "finished"))

    def test_single_argument_correction_after_complete_call(self):
        (self.work / "real.txt").write_text("evidence")
        self.profile.update(context_tokens=16384, features=["read", "replay"])
        self.open()
        invalid = tool("read", '{"path":"never-copy-this","start":0,"count":33}')
        self.server.replies.put(invalid)
        self.server.replies.put(tool("read", '{"path":"real.txt","start":1,"count":1}'))
        self.server.replies.put(text("Done."))
        self.submit()
        events = self.finish()
        self.assertEqual(events[-1]["usage"]["model_calls"], 3)
        self.assertEqual([e["result"]["lines"][0]["text"] for e in events if "result" in e], ["evidence"])
        self.assertNotIn("never-copy-this", json.dumps(events))
        corrected = json.loads(self.server.requests[1][0])
        self.assertIn("count between 1 and 32", corrected["messages"][0]["content"])
        self.assertNotIn("never-copy-this", json.dumps(corrected))
        self.assertNotIn("Invalid read arguments", self.server.requests[2][0].decode())
        self.server.replies.put(invalid)
        self.server.replies.put(invalid)
        self.submit()
        events = self.finish("paused")
        self.assertEqual(events[-1]["usage"]["model_calls"], 2)
        self.assertFalse(any("result" in e for e in events))
        self.server.replies.put(invalid[:-len(DONE)])
        self.submit()
        self.assertEqual(self.finish("failed")[-1]["usage"]["model_calls"], 1)

    def test_read_cycle_requests_one_final_answer(self):
        self.profile.update(context_tokens=32768)
        self.open()
        for path in ["a", "b", "a", "b"]:
            (self.work / path).mkdir(exist_ok=True)
            self.server.replies.put(tool("list", json.dumps(dict(path=path))))
        self.server.replies.put(text("Both empty."))
        self.submit()
        events = self.finish()
        self.assertEqual(events[-1]["usage"]["model_calls"], 5)
        self.assertTrue(any("Repeated reads" in e.get("message", "") for e in events))
        self.assertNotIn("tools", json.loads(self.server.requests[-1][0]))
        self.assertIn("tools", json.loads(self.server.requests[-2][0]))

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

    def test_tool_count_and_terminal_answer_are_separate(self):
        # Deliberately allow enough cumulative context for all replayed results.
        self.profile.update(context_tokens=32768, limits=dict(run_tokens=300000),
                            features=["read", "replay"])
        self.open()
        for i in range(40):
            (self.work / f"dir{i}").mkdir()
        for cap, calls in [(None, 32), (1, 1), (35, 35), (0, 40)]:
            start = len(self.server.requests)
            if cap == 1:
                # A validation correction is a model call but never a worker call.
                self.server.replies.put(tool("read", '{"path":"x","start":0,"count":33}'))
            for i in range(calls):
                self.server.replies.put(tool("list", json.dumps(dict(path=f"dir{i}")))
                                        .replace('"id1"', f'"actual_{i}"'))
            self.server.replies.put(text("Done."))
            self.submit(**({} if cap is None else {"tool_call_limit": cap}))
            events = self.finish()
            requests = [json.loads(raw) for raw, _ in self.server.requests[start:]]
            self.assertEqual(len(requests), calls + 1 + (cap == 1))
            self.assertTrue(all(r.get("tools") for r in requests[:-1]))
            self.assertEqual(bool(requests[-1].get("tools")), cap == 0)
            if cap != 0:
                self.assertIn("No more tools.", requests[-1]["messages"][0]["content"])
            self.assertEqual(sum(e["type"] == "tool_finished" for e in events), calls)
            self.assertEqual(sum(m["role"] == "tool" for m in requests[-1]["messages"]), calls)
            self.assertEqual(events[-1]["usage"]["model_calls"], len(requests))

    def test_leaked_tool_text_never_dispatches_or_completes(self):
        self.profile.update(context_tokens=16384, features=["read", "replay"])
        self.open()
        leaked = ('<atem:function_calls> <atem:invoke name="list">'
                  '<atem:parameter name="path">src/physics</atem:parameter>'
                  '</atem:invoke> </atem:function_calls>')
        listing = tool("list", '{"path":"."}')
        for terminal, extra in [(True, ""), (False, ""), (False, listing)]:
            if terminal:
                self.server.replies.put(listing)
            data = event({"content": "Mapping now." + leaked[:6]})
            data += event({"content": leaked[6:]}) + (extra or (event({}, "stop") + DONE))
            self.server.replies.put(data)
            self.submit(tool_call_limit=1 if terminal else 0)
            events = self.finish("paused")
            self.assertEqual(sum(e["type"] == "tool_started" for e in events), int(terminal))
            self.assertEqual("".join(e["text"] for e in events if e["type"] == "delta"), "Mapping now.")
            notice, = [e["message"] for e in events if e["type"] == "notice"]
            self.assertIn("did not run", notice)
            if terminal:
                self.assertIn("Tool call limit reached", notice)
            elif extra:
                self.assertIn("both a structured tool call and tool markup", notice)
            else:
                self.assertIn("tool_calls or tool_use", notice)
            self.assertEqual(events[-1]["usage"]["model_calls"], 1 + int(terminal))
            self.assertNotIn("atem:", json.dumps(events))
            self.assertNotIn("src/physics", json.dumps(events))
        self.server.replies.put(text(f"Example: `{leaked}`"))
        self.submit()
        examples = self.finish()
        self.assertNotIn("src/physics", self.server.requests[-1][0].decode())
        self.assertIn(leaked, "".join(e["text"] for e in examples if e["type"] == "delta"))

    def test_tool_markup_in_answer_only_reply_does_not_blame_the_parser(self):
        self.profile["limits"] = {"steps": 1}
        self.open()
        self.server.replies.put(text("Progress.<tool_call>hidden-arguments</tool_call>"))
        self.submit()
        events = self.finish("paused")
        self.assertNotIn("tools", json.loads(self.server.requests[-1][0]))
        self.assertEqual([e["type"] for e in events], ["delta", "notice", "finished"])
        self.assertEqual(events[0]["text"], "Progress.")
        self.assertIn("No tools were available", events[1]["message"])
        self.assertIn("Model call limit", events[1]["message"])
        self.assertNotIn("hidden-arguments", json.dumps(events))

    def test_long_read_turn_keeps_tools_on_request_35(self):
        path = self.work / "Challenge.lean"
        path.write_text("".join(f"theorem fixture_{i:05d} : True := by trivial\n"
                                for i in range(1, 37732)) + "theorem target : True := by sorry\n")
        # These independently hit the context and cumulative run reservations
        # on request 35 with full previews. A tool-less template leaks markup.
        for context, budget in [(15200, 1000000), (32000, 270000)]:
            self.profile.update(context_tokens=context, limits=dict(run_tokens=budget),
                                features=["read", "grep", "replay"])
            self.state = self.root / f"state-{context}"
            self.open()
            begin = len(self.server.requests)
            for i in range(34):
                start = 37680 if i == 33 else 1 + i * 32
                args = json.dumps(dict(path=path.name, start=start, count=32))
                self.server.replies.put(tool("read", args).replace('"id1"', f'"read_{i}"'))
            self.server.replies.put(lambda r: (
                tool("grep", json.dumps(dict(path=".", query="sorry"))) if r.get("tools")
                else text("<atem:function_calls>hidden</atem:function_calls>")))
            self.server.replies.put(text("Found it on line 37732."))
            self.submit("Audit this file.", tool_call_limit=0)
            events = self.finish()
            self.stop(self.proc)
            usage = events[-1]["usage"]
            requests = [raw for raw, _ in self.server.requests[begin:]]
            self.assertEqual(len(requests), 36)
            self.assertEqual(usage["model_calls"], 36)
            self.assertEqual(usage["estimated_input_tokens"], sum((len(r) + 3) // 4 for r in requests))
            self.assertLessEqual(usage["estimated_input_tokens"] + usage["estimated_output_tokens"], budget)
            for raw in requests:
                allowance = json.loads(raw)["max_tokens"]
                self.assertGreaterEqual(allowance, 1024)
                self.assertLessEqual((len(raw) + 3) // 4 + allowance, context)
            history = json.loads(requests[34])["messages"]
            calls = [m["tool_calls"][0]["id"] for m in history if m["role"] == "assistant"]
            results = [m for m in history if m["role"] == "tool"]
            self.assertEqual(calls, [f"read_{i}" for i in range(34)])
            self.assertEqual([m["tool_call_id"] for m in results], calls)
            first, last = [json.loads(m["content"]) for m in (results[0], results[-1])]
            self.assertTrue(first["truncated"])
            self.assertEqual(len(first["lines"]), 1)
            receipts = [e["result"] for e in events if e["type"] == "tool_finished"]
            self.assertEqual(len(receipts), 35)
            self.assertGreater(len(receipts[0]["lines"]), 1)
            self.assertEqual(last["lines"], [row["text"] for row in receipts[33]["lines"]])
            self.assertEqual(receipts[34]["hits"][0]["number"], 37732)

    def test_hidden_terminal_request_gets_at_most_one_text_only_report(self):
        self.profile.update(context_tokens=16384, features=["read", "replay"])
        (self.work / "evidence.txt").write_text("verified")
        leaked = text('<atem:function_calls><atem:invoke name="shell">hidden</atem:invoke>')
        for cap, budget, response, reason in [
            (0, 3000, text("Found evidence.txt."), "complete"),
            (1, 16384, leaked, "paused"),
        ]:
            self.profile["limits"] = dict(run_tokens=budget)
            self.state = self.root / f"report-{cap}"
            self.open()
            begin = len(self.server.requests)
            self.server.replies.put(event({"reasoning_content": "private-thought"}) +
                                    tool("list", '{"path":"."}'))
            self.server.replies.put(leaked)
            self.server.replies.put(response)
            self.submit("Check files", tool_call_limit=cap)
            events = self.finish(reason)
            self.stop(self.proc)
            self.assertEqual(events[-1]["usage"]["model_calls"], 3)
            self.assertEqual(events[-1]["usage"]["reported_input_tokens"], 84)
            self.assertEqual(sum(e["type"] == "tool_started" for e in events), 1)
            _, final, report = [json.loads(r) for r, _ in self.server.requests[begin:]]
            self.assertNotIn("tools", final)
            self.assertNotIn("tools", report)
            self.assertIn("private-thought", json.dumps(final))
            self.assertFalse(any(m["role"] in ("assistant", "tool") for m in report["messages"]))
            self.assertEqual(report["messages"][-1]["content"], "Check files")
            self.assertIn("evidence.txt", report["messages"][-2]["content"])
            self.assertNotIn("evidence.txt", report["messages"][0]["content"])
            self.assertIn("Tool call limit" if cap else "Run token budget", json.dumps(events))
            for secret in ["private-thought", "atem:", "hidden"]:
                self.assertNotIn(secret, json.dumps([report, events]))

    def test_terminal_report_respects_step_and_run_limits(self):
        for i, limits in enumerate([dict(steps=2), dict(run_tokens=3000)]):
            self.profile.update(context_tokens=16384, limits=limits)
            self.state = self.root / f"limited-{i}"
            self.open()
            self.server.replies.put(tool("list", '{"path":"."}'))
            leaked = text("<tool_call>hidden</tool_call>")
            if "run_tokens" in limits:
                # Actual prompt usage can leave too little for another request.
                leaked = leaked.replace('"prompt_tokens":42', '"prompt_tokens":2500')
            self.server.replies.put(leaked)
            self.submit(tool_call_limit=1)
            events = self.finish("paused")
            self.assertEqual(events[-1]["usage"]["model_calls"], 2)
            self.assertNotIn("hidden", json.dumps(events))
            self.stop(self.proc)

    def test_seven_read_windows_leave_room_for_answer(self):
        lines = [f"let value_{i:03} = inputs[{i:03}];" for i in range(224)]
        (self.work / "fixture.rs").write_text("\n".join(lines))
        self.profile.update(context_tokens=16384, limits=dict(run_tokens=16384, steps=8))
        for start in range(1, 225, 32):
            self.server.replies.put(tool("read", json.dumps(dict(path="fixture.rs", start=start, count=32)))
                                    .replace('"id1"', f'"read_{start}"'))
        self.server.replies.put(text("Finished."))
        self.open()
        self.submit("Read the file in seven consecutive windows.", tool_call_limit=0)
        events = self.finish()
        self.assertEqual(events[-1]["usage"]["model_calls"], 8)
        self.assertLess(events[-1]["usage"]["estimated_input_tokens"], 16384)
        request = json.loads(self.server.requests[-1][0])
        self.assertNotIn("tools", request)
        results = [json.loads(m["content"]) for m in request["messages"] if m["role"] == "tool"]
        self.assertEqual([r["start"] for r in results], list(range(1, 225, 32)))
        self.assertEqual([line for r in results for line in r["lines"]], lines)
        # The compact model view must not alter typed transcript events.
        returned = [e["result"]["lines"] for e in events if e["type"] == "tool_finished"]
        self.assertEqual([row["number"] for result in returned for row in result], list(range(1, 225)))

    def test_worker_context_needs_both_permissions_and_is_stable_for_one_turn(self):
        for features, metadata, expected in [
            (["read"], "system", False),
            (["read", "worker_system"], None, False),
            (["read", "worker_system", "worker_network"], "system", True),
        ]:
            self.profile.update(features=features, limits=dict(steps=2))
            self.open(metadata=metadata)
            self.server.replies.put(tool("list", '{"path":"."}'))
            self.server.replies.put(text())
            self.submit()
            events = self.finish()
            self.assertEqual(events[-1]["usage"]["model_calls"], 2)
            prompts = [json.loads(data)["messages"][0] for data, _ in self.server.requests[-2:]]
            self.assertEqual(prompts[0]["role"], "system")
            for message in prompts:
                prompt = message["content"]
                self.assertEqual("Worker host snapshot" in prompt, expected)
                self.assertNotIn("interfaces", prompt)
                self.assertNotIn("hostname", prompt)
                self.assertNotIn("processes", prompt)
            if expected:
                first = prompts[0]["content"]
                self.assertIn("reported_shell", first)
                self.assertIn("logical_cores", first)
                snapshot = first[first.index("Worker host snapshot"):]
                self.assertIn(snapshot, prompts[1]["content"])
                self.assertIn("Use only currently offered tools", first)
                self.assertNotIn("Use only currently offered tools", prompts[1]["content"])
            self.assertNotIn("reported_shell", json.dumps(events))
            self.stop(self.proc)
        for file in self.state.iterdir():
            self.assertNotIn(b"reported_shell", file.read_bytes())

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

    def test_long_reply_uses_remaining_context_after_tool_progress(self):
        self.profile.update(context_tokens=65536, features=["read", "replay"],
                            limits=dict(reply_tokens=64, output_bytes=1024))
        self.open()
        progress = "Checking. " * 1800
        answer = "🧩 Done. " * 14000
        self.server.replies.put(event({"content": progress}) + tool("list", '{"path":"."}'))
        # The SSE envelope can exceed 2 MiB even for a modest response.
        self.server.replies.put((": heartbeat " + " " * 1024 + "\n") * 2100 + text(answer))
        self.submit(tool_call_limit=1)
        events = self.finish()
        self.assertEqual("".join(e.get("text", "") for e in events), progress + answer)
        self.assertEqual(sum(e["type"] == "tool_started" for e in events), 1)
        first, final = [r for r, _ in self.server.requests]
        self.assertIn("tools", json.loads(first))
        self.assertNotIn("tools", json.loads(final))
        for raw in [first, final]:
            self.assertEqual(json.loads(raw)["max_tokens"], 65536 - (len(raw) + 3) // 4)
        self.assertGreater(json.loads(first)["max_tokens"], json.loads(final)["max_tokens"])

    def test_explicit_run_budget_and_provider_length(self):
        self.profile.update(context_tokens=32768, limits=dict(run_tokens=6200), features=[])
        self.open()
        self.server.replies.put(event({"content":"partial"}) + event({}, "length") + DONE)
        self.submit()
        events = self.finish("paused")
        self.assertIn("provider stopped", events[-2]["message"])
        raw = self.server.requests[0][0]
        self.assertEqual(json.loads(raw)["max_tokens"], 6200 - (len(raw) + 3) // 4)

    def test_step_context_and_usage_limits(self):
        self.profile["limits"] = {"steps": 1, "output_bytes": 64}
        self.open()
        for response in [tool("list", '{"path":"."}'), text("a"*16385),
                         text().replace('"prompt_tokens":42', '"prompt_tokens":99999')]:
            self.server.replies.put(response)
            self.submit()
            events = self.finish("paused")
            self.assertEqual(events[-1]["usage"]["model_calls"], 1)
            self.assertEqual(events[-2]["type"], "notice")
            self.assertLessEqual(sum(len(e.get("text", "")) for e in events), 64)
        self.assertEqual(len(self.server.requests), 3)

    @unittest.skipUnless(os.name == "posix", "reviewed writes need Unix")
    def test_repo_search_and_reviewed_creation(self):
        self.profile.update(features=["read", "grep", "patch", "create"], context_tokens=16384)
        self.open()
        sub = self.work / "src"
        sub.mkdir()
        (sub / "app.rs").write_text("start\nneedle\n")
        (self.work / ".env").write_text("private needle")
        (self.work / "shortcut").symlink_to(sub)
        self.server.replies.put(tool("grep", json.dumps(dict(path=".", query="needle"))))
        self.server.replies.put(text("One match."))
        self.submit()
        result = self.finish()[1]["result"]
        self.assertEqual(result["hits"], [dict(path="src/app.rs", number=2, text="needle")])
        self.assertNotIn("private needle", self.server.requests[-1][0].decode())
        path = sub / "new.rs"
        for case in ["deny", "changed", "approve"]:
            self.server.replies.put(tool("create", json.dumps(dict(path="src/new.rs", content="hello\n"))))
            run = self.submit()
            self.assertEqual(self.receive()["kind"]["type"], "action")
            proposal = self.receive()
            self.assertEqual(proposal["type"], "approval")
            self.assertIn("hello", proposal["review"]["detail"])
            self.assertFalse(path.exists())
            if case == "changed":
                path.write_text("owner\n")
            if case == "approve":
                self.server.replies.put(text("Created."))
            self.send("decide", session=self.session, run=run, call=proposal["call"], approve=case != "deny")
            self.finish("complete" if case == "approve" else "paused")
            if case == "deny":
                self.assertFalse(path.exists())
            elif case == "changed":
                self.assertEqual(path.read_text(), "owner\n")
                path.unlink()
            else:
                self.assertEqual(path.read_text(), "hello\n")

    @unittest.skipUnless(os.name == "posix", "reviewed writes need Unix")
    def test_restart_after_publication_keeps_the_receipt_private(self):
        self.profile.update(features=["read", "patch", "create"], context_tokens=16384)
        self.open()
        session = self.session
        started = threading.Event()
        self.server.replies.put(tool("create", json.dumps(dict(path="new.txt", content="local-only"))))
        self.server.replies.put(started)
        run = self.submit()
        self.assertEqual(self.receive()["kind"]["type"], "action")
        proposal = self.receive()
        self.send("decide", session=session, run=run, call=proposal["call"], approve=True)
        self.assertEqual(self.receive()["kind"]["result"]["result"], "applied")
        self.assertTrue(started.wait(timeout=3))
        # Kill this disposable gateway after the worker committed but before the
        # model wrote a final answer. Reopen the same history from disk.
        self.proc.kill()
        self.proc.wait(timeout=5)
        self.proc.stdin.close()
        self.proc.stdout.close()
        self.assertNotIn(KEY.encode(), self.proc.stderr.read())
        self.proc.stderr.close()
        self.open()
        self.assertEqual(self.session, session)
        self.server.replies.put(text("Verify the previous change."))
        self.submit("Check progress")
        self.finish()
        self.assertEqual(len(self.server.requests), 3)
        history = json.loads(self.server.requests[-1][0])["messages"][1]["content"]
        self.assertIn("write applied, verify separately", history)
        self.assertIn("[incomplete: interrupted]", history)
        self.assertNotIn("local-only", history)
        self.assertNotIn("new.txt", history)
        self.assertEqual((self.work / "new.txt").read_text(), "local-only")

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
            run = self.submit(approval_timeout_seconds=2)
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
        with closing(sqlite3.connect(self.state / "sessions.sqlite3")) as db:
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
            wait_for(b"Complete", b"Editedcolor.txt", b"+1")
            os.write(master, b"\x06")
            # The terminal can reuse individual cells of the previous frame.
            wait_for(b"---color.txt", b"+++color.txt", b"@@-1+1@@")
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
        print("sandbox-ok"+"a"*1100+"middle-marker"+"b"*2000+"after-preview", flush=True)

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
        self.assertIn("after-preview", result["text"])
        handle = result["handle"]
        self.server.replies.put(tool("range", json.dumps(dict(handle=handle, offset=512, bytes=1536))))
        self.server.replies.put(text())
        events = self.finish()
        self.assertIn("middle-marker", events[1]["result"]["text"])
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
