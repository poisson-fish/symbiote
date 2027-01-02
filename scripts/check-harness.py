#!/usr/bin/env python3
"""End-to-end checks using the shared gateway, real worker, SQLite and synthetic SSE."""

from contextlib import ExitStack, closing, contextmanager
import hashlib
from http.client import HTTPConnection
from http.server import ThreadingHTTPServer
import json
import os
from pathlib import Path
import queue
import runpy
import sqlite3
import tempfile
import threading
import time
from urllib.parse import urlsplit
import uuid

setup = runpy.run_path("scripts/check-setup.py")
sse = runpy.run_path("scripts/check-provider.py")


def call(name, **args):
    return sse["tool"](name, json.dumps(args))


class Gateway:
    def __init__(self, root, stack, **options):
        self.root = root
        self.dir = root / "gateway"
        self.work = root / "work"
        self.work.mkdir()
        server = self.server = ThreadingHTTPServer(("127.0.0.1", 0), sse["Handler"])
        server.requests = []
        server.replies = queue.Queue()
        server.closed = queue.Queue()
        threading.Thread(target=server.serve_forever, daemon=True).start()
        stack.callback(server.server_close)
        stack.callback(server.shutdown)
        configure = setup["setup"](stack, "gateway", self.dir)
        configure("initialize", network="local", owner="ari")
        configure("local_workspace", worker="demo", workspace=str(self.work))
        policy = next(self.dir.glob("workspace-*/worker.json"))
        policy.write_text(json.dumps(dict(json.loads(policy.read_text()), patch=True)))
        profile = dict(endpoint=f"http://127.0.0.1:{server.server_port}/v1", model="test",
                       destination="local", outbound="workspace", features=["read", "patch", "replay"],
                       context_tokens=65536, limits=options.pop("limits", {"seconds": 18}), **options)
        configure("profile", id="one", owner="ari", daily_runs=200, profile=profile)
        configure("grant", actor="ari", segment="lab", model="one", worker="demo")
        setup["run"]("grant", self.dir, "ari", "lab", "demo", "patch,approve,output")
        self.key = uuid.uuid4().hex
        self.db = stack.enter_context(closing(sqlite3.connect(self.dir / "shared.sqlite3", isolation_level=None)))
        self.db.execute("INSERT INTO clients VALUES('test', ?, 'ari','test','lab',9223372036854775807)",
                        (hashlib.sha256(self.key.encode()).hexdigest(),))
        # Match a registered account with a paired terminal and a browser.
        self.db.execute("INSERT INTO clients VALUES('web', ?, 'ari','nexus-browser',NULL,9223372036854775807)",
                        (hashlib.sha256(os.urandom(32)).hexdigest(),))
        self.url = urlsplit(configure("info")["origin"])
        self.stack = stack
        self.start()

    def start(self):
        self.proc = setup["start"](self.stack, "serve", self.dir)
        for _ in range(150):
            if self.proc.poll() is not None:
                raise AssertionError(self.proc.stderr.read())
            try:
                with self.http("/v1/discover") as response:
                    if any(w["online"] for w in json.load(response)["workers"]):
                        return
            except ConnectionRefusedError:
                pass
            time.sleep(0.05)
        raise AssertionError("worker failed to connect")

    @contextmanager
    def http(self, path, body=None):
        with closing(HTTPConnection("127.0.0.1", self.url.port, timeout=22)) as conn:
            headers = {"Host": self.url.netloc, "Authorization": "Bearer " + self.key,
                       "Content-Type": "application/json"}
            conn.request("POST" if body else "GET", path, body, headers)
            with conn.getresponse() as response:
                assert response.status == 200, (path, response.status, response.read()[:160])
                yield response

    def command(self, op, target="", **fields):
        data = json.dumps(dict(version=1, body=dict(op=op, **fields))) + "\n"
        with self.http("/v1/command" + target, data) as response:
            return json.load(response)["body"]

    def submit(self, text, **fields):
        session = self.command("open", "?worker=demo&profile=one", session="new", after=0)["session"]
        response = self.command("submit", session=session, request=str(uuid.uuid4()), text=text, **fields)
        assert response["type"] == "ready", response
        return session

    def events(self, session, until="finished", export=False, after=0):
        found = []
        # As in the browser, reconnect only the read stream. Do not replay a
        # command or skip a gap in the persisted transcript on reconnect.
        for attempt in range(3):
            url = f"/v1/events?session={session}&after={after}&export={str(export).lower()}"
            with self.http(url) as response:
                for line in response:
                    if line.startswith(b"data:"):
                        body = json.loads(line[5:])["body"]
                        if "kind" in body:
                            assert body["session"] == session and body["sequence"] == after + 1, body
                            after = body["sequence"]
                        event = body.get("kind", body)
                        found.append(event)
                        if event["type"] == until:
                            return found
                        assert event["type"] != "finished", found
            if export or attempt == 2:
                raise AssertionError(("early end of stream", after, found))
            time.sleep(0.1)


    def review(self, approval, approve):
        return self.command("decide", session=approval["session"], run=approval["run"],
                            call=approval["call"], approve=approve)


@contextmanager
def fixture(**options):
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        yield Gateway(Path(tmp).resolve(), stack, **options)


def file_review():
    with fixture() as g:
        path = g.work / "notes"
        original = b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n"
        expected = b"one\r\nstart\r\nmore\r\nthree\r\nfive\r\n"
        path.write_bytes(original)
        path.chmod(0o640)
        edits = [dict(start=4, count=1, lines=[]), dict(start=2, count=1, lines=["start", "more"])]

        def change(request):
            read = json.loads(request["messages"][-1]["content"])
            return call("edit_lines", path="notes", revision=read["revision"], edits=edits)

        for competing_edit in (False, True):
            path.write_bytes(original)
            g.server.replies.put(call("read", path="notes", start=2, count=2))
            g.server.replies.put(change)
            g.server.replies.put(sse["text"]("done"))
            session = g.submit("Update the notes")
            approval = g.events(session, "approval")[-1]
            assert path.read_bytes() == original
            assert approval["action"]["tool"] == "edit_lines"
            assert "start" in str(approval["review"]) and "four" in str(approval["review"])
            read = json.loads(g.server.requests[-1][0])["messages"][-1]
            result = json.loads(read["content"])
            assert result["start"] == 2 and result["end"] == 3 and result["next_start"] == 4
            assert result["revision"] == approval["action"]["revision"]
            if competing_edit:
                path.write_bytes(b"another writer\r\n")
            g.review(approval, True)
            events = g.events(session)
            assert path.read_bytes() == (b"another writer\r\n" if competing_edit else expected)
            assert path.stat().st_mode & 0o777 == 0o640
            finished = [e["result"]["result"] for e in events if e["type"] == "tool_finished"]
            assert finished == ["read", "denied" if competing_edit else "applied"], events
            edited = [e for e in events if e["type"] == "tool_finished"][-1]
            assert "+start" in edited["file"]["diff"]
            assert ("✓ Edited" in edited["file"]["summary"]) == (not competing_edit)
            assert "+start" not in str(g.events(session, export=True))
        g.db.execute("DELETE FROM grants WHERE actor='ari' AND permission='patch'")
        assert "+start" not in str(g.events(session))
    print("PASS  bounded read, multi-region diff, CRLF, mode and stale review protection")


def concurrent_chats(limit):
    with fixture(max_concurrent_requests=limit) as g:
        release = threading.Event()
        condition = threading.Condition()
        running = peak = total = 0

        def respond(request):
            nonlocal running, peak, total
            with condition:
                running += 1
                total += 1
                peak = max(peak, running)
                condition.notify_all()
            assert release.wait(12)
            time.sleep(0.04)
            with condition:
                running -= 1
            return sse["text"]("ok")

        capacity = max(1, limit)
        count = 10
        for _ in range(count):
            g.server.replies.put(respond)
        try:
            sessions = [g.submit(f"ordinary chat {i}") for i in range(count)]
            with condition:
                assert condition.wait_for(lambda: running >= capacity, 6), (limit, total)
                assert not condition.wait_for(lambda: running > capacity, 0.2), (limit, peak)
        finally:
            release.set()
        for session in sessions:
            events = g.events(session)
            assert events[-1]["reason"] == "complete", events
            assert events[-1]["usage"]["model_calls"] == 1
        assert total == count and peak == capacity, (limit, total, peak)
        print(f"PASS  provider {limit}, {count} chats, peak {peak}, one inference each")


def resize_and_cancel():
    with fixture(max_concurrent_requests=2) as g:
        started = [threading.Event() for _ in range(3)]
        release = [threading.Event() for _ in range(2)]

        def serve(i):
            def respond(request):
                started[i].set()
                if i < 2:
                    assert release[i].wait(12)
                return sse["text"](str(i))
            return respond

        for i in range(3):
            g.server.replies.put(serve(i))
        try:
            first = g.submit("active one")
            assert started[0].wait(5)
            second = g.submit("active two")
            assert started[1].wait(5)
            cancelled = g.submit("cancel while queued")
            queued = g.events(cancelled, "notice")[-1]
            assert "queue" in queued["message"].lower(), queued
            run, = g.db.execute("SELECT id FROM runs WHERE session=?", (cancelled,)).fetchone()
            g.command("cancel", session=cancelled, run=run)
            outcome = g.events(cancelled)[-1]
            assert outcome["reason"] == "cancelled", outcome
            assert outcome["usage"]["model_calls"] == 0 and outcome["usage"]["estimated_input_tokens"] == 0
            assert not g.db.execute("SELECT 1 FROM turns WHERE run=? AND day>=0", (run,)).fetchone()
            final = g.submit("queued during resize")
            assert "queue" in g.events(final, "notice")[-1]["message"].lower()
            profiles = g.dir / "profiles.json"
            config = json.loads(profiles.read_text())
            config["one"]["max_concurrent_requests"] = 1
            temporary = profiles.with_suffix(".new")
            temporary.write_text(json.dumps(config))
            temporary.chmod(0o600)
            temporary.replace(profiles)
            release[0].set()
            assert g.events(first)[-1]["reason"] == "complete"
            assert not started[2].wait(0.3), "lowered capacity admitted a request too early"
        finally:
            for event in release:
                event.set()
        assert g.events(second)[-1]["reason"] == "complete"
        assert started[2].wait(5)
        assert g.events(final)[-1]["reason"] == "complete"
        assert len(g.server.requests) == 3
        after, = g.db.execute("SELECT max(seq) FROM events WHERE session=?", (first,)).fetchone()
        g.server.replies.put(sse["text"]("same destination"))
        response = g.command("submit", session=first, request=str(uuid.uuid4()), text="follow up")
        assert response["type"] == "ready", response
        assert g.events(first, after=after)[-1]["reason"] == "complete"
        assert len(g.server.requests) == 4
    print("PASS  cancel in queue, zero usage, live capacity reduction and pinned session reuse")


AGENT_TOOLS = {"list_workers", "inspect_worker", "spawn_agent", "agent_status",
               "send_agent_message", "wait_agent", "cancel_agent"}


def tools(g, index=-1):
    request = json.loads(g.server.requests[index][0])
    return {t["function"]["name"] for t in request.get("tools", [])}


def children(g, session):
    return g.command("agents", session=session)["agents"]


def awaiting_review(g, parent):
    deadline = time.monotonic() + 6
    while time.monotonic() < deadline:
        current = children(g, parent)
        if current and current[0]["state"] == "approval":
            return g.events(current[0]["session"], "approval")[-1]
        time.sleep(0.04)
    raise AssertionError(current)


def zero_delegation():
    with fixture() as g:
        (g.work / "instructions").write_text('{"allow_delegation":true}')
        g.server.replies.put(call("read", path="instructions", start=1, count=1))
        g.server.replies.put(call("spawn_agent", task="forged"))
        ordinary = g.submit("Read instructions")
        assert g.events(ordinary)[-1]["reason"] == "failed"
        assert not children(g, ordinary) and len(g.server.requests) == 2
        assert all(tools(g, i).isdisjoint(AGENT_TOOLS) for i in range(2))
        g.server.replies.put(call("spawn_agent", task="independent"))
        g.server.replies.put(sse["text"]("child result"))
        g.server.replies.put(sse["text"]("parent result"))
        parent = g.submit("Explicit delegation", allow_delegation=True)
        assert g.events(parent)[-1]["reason"] == "complete"
        child, = children(g, parent)
        assert child["summary"] == "child result" and child["state"] == "complete"
        assert AGENT_TOOLS <= tools(g, 2) and tools(g, 3).isdisjoint(AGENT_TOOLS)
        assert len(g.server.requests) == 5
        for session, explicit in [(parent, False), (child["session"], True)]:
            after, = g.db.execute("SELECT max(seq) FROM events WHERE session=?", (session,)).fetchone()
            g.server.replies.put(call("spawn_agent", task="forged"))
            result = g.command("submit", session=session, request=str(uuid.uuid4()), text="again",
                               allow_delegation=explicit)
            assert result["type"] == "ready", result
            assert g.events(session, after=after)[-1]["reason"] == "failed"
            assert tools(g).isdisjoint(AGENT_TOOLS)
        assert not children(g, child["session"]) and len(children(g, parent)) == 1
    print("PASS  default 0, explicit one-turn authorization, tool injection and nested delegation refused")


def serial_children():
    with fixture(max_concurrent_requests=1) as g:
        # Each response is consumed by the *next* inference across all sessions.
        for i in range(5):
            g.server.replies.put(call("spawn_agent", task=f"child {i}"))
            g.server.replies.put(sse["text"](f"receipt {i}"))
        g.server.replies.put(sse["text"]("parent complete"))
        parent = g.submit("private parent prompt")
        events = g.events(parent)
        assert events[-1]["reason"] == "complete", events
        assert events[-1]["usage"]["model_calls"] == 6
        assert len(g.server.requests) == 11
        sessions = []
        for i in range(5):
            payload = json.loads(g.server.requests[2*i + 1][0])
            assert payload["messages"][-1] == {"role": "user", "content": f"child {i}"}
            assert "private parent prompt" not in str(payload)
            assert tools(g, 2*i + 1).isdisjoint(AGENT_TOOLS)
            resume = json.loads(g.server.requests[2*i + 2][0])
            child, = json.loads(resume["messages"][-1]["content"])["agents"]
            assert child["state"] == "complete" and child["summary"] == f"receipt {i}"
            sessions.append(child["session"])
        assert len(set(sessions)) == 5 and parent not in sessions
        assert {c["session"] for c in children(g, parent)} == set(sessions)
        assert g.db.execute("SELECT count(*) FROM agent_turns a JOIN runs r ON r.id=a.child_run "
                            "WHERE r.request=a.call AND r.finished").fetchone() == (5,)
        assert g.db.execute("SELECT count(*) FROM (SELECT DISTINCT root,profile,destination,provider_binding "
                            "FROM scopes)").fetchone() == (1,)
        # Follow up with the original child, using only its own conversation.
        after, = g.db.execute("SELECT max(seq) FROM events WHERE session=?", (parent,)).fetchone()
        for reply in [call("list_workers"), call("inspect_worker", worker="demo"),
                      call("agent_status", session=sessions[0]), call("wait_agent", sessions=sessions),
                      call("send_agent_message", session=sessions[0], message="continue"),
                      sse["text"]("follow-up receipt"), sse["text"]("done")]:
            g.server.replies.put(reply)
        g.command("submit", session=parent, request=str(uuid.uuid4()), text="follow up")
        events = g.events(parent, after=after)
        assert events[-1]["reason"] == "complete", events
        results = [event["result"] for event in events if event["type"] == "tool_finished"]
        assert results[0]["workers"][0]["worker"] == "demo"
        assert results[1]["result"] == "denied"  # no worker_system grant
        assert results[2]["agents"][0]["session"] == sessions[0]
        assert len(results[3]["agents"]) == 5 and results[4]["agents"][0]["summary"] == "follow-up receipt"
        continuation = json.loads(g.server.requests[-2][0])
        assert "receipt 0" in str(continuation) and "receipt 1" not in str(continuation)
        assert "private parent prompt" not in str(continuation)
        assert len(children(g, parent)) == 5
        # A model cannot direct a follow-up to its parent or another session.
        for wrong in (parent, g.command("open", "?worker=demo&profile=one", session="new", after=0)["session"]):
            after, = g.db.execute("SELECT max(seq) FROM events WHERE session=?", (parent,)).fetchone()
            g.server.replies.put(call("send_agent_message", session=wrong, message="loop"))
            g.command("submit", session=parent, request=str(uuid.uuid4()), text="cycle")
            events = g.events(parent, after=after)
            assert events[-1]["reason"] == "paused", events
            assert any(e.get("result") == {"result":"denied"} for e in events)
        assert len(children(g, parent)) == 5
    print("PASS  setting 1, five sequential children, isolated histories, discovery, status, wait and scoped follow-up")


def serial_review():
    with fixture(max_concurrent_requests=1) as g:
        path = g.work / "note"
        for cancel in (False, True):
            path.write_text("old")
            g.server.replies.put(call("spawn_agent", task="change note"))
            g.server.replies.put(call("patch", path="note", before="old", after="new"))
            parent = g.submit("delegate")
            review = awaiting_review(g, parent)
            before = len(g.server.requests)
            assert path.read_text() == "old"
            g.server.replies.put(sse["text"]("independent"))
            assert g.events(g.submit("other chat"))[-1]["reason"] == "complete"
            assert len(g.server.requests) == before + 1
            if cancel:
                run, = g.db.execute("SELECT id FROM runs WHERE session=?", (parent,)).fetchone()
                g.command("cancel", session=parent, run=run)
                assert g.events(parent)[-1]["reason"] == "cancelled"
                assert g.events(review["session"])[-1]["reason"] == "cancelled"
                assert children(g, parent)[0]["state"] == "cancelled"
                assert len(g.server.requests) == before + 1
                assert path.read_text() == "old"
            else:
                g.server.replies.put(sse["text"]("changed"))
                g.server.replies.put(sse["text"]("parent complete"))
                g.review(review, True)
                assert g.events(parent)[-1]["reason"] == "complete"
                assert children(g, parent)[0]["state"] == "complete"
                assert path.read_text() == "new"
    print("PASS  child review leaves provider available, approved edit completes, parent stop cancels pending child")


def user_resumes_child():
    with fixture(max_concurrent_requests=1) as g:
        for reply in [call("spawn_agent", task="plan"), sse["text"]("plan"), sse["text"]("done")]:
            g.server.replies.put(reply)
        parent = g.submit("plan")
        assert g.events(parent)[-1]["reason"] == "complete"
        child = children(g, parent)[0]["session"]
        path = g.work / "user-note"
        path.write_text("old")

        def resume(session):
            after, = g.db.execute("SELECT max(seq) FROM events WHERE session=?", (session,)).fetchone()
            assert g.command("submit", session=session, text="continue",
                             request=str(uuid.uuid4()))["type"] == "ready"
            return after

        for cancel in (True, False):
            g.server.replies.put(call("patch", path="user-note", before="old", after="new"))
            child_after = resume(child)
            review = g.events(child, "approval", after=child_after)[-1]
            if cancel:
                g.server.replies.put(call("cancel_agent", session=child))
                g.server.replies.put(sse["text"]("stopped"))
                parent_after = resume(parent)
                assert g.events(child, after=child_after)[-1]["reason"] == "cancelled"
                assert path.read_text() == "old"
            else:
                g.server.replies.put(call("wait_agent", sessions=[child]))
                parent_after = resume(parent)
                assert g.events(parent, "tool_started", after=parent_after)[-1]["action"]["tool"] == "wait_agent"
                g.server.replies.put(sse["text"]("child done"))
                g.server.replies.put(sse["text"]("parent done"))
                g.review(review, True)
                assert g.events(child, after=child_after)[-1]["reason"] == "complete"
                assert path.read_text() == "new"
            events = g.events(parent, after=parent_after)
            assert events[-1]["reason"] == "complete", events
            if not cancel:
                result, = [e["result"] for e in events if e["type"] == "tool_finished"]
                assert result["agents"][0]["summary"] == "child done", events
    print("PASS  direct child follow-up, parent cancellation tool and event-driven wait across a review")


def serial_budget():
    with fixture(max_concurrent_requests=1, limits={"seconds": 18, "steps": 3, "run_tokens": 12000}) as g:
        for reply in [call("spawn_agent", task="one call"), sse["text"]("child"), sse["text"]("final")]:
            g.server.replies.put(reply)
        parent = g.submit("limited")
        events = g.events(parent)
        assert events[-1]["reason"] == "complete", events
        assert len(g.server.requests) == 3 and not tools(g, 1) and not tools(g, 2)
        assert json.loads(g.server.requests[1][0])["max_tokens"] < 12000 - 1024
        assert children(g, parent)[0]["summary"] == "child"
    print("PASS  shared step and token limits reserve the final parent inference")


def paired_terminal():
    import fcntl
    import pty
    import re
    import select
    import struct
    import subprocess
    import termios

    with fixture() as g:
        key = g.root / "client"
        key.write_text(json.dumps(dict(origin=g.url.geturl(), ip="127.0.0.1", ca=None, token=g.key)))
        g.server.replies.put(call("spawn_agent", task="Inspect build"))
        g.server.replies.put(sse["text"]("child receipt"))
        g.server.replies.put(sse["text"]("parent report"))
        g.server.replies.put(sse["text"]("ordinary response"))
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 36, 140, 0, 0))
        proc = subprocess.Popen(
            [os.environ["SYMBIOTE_TUI"], "shared", "--client", key, "--worker", "demo",
             "--provider", "one", "--new"], env=dict(os.environ, TERM="xterm-256color"),
            stdin=slave, stdout=slave, stderr=slave)
        os.close(slave)

        def expect(label):
            data = b""
            deadline = time.monotonic() + 6
            while time.monotonic() < deadline:
                if select.select([master], [], [], .1)[0]:
                    new = os.read(master, 8192)
                    if not new:
                        break
                    data += new
                if label in re.sub(rb"\x1b\[[0-9;?]*[a-zA-Z]|\s", b"", data):
                    return
            raise AssertionError((label, data[-600:]))

        try:
            expect(b"Ready")
            os.write(master, b"\x07Delegate\r")
            expect(b"parentreport")
            os.write(master, b"\x01")
            expect(b"Ctrl+Arefresh")
            os.write(master, b"\x1b")
            expect(b"Ctrl+G")
            os.write(master, b"Follow up\r")
            expect(b"ordinaryresponse")
            assert "spawn_agent" in tools(g, 0) and "spawn_agent" not in tools(g, 3)
            os.write(master, b"\x11")
            assert proc.wait(timeout=5) == 0
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
            os.close(master)
    print("PASS  paired terminal delegates one turn, lists child activity, then resets")


if __name__ == "__main__":
    os.umask(0o077)
    file_review()
    for limit in (0, 1, 2):
        concurrent_chats(limit)
    resize_and_cancel()
    zero_delegation()
    serial_children()
    serial_review()
    user_resumes_child()
    serial_budget()
    if os.name == "posix" and os.getenv("SYMBIOTE_TUI"):
        paired_terminal()
