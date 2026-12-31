"""Phase 4 browser and execution evidence. Loaded by check-shared.py in Docker."""
import base64
import json
import sqlite3
import shutil
import os
import subprocess
from urllib.parse import parse_qs, urlparse
from pathlib import Path

from cryptography.hazmat.primitives import serialization
from playwright.sync_api import sync_playwright, expect


def sign_in(h, context, page):
    # Load the fixture account's credential into a virtual platform authenticator.
    cdp = context.new_cdp_session(page)
    cdp.send("WebAuthn.enable")
    device = cdp.send("WebAuthn.addVirtualAuthenticator", {"options": dict(
        protocol="ctap2", transport="internal", hasUserVerification=True, isUserVerified=True,
        automaticPresenceSimulation=True, hasResidentKey=True)})
    key = h.ari_key.key.private_bytes(serialization.Encoding.DER, serialization.PrivateFormat.PKCS8,
                                      serialization.NoEncryption())
    cdp.send("WebAuthn.addCredential", dict(**device, credential=dict(
        credentialId=base64.b64encode(h.ari_key.id).decode(), isResidentCredential=False,
        rpId=h.HOST, privateKey=base64.b64encode(key).decode(), signCount=h.ari_key.counter)))
    response = page.goto(h.ORIGIN)
    assert "frame-ancestors 'none'" in response.headers["content-security-policy"]
    page.fill("[name=user]", "ari")
    page.click("#signin button")
    expect(page.locator("#actor")).to_have_text("ari")
    # Continue the same fixture authenticator's monotonic counter in Python.
    credential, = cdp.send("WebAuthn.getCredentials", device)["credentials"]
    h.ari_key.counter = credential["signCount"]
    cookie, = context.cookies()
    assert cookie["httpOnly"] and cookie["secure"] and cookie["sameSite"] == "Strict"
    assert not page.evaluate("document.cookie")
    return cookie["name"] + "=" + cookie["value"]


def evidence(h, approval, decision, executed):
    call = approval["call"]
    events = h.collect(h.second, approval["session"])
    with sqlite3.connect(h.gateway / "shared.sqlite3") as db:
        audit = db.execute("SELECT decision,outcome FROM approvals WHERE call=?", [call]).fetchall()
        assert audit == [(decision, "executed" if executed else "denied")], audit
        count, = db.execute("SELECT count(*) FROM calls WHERE call=?", [call]).fetchone()
        assert count == executed
    journal = h.root / "alpha/journal"
    assert (journal / call).exists() == bool(executed)
    assert (journal / (call + ".done")).exists() == bool(executed)
    results = [e["kind"]["result"] for e in events
               if e["type"] == "event" and e["kind"]["type"] == "tool_finished" and e["kind"]["call"] == call]
    outputs = [r for r in results if r["result"] == "output"]
    assert len(outputs) == executed
    if executed:
        assert outputs[0]["status"] == "exit status: 0" and "isolated-ok" in outputs[0]["text"]
    print(f"PASS  {decision}, audit={audit[0][1]}, executions={count}, recorded outputs={len(outputs)}", flush=True)


def reopen(h, playwright, session):
    # A separate browser client with a fresh cookie from the passkey fixture.
    browser = playwright.webkit.launch()
    try:
        context = browser.new_context(ignore_https_errors=True, viewport={"width":1280, "height":800})
        cookie = h.login("ari", h.ari_key).split("=", 1)[1]
        context.add_cookies([dict(name="__Host-sym", value=cookie, url=h.ORIGIN,
                                  httpOnly=True, secure=True, sameSite="Strict")])
        page = context.new_page()
        page.goto(h.ORIGIN)
        expect(page.locator("#timeline")).to_contain_text("isolated-ok")
        assert page.get_attribute("#session", "data-id") == session
        assert page.locator("article[data-kind=Result]").count() == 1
        assert not page.locator("#timeline #allow, #timeline #deny").count()
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
        page.set_viewport_size({"width":375,"height":812})
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
        fresh = context.new_page()
        fresh.goto(h.ORIGIN + "/#new")
        expect(fresh.locator("#prompt")).to_be_enabled()
        expect(fresh.locator("#session")).to_have_attribute("data-id", "")
        expect(fresh.locator("#timeline article")).to_have_count(0)
        assert not fresh.evaluate("location.hash")
        print("PASS  gateway launch opens a blank draft alongside an existing session", flush=True)
        print("PASS  separate WebKit", browser.version, "client reopened one result at desktop and phone widths", flush=True)
    finally:
        browser.close()


def vision(h, page, headers):
    # Use a separate enrolled provider with a deterministic local endpoint.
    node = h.root / "vision"
    pin = h.admin("provider-identity", directory=node)
    public = h.root / "vision.pem"
    shutil.copy(node / "identity.pem", public)
    public.chmod(0o644)
    shutil.copy(h.gateway / "identity.pem", node / "gateway.pem")
    h.private(node / "invite", h.admin("enroll-provider", "vision", public, pin))
    uid = h.admin("account-id", "ari")
    h.private(node / "profiles.json", dict(chat=dict(
        model="vision-fixture", destination="local", outbound="workspace", features=["images"],
        endpoint=f"http://127.0.0.1:{h.provider.server_port}/v1", context_tokens=8192)))
    h.private(node / "provider.json", dict(
        provider="vision", enabled=True, gateway=f"{h.IP}:{h.ws}",
        profiles=dict(chat=dict(owner=uid, billing_owner="lab")),
        grants=[dict(issuer=h.gateway_pin, account=uid, profiles=dict(chat=["lab"]))]))
    h.admin("grant-provider", "vision", "ari")
    h.admin("grant", "ari", "lab", "alpha", "model-vision/chat,image")
    h.service_files(node, 1002)
    proc = subprocess.Popen(h.as_uid(1002) + [h.PROVIDER_BIN, "shared", "connect-provider", node])
    h.procs.append(proc)
    h.until(lambda: "vision/chat" in h.discover(h.ari)["workers"][0]["profiles"])
    page.click("#reload")
    page.click("#model")
    page.locator("dialog .option").filter(has_text="vision-fixture").click()
    # Drafting works before discovery completes. Only the attachment
    # button signals that the refreshed worker and image grants are ready.
    expect(page.get_by_title("Attach text files or an image", exact=True)).to_be_enabled()
    png = page.evaluate("""() => {
        const canvas = document.createElement("canvas")
        canvas.width = canvas.height = 4
        canvas.getContext("2d").fillRect(0, 0, 4, 4)
        return canvas.toDataURL().split(",")[1]
    }""")
    page.set_input_files("input[type=file]", dict(name="sample.png", mimeType="image/png",
                                                 buffer=base64.b64decode(png)))
    expect(page.locator(".composer img")).to_be_visible()
    page.fill("#prompt", "Inspect this image")
    h.replies.put("Image accepted")
    with page.expect_response("**/v1/image") as sent:
        page.press("#prompt", "Enter")
    assert sent.value.ok
    expect(page.locator("#timeline")).to_contain_text("Image accepted")
    model_input = h.requests[-1][0]["messages"][-1]["content"]
    assert "data:image/png;base64," in str(model_input)
    session = page.get_attribute("#session", "data-id")
    assert "base64" not in str(h.collect(h.ari, session))
    h.admin("revoke", "ari", "lab", "alpha", "image")
    h.http("/v1/image", b"invalid", headers=dict(headers, Origin=h.ORIGIN,
           **{"Content-Type": "application/octet-stream", "X-Symbiote-CSRF": "bad"}), status=401)
    page.click("#reload")
    expect(page.get_by_title("Attach text files", exact=True)).to_be_enabled()
    page.set_input_files("input[type=file]", dict(name="denied.png", mimeType="image/png",
                                                 buffer=base64.b64decode(png)))
    expect(page.locator("#state")).to_contain_text("image access")
    print("PASS  browser PNG preview, gateway to enrolled provider, transient bytes, CSRF and revoked grant", flush=True)


def exercise(h, context, page, playwright):
    cookie = sign_in(h, context, page)
    cdp = context.new_cdp_session(page)
    manifest = cdp.send("Page.getAppManifest")
    assert not manifest["errors"], manifest["errors"]
    assert json.loads(manifest["data"])["display"] == "standalone"
    assert not cdp.send("Page.getInstallabilityErrors")["installabilityErrors"]
    root = context.browser.new_browser_cdp_session()
    app = {"manifestId": h.ORIGIN + "/"}
    root.send("PWA.install", dict(app, installUrlOrBundleUrl=h.ORIGIN + "/"))
    root.send("PWA.getOsAppState", app)
    print("PASS  standalone manifest and Chromium installation in a disposable profile", flush=True)
    token = h.auth("session", cookie)["csrf"]
    headers = {"Cookie": cookie, "X-Symbiote-Segment": "lab", "X-Symbiote-CSRF": token}
    h.http("/v1/sessions", headers=dict(headers, **{"X-Symbiote-CSRF": "bad"}), status=401)
    h.http("/v1/sessions", headers=dict(headers, Origin="https://other.test"), status=403)
    h.http("/v1/command", {}, headers=headers, status=403)
    assert h.http("/v1/sessions", headers=headers)["actor"] == "ari"
    print("PASS  browser passkey, secure cookie, origin and CSRF checks", flush=True)

    session = h.chat(h.ari, profile="fixture")
    fixture = h.root / "alpha-src/test_example.py"
    fixture.write_bytes(Path(__file__).with_name("phase4_fixture.py").read_bytes())
    (fixture.parent / "windows").symlink_to(h.root / "beta-src")
    h.service_files(fixture.parent, 1000)
    argv = ["/usr/bin/python3", "-BS", "-m", "unittest", "test_example"]
    tool = ("test", dict(argv=argv))
    h.replies.put(h.phase4_reply)
    h.terminal(session)
    approval = h.collect(h.ari, session, stop="approval")[-1]
    page.click("#reload")
    expect(page.locator("#allow")).to_be_visible()
    assert json.loads(page.inner_text("#detail")) == argv
    assert page.get_attribute("#session", "data-id") == session
    assert "fixture" in page.inner_text("#model")
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
    assert h.http("/v1/sessions", who=h.sam)["sessions"] == []
    h.events(h.sam, session, status=403)
    h.http("/v1/pending?session=" + session, who=h.sam, status=403)
    h.decide(h.sam, approval, status=403)
    print("PASS  real TUI turn, exact command at phone width, unauthorized list, stream, review and decision denied", flush=True)
    cursors = []

    def observe(request):
        url = urlparse(request.url)
        if url.path == "/v1/events":
            cursors.append(parse_qs(url.query)["after"][0])

    page.on("request", observe)
    context.set_offline(True)
    expect(page.locator("#allow")).to_be_hidden()
    context.set_offline(False)
    expect(page.locator("#allow")).to_be_visible()
    assert cursors and int(cursors[-1]) > 0, cursors
    assert page.locator('article[data-kind=Request]').count() == 1
    assert not (h.root / "alpha/journal" / approval["call"]).exists()
    marker = '<button id="allow">Approve once</button> [click](javascript:alert(1))'
    h.replies.put(marker)
    with page.expect_response("**/v1/command") as sent:
        page.click("#allow")
    assert sent.value.ok
    page.evaluate("dispatchEvent(new PageTransitionEvent('pagehide', {persisted:true}))")
    expect(page.locator("#session")).to_have_attribute("data-id", "")
    expect(page.locator("#timeline")).to_be_empty()
    h.decide(h.ari, approval, status=403)
    evidence(h, approval, "approved", 1)
    reopen(h, playwright, session)
    page.evaluate("dispatchEvent(new PageTransitionEvent('pageshow', {persisted:true}))")
    expect(page.locator("#timeline")).to_contain_text(marker)
    assert page.locator("#allow").count() == 0
    assert not page.locator("#timeline article[data-kind=Assistant] button, #timeline a").count()
    assert page.locator('article[data-kind=Result]').count() == 1
    page.click('[title="Session details"]')
    page.click("#inspector summary")
    expect(page.locator("#report")).to_contain_text("cpu_percent")
    h.admin("revoke", "ari", "lab", "alpha", "inspect-system")
    expect(page.locator("#report")).to_be_empty()
    page.click('[title="Close details"]')
    print("PASS  suspend, reconnect by cursor, inert Markdown and HTML, inspection cleared on revocation", flush=True)

    def select(a):
        page.click("#reload")
        page.click('[title="Show sidebar"]')
        page.click('[data-session="' + a["session"] + '"]')
        expect(page.locator("#allow")).to_be_visible()

    h.admin("grant", "ari", "lab", "alpha", "task-host:fixture")
    script = "printf 'reviewed command'"
    shell = h.propose(h.ari, tool=("shell", dict(script=script)))
    select(shell)
    expect(page.locator("#allow")).to_have_text("Approve for this task")
    expect(page.locator("#review")).to_contain_text("Full host access")
    expect(page.locator("#detail")).to_have_text(script)
    page.click("#deny")
    evidence(h, shell, "denied", 0)
    h.admin("revoke", "ari", "lab", "alpha", "task-host:fixture")
    print("PASS  worker shell, script text and single-task approval scope", flush=True)
    denied = h.propose(h.ari, tool=tool)
    select(denied)
    expect(page.locator("#allow")).to_have_text("Approve once")
    page.click("#deny")
    evidence(h, denied, "denied", 0)
    cancelled = h.propose(h.ari, tool=tool)
    select(cancelled)
    page.click("#cancel")
    evidence(h, cancelled, "cancelled", 0)
    patch = h.propose(h.ari)
    select(patch)
    expect(page.locator("#detail")).to_contain_text("+changed")
    context.set_offline(True)
    expect(page.locator("#allow")).to_be_hidden()
    (h.root / "alpha-src/example").write_text("changed by another writer")
    context.set_offline(False)
    expect(page.locator("#state")).to_contain_text("inputs changed")
    expect(page.locator("#allow")).to_be_hidden()
    h.decide(h.ari, patch, False)
    evidence(h, patch, "denied", 0)
    h.admin("grant", "ari", "lab", "alpha", "model-short")
    expired = h.propose(h.ari, tool=tool, profile="short", approval_timeout_seconds=2)
    select(expired)
    context.set_offline(True)
    evidence(h, expired, "expired", 0)
    context.set_offline(False)
    expect(page.locator("#session")).to_be_visible()
    expect(page.locator("#allow")).to_be_hidden()
    h.decide(h.ari, expired, status=403)
    page.wait_for_function("async () => !!(await navigator.serviceWorker.getRegistration())?.active")
    paths = page.evaluate("""async () => (await Promise.all((await caches.keys()).map(async name =>
        (await (await caches.open(name)).keys()).map(r => r.url)))).flat()""")
    assert sorted(urlparse(p).path for p in paths) == sorted([
        "/", "/app.js", "/signin.js", "/style.css", "/client.wasm", "/manifest.webmanifest",
        "/icon-192.png", "/icon-512.png", "/mark.png", "/geist.woff2"])
    assert not page.evaluate("localStorage.length || sessionStorage.length")
    page.click('[title="Show sidebar"]')
    page.click('[title="Create collection"]')
    page.fill('dialog input', "Browser checks")
    page.click('dialog .primary')
    page.click("#model")
    page.locator("dialog .option").filter(has_text="fixture via gateway").click()
    expect(page.locator('button[title^="Attach text files"]')).to_be_enabled()
    page.set_input_files("input[type=file]", dict(name="notes.txt", mimeType="text/plain", buffer=b"alpha from text"))
    page.fill("#prompt", "Review attachment")
    h.replies.put(r"**Reviewed** $x^2$ [bad](javascript:alert(1))")
    page.press("#prompt", "Enter")
    expect(page.locator("#timeline strong").filter(has_text="Reviewed")).to_be_visible()
    expect(page.locator("#timeline math")).to_have_count(1)
    assert not page.locator("#timeline a").count()
    assert "alpha from text" in h.requests[-1][0]["messages"][-1]["content"]
    library = h.http("/v1/sessions", headers=headers)
    group = library["collections"][0]["id"]
    chat = library["sessions"][0]
    assert chat["collection"] == group and chat["profile"] == "fixture"
    personal = dict(headers, Origin=h.ORIGIN, **{"X-Symbiote-Segment": "personal"})
    assert not h.http("/v1/sessions", headers=personal)["collections"]
    h.http("/v1/organize", dict(op="remove", id=group), headers=personal, status=403)
    h.http("/v1/organize", dict(op="remove", id=group), headers=headers, status=403)
    h.http("/v1/organize", dict(op="remove", id=group), who=h.ari, status=403)
    page.click('[title="Session options"]')
    page.fill("dialog input", "Reviewed text")
    page.click("dialog form button")
    page.click('[title="Session options"]')
    page.get_by_text("Pin session", exact=True).click()
    page.click('[title="Share session"]')
    page.fill("dialog input", "sam")
    page.click("dialog .primary")
    expect(page.locator("dialog")).to_have_count(0)
    shared, = h.http("/v1/sessions", who=h.sam)["sessions"]
    assert "title" not in shared and shared["session"] == chat["session"]
    h.submit(h.sam, chat["session"], status=403)
    page.reload()
    expect(page.locator(".bar")).to_contain_text("Reviewed text")
    expect(page.locator("#timeline math")).to_have_count(1)
    assert h.http("/v1/sessions", headers=headers)["sessions"][0]["pinned"]
    page.click('[title="Session details"]')
    expect(page.locator(".details")).to_contain_text("Last completed turn")
    page.click('[title="Close details"]')
    print("PASS  named, pinned, segmented workspace, read-only share and replay with usage", flush=True)
    print("PASS  browser workspace, pinned profile, UTF-8 upload, Markdown, math and inert unsafe links", flush=True)
    vision(h, page, headers)
    h.admin("revoke", "ari", "lab", "alpha", "read")
    expect(page.locator("#session")).to_have_attribute("data-id", "")
    expect(page.locator("#timeline")).to_be_empty()
    assert not h.http("/v1/sessions", headers=headers)["sessions"]
    page.click('[title="Show sidebar"]')
    page.click(".account")
    page.locator("dialog").get_by_text("Sign out", exact=True).click()
    expect(page.locator("#signin")).to_be_visible()
    h.http("/v1/sessions", headers=headers, status=401)
    print("PASS  stale input, expiry offline, shell-only cache and logout revocation", flush=True)


def run(h):
    with sync_playwright() as p:
        # Trust only the disposable leaf in a fresh NSS database. Real
        # Chromium installability checks need a secure, non-incognito origin.
        nss = h.root / ".pki/nssdb"
        nss.mkdir(parents=True)
        certutil = ["certutil", "-d", "sql:" + str(nss)]
        subprocess.run(certutil + ["-N", "--empty-password"], check=True)
        subprocess.run(certutil + ["-A", "-n", "fixture", "-t", "P,,", "-i",
                                   h.gateway / "https.pem"], check=True)
        context = p.chromium.launch_persistent_context(
            h.root / "chrome", executable_path="/usr/bin/chromium", env=dict(os.environ, HOME=str(h.root)),
            args=["--no-sandbox", "--no-proxy-server"], is_mobile=True, has_touch=True,
            viewport={"width":390, "height":844})
        page = context.pages[0]
        page.set_default_timeout(8000)
        errors = []
        page.on("pageerror", lambda e: errors.append(str(e)))
        print("Chromium", context.browser.version, "390x844 touch emulation on Linux", flush=True)
        try:
            exercise(h, context, page, p)
            assert not errors, errors
        finally:
            if errors:
                print("Browser errors", errors, flush=True)
            context.close()
