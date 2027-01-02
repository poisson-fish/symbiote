import { defaults, changeText, approvalText, type Approval, type ProfileChange } from "./approvals"
// A separate in-memory session library per demo gateway.
import type { Account, Connect, Discovery, Library, Line, Model } from "./model"

export function sample(origin = "https://gateway.local", exampleSessions = true) {
  const account: Account = { actor: "Alex Morgan", segments: ["engineering"], csrf: "" }
  const models: Model[] = [
    {
      selector: "atlas/sonnet",
      provider: "atlas",
      model: "Claude Sonnet 4.5",
      origin: "api.anthropic.com",
      destination: "hosted",
      features: ["read", "patch", "test", "images"],
      context_tokens: 200000,
      outbound: "workspace",
      billing_owner: "engineering",
    },
    {
      selector: "gpu/qwen",
      provider: "gpu",
      model: "Qwen3 Coder",
      origin: "localhost",
      destination: "local",
      features: ["read", "patch"],
      context_tokens: 32768,
      outbound: "workspace",
      billing_owner: "gateway",
    },
    {
      selector: "chat",
      provider: "gateway",
      model: "GPT-5",
      origin: "api.openai.com",
      destination: "hosted",
      features: ["usage"],
      context_tokens: 128000,
      outbound: "prompt_only",
      billing_owner: "gateway",
    },
  ]
  const data: Discovery = {
    agent_host: { origin, id: "preview" },
    providers: models.map((m) => ({ provider: m.provider, choices: { [m.selector]: m.selector } })),
    workers: [
      { worker: "symbiote", label: "Symbiote", machine: "dev-mac" },
      { worker: "build-tools", label: "Build tools", machine: "build-worker" },
      { worker: "website", label: "Website", machine: "studio-pc" },
      { worker: "nexus", label: "Nexus", machine: "dev-mac" },
    ].map(({ worker, label, machine }, i) => ({
      workspace_id: worker,
      worker,
      label,
      machine,
      models,
      online: i !== 2,
      sections: ["system", "tasks"],
      image: true,
      tools: ["search", "read", "patch", "test"],
    })),
  }
  const collections = ["Inventory", "Data pipeline", "Playground"].map((label, i) => ({
    label,
    id: String(i + 1),
    worker: data.workers[i % 2].worker,
  }))
  const titles = [
    "Optimize session queries",
    "Review the auth flow",
    "Design a worker pool",
    "Fix flaky integration tests",
    "Streaming API design",
    "Explain cosine similarity",
    "Update the README",
  ]
  const library: Library = {
    approval_settings: defaults(),
    collections,
    sessions: titles.map((title, i) => ({
      session: "sample-" + i,
      owned: true,
      generation: 0,
      latest: "sample-run-" + i,
      approval: { version: 1, profile: "restricted" },
      title,
      collection: collections[i % 3].id,
      worker: collections[i % 3].worker,
      profile: models[i % 3].selector,
      active: false,
      writable: true,
      manage: false,
      pinned: i === 1,
    })),
  }
  const replies = [
    [
      "Can you check why the session list is slow and suggest a fix?",
      "The bottleneck is the sort in `listSessions()`. SQLite scans every session in the collection.\n\n**Add a composite index** to read the newest sessions in order and stop after 50 rows.\n\n```sql\nCREATE INDEX idx_sessions_workspace_updated\nON sessions (workspace_id, updated_at DESC);\n\nSELECT id, title, updated_at\nFROM sessions\nWHERE workspace_id = ?\nORDER BY updated_at DESC\nLIMIT 50;\n```\n\nRun `EXPLAIN QUERY PLAN` again to verify that SQLite uses the index without a temporary sort.",
    ],
    [
      "What should we check during a passkey review?",
      "Check the **origin**, challenge lifetime, and session expiry. Verify that sign-out also revokes the server session.",
    ],
    [
      "How should we queue worker jobs?",
      "Use a bounded queue per worker. Expose queue depth and cancellation to the person who started the run.",
    ],
    [
      "How can we avoid timing failures in tests?",
      "Wait for a specific event or UI state. Avoid fixed delays that depend on machine speed.",
    ],
    [
      "Summarize the streaming API.",
      "| Event | Purpose |\n| --- | --- |\n| Delta | Append text |\n| Ready | Enable actions |\n| Finished | Report usage |",
    ],
    [
      "Explain cosine similarity with the formula.",
      "Cosine similarity measures the angle between two nonzero vectors.\n\n$$\\cos(\\theta)=\\frac{u\\cdot v}{\\|u\\|\\|v\\|}$$\n\nParallel vectors score $1$, orthogonal vectors score $0$, and opposite vectors score $-1$.",
    ],
    [
      "Give me an outline for a short README.",
      "1. What the project does\n2. Getting started\n3. Running tests\n4. Configuration",
    ],
  ]
  const history = new Map<string, Line[]>()
  for (const [i, s] of library.sessions.entries()) {
    const lines: Line[] = []
    function push(label: Line["label"], text: string) {
      lines.push({ label, text, sequence: lines.length + 1, run: s.latest! })
    }
    push("Request", replies[i][0])
    lines[0].turn = { actor: account.actor, profile: "restricted" }
    if (i === 3) {
      const time = Date.now() - 3600000
      const approval: Approval = {
        kind: "approval",
        actor: account.actor,
        profile: "restricted",
        target: s.worker,
        call: "demo-test",
        run: s.latest!,
        tool: "test",
        requested: time,
        expires: time + 60000,
        decision: "approved",
        automatic: false,
        task: false,
        decided: time + 9000,
        finished: time + 17000,
        outcome: "nonzero exit",
      }
      lines.push({ label: "Approval", sequence: 2, approval, text: approvalText(approval) })
    }
    if (i === 0) {
      push("Assistant", "I'll check how `listSessions()` retrieves and sorts the results.")
      push("Tool", '{"tool":"search","path":"src","query":"listSessions"}')
      push("Result", "src/store/sessions.ts:18")
      push("Tool", '{"tool":"read","path":"src/store/sessions.ts","start":18,"count":12}')
      push(
        "Result",
        "SELECT id, title, updated_at FROM sessions WHERE workspace_id = ? ORDER BY updated_at DESC LIMIT 50",
      )
      push("Assistant", "The query sorts by `updated_at`. I'll check whether the index covers that column.")
      push("Tool", '{"tool":"read","path":"migrations/001.sql","start":1,"count":32}')
      push("Result", "CREATE INDEX idx_sessions_workspace ON sessions(workspace_id);")
    }
    push("Assistant", replies[i][1])
    push("Run", "Complete · " + (i === 0 ? 4 : 1) + " model calls · 8240 ms")
    lines.at(-1)!.usage = {
      reported_input_tokens: 1232,
      reported_output_tokens: 242,
      estimated_input_tokens: 1364,
      estimated_output_tokens: 209,
      elapsed_ms: 8240,
      model_calls: i === 0 ? 4 : 1,
      tool_bytes: i === 0 ? 783 : 0,
    }
    history.set(s.session, lines)
  }
  if (!exampleSessions) {
    library.sessions = []
    collections.length = 0
    history.clear()
  }
  const listeners = new Set<() => void>()
  const cursors = new Map<string, number>()
  function add(id: string, label: Line["label"], text: string) {
    const lines = history.get(id)!
    const item = library.sessions.find((s) => s.session === id)!
    const turn =
      label === "Request" && item.approval
        ? { actor: account.actor, profile: item.approval.profile }
        : undefined
    lines.push({ label, text, sequence: lines.length + 1, run: item.latest!, turn })
    item.active = label !== "Run"
    listeners.forEach((fn) => fn())
  }
  const connect: Connect = (_, signal) => ({
    async list() {
      return structuredClone(library)
    },
    async discover() {
      return data
    },
    async open(route) {
      const session = crypto.randomUUID()
      library.sessions.unshift({
        ...route,
        session,
        manage: false,
        writable: true,
        active: false,
        owned: true,
        generation: 0,
        latest: null,
      })
      history.set(session, [])
      return session
    },
    async change(change) {
      if (change.op === "create") {
        const id = crypto.randomUUID()
        collections.push({ ...change, id })
        return { id }
      }
      if (change.op === "rename") collections.find((w) => w.id === change.id)!.label = change.label
      if (change.op === "delete") {
        const s = library.sessions.find((s) => s.session === change.session)
        if (!s?.owned || s.active || s.latest !== change.latest) throw Error("Session changed.")
        library.sessions.splice(library.sessions.indexOf(s), 1)
        history.delete(s.session)
        cursors.delete(s.session)
      }
      if (change.op === "remove") {
        collections.splice(
          collections.findIndex((w) => w.id === change.id),
          1,
        )
        library.sessions.forEach((s) => {
          if (s.collection === change.id) delete s.collection
        })
      }
      if (change.op === "edit")
        Object.assign(
          library.sessions.find((s) => s.session === change.session)!,
          change,
        )
      return {}
    },
    async saveApprovals(settings) {
      return (library.approval_settings = { ...settings, version: settings.version + 1 })
    },
    async chooseApproval(id, expected, profile) {
      const item = library.sessions.find((s) => s.session === id)!
      const lines = history.get(id)!
      const change: ProfileChange = {
        kind: "profile",
        actor: account.actor,
        previous: item.approval?.profile,
        profile,
        time: Date.now(),
        after: lines.length,
      }
      item.approval = { version: expected + 1, profile }
      lines.push({
        label: "Profile",
        change,
        sequence: lines.length + 1,
        text: changeText(change) + " · " + new Date(change.time).toISOString(),
      })
      listeners.forEach((fn) => fn())
      return item.approval
    },
    async send(id, message, _, image) {
      const s = library.sessions.find((s) => s.session === id)!
      if (s.active) throw Error("Session busy.")
      let text: string
      if (typeof message === "string") text = message
      else {
        const lines = history.get(id)!
        const first = lines[message.sequence - 1]
        if (first?.label !== "Request" || first.run !== message.run || s.latest !== message.latest)
          throw Error("Session changed.")
        text = message.text ?? first.text
        const removed = lines.splice(message.sequence - 1)
        for (const line of removed) {
          if (line.change) lines.push({ ...line, sequence: lines.length + 1 })
        }
        if (!lines.some((line) => line.label === "Request")) delete s.preview
        s.generation = (s.generation ?? 0) + 1
      }
      const run = crypto.randomUUID()
      s.latest = run
      s.preview ||= text.split("\n")[0].slice(0, 64)
      add(id, "Request", text)
      const reply =
        "**Local demo** · " +
        (image ? "Image received in memory. " : "") +
        "This preview echoes your message. Connect to a gateway for live inference.\n\n" +
        text
      const chunks = reply.match(/[\s\S]{1,12}/g)!
      const timer = setInterval(() => {
        if (!s.active || s.latest !== run || !chunks.length) {
          clearInterval(timer)
          if (s.active && s.latest === run) add(id, "Run", "Complete · 0 model calls · 1600 ms")
        } else add(id, "Assistant", chunks.shift()!)
      }, 100)
    },
    async stream(session, reset, receive) {
      const id = session.session
      let cursor = reset ? 0 : cursors.get(id) || 0
      function emit() {
        if (library.sessions.find((s) => s.session === id)?.generation !== session.generation) return
        for (const line of history.get(id)!.slice(cursor)) {
          receive({ ...line, active: line.label !== "Run" && line.label !== "Profile" })
          cursors.set(id, ++cursor)
        }
      }
      emit()
      receive({ ready: true, active: session.active, target: session.profile })
      listeners.add(emit)
      await new Promise<void>((done) =>
        signal.addEventListener("abort", () => {
          listeners.delete(emit)
          done()
        }),
      )
    },
    async inspect(worker, section) {
      return JSON.stringify({ worker, section, preview: true, cpu_percent: 12, memory_percent: 52 }, null, 2)
    },
    async agents() {
      return []
    },
    async review() {
      throw Error("No pending review")
    },
    async action(id) {
      add(id, "Run", "Cancelled · 0 model calls · 500 ms")
    },
    async share() {
      throw Error("Sharing requires a live gateway")
    },
  })
  return { account, connect }
}
