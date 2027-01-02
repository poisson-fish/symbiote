import {
  changeText,
  decision,
  outcome,
  revisionName,
  timeLeft,
  tools,
  type Approval as ApprovalRecord,
  type ProfileChange,
} from "./approvals"
import { createEffect, createMemo, createSignal, For, Index, on, onCleanup, onMount, Show } from "solid-js"
import {
  ArrowDown,
  Brain,
  Braces,
  Check,
  ChevronRight,
  CircleAlert,
  FileSearch,
  FolderSearch,
  MessageSquarePlus,
  Pencil,
  RotateCcw,
  ShieldCheck,
  Zap,
  Terminal,
} from "lucide-solid"
import type { Chat } from "./chat"
import { DelegationChoice, Handoff } from "./Subagents"
import { CopyButton, Markdown } from "./Markdown"
import { bytes, limit, turns, type Block, type Line, type Review, type TurnRevision } from "./model"
import mark from "./mark.png"

function stepName(line: Line) {
  if (line.fileTitle) return line.fileTitle
  if (line.label === "Tool") {
    try {
      const input = JSON.parse(line.text)
      return [String(input.tool).replaceAll("_", " "), input.path || input.url || input.query]
        .filter(Boolean)
        .join(" · ")
    } catch {
      return "Tool call"
    }
  }
  return line.label
}
function FileDetails(props: { line: Line }) {
  const [open, setOpen] = createSignal(false)
  return (
    <details class="group" onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary class="flex cursor-pointer items-center gap-2 break-all font-mono text-sm text-soft">
        <ChevronRight class="shrink-0 group-open:rotate-90" size={14} />
        {props.line.fileTitle}
      </summary>
      <Show when={open()}>
        <pre class="output">{props.line.text}</pre>
      </Show>
    </details>
  )
}

function Activity(props: {
  steps: Line[]
  approvals: number
  active: boolean
  pending: boolean
  childReview: boolean
}) {
  const count = () =>
    props.approvals + props.steps.filter((s) => s.label === "Tool" || s.label === "Action").length
  const status = () => {
    if (!props.active) return "Agent activity"
    if (props.pending) return "Waiting for approval"
    if (props.childReview) return "Subagent needs approval"
    const last = props.steps.at(-1)
    return last?.label === "Tool" && !last.fileTitle ? "Running " + stepName(last) : "Thinking…"
  }
  return (
    <Show when={props.steps.length || props.active}>
      <details class="activity">
        <summary class="flex w-fit items-center gap-2">
          <Brain size={16} class={props.active ? "animate-pulse text-lilac" : ""} />
          {status()}
          <Show when={count()}>
            <span class="text-dim">·</span>
            {count()} tool {count() === 1 ? "call" : "calls"}
          </Show>
          <ChevronRight class="chev" size={14} />
        </summary>
        <div class="ml-2 mt-3 space-y-3 border-l border-edge pl-4">
          <For each={props.steps} fallback={<span>Waiting for the gateway response…</span>}>
            {(line) => (
              <article data-kind={line.label}>
                <Show
                  when={line.fileTitle}
                  fallback={
                    <>
                      <div class="flex items-center gap-2 text-sm text-soft capitalize">
                        <Terminal size={14} />
                        {stepName(line)}
                      </div>
                      <pre class="output">{line.text}</pre>
                    </>
                  }
                >
                  <Show when={line.text} fallback={<span class="text-amber-200">{line.fileTitle}</span>}>
                    <FileDetails line={line} />
                  </Show>
                </Show>
              </article>
            )}
          </For>
        </div>
      </details>
    </Show>
  )
}

function Approval(props: { chat: Chat; review: Review; entry?: ApprovalRecord }) {
  const c = props.chat,
    r = props.review
  const unlimited = r.expires === Number.MAX_SAFE_INTEGER
  const [left, setLeft] = createSignal(0)
  const [verified, setVerified] = createSignal(0)
  onMount(() => {
    if (unlimited && !r.verifiedUntil) return
    function tick() {
      if (r.verifiedUntil) setVerified(Math.ceil((r.verifiedUntil - performance.now()) / 1000))
      if (unlimited) return
      setLeft(Math.ceil((r.expires - Date.now()) / 1000))
      if (left() <= 0) c.clearReview()
    }
    const timer = setInterval(tick, 250)
    tick()
    onCleanup(() => clearInterval(timer))
  })
  return (
    <section
      id="review"
      data-kind="Approval"
      class="mx-auto max-h-[44dvh] overflow-auto rounded-2xl border border-amber-300/30 bg-[#221e1a] p-4 text-sm"
      classList={{ "!max-h-[52dvh]": !!r.handoff }}
    >
      <div class="flex items-center gap-2 font-medium text-amber-200">
        <ShieldCheck size={17} /> Approval required{" "}
        <span class="ml-auto">{unlimited ? "No limit" : timeLeft(left())}</span>
      </div>
      <Show
        when={r.handoff}
        fallback={
          <>
            <h2 class="mt-2">{tools[r.tool] || r.tool}</h2>
            <p class="my-2 text-xs text-soft">
              {c.account.actor} / {c.segment()} / {c.remoteMachine() || c.worker()?.worker} / {c.target()}
            </p>
            <Show when={props.entry}>
              {(a) => (
                <p class="my-2 text-xs text-muted">
                  Requested <Timestamp ms={a().requested} /> · {a().profile && revisionName(a().profile!)}
                </p>
              )}
            </Show>
            <p>{r.limits}</p>
            <pre id="detail" class="output">
              {r.detail}
            </pre>
            <details class="my-3">
              <summary>Exact arguments and revisions</summary>
              <pre class="output">
                {r.arguments + "\n\nRevision  " + r.revision + "\nPolicy  " + r.policy + "\nCall  " + r.call}
              </pre>
            </details>
            <Show when={c.account.confirmActions}>
              <p class="my-2 text-xs text-soft">
                {verified() > 0
                  ? `One-click approvals in this chat · ${timeLeft(verified())}. Reload to lock.`
                  : "Verify with a passkey or password to unlock one-click approvals in this chat for 15 minutes."}
              </p>
            </Show>
            <div class="sticky -bottom-4 -mx-4 -mb-4 flex justify-end gap-2 border-t border-amber-300/10 bg-[#221e1a] px-4 py-3">
              <button class="btn" id="deny" onClick={() => c.action(false)}>
                Deny
              </button>
              <button class="primary" id="allow" onClick={() => c.action(true)}>
                {r.policy === "command-task" ? "Approve for this task" : "Approve once"}
              </button>
            </div>
          </>
        }
      >
        {(review) => <Handoff chat={c} review={review()} />}
      </Show>
    </section>
  )
}

function Timestamp(props: { ms: number }) {
  const date = () => new Date(props.ms)
  return (
    <time dateTime={date().toISOString()} title={date().toISOString()}>
      {date().toLocaleString(undefined, { dateStyle: "medium", timeStyle: "medium" })}
    </time>
  )
}

function ApprovalHistory(props: { item: ApprovalRecord; chat: Chat }) {
  const a = () => props.item
  const status = () => a().decision
  const live = () =>
    props.chat.ready() && status() === "pending" && props.chat.review()?.call === a().call
      ? props.chat.review()
      : undefined
  return (
    <Show
      when={live()}
      keyed
      fallback={
        <details
          data-kind="Approval"
          class="group my-3 rounded-xl border border-edge bg-white/[.025] px-4 py-3 text-[13px] text-soft"
        >
          <summary class="flex items-start gap-2.5">
            <ShieldCheck
              size={17}
              class="mt-0.5"
              classList={{
                "text-mint": status() === "approved",
                "text-amber-200": status() === "pending",
                "text-rose-300": status() === "denied",
              }}
            />
            <div class="min-w-0 flex-1">
              <div class="flex flex-wrap items-center gap-x-2 gap-y-1">
                <strong class="font-medium text-white">{tools[a().tool] || a().tool}</strong>
                <span
                  classList={{
                    "text-mint": status() === "approved",
                    "text-amber-200": status() === "pending",
                    "text-rose-300": status() === "denied",
                  }}
                >
                  {decision(a())}
                </span>
              </div>
              <div class="mt-1 text-xs leading-5 text-muted">
                {a().actor} · <Timestamp ms={a().decided ?? a().requested} />
                <Show when={a().profile}>
                  {(p) => (
                    <span classList={{ "text-amber-200": p() === "turbo" }}> · {revisionName(p())}</span>
                  )}
                </Show>
                <Show when={outcome(a())}> · {outcome(a())}</Show>
              </div>
            </div>
            <ChevronRight class="mt-1 text-muted group-open:rotate-90" size={15} />
          </summary>
          <div class="mt-3 space-y-1 border-t border-edge pt-3 text-xs leading-5 text-muted">
            <p>
              {props.chat.remoteMachine()
                ? "Remote machine · " + props.chat.remoteMachine()
                : "Workspace · " + props.chat.workspaceName(a().target)}
            </p>
            <p>
              Requested · <Timestamp ms={a().requested} />
            </p>
            <Show when={a().decided}>
              {(ms) => (
                <p>
                  {decision(a())} · <Timestamp ms={ms()} />
                </p>
              )}
            </Show>
            <Show when={a().finished && status() === "approved"}>
              <p>
                Outcome recorded · <Timestamp ms={a().finished!} />
              </p>
            </Show>
            <p>
              Call · <span class="break-all font-mono">{a().call}</span>
            </p>
          </div>
        </details>
      }
    >
      {(review) => <Approval chat={props.chat} review={review} entry={a()} />}
    </Show>
  )
}

function TurnBlock(props: { block: Block; chat: Chat; active: boolean }) {
  const c = props.chat
  const group = () => (props.block.kind === "activity" ? props.block : undefined)
  const approvals = () => group()?.approvals ?? []
  const message = () => (props.block.kind === "message" ? props.block : undefined)
  return (
    <>
      <Show when={group()}>
        <Activity
          steps={group()?.steps ?? []}
          approvals={approvals().length}
          active={props.active}
          pending={!!c.review()}
          childReview={c.agents().some((agent) => agent.state === "approval")}
        />
        <Index each={approvals()}>{(item) => <ApprovalHistory chat={c} item={item()} />}</Index>
        <Show
          when={
            props.active && c.ready() && c.review() && !approvals().some((a) => a.call === c.review()?.call)
          }
        >
          <Approval chat={c} review={c.review()!} />
        </Show>
      </Show>
      <Show when={message()?.note}>
        {(note) => (
          <details class="activity">
            <summary class="flex w-fit items-center gap-2">
              <Brain size={16} />
              {props.active && !message()?.answer ? "Thinking…" : "Thinking"}
              <ChevronRight size={14} class="chev" />
            </summary>
            <div class="mt-2 border-l border-edge pl-3 whitespace-pre-wrap">{note()}</div>
          </details>
        )}
      </Show>
      <Show when={message()?.answer}>
        {(answer) => (
          <article data-kind="Assistant" class="mb-3.5">
            <Markdown text={answer()} />
          </article>
        )}
      </Show>
      <Show when={props.block.kind === "notice" && props.block.text}>
        {(text) => <p class="my-2 text-sm text-amber-200">{text()}</p>}
      </Show>
    </>
  )
}

function ProfileEvent(props: { entry: ProfileChange }) {
  return (
    <div
      data-kind="Profile"
      class="flex flex-wrap items-center justify-center gap-x-2 gap-y-1 text-center text-xs wrap-anywhere text-muted"
      classList={{ "text-amber-200": props.entry.profile === "turbo" }}
    >
      <Show when={props.entry.profile === "turbo"} fallback={<ShieldCheck size={15} />}>
        <Zap size={15} />
      </Show>
      <span>{changeText(props.entry)}</span>
      <span class="text-muted">
        <Timestamp ms={props.entry.time} />
      </span>
    </div>
  )
}

function revisionWarning(c: Chat, target: TurnRevision) {
  return [
    target.run !== target.latest && "All later messages will be removed for everyone.",
    !c.chatOnly() &&
      c.model()?.outbound === "workspace" &&
      "Tools may run again. Previous actions won’t be undone.",
    c.images() && "Only saved text will be sent. Images aren’t stored.",
  ]
    .filter(Boolean)
    .join(" ")
}

function EditMessage(props: { chat: Chat; target: TurnRevision; original: string; close: () => void }) {
  const c = props.chat
  const [text, setText] = createSignal(props.original)
  const [delegate, setDelegate] = createSignal(false)
  const size = () => bytes(text())
  const valid = () => !c.blocked() && !c.active() && !!text().trim() && size() <= limit
  let field!: HTMLTextAreaElement
  onMount(() => field.focus())
  async function submit() {
    if (!valid()) return
    const allowed = delegate()
    setDelegate(false)
    if (await c.send({ ...props.target, text: text() }, allowed)) props.close()
  }
  return (
    <form
      class="w-full rounded-2xl border border-edge bg-panel p-3 focus-within:border-lilac"
      onSubmit={(e) => {
        e.preventDefault()
        void submit()
      }}
    >
      <textarea
        ref={field}
        aria-label="Edit message"
        class="block max-h-64 min-h-16 w-full field-sizing-content p-1 text-[15px] leading-relaxed"
        value={text()}
        disabled={c.sending()}
        onInput={(e) => setText(e.currentTarget.value)}
        onKeyDown={(e) => {
          if (e.key === "Escape") {
            e.stopPropagation()
            props.close()
          }
          if (e.key === "Enter" && (e.metaKey || e.ctrlKey) && !e.isComposing) {
            e.preventDefault()
            void submit()
          }
        }}
      />
      <p class="my-2 text-xs leading-5 text-muted">
        This replaces the message and its reply. {revisionWarning(c, props.target)}
      </p>
      <DelegationChoice chat={c} edit checked={delegate()} change={setDelegate} />
      <div class="flex flex-wrap items-center justify-end gap-2">
        <span
          class="mr-auto text-xs text-muted max-sm:w-full"
          classList={{ "text-rose-300": size() > limit }}
        >
          {size()} / {limit} bytes
        </span>
        <button class="btn" type="button" disabled={c.sending()} onClick={props.close}>
          Cancel
        </button>
        <button class="primary" disabled={!valid()}>
          Save &amp; regenerate
        </button>
      </div>
    </form>
  )
}

const suggestions = [
  {
    icon: FolderSearch,
    title: "Explore the workspace",
    prompt: "Walk me through this workspace. What are the main components and how do they fit together?",
  },
  {
    icon: FileSearch,
    title: "Investigate a failure",
    prompt: "Find the first failing test in the build log and explain its cause.",
  },
  {
    icon: Braces,
    title: "Review code",
    prompt: "Review the following code for correctness, edge cases and test coverage:\n",
  },
]
const chatSuggestions = [
  { icon: Brain, title: "Explain a concept", prompt: "Help me understand " },
  { icon: FileSearch, title: "Summarize text", prompt: "Summarize the key points in this text.\n" },
  suggestions[2],
]
export function Transcript(props: { chat: Chat; draft: (text: string) => void; pick: () => void }) {
  const c = props.chat
  const list = createMemo(() => turns(c.lines(), c.active()))
  const [bottom, setBottom] = createSignal(true)
  const [editing, setEditing] = createSignal<TurnRevision>()
  const generation = createMemo(() => c.session()?.generation)
  createEffect(on([c.id, generation], () => setEditing(undefined)))
  function regenerate(target: TurnRevision) {
    const warning = revisionWarning(c, target)
    if (!warning || confirm("Replace this reply with a new one? " + warning)) void c.send(target)
  }
  let scroll!: HTMLDivElement
  let anchor: { id: string; offset: number } | undefined
  function follow() {
    scroll.scrollTop = scroll.scrollHeight
    setBottom(true)
  }
  onMount(() => {
    // Keep the latest reply visible when the subagent panel opens or resizes.
    const resize = new ResizeObserver(() => {
      if (!anchor && bottom()) follow()
    })
    resize.observe(scroll)
    onCleanup(() => resize.disconnect())
  })
  createEffect(() => {
    const lines = c.lines()
    const pending = c.review()
    const ready = c.ready()
    if (anchor && anchor.id !== c.id()) anchor = undefined
    if (!anchor && !lines.length) setBottom(true)
    const frame = requestAnimationFrame(() => {
      if (anchor && ready) {
        scroll.scrollTop = scroll.scrollHeight - anchor.offset
        anchor = undefined
      } else if (!anchor && (bottom() || pending)) follow()
    })
    onCleanup(() => cancelAnimationFrame(frame))
  })
  return (
    <>
      <div class="relative min-h-0 flex-1">
        <div
          ref={scroll}
          class="absolute inset-0 overflow-y-auto overscroll-contain"
          onScroll={() => setBottom(scroll.scrollHeight - scroll.scrollTop - scroll.clientHeight < 70)}
        >
          <div class="column flex min-h-full flex-col">
            <Show when={!list().length && (c.ready() || !c.id())}>
              <div class="m-auto w-full py-8 text-center">
                <img class="mx-auto mb-6 w-24 drop-shadow-[0_0_26px_#916cff55]" src={mark} alt="" />
                <h1 class="text-[clamp(26px,3vw,38px)] font-semibold tracking-[-.04em]">
                  What are we working on?
                </h1>
                <p class="mt-2 text-muted">
                  {!c.ready()
                    ? "You can write a draft while chat opens."
                    : c.history()
                      ? "This session is read-only."
                      : c.chatOnly()
                        ? "Chat without file or command access. Choose a folder when you need one."
                        : c.route()
                          ? "Send a message or choose a starting point."
                          : "Choose a workspace and an available model to begin."}
                </p>
                <Show
                  when={
                    c.ready() && !c.id() && !c.route() && c.worker()?.online && c.data()?.hosting !== false
                  }
                >
                  <button class="primary mx-auto mt-6" onClick={props.pick}>
                    Choose a model
                  </button>
                </Show>
                <Show when={c.route()}>
                  <div class="mt-8 grid gap-3 sm:grid-cols-3">
                    <For
                      each={
                        c.chatOnly() || c.model()?.outbound === "prompt_only" ? chatSuggestions : suggestions
                      }
                    >
                      {(s) => (
                        <button
                          class="suggestion"
                          disabled={c.blocked()}
                          onClick={() => props.draft(s.prompt)}
                        >
                          <s.icon class="text-lilac" size={20} />
                          {s.title}
                        </button>
                      )}
                    </For>
                  </div>
                </Show>
              </div>
            </Show>
            <div id="timeline" class="space-y-10 py-8 md:py-10" aria-label="Conversation">
              <Show when={c.hasEarlier()}>
                <button
                  class="btn mx-auto flex"
                  disabled={!c.ready() || c.active() || c.sending()}
                  onClick={() => {
                    anchor = { id: c.id(), offset: scroll.scrollHeight - scroll.scrollTop }
                    c.loadEarlier()
                  }}
                >
                  Load earlier history
                </button>
              </Show>
              <Index each={list()}>
                {(turn, i) => {
                  const answer = () => {
                    const last = turn().blocks.at(-1)
                    return last?.kind === "message" ? last.answer : ""
                  }
                  const running = () => i === list().length - 1 && c.active()
                  const reuse = () => props.draft(turn().request?.text || "")
                  const target = () => c.revision(turn().request)
                  const failed = () => turn().end && !turn().end?.text.startsWith("Complete")
                  return (
                    <Show
                      when={turn().change}
                      fallback={
                        <div>
                          <Show when={turn().request}>
                            {(request) => (
                              <article
                                data-kind="Request"
                                class="group mb-7 flex items-center justify-end gap-2"
                              >
                                <Show
                                  when={editing()?.run === request().run && editing()}
                                  fallback={
                                    <>
                                      <Show when={target() && !editing()}>
                                        <button
                                          class="icon"
                                          title="Edit message"
                                          onClick={() => setEditing(target())}
                                        >
                                          <Pencil size={15} />
                                        </button>
                                      </Show>
                                      <div class="min-w-0 max-w-[84%] max-sm:max-w-[94%]">
                                        <Show when={request().turn}>
                                          {(t) => (
                                            <div class="mb-1.5 text-right text-xs text-muted">
                                              {t().actor} · {revisionName(t().profile)}
                                            </div>
                                          )}
                                        </Show>
                                        <div class="bubble">{request().text}</div>
                                      </div>
                                    </>
                                  }
                                >
                                  {(selected) => (
                                    <EditMessage
                                      chat={c}
                                      target={selected()}
                                      original={request().text}
                                      close={() => setEditing(undefined)}
                                    />
                                  )}
                                </Show>
                              </article>
                            )}
                          </Show>
                          <div class="flex items-center gap-2.5">
                            <div class="agent-logo">
                              <img src={mark} alt="" />
                            </div>
                            <strong class="text-[15px] font-semibold tracking-tight">Symbiote</strong>
                            <Show when={c.model()}>
                              <span class="text-xs text-muted">{c.model()?.model}</span>
                            </Show>
                          </div>
                          <div class="mt-3 sm:pl-[42px]">
                            <Index each={turn().blocks}>
                              {(block, j) => (
                                <TurnBlock
                                  block={block()}
                                  chat={c}
                                  active={running() && j === turn().blocks.length - 1}
                                />
                              )}
                            </Index>
                            <Show when={turn().end}>
                              {(end) => (
                                <div class="mt-3 flex flex-wrap items-center gap-1 text-xs text-muted">
                                  <Show when={answer()}>
                                    <CopyButton text={answer()} />
                                  </Show>
                                  <Show when={turn().request && !c.blocked() && !c.active() && !editing()}>
                                    <Show when={target()}>
                                      {(revision) => (
                                        <button
                                          class="icon"
                                          title="Regenerate response"
                                          onClick={() => regenerate(revision())}
                                        >
                                          <RotateCcw size={15} />
                                        </button>
                                      )}
                                    </Show>
                                    <button class="icon" title="Reuse prompt in composer" onClick={reuse}>
                                      <MessageSquarePlus size={15} />
                                    </button>
                                  </Show>
                                  <span class="mx-1.5 h-3 w-px bg-edge" />
                                  <span
                                    class="flex items-center gap-1.5"
                                    classList={{ "text-amber-200": !!failed() }}
                                  >
                                    {failed() ? <CircleAlert size={14} /> : <Check size={14} />}
                                    {end()
                                      .text.replace("1 model calls", "1 model call")
                                      .replace(/(\d+) ms$/, (_, ms) => (Number(ms) / 1000).toFixed(1) + "s")}
                                  </span>
                                </div>
                              )}
                            </Show>
                          </div>
                        </div>
                      }
                    >
                      {(entry) => <ProfileEvent entry={entry()} />}
                    </Show>
                  )
                }}
              </Index>
            </div>
          </div>
        </div>
        <Show when={!bottom()}>
          <button
            title="Jump to latest"
            class="btn absolute bottom-3 left-1/2 -translate-x-1/2 rounded-full"
            onClick={follow}
          >
            <ArrowDown size={17} />
            <Show when={c.review()}>Review request</Show>
          </button>
        </Show>
      </div>
    </>
  )
}
