import { createSignal, For, Show } from "solid-js"
import { ChevronRight, Copy, Gauge, Pencil, Plus, ShieldCheck, Trash2, Zap } from "lucide-solid"
import {
  approvalWindows,
  byId,
  categories,
  descriptions,
  profileId,
  profileName,
  profiles,
  rulesFor,
  type ApprovalSettings,
  type Category,
  type Custom,
  type Profile,
  type Rule,
  type SaveSettings,
} from "./approvals"

const field =
  "mt-1.5 block h-10 w-full rounded-lg border border-edge bg-[#101016] px-3 text-sm font-normal text-white"
const options: Record<Rule, string> = {
  block: "Block",
  ask: "Ask every time",
  task: "Ask once per task",
  configured: "Follow configured policy",
  auto: "Auto-approve",
}
function ToolLimit(props: { value: number; save: (limit: number) => void }) {
  const [count, setCount] = createSignal(String(props.value || 32))
  const [unlimited, setUnlimited] = createSignal(props.value === 0)
  const limit = () => (unlimited() ? 0 : Number(count()))
  return (
    <form
      class="space-y-3 border-b border-edge pb-4"
      onSubmit={(event) => {
        event.preventDefault()
        if (limit() !== props.value) props.save(limit())
      }}
    >
      <div class="flex items-center gap-2">
        <Gauge size={18} class="text-lilac" />
        <h2>Agent limits</h2>
      </div>
      <div class="flex flex-wrap items-end gap-3">
        <label class="min-w-0 flex-1 text-[13px] font-medium text-soft">
          Tool calls per turn
          <input
            class={field + " disabled:opacity-50"}
            aria-label="Tool calls per turn"
            type="number"
            min="1"
            max="4294967295"
            step="1"
            required
            disabled={unlimited()}
            value={unlimited() ? "" : count()}
            placeholder={unlimited() ? "Unlimited" : "32"}
            onInput={(e) => setCount(e.currentTarget.value)}
          />
        </label>
        <label class="flex h-10 items-center gap-2 whitespace-nowrap">
          <input
            type="checkbox"
            class="!m-0 !size-4"
            checked={unlimited()}
            onChange={(e) => setUnlimited(e.currentTarget.checked)}
          />
          No limit
        </label>
        <button type="submit" class="btn" disabled={limit() === props.value}>
          Save limit
        </button>
      </div>
      <p class="text-xs leading-5 text-muted">
        Max tool calls per message (excluding the final answer). Provider token and daily limits still apply.
      </p>
    </form>
  )
}

export function ApprovalEditor(props: { nexus?: boolean; settings: ApprovalSettings; save: SaveSettings }) {
  const [draft, setDraft] = createSignal<Custom>()
  const [busy, setBusy] = createSignal(false)
  const [error, setError] = createSignal("")
  const [warning, setWarning] = createSignal(false)
  const [advancedOpen, setAdvancedOpen] = createSignal(false)
  function edit(p: Profile, duplicate = false) {
    setError("")
    setWarning(false)
    setDraft(
      typeof p === "object" && !duplicate
        ? { ...p, rules: { ...p.rules } }
        : {
            id: crypto.randomUUID(),
            name: duplicate ? profileName(p) + " copy" : "",
            revision: 0,
            rules: rulesFor(p),
          },
    )
  }
  async function save(next: ApprovalSettings, confirm = false) {
    if (busy()) return
    setError("")
    setBusy(true)
    try {
      await props.save(next, confirm)
      setDraft()
      setWarning(false)
    } catch (e) {
      setError((e as Error).message)
    } finally {
      setBusy(false)
    }
  }
  function store(row: Custom) {
    const name = row.name.trim()
    if (!/^[\p{L}\p{N} ._-]+$/u.test(name) || new TextEncoder().encode(name).length > 64)
      return setError("Use letters, numbers, spaces, periods, underscores or hyphens, up to 64 bytes.")
    if (
      profiles(props.settings).some(
        (p) => profileId(p) !== row.id && profileName(p).toLowerCase() === name.toLowerCase(),
      )
    )
      return setError("Choose a unique profile name.")
    const custom = props.settings.custom.filter((p) => p.id !== row.id)
    custom.push({ ...row, name, revision: row.revision + 1 })
    void save({ ...props.settings, custom })
  }
  const hasSpace = () => props.settings.custom.length < 16
  const selected = () => byId(props.settings)
  const primaryProfiles = (): Profile[] =>
    props.nexus ? (["read_only", "restricted", "turbo"] as const) : profiles(props.settings)
  const defaultOptions = (): Profile[] => {
    if (!props.nexus) return profiles(props.settings)
    const items: Profile[] = ["read_only", "restricted", "turbo", ...props.settings.custom]
    if (props.settings.default === "unrestricted") items.splice(2, 0, "unrestricted")
    return items
  }
  const advancedProfiles = (): Profile[] =>
    props.nexus ? (["unrestricted", ...props.settings.custom] as Profile[]) : []

  function modeDescription(p: Profile) {
    if (props.nexus && p === "turbo")
      return "Verify once per chat to auto-approve enabled tools for 15 minutes."
    if (props.nexus && p === "unrestricted")
      return "Applies only to independently paired CLI clients. Nexus browser chats still ask before acting."
    if (typeof p === "string") return descriptions[p]
    return "Custom · v" + p.revision
  }

  function ProfileRow(r: { p: Profile }) {
    const p = r.p
    return (
      <div class="flex items-center gap-1 py-3">
        <div class="min-w-0 flex-1">
          <strong
            class="flex flex-wrap items-center gap-1.5 break-all font-medium"
            classList={{ "text-amber-200": p === "turbo" }}
          >
            <Show when={p === "turbo"}>
              <Zap size={15} />
            </Show>
            {profileName(p)}
            <Show when={profileId(p) === profileId(selected())}>
              <span class="text-xs text-lilac">Default</span>
            </Show>
          </strong>
          <div class="mt-1 text-xs leading-5 text-muted">{modeDescription(p)}</div>
        </div>
        <Show when={!props.nexus || typeof p !== "string" || p === "unrestricted"}>
          <button
            type="button"
            class="icon icon-btn"
            disabled={!hasSpace()}
            title={"Duplicate " + profileName(p)}
            onClick={() => edit(p, true)}
          >
            <Copy size={15} />
          </button>
        </Show>
        {typeof p !== "string" && (
          <>
            <button
              type="button"
              class="icon icon-btn"
              title={"Edit " + p.name}
              onClick={() => edit(p)}
            >
              <Pencil size={15} />
            </button>
            <button
              type="button"
              class="icon icon-btn"
              title={"Delete " + p.name}
              onClick={() => {
                if (confirm("Delete " + p.name + "? Existing chats keep their saved revision."))
                  void save({
                    ...props.settings,
                    default: p.id === props.settings.default ? "restricted" : props.settings.default,
                    custom: props.settings.custom.filter((q) => q.id !== p.id),
                  })
              }}
            >
              <Trash2 size={15} />
            </button>
          </>
        )}
      </div>
    )
  }

  return (
    <fieldset disabled={busy()} class="min-w-0 space-y-4 text-sm">
      <Show keyed when={props.settings.tool_call_limit !== undefined && String(props.settings.tool_call_limit)}>
        {(value) => (
          <ToolLimit
            value={Number(value)}
            save={(limit) => void save({ ...props.settings, tool_call_limit: limit })}
          />
        )}
      </Show>
      <div class="flex items-center gap-2">
        <ShieldCheck size={18} class="text-lilac" />
        <h2>Approval mode</h2>
      </div>
      <Show
        when={draft()}
        fallback={
          <>
            <label class="block text-[13px] font-medium text-soft">
              Default for new chats
              <select
                aria-label="Default for new chats"
                class={field}
                value={props.settings.default}
                onChange={(e) => {
                  const value = e.currentTarget.value
                  e.currentTarget.value = props.settings.default
                  setWarning(value === "turbo")
                  if (value !== "turbo") void save({ ...props.settings, default: value })
                }}
              >
                <For each={defaultOptions()}>
                  {(p) => (
                    <option value={profileId(p)} selected={profileId(p) === props.settings.default}>
                      {profileName(p)}
                    </option>
                  )}
                </For>
              </select>
            </label>
            <Show when={warning()}>
              <div
                role="alert"
                class="space-y-3 rounded-xl border border-amber-400/30 bg-amber-500/5 p-4 text-[13px] leading-5 text-amber-200"
              >
                <strong class="flex items-center gap-2">
                  <Zap size={16} />
                  Enable Turbo by default?
                </strong>
                <p>
                  {props.nexus
                    ? "Verify once per chat to auto-approve enabled actions for 15 minutes. "
                    : "New chats can edit files, run commands, and make web requests without asking. "}
                  Host commands can access files and credentials outside your workspace. All automatic
                  approvals are logged in chat history.
                </p>
                <div class="flex flex-wrap gap-2">
                  <button type="button" class="btn" onClick={() => setWarning(false)}>
                    Cancel
                  </button>
                  <button
                    type="button"
                    class="btn primary"
                    onClick={() => void save({ ...props.settings, default: "turbo" }, true)}
                  >
                    Enable Turbo by default
                  </button>
                </div>
              </div>
            </Show>
            <p class="text-xs leading-5 text-muted">
              Applies to new chats. Existing chats keep their selected mode.
            </p>
            <Show when={props.settings.approval_timeout_seconds !== undefined}>
              <label class="block text-[13px] font-medium text-soft">
                Approval timeout
                <select
                  aria-label="Approval timeout"
                  class={field}
                  value={String(props.settings.approval_timeout_seconds)}
                  onChange={(e) => {
                    const seconds = Number(e.currentTarget.value)
                    e.currentTarget.value = String(props.settings.approval_timeout_seconds)
                    void save({ ...props.settings, approval_timeout_seconds: seconds })
                  }}
                >
                  <For each={approvalWindows}>
                    {([seconds, label]) => (
                      <option value={seconds} selected={seconds === props.settings.approval_timeout_seconds}>
                        {label}
                      </option>
                    )}
                  </For>
                </select>
              </label>
              <p class="text-xs leading-5 text-muted">
                {props.settings.approval_timeout_seconds === 0
                  ? "No limit keeps a pending action waiting until you approve or deny it."
                  : "Expired approval requests are automatically skipped."}
              </p>
            </Show>
            <div class="divide-y divide-edge border-y border-edge">
              <For each={primaryProfiles()}>{(p) => <ProfileRow p={p} />}</For>
            </div>
            <Show
              when={props.nexus}
              fallback={
                <button type="button" class="btn" disabled={!hasSpace()} onClick={() => edit("restricted")}>
                  <Plus size={16} />
                  New profile
                </button>
              }
            >
              <details
                class="rounded-xl border border-edge bg-[#101016]/70"
                open={advancedOpen() || props.settings.custom.length > 0}
                onToggle={(e) => setAdvancedOpen(e.currentTarget.open)}
              >
                <summary class="flex cursor-pointer items-center gap-2 px-3.5 py-2.5 text-[13px] font-medium text-soft hover:text-ink">
                  <ChevronRight
                    size={15}
                    class="transition-transform"
                    classList={{ "rotate-90": advancedOpen() || props.settings.custom.length > 0 }}
                  />
                  Advanced &amp; paired-client profiles
                  <Show when={props.settings.custom.length > 0}>
                    <span class="ml-auto text-xs text-muted">{props.settings.custom.length} custom</span>
                  </Show>
                </summary>
                <div class="space-y-3 border-t border-edge px-3.5 pb-3.5">
                  <div class="divide-y divide-edge">
                    <For each={advancedProfiles()}>{(p) => <ProfileRow p={p} />}</For>
                  </div>
                  <button type="button" class="btn" disabled={!hasSpace()} onClick={() => edit("restricted")}>
                    <Plus size={16} />
                    New custom profile
                  </button>
                </div>
              </details>
            </Show>
          </>
        }
      >
        {(row) => (
          <div class="space-y-4">
            <label class="block">
              Profile name
              <input
                class={field}
                value={row().name}
                onInput={(e) => setDraft({ ...row(), name: e.currentTarget.value })}
              />
            </label>
            <For each={Object.keys(categories) as Category[]}>
              {(key) => (
                <label class="block text-[13px] text-soft">
                  {categories[key]}
                  <select
                    class={field}
                    value={row().rules[key]}
                    onChange={(e) =>
                      setDraft({ ...row(), rules: { ...row().rules, [key]: e.currentTarget.value as Rule } })
                    }
                  >
                    <For
                      each={(Object.keys(options) as Rule[]).filter((r) =>
                        key === "reads"
                          ? ["auto", "block"].includes(r)
                          : r !== "task" || ["sandbox", "host"].includes(key),
                      )}
                    >
                      {(r) => (
                        <option value={r} selected={r === row().rules[key]}>
                          {key === "reads" && r === "auto" ? "Allow" : options[r]}
                        </option>
                      )}
                    </For>
                  </select>
                </label>
              )}
            </For>
            <p class="text-xs leading-5 text-muted">
              {props.nexus
                ? "Custom profiles still require click confirmation in Nexus browser chats. "
                : "Auto-approved actions run without asking. "}
              Saved changes apply when you next select this profile.
            </p>
            <div class="flex gap-2">
              <button
                type="button"
                class="btn"
                onClick={() => {
                  setDraft()
                  setError("")
                }}
              >
                Cancel
              </button>
              <button type="button" class="btn primary" onClick={() => store(row())}>
                Save profile
              </button>
            </div>
          </div>
        )}
      </Show>
      <Show when={error()}>
        <p role="alert" class="text-sm text-amber-200">
          {error()}
        </p>
      </Show>
    </fieldset>
  )
}
