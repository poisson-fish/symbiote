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
  max_concurrent_requests?: number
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
    max_concurrent_requests?: number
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
    local_web_tools?: boolean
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
  parent_session?: string
  agent_machine?: string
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
export interface Agent {
  session: string
  run: string
  state: "queued" | "running" | "approval" | "complete" | "failed" | "cancelled" | "interrupted" | "paused"
  summary?: string
  machine?: string
  title?: string
}
export type HandoffPermissions = { patch: boolean; test: boolean; host: boolean }
export type HandoffConfig = {
  task: string
  workspace:
    | { kind: "existing"; binding: string }
    | { kind: "new_folder"; parent: string; name: string; label?: string }
  permissions: HandoffPermissions
}
export type HandoffReview = {
  machine: string
  machine_label: string
  provider: { publisher: string; profile: string; revision: string }
  workspaces: { binding: string; label: string; permissions: HandoffPermissions }[]
  new_folder: HandoffPermissions | null
  suggested: HandoffConfig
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
  fileTitle?: string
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
  handoff?: HandoffReview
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
    allowDelegation?: boolean,
  ): Promise<void>
  stream(session: Session, reset: boolean, receive: (frame: Frame) => void): Promise<void>
  inspect(worker: string, section: string): Promise<string>
  agents(): Promise<Agent[]>
  review(session: string): Promise<Review>
  action(session: string, approve?: boolean, handoff?: HandoffConfig): Promise<void>
}
export type Connect = (segment: string, signal: AbortSignal) => Connection
export const titleOf = (item: Pick<Session, "session" | "title" | "preview">) =>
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

export type CapabilityPreset = "chat" | "read_web" | "coding" | "custom"
export interface CapabilityFlags {
  read: boolean
  grep: boolean
  patch: boolean
  create: boolean
  test: boolean
  sandbox: boolean
  host: boolean
  web_search: boolean
  fetch_page: boolean
  browser: boolean
}
export interface CapabilityOptions {
  fileTools: boolean
  webTools: boolean
  fetchPage?: boolean
}

export function profileSlug(raw: string) {
  const cleaned = raw
    .trim()
    .replace(/^web-/i, "")
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/-{2,}/g, "-")
    .replace(/^[-_]+|[-_]+$/g, "")
  return cleaned.slice(0, 44)
}

export function presetCapabilities(
  preset: Exclude<CapabilityPreset, "custom">,
  options: CapabilityOptions,
): CapabilityFlags {
  const webOn = options.webTools
  const fetchOn = webOn && (options.fetchPage ?? true)
  if (preset === "chat") {
    return {
      read: false,
      grep: false,
      patch: false,
      create: false,
      test: false,
      sandbox: false,
      host: false,
      web_search: false,
      fetch_page: false,
      browser: false,
    }
  }
  if (preset === "read_web") {
    return {
      read: true,
      grep: options.fileTools,
      patch: false,
      create: false,
      test: false,
      sandbox: false,
      host: false,
      web_search: webOn,
      fetch_page: fetchOn,
      browser: false,
    }
  }
  return {
    read: true,
    grep: options.fileTools,
    patch: true,
    create: options.fileTools,
    test: true,
    sandbox: true,
    host: true,
    web_search: webOn,
    fetch_page: fetchOn,
    browser: false,
  }
}

export function flagsFromSpec(spec?: ManagedProfile["spec"]): CapabilityFlags {
  return {
    read: !!spec?.read,
    grep: !!spec?.grep,
    patch: !!spec?.patch,
    create: !!spec?.create,
    test: !!spec?.test,
    sandbox: !!spec?.sandbox,
    host: !!spec?.host,
    web_search: !!spec?.web_search,
    fetch_page: !!spec?.fetch_page,
    browser: !!spec?.browser,
  }
}

export function detectCapabilityPreset(
  flags: CapabilityFlags,
  options: CapabilityOptions,
): CapabilityPreset {
  const anyWrite = flags.patch || flags.create || flags.test || flags.sandbox || flags.host
  const anyWeb = flags.web_search || flags.fetch_page || flags.browser
  if (!flags.read && !flags.grep && !anyWrite && !anyWeb) return "chat"
  for (const preset of ["read_web", "coding"] as const) {
    const target = presetCapabilities(preset, options)
    const keys: (keyof CapabilityFlags)[] = [
      "read",
      "patch",
      "test",
      "sandbox",
      "host",
      "browser",
      ...(options.fileTools ? (["grep", "create"] as const) : []),
      ...(options.webTools ? (["web_search"] as const) : []),
    ]
    const fetchMatches =
      !options.webTools || flags.fetch_page === target.fetch_page || flags.fetch_page
    if (fetchMatches && keys.every((k) => flags[k] === target[k])) return preset
  }
  return "custom"
}

export function capabilityPresetLabel(preset: CapabilityPreset, webTools = true) {
  if (preset === "chat") return "Chat only"
  if (preset === "read_web") return webTools ? "Read & Web" : "Read only"
  if (preset === "coding") return "Full coding agent"
  return "Custom"
}

const TOOL_LABELS: Record<string, string> = {
  list: "List folders",
  read: "Read files",
  search: "Find in file",
  grep: "Search across files",
  patch: "Edit files",
  edit_lines: "Edit line ranges",
  create: "Create files",
  test: "Run tests",
  range: "Read extra output",
  sandbox: "Sandbox commands",
  shell: "Host shell",
  powershell: "Host PowerShell",
  web_search: "Web search",
  fetch_page: "Fetch web pages",
  browser: "Isolated browser",
  edit_prompt: "Reply preferences",
  images: "Images",
  inspect: "Diagnostics",
  terminal: "Interactive terminal",
  transfer: "File transfer",
  desktop: "Desktop control",
}

export function toolLabel(id: string) {
  if (TOOL_LABELS[id]) return TOOL_LABELS[id]
  if (id.startsWith("runner:")) return "Test runner: " + id.slice(7)
  return id.replaceAll("_", " ")
}

export type ToolApprovalState = "auto" | "ask"
export interface ActiveTool {
  id: string
  label: string
  approval: ToolApprovalState
}
export interface BlockedTool {
  id: string
  label: string
  reason: string
  target?: "models" | "workspace" | "approval"
}
export interface EffectiveTools {
  mode: "unavailable" | "chat_only" | "tools"
  active: ActiveTool[]
  blocked: BlockedTool[]
}

function hasRecoveryNotice(lines?: Line[]) {
  if (!lines?.length) return false
  return lines.some(
    (line) => line.label === "Notice" && /unresolved|interrupted action|read-only recovery/i.test(line.text),
  )
}

// Discovery lists the union of tools for all models on the worker. A chat
// also needs the selected provider's opt-in and a permitting approval profile.
export function webSearchStatus(
  data: Discovery | undefined,
  worker: Worker | undefined,
  model: Model | undefined,
  approval: Profile,
  lines?: Line[],
) {
  if (!data || !worker || !model) return
  const settings = data.provider_settings
  const service = settings?.web_tools?.includes("web_search")
  const offered = model.features.includes("web_search")
  const permitted = worker.tools.includes("web_search")
  if (!service && !offered && !permitted) return
  if (data.chat_only === worker) return "Choose a workspace to use web search."
  if (!worker.online || worker.enabled === false) return "Resume or reconnect this workspace."
  if (model.subscription || model.selector === "mock") return "Choose a model that supports workspace tools."
  if (service === false) return "Set up search on the chat host under Tools → Web services."
  if (!offered || model.outbound !== "workspace") {
    if (model.selector.includes("/")) return "Enable search on the machine sharing this model."
    if (
      model.destination !== "hosted" &&
      (settings?.local_web_tools === false || (settings?.file_tools && !settings.local_web_tools))
    )
      return "Update symbioted on this machine to enable web search on local models."
    return "Enable Search the web in Models & Web → Public web, then start a new chat."
  }
  if (!permitted)
    return "Check Search the web in Tools (this workspace’s tool settings) and save permissions."
  if (rulesFor(approval).search === "block")
    return "This approval profile blocks web search. Choose Restricted to review each query."
  const limits = settings?.profiles.find((p) => p.id === model.selector)?.spec.run_limits
  if ((limits?.model_calls ?? limits?.steps) === 1)
    return "Allow at least two model calls per run for the search and the answer."
  if (hasRecoveryNotice(lines))
    return "This session is recovering from an interrupted action. Start a new chat to use web search."
  return "Enabled for this model and workspace."
}

export function effectiveTools(
  data: Discovery | undefined,
  worker: Worker | undefined,
  model: Model | undefined,
  approval: Profile,
  lines?: Line[],
): EffectiveTools {
  if (!data || !worker || !model) return { mode: "unavailable", active: [], blocked: [] }
  if (data.hosting === false || worker.enabled === false || !worker.online) {
    return { mode: "unavailable", active: [], blocked: [] }
  }
  const active: ActiveTool[] = []
  const blocked: BlockedTool[] = []
  const settings = data.provider_settings
  const webTools = settings?.web_tools
  const isChatOnly = data.chat_only === worker
  const rules = rulesFor(approval)
  const approvalState = (
    rule: ReturnType<typeof rulesFor>[keyof ReturnType<typeof rulesFor>],
  ): ToolApprovalState => (rule === "auto" ? "auto" : "ask")

  if (isChatOnly || model.outbound !== "workspace") {
    const search = webSearchStatus(data, worker, model, approval, lines)
    if (search && !search.startsWith("Enabled")) {
      blocked.push({
        id: "web_search",
        label: toolLabel("web_search"),
        reason: search,
        target: isChatOnly ? "workspace" : "models",
      })
    }
    return { mode: "chat_only", active, blocked }
  }

  const wTools = new Set(worker.tools)
  const mFeatures = new Set(model.features)
  const limits = settings?.profiles.find((p) => p.id === model.selector)?.spec.run_limits
  const singleCall = (limits?.model_calls ?? limits?.steps) === 1
  const recovery = hasRecoveryNotice(lines)

  // File reading tools
  const readTools = (["list", "read", "search"] as const).filter((t) => wTools.has(t))
  if (readTools.length) {
    if (!mFeatures.has("read")) {
      blocked.push({
        id: "read",
        label: toolLabel("read"),
        reason: "Enable file reads on this model in Models & Web.",
        target: "models",
      })
    } else if (rules.reads === "block") {
      blocked.push({
        id: "read",
        label: toolLabel("read"),
        reason: "Blocked by the current approval mode.",
        target: "approval",
      })
    } else {
      for (const id of readTools) active.push({ id, label: toolLabel(id), approval: "auto" })
    }
  } else if (mFeatures.has("read")) {
    blocked.push({
      id: "read",
      label: toolLabel("read"),
      reason: "File reading is disabled in this workspace’s tool settings.",
      target: "workspace",
    })
  }

  // Recursive grep
  if (wTools.has("grep") || mFeatures.has("grep")) {
    if (wTools.has("grep") && mFeatures.has("read") && mFeatures.has("grep") && rules.reads !== "block") {
      active.push({ id: "grep", label: toolLabel("grep"), approval: "auto" })
    } else if (wTools.has("grep") && (!mFeatures.has("read") || !mFeatures.has("grep"))) {
      blocked.push({
        id: "grep",
        label: toolLabel("grep"),
        reason: "Enable file search on this model in Models & Web.",
        target: "models",
      })
    } else if (mFeatures.has("grep") && !wTools.has("grep")) {
      blocked.push({
        id: "grep",
        label: toolLabel("grep"),
        reason: "Disabled in this workspace’s tool settings.",
        target: "workspace",
      })
    }
  }

  // Edits & file creation
  for (const id of ["patch", "create", "edit_lines"] as const) {
    const modelHas =
      mFeatures.has("patch") && (id === "patch" || mFeatures.has(id === "edit_lines" ? "read" : "create"))
    const workerHas = wTools.has(id)
    if (id === "edit_lines" && (!workerHas || !wTools.has("read") || rules.reads === "block")) continue
    if (!modelHas && !workerHas) continue
    if (modelHas && workerHas && rules.files !== "block" && !recovery) {
      active.push({ id, label: toolLabel(id), approval: approvalState(rules.files) })
    } else if (recovery && modelHas && workerHas) {
      blocked.push({
        id,
        label: toolLabel(id),
        reason: "Start a new chat to resume actions after an interrupted turn.",
      })
    } else if (!modelHas) {
      blocked.push({
        id,
        label: toolLabel(id),
        reason: "Enable file edits on this model in Models & Web.",
        target: "models",
      })
    } else if (!workerHas) {
      blocked.push({
        id,
        label: toolLabel(id),
        reason: "Disabled in this workspace’s tool settings.",
        target: "workspace",
      })
    } else {
      blocked.push({
        id,
        label: toolLabel(id),
        reason: "Blocked by the current approval mode (Read Only).",
        target: "approval",
      })
    }
  }

  // Isolated tests
  if (wTools.has("test") || mFeatures.has("test")) {
    if (wTools.has("test") && mFeatures.has("test") && rules.tests !== "block" && !recovery) {
      active.push({ id: "test", label: toolLabel("test"), approval: approvalState(rules.tests) })
    } else if (!mFeatures.has("test")) {
      blocked.push({
        id: "test",
        label: toolLabel("test"),
        reason: "Enable isolated tests on this model in Models & Web.",
        target: "models",
      })
    } else if (!wTools.has("test")) {
      blocked.push({
        id: "test",
        label: toolLabel("test"),
        reason: "Disabled in this workspace’s tool settings.",
        target: "workspace",
      })
    } else if (rules.tests === "block") {
      blocked.push({
        id: "test",
        label: toolLabel("test"),
        reason: "Blocked by the current approval mode.",
        target: "approval",
      })
    }
  }

  // Sandbox commands
  if (wTools.has("sandbox") || mFeatures.has("sandbox")) {
    if (wTools.has("sandbox") && mFeatures.has("sandbox") && rules.sandbox !== "block" && !recovery) {
      active.push({ id: "sandbox", label: toolLabel("sandbox"), approval: approvalState(rules.sandbox) })
    } else if (!mFeatures.has("sandbox")) {
      blocked.push({
        id: "sandbox",
        label: toolLabel("sandbox"),
        reason: "Enable sandbox commands on this model in Models & Web.",
        target: "models",
      })
    } else if (!wTools.has("sandbox")) {
      blocked.push({
        id: "sandbox",
        label: toolLabel("sandbox"),
        reason: "Commands are not set to Sandbox in this workspace’s settings.",
        target: "workspace",
      })
    } else if (rules.sandbox === "block") {
      blocked.push({
        id: "sandbox",
        label: toolLabel("sandbox"),
        reason: "Blocked by the current approval mode.",
        target: "approval",
      })
    }
  }

  // Host commands (shell / powershell)
  const hostTools = (["shell", "powershell"] as const).filter((t) => wTools.has(t))
  if (hostTools.length || mFeatures.has("host")) {
    if (hostTools.length && mFeatures.has("host") && rules.host !== "block" && !recovery) {
      for (const id of hostTools)
        active.push({ id, label: toolLabel(id), approval: approvalState(rules.host) })
    } else if (!mFeatures.has("host")) {
      blocked.push({
        id: hostTools[0] ?? "shell",
        label: toolLabel(hostTools[0] ?? "shell"),
        reason: "Enable host commands on this model in Models & Web.",
        target: "models",
      })
    } else if (!hostTools.length) {
      blocked.push({
        id: "shell",
        label: "Host commands",
        reason: "Commands are not set to Full host in this workspace’s settings.",
        target: "workspace",
      })
    } else if (rules.host === "block") {
      blocked.push({
        id: hostTools[0] ?? "shell",
        label: toolLabel(hostTools[0] ?? "shell"),
        reason: "Blocked by the current approval mode.",
        target: "approval",
      })
    }
  }

  // Extra output reading
  if (
    wTools.has("range") &&
    active.some((t) => ["test", "sandbox", "shell", "powershell"].includes(t.id))
  ) {
    active.push({ id: "range", label: toolLabel("range"), approval: "auto" })
  }

  // Web search
  const search = webSearchStatus(data, worker, model, approval, lines)
  if (search) {
    if (search.startsWith("Enabled")) {
      active.push({ id: "web_search", label: toolLabel("web_search"), approval: approvalState(rules.search) })
    } else {
      const target =
        rules.search === "block"
          ? "approval"
          : !wTools.has("web_search") &&
              !model.subscription &&
              model.selector !== "mock" &&
              mFeatures.has("web_search") &&
              webTools?.includes("web_search") !== false
            ? "workspace"
            : "models"
      blocked.push({ id: "web_search", label: toolLabel("web_search"), reason: search, target })
    }
  }

  // Fetch public pages & isolated browser
  for (const id of ["fetch_page", "browser"] as const) {
    const service = webTools === undefined ? undefined : webTools.includes(id)
    const offered = mFeatures.has(id)
    const permitted = wTools.has(id)
    if (!service && !offered && !permitted) continue
    if (
      !model.subscription &&
      model.selector !== "mock" &&
      service !== false &&
      offered &&
      permitted &&
      rules.web !== "block" &&
      !singleCall &&
      !recovery
    ) {
      active.push({ id, label: toolLabel(id), approval: approvalState(rules.web) })
    } else {
      let reason = ""
      let target: BlockedTool["target"] = "models"
      if (model.subscription || model.selector === "mock") {
        reason = "Requires a model that supports workspace tools."
      } else if (service === false) {
        reason =
          id === "fetch_page"
            ? "Enable public page retrieval under Tools → Web services."
            : "Browser isolation is not enabled on this machine."
      } else if (!offered) {
        reason =
          model.destination !== "hosted" &&
          (settings?.local_web_tools === false || (settings?.file_tools && !settings.local_web_tools))
            ? `Update symbioted on this machine to enable ${toolLabel(id)} on local models.`
            : `Enable ${toolLabel(id)} on this model in Models & Web.`
      } else if (!permitted) {
        reason = `Enable ${toolLabel(id)} in this workspace’s tool settings.`
        target = "workspace"
      } else if (rules.web === "block") {
        reason = "Blocked by the current approval mode."
        target = "approval"
      } else if (singleCall) {
        reason = "Allow at least two model calls per run."
      } else if (recovery) {
        reason = "Start a new chat to resume web actions."
      }
      if (reason) blocked.push({ id, label: toolLabel(id), reason, target })
    }
  }

  // Reply preferences
  if (wTools.has("edit_prompt") && rules.preferences !== "block" && !recovery) {
    active.push({ id: "edit_prompt", label: toolLabel("edit_prompt"), approval: approvalState(rules.preferences) })
  }

  // Images
  if (canSeeImages(worker, model)) {
    active.push({ id: "images", label: toolLabel("images"), approval: "auto" })
  }

  return { mode: "tools", active, blocked }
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
      else {
        const started = group.steps.at(-1)
        if (line.fileTitle && line.call && started?.label === "Tool" && started.call === line.call) {
          group.steps.pop()
          group.steps.push({ ...line, label: "Tool" })
        } else group.steps.push(line)
      }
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

// Give feedback before consuming the one-time review. The WASM client and
// gateway revalidate the complete selection against the actual destination.
export function handoffIssue(config: HandoffConfig, supported?: HandoffPermissions | null) {
  const { task, permissions, workspace } = config
  if (!task.trim() || bytes(task) > limit) return "Enter a task of up to 4,096 bytes."
  const unsafe = /[\p{Cc}\u061c\u200b-\u200f\u202a-\u202e\u2066-\u2069]/u
  if (unsafe.test(task.replaceAll(/[\n\t]/g, ""))) return "Remove hidden control characters from the task."
  if (
    !supported ||
    (permissions.patch && !supported.patch) ||
    (permissions.test && !supported.test) ||
    (permissions.host && !supported.host)
  )
    return "Choose a workspace and supported permissions."
  if (workspace.kind === "new_folder") {
    const { name, label, parent } = workspace
    const invalid = (s: string) => !s || s !== s.trim() || [...s].length > 80 || unsafe.test(s)
    const invalidFolder = (s: string) => invalid(s) || /^\.|\.$|[\\/:<>"|?*]/.test(s)
    if (bytes(parent) > 512 || (parent && parent.split("/").some(invalidFolder)))
      return "Enter a relative parent directory without empty or hidden folders."
    if (invalidFolder(name)) return "Enter a single folder name of up to 80 characters."
    if (label !== undefined && invalid(label)) return "Enter a valid label of up to 80 characters."
  }
}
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
