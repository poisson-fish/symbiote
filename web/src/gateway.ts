import type { Audit, Selection } from "./approvals.ts"
import type { Account, Agent, Connect, Discovery, Frame, Library, Review, Route } from "./model"

interface Wasm {
  reserve(len: number): number
  process(): number
  output(): number
  memory: WebAssembly.Memory
}
type Command = { command: string; revision?: string }
async function loadClient() {
  const { instance } = await WebAssembly.instantiateStreaming(fetch("/client.wasm"))
  const wasm = instance.exports as unknown as Wasm
  const encoder = new TextEncoder(),
    decoder = new TextDecoder()
  return <T>(input: object): T => {
    const data = encoder.encode(JSON.stringify(input))
    const ptr = wasm.reserve(data.length)
    if (!ptr) throw Error("Request too large")
    new Uint8Array(wasm.memory.buffer, ptr, data.length).set(data)
    const length = wasm.process()
    const result = JSON.parse(decoder.decode(new Uint8Array(wasm.memory.buffer, wasm.output(), length)))
    if (result.error) throw Error("Invalid or stale response")
    return result
  }
}
export const wire = (body: object) => JSON.stringify({ version: 1, body }) + "\n"
export const query = (route: Route) => new URLSearchParams({ ...route }).toString()

export async function gateway(account: Account, expired: () => void): Promise<Connect> {
  return chatConnection(account, expired, await loadClient(), fetch)
}

// Both the local browser and Nexus use the same session/event validation.
// A hosted request is delivered over a pinned encrypted connection.
export function chatConnection(
  account: Account,
  expired: () => void,
  client: <T>(input: object) => T,
  request: (url: string, options: RequestInit) => Promise<Response>,
): Connect {
  let currentId = "",
    auditCursor = 0
  return (segment, signal) => {
    const check = () => {
      signal.throwIfAborted()
      if (document.hidden || !navigator.onLine) throw Error("Disconnected")
    }
    const after = client<{ after: number }>({ op: "disconnect" }).after
    async function api(path: string, body?: BodyInit, extra?: Record<string, string>) {
      check()
      const headers = new Headers({
        "X-Symbiote-CSRF": account.csrf,
        "X-Symbiote-Segment": segment,
        ...extra,
      })
      if (body && !headers.has("Content-Type")) headers.set("Content-Type", "application/json")
      const response = await request("/v1/" + path, {
        headers,
        method: body ? "POST" : "GET",
        body,
        redirect: "error",
        cache: "no-store",
        signal,
      })
      check()
      if (response.status === 401) expired()
      if (!response.ok) {
        if (response.status === 410)
          throw Error(
            "The request ended or verification expired. Check the current request before approving.",
          )
        if (path.startsWith("approval-"))
          throw Error("Could not save the approval profile. Refresh to check access and recent changes.")
        if (path === "providers" && response.status === 400)
          throw Error(
            "Could not save the provider. Check the profile name, endpoint and credentials. Refresh if another browser changed it.",
          )
        const reason = response.headers.get("x-symbiote-provider-status")
        throw Error(
          reason
            ? "Provider " + reason.replaceAll("_", " ")
            : "Gateway refused the request. Check access, availability and limits.",
        )
      }
      return response
    }
    // Display only. The grant never leaves the agent or travels in a turn.
    function selection(value: Selection & { turbo_ms?: number }): Selection {
      const { profile, version, turbo_ms } = value
      return account.verifiedTurbo && profile === "turbo" && turbo_ms && turbo_ms > 0 && turbo_ms <= 900000
        ? { profile, version, turboUntil: performance.now() + turbo_ms }
        : { profile, version }
    }
    async function fresh(session: string) {
      const started = performance.now()
      const response = await api("pending?session=" + session)
      const data = await response.text()
      check()
      const seconds = Number(response.headers.get("x-symbiote-review-seconds"))
      const verifiedUntil = seconds > 0 && seconds <= 900 ? started + seconds * 1000 : undefined
      return { proposal: { data, now: Date.now() }, verifiedUntil }
    }
    return {
      configure: async (change) => {
        await api("providers", JSON.stringify(change))
      },
      async discover() {
        type Page = Discovery & { next?: string }
        const result: Page = await (await api("discover")).json()
        let cursor = result.next
        while (cursor !== undefined) {
          const page: Page = await (await api("discover?after=" + encodeURIComponent(cursor))).json()
          if (page.agent_host.id !== result.agent_host.id || (page.next !== undefined && page.next <= cursor))
            throw Error("Invalid workspace list")
          result.workers.push(...page.workers)
          result.providers.push(...page.providers)
          cursor = page.next
        }
        delete result.next
        result.workers.sort((a, b) => (a.label || a.worker).localeCompare(b.label || b.worker))
        return result
      },
      async list() {
        const library: Library = await (await api("sessions")).json()
        for (const item of library.sessions) {
          if (item.approval) item.approval = selection(item.approval)
        }
        return library
      },
      change: async (change) => (await api("organize", JSON.stringify(change))).json(),
      share: async (session, actor, role) => {
        await api("share", JSON.stringify({ session, actor, role }))
      },
      async open(route) {
        const response = await api("command?" + query(route), wire({ op: "open", session: "new", after: 0 }))
        const { version, body } = await response.json()
        if (version !== 1 || body?.type !== "opened" || typeof body.session !== "string")
          throw Error("Could not open session")
        return body.session
      },
      async chooseApproval(session, expected, profile) {
        const unlock = account.verifiedTurbo && profile === "turbo"
        const body = JSON.stringify({ session, expected, profile, ...(unlock && { unlock_turbo: true }) })
        const saved = selection(await (await api("approval-profile", body)).json())
        if (unlock && !saved.turboUntil)
          throw Error("Turbo is locked. Check the current settings and try again.")
        return saved
      },
      async lockTurbo(session) {
        await api("lock-turbo", JSON.stringify({ session }))
      },
      async saveApprovals(settings, confirm_turbo) {
        return (await api("approval-settings", JSON.stringify({ settings, confirm_turbo }))).json()
      },
      async send(
        session,
        message,
        choice,
        image,
        approval_version,
        approval_timeout_seconds,
        tool_call_limit,
        allowDelegation,
      ) {
        const cmd = wire({
          ...(typeof message === "string"
            ? { op: "submit", text: message }
            : { op: "revise", revision: message }),
          session,
          request: crypto.randomUUID(),
          approval_version,
          approval_timeout_seconds,
          tool_call_limit,
          ...(allowDelegation && { allow_delegation: true }),
        })
        const response = image
          ? await api("image", new Blob([cmd, image]), {
              "Content-Type": "application/octet-stream",
              "X-Symbiote-Destination": choice,
            })
          : await api("command", cmd)
        const { version, body } = await response.json()
        if (version !== 1 || !["ready", "duplicate"].includes(body?.type))
          throw Error("Check the session before resending.")
      },
      async stream(item, reset, receive) {
        const id = item.session
        const resume = !reset && currentId === id
        if (!resume) {
          client({ op: "open", id })
          auditCursor = 0
        }
        currentId = id
        let cursor = resume ? after : 0
        // The gateway rotates SSE feeds every minute. Renew only the read
        // stream, never the session, submission or an approval.
        while (true) {
          const started = performance.now()
          const audit = item.approval !== undefined
          const response = await api(
            "events?session=" +
              id +
              "&after=" +
              cursor +
              (audit ? "&audit=" + auditCursor : "") +
              (item.generation !== undefined ? "&generation=" + item.generation : ""),
          )
          const target = response.headers.get("x-symbiote-target")
          const prefix = [account.actor, segment, item.worker, ""].join(" / ")
          if (!target?.startsWith(prefix)) throw Error("Session target changed")
          receive({
            target: target.slice(prefix.length),
            history: response.headers.get("x-symbiote-history-only") === "1",
          })
          const reader = response.body!.pipeThrough(new TextDecoderStream()).getReader()
          let buffer = "",
            eventType = ""
          try {
            while (true) {
              let stalled = false
              const timer = setTimeout(() => {
                stalled = true
                void reader.cancel().catch(() => {})
              }, 6500)
              const chunk = await reader.read().finally(() => clearTimeout(timer))
              check()
              if (chunk.done) {
                if (stalled || performance.now() - started < 55000 || buffer) return
                break
              }
              const lines = (buffer + chunk.value).split("\n")
              buffer = lines.pop()!
              if (buffer.length > 65536) throw Error("Oversize event")
              for (const line of lines) {
                if (!line) eventType = ""
                if (line.startsWith("event:")) eventType = line.slice(6).trim()
                if (!line.startsWith("data:")) continue
                const data = line.slice(5).trim()
                if (eventType === "audit" && audit) {
                  const entry = JSON.parse(data) as Audit
                  if (
                    entry.session !== id ||
                    !Number.isSafeInteger(entry.cursor) ||
                    entry.cursor <= auditCursor
                  )
                    throw Error("Invalid approval record")
                  receive({ audit: entry })
                  auditCursor = entry.cursor
                } else receive(client<Frame>({ op: "event", data: data + "\n" }))
              }
            }
          } finally {
            await reader.cancel().catch(() => {})
          }
          check()
          receive({ clearReview: true, clearReport: true })
          cursor = client<{ after: number }>({ op: "disconnect" }).after
        }
      },
      async inspect(worker, section) {
        const input = { op: "inspect", worker, section }
        const data = await (await api("command", client<Command>(input).command)).text()
        check()
        return client<{ text: string }>({ ...input, data }).text
      },
      async agents() {
        // The parser binds this read to the open, authenticated session.
        const input = { op: "agents" }
        const data = await (await api("command", client<Command>(input).command)).text()
        check()
        return client<{ agents: Agent[] }>({ ...input, data }).agents
      },
      async review(session) {
        const { proposal, verifiedUntil } = await fresh(session)
        return { ...client<Review>({ op: "review", ...proposal }), verifiedUntil }
      },
      async action(session, approve, handoff) {
        const input =
          approve === undefined
            ? { op: "cancel" }
            : {
                op: "decide",
                approve,
                ...(approve && handoff && { handoff }),
                ...(await fresh(session)).proposal,
              }
        const { command, revision } = client<Command>(input)
        await api("command", command, revision ? { "X-Symbiote-Revision": revision } : undefined)
      },
    }
  }
}
