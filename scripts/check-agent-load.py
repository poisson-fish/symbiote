#!/usr/bin/env python3
"""Single-slot admission and restart gates. Run from the repo with a symbioted binary."""

import json
import os
import runpy
import threading
import time

harness = runpy.run_path("scripts/check-harness.py")
fixture, call, sse = (harness[k] for k in ("fixture", "call", "sse"))


def children(g, session):
    response = g.command("agents", session=session)
    assert response["type"] == "agents", response
    return response["agents"]


def at_capacity():
    # Keep the first inference open until every regular run slot is occupied.
    # Subsequent child completions and resumptions must not need another user slot.
    # Budget for all 96 inferences and their journal writes on slow disks,
    # as in the parallel capacity test. Timeout behavior is tested separately.
    with fixture(max_concurrent_requests=1, limits={"seconds": 40}) as g:
        held, release = threading.Event(), threading.Event()

        def respond(payload):
            last = payload["messages"][-1]
            tools = {tool["function"]["name"] for tool in payload.get("tools", [])}
            if last["role"] == "tool":
                result = json.loads(last["content"])
                assert result["agents"][0]["state"] == "complete", result
                assert "capacity receipt" in result["agents"][0]["summary"]
                return sse["text"]("parent complete")
            if "child probe" in last["content"]:
                assert "spawn_agent" not in tools
                return sse["text"]("capacity receipt")
            assert "spawn_agent" in tools
            if not held.is_set():
                held.set()
                assert release.wait(12)
            return call("spawn_agent", task="child probe")

        for _ in range(96):
            g.server.replies.put(respond)
        try:
            sessions = [g.submit("parent 0")]
            assert held.wait(4)
            sessions.extend(g.submit(f"parent {i}") for i in range(1, 32))
            assert g.db.execute("SELECT count(*) FROM runs WHERE finished=0").fetchone() == (32,)
        finally:
            release.set()
        linked = set()
        for session in sessions:
            events = g.events(session)
            assert events[-1]["reason"] == "complete", events[-3:]
            agent, = children(g, session)
            assert agent["state"] == "complete" and agent["session"] != session, agent
            linked.add(agent["session"])
        assert len(linked) == 32 and len(g.server.requests) == 96
        assert g.db.execute("SELECT count(*) FROM runs WHERE finished=0").fetchone() == (0,)
    print("PASS  32 occupied run slots, 32 child sessions, all parents resumed without model polling")


def restart():
    with fixture(max_concurrent_requests=1) as g:
        path = g.work / "review.txt"
        path.write_text("old")
        g.server.replies.put(call("spawn_agent", task="Review the change"))
        g.server.replies.put(call("patch", path=path.name, before="old", after="new"))
        session = g.submit("parent restart")
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline:
            current = children(g, session)
            if current and current[0]["state"] == "approval":
                break
            time.sleep(0.05)
        else:
            raise AssertionError(current)
        child = current[0]["session"]
        review = g.events(child, "approval")[-1]
        request, run = g.db.execute("SELECT request,id FROM runs WHERE session=?", (session,)).fetchone()
        g.proc.kill()
        g.proc.wait(timeout=5)
        g.start()
        assert path.read_text() == "old"
        assert g.events(session)[-1]["reason"] == "interrupted"
        assert g.events(child)[-1]["reason"] == "interrupted"
        agent, = children(g, session)
        assert agent["session"] == child and agent["state"] == "interrupted", agent
        duplicate = g.command("submit", session=session, request=request, text="parent restart")
        assert duplicate == {"type": "duplicate", "run": run}, duplicate
        assert g.db.execute("SELECT decision FROM approvals WHERE call=?", (review["call"],)).fetchone()[0] != "pending"
        assert len(g.server.requests) == 2 and path.read_text() == "old"
    print("PASS  interrupted parent and child reconciled, review invalidated, duplicate request did no work")


if __name__ == "__main__":
    os.umask(0o077)
    at_capacity()
    restart()
