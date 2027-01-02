#!/usr/bin/env python3
"""Parallel delegation with a real disposable worker, gateway and synthetic SSE model."""

import json
import os
import runpy
import threading
import time
import uuid

harness = runpy.run_path("scripts/check-harness.py")
fixture, call, sse, children = (harness[k] for k in ("fixture", "call", "sse", "children"))
text = sse["text"]


def model(g, reply, count=20):
    # Do not assume any ordering between sessions. Route each inference by
    # the latest user message and its current turn's structured observations.
    def respond(payload):
        messages = payload["messages"]
        prompt = next(m["content"] for m in reversed(messages) if m["role"] == "user")
        results = [json.loads(m["content"]) for m in messages if m["role"] == "tool"]
        return reply(prompt, results, payload)

    for _ in range(count):
        g.server.replies.put(respond)


def await_children(g, parent, states):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        agents = children(g, parent)
        if sorted(a["state"] for a in agents) == sorted(states):
            return agents
        time.sleep(0.04)
    # Preserve the reason for an early parent exit in a disposable fixture.
    runs = g.db.execute(
        "SELECT session, finished FROM runs WHERE session=? OR session IN "
        "(SELECT child_session FROM agent_turns WHERE parent_session=?)",
        (parent, parent),
    ).fetchall()
    endings = {session: g.events(session)[-2:] for session, finished in runs if finished}
    raise AssertionError((states, agents, len(g.server.requests), endings))


def first(result):
    agent, = result["agents"]
    return agent


def reviews():
    # Keep both reviews pending longer than the run deadline. Only human
    # waiting time is free. No polling completion may consume model calls.
    # A child gets at most 3/4 of the remaining parent time. Leave room
    # for both launches and the rendezvous on a loaded debug runner.
    seconds = 12
    with fixture(max_concurrent_requests=2, limits={"seconds": seconds}) as g:
        overlap = threading.Barrier(2)
        for filename in ("left", "right"):
            (g.work / filename).write_text("old")

        def reply(prompt, results, payload):
            if prompt == "parent":
                if len(results) < 2:
                    return call("spawn_agent", task=("left", "right")[len(results)])
                ids = [first(r)["session"] for r in results[:2]]
                if len(results) == 2:
                    return call("wait_agent", sessions=ids)
                if len(results) == 3:
                    return call("send_agent_message", session=ids[0], message="continue")
                if len(results) == 4:
                    return call("wait_agent", sessions=[ids[0]])
                if len(results) == 5:
                    return call("agent_status", session=ids[0])
                return text("parent done")
            if prompt == "other":
                return text("independent")
            if prompt == "continue":
                assert "receipt left" in str(payload) and "receipt right" not in str(payload)
                return text("continued")
            assert prompt in ("left", "right") and "spawn_agent" not in str(payload)
            if not results:
                overlap.wait(6)
                return call("patch", path=prompt, before="old", after="new")
            assert results == [{"result": "applied"}]
            return text("receipt " + prompt)

        model(g, reply)
        parent = g.submit("parent")
        pending = await_children(g, parent, ["approval", "approval"])
        reviews = {}
        for agent in pending:
            approval = g.events(agent["session"], "approval")[-1]
            reviews[approval["action"]["path"]] = approval
        assert set(reviews) == {"left", "right"}
        assert reviews["left"]["call"] != reviews["right"]["call"]
        assert g.events(parent, "tool_started")[-1]["action"]["tool"] == "wait_agent"
        assert g.events(g.submit("other"))[-1]["reason"] == "complete"
        time.sleep(seconds + 0.1)
        assert len(g.server.requests) == 6
        g.review(reviews["left"], True)
        assert g.events(reviews["left"]["session"])[-1]["reason"] == "complete"
        await_children(g, parent, ["complete", "approval"])
        assert len(g.server.requests) == 7
        assert (g.work / "left").read_text() == "new" and (g.work / "right").read_text() == "old"
        g.review(reviews["right"], False)
        events = g.events(parent)
        assert events[-1]["reason"] == "complete", events
        assert (g.work / "right").read_text() == "old"
        results = [e["result"] for e in events if e["type"] == "tool_finished"]
        left, right = results[2]["agents"]
        assert left["summary"] == "receipt left" and left["state"] == "complete"
        assert right["state"] == "paused" and not right.get("summary")
        assert first(results[3])["run"] != left["run"]
        assert first(results[4]) == first(results[5])
        assert first(results[4])["summary"] == "continued"
        assert first(results[4])["session"] == left["session"]
        assert len(children(g, parent)) == 2
        assert len(g.server.requests) == 12
    print("PASS  overlapping children, independent approvals, paused deadline, wait, follow-up and status")


def stop(mode):
    with fixture(max_concurrent_requests=2, limits={"seconds": 3 if mode == "timeout" else 12}) as g:
        path = g.work / "note"
        path.write_text("old")
        ready = threading.Event()

        def reply(prompt, results, payload):
            if prompt == "verify":
                assert "spawn_agent" not in str(payload)
                return text("check before retry")
            if prompt == "child":
                return call("patch", path="note", before="old", after="new")
            if not results:
                return call("spawn_agent", task="child")
            child = first(results[0])["session"]
            if mode in ("parent", "restart"):
                return call("wait_agent", sessions=[child])
            assert ready.wait(6)
            if mode == "timeout":
                return threading.Event()  # HTTP stream remains open until gateway cancellation
            if mode == "tool":
                if len(results) == 1:
                    return call("cancel_agent", session=child)
                assert first(results[-1])["state"] == "cancelled"
            return text("early finish")

        model(g, reply)
        parent = g.submit("parent")
        agent, = await_children(g, parent, ["approval"])
        ready.set()
        if mode in ("parent", "restart"):
            assert g.events(parent, "tool_started")[-1]["action"]["tool"] == "wait_agent"
        if mode == "restart":
            g.proc.kill()
            g.proc.wait(timeout=5)
            g.start()
            assert g.events(parent)[-1]["reason"] == "interrupted"
            assert g.events(agent["session"])[-1]["reason"] == "interrupted"
            assert children(g, parent)[0]["state"] == "interrupted"
            after, = g.db.execute("SELECT max(seq) FROM events WHERE session=?", (parent,)).fetchone()
            g.command("submit", session=parent, request=str(uuid.uuid4()), text="verify")
            events = g.events(parent, after=after)
            assert events[-1]["reason"] == "complete" and len(g.server.requests) == 4, events
            assert any("unknown outcome" in e.get("message", "") for e in events), events
            assert path.read_text() == "old"
            print("PASS  interrupted parallel start requires verification after restart")
            return
        if mode == "parent":
            run, = g.db.execute("SELECT id FROM runs WHERE session=?", (parent,)).fetchone()
            g.command("cancel", session=parent, run=run)
        event = g.events(parent)[-1]
        assert event["reason"] == {"parent": "cancelled", "timeout": "paused"}.get(mode, "complete"), event
        assert g.db.execute("SELECT count(*) FROM runs WHERE finished=0").fetchone() == (0,)
        assert g.events(agent["session"])[-1]["reason"] == "cancelled"
        assert children(g, parent)[0]["state"] == "cancelled"
        assert g.db.execute("SELECT decision FROM approvals").fetchone() == ("cancelled",)
        assert path.read_text() == "old"
    print(f"PASS  {mode} stop reconciled pending child before parent completion")


def budget():
    with fixture(max_concurrent_requests=3, limits={"seconds": 12, "steps": 4, "run_tokens": 30000}) as g:
        overlap = threading.Barrier(2)
        windows = []

        def reply(prompt, results, payload):
            if prompt == "parent" and not results:
                return call("spawn_agent", task="child")
            if len(results) < 2:
                windows.append(payload["max_tokens"])
                overlap.wait(4)
                if prompt == "child":
                    assert not payload.get("tools")
                    return text("child receipt")
                return call("wait_agent", sessions=[first(results[0])["session"]])
            assert first(results[-1])["summary"] == "child receipt"
            assert not payload.get("tools")
            return text("complete")

        model(g, reply)
        parent = g.submit("parent", tool_call_limit=2)
        events = g.events(parent)
        assert events[-1]["reason"] == "complete" and events[-1]["usage"]["model_calls"] == 3, events
        assert len(g.server.requests) == 4 and len(windows) == 2 and sum(windows) < 30000
        assert children(g, parent)[0]["state"] == "complete"
    print("PASS  shared step, tool and token ceilings, concurrent windows, final parent inference")


def resize():
    with fixture(max_concurrent_requests=2) as g:
        (g.work / "note").write_text("old")
        resize_done, requested = threading.Event(), threading.Event()

        def reply(prompt, results, payload):
            if prompt == "first":
                if not results:
                    return call("patch", path="note", before="old", after="new")
                return text("first result")
            if prompt == "second":
                return text("second result")
            if not results:
                return call("spawn_agent", task="first")
            if len(results) == 1:
                assert resize_done.wait(8)
                requested.set()
                return call("spawn_agent", task="second")
            # After a live shrink, the second child must run inline.
            assert first(results[1])["summary"] == "second result"
            return text("done")

        model(g, reply)
        parent = g.submit("parent")
        approval = harness["awaiting_review"](g, parent)
        profiles = g.dir / "profiles.json"
        config = json.loads(profiles.read_text())
        config["one"]["max_concurrent_requests"] = 1
        tmp = profiles.with_suffix(".new")
        tmp.write_text(json.dumps(config))
        tmp.chmod(0o600)
        tmp.replace(profiles)
        resize_done.set()
        assert requested.wait(3)
        time.sleep(0.3)
        assert len(children(g, parent)) == 1 and len(g.server.requests) == 3
        g.review(approval, True)
        events = g.events(parent)
        assert events[-1]["reason"] == "complete", events
        assert [a["summary"] for a in children(g, parent)] == ["second result", "first result"]
    print("PASS  live reduction drained an active child and restored inline execution")


def capacity():
    with fixture(max_concurrent_requests=2, limits={"seconds": 40}) as g:
        blocked = threading.Barrier(3)
        release = threading.Event()

        def reply(prompt, results, payload):
            if prompt == "capacity child":
                return text("receipt")
            if not results:
                if prompt in ("root 0", "root 1"):
                    blocked.wait(6)
                    assert release.wait(10)
                return call("spawn_agent", task="capacity child")
            if len(results) == 1:
                return call("wait_agent", sessions=[first(results[0])["session"]])
            assert first(results[-1])["summary"] == "receipt"
            return text("done")

        model(g, reply, 128)
        try:
            parents = [g.submit("root 0"), g.submit("root 1")]
            blocked.wait(6)
            parents.extend(g.submit(f"root {i}") for i in range(2, 32))
            assert g.db.execute("SELECT count(*) FROM runs WHERE finished=0").fetchone() == (32,)
        finally:
            release.set()
        for parent in parents:
            events = g.events(parent)
            assert events[-1]["reason"] == "complete", events
            assert first(g.command("agents", session=parent))["summary"] == "receipt"
        assert len(g.server.requests) == 128
        assert g.db.execute("SELECT count(*) FROM runs WHERE finished=0").fetchone() == (0,)
    print("PASS  all 32 regular slots occupied, delegated work completed, every parent resumed")


if __name__ == "__main__":
    os.umask(0o077)
    reviews()
    for mode in ("parent", "tool", "early", "timeout", "restart"):
        stop(mode)
    resize()
    budget()
    capacity()
