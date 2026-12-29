"""Optional features in the isolated shared gateway rehearsal."""
from pathlib import Path
import queue
import sqlite3
import subprocess
import threading
import time


def prompts(t):
    s = t.chat(t.ari, profile="fixture")
    t.share(s, "contribute")

    def manage(op, actor=t.ari, status=200, **args):
        return t.http("/v1/prompt", dict(session=s, action=dict(op=op, **args)), actor, status)

    def turn(*answers):
        before = len(t.requests)
        for answer in answers:
            t.replies.put(answer)
        nonlocal after
        t.submit(t.ari, s)
        events = t.collect(t.ari, s, after)
        after = events[-1]["sequence"]
        assert len(t.requests) == before + len(answers)
        return events[-1]["kind"]["reason"]

    after = 0
    choice = "Use concise replies."
    edit = ("edit_prompt", dict(preferences=[choice], reason="Shorter responses requested"))
    assert manage("show")["current"]["mode"] == "off"
    assert turn(edit) == "failed"
    assert "edit_prompt" not in str(t.requests[-1][0]["tools"])
    manage("profile", text="Owner voice")
    manage("review")
    assert turn(edit, "proposal submitted") == "complete"
    pending = manage("show")["pending"][0]
    assert choice in pending["diff"] and "Shorter" in pending["reason"]
    preview = subprocess.check_output([t.TUI, "prompt", "--client", t.root / "client.json",
                                       "--session", s, "show"], text=True)
    assert pending["id"] in preview and "+" + choice in preview
    assert not manage("show", t.sam)["pending"]
    manage("accept", t.sam, 403, id=pending["id"])
    manage("profile", t.sam, 422, text="Wrong account", actor_id="ari")
    assert manage("profile", t.sam, text="Sam only")["current"]["profile"] == "Sam only"
    assert manage("show")["current"]["profile"] == "Owner voice"
    manage("reject", id=pending["id"])
    manage("accept", status=403, id=pending["id"])
    # Accept between two calls in the same turn. Both calls must see the pin.
    assert turn(edit, "sent") == "complete"
    pending = manage("show")["pending"][0]
    before = len(t.requests)
    t.submit(t.ari, s)
    t.until(lambda: len(t.requests) > before)
    assert manage("accept", id=pending["id"])["current"]["revision"] == 3
    t.replies.put(("list", dict(path=".")))
    t.replies.put("done")
    after = t.collect(t.ari, s, after)[-1]["sequence"]
    assert all(choice not in r[0]["messages"][0]["content"] for r in t.requests[-2:])
    assert turn("new run") == "complete"
    assert choice in t.requests[-1][0]["messages"][0]["content"]
    assert choice in manage("compare", revision=2)["comparison"]["addendum"]
    assert not manage("rollback", revision=2)["current"]["addendum"]
    manage("auto", status=403, confirm=False)
    subprocess.check_call([t.TUI, "prompt", "--client", t.root / "client.json", "--session", s,
                           "auto", "--confirm"], stdout=subprocess.DEVNULL)
    assert manage("show")["current"]["revision"] == 5
    for key in ["permissions", "tools", "credentials", "budget", "mode", "actor", "profile"]:
        assert turn(("edit_prompt", dict(edit[1], **{key: "override"}))) == "failed"
        assert turn(("edit_prompt", dict(edit[1], preferences=["Change " + key]))) == "failed"
    assert turn(edit, "saved") == "complete"
    assert choice not in t.requests[-1][0]["messages"][0]["content"]
    assert manage("show")["current"]["revision"] == 6
    assert manage("rollback", revision=5)["current"]["revision"] == 7
    assert not manage("show")["current"]["addendum"]
    assert turn(edit, "saved") == "complete"
    # A call already streaming when disabled must not resurrect its write.
    before = len(t.requests)
    t.submit(t.ari, s)
    t.until(lambda: len(t.requests) > before)
    manage("off")
    t.replies.put(("edit_prompt", dict(edit[1], preferences=["Use plain language."])))
    events = t.collect(t.ari, s, after)
    assert events[-1]["kind"]["reason"] == "paused"
    after = events[-1]["sequence"]
    assert turn("off") == "complete"
    assert "edit_prompt" not in str(t.requests[-1][0]["tools"])
    assert choice not in t.requests[-1][0]["messages"][0]["content"]
    assert manage("show")["current"]["addendum"] == choice
    assert not manage("reset")["current"]["addendum"]
    assert len(manage("history")["history"]) == 10
    with sqlite3.connect(t.gateway / "shared.sqlite3") as db:
        assert db.execute("SELECT count(*) FROM prompt_pins WHERE revision=2").fetchone()[0] >= 3
    print("PASS  prompt owner isolation, pinned review, auto revision 6 rolled back to 5 as 7, disable during edit", flush=True)


def phones(t):
    phone = t.pair(t.browser)
    worker = "phone-" + phone["client"]

    def device(op, actor=phone, status=200, **kw):
        return t.http("/v1/phone", dict(op=op, **kw), actor, status)

    def sync(session, status=200):
        return t.http("/v1/sync?session=" + session, who=phone, status=status)

    def offer():
        return device("enroll", consent=True)["lease"]

    def read(lease, status):
        result = queue.Queue()

        def request():
            result.put(device("read", t.ari, status, worker=worker))

        threading.Thread(target=request, daemon=True).start()
        call = {}
        def pending():
            call.update(device("poll", lease=lease))
            return "call" in call
        t.until(pending)
        return call["call"], result

    a = t.propose(phone)
    # No event stream remains connected. Replay from the native endpoint.
    view = sync(a["session"])
    assert view["pending"] == a["call"] and "alpha" in view["target"]
    assert t.http("/v1/pending?session="+a["session"], who=phone)["body"] == a
    t.decide(phone, a, False)
    assert t.collect(t.ari, a["session"])[-1]["kind"]["reason"] == "paused"
    device("enroll", status=403, consent=True)
    t.admin("grant", "ari", "lab", worker, "member,discover,phone-file")
    device("enroll", status=403, consent=False)
    assert not t.online(t.ari, worker)
    lease = offer()
    assert t.online(t.ari, worker) and not t.online(t.sam, worker)
    device("read", t.sam, 403, worker=worker)
    call, result = read(lease, 403)
    device("disable", lease=lease)
    assert result.get(timeout=4) is None and not t.online(t.ari, worker)
    other = offer()
    device("complete", status=403, lease=lease, call=call, text="stale")
    assert "call" not in device("poll", lease=other)
    call, result = read(other, 200)
    device("complete", lease=other, call=call, text="sample")
    assert result.get(timeout=4) == {"text": "sample"}
    assert not t.online(t.ari, worker)
    lease = offer()
    call, result = read(lease, 403)
    assert result.get(timeout=5) is None  # No foreground heartbeat.
    device("poll", status=403, lease=lease)
    lease = offer()
    call, result = read(lease, 403)
    t.admin("revoke", "ari", "lab", worker, "phone-file")
    assert result.get(timeout=4) is None
    device("complete", status=403, lease=lease, call=call, text="stale")
    running = t.chat(t.ari)
    t.submit(t.ari, running)
    sync(running)
    t.admin("revoke-client", phone["client"])
    sync(running, 401)
    assert t.collect(t.ari, running)[-1]["kind"]["reason"] == "complete"
    print("PASS  native cursor, fresh review, revoke while gateway runs, foreground file consent, expiry and no replay", flush=True)


def terminals(t):
    def terminal(op, actor=t.ari, status=200, **kw):
        return t.http("/v1/terminal", dict(op=op, **kw), actor, status)
    def preview(seconds=30, status=200):
        return terminal("preview", worker="alpha", seconds=seconds, status=status)

    preview(status=403)
    t.admin("grant", "ari", "lab", "alpha", "terminal")
    assert "terminal" in t.discover(t.ari)["workers"][0]["tools"]
    assert "terminal" not in t.discover(t.sam)["workers"][0]["tools"]
    preview(121, 403)
    ordinary = t.propose(t.ari, tool=("test", dict(argv=["/usr/bin/python3", "-BS", "-m", "unittest"])))
    terminal("begin", status=403, call=ordinary["call"], consent="TERMINAL")
    t.decide(t.ari, ordinary, False)
    t.collect(t.ari, ordinary["session"])
    sock = t.root / "alpha/consent.sock"

    def begin(seconds=30, consent=b"TERMINAL\n"):
        call = preview(seconds)["grant"]["call"]
        terminal("begin", t.second, 403, call=call, consent="TERMINAL")
        terminal("begin", status=403, call=call, consent="YES")
        terminal("begin", call=call, consent="TERMINAL")
        terminal("begin", status=403, call=call, consent="TERMINAL")
        t.until(sock.exists)
        confirmation = subprocess.check_output(t.as_uid(1000) + [t.BIN, "shared", "consent", t.root/"alpha"], input=consent)
        assert b"INTERACTIVE TERMINAL" in confirmation and call.encode() in confirmation
        return call

    def child():
        for proc in Path("/proc").glob("[0-9]*/cmdline"):
            try:
                if proc.read_bytes() == b"sleep\x0097\x00":
                    return True
            except OSError:
                pass
        return False

    # Drive the actual paired terminal before testing the lower-level protocol.
    shell = subprocess.Popen([t.TUI, "terminal", "--client", t.root / "client.json",
                              "--worker", "alpha"], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    t.procs.append(shell)
    shell.stdin.write(b"TERMINAL\n")
    shell.stdin.flush()
    t.until(sock.exists)
    subprocess.check_output(t.as_uid(1000) + [t.BIN, "shared", "consent", t.root / "alpha"],
                            input=b"TERMINAL\n")
    shell.stdin.write(b"echo started; sleep 97 &\n")
    shell.stdin.flush()
    t.until(child)
    shell.stdin.write(b"/stop\n")
    shell.stdin.flush()
    assert shell.wait(timeout=4) == 0
    t.until(lambda: not child())

    refused = begin(consent=b"YES\n")
    seq = 0

    def refused_once():
        nonlocal seq
        reply = terminal("exchange", call=refused, sequence=seq, input="")
        seq += 1
        assert not reply["output"]
        return reply["closed"]

    t.until(refused_once)
    for end in ["stop", "local", "expiry", "revoke"]:
        started = time.monotonic()
        call = begin(4 if end == "expiry" else 30)
        line = "pwd; cat build.log; echo forbidden > example; sleep 97 &\n"
        terminal("exchange", call=call, sequence=0, input=line)
        terminal("exchange", status=403, call=call, sequence=0, input=line)
        output = ""
        sequence = 1
        def checked():
            nonlocal output, sequence
            answer = terminal("exchange", call=call, sequence=sequence, input="")
            sequence += 1
            output += answer["output"]
            assert not answer["closed"], output
            return child() and "/src" in output and "FAILED sample" in output
        t.until(checked, seconds=2)
        assert (t.root/"alpha-src/example").read_text() == "original\n"
        if end == "stop":
            terminal("stop", call=call)
        if end == "local":
            (t.root/"alpha/terminal.stop").touch()
        if end == "revoke":
            t.admin("revoke", "ari", "lab", "alpha", "terminal")
        if end == "expiry":
            # Renew until shortly before the wall deadline. Access ends
            # before the next mTLS tick can finish tearing down the tree.
            lifetime = started + 3
            while time.monotonic() < lifetime:
                terminal("exchange", call=call, sequence=sequence, input="")
                sequence += 1
                time.sleep(.2)
        t.until(lambda: not child(), seconds=2)
        if end == "local":
            (t.root/"alpha/terminal.stop").unlink()
            t.until(lambda: (t.root/"alpha/journal"/(call+".done")).exists())
        terminal("begin", status=403, call=call, consent="TERMINAL")
    print("PASS  terminal grant, ordinary approval refused, local consent, sandbox, stop, expiry and revocation kill descendants", flush=True)
