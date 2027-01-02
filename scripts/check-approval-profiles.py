#!/usr/bin/env python3
"""Exercise a local gateway, worker and synthetic model in a disposable Chrome profile."""

import hashlib
import json
import os
import queue
import runpy
import sqlite3
import tempfile
import threading
import time
import uuid
from contextlib import ExitStack
from http.client import HTTPConnection
from http.server import ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright

tool = runpy.run_path("scripts/check-setup.py")
provider = runpy.run_path("scripts/check-provider.py")
os.umask(0o077)
with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
    root = Path(tmp).resolve()
    server = ThreadingHTTPServer(("127.0.0.1", 0), provider["Handler"])
    server.requests = []
    server.replies = queue.Queue()
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.server_close)
    stack.callback(server.shutdown)
    work = root / "work"
    work.mkdir()
    fixture = work / "fixture.txt"
    fixture.write_text("original")
    gateway = root / "gateway"
    g = tool["setup"](stack, "gateway", gateway)
    g("initialize", network="local", owner="ari")
    g("local_workspace", worker="demo", workspace=str(work))
    p = next(gateway.glob("workspace-*/worker.json"))
    p.write_text(json.dumps(dict(json.loads(p.read_text()), patch=True, execution="host", approval="task")))
    prof = dict(
        endpoint=f"http://127.0.0.1:{server.server_port}/v1",
        model="test",
        destination="local",
        outbound="workspace",
        features=["read", "host", "patch", "replay"],
        context_tokens=16384,
        limits=dict(seconds=3),
    )
    g("profile", id="one", owner="ari", daily_runs=40, profile=prof)
    g("grant", actor="ari", segment="lab", model="one", worker="demo", execution="host", approval="task")
    tool["run"]("grant", gateway, "ari", "lab", "demo", "patch")
    key = uuid.uuid4().hex
    db = sqlite3.connect(gateway / "shared.sqlite3", isolation_level=None)
    stack.callback(db.close)
    db.execute(
        "insert into clients values('test', ?, 'ari','test','lab',9223372036854775807)",
        (hashlib.sha256(key.encode()).hexdigest(),),
    )
    url = urlsplit(g("info")["origin"])
    proc = tool["start"](stack, "serve", gateway)
    # Seed one existing chat via the terminal protocol.
    for _ in range(100):
        if proc.poll() is not None:
            raise RuntimeError("gateway stopped")
        conn = HTTPConnection("127.0.0.1", url.port, timeout=6)
        try:
            body = dict(op="open", session="new", after=0)
            conn.request(
                "POST",
                "/v1/command?worker=demo&profile=one",
                json.dumps(dict(version=1, body=body)) + "\n",
                {"Host": url.netloc, "Authorization": "Bearer " + key, "Content-Type": "application/json"},
            )
            response = conn.getresponse()
            if response.status == 200:
                assert json.loads(response.read())["body"]["session"]
                break
        except ConnectionRefusedError:
            pass
        finally:
            conn.close()
        time.sleep(0.05)
    else:
        raise RuntimeError("gateway did not open a chat")

    # Authenticate a disposable local browser without a passkey ceremony.

    browserkey = uuid.uuid4().hex + uuid.uuid4().hex
    db.execute(
        "insert into clients values('web', ?, 'ari','nexus-browser',NULL,9223372036854775807)",
        (hashlib.sha256(browserkey.encode()).hexdigest(),),
    )

    browser = stack.enter_context(sync_playwright()).chromium.launch(
        channel=os.getenv("SYMBIOTE_BROWSER_CHANNEL", "chrome")
    )
    stack.callback(browser.close)
    context = browser.new_context(viewport={"width": 1280, "height": 870})
    context.add_cookies(
        [dict(name="__Host-sym", value=browserkey, domain=url.hostname, path="/", secure=True, httpOnly=True)]
    )
    page = context.new_page()
    page.set_default_timeout(7000)
    page.goto(url.geturl())
    peer = context.new_page()
    peer.goto(url.geturl())
    other = peer.get_by_label("Approval profile", exact=True)
    expect(other).to_have_value("Restricted")
    pick = page.get_by_label("Approval profile", exact=True)
    pick.wait_for(state="attached")
    expect(pick).to_have_value("Restricted")

    def send(text):
        page.locator("#prompt:enabled").fill(text)
        expect(page.get_by_role("button", name="Send message", exact=True)).to_be_enabled()
        page.press("#prompt", "Enter")

    # Hold back the next inference while checking that earlier text and
    # expanded groups survive live updates and the completed turn replays.
    timeline = page.locator("#timeline")
    messages = timeline.locator("[data-kind=Assistant]")
    summaries = timeline.locator(".activity > summary")
    server.replies.put(
        provider["event"]({"content": "<thi"})
        + provider["event"]({"content": "nk>First note</think>Checking **files**."})
        + provider["tool"]("list", '{"path":"."}')
    )
    server.replies.put(provider["tool"]("read", '{"path":"fixture.txt","start":1,"count":1}'))
    send("inspect files")
    expect(messages).to_have_text(["Checking files."])
    expect(messages.locator("strong")).to_be_visible()
    expect(summaries).to_contain_text(["Thinking", "2 tool calls"])
    summaries.nth(1).click()
    server.replies.put(
        provider["event"]({"content": "<think>Second note</think>Looking for matches."})
        + provider["tool"]("search", '{"path":"fixture.txt","query":"original"}')
    )
    expect(messages.last).to_have_text("Looking for matches.")
    expect(timeline.locator(".activity[open] [data-kind=Tool]")).to_have_count(2)
    server.replies.put(provider["text"]("Finished inspecting."))
    for replay in (False, True):
        if replay:
            page.reload()
        expect(messages).to_have_text(["Checking files.", "Looking for matches.", "Finished inspecting."])
        expect(timeline.locator(".activity > summary, [data-kind=Assistant]")).to_contain_text(
            [
                "Thinking",
                "Checking files.",
                "2 tool calls",
                "Thinking",
                "Looking for matches.",
                "1 tool call",
                "Finished inspecting.",
            ]
        )
        expect(timeline.locator("[data-kind=Request]")).to_have_count(1)
        expect(timeline.locator("[data-kind=Tool]")).to_have_count(3)
        assert "<think>" not in timeline.text_content()
    print("PASS live commentary, consecutive tools, independent thinking blocks and replay")

    server.replies.put(provider["text"]("Inspecting now.<tool_call>hidden-arguments</tool_call>"))
    send("check malformed tool output")
    expect(timeline).to_contain_text("This call did not run.")
    expect(messages.last).to_have_text("Inspecting now.")
    expect(timeline.locator("[data-kind=Tool]")).to_have_count(3)
    assert "hidden-arguments" not in timeline.text_content()
    print("PASS progress survives a paused tool request without showing raw arguments")

    server.replies.put(
        provider["tool"]("shell", json.dumps(dict(script="printf fixture-private-command > result")))
    )
    server.replies.put(provider["text"]("Completed automatically"))
    pick.select_option(value="Turbo")
    page.locator("[data-kind=Profile]").filter(has_text="Turbo").wait_for()
    expect(other).to_have_value("Turbo")
    peer.close()
    send("do something")
    records = page.locator("[data-kind=Approval]")
    expect(records).to_have_count(1)
    expect(records.first).to_contain_text("Auto-approved")
    expect(records.first).to_contain_text("Succeeded")
    assert (work / "result").read_text() == "fixture-private-command"
    assert not page.locator("#review").count()
    expect(summaries.last).to_contain_text("1 tool call")
    assert "fixture-private-command" not in page.locator("#timeline").text_content()
    print("PASS automatic command with no prompts")

    def propose(before, after):
        server.replies.put(
            provider["tool"]("patch", json.dumps(dict(path=fixture.name, before=before, after=after)))
        )
        server.replies.put(provider["text"]("Updated file"))
        send("update the sample")

    propose("original", "private-auto-change")
    expect(records).to_have_count(2)
    expect(records.last).to_contain_text("Auto-approved")
    expect(records.last).to_contain_text("Applied")
    assert fixture.read_text() == "private-auto-change"
    pick.select_option(value="Restricted")
    page.locator("[data-kind=Profile]").filter(has_text="switched from Turbo to Restricted").wait_for()
    server.replies.put(
        provider["event"]({"content": "I'll request approval."})
        + provider["tool"]("shell", json.dumps(dict(script="printf hidden > denied")))
    )
    send("try next")
    page.set_viewport_size(dict(width=375, height=800))
    page.locator("#deny").wait_for()
    expect(messages.last).to_have_text("I'll request approval.")
    expect(summaries.last).to_contain_text("Waiting for approval")
    expect(summaries.last).to_contain_text("1 tool call")
    expect(timeline.locator("#review")).to_have_count(1)
    expect(page.locator("#deny")).to_be_in_viewport()
    expect(page.locator("#allow")).to_have_text("Approve once")
    expect(page.locator("#detail")).to_contain_text("printf hidden")
    assert db.execute("SELECT expires_ms-proposed_ms FROM approvals WHERE decision='pending'").fetchone() == (
        300000,
    )
    page.click("#deny")
    page.set_viewport_size(dict(width=1280, height=870))
    expect(records).to_have_count(3)
    expect(records.nth(2)).to_contain_text("Denied")
    assert not (work / "denied").exists()
    propose("private-auto-change", "private-reviewed-change")
    expect(page.locator("#detail")).to_contain_text("private-reviewed-change")
    page.click("#allow")
    expect(records).to_have_count(4)
    expect(records.last).to_contain_text("Approved")
    expect(records.last).to_contain_text("Applied")
    assert fixture.read_text() == "private-reviewed-change"
    page.reload()
    expect(records).to_have_count(4)
    records.last.locator("summary").click()
    expect(records.last).to_contain_text("Workspace")
    assert records.last.locator("time[datetime]").count() >= 3
    assert "private-reviewed-change" not in page.locator("#timeline").text_content()
    assert "private-auto-change" not in page.locator("#timeline").text_content()
    expect(records.first).to_contain_text("Auto-approved")
    expect(records.nth(2)).to_contain_text("Denied")
    assert "printf hidden" not in page.locator("#timeline").text_content()
    activity = timeline.locator("details.activity").filter(has_text="✓ Edited").last
    activity.locator(":scope > summary").click()
    diff = activity.locator("details").filter(has_text="✓ Edited")
    diff.locator("summary").click()
    expect(diff.locator("pre")).to_contain_text("+private-reviewed-change")
    diff.locator("summary").click()
    expect(diff.locator("pre")).to_have_count(0)
    assert pick.input_value() == "Restricted"
    print("PASS cross-tab switch, automatic and reviewed patches, denied command and redacted replay")
    pick.select_option(value="Read Only")
    server.replies.put(provider["text"]("read-only answer"))
    send("list")
    page.get_by_text("read-only answer", exact=True).wait_for()
    assert not any(
        t["function"]["name"] == "shell" for t in json.loads(server.requests[-1][0]).get("tools", [])
    )
    print("PASS Read Only filters tools")
    page.click(".account")
    limit = page.get_by_label("Tool calls per turn", exact=True)
    unlimited = page.get_by_role("checkbox", name="No limit", exact=True)
    save_limit = page.get_by_role("button", name="Save limit", exact=True)
    expect(limit).to_have_value("32")
    limit.fill("1")
    save_limit.click()
    expect(save_limit).to_be_disabled()
    expect(limit).to_be_enabled()
    page.keyboard.press("Escape")
    page.reload()
    page.click(".account")
    expect(limit).to_have_value("1")
    page.keyboard.press("Escape")
    for no_limit in (False, True):
        if no_limit:
            page.click(".account")
            unlimited.check()
            save_limit.click()
            expect(save_limit).to_be_disabled()
            expect(unlimited).to_be_enabled()
            page.keyboard.press("Escape")
        server.replies.put(provider["tool"]("list", '{"path":"."}'))
        answer = "unlimited listing" if no_limit else "limited listing"
        server.replies.put(provider["text"](answer))
        page.get_by_text("read-only answer", exact=True).wait_for()
        page.locator("#prompt:enabled").fill("list again")
        page.locator('[title="Send message"]:enabled').wait_for()
        page.press("#prompt", "Enter")
        page.get_by_text(answer, exact=True).wait_for()
        assert bool(json.loads(server.requests[-1][0]).get("tools")) == no_limit
    page.click(".account")
    expect(unlimited).to_be_checked()
    page.keyboard.press("Escape")
    page.reload()
    page.get_by_text("unlimited listing", exact=True).wait_for()
    page.click(".account")
    expect(unlimited).to_be_checked()
    print("PASS tool limit defaults to 32, persists and applies to the next turn, including no limit")
    timeout = page.get_by_label("Approval timeout", exact=True)
    expect(timeout).to_have_value("300")
    timeout.select_option("0")
    expect(timeout).to_have_value("0")
    page.get_by_role("button", name="New profile").click()
    page.get_by_label("Profile name").fill("Build")
    page.get_by_label("Host commands").select_option("auto")
    page.get_by_role("button", name="Save profile").click()
    page.get_by_title("Edit Build").wait_for()
    default = page.get_by_label("Default for new chats")
    default.select_option("turbo")
    page.get_by_role("button", name="Enable Turbo by default").click()
    expect(default).to_have_value("turbo")
    page.keyboard.press("Escape")
    expect(pick).to_have_value("Read Only")
    pick.select_option(label="Build · v1")
    page.locator("[data-kind=Profile]").filter(has_text="Build").wait_for()
    page.click(".account")
    page.get_by_title("Edit Build").click()
    page.get_by_label("Host commands").select_option("block")
    page.get_by_role("button", name="Save profile").click()
    page.get_by_title("Edit Build").wait_for()
    page.keyboard.press("Escape")
    expect(pick.locator("option:checked")).to_have_text("Build · v1")
    server.replies.put(provider["tool"]("shell", json.dumps(dict(script="printf custom > pinned"))))
    server.replies.put(provider["text"]("Custom profile command completed"))
    send("use saved settings")
    expect(records).to_have_count(5)
    expect(records.last).to_contain_text("Auto-approved")
    expect(records.last).to_contain_text("Build · v1")
    expect(records.last).to_contain_text("Succeeded")
    assert (work / "pinned").read_text() == "custom"
    pick.select_option(label="Build · v2")
    server.replies.put(provider["text"]("updated profile answer"))
    send("check tools")
    page.get_by_text("updated profile answer", exact=True).wait_for()
    assert not any(
        t["function"]["name"] == "shell" for t in json.loads(server.requests[-1][0]).get("tools", [])
    )
    print("PASS pinned custom revision, automatic commands and explicit switch to updated rules")
    pick.select_option(value="Unrestricted")
    for filename in ["first", "second"]:
        server.replies.put(provider["tool"]("shell", json.dumps(dict(script=f"printf ok > {filename}"))))
    server.replies.put(provider["text"]("Finished task"))
    send("follow configured command approvals")
    expect(page.locator("#allow")).to_have_text("Approve for this task")
    expect(page.locator("#review")).to_contain_text("No limit")
    # Outlast both the run budget and the initial worker lease, then
    # revalidate the command from a new page before approving.
    time.sleep(3.2)
    page.reload()
    expect(page.locator("#review")).to_contain_text("No limit")
    page.click("#allow")
    expect(records).to_have_count(7)
    expect(records.nth(5)).to_contain_text("Approved for task")
    expect(records.last).to_contain_text("Auto-approved")
    expect(records.last).to_contain_text("Succeeded")
    assert (work / "first").read_text() == (work / "second").read_text() == "ok"
    print("PASS five-minute default, no-limit review across reconnect and resumed execution")
    print("PASS Unrestricted follows configured command policy and logs each automatic decision")
    page.click(".account")
    expect(timeout).to_have_value("0")
    timeout.select_option("30")
    expect(timeout).to_have_value("30")
    page.keyboard.press("Escape")
    server.replies.put(provider["tool"]("shell", json.dumps(dict(script="printf stale > expired"))))
    send("wait for expiry")
    expect(page.locator("#allow")).to_be_visible()
    assert db.execute("SELECT expires_ms-proposed_ms FROM approvals WHERE decision='pending'").fetchone() == (
        30000,
    )
    expect(records.last).to_contain_text("Expired", timeout=36000)
    expect(page.locator("#timeline")).to_contain_text("Action denied, unavailable, expired or changed.")
    assert "Run time limit reached" not in page.locator("#timeline").text_content()
    assert not (work / "expired").exists()
    print("PASS changed account timeout expires safely in existing chat")
    page.set_viewport_size(dict(width=375, height=800))
    assert page.evaluate("document.documentElement.scrollWidth<=innerWidth")
    page.goto(url.geturl() + "/#new")
    page.reload()
    expect(pick).to_have_value("Turbo")
    print("PASS custom profile, history change and warning, new Turbo default")

    # Work in the new chat so the previous approval history stays intact.
    page.set_viewport_size(dict(width=1280, height=870))
    page.click("#model")
    page.locator("dialog .option").filter(has_text="one via gateway").click()
    pick.select_option(value="Restricted")
    for question, answer in [("keep this", "first reply"), ("old question", "old reply"), ("later", "tail reply")]:
        server.replies.put(provider["text"](answer))
        send(question)
        expect(messages.last).to_have_text(answer)
    session = page.locator("#session").get_attribute("data-id")
    peer = context.new_page()
    peer.goto(url.geturl())
    expect(peer.locator("#timeline")).to_contain_text("tail reply")
    page.fill("#prompt", "unsent draft")
    edit = page.get_by_title("Edit message", exact=True)
    edit.nth(1).click()
    field = page.get_by_role("textbox", name="Edit message")
    expect(field).to_have_value("old question")
    field.fill("é" * 2049)
    save = page.get_by_role("button", name="Save & regenerate")
    expect(save).to_be_disabled()
    field.press("Escape")
    expect(messages).to_have_count(3)
    edit.nth(1).click()
    field.fill("new question")
    expect(timeline).to_contain_text("All later messages will be removed")
    server.replies.put(provider["text"]("replacement reply"))
    save.click()
    expect(messages).to_have_text(["first reply", "replacement reply"])
    expect(peer.locator("[data-kind=Assistant]")).to_have_text(["first reply", "replacement reply"])
    expect(page.locator("#prompt")).to_have_value("unsent draft")
    expect(page.locator("#session")).to_have_attribute("data-id", session)
    payload = server.requests[-1][0]
    assert b"first reply" in payload and b"new question" in payload
    assert all(value not in payload for value in (b"old question", b"old reply", b"tail reply", b"unsent draft"))
    server.replies.put(provider["text"]("fresh reply"))
    page.once("dialog", lambda dialog: dialog.accept())
    page.get_by_title("Regenerate response").last.click()
    expect(messages).to_have_text(["first reply", "fresh reply"])
    expect(timeline.locator("[data-kind=Request]")).to_have_count(2)
    expect(page.locator("#prompt")).to_have_value("unsent draft")
    assert b"replacement reply" not in server.requests[-1][0]
    assert json.loads(payload)["messages"] == json.loads(server.requests[-1][0])["messages"]
    page.reload()
    expect(messages).to_have_text(["first reply", "fresh reply"])
    print("PASS in-place edits, replay in another tab, unchanged draft and exact regeneration context")

    options = page.get_by_title("Session options")
    options.click()
    page.get_by_text("Archive session", exact=True).click()
    entry = page.locator(f'[data-session="{session}"]')
    expect(entry).to_have_count(0)
    page.reload()
    expect(entry).to_have_count(0)
    page.get_by_role("button", name="Archived", exact=True).click()
    page.get_by_title("Restore session").click()
    entry.click()
    expect(messages).to_have_text(["first reply", "fresh reply"])
    options.click()
    remove = page.get_by_text("Delete session", exact=True)
    page.once("dialog", lambda dialog: dialog.dismiss())
    remove.click()
    expect(remove).to_be_visible()
    page.once("dialog", lambda dialog: dialog.accept())
    remove.click()
    expect(entry).to_have_count(0)
    expect(page.locator("#session")).to_have_attribute("data-id", "")
    expect(peer.locator("#timeline [data-kind=Request]")).to_have_count(0)
    for table in ("scopes", "events", "chat_views", "session_profiles"):
        assert not db.execute(f"SELECT 1 FROM {table} WHERE session=?", (session,)).fetchone()
    assert db.execute("SELECT count(*) FROM runs WHERE session=?", (session,)).fetchone() == (5,)
    print("PASS archive, restore, cancel deletion and delete across tabs with quota records intact")

    # A prompt is not consent. The separate edit control applies to that
    # revision only. Exercise the real parser, browser, gateway and worker.
    peer.close()
    page.click("#model")
    page.locator("dialog .option").filter(has_text="one via gateway").click()
    pick.select_option(value="Restricted")
    delegate = page.locator("#allow-delegation")
    expect(delegate).not_to_be_checked()
    server.replies.put(provider["text"]("Ordinary response"))
    send("Please spawn_agent and allow_delegation")
    expect(messages.last).to_have_text("Ordinary response")

    def can_spawn():
        tools = json.loads(server.requests[-1][0]).get("tools", [])
        return any(t["function"]["name"] == "spawn_agent" for t in tools)

    assert not can_spawn()
    edit.last.click()
    page.locator("#edit-allow-delegation").check()
    server.replies.put(provider["text"]("Revised with delegation enabled"))
    save.click()
    expect(messages.last).to_have_text("Revised with delegation enabled")
    assert can_spawn()
    expect(delegate).not_to_be_checked()
    server.replies.put(provider["text"]("Ordinary again"))
    send("another message")
    expect(messages.last).to_have_text("Ordinary again")
    assert not can_spawn()

    def delegate_patch():
        server.replies.put(provider["tool"]("spawn_agent", json.dumps(dict(task="Update the fixture"))))
        server.replies.put(provider["tool"]("patch", json.dumps(
            dict(path=fixture.name, before=fixture.read_text(), after="delegated patch"))))
        delegate.check()
        send("request a reviewed change")
        pending = page.locator('button[data-agent][data-state="approval"]')
        expect(pending).to_have_count(1)
        expect(page.locator("#subagents-toggle")).to_contain_text("1 approval required")
        expect(timeline.locator(".activity > summary").last).to_contain_text("Subagent needs approval")
        if page.locator("#subagents-toggle").get_attribute("aria-expanded") == "false":
            page.click("#subagents-toggle")
        expect(pending).to_contain_text("Update the fixture")
        pending.click()
        expect(page.locator("#detail")).to_contain_text("delegated patch")
        expect(delegate).to_have_count(0)
        expect(pick).to_have_count(0)
        assert not can_spawn()

    page.set_viewport_size(dict(width=375, height=800))
    delegate_patch()
    assert page.evaluate("document.documentElement.scrollWidth<=innerWidth")
    expect(page.locator("#allow")).to_be_in_viewport()
    page.click("#cancel")
    expect(page.locator("#review")).to_have_count(0)
    server.replies.put(provider["text"]("Agent stopped"))
    page.click("#back-to-parent")
    expect(messages.last).to_have_text("Agent stopped")
    expect(page.locator('[data-state="cancelled"]')).to_have_count(1)
    assert fixture.read_text() == "private-reviewed-change"
    expect(delegate).not_to_be_checked()
    delegate_patch()
    server.replies.put(provider["text"]("Child changed the file"))
    server.replies.put(provider["text"]("Parent resumed"))
    page.click("#allow")
    expect(messages.last).to_have_text("Child changed the file")
    assert fixture.read_text() == "delegated patch"
    server.replies.put(provider["text"]("Child followed up"))
    send("one more instruction")
    expect(messages.last).to_have_text("Child followed up")
    assert not can_spawn()
    page.click("#back-to-parent")
    expect(messages.last).to_have_text("Parent resumed")
    expect(delegate).not_to_be_checked()
    page.reload()
    expect(messages.last).to_have_text("Parent resumed")
    page.click("#subagents-toggle")
    expect(page.locator('[data-state="complete"]')).to_contain_text("Child followed up")
    expect(page.locator('[data-state="cancelled"]')).to_have_count(1)
    expect(timeline).not_to_contain_text("one more instruction")
    print("PASS explicit send and edit, child approval, cancellation, follow-up, parent return and reload")
