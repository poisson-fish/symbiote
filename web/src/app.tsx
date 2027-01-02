import type { ApprovalSettings } from "./approvals"
import { type JSX, createEffect, createMemo, createSignal, For, on, onCleanup, onMount, Show } from "solid-js"
import { render } from "solid-js/web"
import {
  Archive,
  ArrowUpRight,
  ChevronRight,
  ChevronsUpDown,
  CircleDot,
  Cpu,
  Ellipsis,
  Folder,
  Globe,
  Layers,
  Menu,
  MessageSquare,
  PanelLeft,
  PanelRight,
  Pin,
  Plus,
  RefreshCw,
  Search,
  Server,
  Share2,
  SquarePen,
  Wrench,
  X,
} from "lucide-solid"
import { createChat, type Chat } from "./chat"
import { Composer } from "./Composer"
import { Dialog, type Panel } from "./Dialogs"
import { gateway } from "./gateway"
import {
  effectiveTools,
  titleOf,
  type Account,
  type Connect,
  type Session,
  type Collection,
  type FleetStatus,
} from "./model"
import { Transcript } from "./Transcript"
import { Subagents } from "./Subagents"
import mark from "./mark.png"
import "./style.css"

type MachineLink = (worker?: string) => void

function Details(props: {
  chat: Chat
  gatewayName?: string
  close: () => void
  machine?: MachineLink
  providers?: () => void
}) {
  const c = props.chat
  const tools = createMemo(() => effectiveTools(c.data(), c.worker(), c.model(), c.approval(), c.lines()))
  const usage = () => [...c.lines()].reverse().find((l) => l.usage)?.usage
  const tokens = (reported: number | undefined, estimate: number) =>
    reported?.toLocaleString() ?? "≈ " + estimate.toLocaleString()
  onCleanup(() => c.setSection(""))
  return (
    <aside class="details">
      <header class="bar">
        <h2>Session details</h2>
        <button class="icon ml-auto" title="Close details" onClick={props.close}>
          <X size={18} />
        </button>
      </header>
      <div class="space-y-6 overflow-y-auto p-5 text-[13px] text-soft">
        <section>
          <h3>
            <Server />
            Machine
          </h3>
          <Show
            when={props.machine && !c.remoteMachine()}
            fallback={<p>{c.remoteMachine() || props.gatewayName || c.data()?.agent_host.origin}</p>}
          >
            <button class="menu mb-1 px-0" onClick={() => props.machine?.()}>
              <span class="truncate">{props.gatewayName}</span> <ChevronRight size={14} />
            </button>
          </Show>
          <p>
            {c.account.actor} / {c.segment()}
          </p>
        </section>
        <section>
          <h3>
            <Cpu />
            Model
          </h3>
          <Show when={c.model()} fallback={<p>{c.target() || "Choose a model"}</p>}>
            {(model) => (
              <>
                <p class="font-medium text-white">{model().model}</p>
                <p>
                  {c.remoteMachine() ? "Inherited via " + model().provider : model().origin} ·{" "}
                  {model().destination === "hosted" ? "Hosted" : "Local"}
                </p>
                <p>
                  {model().context_tokens.toLocaleString()} tokens ·{" "}
                  {c.chatOnly() || model().outbound !== "workspace" ? "Chat only" : "Workspace tools"}
                </p>
                <Show when={!props.machine}>
                  <p>
                    {model().selector} via {model().provider} · Billing {model().billing_owner}
                  </p>
                </Show>
                <Show when={props.providers}>
                  <button
                    type="button"
                    class="mt-1 inline-flex items-center gap-1 text-xs text-lilac hover:underline"
                    onClick={() => props.providers?.()}
                  >
                    Configure models &amp; web <ArrowUpRight size={13} />
                  </button>
                </Show>
              </>
            )}
          </Show>
        </section>
        <section>
          <h3>
            <Folder />
            Workspace
          </h3>
          <Show when={c.remoteMachine()}>
            <p>Remote workspace and permissions selected at handoff.</p>
          </Show>
          <Show when={c.chatOnly()}>
            <p>No workspace · Chat only</p>
          </Show>
          <Show when={props.machine && c.worker() && !c.chatOnly() && !c.remoteMachine()}>
            <button class="menu px-0" onClick={() => props.machine?.(c.worker()!.worker)}>
              <span class="truncate">{c.workspaceName(c.worker()?.worker)}</span> <ChevronRight size={14} />
            </button>
          </Show>
          <Show when={!props.machine && !c.chatOnly() && !c.remoteMachine()}>
            <p>
              {c.workspaceName(c.worker()?.worker)} · {c.worker()?.online ? "Online" : "Offline"}
            </p>
            <Show when={c.id() && c.worker()?.online && c.worker()?.sections.length}>
              <details
                id="inspector"
                class="mt-4"
                onToggle={(e) => c.setSection(e.currentTarget.open ? c.worker()?.sections[0] || "" : "")}
              >
                <summary class="text-lilac">Inspect machine</summary>
                <select
                  aria-label="Live section"
                  value={c.section()}
                  onChange={(e) => c.setSection(e.currentTarget.value)}
                >
                  <For each={c.worker()?.sections}>{(s) => <option>{s}</option>}</For>
                </select>
                <pre id="report" class="output">
                  {c.report()}
                </pre>
              </details>
            </Show>
          </Show>
        </section>
        <Show when={c.model() && c.worker() && !c.remoteMachine()}>
          <section>
            <h3>
              <Wrench />
              Tools in this chat
            </h3>
            <Show
              when={tools().active.length > 0}
              fallback={
                <p>
                  {tools().mode === "chat_only"
                    ? c.chatOnly()
                      ? "No workspace selected — chat only."
                      : "This model is set to Chat only."
                    : "No active tools for this combination."}
                </p>
              }
            >
              <div class="flex flex-wrap gap-1.5">
                <For each={tools().active}>
                  {(tool) => (
                    <span class="inline-flex items-center gap-1 rounded-md border border-edge bg-white/[.04] px-2 py-1 text-xs text-soft">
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
              <div class="mt-3 space-y-2 border-t border-edge pt-3 text-xs">
                <div class="font-medium text-muted">Unavailable / needs setup</div>
                <For each={tools().blocked}>
                  {(item) => (
                    <div class="space-y-0.5">
                      <div class="font-medium text-amber-200">{item.label}</div>
                      <p class="!mb-0 text-muted">{item.reason}</p>
                      <Show
                        when={
                          (item.target === "models" && props.providers) ||
                          (item.target === "workspace" && props.machine && c.worker() && !c.chatOnly())
                        }
                      >
                        <button
                          type="button"
                          class="inline-flex items-center gap-0.5 text-lilac hover:underline"
                          onClick={() =>
                            item.target === "models"
                              ? props.providers?.()
                              : props.machine?.(c.worker()!.worker)
                          }
                        >
                          {item.target === "models" ? "Open Models & Web" : "Open workspace settings"}
                          <ArrowUpRight size={12} />
                        </button>
                      </Show>
                    </div>
                  )}
                </For>
              </div>
            </Show>
          </section>
        </Show>
        <Show when={usage()}>
          {(u) => (
            <section>
              <h3>
                <CircleDot />
                Last completed turn
              </h3>
              <p>Input · {tokens(u().reported_input_tokens, u().estimated_input_tokens)} tokens</p>
              <p>Output · {tokens(u().reported_output_tokens, u().estimated_output_tokens)} tokens</p>
              <Show when={u().cached_input_tokens}>
                <p>Cached · {u().cached_input_tokens?.toLocaleString()} tokens</p>
              </Show>
              <p>Tool output · {u().tool_bytes.toLocaleString()} bytes</p>
            </section>
          )}
        </Show>
        <Show when={c.id()}>
          <section>
            <h3>
              <MessageSquare />
              Session ID
            </h3>
            <p>{c.id()}</p>
          </section>
        </Show>
      </div>
    </aside>
  )
}

export function createSidebar() {
  const query = matchMedia("(max-width: 850px)")
  const [open, setOpen] = createSignal(!query.matches)
  const resize = () => setOpen(!query.matches)
  query.addEventListener("change", resize)
  onCleanup(() => query.removeEventListener("change", resize))
  return {
    open,
    setOpen,
    closeMobile: () => {
      if (query.matches) setOpen(false)
    },
  }
}

// A host can show another page beside the same sidebar while the session stays mounted.
export type ChatHost = {
  sidebar: ReturnType<typeof createSidebar>
  background: boolean
  returnToChat: () => void
  machine: MachineLink
  providers?: () => void
  switcher: (chat: Chat) => JSX.Element
  workspaceSettings: (worker: string, name: string) => JSX.Element
  addFolder: (select: (worker: string) => void) => JSX.Element
  fleetStatus?: () => FleetStatus
  attach: (chat: Chat, account: () => void) => () => void
}

function WorkspaceList(props: { chat: Chat; host?: ChatHost; select: (worker: string) => void }) {
  const c = props.chat
  const [search, setSearch] = createSignal("")
  const query = () => search().trim().toLowerCase()
  const matches = createMemo(() => {
    const q = query()
    return q ? c.workers().filter((w) => c.workspaceName(w.worker).toLowerCase().includes(q)) : c.workers()
  })
  createEffect(
    on(
      () => c.worker()?.worker,
      (id) => {
        if (id && query() && !matches().some((w) => w.worker === id)) setSearch("")
      },
    ),
  )
  let list!: HTMLDivElement

  // Keep a selection made in the composer visible without scrolling the entire sidebar.
  createEffect(() => {
    const id = c.worker()?.worker
    if (!id || !matches().some((w) => w.worker === id)) return
    queueMicrotask(() => {
      const row = list.querySelector<HTMLElement>("[aria-current=true]")?.parentElement
      if (!row) return
      if (row.offsetTop < list.scrollTop) list.scrollTop = row.offsetTop
      else if (row.offsetTop + row.offsetHeight > list.scrollTop + list.clientHeight)
        list.scrollTop = row.offsetTop + row.offsetHeight - list.clientHeight
    })
  })
  return (
    <section aria-label="Workspaces">
      <div class="eyebrow">
        Workspaces
        <Show when={c.workers().length > 5}>
          <span class="ml-auto pr-3 tabular-nums">
            {query() ? matches().length + " / " : ""}
            {c.workers().length}
          </span>
        </Show>
      </div>
      <Show when={c.data()?.chat_only}>
        {(chat) => (
          <div class="workspace-row">
            <button
              class="menu"
              aria-current={c.chatOnly() ? "true" : undefined}
              disabled={!c.ready() || c.sending()}
              title="Chat without folder access"
              onClick={() => props.select(chat().worker)}
            >
              <MessageSquare size={16} /> No workspace
            </button>
          </div>
        )}
      </Show>
      <Show when={c.workers().length > 5 || search()}>
        <input
          class="field my-1 w-full text-sm"
          type="search"
          aria-label="Search workspaces"
          placeholder="Search workspaces"
          value={search()}
          onInput={(e) => setSearch(e.currentTarget.value)}
        />
      </Show>
      <div ref={list} class="workspace-list relative max-h-[30dvh] overflow-y-auto">
        <For
          each={matches()}
          fallback={
            <Show when={c.workers().length || !c.data()?.chat_only}>
              <p class="px-3 py-2 text-xs text-muted">
                {c.workers().length
                  ? "No matching workspaces"
                  : c.data() || !c.segment()
                    ? "No workspaces yet"
                    : "Syncing workspaces…"}
              </p>
            </Show>
          }
        >
          {(w) => {
            const name = () => c.workspaceName(w.worker)
            return (
              <div class="workspace-row">
                <button
                  class="menu"
                  aria-label={name()}
                  aria-current={c.worker()?.worker === w.worker ? "true" : undefined}
                  title={
                    !w.online
                      ? "Workspace offline"
                      : !w.models.length
                        ? "No models available"
                        : "New session on " + name()
                  }
                  disabled={!c.ready() || c.sending()}
                  onClick={() => props.select(w.worker)}
                >
                  <Folder size={16} />
                  <span class="min-w-0 py-1">
                    <span class="block truncate">{w.label || w.worker}</span>
                    <Show when={c.workspaceSource(w.worker)}>
                      {(source) => <span class="block truncate text-xs text-muted">{source()}</span>}
                    </Show>
                  </span>
                  <Show when={!w.online}>
                    <span class="ml-auto text-xs text-muted">
                      {w.enabled === false ? "Paused" : "Offline"}
                    </span>
                  </Show>
                </button>
                {props.host?.workspaceSettings(w.worker, name())}
              </div>
            )
          }}
        </For>
      </div>
      {props.host?.addFolder(props.select)}
    </section>
  )
}

export function App(props: {
  account: Account
  connect: Connect
  demo?: boolean
  host?: ChatHost
  brand?: JSX.Element
  navigation?: (chat: Chat) => JSX.Element
  gatewayName?: string
  disconnected?: boolean
  initialDraft?: string
  approvals?: () => ApprovalSettings | undefined
}) {
  const c = createChat(
    props.account,
    props.connect,
    () => !!props.disconnected,
    props.initialDraft,
    props.host?.fleetStatus,
    props.approvals,
  )
  const { open: sidebar, setOpen: setSidebar, closeMobile } = props.host?.sidebar ?? createSidebar()
  const [details, setDetails] = createSignal(false)
  const [dismissed, setDismissed] = createSignal("")
  const upgradeNotice = createMemo(() => {
    const data = c.data()
    if (!data?.provider_settings?.upgraded) return
    const key = "symbiote.machine-providers/" + data.agent_host.id
    if (dismissed() === key) return
    try {
      if (localStorage.getItem(key)) return
    } catch {
      // The preference is optional when browser storage is blocked.
    }
    return key
  })
  function dismissUpgrade() {
    const key = upgradeNotice()
    if (!key) return
    setDismissed(key)
    try {
      localStorage.setItem(key, "1")
    } catch {
      // Already hidden for this view.
    }
  }
  const [modal, setModal] = createSignal<{ panel: Panel; space?: Collection; item?: Session }>()
  const [filter, setFilter] = createSignal("")
  const group = () => c.spaces().find((s) => s.id === c.group())
  const currentTitle = () => (c.session() ? titleOf(c.session()!) : "New session")
  const close = () => setModal(undefined)
  function panel(panel: Panel, space?: Collection, item?: Session) {
    setModal({ panel, space, item })
  }
  function select(item?: Session, collection = "") {
    if ((!item || item.session !== c.id()) && !c.open(item, collection)) return
    close()
    setFilter(collection)
    closeMobile()
    props.host?.returnToChat()
  }
  function draft(text: string) {
    if (c.text() && c.text() !== text && !confirm("Replace the current draft?")) return
    c.setText(text)
    document.getElementById("prompt")?.focus()
  }
  const recent = () =>
    c
      .sessions()
      .filter(
        (s) =>
          !s.archived &&
          !s.parent_session &&
          s.worker === c.worker()?.worker &&
          (!filter() || filter() === s.collection),
      )
      .sort((a, b) => Number(!!b.pinned) - Number(!!a.pinned))
  createEffect(() => {
    if (!c.spaces().some((s) => s.id === filter() && s.worker === c.worker()?.worker)) setFilter("")
  })
  onMount(() => {
    if (props.host) onCleanup(props.host.attach(c, () => panel("account")))
    if (props.initialDraft) document.getElementById("prompt")?.focus()
    function key(e: KeyboardEvent) {
      if (document.querySelector("dialog[open]")) return
      if (e.key === "Escape" && !modal()) {
        if (details()) setDetails(false)
        else closeMobile()
      }
      if (!(e.metaKey || e.ctrlKey) || modal() || c.sending()) return
      if (e.key.toLowerCase() === "k") {
        e.preventDefault()
        panel("search")
      }
      if (e.key.toLowerCase() === "o" && e.shiftKey) {
        e.preventDefault()
        select(undefined, c.group())
      }
    }
    document.addEventListener("keydown", key)
    onCleanup(() => {
      document.removeEventListener("keydown", key)
    })
  })
  createEffect(() => {
    if (props.host?.background) setDetails(false)
  })
  return (
    <div class="shell">
      <Show when={sidebar()}>
        <button class="shade" aria-label="Dismiss sidebar" onClick={() => setSidebar(false)} />
        <aside class="sidebar">
          <div class="flex h-17 shrink-0 items-center gap-2.5 px-5">
            <Show
              when={props.brand}
              fallback={
                <>
                  <img src={mark} class="w-10" alt="" />
                  <span class="text-xl font-semibold tracking-[-.045em]">Symbiote</span>
                </>
              }
            >
              {(brand) => brand()}
            </Show>
            <button class="icon ml-auto" title="Collapse sidebar" onClick={() => setSidebar(false)}>
              <PanelLeft size={17} />
            </button>
          </div>
          <div class="space-y-1 px-3.5 pt-2">
            <button
              class="primary w-full"
              disabled={c.sending()}
              onClick={() => select(undefined, filter() || c.group())}
            >
              <SquarePen size={16} />
              New session<kbd class="ml-auto">⇧ ⌘ O</kbd>
            </button>
            <button class="menu" onClick={() => panel("search")}>
              <Search size={17} />
              Search sessions<kbd class="ml-auto">⌘ K</kbd>
            </button>
          </div>
          <div class="min-h-0 flex-1 overflow-y-auto px-3.5 pb-3">
            {props.host?.switcher(c)}
            <WorkspaceList
              chat={c}
              host={props.host}
              select={(worker) => {
                if (!c.id() && (c.text() || c.files().length)) c.choose(worker)
                else if (!c.open(undefined, "", worker)) return
                setFilter("")
                closeMobile()
                props.host?.returnToChat()
              }}
            />
            <Show when={c.worker()}>
              <Show when={!c.chatOnly()}>
                <div class="eyebrow">
                  Collections
                  <button
                    class="icon ml-auto"
                    title="Create collection"
                    disabled={!c.ready()}
                    onClick={() => panel("space")}
                  >
                    <Plus size={16} />
                  </button>
                </div>
                <For each={c.spaces().filter((w) => w.worker === c.worker()?.worker)}>
                  {(w, i) => (
                    <div class="entry group" classList={{ selected: filter() === w.id }}>
                      <button
                        class="menu"
                        disabled={c.sending()}
                        title={w.label + " · " + c.workspaceName(w.worker)}
                        onClick={() => {
                          if (filter() === w.id) setFilter("")
                          else select(undefined, w.id)
                        }}
                      >
                        <Layers
                          size={17}
                          class={["text-lilac", "text-sky-300", "text-[#eda56a]", "text-mint"][i() % 4]}
                        />
                        <span class="truncate">{w.label}</span>
                      </button>
                      <button class="icon end" title={"Manage " + w.label} onClick={() => panel("space", w)}>
                        <Ellipsis size={16} />
                      </button>
                    </div>
                  )}
                </For>
              </Show>
              <div class="eyebrow">
                {filter() ? "Collection sessions" : "Recent sessions"}
                <Show when={filter()}>
                  <button class="icon ml-auto" title="All sessions" onClick={() => setFilter("")}>
                    <X size={14} />
                  </button>
                </Show>
              </div>
              <For
                each={recent()}
                fallback={<p class="px-2 py-2 text-[13px] text-muted">No sessions here yet</p>}
              >
                {(s) => (
                  <div
                    class="entry group"
                    classList={{ selected: !props.host?.background && c.id() === s.session }}
                  >
                    <button
                      class="menu"
                      data-session={s.session}
                      aria-current={!props.host?.background && c.id() === s.session ? "page" : undefined}
                      title={titleOf(s)}
                      onClick={() => select(s)}
                    >
                      {s.active ? (
                        <CircleDot size={15} class="animate-pulse text-mint" />
                      ) : s.pinned ? (
                        <Pin size={14} />
                      ) : (
                        <MessageSquare size={15} />
                      )}
                      <span class="truncate">{titleOf(s)}</span>
                    </button>
                    <button
                      class="icon end"
                      title={"Manage " + titleOf(s)}
                      onClick={() => panel("session", undefined, s)}
                    >
                      <Ellipsis size={16} />
                    </button>
                  </div>
                )}
              </For>
            </Show>
            <button class="menu mt-3" onClick={() => panel("archive")}>
              <Archive size={16} />
              Archived
            </button>
          </div>
          {props.navigation?.(c)}
          <Show when={!props.host}>
            <button class="account" onClick={() => panel("account")}>
              <span class="avatar">{c.account.actor.slice(0, 2).toUpperCase()}</span>
              <div class="min-w-0">
                <div class="truncate font-medium">{c.account.actor}</div>
                <div class="truncate text-xs text-muted">{c.segment()}</div>
              </div>
              <ChevronsUpDown class="ml-auto text-muted" size={16} />
            </button>
          </Show>
        </aside>
      </Show>
      <main class="flex min-w-0 flex-1 flex-col" hidden={props.host?.background}>
        <header class="bar">
          <button
            class="icon"
            classList={{ "desktop-hidden": sidebar() }}
            title="Show sidebar"
            onClick={() => setSidebar(true)}
          >
            <Menu size={19} />
          </button>
          <Show when={group()}>
            {(g) => (
              <div class="hidden min-w-0 max-w-[34%] items-center gap-2 text-muted md:flex">
                <Layers size={16} />
                <button class="truncate" onClick={() => panel("space", g())}>
                  {g().label}
                </button>
                <ChevronRight size={14} />
              </div>
            )}
          </Show>
          <button
            class="min-w-0 truncate text-left font-medium"
            title={currentTitle()}
            disabled={!c.session()}
            onClick={() => panel("session", undefined, c.session())}
          >
            {currentTitle()}
          </button>
          <div class="ml-auto flex shrink-0 items-center gap-1">
            <span class="online hidden max-w-52 truncate lg:flex">
              <i classList={{ connected: c.ready() || (!!c.data() && navigator.onLine) }} />
              {props.disconnected
                ? "Reconnecting…"
                : props.demo
                  ? "Local demo"
                  : c.ready() || (c.data() && navigator.onLine)
                    ? props.gatewayName || "Chat host online"
                    : navigator.onLine
                      ? "Connecting"
                      : "Offline"}
            </span>
            <button
              id="reload"
              class="icon"
              title="Refresh sessions"
              disabled={c.sending()}
              onClick={c.refresh}
            >
              <RefreshCw size={16} />
            </button>
            <Show when={c.session()?.manage}>
              <button class="icon" title="Share session" onClick={() => panel("share")}>
                <Share2 size={16} />
              </button>
            </Show>
            <Show when={c.session()}>
              <button
                class="icon"
                title="Session options"
                onClick={() => panel("session", undefined, c.session())}
              >
                <Ellipsis size={18} />
              </button>
            </Show>
            <div class="mx-1 hidden h-4 w-px bg-edge sm:block" />
            <button
              class="icon"
              aria-pressed={details()}
              title="Session details"
              onClick={() => setDetails(!details())}
            >
              <PanelRight size={18} />
            </button>
          </div>
        </header>
        <section id="session" data-id={c.session()?.session || ""} class="flex min-h-0 flex-1 flex-col">
          <Show when={upgradeNotice()}>
            <div
              role="status"
              class="flex items-center gap-3 border-b border-edge px-5 py-3 text-[13px] text-soft"
            >
              <p class="flex-1">
                Providers now work across all your folders. Check the model and its file access before
                sending. Choose No workspace for chat without tools.
              </p>
              <button class="icon" title="Dismiss provider update" onClick={dismissUpgrade}>
                <X size={16} />
              </button>
            </div>
          </Show>
          <Subagents chat={c} />
          <Transcript chat={c} draft={draft} pick={() => panel("model")} />
          <Composer chat={c} pick={panel} machine={props.host?.machine} providers={props.host?.providers} />
        </section>
      </main>
      <Show when={details()}>
        <button class="shade details-shade" aria-label="Dismiss details" onClick={() => setDetails(false)} />
        <Details
          chat={c}
          gatewayName={props.gatewayName}
          machine={props.host?.machine}
          providers={props.host?.providers}
          close={() => setDetails(false)}
        />
      </Show>
      <Show when={modal()} keyed>
        {(m) => (
          <Dialog
            gatewayName={props.gatewayName}
            embedded={!!props.host}
            hosted={!!props.host && !props.demo}
            machine={props.host?.machine}
            providers={props.host?.providers}
            {...m}
            chat={c}
            close={close}
            select={select}
          />
        )}
      </Show>
    </div>
  )
}

export async function start(account: Account, expired: () => void) {
  const connect = await gateway(account, expired)
  const root = document.getElementById("chat")!
  const dispose = render(() => <App account={account} connect={connect} />, root)
  return { close: dispose }
}
