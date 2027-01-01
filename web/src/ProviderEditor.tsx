import { createMemo, createSignal, For, Show } from "solid-js"
import { Pencil, Plus, Trash2 } from "lucide-solid"
import type { Chat } from "./chat"
import type { ManagedProfile } from "./model"

const keyWarning = "The machine can’t read the saved API key. Edit this provider to replace it."

export function ProviderEditor(p: { chat: Chat }) {
  const c = p.chat
  const settings = () => c.data()?.provider_settings
  const accountLimit = () => settings()?.account_tool_limit === true
  const contextReplies = () => settings()?.context_replies === true
  const machineWide = () => settings()?.machine_wide === true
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
      setNotice(input.remove ? "Provider removed." : "Saved. Choose the model in a new chat.")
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
        {machineWide()
          ? "Use these providers with or without a workspace. Keys stay on this machine."
          : "This agent uses folder permissions. Choose folders when you edit a provider."}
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
                      <Show when={machineWide() && !item.spec.share_fleet}>
                        <span class="shrink-0 text-xs text-muted">This machine</span>
                      </Show>
                      <Show when={!machineWide() && !item.spec.share_fleet && item.workers.length === 0}>
                        <span class="shrink-0 rounded bg-amber-500/15 px-1.5 py-0.5 text-[11px] font-normal text-amber-200">
                          {bindings().length === 0 ? "No workspaces yet" : "Unassigned"}
                        </span>
                      </Show>
                    </div>
                    <div class="truncate text-xs text-muted">
                      {item.spec.model} · {item.spec.daily_runs} runs/day
                      {item.spec.share_fleet
                        ? fleet() === "shared" && !item.credential_error
                          ? " · Shared across fleet"
                          : " · Fleet sharing requested"
                        : !machineWide() && item.workers.length > 0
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
          const previous = spec?.run_limits
          const modelCap = accountLimit()
            ? previous?.model_calls ?? (previous?.steps === 8 ? "" : previous?.steps ?? "")
            : previous?.steps ?? 8
          const presets = settings()?.presets
          // A visibility refresh may replace the selected worker object
          // while the user is copying a key. Seed these checkboxes once.
          const selectedWorkers = current?.workers ?? bindings()
          const [readOn, setReadOn] = createSignal(current ? !!spec?.read : true)
          const [patchOn, setPatchOn] = createSignal(!!spec?.patch)
          const [sandboxOn, setSandboxOn] = createSignal(!!spec?.sandbox)
          const [hostOn, setHostOn] = createSignal(!!spec?.host)
          const [hosted, setHosted] = createSignal(!spec || spec.destination === "hosted")
          const webTools = () => settings()?.web_tools ?? []
          const [shareFleetOn, setShareFleetOn] = createSignal(!!spec?.share_fleet)
          // A fleet model can serve a different chat host. Only that host needs
          // the search credential. Older agents omit web_tools altogether.
          const showSearch = () =>
            spec?.web_search ||
            webTools().includes("web_search") ||
            (settings()?.web_tools !== undefined && (machineWide() || shareFleetOn()))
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
                  !/\/(v1|v1beta\/openai|chat\/completions|messages)\/?$/.test(url.pathname)
                )
                  return setError(
                    "Use /v1, /chat/completions or /messages without credentials, query parameters or fragments.",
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
                const runTokens = Number(data.get("run_tokens"))
                if (runTokens && runTokens <= Number(data.get("reply_tokens")))
                  return setError("Run tokens must be greater than reply tokens.")
                const token = key.value.trim()
                if (current?.credential_error && !token)
                  return setError("Enter a replacement API key to save this provider.")
                if (token && !confirm("Save this key on this machine for " + endpoint + "?")) return
                key.value = ""
                void update({
                  id,
                  version: current?.version,
                  ...(machineWide() ? {} : { workers }),
                  key: token || undefined,
                  spec: {
                    model: String(data.get("model")).trim(),
                    endpoint,
                    destination,
                    daily_runs: Number(data.get("daily_runs")),
                    ...(data.has("steps")
                      ? {
                          run_limits: {
                            tokens: runTokens || null,
                            ...(accountLimit()
                              ? { model_calls: Number(data.get("steps")) || undefined }
                              : { steps: Number(data.get("steps")) }),
                          },
                        }
                      : {}),
                    context_tokens: Number(data.get("context_tokens")),
                    ...(contextReplies() ? {} : { reply_tokens: Number(data.get("reply_tokens")) }),
                    read: data.has("read"),
                    patch: data.has("patch"),
                    ...(settings()?.file_tools ? { grep: data.has("grep"), create: data.has("create") } : {}),
                    test: data.has("test"),
                    sandbox: data.has("sandbox"),
                    host: data.has("host"),
                    ...(settings()?.worker_context
                      ? {
                          worker_system: data.has("worker_system"),
                          worker_gpus: data.has("worker_gpus"),
                          worker_network: data.has("worker_network"),
                        }
                      : {}),
                    ...(settings()?.web_tools
                      ? {
                          web_search: data.has("web_search"),
                          fetch_page: data.has("fetch_page"),
                          ...(webTools().includes("browser") || spec?.browser
                            ? { browser: data.has("browser") }
                            : {}),
                        }
                      : {}),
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
                        setHosted(!preset().startsWith("http:"))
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
                      value={hosted() ? "hosted" : "local"}
                      onChange={(e) => setHosted(e.currentTarget.value === "hosted")}
                    >
                      <option value="hosted">Hosted · HTTPS</option>
                      <option value="local">This machine · local model</option>
                    </select>
                  </label>
                </Show>
                <p class="text-xs leading-5 text-muted">
                  Use a /v1 base, a /chat/completions endpoint or a native /messages endpoint.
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
                  <Show when={!contextReplies()}>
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
                  </Show>
                  <Show when={settings()?.run_limits}>
                    <label>
                      Run tokens
                      <input
                        class={input}
                        type="number"
                        name="run_tokens"
                        min="2"
                        max="1000000"
                        placeholder={contextReplies() ? "No cumulative cap" : "Match context"}
                        value={spec?.run_limits?.tokens ?? ""}
                      />
                    </label>
                    <label>
                      Model calls per run
                      <input
                        class={input}
                        type="number"
                        name="steps"
                        min="1"
                        max={accountLimit() ? "4294967295" : "32"}
                        required={!accountLimit()}
                        placeholder="No provider cap"
                        value={modelCap}
                      />
                    </label>
                  </Show>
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
                <Show when={settings()?.run_limits}>
                  <p class="text-xs leading-5 text-muted">
                    <Show when={contextReplies()} fallback="Context limits one call. Leave run tokens blank to match context.">
                      Each reply can use the context left after input. Leave run tokens blank for no cumulative cap.
                    </Show>{" "}
                    Run tokens cover input and output across all calls, including the final answer.
                    <Show when={accountLimit()}>
                      {" "}An optional model call cap includes the final answer and can stop a turn before
                      the tool limit in your account settings.
                    </Show>
                  </p>
                </Show>
                <Show when={shareFleetOn()}>
                  <p class="text-xs leading-5 text-muted">
                    Each local turn and each incoming fleet model call uses one daily unit.
                  </p>
                </Show>
                <label class="flex items-center gap-2">
                  <input class="!m-0 !size-4 shrink-0" name="usage" type="checkbox" checked={spec?.usage} />
                  Request streamed token usage
                </label>
                <label class="flex items-center gap-2">
                  <input
                    class="!m-0 !size-4 shrink-0"
                    name="read"
                    type="checkbox"
                    checked={readOn()}
                    onChange={(e) => setReadOn(e.currentTarget.checked)}
                  />
                  Allow file reads and send results to this model when a workspace is selected
                </label>
                <Show when={settings()?.file_tools && readOn()}>
                  <label class="ml-6 flex items-center gap-2">
                    <input class="!m-0 !size-4 shrink-0" name="grep" type="checkbox" checked={spec?.grep} />
                    Allow recursive text search across workspace files
                  </label>
                </Show>
                <p class="text-xs leading-5 text-muted">
                  {c.account.verifiedTurbo
                    ? "Verified Turbo auto-approves enabled actions for 15 minutes, even with Ask every time. Other Nexus profiles require manual review."
                    : c.account.confirmActions
                      ? "This agent requires confirmation for each edit, test, command and web request, even with Turbo."
                      : "Turbo and custom approval profiles can approve enabled actions automatically, including commands set to ask every time."}
                </p>
                <label class="flex items-center gap-2">
                  <input
                    class="!m-0 !size-4 shrink-0"
                    name="patch"
                    type="checkbox"
                    checked={patchOn()}
                    onChange={(e) => setPatchOn(e.currentTarget.checked)}
                  />
                  Allow file edits
                </label>
                <Show when={settings()?.file_tools && patchOn()}>
                  <label class="ml-6 flex items-center gap-2">
                    <input class="!m-0 !size-4 shrink-0" name="create" type="checkbox" checked={spec?.create} />
                    Allow creation of new files
                  </label>
                </Show>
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
                <Show when={settings()?.worker_context}>
                  <fieldset class="space-y-2 border-t border-edge pt-3">
                    <legend class="pr-2 font-medium">Worker details in the system prompt</legend>
                    <p class="text-xs leading-5 text-muted">
                      Send selected details to this model on each workspace turn. Requires matching
                      diagnostic permissions. Replies can repeat these details.
                    </p>
                    <label class="flex items-center gap-2">
                      <input class="!m-0 !size-4" type="checkbox" name="worker_system" checked={spec?.worker_system} />
                      OS, CPU, memory, free disk space and shell
                    </label>
                    <label class="flex items-center gap-2">
                      <input class="!m-0 !size-4" type="checkbox" name="worker_gpus" checked={spec?.worker_gpus} />
                      Detected GPUs
                    </label>
                    <label class="flex items-center gap-2">
                      <input class="!m-0 !size-4" type="checkbox" name="worker_network" checked={spec?.worker_network} />
                      Network interfaces and IP addresses
                    </label>
                  </fieldset>
                </Show>
                <Show when={!hosted() && webTools().includes("web_search")}>
                  <p class="text-xs text-muted">Web search requires a hosted model. This profile is local.</p>
                </Show>
                <Show when={hosted() && (webTools().length || showSearch() || spec?.fetch_page || spec?.browser)}>
                  <fieldset class="space-y-2 border-t border-edge pt-3">
                    <legend class="pr-2 font-medium">Public web</legend>
                    <p class="text-xs leading-5 text-muted">
                      {machineWide()
                        ? "Also enable access in the workspace’s tool settings."
                        : "Requires gateway configuration and workspace grants."}{" "}
                      {c.account.verifiedTurbo
                        ? "Verified Turbo can send web requests automatically."
                        : c.account.confirmActions
                          ? "Confirm each web request in Nexus."
                          : "Turbo and custom profiles can send requests automatically."}
                    </p>
                    <Show when={showSearch()}>
                      <label class="flex items-center gap-2">
                        <input
                          class="!m-0 !size-4"
                          type="checkbox"
                          name="web_search"
                          checked={spec?.web_search}
                        />
                        Search the web
                      </label>
                      <Show when={!webTools().includes("web_search")}>
                        <p class="text-xs leading-5 text-muted">
                          Search is off on this machine. Set up search on the chat host under Tools → Web
                          services. A shared model uses the chat host’s key.
                        </p>
                      </Show>
                    </Show>
                    <Show when={webTools().includes("fetch_page") || spec?.fetch_page}>
                      <label class="flex items-center gap-2">
                        <input class="!m-0 !size-4" type="checkbox" name="fetch_page" checked={spec?.fetch_page} />
                        Fetch public pages
                      </label>
                    </Show>
                    <Show when={webTools().includes("browser") || spec?.browser}>
                      <label class="flex items-center gap-2">
                        <input class="!m-0 !size-4" type="checkbox" name="browser" checked={spec?.browser} />
                        Use the isolated browser
                      </label>
                    </Show>
                  </fieldset>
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
                      Make this model available to other connected machines in your team. Credentials and
                      local endpoints stay on this machine.
                    </span>
                  </span>
                </label>
                <Show when={!machineWide()}>
                  <fieldset class="space-y-2 border-t border-edge pt-2">
                    <legend class="pr-2 font-medium">Allow in workspaces</legend>
                    <Show when={bindings().length > 0 && shareFleetOn()}>
                      <p class="text-xs text-muted">
                        This enables all your local workspaces. Other machines need Nexus to confirm sharing.
                      </p>
                    </Show>
                    <Show
                      when={
                        bindings().length > 0 && !shareFleetOn() && current && current.workers.length === 0
                      }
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
                          No folders attached. For local chat, add a folder and then allow this provider in
                          it.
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
                </Show>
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
