import { ApprovalEditor } from "./ApprovalSettings"
import { revisionName } from "./approvals"
import { createSignal, For, onMount, Show, Switch, Match } from "solid-js"
import {
  Archive,
  ArchiveRestore,
  Check,
  Cpu,
  Download,
  Folder,
  Layers,
  MessageSquare,
  LogOut,
  SquarePen,
  Pencil,
  Pin,
  Search,
  Share2,
  Terminal,
  Trash2,
  X,
} from "lucide-solid"
import { canSeeImages, titleOf, toolLabel, type Session, type Collection } from "./model"
import type { Chat } from "./chat"
import { ProviderEditor } from "./ProviderEditor"

export type Panel = "worker" | "model" | "search" | "account" | "share" | "archive" | "space" | "session"
export function Dialog(props: {
  chat: Chat
  panel: Panel
  hosted?: boolean
  embedded?: boolean
  machine?: () => void
  providers?: () => void
  gatewayName?: string
  space?: Collection
  item?: Session
  close: () => void
  select: (s?: Session, group?: string) => void
}) {
  const c = props.chat,
    item = props.item,
    space = props.space
  const [name, setName] = createSignal(space?.label || item?.title || "")
  const [worker, setWorker] = createSignal(space?.worker || c.worker()?.worker || "")
  const [role, setRole] = createSignal("view")
  const [error, setError] = createSignal("")
  const [busy, setBusy] = createSignal(false)
  const choosingWorkspace = () =>
    props.panel === "worker" || (props.panel === "model" && !c.worker() && c.targets().length > 0)
  let dialog!: HTMLDialogElement
  onMount(() => dialog.showModal())
  const headings: Record<Panel, string> = {
    model: "Choose model",
    worker: "Choose workspace",
    space: space ? "Manage collection" : "New collection",
    share: "Share session",
    account: props.embedded ? "Gateway account" : "Account",
    archive: "Archived sessions",
    search: "Search sessions",
    session: "Manage session",
  }
  async function save(fn: () => Promise<unknown>) {
    if (busy()) return
    setBusy(true)
    setError("")
    try {
      await fn()
      props.close()
    } catch (e) {
      setError((e as Error).message)
      setBusy(false)
    }
  }
  function select(worker: string, model?: string) {
    if (c.id() && c.worker()?.worker === worker && (model === undefined || model === c.profile()))
      return props.close()
    const group = c.worker()?.worker === worker ? c.group() : ""
    if (c.id()) c.open(undefined, group, worker, model)
    else c.choose(worker, model)
    props.close()
  }
  function download() {
    const body = c
      .lines()
      .map(
        (l) =>
          "## " +
          l.label +
          (l.turn ? " · " + l.turn.actor + " · " + revisionName(l.turn.profile) : "") +
          "\n\n" +
          l.text,
      )
      .join("\n\n")
    const a = document.createElement("a")
    a.href = URL.createObjectURL(new Blob([body], { type: "text/markdown" }))
    a.download = "symbiote-" + c.id().slice(0, 8) + ".md"
    a.click()
    setTimeout(() => URL.revokeObjectURL(a.href), 1000)
  }
  const results = () =>
    c
      .sessions()
      .filter(
        (s) =>
          (props.panel !== "archive" || s.archived) &&
          [titleOf(s), s.session, s.agent_machine || c.workspaceName(s.worker), s.profile]
            .join(" ")
            .toLowerCase()
            .includes(name().trim().toLowerCase()),
      )
  return (
    <dialog
      ref={dialog}
      class="modal"
      onClose={props.close}
      onClick={(e) => {
        if (e.target === dialog) props.close()
      }}
    >
      <div class="p-5">
        <header class="mb-4 flex items-center justify-between">
          <h2>{headings[choosingWorkspace() ? "worker" : props.panel]}</h2>
          <button class="icon" title="Close" onClick={props.close}>
            <X size={18} />
          </button>
        </header>
        <fieldset class="space-y-3" disabled={busy()}>
          <Switch>
            <Match when={props.panel === "model" || props.panel === "worker"}>
              <p class="hint">
                {props.gatewayName || c.data()?.agent_host.origin} · {c.segment()}
                <Show when={props.panel === "model" && c.worker()}>
                  {" · "}
                  {c.workspaceName(c.worker()?.worker)}
                </Show>
              </p>
              <Show when={props.panel === "model" && c.data()?.provider_settings}>
                <Show
                  when={props.providers}
                  fallback={
                    <details class="space-y-3 rounded-xl border border-edge p-3">
                      <summary class="font-medium text-lilac">Manage providers</summary>
                      <ProviderEditor chat={c} />
                    </details>
                  }
                >
                  <button
                    class="btn"
                    onClick={() => {
                      props.close()
                      props.providers?.()
                    }}
                  >
                    Manage providers
                  </button>
                </Show>
                <Show when={c.data()?.provider_settings?.profiles.some((p) => p.credential_error)}>
                  <p class="text-amber-200">
                    This machine can’t read a saved API key. Replace it in Manage providers.
                  </p>
                </Show>
              </Show>
              <Show when={c.id()}>
                <p class="hint">
                  Changing the destination starts a new session. The current history stays here.
                </p>
              </Show>
              <Show when={c.id() && (c.text() || c.files().length)}>
                <p class="text-amber-200">
                  Starting a new session clears your draft. Check the destination before sending.
                </p>
              </Show>
              <Show when={!c.targets().length}>
                <Show
                  when={c.data()?.provider_settings}
                  fallback={<p>No workspaces available. Ask the owner for access.</p>}
                >
                  <p>This agent requires a folder. Attach one in machine settings.</p>
                  <Show when={props.machine}>
                    <button
                      class="btn"
                      onClick={() => {
                        props.close()
                        props.machine?.()
                      }}
                    >
                      Open machine settings
                    </button>
                  </Show>
                </Show>
              </Show>
              <Show
                when={choosingWorkspace() && c.targets().length}
                fallback={
                  <>
                    <For each={c.worker()?.models}>
                      {(model) => {
                        const visibleFeatures = model.features.filter(
                          (f) => f !== "usage" && (f !== "images" || canSeeImages(c.worker(), model)),
                        )
                        return (
                          <button
                            class="option"
                            aria-pressed={model.selector === c.profile()}
                            onClick={() => select(c.worker()!.worker, model.selector)}
                          >
                            <Cpu size={18} />
                            <div class="min-w-0 flex-1">
                              <strong>{model.model}</strong>
                              <p>
                                {model.selector} via {model.provider} ·{" "}
                                {model.destination === "hosted" ? "Hosted" : "Local"} · {model.origin}
                              </p>
                              <p>
                                {model.context_tokens.toLocaleString()} tokens ·{" "}
                                {c.chatOnly() || model.outbound !== "workspace" ? "Chat only" : "Workspace tools"}
                                {!props.embedded ? ` · Billing ${model.billing_owner}` : ""}
                              </p>
                              <Show when={!c.chatOnly() && model.outbound === "workspace" && visibleFeatures.length}>
                                <p>{visibleFeatures.map(toolLabel).join(" · ")}</p>
                              </Show>
                            </div>
                            {model.selector === c.profile() && <Check size={16} />}
                          </button>
                        )
                      }}
                    </For>
                    <Show when={c.worker() && !c.worker()?.models.length}>
                      <p class="hint">
                        {c.data()?.provider_settings
                          ? "Add a provider in Manage providers or use a model shared by another machine."
                          : "No models available. Ask the owner for access."}
                      </p>
                    </Show>
                  </>
                }
              >
                <input
                  type="search"
                  aria-label="Search workspaces"
                  placeholder="Search workspaces"
                  value={name()}
                  onInput={(e) => setName(e.currentTarget.value)}
                />
                <For
                  each={c
                    .targets()
                    .filter((w) =>
                      c.workspaceName(w.worker).toLowerCase().includes(name().trim().toLowerCase()),
                    )}
                  fallback={<p>No matching workspaces.</p>}
                >
                  {(w) => (
                    <button
                      class="option"
                      disabled={!w.online || (!w.models.length && !c.data()?.provider_settings)}
                      aria-pressed={w.worker === c.worker()?.worker}
                      onClick={() => select(w.worker)}
                    >
                      <Show when={w === c.data()?.chat_only} fallback={<Folder size={18} />}>
                        <MessageSquare size={18} />
                      </Show>
                      <div class="min-w-0 flex-1">
                        <strong>{c.workspaceName(w.worker)}</strong>
                        <p>
                          {w === c.data()?.chat_only
                            ? "Chat without file or command access"
                            : w.enabled === false
                              ? "Paused"
                              : w.online
                                ? "Online"
                                : "Offline"}
                        </p>
                        <Show when={w !== c.data()?.chat_only && w.tools.length > 0}>
                          <p>
                            {w.tools.slice(0, 5).map(toolLabel).join(" · ")}
                            {w.tools.length > 5 ? ` · +${w.tools.length - 5} more` : ""}
                          </p>
                        </Show>
                      </div>
                      {w.worker === c.worker()?.worker && <Check size={16} />}
                    </button>
                  )}
                </For>
              </Show>
            </Match>
            <Match when={props.panel === "search" || props.panel === "archive"}>
              <label class="search-field">
                <Search size={16} />
                <input
                  autofocus
                  type="search"
                  placeholder="Search title, workspace or model"
                  value={name()}
                  onInput={(e) => setName(e.currentTarget.value)}
                />
              </label>
              <For each={results()} fallback={<p class="hint">No matching sessions.</p>}>
                {(s) => (
                  <div class="flex items-center gap-2">
                    <button class="option min-w-0 flex-1" onClick={() => props.select(s)}>
                      <div>
                        <strong>{titleOf(s)}</strong>
                        <p>
                          {s.parent_session && "Subagent · "}
                          {s.agent_machine || c.workspaceName(s.worker)} · {s.profile} {s.archived ? "· Archived" : ""}
                        </p>
                      </div>
                    </button>
                    <Show when={s.archived}>
                      <button
                        class="icon"
                        title="Restore session"
                        aria-label={"Restore " + titleOf(s)}
                        onClick={() => save(() => c.edit(s, { archived: false }))}
                      >
                        <ArchiveRestore size={17} />
                      </button>
                    </Show>
                  </div>
                )}
              </For>
            </Match>
            <Match when={props.panel === "space"}>
              <form
                class="space-y-4"
                onSubmit={(e) => {
                  e.preventDefault()
                  void save(async () => {
                    if (space) await c.change({ op: "rename", id: space.id, label: name() })
                    else {
                      const id = await c.change({ op: "create", worker: worker(), label: name() })
                      if (id) props.select(undefined, id)
                    }
                  })
                }}
              >
                <label>
                  Collection name
                  <input
                    autofocus
                    required
                    maxLength={80}
                    placeholder="Collection name"
                    value={name()}
                    onInput={(e) => setName(e.currentTarget.value)}
                  />
                </label>
                <label>
                  Workspace
                  <select disabled={!!space} onChange={(e) => setWorker(e.currentTarget.value)}>
                    <For each={c.workers()}>
                      {(w) => (
                        <option value={w.worker} selected={w.worker === worker()}>
                          {c.workspaceName(w.worker)}
                        </option>
                      )}
                    </For>
                  </select>
                </label>
                <p class="hint">Organize chats within this workspace. Files and access stay unchanged.</p>
                <button class="primary w-full" disabled={!name().trim() || !worker()}>
                  <Layers size={16} />
                  {space ? "Save changes" : "Create collection"}
                </button>
              </form>
              <Show when={space}>
                <button
                  class="menu text-rose-300"
                  onClick={() => {
                    if (confirm("Remove this collection? Sessions will stay in your history."))
                      void save(() => c.change({ op: "remove", id: space!.id }))
                  }}
                >
                  <Trash2 size={16} />
                  Remove collection
                </button>
              </Show>
            </Match>
            <Match when={props.panel === "session" && item}>
              <form
                class="flex items-end gap-2"
                onSubmit={(e) => {
                  e.preventDefault()
                  void save(() => c.edit(item!, { title: name().trim() || undefined }))
                }}
              >
                <label class="min-w-0 flex-1">
                  Session name
                  <input
                    maxLength={80}
                    value={name()}
                    placeholder={titleOf(item!)}
                    onInput={(e) => setName(e.currentTarget.value)}
                  />
                </label>
                <button class="btn">
                  <Pencil size={15} />
                  Save
                </button>
              </form>
              <Show when={item?.worker !== c.data()?.chat_only?.worker}>
                <label>
                  Collection
                  <select
                    onChange={(e) =>
                      void save(() => c.edit(item!, { collection: e.currentTarget.value || undefined }))
                    }
                  >
                    <option value="">Ungrouped</option>
                    <For each={c.spaces().filter((w) => w.worker === item!.worker)}>
                      {(w) => (
                        <option selected={w.id === item?.collection} value={w.id}>
                          {w.label}
                        </option>
                      )}
                    </For>
                  </select>
                </label>
              </Show>
              <button class="menu" onClick={() => save(() => c.edit(item!, { pinned: !item?.pinned }))}>
                <Pin size={16} />
                {item?.pinned ? "Unpin" : "Pin"} session
              </button>
              <button class="menu" onClick={() => save(() => c.edit(item!, { archived: !item?.archived }))}>
                <Archive size={16} />
                {item?.archived ? "Restore" : "Archive"} session
              </button>
              <Show when={item?.session === c.id()}>
                <button class="menu" onClick={download}>
                  <Download size={16} />
                  Download visible history as Markdown
                </button>
              </Show>
              <Show when={item?.owned}>
                <button
                  class="menu text-rose-300"
                  disabled={c.sending() || (item?.session === c.id() ? c.active() : item?.active)}
                  onClick={() => {
                    if (
                      confirm(
                        `Permanently delete “${titleOf(item!)}” for everyone? This removes all messages and cannot be undone. Workspace changes will remain.`,
                      )
                    )
                      void save(() =>
                        c.change({ op: "delete", session: item!.session, latest: item!.latest ?? null }),
                      )
                  }}
                >
                  <Trash2 size={16} class="text-rose-300" />
                  Delete session
                </button>
              </Show>
              <p class="hint">{item?.session}</p>
            </Match>
            <Match when={props.panel === "share"}>
              <form
                class="space-y-4"
                onSubmit={(e) => {
                  e.preventDefault()
                  void save(() => c.share(name().trim(), role()))
                }}
              >
                <p class="hint">
                  Share this session’s history and tool results with another account in {c.segment()}. Their
                  workspace permissions still apply.
                </p>
                <label>
                  Gateway account
                  <input
                    required
                    autofocus
                    placeholder="Account name"
                    value={name()}
                    onInput={(e) => setName(e.currentTarget.value)}
                  />
                </label>
                <label>
                  Access
                  <select onChange={(e) => setRole(e.currentTarget.value)}>
                    <option value="view">Can view</option>
                    <option value="contribute">Can contribute</option>
                    <option value="remove">Remove access</option>
                  </select>
                </label>
                <button class="primary w-full">
                  <Share2 size={16} />
                  Update access
                </button>
              </form>
            </Match>
            <Match when={props.panel === "account"}>
              <p>
                {c.account.actor} · {props.gatewayName || c.data()?.agent_host.origin || "Local preview"}
              </p>
              <label>
                Segment
                <select
                  onChange={(e) => {
                    c.switchSegment(e.target.value)
                    props.close()
                  }}
                >
                  <For each={c.account.segments}>
                    {(s) => <option selected={s === c.segment()}>{s}</option>}
                  </For>
                </select>
              </label>
              <Show when={c.supportsProfiles() && !props.hosted}>
                <ApprovalEditor settings={c.approvalSettings()} save={c.saveApprovals} />
              </Show>
              <button class="menu" onClick={() => props.select()}>
                <SquarePen size={16} />
                New ungrouped session
              </button>
              <Show
                when={document.getElementById("pairing")}
                fallback={
                  <p class="hint">
                    {props.hosted
                      ? "You’re connected to your gateway. Open Settings to manage your Nexus account."
                      : "This demo runs locally with sample replies. Reload to reset it."}
                  </p>
                }
              >
                <button
                  class="menu"
                  onClick={() => {
                    props.close()
                    ;(document.getElementById("pairing") as HTMLDetailsElement).open = true
                  }}
                >
                  <Terminal size={16} />
                  Pair a terminal
                </button>
                <button class="menu" onClick={() => document.getElementById("signout")?.click()}>
                  <LogOut size={16} />
                  Sign out
                </button>
              </Show>
            </Match>
          </Switch>
        </fieldset>
        <Show when={error()}>
          <p role="alert" class="mt-3 text-amber-200">
            {error()}
          </p>
        </Show>
      </div>
    </dialog>
  )
}
