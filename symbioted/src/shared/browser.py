"""Executed only in the gateway's disposable Linux mount and network namespaces."""
import json
import sys
from playwright.sync_api import sync_playwright

payload = json.load(sys.stdin)
with sync_playwright() as api:
    browser = api.chromium.launch(executable_path="/usr/lib/chromium/chromium",
                                  args=["--disable-background-networking", "--disable-dev-shm-usage"])
    context = browser.new_context(java_script_enabled=False, accept_downloads=False,
                                  service_workers="block", permissions=[], offline=True)
    context.route("**/*", lambda route: route.abort())
    page = context.new_page()
    page.set_default_timeout(2000)
    if payload:
        op = payload["request"]
        page.set_content(payload["html"], wait_until="domcontentloaded")
        if op["fields"]:
            form = page.locator("form")
            if form.count() != 1:
                raise ValueError("expected one form")
            if op["submit"]:
                action = form.get_attribute("action")
                if action not in (None, "", op["url"]) or (form.get_attribute("method") or "").lower() != "post":
                    raise ValueError("different form destination")
            for field in op["fields"]:
                # Rust restricts field names to ASCII letters, digits, space, dot, dash and underscore.
                entry = form.locator('[name="' + field["name"] + '"]')
                if not entry.evaluate("el => el.type === 'text' && el.tagName === 'INPUT' || el.tagName === 'TEXTAREA'"):
                    raise ValueError("text fields only")
                entry.fill(field["value"])
                if entry.input_value() != field["value"]:
                    raise ValueError("field changed")
        # Never follow page links or send page-supplied fields. Submission
        # goes through the gateway's pinned HTTPS client after this exits.
        text = page.locator("body").inner_text()
        names = page.locator("input[name],textarea[name]").evaluate_all("els => els.slice(0, 8).map(e => e.name)")
        print(("Text fields: " + json.dumps(names) + "\n" + text)[:2000], end="")
    else:
        print("ready", end="")
    browser.close()
