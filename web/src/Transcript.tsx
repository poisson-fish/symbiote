import { createEffect, createMemo, createSignal, For, Index, onCleanup, onMount, Show } from "solid-js"
import {
  ArrowDown,
  Brain,
  Braces,
  Check,
  ChevronRight,
  CircleAlert,
  FileSearch,
  FolderSearch,
  Pencil,
  RotateCcw,
  ShieldCheck,
  Terminal,
} from "lucide-solid"
import type { Chat } from "./chat"
import { CopyButton, Markdown } from "./Markdown"
import { splitAnswer, type Line, type Review } from "./model"
import mark from "./mark.png"

type Step = Line | { label: "Progress"; text: string }
type Turn = { request?: Line; steps: Step[]; notices: Line[]; answer?: Line; end?: Line }
function turns(lines: Line[]) {
  const list: Turn[] = []
  for (const l of lines) {
    if (!list.length || l.label === "Request") list.push({ steps: [], notices: [] })
    const turn = list.at(-1)!
    if (l.label === "Request") turn.request = l
    else if (l.label === "Assistant")
      turn.answer = turn.answer ? { ...l, text: turn.answer.text + l.text } : l
    else if (l.label === "Run") turn.end = l
    else if (l.label === "Notice") turn.notices.push(l)
    else {
      // The next event identifies the preceding text as a tool preamble.
      if ((l.label === "Tool" || l.label === "Action") && turn.answer) {
        turn.steps.push({ label: "Progress", text: turn.answer.text })
        turn.answer = undefined
      }
      turn.steps.push(l)
    }
  }
  return list
}
function stepName(line: Step) {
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
function Activity(props: { turn: Turn; active: boolean; pending: boolean }) {
  const count = () => props.turn.steps.filter((s) => s.label === "Tool").length
  const last = () => props.turn.steps.at(-1)
  return (
    <Show when={props.turn.steps.length || (props.active && !props.turn.answer)}>
      <details class="activity">
        <summary class="flex w-fit items-center gap-2">
          <Brain size={16} class={props.active ? "animate-pulse text-lilac" : ""} />
          {props.pending
            ? "Waiting for approval"
            : props.active && !props.turn.answer
              ? last()?.label === "Tool"
                ? "Running " + stepName(last()!)
                : "Thinking…"
              : "Agent activity"}
          <Show when={count()}>
            <span class="text-dim">·</span>
            {count()} tool {count() === 1 ? "call" : "calls"}
          </Show>
          <ChevronRight class="chev" size={14} />
        </summary>
        <div class="ml-2 mt-3 space-y-3 border-l border-edge pl-4">
          <For each={props.turn.steps} fallback={<span>Waiting for the gateway response…</span>}>
            {(line) => (
              <article data-kind={line.label}>
                <div class="flex items-center gap-2 text-sm text-soft capitalize">
                  <Terminal size={14} />
                  {stepName(line)}
                </div>
                <pre class="output">{line.text}</pre>
              </article>
            )}
          </For>
        </div>
      </details>
    </Show>
  )
}

function Approval(props: { chat: Chat; review: Review }) {
  const c = props.chat,
    r = props.review
  const [left, setLeft] = createSignal(0)
  const labels: Record<string, string> = {
    powershell: "Full Windows host · PowerShell",
    shell: "Full host · /bin/sh",
    sandbox: "Disposable sandbox · /bin/sh",
    test: "Run test command",
    patch: "Apply file patch",
    create: "Create new file",
    web_search: "Send search query",
    fetch_page: "Retrieve public page",
    browser: "Run isolated browser",
  }
  onMount(() => {
    function tick() {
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
      class="mx-auto max-h-[44dvh] overflow-auto rounded-2xl border border-amber-300/30 bg-[#221e1a] p-4 text-sm"
    >
      <div class="flex items-center gap-2 font-medium text-amber-200">
        <ShieldCheck size={17} /> Approval required <span class="ml-auto">{left()}s left</span>
      </div>
      <h2 class="mt-2">{labels[r.tool] || r.tool}</h2>
      <p class="my-2 text-xs text-soft">
        {c.account.actor} / {c.segment()} / {c.worker()?.worker} / {c.target()}
      </p>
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
      <div class="flex justify-end gap-2">
        <button class="btn" id="deny" onClick={() => c.action(false)}>
          Deny
        </button>
        <button class="primary" id="allow" onClick={() => c.action(true)}>
          {r.policy === "command-task" ? "Approve for this task" : "Approve once"}
        </button>
      </div>
    </section>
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
  const list = createMemo(() => turns(c.lines()))
  const [bottom, setBottom] = createSignal(true)
  let scroll!: HTMLDivElement
  function follow() {
    scroll.scrollTop = scroll.scrollHeight
    setBottom(true)
  }
  createEffect(() => {
    const lines = c.lines()
    if (!lines.length) setBottom(true)
    const frame = requestAnimationFrame(() => {
      if (bottom()) follow()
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
              <Index each={list()}>
                {(turn, i) => {
                  const output = createMemo(() => splitAnswer(turn().answer?.text || ""))
                  const running = () => i === list().length - 1 && c.active()
                  const reuse = () => props.draft(turn().request?.text || "")
                  const failed = () => turn().end && !turn().end?.text.startsWith("Complete")
                  return (
                    <div>
                      <Show when={turn().request}>
                        {(request) => (
                          <article data-kind="Request" class="group mb-7 flex items-center justify-end gap-2">
                            <button
                              class="icon opacity-0 group-hover:opacity-100 focus-visible:opacity-100 max-sm:hidden"
                              disabled={c.blocked() || c.active()}
                              title="Edit in composer"
                              onClick={reuse}
                            >
                              <Pencil size={14} />
                            </button>
                            <div class="bubble">{request().text}</div>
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
                        <Activity turn={turn()} active={running()} pending={running() && !!c.review()} />
                        <Show when={output().note}>
                          {(note) => (
                            <details class="activity">
                              <summary class="flex w-fit items-center gap-2">
                                <Brain size={16} />
                                {running() && !output().answer ? "Thinking…" : "Thinking"}
                                <ChevronRight size={14} class="chev" />
                              </summary>
                              <div class="mt-2 border-l border-edge pl-3 whitespace-pre-wrap">{note()}</div>
                            </details>
                          )}
                        </Show>
                        <For each={turn().notices}>
                          {(s) => <p class="my-2 text-sm text-amber-200">{s.text}</p>}
                        </For>
                        <Show when={output().answer}>
                          {(answer) => (
                            <article data-kind="Assistant">
                              <Markdown text={answer()} />
                            </article>
                          )}
                        </Show>
                        <Show when={turn().end}>
                          {(end) => (
                            <div class="mt-3 flex flex-wrap items-center gap-1 text-xs text-muted">
                              <Show when={output().answer}>
                                <CopyButton text={output().answer} />
                              </Show>
                              <Show when={turn().request && !c.blocked() && !c.active()}>
                                <button class="icon" title="Reuse prompt in composer" onClick={reuse}>
                                  <RotateCcw size={15} />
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
          </button>
        </Show>
      </div>
      <Show when={c.ready() && c.review()} keyed>
        {(review) => (
          <div class="column mb-2">
            <Approval chat={c} review={review} />
          </div>
        )}
      </Show>
    </>
  )
}
