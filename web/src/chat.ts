import { AuditLog, byId, defaults, type Selection, type Profile, type ApprovalSettings } from "./approvals"
import { batch, createEffect, createMemo, createSignal, on, onCleanup, onMount } from "solid-js"
import {
  append,
  bytes,
  canSeeImages,
  chatTargets,
  nextProfile,
  limit,
  prompt,
  revisionTargets,
  routeFor,
  updateView,
  type Account,
  type Agent,
  type Attachment,
  type Change,
  type Connect,
  type Connection,
  type Discovery,
  type FleetStatus,
  type Frame,
  type HandoffConfig,
  type Library,
  type Line,
  type Review,
  type Session,
  type TurnRevision,
} from "./model"

const empty = (): Library => ({ sessions: [], collections: [] })
const visible = () => !document.hidden && navigator.onLine
export type Chat = ReturnType<typeof createChat>
export function createChat(
  account: Account,
  connect: Connect,
  disconnected: () => boolean = () => false,
  draft = "",
  fleetStatus?: () => FleetStatus,
  preferences?: () => ApprovalSettings | undefined,
) {
  const [segment, setSegment] = createSignal(account.segments[0] || "")
  const [library, setLibrary] = createSignal(empty())
  const [data, setData] = createSignal<Discovery>()
  const [id, setId] = createSignal("")
  const [group, setGroup] = createSignal("")
  // null means a draft lost its destination and requires an explicit choice.
  const [workerId, setWorkerId] = createSignal<string | null>("")
  const [profile, setProfile] = createSignal("")
  const [target, setTarget] = createSignal("")
  const [history, setHistory] = createSignal(false)
  const [rawLines, setLines] = createSignal<Line[]>([])
  const [records, setRecords] = createSignal(new AuditLog(), { equals: false })
  const lines = createMemo(() => records().merge(rawLines()))
  const [windowSize, setWindowSize] = createSignal(200)
  const [draftApproval, setDraftApproval] = createSignal<Profile>()
  const [savingProfile, setSavingProfile] = createSignal(false)
  const approvalSettings = () => preferences?.() ?? library().approval_settings ?? defaults()
  const supportsProfiles = () => !!library().approval_settings

  const [review, setReview] = createSignal<Review>()
  // A feed renewal temporarily invalidates the review. Restore an edit only
  // when the parser verifies the same call and revision in this conversation.
  const [handoffDraft, setHandoffDraft] = createSignal<{
    call: string
    revision: string
    config: HandoffConfig
  }>()
  const [agents, setAgents] = createSignal<Agent[]>([])
  const [agentsUnavailable, setAgentsUnavailable] = createSignal(false)
  const [allowDelegation, setAllowDelegation] = createSignal(false)
  const [active, setActive] = createSignal(false)
  const [ready, setReady] = createSignal(false)
  const [sending, setSending] = createSignal(false)
  const [busy, setBusy] = createSignal(false)
  const [status, setStatus] = createSignal("Connecting…")
  const [error, setError] = createSignal("")
  const [text, setText] = createSignal(draft)
  const [files, setFiles] = createSignal<Attachment[]>([])
  const [section, setSection] = createSignal("")
  const [report, setReport] = createSignal("")
  const sessions = () => library().sessions
  const spaces = () => library().collections
  const session = createMemo(() => sessions().find((s) => s.session === id()))
  const parentId = createMemo(() => session()?.parent_session)
  const remoteMachine = createMemo(() => session()?.agent_machine)
  const parentBusy = createMemo(
    () => !!parentId() && sessions().some((s) => s.session === parentId() && s.active),
  )
  const approval = createMemo<Profile>(
    () => session()?.approval?.profile ?? draftApproval() ?? (id() ? "restricted" : byId(approvalSettings())),
  )
  const targets = createMemo(() => chatTargets(data()))
  const workers = createMemo(() => targets().filter((w) => w !== data()?.chat_only))
  const chatOnly = () => !!worker() && worker() === data()?.chat_only
  const names = createMemo(() => {
    const entries = targets().map((w) => {
      const label = w.label || w.worker
      const source = w.machine !== label ? w.machine : undefined
      return { w, source, name: source ? label + " · " + source : label }
    })
    const counts = new Map<string, number>()
    for (const { name } of entries) counts.set(name, (counts.get(name) || 0) + 1)
    return new Map(
      entries.map(({ w, source, name }) => {
        const suffix = counts.get(name) === 1 ? "" : w.workspace_id.slice(0, 8)
        return [
          w.worker,
          {
            name: suffix ? name + " · " + suffix : name,
            source: [source, suffix].filter(Boolean).join(" · "),
          },
        ]
      }),
    )
  })
  const workspaceName = (id?: string) => names().get(id || "")?.name || "Workspace"
  const workspaceSource = (id: string) => names().get(id)?.source
  const worker = createMemo(() => targets().find((w) => w.worker === workerId()))
  const model = createMemo(() => worker()?.models.find((m) => m.selector === profile()))
  const route = createMemo(() => routeFor(data(), worker(), model()))
  const images = () => !remoteMachine() && canSeeImages(worker(), model())
  const delegation = createMemo(() => {
    if (!route() || chatOnly() || model()?.outbound !== "workspace" || parentId() || history()) return
    if (id() && !session()?.owned) return
    return model()?.max_concurrent_requests ?? 0
  })
  const content = createMemo(() => prompt(text(), files()))
  const size = () => bytes(content())
  const blocked = () =>
    !ready() ||
    sending() ||
    savingProfile() ||
    history() ||
    !route() ||
    (!!id() && !session()?.writable) ||
    parentBusy()
  const sendable = () =>
    !blocked() &&
    !active() &&
    !!text().trim() &&
    size() <= limit &&
    (images() || files().every((f) => !f.image))
  const revisions = createMemo(() =>
    !blocked() && !active() && !remoteMachine() && session()?.generation !== undefined
      ? revisionTargets(lines(), account.actor)
      : new Map<string, TurnRevision>(),
  )
  const revision = (request?: Line) => (request?.run ? revisions().get(request.run) : undefined)
  let streamGeneration: number | undefined
  let connection: Connection, controller: AbortController | undefined, retry: number | undefined
  let configuring = false
  let version = 0,
    reviewId = 0,
    initial = !draft && location.hash !== "#new",
    reset = true,
    disposed = false
  // A dashboard launch can request only a blank draft. Discovery, passkey
  // authentication and every target selection remain local to this gateway.
  if (location.hash === "#new") window.history.replaceState(null, "", location.pathname + location.search)
  let draftChoice: string | undefined, draftRoot: string | undefined
  const clearReview = () => {
    reviewId++
    setReview(undefined)
  }
  function clearChat() {
    reset = true
    streamGeneration = undefined
    clearReview()
    setHandoffDraft(undefined)
    setAgents([])
    setAgentsUnavailable(false)
    setAllowDelegation(false)
    setActive(false)
    setHistory(false)
    setLines([])
    setRecords(new AuditLog())
    setWindowSize(200)
    setDraftApproval(undefined)
    setTarget("")
    setSection("")
    setReport("")
  }
  function pause() {
    version++
    controller?.abort()
    clearTimeout(retry)
    setReady(false)
    clearReview()
    setAllowDelegation(false)
    setBusy(false)
    setSavingProfile(false)
    setSection("")
    setReport("")
    setStatus(navigator.onLine ? "Reconnecting…" : "Offline. Reconnect to continue.")
    if (sending()) {
      setSending(false)
      setError("Connection interrupted. Check session history before sending again.")
    }
  }
  const changedDestination = "The workspace or model changed. Confirm your selection before sending."
  function choose(worker: string, selector?: string) {
    const next = targets().find((w) => w.worker === worker)
    const selected =
      selector ??
      (!data()?.chat_only && !profile() ? (next?.models[0]?.selector ?? "") : nextProfile(next, profile()))
    if (worker !== workerId() || selected !== profile()) setAllowDelegation(false)
    if (worker !== workerId()) setGroup("")
    setWorkerId(worker)
    setProfile(selected)
    draftChoice = route()?.choice
    draftRoot = route()?.workspace_id
    if (next && error() === changedDestination) setError("")
  }
  function select(item?: Session) {
    if (id() !== (item?.session || "")) clearChat()
    setId(item?.session || "")
    if (item) {
      choose(item.worker, item.profile)
      setGroup(item.collection || "")
    } else if (!worker() && workerId() !== null) {
      // Retire a detached folder and its collection. Never redirect an
      // unsent draft to another workspace during a discovery refresh.
      setGroup("")
      if (workerId() && (text() || files().length)) {
        setWorkerId(null)
        setProfile("")
        setError(changedDestination)
      } else {
        choose(
          (data()?.chat_only || workers().find((w) => w.online && w.models.length) || workers()[0])?.worker ||
            "",
        )
      }
    }
  }
  async function refreshReview(epoch: number) {
    clearReview()
    const token = reviewId
    try {
      const result = await connection.review(id())
      const recorded = records().calls.get(result.call)
      if (
        epoch === version &&
        reviewId === token &&
        ready() &&
        (!recorded || recorded.decision === "pending")
      )
        setReview(result)
    } catch {
      if (epoch === version && reviewId === token)
        setError("The action is unavailable or its inputs changed. Refresh to check again.")
    }
  }
  function receive(event: Frame, epoch: number) {
    if (epoch !== version) return
    if (event.audit) {
      const entry = event.audit
      if (entry.session !== id()) return
      if (entry.record.kind === "profile" && entry.record.selection)
        updateSelection(id(), entry.record.selection)
      setRecords((log) => {
        log.add(entry)
        return log
      })
      if (
        entry.record.kind === "approval" &&
        entry.record.call === review()?.call &&
        entry.record.decision !== "pending"
      )
        clearReview()
      return
    }
    if (event.target) {
      setTarget(event.target)
      setHistory(!!event.history)
    }
    if (event.sequence && event.label && event.text !== undefined) {
      setLines((prev) => append(prev, event as Line, windowSize()))
      if (event.label === "Request") {
        const preview = event.text.split("\n")[0].slice(0, 70)
        setLibrary((prev) => ({
          ...prev,
          sessions: prev.sessions.map((s) =>
            s.session === id() ? { ...s, latest: event.run, preview: s.preview || preview } : s,
          ),
        }))
      }
    }
    if (event.ready) {
      setReady(true)
      setStatus("")
    }
    if (event.active !== undefined && event.active !== active()) {
      setActive(event.active)
      if (!event.active) setHandoffDraft(undefined)
      setLibrary((prev) => ({
        ...prev,
        sessions: prev.sessions.map((s) => (s.session === id() ? { ...s, active: !!event.active } : s)),
      }))
    }
    if (event.clearReview) clearReview()
    if (event.clearReport) {
      setReport("")
      setSection("")
    }
    if (event.refresh) void refreshReview(epoch)
  }
  async function reload(wanted = id(), latest = false) {
    pause()
    if (!visible() || disposed || disconnected()) return
    if (!segment()) {
      setStatus("No segments available. Ask the machine owner for workspace access.")
      return
    }
    setStatus(data() ? "Syncing…" : "Opening chat…")
    const epoch = version
    controller = new AbortController()
    connection = connect(segment(), controller.signal)
    try {
      const [list, discovery] = await Promise.all([connection.list(), connection.discover()])
      if (epoch !== version) return
      setLibrary(list)
      setData(discovery)
      const item =
        (initial && !text()) || latest
          ? list.sessions.find((s) => !s.archived && !s.parent_session)
          : list.sessions.find((s) => s.session === wanted)
      initial = false
      if (wanted && !item) {
        clearChat()
        setGroup("")
        const hasDraft = text() || files().length
        setWorkerId(hasDraft ? null : "")
        setProfile("")
        setError(hasDraft ? changedDestination : "This session is no longer available.")
      }
      select(item)
      if (!item) {
        if (route()?.choice !== draftChoice || route()?.workspace_id !== draftRoot) {
          setProfile("")
          setError(changedDestination)
        }
        setReady(true)
        setStatus("")
        return
      }
      // A replacement reuses event numbers. Never append the new reply to
      // an old transcript, including when another tab made the edit.
      if (!reset && item.generation !== streamGeneration) clearChat()
      streamGeneration = item.generation
      const stream = connection.stream(item, reset, (e) => receive(e, epoch))
      reset = false
      await stream
    } catch {
      if (epoch !== version || sending()) return
      clearChat()
      setLibrary(empty())
      setData(undefined)
    }
    // A successful revision or deletion can close the old stream before
    // its POST returns. The sender will refresh after the response.
    if (epoch === version && !sending()) {
      pause()
      retry = window.setTimeout(() => void reload(), 1000)
    }
  }
  function open(item?: Pick<Session, "session">, collection = "", worker = "", selector?: string) {
    // Switching streams aborts pending reads, including the verification
    // that precedes submission of an approval or a denial.
    if (busy() || sending() || !discardDraft()) return false
    initial = false
    batch(() => {
      setError("")
      setText("")
      setFiles([])
      clearChat()
      setId(item?.session || "")
      if (!item) {
        const source = spaces().find((w) => w.id === collection)?.worker || worker || workerId() || ""
        choose(source, selector ?? (source === workerId() && model() ? profile() : undefined))
      }
      setGroup(collection)
      void reload(item?.session || "")
    })
    return true
  }
  function discardDraft() {
    return !(files().length || text()) || confirm("Discard your unsent message and attachments?")
  }
  function switchSegment(next: string) {
    if (sending() || !discardDraft()) return
    setText("")
    setFiles([])
    setSegment(next)
    setLibrary(empty())
    setData(undefined)
    setWorkerId("")
    setProfile("")
    open()
  }
  async function change(change: Change) {
    if (!ready()) throw Error("Reconnect first.")
    const epoch = version
    if (change.op === "delete" && change.session === id()) {
      if (sending() || active()) throw Error("Wait for the turn to finish.")
      setSending(true)
      try {
        await connection.change(change)
        if (epoch === version) leaveSession()
      } finally {
        if (epoch === version) {
          setSending(false)
          void reload()
        }
      }
      return
    }
    const result = await connection.change(change)
    if (epoch !== version) return
    const list = await connection.list()
    if (epoch !== version) return
    setLibrary(list)
    if (id()) setGroup(session()?.collection || "")
    else if (!spaces().some((w) => w.id === group())) setGroup("")
    return result.id
  }
  function leaveSession() {
    // Keep any unsent draft, attachments, destination and approval policy.
    const policy = text() || files().length ? approval() : undefined
    clearChat()
    setId("")
    setDraftApproval(policy)
    setError("")
  }
  async function edit(item: Session, changes: Partial<Session>) {
    await change(updateView(item, changes))
    if (changes.archived && id() === item.session && session()?.archived && !sending()) {
      leaveSession()
      void reload()
    }
  }
  function updateSelection(selected: string, approval: Selection) {
    setLibrary((prev) => ({
      ...prev,
      sessions: prev.sessions.map((item) =>
        item.session === selected &&
        ((item.approval?.version ?? 0) < approval.version ||
          (item.approval?.version === approval.version && approval.turboUntil !== undefined))
          ? { ...item, approval }
          : item,
      ),
    }))
  }
  async function lockTurbo() {
    if (!connection.lockTurbo || !ready() || savingProfile() || !id()) return
    const epoch = version
    setSavingProfile(true)
    try {
      await connection.lockTurbo(id())
      if (version === epoch) void reload()
    } catch {
      if (version === epoch) setError("Could not confirm Turbo was locked. Reload this tab to disconnect.")
    } finally {
      if (version === epoch) setSavingProfile(false)
    }
  }
  async function chooseApproval(next: Profile) {
    if (!supportsProfiles() || blocked() || active() || chatOnly() || parentId()) return
    if (!id()) {
      setDraftApproval(next)
      return
    }
    const epoch = version
    const selected = id()
    setSavingProfile(true)
    setError("")
    try {
      const approval = await connection.chooseApproval(selected, session()?.approval?.version ?? 0, next)
      if (version === epoch) updateSelection(selected, approval)
    } catch (e) {
      if (version === epoch) {
        setError((e as Error).message)
        void reload()
      }
    } finally {
      if (version === epoch) setSavingProfile(false)
    }
  }
  async function saveApprovals(settings: ApprovalSettings, confirm: boolean) {
    const epoch = version
    const updated = await connection.saveApprovals(settings, confirm)
    if (epoch !== version) throw Error("Connection changed. Check your settings.")
    setLibrary((prev) => ({ ...prev, approval_settings: updated }))
  }
  function loadEarlier() {
    if (!ready() || !id() || sending() || active()) return
    setWindowSize((n) => n + 200)
    reset = true
    setLines([])
    setRecords(new AuditLog())
    void reload()
  }
  async function send(replace?: TurnRevision, delegateOnEdit = false) {
    const routeValue = route()
    if (!routeValue) return
    if (replace) {
      const target = revisions().get(replace.run)
      if (!target || target.latest !== replace.latest || target.sequence !== replace.sequence) {
        setError("This conversation has changed. Check the latest messages before editing.")
        return
      }
      if (replace.text !== undefined && (!replace.text.trim() || bytes(replace.text) > limit)) return
    } else if (!sendable()) return
    // A revision has its own consent. Never reuse a draft's choice for a
    // regeneration, or carry consent over a failed or interrupted request.
    const delegate = delegation() === 0 && (replace ? delegateOnEdit : allowDelegation())
    setAllowDelegation(false)
    const epoch = version
    const message = replace ?? content(),
      image = replace ? undefined : files().find((f) => f.image)?.image
    const desired = supportsProfiles() && !chatOnly() ? approval() : undefined
    // Only send Nexus account settings to agents that advertise support.
    const timeoutSeconds =
      desired && library().approval_settings?.approval_timeout_seconds !== undefined
        ? preferences?.()?.approval_timeout_seconds
        : undefined
    const toolCallLimit =
      desired && library().approval_settings?.tool_call_limit !== undefined
        ? preferences?.()?.tool_call_limit
        : undefined
    let approvalVersion = session()?.approval?.version
    let selected = id()
    let submitted = false
    setError("")
    setSending(true)
    try {
      if (!selected) {
        selected = await connection.open(routeValue)
        if (epoch !== version) return
        // Opening the empty session precedes verification. If it is
        // cancelled, retain the draft choice without claiming it was saved.
        setDraftApproval(desired)
        setId(selected)
        if (group())
          await connection.change({
            op: "edit",
            session: selected,
            pinned: false,
            archived: false,
            collection: group(),
          })
      }
      if (epoch !== version) return
      const unlock =
        account.verifiedTurbo &&
        desired === "turbo" &&
        (session()?.approval?.turboUntil ?? 0) <= performance.now()
      if (!parentId() && desired && (approvalVersion === undefined || unlock)) {
        const saved = await connection.chooseApproval(selected, approvalVersion ?? 0, desired)
        if (epoch !== version) return
        approvalVersion = saved.version
      }
      submitted = true
      await connection.send(
        selected,
        message,
        routeValue.choice,
        image,
        approvalVersion,
        timeoutSeconds,
        toolCallLimit,
        delegate,
      )
      if (epoch !== version) return
      if (!replace) {
        setText("")
        setFiles([])
      }
      return true
    } catch (e) {
      if (epoch === version)
        setError(
          (e as Error).message +
            (submitted ? " Check session history before resending." : " Message not sent."),
        )
    } finally {
      if (epoch === version) {
        setSending(false)
        void reload(selected)
      }
    }
  }
  async function action(approve?: boolean, handoff?: HandoffConfig) {
    if (!ready() || busy() || (approve !== undefined && !review())) return
    if (approve && !!review()?.handoff !== !!handoff) return
    const epoch = version
    setBusy(true)
    clearReview()
    setError("")
    try {
      await connection.action(id(), approve, handoff)
    } catch (e) {
      if (epoch === version) {
        setError(e instanceof Error ? e.message : "Check the current action and its outcome.")
        // The parser consumed the review when creating the decision. Reopen
        // only the read stream to revalidate any still-live request.
        if (approve !== undefined) void reload()
      }
    } finally {
      if (epoch === version) setBusy(false)
    }
  }
  // A child has its own event stream and parser. Read only the parent's
  // bounded status list here, never another session's events or approvals.
  // Each read finishes before the next is scheduled. The final read on a
  // parent transition also catches children that ran between two polls.
  createEffect(() => {
    if (!ready() || !session()?.owned || parentId() || chatOnly()) return
    const running = active()
    let stopped = false,
      timer: number
    async function poll() {
      let delay = running ? 1500 : 0
      try {
        const list = await connection.agents()
        if (stopped) return
        setAgents(list)
        setAgentsUnavailable(false)
        // An idle parent can still have a child resumed on another device.
        if (list.some((a) => ["queued", "running", "approval"].includes(a.state))) delay = 1500
        else if (!running && list.length) delay = 10000
      } catch {
        if (stopped) return
        setAgents([])
        setAgentsUnavailable(true)
      }
      if (delay) timer = window.setTimeout(poll, delay)
    }
    void poll()
    onCleanup(() => {
      stopped = true
      clearTimeout(timer)
    })
  })
  // Direct instructions can resume a child only after its parent stops.
  // Recheck that transition without tearing down the child's event stream.
  createEffect(() => {
    const id = parentId()
    if (!ready() || !id || active() || !parentBusy()) return
    let stopped = false,
      timer: number
    async function checkParent() {
      try {
        const list = await connection.list()
        if (stopped) return
        if (!list.sessions.some((s) => s.session === id && s.active)) {
          setLibrary(list)
          return
        }
      } catch {
        // Stay locked until a fresh list confirms the parent stopped.
      }
      if (!stopped) timer = window.setTimeout(checkParent, 2500)
    }
    timer = window.setTimeout(checkParent, 500)
    onCleanup(() => {
      stopped = true
      clearTimeout(timer)
    })
  })
  createEffect(() => {
    const key = section(),
      source = workerId() || ""
    setReport("")
    if (!ready() || !key || !id() || !source) return
    let stopped = false,
      timer: number
    async function poll() {
      try {
        const result = await connection.inspect(source, key)
        if (!stopped) {
          setReport(result)
          timer = window.setTimeout(poll, 4000)
        }
      } catch {
        if (!stopped) setReport("Section unavailable.")
      }
    }
    void poll()
    onCleanup(() => {
      stopped = true
      clearTimeout(timer)
    })
  })
  // A new TLS connection has a new event parser. Replay the selected
  // session once, keeping drafts in memory and never resending a command.
  createEffect(
    on(
      disconnected,
      (offline) => {
        if (offline) {
          pause()
          clearChat()
          setLibrary(empty())
          setData(undefined)
          setStatus("Gateway disconnected. Reconnecting…")
        } else void reload()
      },
      { defer: true },
    ),
  )
  onMount(() => {
    const listener = new AbortController()
    const options = { signal: listener.signal }
    const resume = () => void reload()
    window.addEventListener("offline", pause, options)
    window.addEventListener("online", resume, options)
    window.addEventListener(
      "pagehide",
      () => {
        pause()
        clearChat()
        setLibrary(empty())
        setData(undefined)
        setFiles([])
        setText("")
      },
      options,
    )
    window.addEventListener(
      "pageshow",
      (e) => {
        if (e.persisted) resume()
      },
      options,
    )
    document.addEventListener("visibilitychange", () => (visible() ? resume() : pause()), options)
    onCleanup(() => {
      disposed = true
      listener.abort()
      pause()
    })
    resume()
  })
  return {
    account,
    fleetStatus,
    segment,
    switchSegment,
    spaces,
    sessions,
    session,
    parentId,
    parentBusy,
    remoteMachine,
    delegation,
    allowDelegation,
    setAllowDelegation,
    agents,
    agentsUnavailable,
    workers,
    targets,
    chatOnly,
    workspaceName,
    workspaceSource,
    worker,
    model,
    route,
    data,
    group,
    id,
    profile,
    // A provider's full feature list is not the reviewed remote workspace policy.
    target: () => {
      if (!remoteMachine()) return target()
      const inherited = model()
      return inherited ? `Inherited model · ${inherited.model} via ${inherited.provider}` : "Inherited model"
    },
    history,
    active,
    ready,
    sending,
    busy,
    status,
    error,
    setError,
    review,
    handoffDraft() {
      const draft = handoffDraft()
      return draft && draft.call === review()?.call && draft.revision === review()?.revision
        ? draft.config
        : undefined
    },
    editHandoff(config?: HandoffConfig) {
      const current = review()
      if (current?.handoff)
        setHandoffDraft(config && { call: current.call, revision: current.revision, config })
    },
    clearReview,
    lines,
    loadEarlier,
    hasEarlier: () => rawLines().length >= windowSize() && (rawLines()[0]?.sequence ?? 0) > 1,
    approval,
    approvalSettings,
    supportsProfiles,
    chooseApproval,
    lockTurbo,
    saveApprovals,
    async inspect(worker: string, key: string) {
      const source = workers().find((w) => w.worker === worker)
      if (!ready() || !id() || !source?.online || !source.sections.includes(key))
        throw Error("Inspection unavailable")
      return connection.inspect(worker, key)
    },
    section,
    setSection,
    report,
    text,
    setText,
    files,
    setFiles,
    size,
    images,
    blocked,
    sendable,
    change,
    edit,
    revision,
    send,
    action,
    open,
    choose,
    async configure(change: object) {
      if (!ready() || sending() || !data()?.provider_settings || !connection.configure)
        throw Error("Reconnect to manage providers.")
      const epoch = version
      // The gateway may broadcast our edit before the save response arrives.
      configuring = true
      try {
        await connection.configure(change)
      } finally {
        configuring = false
        if (version === epoch) void reload()
      }
    },
    gatewayUpdated: (next: string[], turboLocked = false) => {
      account.segments = next
      // Active turns keep their stream open during a management change.
      if (turboLocked)
        setLibrary((prev) => ({
          ...prev,
          sessions: prev.sessions.map((s) =>
            s.approval?.turboUntil ? { ...s, approval: { ...s.approval, turboUntil: undefined } } : s,
          ),
        }))
      if (!next.includes(segment())) {
        if (segment()) {
          clearChat()
          setData(undefined)
          setLibrary(empty())
          setId("")
          setWorkerId("")
          setGroup("")
          setProfile("")
          setFiles([])
          setText("")
        }
        setSegment(next[0] || "")
        void reload()
      } else if (!configuring && !sending() && !active()) void reload()
    },
    refreshCurrent: () => {
      if (ready() && !sending()) void reload()
    },
    refresh: () => {
      setError("")
      void reload(id(), !id() && !text() && !files().length)
    },
    share: (actor: string, role: string) => connection.share(id(), actor, role),
  }
}
