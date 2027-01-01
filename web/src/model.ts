import { rulesFor } from "./approvals.ts"
import type {
  Approval,
  Audit,
  ApprovalSettings,
  Profile,
  ProfileChange,
  ProfileLabel,
  Selection,
} from "./approvals.ts"
export interface Account {
  actor: string
  segments: string[]
  csrf: string
  confirmActions?: boolean
  verifiedTurbo?: boolean
}
export interface Model {
  subscription?: string
  selector: string
  provider: string
  model: string
  origin: string
  destination: string
  outbound: string
  features: string[]
  context_tokens: number
  billing_owner: string
}
export interface Worker {
  workspace_id: string
  label?: string
  machine?: string
  enabled?: boolean
  worker: string
  online: boolean
  models: Model[]
  image?: boolean
  sections: string[]
  tools: string[]
}
export interface ManagedProfile {
  id: string
  has_key: boolean
  credential_error?: boolean
  workers: string[]
  version: string
  spec: {
    model: string
    endpoint: string
    destination: string
    read: boolean
    grep?: boolean
    create?: boolean
    patch?: boolean
    test?: boolean
    sandbox?: boolean
    host?: boolean
    worker_system?: boolean
    worker_gpus?: boolean
    worker_network?: boolean
    web_search?: boolean
    fetch_page?: boolean
    browser?: boolean
    usage: boolean
    command_approval?: "ask" | "task" | "unattended"
    share_fleet?: boolean
    daily_runs: number
    run_limits?: { tokens?: number | null; steps?: number; model_calls?: number }
    context_tokens: number
    reply_tokens?: number
  }
}
// The chat-only route has its own history and never enters the folder list.
export function chatTargets(data?: Discovery) {
  const folders = data?.workers.filter((w) => !w.tools.includes("phone-file")) ?? []
  return data?.chat_only ? [data.chat_only, ...folders] : folders
}

export function nextProfile(worker?: Worker, previous?: string) {
  if (previous) return worker?.models.some((m) => m.selector === previous) ? previous : ""
  // Do not silently choose an external destination based on catalog ordering.
  if (worker?.models.length === 1) return worker.models[0].selector
  return worker?.models.find((m) => m.selector === "mock")?.selector ?? ""
}

export type FleetStatus = "pending" | "failed" | "shared" | "local"

export interface Discovery {
  hosting?: boolean
  chat_only?: Worker
  provider_settings?: {
    machine_wide?: boolean
    run_limits?: boolean
    context_replies?: boolean
    account_tool_limit?: boolean
    file_tools?: boolean
    worker_context?: boolean
    web_tools?: string[]
    upgraded?: boolean
    publications?: Array<{ model: Model; version: string; workspaces: string[] }>
    presets: [string, string][]
    profiles: ManagedProfile[]
  }
  agent_host: { id: string; origin: string }
  workers: Worker[]
  providers: { provider: string; choices: Record<string, string> }[]
}
export interface Session {
  approval?: Selection | null
  owned?: boolean
  latest?: string | null
  generation?: number
  session: string
  worker: string
  profile: string
  active: boolean
  writable: boolean
  manage: boolean
  title?: string
  preview?: string
  pinned?: boolean
  archived?: boolean
  collection?: string
}
export interface Collection {
  id: string
  label: string
  worker: string
}
export interface Library {
  approval_settings?: ApprovalSettings
  sessions: Session[]
  collections: Collection[]
}
export type Change =
  | { op: "create"; worker: string; label: string }
  | { op: "rename"; id: string; label: string }
  | { op: "remove"; id: string }
  | { op: "delete"; session: string; latest: string | null }
  | { op: "edit"; session: string; title?: string; pinned: boolean; archived: boolean; collection?: string }
export interface Usage {
  reported_input_tokens?: number
  reported_output_tokens?: number
  estimated_input_tokens: number
  estimated_output_tokens: number
  cached_input_tokens?: number
  model_calls: number
  elapsed_ms: number
  tool_bytes: number
}
export type Line = {
  call?: string
  run?: string
  approval?: Approval
  change?: ProfileChange
  turn?: { actor: string; profile: ProfileLabel }
  sequence: number
  usage?: Usage
  label: "Request" | "Assistant" | "Tool" | "Action" | "Result" | "Notice" | "Run" | "Approval" | "Profile"
  text: string
}
export interface TurnRevision {
  sequence: number
  run: string
  latest: string
  text?: string
}

// Only a finished suffix of the current user's turns can be replaced. Older
// and chat-only runs can lack profile labels. The gateway checks every author.
export function revisionTargets(lines: Line[], actor: string) {
  const targets = new Map<string, TurnRevision>()
  let latest: string | undefined
  for (let i = lines.length - 1; i >= 0; i--) {
    const line = lines[i]
    if (line.label === "Profile") continue
    if (!latest) {
      if (line.label !== "Run" || !line.run) break
      latest = line.run
    }
    if (line.label === "Request") {
      if (!line.run || (line.turn && line.turn.actor !== actor)) break
      targets.set(line.run, { sequence: line.sequence, run: line.run, latest })
    }
  }
  return targets
}
export type Review = {
  verifiedUntil?: number
  tool: string
  call: string
  expires: number
  revision: string
  policy: string
  detail: string
  limits: string
  arguments: string
}
export type Frame = Partial<Line> & {
  audit?: Audit
  ready?: boolean
  active?: boolean
  clearReview?: boolean
  clearReport?: boolean
  refresh?: boolean
  target?: string
  history?: boolean
}
export interface Route {
  workspace_id: string
  agent: string
  worker: string
  profile: string
  choice: string
}
export interface Connection {
  configure?(change: object): Promise<void>
  discover(): Promise<Discovery>
  list(): Promise<Library>
  change(change: Change): Promise<{ id?: string }>
  share(session: string, actor: string, role: string): Promise<void>
  open(route: Route): Promise<string>
  chooseApproval(session: string, expected: number, profile: Profile): Promise<Selection>
  lockTurbo?(session: string): Promise<void>
  saveApprovals(settings: ApprovalSettings, confirmTurbo: boolean): Promise<ApprovalSettings>
  send(
    session: string,
    message: string | TurnRevision,
    choice: string,
    image?: Blob,
    approvalVersion?: number,
    approvalTimeoutSeconds?: number,
    toolCallLimit?: number,
  ): Promise<void>
  stream(session: Session, reset: boolean, receive: (frame: Frame) => void): Promise<void>
  inspect(worker: string, section: string): Promise<string>
  review(session: string): Promise<Review>
  action(session: string, approve?: boolean): Promise<void>
}
export type Connect = (segment: string, signal: AbortSignal) => Connection
export const titleOf = (item: Session) =>
  item.title ||
  item.preview?.replace(/[\u061c\u200b-\u200f\u202a-\u202e\u2066-\u2069]/g, "") ||
  "Session " + item.session.slice(0, 8)
export const canSeeImages = (worker?: Worker, model?: Model) =>
  !!(
    worker?.image &&
    model?.selector.includes("/") &&
    model.outbound === "workspace" &&
    model.features.includes("images")
  )

// Discovery lists the union of tools for all models on the worker. A chat
// also needs the selected provider's opt-in and a permitting approval profile.
export function webSearchStatus(
  data: Discovery | undefined,
  worker: Worker | undefined,
  model: Model | undefined,
  approval: Profile,
) {
  if (!data || !worker || !model) return
  const settings = data.provider_settings
  const service = settings?.web_tools?.includes("web_search")
  const offered = model.features.includes("web_search")
  const permitted = worker.tools.includes("web_search")
  if (!service && !offered && !permitted) return
  if (data.chat_only === worker) return "Choose a workspace to use web search."
  if (!worker.online || worker.enabled === false) return "Resume or reconnect this workspace."
  if (model.destination !== "hosted" || model.subscription)
    return "Choose a hosted API model that supports workspace tools."
  if (service === false) return "Set up search on the chat host under Tools → Web services."
  if (!offered || model.outbound !== "workspace") {
    if (model.selector.includes("/")) return "Enable search on the machine sharing this model."
    return "Enable Search the web in Model providers → Public web, then start a new chat."
  }
  if (!permitted) return "Check Search the web in this workspace’s tool settings and your account access."
  if (rulesFor(approval).search === "block")
    return "This approval profile blocks web search. Choose Restricted to review each query."
  const limits = settings?.profiles.find((p) => p.id === model.selector)?.spec.run_limits
  if ((limits?.model_calls ?? limits?.steps) === 1)
    return "Allow at least two model calls per run for the search and the answer."
  return "Enabled for this model and workspace."
}

export function routeFor(data?: Discovery, worker?: Worker, model?: Model): Route | undefined {
  if (
    !data ||
    data.hosting === false ||
    worker?.enabled === false ||
    !worker?.online ||
    !model ||
    !worker.models.includes(model)
  )
    return
  const choice = data.providers.find(
    (p) => p.provider === model.provider && Object.hasOwn(p.choices, model.selector),
  )?.choices[model.selector]
  if (choice)
    return {
      agent: data.agent_host.id,
      workspace_id: worker.workspace_id,
      worker: worker.worker,
      profile: model.selector,
      choice,
    }
}
export function updateView(item: Session, changes: Partial<Session>): Change {
  const { session, title, pinned, archived, collection } = { ...item, ...changes }
  return { op: "edit", session, title, pinned: !!pinned, archived: !!archived, collection }
}
export function append(lines: Line[], next: Line, cap = 200): Line[] {
  const last = lines.at(-1)
  if (next.label === "Assistant" && last?.label === "Assistant") {
    return [...lines.slice(0, -1), { ...last, text: last.text + next.text }]
  }
  return [...lines.slice(1 - cap), next]
}
// Some providers explicitly include a thinking block in their public text.
// Treat it as inert message content, never as a tool or approval event.
export function splitAnswer(text: string, streaming = false) {
  const start = text.trimStart()
  if (streaming && "<think>".startsWith(start)) return { answer: "" }
  if (!start.startsWith("<think>")) return { answer: text }
  const end = start.indexOf("</think>", 7)
  return end < 0
    ? { note: start.slice(7), answer: "" }
    : { note: start.slice(7, end), answer: start.slice(end + 8).trimStart() }
}

type ActivityGroup = { kind: "activity"; steps: Line[]; approvals: Approval[] }
export type Block =
  | ActivityGroup
  | { kind: "message"; note?: string; answer: string }
  | { kind: "notice"; text: string }
type Turn = { request?: Line; change?: ProfileChange; blocks: Block[]; end?: Line }

function activity(turn: Turn) {
  const last = turn.blocks.at(-1)
  if (last?.kind === "activity") return last
  const group: ActivityGroup = { kind: "activity", steps: [], approvals: [] }
  turn.blocks.push(group)
  return group
}

// Live and replayed deltas are coalesced by append. A new call can extend
// only the last activity group, never move a preceding message into it.
export function turns(lines: Line[], active = false) {
  const list: Turn[] = []
  for (const line of lines) {
    if (line.change) {
      list.push({ blocks: [], change: line.change })
      continue
    }
    if (!list.length || line.label === "Request" || list.at(-1)?.change) list.push({ blocks: [] })
    const turn = list.at(-1)!
    if (line.label === "Request") turn.request = line
    else if (line.label === "Run") turn.end = line
    else if (line.label === "Notice") turn.blocks.push({ kind: "notice", text: line.text })
    else if (line.label === "Assistant") {
      const message = splitAnswer(line.text, active && line === lines.at(-1))
      if (message.note?.trim() || message.answer.trim()) turn.blocks.push({ kind: "message", ...message })
    } else {
      const group = activity(turn)
      // The audit feed replaces an Action with its approval record.
      if (line.approval) group.approvals.push(line.approval)
      else group.steps.push(line)
    }
  }
  const current = list.at(-1)
  if (active && current && !current.change && !current.end && current.blocks.at(-1)?.kind !== "message")
    activity(current)
  return list
}

export interface Attachment {
  name: string
  text?: string
  image?: Blob
}
export const bytes = (text: string) => new TextEncoder().encode(text).length
export const limit = 4096
export function prompt(text: string, files: Attachment[]) {
  return (
    text.trim() +
    files.map((f) => (f.image ? "" : "\n\nAttached file " + JSON.stringify(f.name) + "\n" + f.text)).join("")
  )
}

// Re-encode on a fresh opaque canvas so no source metadata or hidden pixels
// are sent. Only the static PNG representation shown in the preview is sent.
async function png(file: File) {
  if (file.size > 8 * 1024 * 1024) throw Error("Choose an image under 8 MiB.")
  const bitmap = await createImageBitmap(file)
  try {
    const { width, height } = bitmap
    const scale = Math.min(1, 4096 / width, 4096 / height, Math.sqrt(4194304 / (width * height)))
    const canvas = document.createElement("canvas")
    canvas.width = Math.max(1, Math.floor(width * scale))
    canvas.height = Math.max(1, Math.floor(height * scale))
    const ctx = canvas.getContext("2d")!
    ctx.fillStyle = "#fff"
    ctx.fillRect(0, 0, canvas.width, canvas.height)
    ctx.drawImage(bitmap, 0, 0, canvas.width, canvas.height)
    const blob = await new Promise<Blob | null>((done) => canvas.toBlob(done, "image/png"))
    if (!blob || blob.size > 2 * 1024 * 1024)
      throw Error("The converted PNG exceeds 2 MiB. Choose a smaller image.")
    return stripPng(await blob.arrayBuffer())
  } finally {
    bitmap.close()
  }
}

export function stripPng(buffer: ArrayBuffer) {
  const data = new DataView(buffer)
  const parts = [buffer.slice(0, 8)]
  for (let offset = 8; offset < buffer.byteLength;) {
    const end = offset + 12 + data.getUint32(offset)
    if (end > buffer.byteLength) throw Error("Invalid PNG")
    const tag = String.fromCharCode(...new Uint8Array(buffer, offset + 4, 4))
    if (["IHDR", "IDAT", "IEND"].includes(tag)) parts.push(buffer.slice(offset, end))
    else if (tag[0] === tag[0].toUpperCase()) throw Error("Unsupported PNG format")
    offset = end
  }
  return new Blob(parts, { type: "image/png" })
}
export async function attach(file: File, images: boolean): Promise<Attachment> {
  const name = file.name.replace(/[\p{Cc}\p{Cf}]/gu, "")
  if (/^image\/(png|jpeg|webp)$/.test(file.type)) {
    if (!images) throw Error("Choose an image-enabled provider and worker with image access.")
    return { name, image: await png(file) }
  }
  if (file.size > limit) throw Error("Text files and your prompt must fit in 4,096 bytes.")
  try {
    const text = new TextDecoder("utf-8", { fatal: true }).decode(await file.arrayBuffer())
    if (!text || /[\x00-\x08\x0b\x0e-\x1f]/.test(text) || file.type.startsWith("image/")) throw Error()
    return { name, text }
  } catch {
    throw Error("Choose a UTF-8 text file, PNG, JPEG or WebP image.")
  }
}
