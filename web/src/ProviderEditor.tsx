import { createMemo, createSignal, For, Show } from "solid-js"
import { Pencil, Plus, Trash2 } from "lucide-solid"
import type { Chat } from "./chat"
import { providerIssue, type ManagedProfile, type Worker } from "./model"

const keyWarning = "The machine can’t read the saved API key. Edit this provider to replace it."

// Show saved profiles that aren't usable here alongside the real model
// choices, even when the built-in demo model makes the list nonempty.
export function WorkspaceProviders(p: { chat: Chat; worker: Worker; compact?: boolean }) {
  const [busy, setBusy] = createSignal(false)
  const [error, setError] = createSignal("")
  const name = () => p.chat.workspaceName(p.worker.worker)
  const missing = createMemo(() =>
    p.chat.data()?.provider_settings?.profiles.filter((item) => providerIssue(item, p.worker)),
  )
  async function allow(item: ManagedProfile) {
    if (busy() || providerIssue(item, p.worker) !== "unassigned") return
    const { id, spec, version } = item
    const permissions = [
      spec.read && "read files",
      spec.patch && "propose edits",
      spec.test && "run tests",
      spec.sandbox && "run sandbox commands",
      spec.host && "run host commands",
    ].filter(Boolean)
    const access = permissions.length
      ? "Subject to workspace permissions, this model can " + permissions.join(", ") + " and receive results."
      : "This model will receive your messages and attachments."
    const approval =
      spec.host || spec.sandbox ? "\nCommand approval mode is " + (spec.command_approval ?? "ask") + "." : ""
    if (!confirm(`Allow ${id} (${spec.model}) in ${name()}?\n${spec.endpoint}\n${access}${approval}`)) return
    setError("")
    setBusy(true)
    try {
      await p.chat.configure({ id, spec, version, workers: [...item.workers, p.worker.workspace_id] })
    } catch (err) {
      setError((err as Error).message)
    } finally {
      setBusy(false)
    }
  }
  return (
    <Show when={missing()?.length}>
      <details open={!p.compact} class="rounded-xl border border-edge p-3 text-[13px]">
        <summary class="cursor-pointer font-medium text-lilac">
          Saved providers needing setup in {name()} ({missing()?.length})
        </summary>
        <For each={missing()}>
          {(item) => (
            <div class="mt-3 flex flex-wrap items-center gap-2 border-t border-edge pt-3">
              <div class="min-w-0 flex-1">
                <strong class="block break-all">{item.spec.model}</strong>
                <span class="break-all text-muted">{item.id}</span>
              </div>
              <Show
                when={providerIssue(item, p.worker) === "unassigned"}
                fallback={
                  <p class="w-full text-amber-200">
                    {item.credential_error
                      ? keyWarning
                      : "Assigned but unavailable. Check the agent log and review the profile in Manage providers."}
                  </p>
                }
              >
                <button
                  type="button"
                  class="btn max-w-full truncate"
                  disabled={!p.chat.ready() || p.chat.sending() || busy()}
                  onClick={() => void allow(item)}
                >
                  Allow in {name()}
                </button>
              </Show>
            </div>
          )}
        </For>
        <Show when={error()}>
          <p role="alert" class="mt-2 text-amber-200">
            {error()}
          </p>
        </Show>
      </details>
    </Show>
  )
}

export function ProviderEditor(p: { chat: Chat }) {
  const c = p.chat
  const settings = () => c.data()?.provider_settings
  const fleet = () => c.fleetStatus?.()
  const labels = createMemo(
    () => new Map(c.workers().map((w) => [w.workspace_id, c.workspaceName(w.worker)])),
  )
  const bindings = createMemo(() => Array.from(labels().keys()))
  const [editing, setEditing] = createSignal<ManagedProfile | "new">()
  const [busy, setBusy] = createSignal(false)
  const [error, setError] = createSignal("")
  const [notice, setNotice] = createSignal("")
  const [preset, setPreset] = createSignal("")
  const [address, setAddress] = createSignal("")
  function edit(item?: ManagedProfile | "new") {
    setError("")
    setNotice("")
    setAddress(item && item !== "new" ? item.spec.endpoint : "")
    setPreset("")
    setEditing(item)
  }
  async function update(input: { id: string; remove?: boolean; [field: string]: unknown }) {
    if (busy()) return
    setBusy(true)
    setError("")
    try {
      await c.configure(input)
      edit()
      const spec = input.spec as { share_fleet?: boolean } | undefined
      const assigned = Array.isArray(input.workers) ? input.workers.length : 0
      setNotice(
        input.remove
          ? "Provider removed."
          : spec?.share_fleet
            ? "Saved for all your workspaces on this machine. Local chats require an attached folder."
            : bindings().length === 0
              ? "Saved without workspace access. Attach a folder, then open its saved providers and choose “Allow in…”"
              : assigned === 0
                ? "Saved without workspace access. Choose a folder in the model picker or edit this provider to allow it in a workspace."
                : "Saved. Choose the profile in a new session to use it.",
      )
    } catch (e) {
      setError((e as Error).message)
    } finally {
      setBusy(false)
    }
  }
  const input =
    "mt-1.5 block h-10 w-full min-w-0 rounded-lg border border-edge bg-[#0f0f15] px-3 text-sm text-white"
  return (
    <div class="space-y-3 text-[13px]">
      <p class="leading-5 text-muted">
        Managed by {c.account.actor} in {c.segment()}. Keys stay in private files on this machine.
      </p>
      <Show when={fleet() === "pending"}>
        <p role="status" class="text-muted">
          Updating fleet sharing in Nexus…
        </p>
      </Show>
      <Show when={fleet() === "failed"}>
        <p role="alert" class="text-amber-200">
          Nexus hasn’t confirmed fleet sharing. Other machines may see outdated settings. Retrying
          automatically.
        </p>
      </Show>
      <Show when={notice()}>
        <p role="status" class="text-mint">
          {notice()}
        </p>
      </Show>
      <Show when={!editing() && error()}>
        <p role="alert" class="text-amber-200">
          {error()}
        </p>
      </Show>
      <Show
        when={editing()}
        keyed
        fallback={
          <>
            <For each={settings()?.publications}>
              {(item) => (
                <details class="border-t border-edge py-3">
                  <summary class="cursor-pointer font-medium">
                    {item.model.model} · {item.model.provider}
                  </summary>
                  <p class="my-2 text-xs text-muted">
                    {item.model.selector} · {item.model.origin} · Billing {item.model.billing_owner} ·{" "}
                    {item.model.outbound === "workspace" ? "Workspace data" : "Prompts only"}
                  </p>
                  <form
                    class="space-y-2"
                    onSubmit={(e) => {
                      e.preventDefault()
                      void update({
                        id: item.model.selector,
                        version: item.version,
                        workers: new FormData(e.currentTarget).getAll("workspace"),
                      })
                    }}
                  >
                    <For each={bindings()}>
                      {(binding) => (
                        <label class="flex gap-2">
                          <input
                            type="checkbox"
                            class="!m-0 !size-4"
                            name="workspace"
                            value={binding}
                            checked={item.workspaces.includes(binding)}
                          />
                          {labels().get(binding)}
                        </label>
                      )}
                    </For>
                    <button class="btn" disabled={busy() || !c.ready()}>
                      Save workspace access
                    </button>
                  </form>
                </details>
              )}
            </For>
            <For each={settings()?.profiles}>
              {(item) => (
                <div class="flex items-center gap-2 border-t border-edge pt-3">
                  <div class="min-w-0 flex-1">
                    <div class="flex items-center gap-2 truncate font-medium">
                      <span class="truncate">{item.id}</span>
                      <Show when={item.spec.share_fleet && !item.credential_error && fleet() === "shared"}>
                        <span class="shrink-0 rounded bg-lilac/15 px-1.5 py-0.5 text-[11px] font-normal text-lilac">
                          Fleet
                        </span>
                      </Show>
                      <Show when={!item.spec.share_fleet && item.workers.length === 0}>
                        <span class="shrink-0 rounded bg-amber-500/15 px-1.5 py-0.5 text-[11px] font-normal text-amber-200">
                          {bindings().length === 0 ? "No workspaces yet" : "Unassigned"}
                        </span>
                      </Show>
                    </div>
                    <div class="truncate text-xs text-muted">
                      {item.spec.model} · {item.spec.daily_runs} runs/day
                      {item.spec.share_fleet
                        ? fleet() === "shared" && !item.credential_error
                          ? " · All workspaces & fleet"
                          : " · Fleet sharing requested"
                        : item.workers.length > 0
                          ? ` · ${item.workers.length} ${item.workers.length === 1 ? "workspace" : "workspaces"}`
                          : ""}
                    </div>
                    <Show when={item.credential_error}>
                      <p class="mt-1 text-xs text-amber-200">{keyWarning}</p>
                    </Show>
                  </div>
                  <button type="button" class="btn" disabled={busy()} onClick={() => edit(item)}>
                    <Pencil size={14} /> Edit
                  </button>
                  <button
                    type="button"
                    class="btn"
                    disabled={busy()}
                    title={"Remove " + item.id}
                    onClick={() => {
                      if (
                        confirm(
                          "Remove " +
                            item.id +
                            " and its stored key? Existing sessions will become read-only.",
                        )
                      )
                        void update({ id: item.id, version: item.version, remove: true })
                    }}
                  >
                    <Trash2 size={14} />
                  </button>
                </div>
              )}
            </For>
            <button type="button" class="btn w-full" disabled={busy()} onClick={() => edit("new")}>
              <Plus size={15} /> Add provider
            </button>
          </>
        }
      >
        {(item) => {
          const current = item === "new" ? undefined : item
          const spec = current?.spec
          const presets = settings()?.presets
          // A visibility refresh may replace the selected worker object
          // while the user is copying a key. Seed these checkboxes once.
          const selectedWorkers = current?.workers ?? bindings()
          const [sandboxOn, setSandboxOn] = createSignal(!!spec?.sandbox)
          const [hostOn, setHostOn] = createSignal(!!spec?.host)
          const [shareFleetOn, setShareFleetOn] = createSignal(!!spec?.share_fleet)
          let key!: HTMLInputElement
          return (
            <form
              onSubmit={(e) => {
                e.preventDefault()
                const data = new FormData(e.currentTarget)
                const endpoint = address().trim()
                const workers = data.getAll("workers")
                const id = current?.id ?? "web-" + data.get("name")
                const destination = spec?.destination ?? data.get("destination")
                const url = new URL(endpoint)
                const local =
                  (/^127\./.test(url.hostname) && /^\d+(\.\d+){3}$/.test(url.hostname)) ||
                  url.hostname === "[::1]"
                if (!current && settings()?.profiles.some((p) => p.id === id))
                  return setError(
                    "That name is already in use. Edit the existing profile or choose another name.",
                  )
                if (
                  url.username ||
                  url.password ||
                  url.search ||
                  url.hash ||
                  !/\/(v1|v1beta\/openai|chat\/completions)\/?$/.test(url.pathname)
                )
                  return setError(
                    "Use a /v1 base or /chat/completions endpoint without credentials, query parameters or fragments.",
                  )
                if (
                  destination === "hosted"
                    ? local || url.protocol !== "https:"
                    : !local || !["http:", "https:"].includes(url.protocol)
                )
                  return setError(
                    "Hosted endpoints require HTTPS. For a local model use a machine loopback address such as http://127.0.0.1:11434/v1.",
                  )
                if (Number(data.get("reply_tokens")) >= Number(data.get("context_tokens")))
                  return setError("Reply tokens must be less than context tokens.")
                const token = key.value.trim()
                if (current?.credential_error && !token)
                  return setError("Enter a replacement API key to save this provider.")
                if (token && !confirm("Save this key on this machine for " + endpoint + "?")) return
                key.value = ""
                void update({
                  id,
                  version: current?.version,
                  workers,
                  key: token || undefined,
                  spec: {
                    model: String(data.get("model")).trim(),
                    endpoint,
                    destination,
                    daily_runs: Number(data.get("daily_runs")),
                    context_tokens: Number(data.get("context_tokens")),
                    reply_tokens: Number(data.get("reply_tokens")),
                    read: data.has("read"),
                    patch: data.has("patch"),
                    test: data.has("test"),
                    sandbox: data.has("sandbox"),
                    host: data.has("host"),
                    usage: data.has("usage"),
                    command_approval: String(data.get("command_approval") || "ask"),
                    share_fleet: data.has("share_fleet"),
                  },
                })
              }}
            >
              <fieldset class="min-w-0 space-y-3" disabled={busy()}>
                <Show
                  when={!current}
                  fallback={
                    <p>
                      Editing <strong>{current?.id}</strong>. A change of model or data access requires a new
                      session.
                    </p>
                  }
                >
                  <label class="block">
                    Provider
                    <select
                      class={input}
                      value={preset()}
                      onChange={(e) => {
                        key.value = ""
                        setPreset(e.currentTarget.value)
                        setAddress(preset())
                      }}
                    >
                      <option value="">Custom · OpenAI-compatible</option>
                      <For each={presets}>{([name, url]) => <option value={url}>{name}</option>}</For>
                    </select>
                  </label>
                  <label class="block">
                    Profile name
                    <div class="flex items-center gap-1">
                      <span class="text-muted">web-</span>
                      <input
                        class={input}
                        name="name"
                        required
                        pattern="[a-zA-Z0-9_\-]{1,44}"
                        placeholder="my-model"
                      />
                    </div>
                  </label>
                </Show>
                <label class="block">
                  Endpoint
                  <input
                    class={input}
                    type="url"
                    maxlength="512"
                    required
                    readOnly={!!current || !!preset()}
                    value={address()}
                    placeholder="https://example.com/v1"
                    onInput={(e) => {
                      setAddress(e.currentTarget.value)
                      key.value = ""
                    }}
                  />
                </label>
                <Show when={!current}>
                  <label class="block">
                    Destination
                    <select
                      class={input}
                      name="destination"
                      value={preset().startsWith("http:") ? "local" : "hosted"}
                    >
                      <option value="hosted">Hosted · HTTPS</option>
                      <option value="local">This machine · local model</option>
                    </select>
                  </label>
                </Show>
                <p class="text-xs leading-5 text-muted">
                  Streaming Chat Completions · use a /v1 base or full /chat/completions URL.
                  <Show when={address().includes("googleapis.com")}>
                    {" "}
                    Use a Google AI Studio key for the project with your developer credits.
                  </Show>
                  <Show when={address().includes("api.openai.com")}>
                    {" "}
                    API usage is billed separately from personal ChatGPT plans.
                  </Show>
                </p>
                <label class="block">
                  Model ID
                  <input
                    class={input}
                    required
                    name="model"
                    maxlength="128"
                    pattern="[!-~]+"
                    title="Use the exact model ID without spaces"
                    value={spec?.model ?? ""}
                  />
                </label>
                <label class="block">
                  API key
                  <Show when={current?.credential_error}>
                    <span class="block text-xs text-amber-200">
                      This machine can’t read the saved key. Enter a replacement to save this profile.
                    </span>
                  </Show>
                  <input
                    ref={key}
                    class={input}
                    type="password"
                    autocomplete="new-password"
                    required={!!current?.credential_error}
                    maxlength="4096"
                    placeholder={
                      current?.credential_error
                        ? "Enter a replacement key"
                        : current?.has_key
                          ? "Leave blank to keep existing key"
                          : "Optional for unauthenticated endpoints"
                    }
                  />
                </label>
                <div class="grid grid-cols-2 gap-3">
                  <label>
                    Context tokens
                    <input
                      class={input}
                      type="number"
                      name="context_tokens"
                      min="2"
                      max="1000000"
                      required
                      value={spec?.context_tokens ?? 16384}
                    />
                  </label>
                  <label>
                    Reply tokens
                    <input
                      class={input}
                      type="number"
                      name="reply_tokens"
                      min="1"
                      max="16384"
                      required
                      value={spec?.reply_tokens ?? 1024}
                    />
                  </label>
                  <label>
                    Runs per day
                    <input
                      class={input}
                      type="number"
                      name="daily_runs"
                      min="1"
                      max="4294967295"
                      required
                      value={spec?.daily_runs ?? 100}
                    />
                  </label>
                </div>
                <label class="flex items-center gap-2">
                  <input class="!m-0 !size-4 shrink-0" name="usage" type="checkbox" checked={spec?.usage} />
                  Request streamed token usage
                </label>
                <label class="flex items-center gap-2">
                  <input
                    class="!m-0 !size-4 shrink-0"
                    name="read"
                    type="checkbox"
                    checked={current ? spec?.read : true}
                  />
                  Allow workspace reads and send results to this model
                </label>
                <label class="flex items-center gap-2">
                  <input class="!m-0 !size-4 shrink-0" name="patch" type="checkbox" checked={spec?.patch} />
                  Allow reviewed file edits
                </label>
                <label class="flex items-center gap-2">
                  <input class="!m-0 !size-4 shrink-0" name="test" type="checkbox" checked={spec?.test} />
                  Allow isolated tests
                </label>
                <label class="flex items-center gap-2">
                  <input
                    class="!m-0 !size-4 shrink-0"
                    name="sandbox"
                    type="checkbox"
                    checked={sandboxOn()}
                    onChange={(e) => setSandboxOn(e.currentTarget.checked)}
                  />
                  Allow sandbox commands (Docker)
                </label>
                <label class="flex items-center gap-2">
                  <input
                    class="!m-0 !size-4 shrink-0"
                    name="host"
                    type="checkbox"
                    checked={hostOn()}
                    onChange={(e) => setHostOn(e.currentTarget.checked)}
                  />
                  Allow full host commands
                </label>
                <Show when={sandboxOn() || hostOn()}>
                  <label class="block">
                    Command approval mode
                    <select class={input} name="command_approval" value={spec?.command_approval ?? "ask"}>
                      <option value="ask">Ask every time</option>
                      <option value="task">Ask once per task</option>
                      <option value="unattended">Unattended</option>
                    </select>
                  </label>
                </Show>
                <label class="flex items-start gap-2 border-t border-edge pt-3">
                  <input
                    class="!m-0 mt-0.5 !size-4 shrink-0"
                    name="share_fleet"
                    type="checkbox"
                    checked={shareFleetOn()}
                    onChange={(e) => setShareFleetOn(e.currentTarget.checked)}
                  />
                  <span>
                    <strong class="font-medium">Share across fleet</strong>
                    <span class="mt-0.5 block text-xs text-muted">
                      Make this model available across all your workspaces on this machine and your other
                      connected machines. Credentials and local endpoints stay on this machine.
                    </span>
                  </span>
                </label>
                <fieldset class="space-y-2 border-t border-edge pt-2">
                  <legend class="pr-2 font-medium">Allow in workspaces</legend>
                  <Show when={bindings().length > 0 && shareFleetOn()}>
                    <p class="text-xs text-muted">
                      This enables all your local workspaces. Other machines need Nexus to confirm sharing.
                    </p>
                  </Show>
                  <Show
                    when={bindings().length > 0 && !shareFleetOn() && current && current.workers.length === 0}
                  >
                    <p class="text-xs text-amber-200">
                      Select at least one workspace below (or enable Share across fleet) so this provider
                      appears for inference.
                    </p>
                  </Show>
                  <For
                    each={bindings()}
                    fallback={
                      <p class="text-xs text-muted">
                        No folders attached. For local chat, add a folder and then allow this provider in it.
                      </p>
                    }
                  >
                    {(binding) => (
                      <label class="flex items-center gap-2">
                        <input
                          class="!m-0 !size-4 shrink-0"
                          name="workers"
                          type="checkbox"
                          value={binding}
                          checked={selectedWorkers.includes(binding)}
                        />
                        {labels().get(binding)}
                      </label>
                    )}
                  </For>
                </fieldset>
                <Show when={error()}>
                  <p role="alert" class="text-amber-200">
                    {error()}
                  </p>
                </Show>
                <div class="flex gap-2">
                  <button class="primary" disabled={!c.ready() || c.sending()}>
                    Save provider
                  </button>
                  <button type="button" class="btn" onClick={() => edit()}>
                    Cancel
                  </button>
                </div>
              </fieldset>
            </form>
          )
        }}
      </Show>
    </div>
  )
}
