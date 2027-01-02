import { createMemo, createSignal, For, Index, Show } from "solid-js"
import {
  ArrowLeft,
  Check,
  ChevronRight,
  CircleAlert,
  Clock,
  GitFork,
  LoaderCircle,
  ShieldCheck,
} from "lucide-solid"
import type { Chat } from "./chat"
import { revisionName } from "./approvals"
import {
  bytes,
  handoffIssue,
  limit,
  titleOf,
  type Agent,
  type HandoffConfig,
  type HandoffPermissions,
  type HandoffReview,
} from "./model"

export function DelegationChoice(props: {
  chat: Chat
  edit?: boolean
  checked: boolean
  change: (value: boolean) => void
}) {
  const c = props.chat
  return (
    <Show when={c.delegation() !== undefined}>
      <Show
        when={c.delegation() === 0}
        fallback={
          <span class="inline-flex items-center gap-1.5 text-xs text-muted">
            <GitFork size={13} /> Automatic subagents ·{" "}
            {c.delegation() === 1 ? "serial" : "up to " + c.delegation() + " in parallel"}
          </span>
        }
      >
        <label
          class="inline-flex min-h-7 cursor-pointer items-center gap-2 text-xs hover:text-white"
          classList={{ "text-lilac": props.checked }}
          title="Allow local subagents and requests to delegate to other machines for this message only. Remote tasks require approval."
        >
          <input
            id={props.edit ? "edit-allow-delegation" : "allow-delegation"}
            type="checkbox"
            class="m-0 size-4 cursor-pointer accent-lilac"
            checked={props.checked}
            disabled={c.blocked() || c.active()}
            onChange={(e) => props.change(e.currentTarget.checked)}
          />
          {props.edit ? "Allow subagents for this edit" : "Allow subagents this turn"}
        </label>
      </Show>
    </Show>
  )
}

const states = {
  queued: ["Queued", Clock, "text-muted"],
  running: ["Running", LoaderCircle, "text-lilac"],
  approval: ["Approval required", ShieldCheck, "text-amber-200"],
  complete: ["Completed", Check, "text-mint"],
  cancelled: ["Cancelled", CircleAlert, "text-muted"],
  interrupted: ["Interrupted", CircleAlert, "text-amber-200"],
  failed: ["Failed", CircleAlert, "text-rose-300"],
  paused: ["Paused", Clock, "text-amber-200"],
} as const

function AgentRow(props: { chat: Chat; agent: Agent }) {
  const c = props.chat
  const state = () => states[props.agent.state]
  const title = () => titleOf({ session: props.agent.session, preview: props.agent.title })
  return (
    <button
      class="group flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left hover:bg-white/5"
      data-agent={props.agent.session}
      data-state={props.agent.state}
      disabled={!c.ready() || c.busy() || c.sending()}
      onClick={() => c.open(props.agent)}
    >
      <span class="flex min-w-0 flex-1 flex-wrap items-center gap-x-3 gap-y-1">
        <span class="min-w-0 flex-1 basis-36 text-[13px] text-soft group-hover:text-white">
          <span class="block truncate text-xs text-muted">
            {props.agent.machine || c.worker()?.machine || "Local"}
          </span>
          <span class="line-clamp-2 font-medium">{title()}</span>
        </span>
        <Show when={state()} keyed>
          {([label, Icon, color]) => (
            <span class={"inline-flex items-center gap-1.5 text-xs " + color}>
              <Icon size={14} classList={{ "animate-spin": props.agent.state === "running" }} />
              {label}
            </span>
          )}
        </Show>
        <Show when={props.agent.summary}>
          <span class="line-clamp-2 basis-full text-xs leading-5 text-muted">{props.agent.summary}</span>
        </Show>
      </span>
      <ChevronRight size={15} class="text-muted group-hover:text-lilac" />
    </button>
  )
}

export function Subagents({ chat: c }: { chat: Chat }) {
  const [expanded, setExpanded] = createSignal("")
  const open = () => expanded() === c.id()
  const count = (state: Agent["state"]) => c.agents().filter((a) => a.state === state).length
  const pending = createMemo(() => count("approval"))
  const executing = createMemo(() => count("running"))
  return (
    <>
      <Show when={c.parentId()}>
        {(parent) => (
          <div class="column flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1 border-b border-edge py-2 text-xs">
            <button
              class="inline-flex min-h-8 items-center gap-1.5 font-medium text-lilac hover:underline"
              id="back-to-parent"
              disabled={c.busy() || c.sending()}
              onClick={() => c.open({ session: parent() })}
            >
              <ArrowLeft size={15} /> Back to parent
            </button>
            <span class="min-w-0 flex-1 truncate text-right text-soft">
              Subagent · {c.remoteMachine() || c.workspaceName(c.session()?.worker)}
            </span>
          </div>
        )}
      </Show>
      <Show when={c.agents().length || c.agentsUnavailable()}>
        <section
          class="column mt-2 shrink-0 rounded-xl border border-edge bg-panel text-xs"
          aria-label="Subagents"
        >
          <Show
            when={!c.agentsUnavailable()}
            fallback={
              <p class="px-3 py-2 text-muted">
                Subagent status unavailable.{" "}
                <button class="text-lilac hover:underline" disabled={c.sending()} onClick={c.refreshCurrent}>
                  Refresh
                </button>
              </p>
            }
          >
            <button
              id="subagents-toggle"
              aria-expanded={open()}
              aria-controls="subagents"
              class="flex min-h-10 w-full items-center gap-2 rounded-xl px-3 py-2 hover:bg-white/[.03]"
              onClick={() => setExpanded(open() ? "" : c.id())}
            >
              <GitFork class="text-lilac" size={15} />
              <strong class="shrink-0 text-[13px] font-medium">Subagents</strong>
              <span
                class="ml-auto flex min-w-0 flex-wrap justify-end gap-x-3 gap-y-1 text-right text-muted"
                aria-live="polite"
              >
                <span>
                  {executing()} of {c.agents().length} executing
                </span>
                <Show when={pending()}>
                  <span class="text-amber-200">
                    {pending()} {pending() === 1 ? "approval" : "approvals"} required
                  </span>
                </Show>
              </span>
              <ChevronRight size={15} class="text-muted" classList={{ "rotate-90": open() }} />
            </button>
            <div
              id="subagents"
              hidden={!open()}
              class="max-h-[24dvh] divide-y divide-edge overflow-y-auto overscroll-contain border-t border-edge p-1"
            >
              <Index each={c.agents()}>{(agent) => <AgentRow chat={c} agent={agent()} />}</Index>
            </div>
          </Show>
        </section>
      </Show>
    </>
  )
}

const permissions: [keyof HandoffPermissions, string][] = [
  ["patch", "Reviewed edits"],
  ["test", "Isolated tests"],
  ["host", "Full host access"],
]
const readOnly = { patch: false, test: false, host: false }

export function Handoff(props: { chat: Chat; review: HandoffReview }) {
  const c = props.chat,
    r = props.review
  const suggested = r.suggested
  const custom = () => !!c.handoffDraft()
  const config = () => c.handoffDraft() ?? suggested
  const setConfig = c.editHandoff
  const workspace = () => config().workspace
  const folder = () => {
    const w = workspace()
    return w.kind === "new_folder" ? w : undefined
  }
  const choice = () => {
    const w = workspace()
    return w.kind === "existing" ? w.binding : "new_folder"
  }
  const existing = () => r.workspaces.find((w) => w.binding === choice())
  const supported = () => (folder() ? r.new_folder : existing()?.permissions)
  const label = (w: HandoffReview["workspaces"][number]) =>
    r.workspaces.some((other) => w !== other && w.label === other.label)
      ? w.label + " · " + w.binding
      : w.label
  const enabled = () => permissions.filter(([key]) => config().permissions[key]).map(([, name]) => name)
  const issue = createMemo(() => handoffIssue(config(), supported()))
  function changeWorkspace(value: string) {
    const workspace: HandoffConfig["workspace"] =
      value === "new_folder"
        ? { kind: "new_folder", parent: "", name: "" }
        : { kind: "existing", binding: value }
    // Permissions, particularly host access, are specific to one destination.
    setConfig({ ...config(), workspace, permissions: readOnly })
  }
  function updateFolder(key: "name" | "parent" | "label", value: string) {
    setConfig({
      ...config(),
      workspace: { ...folder()!, [key]: key === "label" && !value ? undefined : value },
    })
  }
  return (
    <>
      <h2 class="mt-2">Delegate to {r.machine_label}</h2>
      <details class="my-2 text-xs leading-5 text-soft">
        <summary class="flex items-center gap-1.5 hover:text-white">
          <ChevronRight size={13} /> Provider inherited from parent · {r.provider.profile}
        </summary>
        <div class="mt-1 break-all rounded-lg bg-black/20 p-2 font-mono">
          <p>Machine · {r.machine}</p>
          <p>Publisher · {r.provider.publisher}</p>
          <p>Revision · {r.provider.revision}</p>
        </div>
      </details>
      <div class="my-3 flex flex-wrap gap-1 text-[13px]">
        <button
          class="min-h-9 rounded-lg border border-edge px-2.5 text-soft aria-pressed:border-lilac/40 aria-pressed:bg-lilac/10 aria-pressed:text-lilac"
          aria-pressed={!custom()}
          onClick={() => setConfig()}
        >
          Use agent suggestions
        </button>
        <button
          class="min-h-9 rounded-lg border border-edge px-2.5 text-soft aria-pressed:border-lilac/40 aria-pressed:bg-lilac/10 aria-pressed:text-lilac"
          aria-pressed={custom()}
          onClick={() => setConfig(config())}
        >
          Customize
        </button>
      </div>
      <Show
        when={custom()}
        fallback={
          <dl class="grid grid-cols-[auto_1fr] gap-x-3 gap-y-2 text-[13px] leading-5">
            <dt class="text-muted">Task</dt>
            <dd id="detail" class="min-w-0 whitespace-pre-wrap">
              {config().task}
            </dd>
            <dt class="text-muted">Workspace</dt>
            <dd class="min-w-0">
              <Show when={folder()} fallback={existing() && label(existing()!)}>
                {(w) => (
                  <>
                    New folder · {[w().parent, w().name].filter(Boolean).join("/")}{" "}
                    {w().label && " · " + w().label}
                  </>
                )}
              </Show>
            </dd>
            <dt class="text-muted">Permissions</dt>
            <dd>{enabled().join(" + ") || "Read only"}</dd>
          </dl>
        }
      >
        <div class="space-y-3">
          <label>
            Task
            <textarea
              id="handoff-task"
              rows="3"
              class="mt-1.5 block w-full resize-y rounded-lg border border-edge bg-[#0f0f15] p-2.5 text-sm font-normal text-white focus:border-lilac"
              value={config().task}
              onInput={(e) => setConfig({ ...config(), task: e.currentTarget.value })}
            />
            <span class="text-xs text-muted">
              {bytes(config().task)} / {limit} bytes
            </span>
          </label>
          <label>
            Workspace
            <select
              id="handoff-workspace"
              value={choice()}
              onChange={(e) => changeWorkspace(e.currentTarget.value)}
            >
              <For each={r.workspaces}>
                {(w) => (
                  <option value={w.binding} selected={choice() === w.binding}>
                    {label(w)}
                  </option>
                )}
              </For>
              <Show when={r.new_folder}>
                <option value="new_folder" selected={!!folder()}>
                  New folder
                </option>
              </Show>
            </select>
          </label>
          <Show when={folder()}>
            <label>
              Parent directory
              <input
                id="handoff-parent"
                placeholder="Browse root"
                value={folder()!.parent}
                onInput={(e) => updateFolder("parent", e.currentTarget.value)}
              />
              <span class="hint">
                Use a relative path such as Projects/app, or leave blank for the browse root.
              </span>
            </label>
            <div class="grid gap-3 sm:grid-cols-2">
              <label>
                Folder name
                <input
                  id="handoff-name"
                  value={folder()!.name}
                  onInput={(e) => updateFolder("name", e.currentTarget.value)}
                />
              </label>
              <label>
                Workspace label (optional)
                <input
                  id="handoff-label"
                  value={folder()!.label || ""}
                  onInput={(e) => updateFolder("label", e.currentTarget.value)}
                />
              </label>
            </div>
          </Show>
          <fieldset>
            <legend class="mb-1 text-[13px] font-medium text-soft">
              Permissions · {enabled().length ? enabled().join(" + ") : "Read only"}
            </legend>
            <div class="flex flex-wrap gap-x-4">
              <For each={permissions}>
                {([key, name]) => (
                  <Show when={supported()?.[key]}>
                    <label class="flex min-h-9 cursor-pointer items-center gap-2">
                      <input
                        type="checkbox"
                        id={"handoff-" + key}
                        class="m-0 size-4 accent-lilac"
                        checked={config().permissions[key]}
                        onChange={(e) =>
                          setConfig({
                            ...config(),
                            permissions: { ...config().permissions, [key]: e.currentTarget.checked },
                          })
                        }
                      />
                      {name}
                    </label>
                  </Show>
                )}
              </For>
            </div>
            <Show when={config().permissions.host}>
              <p class="text-xs text-amber-200">
                Host commands can reach files and credentials outside this workspace.
              </p>
            </Show>
          </fieldset>
        </div>
      </Show>
      <p class="my-3 text-xs leading-5 text-muted">
        {revisionName(c.approval())} · Approve each remote edit, test or host command. No web tools, personal
        preferences or diagnostics.
        <Show when={c.account.confirmActions}> Verify in Nexus.</Show>
      </p>
      <Show when={issue()}>
        <p role="alert" class="mb-2 text-xs text-amber-200">
          {issue()}
        </p>
      </Show>
      <div class="sticky -bottom-4 -mx-4 -mb-4 flex flex-wrap justify-end gap-2 border-t border-amber-300/10 bg-[#221e1a] px-4 py-3">
        <button class="btn" id="deny" onClick={() => c.action(false)}>
          Cancel
        </button>
        <button class="primary" id="allow" disabled={!!issue()} onClick={() => c.action(true, config())}>
          Approve and start
        </button>
      </div>
    </>
  )
}
