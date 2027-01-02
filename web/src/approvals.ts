import type { Line } from "./model.ts"

export const presets = ["read_only", "restricted", "unrestricted", "turbo"] as const
export type Preset = (typeof presets)[number]
export const categories = {
  reads: "Read and search files",
  files: "Edit and create files",
  tests: "Run tests",
  sandbox: "Sandbox commands",
  host: "Host commands",
  search: "Web search",
  web: "Fetch pages and use browser",
  preferences: "Edit reply preferences",
}
export type Category = keyof typeof categories
export type Rule = "block" | "ask" | "task" | "configured" | "auto"
export type Custom = { id: string; name: string; revision: number; rules: Record<Category, Rule> }
export type Profile = Preset | Custom
export type ProfileLabel = Preset | Pick<Custom, "name" | "revision">
export type ApprovalSettings = {
  default: string
  version: number
  custom: Custom[]
  approval_timeout_seconds?: number
  tool_call_limit?: number
}
export const approvalWindows: [number, string][] = [
  [30, "30 seconds"],
  [60, "1 minute"],
  [120, "2 minutes"],
  [300, "5 minutes"],
  [600, "10 minutes"],
  [900, "15 minutes"],
  [1800, "30 minutes"],
  [3600, "1 hour"],
  [14400, "4 hours"],
  [86400, "24 hours"],
  [0, "No limit"],
]
export function timeLeft(seconds: number) {
  const minutes = Math.floor(seconds / 60)
  const hours = Math.floor(minutes / 60)
  if (hours) return hours + "h " + (minutes % 60) + "m left"
  if (minutes) return minutes + "m " + String(seconds % 60).padStart(2, "0") + "s left"
  return Math.max(seconds, 0) + "s left"
}
export type SaveSettings = (settings: ApprovalSettings, confirmTurbo: boolean) => Promise<void>
export type Selection = { version: number; profile: Profile; turboUntil?: number }
export const defaults = (): ApprovalSettings => ({
  default: "restricted",
  version: 0,
  custom: [],
  approval_timeout_seconds: 300,
  tool_call_limit: 32,
})
const names = {
  read_only: "Read Only",
  restricted: "Restricted",
  unrestricted: "Unrestricted",
  turbo: "Turbo",
}
export const descriptions = {
  read_only: "Read workspace files. Block changes, commands, tests and web requests.",
  restricted: "Read freely. Ask before each change, command, test or web request.",
  unrestricted: "Use configured command approvals. Review edits, tests and web requests individually.",
  turbo: "Automatically approve available actions. No approval prompts.",
}
export const profileId = (p: Profile) => (typeof p === "string" ? p : p.id)
export const profileName = (p: ProfileLabel) => (typeof p === "string" ? names[p] : p.name)
export const revisionName = (p: ProfileLabel) =>
  profileName(p) + (typeof p === "string" ? "" : " · v" + p.revision)
export const profiles = (s: ApprovalSettings): Profile[] => [...presets, ...s.custom]
export const byId = (s: ApprovalSettings, id = s.default) =>
  profiles(s).find((p) => profileId(p) === id) ?? "restricted"
export function rulesFor(p: Profile) {
  if (typeof p !== "string") return { ...p.rules }
  const rule: Rule =
    p === "read_only" ? "block" : p === "restricted" ? "ask" : p === "turbo" ? "auto" : "configured"
  return Object.fromEntries(
    Object.keys(categories).map((k) => [k, k === "reads" ? "auto" : rule]),
  ) as Custom["rules"]
}

export type Approval = {
  kind: "approval"
  run: string
  call: string
  actor: string
  tool: string
  target: string
  decision: "pending" | "approved" | "denied" | "expired" | "cancelled" | "interrupted"
  automatic: boolean
  task: boolean
  requested: number
  expires: number
  decided?: number
  finished?: number
  outcome: string
  profile?: ProfileLabel
}
export type ProfileChange = {
  kind: "profile"
  selection?: Selection
  actor: string
  previous?: ProfileLabel
  profile: ProfileLabel
  time: number
  after: number
}
type Turn = { kind: "turn"; run: string; actor: string; profile: ProfileLabel }
export type Audit = { cursor: number; session: string; record: Approval | ProfileChange | Turn }
export const tools: Record<string, string> = {
  spawn_agent: "Delegate to another machine",
  powershell: "Full Windows host · PowerShell",
  shell: "Full host · /bin/sh",
  sandbox: "Disposable sandbox · /bin/sh",
  test: "Run test command",
  patch: "Apply file patch",
  edit_lines: "Edit file lines",
  create: "Create new file",
  web_search: "Send search query",
  fetch_page: "Retrieve public page",
  browser: "Run isolated browser",
  edit_prompt: "Edit reply preferences",
}
export function decision(a: Approval) {
  if (a.decision === "pending") return "Awaiting approval"
  if (a.decision === "approved" && a.automatic) return "Auto-approved"
  if (a.decision === "approved" && a.task) return "Approved for task"
  return a.decision[0].toUpperCase() + a.decision.slice(1)
}
export function outcome(a: Approval) {
  if (a.decision !== "approved") return a.decision === "pending" ? "" : "Did not run"
  const labels: Record<string, string> = {
    pending: "Awaiting result",
    sent: "Awaiting result",
    denied: "Execution denied",
    unknown: "Outcome unknown",
    "not accepted": "Not accepted",
    "exit 0": "Succeeded",
    "nonzero exit": "Failed",
    terminated: "Terminated",
    applied: "Applied",
    retrieved: "Retrieved",
    "HTTP 401 unauthorized": "HTTP 401 Unauthorized",
    "HTTP 403 forbidden": "HTTP 403 Forbidden",
    "HTTP 429 rate limited": "HTTP 429 Rate limited",
    "HTTP 403 challenge": "HTTP 403 · Site verification required",
    "site challenge": "Site verification required",
    "page cooldown": "Page on cooldown",
    "page busy": "Page fetch busy",
    "web DNS failed": "DNS lookup failed",
    "web connection failed": "Connection failed",
    "web timeout": "Web request timed out",
    "web transport failed": "HTTP transport error",
    "web destination refused": "Destination refused by policy",
    "web result unavailable": "No web result recorded",
    "web error": "Web request failed",
    executed: "Executed",
  }
  return labels[a.outcome] ?? "Outcome unknown"
}
const iso = (ms: number) => new Date(ms).toISOString()
export function changeText(c: ProfileChange) {
  return (
    c.actor +
    (c.previous ? " switched from " + revisionName(c.previous) + " to " : " selected ") +
    revisionName(c.profile)
  )
}
export function approvalText(a: Approval) {
  return [
    tools[a.tool] || a.tool,
    a.target,
    a.actor,
    a.profile && revisionName(a.profile),
    "Requested " + iso(a.requested),
    decision(a) + (a.decided ? " " + iso(a.decided) : ""),
    outcome(a),
    a.finished && "Finished " + iso(a.finished),
    "Call " + a.call,
  ]
    .filter(Boolean)
    .join(" · ")
}

// The audit cursor is independent of the message cursor. Never derive controls
// from these rows or infer a human decision from a worker result.
export class AuditLog {
  calls = new Map<string, Approval>()
  turns = new Map<string, Turn>()
  changes = new Map<number, ProfileChange[]>()
  cursor = 0
  add(event: Audit) {
    if (event.cursor <= this.cursor) return
    this.cursor = event.cursor
    const r = event.record
    if (r.kind === "approval") this.calls.set(r.call, r)
    else if (r.kind === "turn") this.turns.set(r.run, r)
    else this.changes.set(r.after, [...(this.changes.get(r.after) || []), r])
  }
  merge(lines: Line[]): Line[] {
    const result: Line[] = []
    const changes = (sequence: number) => {
      for (const change of this.changes.get(sequence) || [])
        result.push({
          sequence,
          label: "Profile",
          change,
          text: changeText(change) + " · " + iso(change.time),
        })
    }
    if (!lines.length || lines[0].sequence === 1) changes(0)
    for (const line of lines) {
      const a = line.call && this.calls.get(line.call)
      const turn = line.run && this.turns.get(line.run)
      if (line.label === "Action" && a && a.run === line.run)
        result.push({ ...line, label: "Approval", approval: a, text: approvalText(a) })
      else if (line.label === "Request" && turn) result.push({ ...line, turn })
      else result.push(line)
      changes(line.sequence)
    }
    return result
  }
}
