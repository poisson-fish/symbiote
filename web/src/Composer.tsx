import { descriptions, profiles, revisionName, timeLeft, type Profile } from "./approvals"
import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js"
import {
  ArrowUp,
  ArrowUpRight,
  ShieldCheck,
  Zap,
  ChevronDown,
  Cpu,
  FileText,
  Globe,
  Paperclip,
  Square,
  Wrench,
  X,
  Folder,
  LoaderCircle,
  CircleAlert,
} from "lucide-solid"
import type { Chat } from "./chat"
import { DelegationChoice } from "./Subagents"
import { attach, effectiveTools, limit, type Attachment, type BlockedTool } from "./model"

function Chip(props: { file: Attachment; remove: () => void; disabled: boolean }) {
  const file = props.file,
    url = file.image ? URL.createObjectURL(file.image) : ""
  const [expanded, setExpanded] = createSignal(false)
  onCleanup(() => {
    if (url) URL.revokeObjectURL(url)
  })
  return (
    <>
      <div class="flex max-w-full items-center gap-1.5 rounded-lg border border-edge bg-panel py-1 pr-1 pl-2">
        <button
          class="flex min-w-0 items-center gap-2 text-xs"
          onClick={() => setExpanded(true)}
          title="Preview attachment"
        >
          {url ? <img class="size-8 rounded object-cover" src={url} alt="" /> : <FileText size={16} />}
          <span class="max-w-36 truncate">{file.name}</span>
        </button>
        <button class="icon" disabled={props.disabled} title={"Remove " + file.name} onClick={props.remove}>
          <X size={14} />
        </button>
      </div>
      <Show when={expanded()}>
        <dialog
          ref={(el) => queueMicrotask(() => el.isConnected && el.showModal())}
          onClose={() => setExpanded(false)}
          class="modal p-5"
        >
          <div class="mb-4 flex items-center justify-between">
            <h2>{file.name}</h2>
            <button class="icon" title="Close" onClick={() => setExpanded(false)}>
              <X size={16} />
            </button>
          </div>
          {url ? <img class="w-full" src={url} alt={file.name} /> : <pre class="output">{file.text}</pre>}
        </dialog>
      </Show>
    </>
  )
}
function ProfilePicker(props: { chat: Chat }) {
  const c = props.chat
  const title = (p: Profile) =>
    p === "turbo" && c.account.verifiedTurbo
      ? "Verify to auto-approve enabled actions in this chat for 15 minutes."
      : c.account.confirmActions && (p === "turbo" || p === "unrestricted" || typeof p !== "string")
        ? "Nexus requires confirmation for each edit, command, test and web request."
        : typeof p === "string"
          ? descriptions[p]
          : revisionName(p)
  const key = (p: Profile) => (typeof p === "string" ? revisionName(p) : p.id + ":" + p.revision)
  const optionLabel = (p: Profile) => {
    if (p === "read_only") return "Read Only — Read files only"
    if (p === "restricted") return "Restricted — Ask before acting"
    if (p === "turbo")
      return c.account.confirmActions ? "Turbo — Auto-approve (15 min)" : "Turbo — No prompts"
    return revisionName(p)
  }
  // Hide Unrestricted in Nexus browser chats (where it behaves like Restricted),
  // unless it is already active on this session.
  const choices = () => {
    const current = c.approval()
    const items = profiles(c.approvalSettings()).filter(
      (p) => !(c.account.confirmActions && p === "unrestricted"),
    )
    if (!items.some((p) => key(p) === key(current))) items.push(current)
    return items
  }
  return (
    <label
      class="choice relative max-w-[36%] focus-within:ring-1 focus-within:ring-lilac"
      title={title(c.approval())}
      classList={{ "bg-amber-400/10 !text-amber-200": c.approval() === "turbo" }}
    >
      <Show when={c.approval() === "turbo"} fallback={<ShieldCheck size={16} />}>
        <Zap size={16} />
      </Show>
      <span class="truncate">{revisionName(c.approval())}</span>
      <ChevronDown size={13} />
      <select
        aria-label="Approval profile"
        class="absolute inset-0 !m-0 !h-full !w-full opacity-0"
        disabled={c.active() || c.blocked()}
        value={key(c.approval())}
        onChange={(e) => {
          const selected = choices().find((p) => key(p) === e.currentTarget.value)
          e.currentTarget.value = key(c.approval())
          if (selected) void c.chooseApproval(selected)
        }}
      >
        <For each={choices()}>
          {(p) => (
            <option value={key(p)} selected={key(p) === key(c.approval())}>
              {optionLabel(p)}
            </option>
          )}
        </For>
      </select>
    </label>
  )
}

function NexusApprovalStatus({ chat }: { chat: Chat }) {
  const [seconds, setSeconds] = createSignal(0)
  createEffect(() => {
    const until = chat.session()?.approval?.turboUntil
    if (!until) return void setSeconds(0)
    const tick = () => setSeconds(Math.max(0, Math.ceil((until - performance.now()) / 1000)))
    tick()
    const timer = window.setInterval(tick, 1000)
    onCleanup(() => clearInterval(timer))
  })
  return (
    <div class="mb-1 flex flex-wrap items-center gap-x-3 px-1 text-xs text-soft">
      <Show
        when={chat.approval() === "turbo" && chat.account.verifiedTurbo}
        fallback={<span>Nexus requires a click for each action that needs approval.</span>}
      >
        <Show
          when={seconds() > 0}
          fallback={
            <span>
              {chat.active()
                ? "Turbo locked. Review remaining actions individually."
                : "Turbo locked. Verify on send to auto-approve actions for 15 minutes."}
            </span>
          }
        >
          <span class="text-amber-200">Turbo auto-approval · {timeLeft(seconds())}</span>
          <button class="underline" type="button" onClick={() => void chat.lockTurbo()}>
            Lock Turbo
          </button>
        </Show>
      </Show>
    </div>
  )
}

export function Composer(props: {
  chat: Chat
  pick: (kind: "worker" | "model") => void
  machine?: (worker?: string) => void
  providers?: () => void
}) {
  const c = props.chat
  let input!: HTMLInputElement, field!: HTMLTextAreaElement
  const [reading, setReading] = createSignal(false)
  const [dragging, setDragging] = createSignal(false)
  const [showTools, setShowTools] = createSignal(false)
  const tools = createMemo(() => effectiveTools(c.data(), c.worker(), c.model(), c.approval(), c.lines()))
  const webActive = () => tools().active.some((t) => t.id === "web_search")
  const webBlocked = () => tools().blocked.some((t) => t.id === "web_search")

  function jump(item: BlockedTool) {
    setShowTools(false)
    if (item.target === "models") {
      if (props.providers) props.providers()
      else props.pick("model")
    } else if (item.target === "workspace") {
      if (c.chatOnly()) props.pick("worker")
      else if (props.machine && c.worker()) props.machine(c.worker()!.worker)
      else props.pick("worker")
    }
  }

  async function add(files: File[]) {
    if (c.remoteMachine() || c.blocked() || reading() || !files.length) return
    const before = c.files()
    setReading(true)
    c.setError("")
    try {
      if (before.length + files.length > 8) throw Error("Attach up to eight files.")
      const next = [...before]
      for (const file of files) {
        const part = await attach(file, c.images())
        if (part.image && next.some((f) => f.image)) throw Error("Attach one image per turn.")
        next.push(part)
      }
      if (before === c.files() && !c.blocked()) c.setFiles(next)
    } catch (e) {
      if (before === c.files()) c.setError((e as Error).message)
    } finally {
      setReading(false)
    }
  }
  createEffect(() => {
    c.text()
    if (!field) return
    field.style.height = "auto"
    field.style.height = Math.min(185, field.scrollHeight) + "px"
  })
  return (
    <div class="column pb-4 md:pb-6">
      <Show
        when={
          c.ready() &&
          c.account.confirmActions &&
          !c.parentId() &&
          c.supportsProfiles() &&
          c.worker() &&
          !c.chatOnly() &&
          !c.history() &&
          !["restricted", "read_only"].includes(String(c.approval()))
        }
      >
        <NexusApprovalStatus chat={c} />
      </Show>
      <Show when={showTools() && c.route() && !c.history() && !c.remoteMachine()}>
        <div
          role="region"
          aria-label="Tools in this chat"
          class="mb-2 space-y-2.5 rounded-2xl border border-edge bg-panel p-3.5 text-xs"
        >
          <div class="flex items-center justify-between gap-2">
            <strong class="flex items-center gap-1.5 text-[13px] font-medium text-white">
              <Wrench size={14} class="text-lilac" />
              Tools available in this chat
            </strong>
            <button type="button" class="icon" title="Close" onClick={() => setShowTools(false)}>
              <X size={14} />
            </button>
          </div>
          <Show
            when={tools().active.length > 0}
            fallback={
              <p class="text-muted">
                {tools().mode === "chat_only"
                  ? c.chatOnly()
                    ? "No workspace selected — prompts and replies only."
                    : "This model is configured as Chat only (no workspace or web tools)."
                  : "No tools are active for this model, workspace, and approval mode."}
              </p>
            }
          >
            <div class="flex flex-wrap gap-1.5">
              <For each={tools().active}>
                {(tool) => (
                  <span class="inline-flex items-center gap-1 rounded-md border border-edge bg-white/[.04] px-2 py-1 text-soft">
                    <Show when={tool.id === "web_search"}>
                      <Globe size={12} class="text-mint" />
                    </Show>
                    {tool.label}
                    <Show when={tool.approval === "ask"}>
                      <span class="text-[10px] text-muted">· Ask</span>
                    </Show>
                  </span>
                )}
              </For>
            </div>
          </Show>
          <Show when={tools().blocked.length > 0}>
            <div class="space-y-1.5 border-t border-edge pt-2.5">
              <div class="text-[11px] font-medium text-muted">Unavailable / needs setup</div>
              <For each={tools().blocked}>
                {(item) => (
                  <div class="flex flex-wrap items-center gap-x-2 gap-y-1 text-muted">
                    <span class="font-medium text-amber-200">{item.label}:</span>
                    <span class="min-w-0 flex-1">{item.reason}</span>
                    <Show
                      when={
                        (item.target === "models" && (props.providers || c.data()?.provider_settings)) ||
                        (item.target === "workspace" && (c.chatOnly() || (props.machine && c.worker())))
                      }
                    >
                      <button
                        type="button"
                        class="inline-flex items-center gap-0.5 text-lilac hover:underline"
                        onClick={() => jump(item)}
                      >
                        {item.target === "models"
                          ? "Models & Web"
                          : c.chatOnly()
                            ? "Choose workspace"
                            : "Workspace settings"}
                        <ArrowUpRight size={12} />
                      </button>
                    </Show>
                  </div>
                )}
              </For>
            </div>
          </Show>
        </div>
      </Show>
      <Show when={c.error()}>
        <div
          role="alert"
          class="mb-2 flex items-center gap-2 rounded-xl border border-amber-400/20 bg-amber-500/5 px-3 py-2 text-[13px] text-amber-200"
        >
          <CircleAlert size={16} />
          <span id="state">{c.error()}</span>
          <button title="Dismiss" class="icon ml-auto" onClick={() => c.setError("")}>
            <X size={15} />
          </button>
        </div>
      </Show>
      <Show
        when={c.ready() && (c.history() || (c.session() && !c.session()?.writable))}
        fallback={
          <div
            class="composer"
            classList={{ dragging: dragging() }}
            onDragOver={(e) => {
              e.preventDefault()
              setDragging(true)
            }}
            onDragLeave={() => setDragging(false)}
            onDrop={(e) => {
              e.preventDefault()
              setDragging(false)
              void add(Array.from(e.dataTransfer?.files || []))
            }}
          >
            <Show when={c.files().length}>
              <div class="mb-2 flex flex-wrap gap-2">
                <For each={c.files()}>
                  {(file) => (
                    <Chip
                      file={file}
                      disabled={c.sending() || reading()}
                      remove={() => c.setFiles(c.files().filter((f) => f !== file))}
                    />
                  )}
                </For>
              </div>
              <Show when={!c.images() && c.files().some((f) => f.image)}>
                <p class="mb-2 text-xs text-amber-200">
                  Remove the image or choose a model with image access.
                </p>
              </Show>
              <p class="mb-2 text-xs text-muted">
                {c.files().some((f) => f.text) ? "File text becomes part of your prompt and history. " : ""}
                {c.files().some((f) => f.image)
                  ? "The image goes to the provider on every model call this turn."
                  : ""}
              </p>
            </Show>
            <textarea
              ref={field}
              aria-label="Message"
              id="prompt"
              rows="1"
              value={c.text()}
              disabled={c.sending() || (c.ready() && c.blocked())}
              placeholder={
                dragging()
                  ? "Drop files here"
                  : !c.ready()
                    ? "Write a draft…"
                    : c.parentBusy()
                      ? "Send instructions after the parent finishes…"
                      : c.route()
                        ? c.parentId()
                          ? "Send instructions to this subagent…"
                          : "Message Symbiote…"
                        : c.worker()
                          ? "Choose a model…"
                          : "Select a workspace and model…"
              }
              onPaste={(e) => {
                if (!c.remoteMachine() && e.clipboardData?.files.length) {
                  e.preventDefault()
                  void add(Array.from(e.clipboardData.files))
                }
              }}
              onInput={(e) => c.setText(e.currentTarget.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
                  e.preventDefault()
                  if (!reading()) void c.send()
                }
              }}
            />
            <div class="flex items-center gap-1 pt-3">
              <Show when={!c.remoteMachine()}>
                <input
                  ref={input}
                  type="file"
                  hidden
                  multiple
                  onChange={(e) => {
                    void add(Array.from(e.target.files || []))
                    e.target.value = ""
                  }}
                />
                <button
                  class="icon"
                  disabled={reading() || c.blocked()}
                  title={c.images() ? "Attach text files or an image" : "Attach text files"}
                  onClick={() => input.click()}
                >
                  <Paperclip size={18} />
                </button>
                <span class="mx-1 h-4 w-px bg-edge" />
              </Show>
              <Show
                when={!c.parentId()}
                fallback={
                  <div
                    class="flex min-w-0 items-center gap-1.5 px-1 text-xs text-muted"
                    title="Model and approval profile inherited from the parent"
                  >
                    <ShieldCheck size={15} class="text-lilac" />
                    <span class="truncate">
                      Inherited · {revisionName(c.approval())} · {c.model()?.model}
                    </span>
                  </div>
                }
              >
                <button
                  id="model"
                  class="choice"
                  aria-label="Choose model provider"
                  title={c.target() || "Choose model"}
                  disabled={!c.ready() || c.sending()}
                  onClick={() => props.pick("model")}
                >
                  <Cpu class="text-lilac" size={16} />
                  <span class="truncate">{c.model()?.model || c.profile() || "Model"}</span>
                  <ChevronDown size={13} />
                </button>
                <button
                  class="choice"
                  title="Choose workspace"
                  disabled={!c.ready() || c.sending()}
                  onClick={() => props.pick("worker")}
                >
                  <Folder size={16} />
                  <span class="truncate">{c.workspaceName(c.worker()?.worker)}</span>
                  <ChevronDown size={13} />
                </button>
                <Show when={c.supportsProfiles() && c.worker() && !c.chatOnly()}>
                  <ProfilePicker chat={c} />
                </Show>
              </Show>
              <div class="ml-auto" />
              <Show
                when={c.active() && c.ready()}
                fallback={
                  <button
                    class="send"
                    title="Send message"
                    disabled={!c.sendable() || reading()}
                    onClick={() => c.send()}
                  >
                    {c.sending() || reading() ? (
                      <LoaderCircle class="animate-spin" size={18} />
                    ) : (
                      <ArrowUp size={20} />
                    )}
                  </button>
                }
              >
                <button
                  id="cancel"
                  class="send"
                  disabled={c.busy()}
                  title="Cancel run"
                  onClick={() => c.action()}
                >
                  <Square size={15} fill="currentColor" />
                </button>
              </Show>
            </div>
          </div>
        }
      >
        <div class="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-edge bg-panel px-4 py-2.5 text-[13px] text-soft">
          <span>
            {c.history()
              ? "Read-only session — model or workspace settings changed since this chat started."
              : "Read-only session"}
          </span>
          <button class="font-medium text-lilac hover:underline" onClick={() => c.open()}>
            New session
          </button>
        </div>
      </Show>
      <div class="mt-2 flex min-h-4 flex-wrap items-center justify-between gap-2 px-1 text-[11px] text-muted">
        <Show when={c.model()?.subscription === "chatgpt"}>
          <span>
            Using ChatGPT plan ·{" "}
            <a href="https://chatgpt.com/settings/usage" target="_blank" rel="noreferrer">
              Manage usage
            </a>
          </span>
        </Show>
        <Show
          when={c.route() && !c.status() && !c.history()}
          fallback={
            <span role="status">
              {c.status() ||
                (c.data()?.hosting === false
                  ? "Chat hosting paused"
                  : c.worker()?.enabled === false
                    ? "Workspace paused"
                    : c.worker() && !c.worker()?.online
                      ? "Workspace offline"
                      : !c.worker()
                        ? c.targets().length
                          ? "Choose a workspace"
                          : "No workspaces available"
                        : !c.route()
                          ? "Select an available model"
                          : c.model()?.origin)}
            </span>
          }
        >
          <Show when={!c.remoteMachine()} fallback={<span>Remote subagent · Text instructions only</span>}>
            <button
              type="button"
              class="inline-flex items-center gap-1.5 rounded px-1 py-0.5 text-left text-[11px] text-muted hover:bg-white/5 hover:text-soft"
              aria-expanded={showTools()}
              onClick={() => setShowTools(!showTools())}
            >
              <Show when={webActive()} fallback={<Wrench size={12} />}>
                <Globe size={12} class="text-mint" />
              </Show>
              <span>
                {tools().mode === "chat_only"
                  ? "Chat only"
                  : tools().active.length === 0
                    ? "No active tools"
                    : `${tools().active.length} ${tools().active.length === 1 ? "tool" : "tools"}${webActive() ? " · Web search" : ""}`}
              </span>
              <Show when={webBlocked()}>
                <span class="text-amber-200">· Web search off</span>
              </Show>
              <Show when={!webBlocked() && tools().blocked.length > 0}>
                <span class="text-amber-200">· {tools().blocked.length} blocked</span>
              </Show>
            </button>
          </Show>
        </Show>
        <Show when={c.ready() && !c.active()}>
          <DelegationChoice chat={c} checked={c.allowDelegation()} change={c.setAllowDelegation} />
        </Show>
        <Show
          when={c.size() > 3000 || c.files().length}
          fallback={
            <span class="max-lg:hidden">
              Enter to send <span class="mx-1">·</span> Shift + Enter for a new line
            </span>
          }
        >
          <span classList={{ "text-amber-300": c.size() > limit }}>
            {c.size().toLocaleString()} / 4,096 bytes
          </span>
        </Show>
      </div>
    </div>
  )
}
