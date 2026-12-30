import { type JSX, createEffect, createSignal, For, onCleanup, onMount, Show } from "solid-js"
import { render } from "solid-js/web"
import {
  Archive,
  ChevronRight,
  ChevronsUpDown,
  CircleDot,
  Cpu,
  Ellipsis,
  Folder,
  FolderOpen,
  Menu,
  MessageSquare,
  Monitor,
  PanelLeft,
  PanelRight,
  Pin,
  Plus,
  RefreshCw,
  Search,
  Server,
  Share2,
  SquarePen,
  X,
} from "lucide-solid"
import { createChat, type Chat } from "./chat"
import { Composer } from "./Composer"
import { Dialog, type Panel } from "./Dialogs"
import { gateway } from "./gateway"
import { titleOf, type Account, type Connect, type Session, type Workspace } from "./model"
import { Transcript } from "./Transcript"
import mark from "./mark.png"
import "./style.css"

type MachineLink = (worker?: string) => void

function Details(props: { chat: Chat; gatewayName?: string; close: () => void; machine?: MachineLink }) {
  const c = props.chat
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
            Gateway
          </h3>
          <Show when={props.machine} fallback={<p>{props.gatewayName || c.data()?.agent_host.origin}</p>}>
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
            Inference
          </h3>
          <Show when={c.model()} fallback={<p>{c.target() || "Choose a provider"}</p>}>
            {(model) => (
              <>
                <p>{model().model}</p>
                <Show when={!props.machine}>
                  <p>
                    {model().selector} via {model().provider}
                  </p>
                  <p>
                    {model().destination} · {model().origin}
                  </p>
                  <p>
                    {model().context_tokens.toLocaleString()} tokens · {model().outbound.replace("_", " ")}
                  </p>
                  <p>Billing · {model().billing_owner}</p>
                  <p>{model().features.join(" · ")}</p>
                </Show>
                <Show when={props.machine}>
                  <p>
                    {model().origin} · {model().outbound.replace("_", " ")}
                  </p>
                </Show>
              </>
            )}
          </Show>
        </section>
        <section>
          <h3>
            <Monitor />
            Worker
          </h3>
          <Show when={props.machine && c.worker()}>
            <button class="menu px-0" onClick={() => props.machine?.(c.worker()!.worker)}>
              <span class="truncate">{c.worker()?.worker}</span> <ChevronRight size={14} />
            </button>
          </Show>
          <Show when={!props.machine}>
            <p>
              {c.worker()?.worker} · {c.worker()?.online ? "Online" : "Offline"}
            </p>
            <p>{c.worker()?.tools.join(" · ")}</p>
            <Show when={c.id() && c.worker()?.online && c.worker()?.sections.length}>
              <details
                id="inspector"
                class="mt-4"
                onToggle={(e) => c.setSection(e.currentTarget.open ? c.worker()?.sections[0] || "" : "")}
              >
                <summary class="text-lilac">Inspect worker</summary>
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
  attach: (chat: Chat, account: () => void) => () => void
}

export function App(props: {
  account: Account
  connect: Connect
  demo?: boolean
  host?: ChatHost
  brand?: JSX.Element
  machines?: (chat: Chat, close: () => void, pick: (name: string) => void) => JSX.Element
  navigation?: (chat: Chat) => JSX.Element
  gatewayName?: string
  disconnected?: boolean
}) {
  const c = createChat(props.account, props.connect, () => !!props.disconnected)
  const { open: sidebar, setOpen: setSidebar, closeMobile } = props.host?.sidebar ?? createSidebar()
  const [details, setDetails] = createSignal(false)
  const [modal, setModal] = createSignal<{ panel: Panel; space?: Workspace; item?: Session }>()
  const [filter, setFilter] = createSignal("")
  const group = () => c.spaces().find((s) => s.id === c.group())
  const currentTitle = () => (c.session() ? titleOf(c.session()!) : "New session")
  const close = () => setModal(undefined)
  function panel(panel: Panel, space?: Workspace, item?: Session) {
    setModal({ panel, space, item })
  }
  function select(item?: Session, workspace = "") {
    if ((!item || item.session !== c.id()) && !c.open(item, workspace)) return
    close()
    setFilter(workspace)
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
      .filter((s) => !s.archived && (!filter() || filter() === s.workspace))
      .sort((a, b) => Number(!!b.pinned) - Number(!!a.pinned))
  createEffect(() => {
    if (!c.spaces().some((s) => s.id === filter())) setFilter("")
  })
  onMount(() => {
    if (props.host) onCleanup(props.host.attach(c, () => panel("account")))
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
            {props.machines?.(c, closeMobile, (worker) => {
              if (c.open(undefined, "", worker)) {
                setFilter("")
                props.host?.returnToChat()
              }
            })}
            <div class="eyebrow">
              Workspaces
              <button
                class="icon ml-auto"
                title="Create workspace"
                disabled={!c.ready()}
                onClick={() => panel("space")}
              >
                <Plus size={16} />
              </button>
            </div>
            <For
              each={c.spaces()}
              fallback={
                <button class="menu" disabled={!c.ready()} onClick={() => panel("space")}>
                  <Folder size={16} />
                  Add workspace
                </button>
              }
            >
              {(w, i) => (
                <div class="entry group" classList={{ selected: filter() === w.id }}>
                  <button
                    class="menu"
                    disabled={c.sending()}
                    title={w.label + " · " + w.worker}
                    onClick={() => {
                      if (filter() === w.id) setFilter("")
                      else select(undefined, w.id)
                    }}
                  >
                    <Folder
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
            <div class="eyebrow">
              {filter() ? "Workspace sessions" : "Recent sessions"}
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
                <FolderOpen size={16} />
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
              <i classList={{ connected: c.ready() }} />
              {props.disconnected
                ? "Reconnecting…"
                : props.demo
                  ? "Local demo"
                  : c.ready()
                    ? props.gatewayName || "Gateway online"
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
          <Show
            when={!props.disconnected}
            fallback={
              <div class="m-auto px-6 text-center" role="status">
                <Server class="mx-auto mb-4 text-lilac" size={25} />
                <h2>Waiting for the gateway</h2>
                <p class="mt-2 text-muted">We’ll reopen this session when the gateway reconnects.</p>
              </div>
            }
          >
            <Transcript chat={c} draft={draft} />
          </Show>
          <Composer chat={c} pick={panel} />
        </section>
      </main>
      <Show when={details()}>
        <button class="shade details-shade" aria-label="Dismiss details" onClick={() => setDetails(false)} />
        <Details
          chat={c}
          gatewayName={props.gatewayName}
          machine={props.host?.machine}
          close={() => setDetails(false)}
        />
      </Show>
      <Show when={modal()} keyed>
        {(m) => (
          <Dialog
            gatewayName={props.gatewayName}
            embedded={!!props.host}
            hosted={!!props.machines && !props.demo}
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
