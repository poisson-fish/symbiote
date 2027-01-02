import { test } from "node:test"
import assert from "node:assert/strict"
import {
  splitAnswer,
  turns,
  append,
  attach,
  bytes,
  canSeeImages,
  capabilityPresetLabel,
  detectCapabilityPreset,
  effectiveTools,
  handoffIssue,
  presetCapabilities,
  profileSlug,
  toolLabel,
  webSearchStatus,
  prompt,
  chatTargets,
  nextProfile,
  revisionTargets,
  routeFor,
  stripPng,
  titleOf,
  updateView,
  type Discovery,
  type HandoffConfig,
  type Line,
  type Model,
  type Session,
  type Worker,
} from "../src/model.ts"
import { chatConnection, query, wire } from "../src/gateway.ts"

const model: Model = {
  selector: "gpu/vision",
  model: "test",
  provider: "gpu",
  origin: "offline",
  destination: "local",
  features: ["images"],
  context_tokens: 8192,
  billing_owner: "lab",
  outbound: "workspace",
}
const worker: Worker = {
  workspace_id: "binding",
  worker: "alpha",
  online: true,
  models: [model],
  image: true,
  sections: [],
  tools: [],
}
const data: Discovery = {
  agent_host: { id: "host", origin: "test" },
  workers: [worker],
  providers: [{ provider: "gpu", choices: { "gpu/vision": "pinned" } }],
}

test("chat without a workspace has an independent route and no folder grants", () => {
  const chat = { ...worker, worker: "@chat", workspace_id: "@chat", image: false }
  const machine = { ...data, chat_only: chat, workers: [] }
  assert.deepEqual(chatTargets(machine), [chat])
  assert.equal(routeFor(machine, chat, model)?.worker, "@chat")
  assert.equal(canSeeImages(chat, model), false)
  assert.deepEqual(chatTargets({ ...data, chat_only: chat }), [chat, worker])
  assert.deepEqual(chatTargets(data), [worker])
})

test("changing folders keeps the exact model or requires a new choice", () => {
  const next = { ...worker, models: [{ ...model, selector: "mock" }, model] }
  assert.equal(nextProfile(next, model.selector), model.selector)
  assert.equal(nextProfile(next, "deleted"), "")
  assert.equal(nextProfile(next), "mock")
  assert.equal(nextProfile(worker), model.selector)
  assert.equal(nextProfile({ ...worker, models: [model, { ...model, selector: "another" }] }), "")
})

test("web search is specific to the chat host, workspace, model and approval profile", () => {
  const hosted = { ...model, selector: "web-one", destination: "hosted", features: ["web_search"] }
  const local = { ...model, selector: "web-local", destination: "local", features: ["web_search"] }
  const other = { ...hosted, selector: "web-two", features: ["read"] }
  const folder = { ...worker, tools: ["search", "web_search"], models: [hosted, local, other] }
  const chat = { ...folder, worker: "@chat", workspace_id: "@chat", tools: [] }
  const machine = {
    ...data,
    workers: [folder],
    chat_only: chat,
    provider_settings: { profiles: [], presets: [], local_web_tools: true, web_tools: ["web_search"] },
  }
  const status = (w = folder, m = hosted) => webSearchStatus(machine, w, m, "restricted")!
  assert.match(status(), /Enabled/)
  assert.match(status(folder, local), /Enabled/)
  assert.match(status(chat), /Choose a workspace/)
  assert.match(status({ ...folder, tools: ["search"] }), /workspace’s tool settings/)
  assert.match(status(folder, other), /Public web/)
  assert.match(status(folder, { ...local, features: ["read"] }), /Public web/)
  assert.match(status(folder, { ...other, selector: "fleet-host/web-two" }), /machine sharing/)
  assert.match(status(folder, model), /machine sharing/)
  assert.match(status(folder, { ...local, selector: "mock" }), /supports workspace tools/)
  assert.match(status(folder, { ...hosted, subscription: "chatgpt" }), /supports workspace tools/)
  const legacyAgent = {
    ...machine,
    provider_settings: { profiles: [], presets: [], file_tools: true, web_tools: ["web_search"] },
  }
  assert.match(
    webSearchStatus(legacyAgent, folder, { ...local, features: ["read"] }, "restricted")!,
    /Update symbioted/,
  )
  assert.match(webSearchStatus(machine, folder, hosted, "read_only")!, /blocks web search/)
  const custom = { id: "private", name: "Private", revision: 1, rules: rulesFor("restricted") }
  custom.rules.search = "block"
  assert.match(webSearchStatus(machine, folder, hosted, custom)!, /blocks web search/)
  assert.match(webSearchStatus(machine, folder, local, "turbo")!, /Enabled/)
  const unconfigured = { ...machine, provider_settings: { ...machine.provider_settings, web_tools: [] } }
  assert.match(webSearchStatus(unconfigured, folder, local, "restricted")!, /chat host/)
})

test("a new session requires an online authorized pair and an exact gateway choice", () => {
  const route = routeFor(data, worker, model)!
  assert.deepEqual(route, {
    workspace_id: "binding",
    worker: "alpha",
    agent: "host",
    profile: "gpu/vision",
    choice: "pinned",
  })
  assert.equal(new URLSearchParams(query(route)).get("profile"), model.selector)
  assert.equal(routeFor({ ...data, hosting: false }, worker, model), undefined)
  assert.equal(routeFor(data, { ...worker, enabled: false }, model), undefined)
  assert.equal(routeFor(data, { ...worker, online: false }, model), undefined)
  assert.equal(routeFor(data, { ...worker, models: [] }, model), undefined)
  assert.equal(routeFor({ ...data, providers: [] }, worker, model), undefined)
  assert.equal(
    wire({ op: "open", session: "new", after: 0 }),
    '{"version":1,"body":{"op":"open","session":"new","after":0}}\n',
  )
})

test("images require a remote model, workspace disclosure and an image grant", async () => {
  assert.ok(canSeeImages(worker, model))
  assert.ok(!canSeeImages({ ...worker, image: false }, model))
  assert.ok(!canSeeImages(worker, { ...model, selector: "direct" }))
  assert.ok(!canSeeImages(worker, { ...model, outbound: "prompt_only" }))
  assert.ok(!canSeeImages(worker, { ...model, features: [] }))
  await assert.rejects(attach(new File(["data"], "a.png", { type: "image/png" }), false), /image access/)
})

test("strip ancillary PNG chunks and reject an incomplete chunk", async () => {
  const source = new Uint8Array([
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 0, 116, 69, 88, 116, 0, 0, 0, 0, 0, 0, 0, 0, 73, 69, 78, 68, 0,
    0, 0, 0,
  ])
  const actual = new Uint8Array(await stripPng(source.buffer).arrayBuffer())
  assert.deepEqual(actual, new Uint8Array([...source.slice(0, 8), ...source.slice(20)]))
  assert.throws(() => stripPng(source.slice(0, -1).buffer))
})

test("UTF-8 prompt accounting includes file labels, excludes image bytes, rejects binary", async () => {
  const part = await attach(new File(["ℵ"], "a\n.txt"), false)
  const text = prompt(" read ", [part, { name: "photo", image: new Blob(["abc"]) }])
  assert.equal(text, 'read\n\nAttached file "a.txt"\nℵ')
  assert.equal(bytes(text), text.length + 2)
  await assert.rejects(attach(new File(["a".repeat(4097)], "big.txt"), false))
  await assert.rejects(attach(new File(["a\0b"], "bin"), false))
  await assert.rejects(attach(new File([new Uint8Array([255])], "bin"), false))
})

test("view edits do not send target or permission changes", () => {
  const s: Session = {
    session: "id",
    worker: "alpha",
    profile: "gpu/vision",
    writable: true,
    active: false,
    manage: false,
    preview: "First\u202e line",
    collection: "1",
  }
  assert.equal(titleOf(s), "First line")
  assert.deepEqual(updateView(s, { pinned: true, title: "Mine" }), {
    op: "edit",
    session: "id",
    title: "Mine",
    collection: "1",
    pinned: true,
    archived: false,
  })
})

test("file activity pairs on call ID and preserves the actual read range", () => {
  const start: Line = { sequence: 1, label: "Tool", call: "read", text: "1–32" }
  const finish: Line = { sequence: 2, label: "Result", call: "read", fileTitle: "✓ Read  lib.rs  L1–2", text: "1  first\n2  second" }
  assert.deepEqual(turns([start, finish])[0].blocks, [
    { kind: "activity", steps: [{ ...finish, label: "Tool" }], approvals: [] },
  ])
  const other = { ...finish, call: "other" }
  assert.deepEqual(turns([start, other])[0].blocks, [
    { kind: "activity", steps: [start, other], approvals: [] },
  ])
})

test("coalesce only adjacent assistant deltas and bound retained activity", () => {
  const line: Line = { label: "Assistant", sequence: 1, text: "abc" }
  let lines = append([line], { ...line, text: "def", sequence: 2 })
  assert.equal(lines[0].text, "abcdef")
  for (let i = 3; i < 300; i++) lines = append(lines, { label: "Notice", text: "next", sequence: i })
  assert.equal(lines.length, 200)
  assert.equal(lines[0].sequence, 100)
})

test("revisions target complete turns through the latest reply without crossing another author", () => {
  const lines: Line[] = []
  for (const [run, actor] of [
    ["a", "ari"],
    ["b", "sam"],
    ["c", "ari"],
    ["d", "ari"],
  ]) {
    const sequence = lines.length + 1
    lines.push(
      { label: "Request", sequence, run, text: "message", turn: { actor, profile: "restricted" } },
      { label: "Assistant", sequence: sequence + 1, run, text: "reply" },
      { label: "Run", sequence: sequence + 2, run, text: "Complete" },
    )
  }
  assert.equal(revisionTargets(lines.slice(0, -1), "ari").size, 0)
  lines.push({ label: "Profile", sequence: 12, text: "Changed profile" })
  const targets = revisionTargets(lines, "ari")
  assert.deepEqual([...targets.keys()], ["d", "c"])
  assert.deepEqual(targets.get("c"), { sequence: 7, run: "c", latest: "d" })
  assert.equal(revisionTargets(lines, "sam").size, 0)
  assert.equal(revisionTargets(lines.slice(-3), "ari").size, 0)
})

test("only a leading public thinking block is separated from streamed text", () => {
  assert.deepEqual(splitAnswer("<think>progress"), { note: "progress", answer: "" })
  assert.deepEqual(splitAnswer("<think>progress</think> answer"), { note: "progress", answer: "answer" })
  assert.deepEqual(splitAnswer("quote <think>"), { answer: "quote <think>" })
  assert.deepEqual(splitAnswer("\n<thi", true), { answer: "" })
  assert.deepEqual(splitAnswer("<thi"), { answer: "<thi" })
})

test("streamed commentary stays between runs of consecutive tools in one turn", () => {
  let lines: Line[] = []
  let sequence = 0
  function emit(label: Line["label"], text: string) {
    lines = append(lines, { label, text, sequence: ++sequence })
  }
  emit("Request", "Investigate")
  emit("Assistant", "<thi")
  emit("Assistant", "nk>first</think> Checking ")
  emit("Assistant", "**files**.")
  const first = { kind: "message", note: "first", answer: "Checking **files**." }
  assert.deepEqual(turns(lines, true)[0].blocks, [first])
  emit("Tool", "list")
  emit("Result", "files")
  emit("Assistant", " \n")
  emit("Tool", "read")
  emit("Result", "contents")
  emit("Assistant", "\n<think>second</think> Testing.")
  emit("Action", "test")
  const active = turns(lines, true)[0].blocks
  assert.deepEqual(active, [
    first,
    { kind: "activity", steps: [lines[2], lines[3], lines[5], lines[6]], approvals: [] },
    { kind: "message", note: "second", answer: "Testing." },
    { kind: "activity", steps: [lines[8]], approvals: [] },
  ])
  emit("Result", "passed")
  emit("Assistant", "All done.")
  emit("Run", "Complete")
  const replay = turns(lines)
  assert.equal(replay.length, 1)
  assert.equal(replay[0].end?.text, "Complete")
  assert.deepEqual(replay[0].blocks, [
    ...active.slice(0, 3),
    { kind: "activity", steps: [lines[8], lines[9]], approvals: [] },
    { kind: "message", answer: "All done." },
  ])
})

test("a pause leaves commentary before the notice and creates no phantom tool call", () => {
  const [turn] = turns([
    { label: "Request", text: "Inspect", sequence: 1 },
    { label: "Assistant", text: "Looking.", sequence: 2 },
    { label: "Notice", text: "This call did not run.", sequence: 3 },
    { label: "Run", text: "Paused", sequence: 4 },
  ])
  assert.deepEqual(turn.blocks, [
    { kind: "message", answer: "Looking." },
    { kind: "notice", text: "This call did not run." },
  ])
})

test("scheduled feed renewal keeps the cursor, checks the target again and only sends GETs", async (t) => {
  const descriptors = ["document", "navigator"].map(
    (name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const,
  )
  t.after(() => {
    for (const [name, value] of descriptors) {
      if (value) Object.defineProperty(globalThis, name, value)
      else Reflect.deleteProperty(globalThis, name)
    }
  })
  Object.defineProperty(globalThis, "document", { configurable: true, value: { hidden: false } })
  Object.defineProperty(globalThis, "navigator", { configurable: true, value: { onLine: true } })
  let clock = 0
  t.mock.method(performance, "now", () => clock)
  const urls: string[] = []
  const frames: object[] = []
  let cursor = 0
  const connect = chatConnection(
    { actor: "ari", csrf: "test", segments: ["lab"] },
    () => assert.fail("unexpected expiration"),
    <T>(input: object) => {
      if ("op" in input && input.op === "event") cursor = 9
      return { after: cursor } as T
    },
    async (url, init) => {
      urls.push(url)
      assert.equal(init.method, "GET")
      const first = urls.length === 1
      if (first) clock += 60000
      return new Response(first ? "data: {}\n\n" : "", {
        headers: { "x-symbiote-target": first ? "ari / lab / alpha / test" : "ari / lab / beta / test" },
      })
    },
  )
  const connection = connect("lab", new AbortController().signal)
  const item = {
    session: "session",
    worker: "alpha",
    profile: "test",
    active: false,
    writable: true,
    manage: true,
  }
  await assert.rejects(
    connection.stream(item, true, (event) => frames.push(event)),
    /target changed/,
  )
  assert.deepEqual(urls, ["/v1/events?session=session&after=0", "/v1/events?session=session&after=9"])
  assert.deepEqual(frames.at(-1), { clearReview: true, clearReport: true })
})

function onlineBrowser(t: import("node:test").TestContext) {
  for (const [key, value] of [
    ["document", { hidden: false }],
    ["navigator", { onLine: true }],
  ] as const) {
    const descriptor = Object.getOwnPropertyDescriptor(globalThis, key)
    Object.defineProperty(globalThis, key, { configurable: true, value })
    t.after(() => {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor)
      else Reflect.deleteProperty(globalThis, key)
    })
  }
}

test("delegation is explicit on the current submit or revision and agent reads use the session parser", async (t) => {
  onlineBrowser(t)
  const commands: { op: string; session: string; allow_delegation?: boolean }[] = []
  const agents = [
    { session: "a", run: "x", state: "approval", title: "Update notes" },
    { session: "b", run: "y", state: "approval", machine: "GPU", title: "Run tests" },
  ]
  const connect = chatConnection(
    { actor: "ari", csrf: "csrf", segments: ["lab"] },
    () => assert.fail(),
    <T>(input: { op?: string; data?: string }) => {
      if (input.op === "disconnect") return { after: 0 } as T
      assert.equal(input.op, "agents")
      if (input.data) {
        assert.equal(input.data, "authenticated list")
        return { agents } as T
      }
      return { command: wire({ op: "agents", session: "parent" }) } as T
    },
    async (url, options) => {
      assert.equal(url, "/v1/command")
      assert.equal(new Headers(options.headers).get("X-Symbiote-CSRF"), "csrf")
      const { body } = JSON.parse(String(options.body))
      commands.push(body)
      return body.op === "agents" ? new Response("authenticated list") : new Response(wire({ type: "ready" }))
    },
  )
  const chat = connect("lab", new AbortController().signal)
  await chat.send("parent", "allow_delegation=true", "model")
  await chat.send("parent", "delegate", "model", undefined, 1, 60, 32, true)
  const edit = { sequence: 1, run: "x", latest: "x", text: "delegate" }
  await chat.send("parent", edit, "model", undefined, 1, 60, 32, true)
  await chat.send("parent", edit, "model")
  assert.deepEqual(await chat.agents(), agents)
  assert.deepEqual(commands.map((c) => c.op), ["submit", "submit", "revise", "revise", "agents"])
  assert.deepEqual(commands.map((c) => c.allow_delegation), [undefined, true, true, undefined, undefined])
  assert.ok(commands.every((c) => c.session === "parent"))
})

test("remote handoff edits travel only with a fresh approval of the original request", async (t) => {
  onlineBrowser(t)
  const config: HandoffConfig = {
    task: "Implement the report",
    workspace: { kind: "new_folder", parent: "Projects", name: "report", label: "Reports" },
    permissions: { patch: true, test: false, host: false },
  }
  assert.equal(handoffIssue(config, config.permissions), undefined)
  assert.ok(handoffIssue({ ...config, task: "a\u202eb" }, config.permissions))
  assert.ok(handoffIssue({ ...config, task: "é".repeat(2049) }, config.permissions))
  assert.ok(handoffIssue({ ...config, permissions: { ...config.permissions, host: true } }, config.permissions))
  for (const parent of ["/root", "../outside", "a//b", "a/.b"]) {
    const workspace = { kind: "new_folder" as const, parent, name: "report" }
    assert.ok(handoffIssue({ ...config, workspace }, config.permissions))
  }
  let fresh = 0
  const connect = chatConnection(
    { actor: "ari", csrf: "csrf", segments: ["lab"], confirmActions: true },
    () => assert.fail(),
    <T>(input: { op?: string; data?: string; approve?: boolean; handoff?: HandoffConfig }) => {
      if (input.op === "disconnect") return { after: 0 } as T
      assert.equal(input.op, "decide")
      assert.equal(input.data, "request " + fresh)
      assert.deepEqual(input.handoff, input.approve ? config : undefined)
      return { command: wire({ op: "decide", handoff: input.handoff }), revision: "rev" } as T
    },
    async (url, options) => {
      if (url === "/v1/pending?session=parent") return new Response("request " + ++fresh)
      assert.equal(url, "/v1/command")
      assert.equal(new Headers(options.headers).get("X-Symbiote-Revision"), "rev")
      assert.deepEqual(JSON.parse(String(options.body)).body.handoff, fresh === 1 ? config : undefined)
      return new Response(null, { status: 204 })
    },
  )
  const chat = connect("lab", new AbortController().signal)
  await chat.action("parent", true, config)
  await chat.action("parent", false, config)
  assert.equal(fresh, 2)
})

test("Turbo requests explicit opt-in only with support, and trusts only a live agent receipt", async (t) => {
  onlineBrowser(t)
  for (const verifiedTurbo of [false, true]) {
    let remaining = 60000
    const connect = chatConnection(
      { actor: "ari", csrf: "csrf", segments: ["lab"], confirmActions: true, verifiedTurbo },
      () => assert.fail(),
      <T>() => ({ after: 0 }) as T,
      async (url, options) => {
        const body = JSON.parse(String(options.body))
        if (url === "/v1/lock-turbo") {
          assert.deepEqual(body, { session: "one" })
          remaining = 0
          return new Response(null, { status: 204 })
        }
        assert.equal(url, "/v1/approval-profile")
        assert.equal(body.unlock_turbo, verifiedTurbo && body.profile === "turbo" ? true : undefined)
        return Response.json({ profile: body.profile, version: 2, turbo_ms: remaining })
      },
    )
    const chat = connect("lab", new AbortController().signal)
    assert.equal((await chat.chooseApproval("one", 1, "restricted")).turboUntil, undefined)
    const saved = await chat.chooseApproval("one", 2, "turbo")
    assert.equal(!!saved.turboUntil, verifiedTurbo)
    if (verifiedTurbo) {
      await chat.lockTurbo!("one")
      await assert.rejects(chat.chooseApproval("one", 2, "turbo"), /Turbo is locked/)
    }
  }
})

test("workspace discovery combines bounded pages from the same host", async (t) => {
  onlineBrowser(t)
  const connect = chatConnection(
    { actor: "ari", csrf: "csrf", segments: ["lab"] },
    () => assert.fail(),
    <T>() => ({ after: 0 }) as T,
    async (url) => {
      if (url === "/v1/discover") return Response.json({ ...data, next: "alpha" })
      assert.equal(url, "/v1/discover?after=alpha")
      return Response.json({ ...data, workers: [{ ...worker, worker: "beta", workspace_id: "other" }] })
    },
  )
  const list = await connect("lab", new AbortController().signal).discover()
  assert.deepEqual(
    list.workers.map((w) => w.workspace_id),
    ["binding", "other"],
  )
})

import { AuditLog, defaults, outcome, rulesFor, timeLeft, type Approval } from "../src/approvals.ts"

test("approval replay replaces pending in place, preserves turn order and exports safe status", () => {
  const log = new AuditLog()
  const session = "one"
  const lines: Line[] = [
    { sequence: 1, run: "a", label: "Request", text: "Make a change" },
    { sequence: 2, run: "a", call: "x", label: "Action", text: "patch" },
    { sequence: 3, run: "a", label: "Run", text: "Complete" },
    { sequence: 4, run: "b", label: "Request", text: "Check this" },
  ]
  const pending: Approval = {
    kind: "approval",
    actor: "ari",
    run: "a",
    call: "x",
    tool: "patch",
    target: "alpha",
    requested: 1000,
    expires: 60000,
    decision: "pending",
    outcome: "pending",
    automatic: false,
    task: false,
    profile: "restricted",
  }
  const page: Approval = { ...pending, tool: "fetch_page", decision: "approved" }
  assert.equal(outcome({ ...page, outcome: "HTTP 401 unauthorized" }), "HTTP 401 Unauthorized")
  assert.equal(outcome({ ...page, outcome: "web timeout" }), "Web request timed out")
  assert.equal(outcome({ ...page, outcome: "web DNS failed" }), "DNS lookup failed")
  assert.equal(outcome({ ...page, outcome: "web result unavailable" }), "No web result recorded")
  assert.equal(outcome({ ...page, outcome: "HTTP 403 forbidden" }), "HTTP 403 Forbidden")
  assert.equal(outcome({ ...page, outcome: "HTTP 403 challenge" }), "HTTP 403 · Site verification required")
  assert.equal(outcome({ ...page, outcome: "page cooldown" }), "Page on cooldown")
  assert.equal(outcome({ ...page, outcome: "private detail" }), "Outcome unknown")
  log.add({ session, cursor: 1, record: { kind: "turn", actor: "ari", run: "a", profile: "restricted" } })
  log.add({ session, cursor: 2, record: pending })
  assert.match(log.merge(lines)[1].text, /Awaiting approval/)
  log.add({ session, cursor: 3, record: { ...pending, decision: "denied", decided: 2000 } })
  log.add({
    session,
    cursor: 4,
    record: {
      kind: "profile",
      actor: "sam",
      previous: "restricted",
      profile: { name: "Build", revision: 2 },
      time: 3000,
      after: 3,
    },
  })
  log.add({ session, cursor: 2, record: pending })
  const merged = log.merge(lines)
  assert.deepEqual(
    merged.map((l) => l.label),
    ["Request", "Approval", "Run", "Profile", "Request"],
  )
  assert.equal(merged[0].turn?.actor, "ari")
  assert.match(merged[1].text, /Denied 1970-01-01T00:00:02.000Z · Did not run/)
  assert.match(merged[3].text, /sam switched from Restricted to Build · v2/)
  const [first, change, next] = turns(merged)
  assert.deepEqual(first.blocks, [{ kind: "activity", steps: [], approvals: [merged[1].approval] }])
  assert.equal(change.change?.actor, "sam")
  assert.equal(next.request?.text, "Check this")
  assert.equal(log.merge([{ ...lines[1], run: "another" }])[0].label, "Action")
})

test("duplicating a preset preserves the intended policy for every category", () => {
  assert.equal(rulesFor("read_only").reads, "auto")
  assert.equal(rulesFor("read_only").preferences, "block")
  assert.equal(rulesFor("restricted").files, "ask")
  assert.equal(rulesFor("unrestricted").sandbox, "configured")
  assert.ok(Object.values(rulesFor("turbo")).every((r) => r === "auto"))
})

test("review timeout defaults to five minutes and formats the time remaining", () => {
  assert.equal(defaults().approval_timeout_seconds, 300)
  assert.equal(defaults().tool_call_limit, 32)
  assert.equal(timeLeft(300), "5m 00s left")
  assert.equal(timeLeft(61), "1m 01s left")
  assert.equal(timeLeft(30), "30s left")
  assert.equal(timeLeft(3600), "1h 0m left")
})

test("profileSlug normalizes friendly model names without doubling the web- prefix", () => {
  assert.equal(profileSlug("Claude Sonnet 4.5"), "claude-sonnet-4-5")
  assert.equal(profileSlug("web-demo"), "demo")
  assert.equal(profileSlug("  my_local--model!! "), "my_local-model")
  assert.equal(profileSlug("!!!"), "")
  assert.equal(profileSlug("a".repeat(60)).length, 44)
})

test("capability presets round-trip with and without web tool support", () => {
  const webOpts = { fileTools: true, webTools: true, fetchPage: true }
  const legacyLocalOpts = { fileTools: true, webTools: false, fetchPage: true }

  const chat = presetCapabilities("chat", webOpts)
  assert.equal(detectCapabilityPreset(chat, webOpts), "chat")
  assert.equal(chat.read, false)
  assert.equal(chat.web_search, false)

  const readWeb = presetCapabilities("read_web", webOpts)
  assert.equal(readWeb.read, true)
  assert.equal(readWeb.grep, true)
  assert.equal(readWeb.web_search, true)
  assert.equal(readWeb.fetch_page, true)
  assert.equal(readWeb.patch, false)
  assert.equal(detectCapabilityPreset(readWeb, webOpts), "read_web")
  assert.equal(capabilityPresetLabel("read_web", true), "Read & Web")

  const readOnly = presetCapabilities("read_web", legacyLocalOpts)
  assert.equal(readOnly.read, true)
  assert.equal(readOnly.web_search, false)
  assert.equal(detectCapabilityPreset(readOnly, legacyLocalOpts), "read_web")
  assert.equal(capabilityPresetLabel("read_web", false), "Read only")

  const coding = presetCapabilities("coding", webOpts)
  assert.equal(coding.patch, true)
  assert.equal(coding.create, true)
  assert.equal(coding.host, true)
  assert.equal(coding.web_search, true)
  assert.equal(detectCapabilityPreset(coding, webOpts), "coding")

  assert.equal(detectCapabilityPreset({ ...coding, host: false }, webOpts), "custom")
})

test("effectiveTools computes model ∩ workspace ∩ approval and surfaces actionable blockers", () => {
  const hosted: Model = {
    ...model,
    selector: "web-claude",
    destination: "hosted",
    features: ["read", "grep", "patch", "web_search"],
  }
  const folder: Worker = {
    ...worker,
    tools: ["list", "read", "search", "grep", "patch", "web_search"],
    models: [hosted],
  }
  const chat: Worker = { ...folder, worker: "@chat", workspace_id: "@chat", tools: [] }
  const machine: Discovery = {
    ...data,
    chat_only: chat,
    workers: [folder],
    provider_settings: { profiles: [], presets: [], web_tools: ["web_search"] },
  }

  const full = effectiveTools(machine, folder, hosted, "restricted")
  assert.equal(full.mode, "tools")
  assert.deepEqual(
    full.active.map((t) => [t.id, t.approval]),
    [
      ["list", "auto"],
      ["read", "auto"],
      ["search", "auto"],
      ["grep", "auto"],
      ["patch", "ask"],
      ["web_search", "ask"],
    ],
  )
  assert.equal(full.blocked.length, 0)

  const localModel: Model = { ...hosted, selector: "web-basalt", destination: "local" }
  const localFull = effectiveTools(machine, folder, localModel, "restricted")
  assert.deepEqual(localFull.active, full.active)
  assert.equal(localFull.blocked.length, 0)

  const readOnly = effectiveTools(machine, folder, hosted, "read_only")
  assert.deepEqual(
    readOnly.active.map((t) => t.id),
    ["list", "read", "search", "grep"],
  )
  assert.deepEqual(
    readOnly.blocked.map((b) => [b.id, b.target]),
    [
      ["patch", "approval"],
      ["web_search", "approval"],
    ],
  )

  const noWorkspace = effectiveTools(machine, chat, hosted, "restricted")
  assert.equal(noWorkspace.mode, "chat_only")
  assert.equal(noWorkspace.active.length, 0)
  assert.equal(noWorkspace.blocked[0]?.id, "web_search")
  assert.equal(noWorkspace.blocked[0]?.target, "workspace")

  const recovery = effectiveTools(machine, folder, hosted, "restricted", [
    { sequence: 1, label: "Notice", text: "Unresolved action from earlier turn; read-only recovery." },
  ])
  assert.ok(recovery.blocked.some((b) => b.id === "web_search" && /interrupted action/.test(b.reason)))

  assert.equal(toolLabel("search"), "Find in file")
  assert.equal(toolLabel("web_search"), "Web search")
  assert.equal(toolLabel("runner:pytest"), "Test runner: pytest")
})
