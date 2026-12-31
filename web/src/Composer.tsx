import { descriptions, profiles, revisionName, timeLeft, type Profile } from "./approvals"
import { createEffect, createSignal, For, onCleanup, Show } from "solid-js"
import {
  ArrowUp,
  ShieldCheck,
  Zap,
  ChevronDown,
  Cpu,
  FileText,
  Paperclip,
  Square,
  X,
  Folder,
  LoaderCircle,
  CircleAlert,
} from "lucide-solid"
import type { Chat } from "./chat"
import { attach, limit, type Attachment } from "./model"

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
  // An older revision can still be pinned after the template was edited or removed.
  const choices = () => {
    const current = c.approval(),
      items = profiles(c.approvalSettings())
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
              {revisionName(p)}
              {p === "turbo" && !c.account.confirmActions ? " — No prompts" : ""}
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
                ? "Turbo locked. Review the remaining actions individually."
                : "Turbo locked. Verify on send to auto-approve actions in this chat for 15 minutes."}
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

export function Composer(props: { chat: Chat; pick: (kind: "worker" | "model") => void }) {
  const c = props.chat
  let input!: HTMLInputElement, field!: HTMLTextAreaElement
  const [reading, setReading] = createSignal(false)
  const [dragging, setDragging] = createSignal(false)
  async function add(files: File[]) {
    if (c.blocked() || reading() || !files.length) return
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
    field.style.height = "auto"
    field.style.height = Math.min(185, field.scrollHeight) + "px"
  })
  return (
    <div class="column pb-4 md:pb-6">
      <Show
        when={
          c.ready() &&
          c.account.confirmActions &&
          c.supportsProfiles() &&
          c.worker() &&
          !c.chatOnly() &&
          !c.history() &&
          !["restricted", "read_only"].includes(String(c.approval()))
        }
      >
        <NexusApprovalStatus chat={c} />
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
                  Remove the image or choose a provider with image access.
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
                    : c.route()
                      ? "Message Symbiote…"
                      : c.worker()
                        ? "Choose a model…"
                        : "Select a workspace and model…"
              }
              onPaste={(e) => {
                if (e.clipboardData?.files.length) {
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
              <button
                id="model"
                class="choice"
                aria-label="Choose model provider"
                title={c.target() || "Choose model provider"}
                disabled={!c.ready() || c.sending()}
                onClick={() => props.pick("model")}
              >
                <Cpu class="text-lilac" size={16} />
                <span class="truncate">{c.model()?.model || c.profile() || "Provider"}</span>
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
        <div class="btn w-full">
          Read-only session{" "}
          <button class="text-lilac" onClick={() => c.open()}>
            New session
          </button>
        </div>
      </Show>
      <div class="mt-2 flex min-h-4 items-center justify-between gap-2 px-1 text-[11px] text-muted">
        <Show when={c.model()?.subscription === "chatgpt"}>
          <span>
            Using ChatGPT plan ·{" "}
            <a href="https://chatgpt.com/settings/usage" target="_blank" rel="noreferrer">
              Manage usage
            </a>
          </span>
        </Show>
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
                      ? "Select an available provider"
                      : c.model()?.origin +
                        " · " +
                        (!c.chatOnly() && c.model()?.outbound === "workspace"
                          ? "Workspace access"
                          : "Prompt only"))}
        </span>
        <Show
          when={c.size() > 3000 || c.files().length}
          fallback={
            <span class="max-sm:hidden">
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
