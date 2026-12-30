import { createSignal, For, Show } from "solid-js"
import { Pencil, Plus, Trash2 } from "lucide-solid"
import type { Chat } from "./chat"
import type { ManagedProfile } from "./model"

export function ProviderEditor(p: { chat: Chat }) {
  const c = p.chat
  const settings = () => c.data()?.provider_settings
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
      setNotice(input.remove ? "Provider removed." : "Saved. Choose the profile in a new session to use it.")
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
        Private to {c.account.actor} in {c.segment()}. Keys are sent to this gateway and stored in private
        files.
      </p>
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
            <For each={settings()?.profiles}>
              {(item) => (
                <div class="flex items-center gap-2 border-t border-edge pt-3">
                  <div class="min-w-0 flex-1">
                    <div class="truncate font-medium">{item.id}</div>
                    <div class="truncate text-xs text-muted">
                      {item.spec.model} · {item.spec.daily_runs} runs/day
                    </div>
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
          const selectedWorkers = current?.workers ?? [c.worker()?.worker]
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
                    "Hosted endpoints require HTTPS. For a local model use a gateway loopback address such as http://127.0.0.1:11434/v1.",
                  )
                if (Number(data.get("reply_tokens")) >= Number(data.get("context_tokens")))
                  return setError("Reply tokens must be less than context tokens.")
                if (!workers.length)
                  return setError("Select at least one worker with read and history access.")
                const token = key.value.trim()
                if (token && !confirm("Save this key on the gateway for " + endpoint + "?")) return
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
                    usage: data.has("usage"),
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
                      <option value="local">Gateway loopback · local model</option>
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
                    API usage is billed separately. Link an eligible ChatGPT plan in local gateway setup.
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
                  <input
                    ref={key}
                    class={input}
                    type="password"
                    autocomplete="new-password"
                    maxlength="4096"
                    placeholder={
                      current?.has_key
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
                  <input class="!m-0 !size-4 shrink-0" name="read" type="checkbox" checked={spec?.read} />
                  Allow workspace reads and send results to this model
                </label>
                <fieldset class="space-y-2 border-t border-edge pt-2">
                  <legend class="pr-2 font-medium">Available on</legend>
                  <For
                    each={c.workers().map((w) => w.worker)}
                    fallback={<p>Enable a local worker in gateway setup or pair a worker first.</p>}
                  >
                    {(worker) => (
                      <label class="flex items-center gap-2">
                        <input
                          class="!m-0 !size-4 shrink-0"
                          name="workers"
                          type="checkbox"
                          value={worker}
                          checked={selectedWorkers.includes(worker)}
                        />
                        {worker}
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
                  <button class="primary" disabled={!c.ready() || c.sending() || !c.workers().length}>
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
