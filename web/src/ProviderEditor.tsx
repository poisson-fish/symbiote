import { createMemo, createSignal, For, Show } from "solid-js"
import { ChevronRight, Globe, Pencil, Plus, Trash2 } from "lucide-solid"
import type { Chat } from "./chat"
import {
  capabilityPresetLabel,
  detectCapabilityPreset,
  flagsFromSpec,
  presetCapabilities,
  profileSlug,
  type CapabilityFlags,
  type CapabilityOptions,
  type CapabilityPreset,
  type ManagedProfile,
} from "./model"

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
      setNotice(input.remove ? "Model removed." : "Saved. Choose the model in a new chat.")
    } catch (e) {
      setError((e as Error).message)
    } finally {
      setBusy(false)
    }
  }
  const input =
    "mt-1.5 block h-10 w-full min-w-0 rounded-lg border border-edge bg-[#0f0f15] px-3 text-sm text-white"
  const webToolsList = () => settings()?.web_tools ?? []
  const canWebFor = (hosted: boolean) =>
    settings()?.web_tools !== undefined && (hosted || settings()?.local_web_tools === true)
  const capabilityOptsFor = (hosted: boolean): CapabilityOptions => ({
    fileTools: !!settings()?.file_tools,
    webTools: canWebFor(hosted),
    fetchPage: webToolsList().includes("fetch_page"),
  })
  return (
    <div class="space-y-3 text-[13px]">
      <p class="leading-5 text-muted">
        {machineWide()
          ? "Models saved here work with or without a workspace. API keys stay on this machine."
          : "This agent uses folder permissions. Choose folders when you edit a model."}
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
                    {item.model.outbound === "workspace" ? "Workspace tools" : "Chat only"}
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
              {(item) => {
                const isHosted = item.spec.destination === "hosted"
                const canWeb = canWebFor(isHosted)
                const detected = detectCapabilityPreset(
                  flagsFromSpec(item.spec),
                  capabilityOptsFor(isHosted),
                )
                return (
                  <div class="flex items-center gap-2 border-t border-edge pt-3">
                    <div class="min-w-0 flex-1">
                      <div class="flex flex-wrap items-center gap-1.5 font-medium">
                        <span class="truncate">{item.id.replace(/^web-/, "")}</span>
                        <span class="shrink-0 rounded bg-white/6 px-1.5 py-0.5 text-[11px] font-normal text-soft">
                          {capabilityPresetLabel(detected, canWeb)}
                        </span>
                        <Show
                          when={item.spec.web_search}
                          fallback={
                            <Show when={canWeb}>
                              <span class="shrink-0 rounded bg-white/6 px-1.5 py-0.5 text-[11px] font-normal text-muted">
                                Web search off
                              </span>
                            </Show>
                          }
                        >
                          <span class="inline-flex shrink-0 items-center gap-1 rounded bg-mint/10 px-1.5 py-0.5 text-[11px] font-normal text-mint">
                            <Globe size={11} /> Web search
                          </span>
                        </Show>
                        <Show when={item.spec.share_fleet && !item.credential_error && fleet() === "shared"}>
                          <span class="shrink-0 rounded bg-lilac/15 px-1.5 py-0.5 text-[11px] font-normal text-lilac">
                            Fleet
                          </span>
                        </Show>
                        <Show when={!machineWide() && !item.spec.share_fleet && item.workers.length === 0}>
                          <span class="shrink-0 rounded bg-amber-500/15 px-1.5 py-0.5 text-[11px] font-normal text-amber-200">
                            {bindings().length === 0 ? "No workspaces yet" : "Unassigned"}
                          </span>
                        </Show>
                      </div>
                      <div class="mt-0.5 truncate text-xs text-muted">
                        {item.spec.model} · {isHosted ? "Hosted" : "Local"}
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
                )
              }}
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
          const [nameInput, setNameInput] = createSignal("")
          const [hosted, setHosted] = createSignal(!spec || spec.destination === "hosted")
          const canWeb = () => canWebFor(hosted())
          const initialFlags = () =>
            current
              ? flagsFromSpec(spec)
              : presetCapabilities("read_web", capabilityOptsFor(!spec || spec.destination === "hosted"))
          const [flags, setFlags] = createSignal<CapabilityFlags>(initialFlags())
          const [shareFleetOn, setShareFleetOn] = createSignal(!!spec?.share_fleet)
          const [advancedOpen, setAdvancedOpen] = createSignal(false)
          const activePreset = createMemo<CapabilityPreset>(() =>
            detectCapabilityPreset(flags(), capabilityOptsFor(hosted())),
          )
          const slug = createMemo(() => profileSlug(nameInput()))
          const webTools = () => settings()?.web_tools ?? []

          function applyDestination(nextHosted: boolean) {
            const prevPreset = activePreset()
            setHosted(nextHosted)
            if (!canWebFor(nextHosted)) {
              setFlags((prev) => ({ ...prev, web_search: false, fetch_page: false, browser: false }))
            } else if (prevPreset === "read_web" || prevPreset === "coding") {
              setFlags(presetCapabilities(prevPreset, capabilityOptsFor(nextHosted)))
            }
          }

          function applyPreset(next: Exclude<CapabilityPreset, "custom">) {
            setFlags(presetCapabilities(next, capabilityOptsFor(hosted())))
          }

          function setFlag<K extends keyof CapabilityFlags>(key: K, value: boolean) {
            setFlags((prev) => {
              const next = { ...prev, [key]: value }
              if (key === "read" && !value) next.grep = false
              if (key === "patch" && !value) next.create = false
              return next
            })
          }

          const presetCards: Array<{
            id: Exclude<CapabilityPreset, "custom">
            title: () => string
            summary: () => string
          }> = [
            {
              id: "chat",
              title: () => "Chat only",
              summary: () => "Prompts and replies only. No workspace files, commands, or web access.",
            },
            {
              id: "read_web",
              title: () => (canWeb() ? "Read & Web" : "Read only"),
              summary: () =>
                canWeb()
                  ? "Read and search workspace files, plus web search and public pages."
                  : "Read and search workspace files. No edits or commands.",
            },
            {
              id: "coding",
              title: () => "Full coding agent",
              summary: () =>
                canWeb()
                  ? "Read, edit, create files, run tests & commands, plus web access. Workspace limits still apply."
                  : "Read, edit, create files, and run tests & commands. Workspace limits still apply.",
            },
          ]

          let key!: HTMLInputElement
          return (
            <form
              onSubmit={(e) => {
                e.preventDefault()
                const data = new FormData(e.currentTarget)
                const endpoint = address().trim()
                const workers = data.getAll("workers")
                const cleanSlug = current ? "" : profileSlug(String(data.get("name") || ""))
                if (!current && !cleanSlug)
                  return setError("Enter a name using letters or numbers.")
                const id = current?.id ?? "web-" + cleanSlug
                const destination = spec?.destination ?? (hosted() ? "hosted" : "local")
                let url: URL
                try {
                  url = new URL(endpoint)
                } catch {
                  return setError("Enter a valid endpoint URL, such as https://api.openai.com/v1.")
                }
                const local =
                  (/^127\./.test(url.hostname) && /^\d+(\.\d+){3}$/.test(url.hostname)) ||
                  url.hostname === "[::1]"
                if (!current && settings()?.profiles.some((p) => p.id === id))
                  return setError(
                    "That name is already in use. Edit the existing model or choose another name.",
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
                    "Hosted endpoints require HTTPS. For a local model use a loopback address such as http://127.0.0.1:11434/v1.",
                  )
                if (!contextReplies() && Number(data.get("reply_tokens")) >= Number(data.get("context_tokens")))
                  return setError("Reply tokens must be less than context tokens.")
                const runTokens = Number(data.get("run_tokens"))
                if (!contextReplies() && runTokens && runTokens <= Number(data.get("reply_tokens")))
                  return setError("Run tokens must be greater than reply tokens.")
                const token = key.value.trim()
                if (current?.credential_error && !token)
                  return setError("Enter a replacement API key to save this model.")
                if (token && !confirm("Save this key on this machine for " + endpoint + "?")) return
                key.value = ""
                const f = flags()
                const allowWeb = canWebFor(destination === "hosted")
                void update({
                  id,
                  version: current?.version,
                  ...(machineWide() ? {} : { workers }),
                  key: token || undefined,
                  spec: {
                    model: String(data.get("model")).trim(),
                    endpoint,
                    destination,
                    daily_runs: Number(data.get("daily_runs")) || 100,
                    max_concurrent_requests: Number(data.get("max_concurrent_requests")),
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
                    context_tokens: Number(data.get("context_tokens")) || 16384,
                    ...(contextReplies() ? {} : { reply_tokens: Number(data.get("reply_tokens")) || 1024 }),
                    read: f.read,
                    patch: f.patch,
                    ...(settings()?.file_tools ? { grep: f.read && f.grep, create: f.patch && f.create } : {}),
                    test: f.test,
                    sandbox: f.sandbox,
                    host: f.host,
                    ...(settings()?.worker_context
                      ? {
                          worker_system: data.has("worker_system"),
                          worker_gpus: data.has("worker_gpus"),
                          worker_network: data.has("worker_network"),
                        }
                      : {}),
                    ...(settings()?.web_tools !== undefined
                      ? {
                          web_search: allowWeb && f.web_search,
                          fetch_page: allowWeb && f.fetch_page,
                          ...(webTools().includes("browser") || spec?.browser
                            ? { browser: allowWeb && f.browser }
                            : {}),
                        }
                      : {}),
                    usage: data.has("usage"),
                    command_approval: String(data.get("command_approval") || "ask"),
                    share_fleet: shareFleetOn(),
                  },
                })
              }}
            >
              <fieldset class="min-w-0 space-y-3.5" disabled={busy()}>
                <Show
                  when={!current}
                  fallback={
                    <div class="rounded-lg border border-edge bg-canvas/60 px-3 py-2.5 text-xs">
                      <div class="font-medium text-ink">
                        Editing {current!.id.replace(/^web-/, "")}
                        <span class="ml-1.5 font-normal text-muted">({current!.id})</span>
                      </div>
                      <div class="mt-1 truncate font-mono text-muted">
                        {address()} · {hosted() ? "Hosted" : "Local"}
                      </div>
                      <p class="mt-1 text-muted">
                        Changing the model or capabilities requires starting a new chat.
                      </p>
                    </div>
                  }
                >
                  <label class="block">
                    Provider
                    <select
                      class={input}
                      value={preset()}
                      onChange={(e) => {
                        key.value = ""
                        const next = e.currentTarget.value
                        setPreset(next)
                        setAddress(next)
                        applyDestination(!next.startsWith("http:"))
                      }}
                    >
                      <option value="">Custom · OpenAI-compatible</option>
                      <For each={presets}>{([name, url]) => <option value={url}>{name}</option>}</For>
                    </select>
                  </label>
                  <Show
                    when={!preset()}
                    fallback={
                      <p class="text-xs leading-5 text-muted">
                        Endpoint: <code class="text-soft">{address()}</code> ·{" "}
                        {hosted() ? "Hosted HTTPS" : "Local loopback"}
                        <Show when={address().includes("googleapis.com")}>
                          {" "}
                          — Use a Google AI Studio key for your project.
                        </Show>
                        <Show when={address().includes("api.openai.com")}>
                          {" "}
                          — API usage is billed separately from ChatGPT plans.
                        </Show>
                      </p>
                    }
                  >
                    <label class="block">
                      Endpoint
                      <input
                        class={input}
                        type="url"
                        maxlength="512"
                        required
                        value={address()}
                        placeholder="https://example.com/v1"
                        onInput={(e) => {
                          setAddress(e.currentTarget.value)
                          key.value = ""
                        }}
                      />
                    </label>
                    <label class="block">
                      Destination
                      <select
                        class={input}
                        name="destination"
                        value={hosted() ? "hosted" : "local"}
                        onChange={(e) => applyDestination(e.currentTarget.value === "hosted")}
                      >
                        <option value="hosted">Hosted · HTTPS</option>
                        <option value="local">This machine · local model</option>
                      </select>
                    </label>
                    <p class="text-xs leading-5 text-muted">
                      Use a /v1 base, /chat/completions, or native /messages endpoint.
                    </p>
                  </Show>
                  <label class="block">
                    Name
                    <input
                      class={input}
                      name="name"
                      required
                      maxlength="44"
                      placeholder="e.g. Claude Sonnet or local-qwen"
                      value={nameInput()}
                      onInput={(e) => setNameInput(e.currentTarget.value)}
                    />
                    <Show when={slug()}>
                      <span class="mt-1 block text-xs font-normal text-muted">
                        Profile ID: <code class="text-soft">web-{slug()}</code>
                      </span>
                    </Show>
                  </label>
                </Show>

                <label class="block">
                  Model ID
                  <input
                    class={input}
                    required
                    name="model"
                    maxlength="128"
                    pattern="[!-~]+"
                    title="Use the exact model ID without spaces"
                    placeholder={hosted() ? "e.g. claude-sonnet-4-5 or gpt-5" : "e.g. qwen3:32b"}
                    value={spec?.model ?? ""}
                  />
                </label>

                <label class="block">
                  API key
                  <Show when={current?.credential_error}>
                    <span class="block text-xs text-amber-200">
                      This machine can’t read the saved key. Enter a replacement to save this model.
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
                          : hosted()
                            ? "Enter provider API key"
                            : "Optional for local endpoints"
                    }
                  />
                </label>

                <fieldset class="space-y-2 border-t border-edge pt-3">
                  <div class="flex items-center justify-between gap-2">
                    <legend class="font-medium text-ink">Capabilities</legend>
                    <Show when={activePreset() === "custom"}>
                      <span class="rounded bg-lilac/15 px-1.5 py-0.5 text-[11px] text-lilac">
                        Custom (configured below)
                      </span>
                    </Show>
                  </div>
                  <div class="grid gap-2">
                    <For each={presetCards}>
                      {(card) => {
                        const selected = () => activePreset() === card.id
                        return (
                          <button
                            type="button"
                            aria-pressed={selected()}
                            class="flex w-full items-start gap-3 rounded-xl border px-3 py-2.5 text-left transition-colors"
                            classList={{
                              "border-lilac/70 bg-lilac/10": selected(),
                              "border-edge bg-[#101016] hover:border-[#454557]": !selected(),
                            }}
                            onClick={() => applyPreset(card.id)}
                          >
                            <span
                              class="mt-0.5 grid size-4 shrink-0 place-items-center rounded-full border"
                              classList={{
                                "border-lilac bg-lilac": selected(),
                                "border-dim": !selected(),
                              }}
                            >
                              <Show when={selected()}>
                                <span class="size-1.5 rounded-full bg-[#121218]" />
                              </Show>
                            </span>
                            <span class="min-w-0 flex-1">
                              <span class="block text-[13px] font-medium text-ink">{card.title()}</span>
                              <span class="mt-0.5 block text-xs leading-5 text-muted">{card.summary()}</span>
                            </span>
                          </button>
                        )
                      }}
                    </For>
                  </div>
                  <Show when={!hosted() && settings()?.web_tools !== undefined && !canWeb()}>
                    <p class="text-xs leading-5 text-amber-200">
                      Update <code>symbioted</code> on this machine to enable web search and page fetch on
                      local endpoints.
                    </p>
                  </Show>
                </fieldset>

                <Show when={hosted() || canWeb()}>
                  <fieldset class="space-y-2 border-t border-edge pt-3">
                    <legend class="font-medium text-ink">Public web</legend>
                    <Show
                      when={settings()?.web_tools !== undefined}
                      fallback={
                        <p class="text-xs leading-5 text-muted">
                          This agent version does not advertise web tools yet. Update <code>symbioted</code> on
                          this machine to enable web search on model profiles.
                        </p>
                      }
                    >
                      <label class="flex items-center gap-2">
                        <input
                          class="!m-0 !size-4 shrink-0"
                          type="checkbox"
                          name="web_search"
                          checked={flags().web_search}
                          onChange={(e) => setFlag("web_search", e.currentTarget.checked)}
                        />
                        <span>Search the web</span>
                      </label>
                      <label class="flex items-center gap-2">
                        <input
                          class="!m-0 !size-4 shrink-0"
                          type="checkbox"
                          name="fetch_page"
                          checked={flags().fetch_page}
                          onChange={(e) => setFlag("fetch_page", e.currentTarget.checked)}
                        />
                        <span>Fetch public pages</span>
                      </label>
                      <Show when={webTools().includes("browser") || spec?.browser}>
                        <label class="flex items-center gap-2">
                          <input
                            class="!m-0 !size-4 shrink-0"
                            type="checkbox"
                            name="browser"
                            checked={flags().browser}
                            onChange={(e) => setFlag("browser", e.currentTarget.checked)}
                          />
                          <span>Use the isolated browser</span>
                        </label>
                      </Show>
                      <Show when={flags().web_search && !webTools().includes("web_search")}>
                        <p class="text-xs leading-5 text-amber-200">
                          No Brave Search key is saved on this machine yet — add one under Tools → Web services
                          (or share this model with a chat host that has one).
                        </p>
                      </Show>
                      <Show when={flags().fetch_page && !webTools().includes("fetch_page")}>
                        <p class="text-xs leading-5 text-amber-200">
                          Public page retrieval isn’t enabled on this machine yet — enable it under Tools → Web
                          services.
                        </p>
                      </Show>
                      <p class="text-xs leading-5 text-muted">
                        Also enable matching web toggles per workspace under the Tools tab, then start a new
                        chat.
                      </p>
                    </Show>
                  </fieldset>
                </Show>

                <label class="flex items-start gap-2.5 border-t border-edge pt-3">
                  <input
                    class="!m-0 mt-0.5 !size-4 shrink-0"
                    name="share_fleet"
                    type="checkbox"
                    checked={shareFleetOn()}
                    onChange={(e) => setShareFleetOn(e.currentTarget.checked)}
                  />
                  <span>
                    <strong class="font-medium text-ink">Share across fleet</strong>
                    <span class="mt-0.5 block text-xs font-normal text-muted">
                      Let other connected machines in your team use this model. Keys and local endpoints stay
                      on this machine.
                    </span>
                  </span>
                </label>

                <Show when={!machineWide()}>
                  <fieldset class="space-y-2 border-t border-edge pt-2">
                    <legend class="pr-2 font-medium">Allow in workspaces</legend>
                    <Show when={bindings().length > 0 && shareFleetOn()}>
                      <p class="text-xs text-muted">
                        Enables all local workspaces. Other machines wait for Nexus to confirm fleet sharing.
                      </p>
                    </Show>
                    <Show
                      when={
                        bindings().length > 0 && !shareFleetOn() && current && current.workers.length === 0
                      }
                    >
                      <p class="text-xs text-amber-200">
                        Select at least one workspace below (or enable Share across fleet) so this model
                        appears in chat.
                      </p>
                    </Show>
                    <For
                      each={bindings()}
                      fallback={
                        <p class="text-xs text-muted">
                          No folders attached. Add a folder first to allow this model in it.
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

                <details
                  class="rounded-xl border border-edge bg-[#101016]/70"
                  open={advancedOpen()}
                  onToggle={(e) => setAdvancedOpen(e.currentTarget.open)}
                >
                  <summary class="flex cursor-pointer items-center gap-2 px-3.5 py-2.5 text-[13px] font-medium text-soft hover:text-ink">
                    <ChevronRight
                      size={15}
                      class="transition-transform"
                      classList={{ "rotate-90": advancedOpen() }}
                    />
                    Advanced settings
                    <span class="ml-auto text-xs font-normal text-muted">
                      Tools, token limits &amp; system info
                    </span>
                  </summary>
                  <div class="space-y-4 border-t border-edge px-3.5 py-3.5">
                    <div class="space-y-2">
                      <div class="text-xs font-semibold tracking-wide text-muted uppercase">
                        Individual tool permissions
                      </div>
                      <label class="flex items-center gap-2">
                        <input
                          class="!m-0 !size-4 shrink-0"
                          name="read"
                          type="checkbox"
                          checked={flags().read}
                          onChange={(e) => setFlag("read", e.currentTarget.checked)}
                        />
                        Read workspace files
                      </label>
                      <Show when={settings()?.file_tools && flags().read}>
                        <label class="ml-6 flex items-center gap-2">
                          <input
                            class="!m-0 !size-4 shrink-0"
                            name="grep"
                            type="checkbox"
                            checked={flags().grep}
                            onChange={(e) => setFlag("grep", e.currentTarget.checked)}
                          />
                          Search across workspace files (grep)
                        </label>
                      </Show>
                      <label class="flex items-center gap-2">
                        <input
                          class="!m-0 !size-4 shrink-0"
                          name="patch"
                          type="checkbox"
                          checked={flags().patch}
                          onChange={(e) => setFlag("patch", e.currentTarget.checked)}
                        />
                        Edit existing files
                      </label>
                      <Show when={settings()?.file_tools && flags().patch}>
                        <label class="ml-6 flex items-center gap-2">
                          <input
                            class="!m-0 !size-4 shrink-0"
                            name="create"
                            type="checkbox"
                            checked={flags().create}
                            onChange={(e) => setFlag("create", e.currentTarget.checked)}
                          />
                          Create new files
                        </label>
                      </Show>
                      <label class="flex items-center gap-2">
                        <input
                          class="!m-0 !size-4 shrink-0"
                          name="test"
                          type="checkbox"
                          checked={flags().test}
                          onChange={(e) => setFlag("test", e.currentTarget.checked)}
                        />
                        Run isolated tests
                      </label>
                      <label class="flex items-center gap-2">
                        <input
                          class="!m-0 !size-4 shrink-0"
                          name="sandbox"
                          type="checkbox"
                          checked={flags().sandbox}
                          onChange={(e) => setFlag("sandbox", e.currentTarget.checked)}
                        />
                        Run sandbox commands (Docker)
                      </label>
                      <label class="flex items-center gap-2">
                        <input
                          class="!m-0 !size-4 shrink-0"
                          name="host"
                          type="checkbox"
                          checked={flags().host}
                          onChange={(e) => setFlag("host", e.currentTarget.checked)}
                        />
                        Run full host commands
                      </label>
                      <Show when={flags().sandbox || flags().host}>
                        <label class="block pt-1">
                          {c.account.confirmActions
                            ? "Command approval (paired CLI clients)"
                            : "Command approval mode"}
                          <select class={input} name="command_approval" value={spec?.command_approval ?? "ask"}>
                            <option value="ask">Ask every time</option>
                            <option value="task">Ask once per task</option>
                            <option value="unattended">Unattended</option>
                          </select>
                        </label>
                        <Show when={c.account.confirmActions}>
                          <p class="text-xs leading-5 text-muted">
                            Applies only to independently paired clients. Nexus chats use the approval picker
                            in chat.
                          </p>
                        </Show>
                      </Show>
                    </div>

                    <div class="space-y-3 border-t border-edge pt-3">
                      <div class="text-xs font-semibold tracking-wide text-muted uppercase">
                        Token &amp; run limits
                      </div>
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
                      <label class="block">
                        Maximum concurrent requests
                        <input
                          class={input}
                          type="number"
                          name="max_concurrent_requests"
                          min="0"
                          max="32"
                          required
                          value={spec?.max_concurrent_requests ?? 0}
                        />
                      </label>
                      <p class="text-xs leading-5 text-muted">
                        0 runs one request at a time and requires you to ask for delegation. 1 allows
                        automatic delegation in sequence. 2–32 allow parallel requests across chats and agents.
                      </p>
                      <label class="flex items-center gap-2">
                        <input class="!m-0 !size-4 shrink-0" name="usage" type="checkbox" checked={spec?.usage} />
                        Request streamed token usage
                      </label>
                    </div>

                    <Show when={settings()?.worker_context}>
                      <fieldset class="space-y-2 border-t border-edge pt-3">
                        <legend class="pr-2 text-xs font-semibold tracking-wide text-muted uppercase">
                          Machine context in system prompt
                        </legend>
                        <p class="text-xs leading-5 text-muted">
                          Include selected machine info on workspace turns (requires matching diagnostics).
                        </p>
                        <label class="flex items-center gap-2">
                          <input class="!m-0 !size-4" type="checkbox" name="worker_system" checked={spec?.worker_system} />
                          OS, CPU, memory, free disk &amp; shell
                        </label>
                        <label class="flex items-center gap-2">
                          <input class="!m-0 !size-4" type="checkbox" name="worker_gpus" checked={spec?.worker_gpus} />
                          Detected GPUs
                        </label>
                        <label class="flex items-center gap-2">
                          <input class="!m-0 !size-4" type="checkbox" name="worker_network" checked={spec?.worker_network} />
                          Network interfaces &amp; IPs
                        </label>
                      </fieldset>
                    </Show>
                  </div>
                </details>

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
