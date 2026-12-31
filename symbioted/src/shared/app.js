// Browser bindings for the Rust session client. Only this module constructs
// controls. Model text, tool output and diff contents are always text nodes.
const get = id => document.getElementById(id)
const show = (id, text) => { get(id).textContent = text }
const status = text => show('state', text)
const visible = () => !document.hidden && navigator.onLine

async function loadClient() {
  const {instance} = await WebAssembly.instantiateStreaming(fetch('/client.wasm'))
  const wasm = instance.exports
  const encoder = new TextEncoder(), decoder = new TextDecoder()
  return input => {
    const data = encoder.encode(JSON.stringify(input))
    const ptr = wasm.reserve(data.length)
    if (!ptr) throw Error('Request too large')
    new Uint8Array(wasm.memory.buffer, ptr, data.length).set(data)
    const length = wasm.process()
    const result = JSON.parse(decoder.decode(new Uint8Array(wasm.memory.buffer, wasm.output(), length)))
    if (result.error) throw Error('Invalid or stale response')
    return result
  }
}

function options(id, entries) {
  get(id).replaceChildren(...entries.map(([value, label]) => new Option(label, value)))
  get(id).disabled = !entries.length
}

export async function start(account, expired) {
  const client = await loadClient()
  const lifetime = new AbortController()
  const on = (node, event, fn) => node.addEventListener(event, fn, {signal:lifetime.signal})
  const segment = get('segment'), sessions = get('sessions')
  let connection, selected, worker, ready, retry, timer, sampleTimer, sampling = 0
  let inspectorVisible = false, reviewVersion = 0
  const current = signal => signal === connection?.signal && !signal.aborted && visible()
  const stopReview = () => {
    reviewVersion++
    clearInterval(timer)
    get('review').hidden = true
    get('allow').disabled = get('deny').disabled = true
    show('limits','')
    show('detail','')
    show('args','')
  }
  const stopSampling = () => {
    sampling++
    clearTimeout(sampleTimer)
    show('sample','')
    show('report','')
  }
  function pause() {
    ready = false
    connection?.abort()
    clearTimeout(retry)
    stopReview()
    stopSampling()
    get('inspector').open = false
    get('session').hidden = get('cancel').hidden = true
    status(navigator.onLine ? 'Reconnecting…' : 'Offline. Actions are disabled.')
    return client({op:'disconnect'}).after
  }
  function clear() {
    selected = worker = undefined
    show('timeline','')
    show('count','')
    for (const id of ['worker','model','account','root','activity']) show(id,'')
    options('section',[])
  }

  async function api(path, signal, request) {
    if (!current(signal)) throw Error('Disconnected')
    const headers = {'X-Symbiote-CSRF':account.csrf, 'X-Symbiote-Segment':segment.value}
    if (request?.revision) headers['X-Symbiote-Revision'] = request.revision
    if (request) headers['Content-Type'] = 'application/json'
    const response = await fetch('/v1/' + path, {
      method: request ? 'POST' : 'GET', headers, body: request?.command,
      cache:'no-store', redirect:'error', signal
    })
    if (!current(signal)) throw Error('Disconnected')
    if (response.status === 401) expired()
    if (!response.ok) throw Error('Unavailable')
    return response
  }

  async function sample() {
    stopSampling()
    if (!inspectorVisible || !connection) return
    const signal = connection.signal
    const section = get('section').value
    if (!get('inspector').open || !section || !ready || !current(signal)) return
    const id = sampling
    const query = {op:'inspect',worker,section}
    const active = () => id === sampling && current(signal) && get('inspector').open
    async function poll() {
      if (!active()) return
      try {
        const data = await (await api('command', signal, client(query))).text()
        if (!active()) return
        const result = client({...query,data})
        show('sample','Sampled ' + new Date(result.timestamp).toLocaleTimeString())
        show('report',result.text)
        sampleTimer = setTimeout(poll, 4000)
      } catch {
        if (active()) { stopSampling(); show('sample','Section unavailable') }
      }
    }
    await poll()
  }

  async function fresh(signal) {
    const data = await (await api('pending?session=' + selected, signal)).text()
    if (!current(signal) || !ready) throw Error('Disconnected')
    return {data, now:Date.now()}
  }
  async function review(signal) {
    stopReview()
    const version = reviewVersion
    try {
      const proposal = await fresh(signal)
      if (version !== reviewVersion) return
      const result = client({op:'review', ...proposal})
      show('allow',result.policy === 'command-task' ? 'Approve for this task' : 'Approve once')
      show('effect', ({powershell:'Full Windows host · PowerShell',shell:'Full host · /bin/sh',sandbox:'Disposable sandbox · /bin/sh',test:'Run test command', patch:'Apply file patch', web_search:'Send search query', fetch_page:'Retrieve public page', browser:'Run isolated browser'})[result.tool])
      show('limits',result.limits)
      show('detail',result.detail)
      show('args',result.arguments + '\n\nRevision  ' + result.revision + '\nPolicy  ' + result.policy + '\nCall  ' + result.call)
      const tick = () => {
        const left = Math.ceil((result.expires - Date.now()) / 1000)
        if (!current(signal) || left <= 0) return stopReview()
        show('expiry',result.expires === Number.MAX_SAFE_INTEGER ? 'No limit' : left + 's left')
      }
      get('review').querySelector('details').open = false
      get('review').hidden = get('allow').disabled = get('deny').disabled = false
      timer = setInterval(tick, 250)
      tick()
    } catch {
      if (current(signal) && version === reviewVersion) status('The action is unavailable or its inputs changed. Refresh to check again.')
    }
  }
  async function action(op, approve) {
    const signal = connection.signal
    if (!ready || !current(signal) || (op === 'decide' && get('review').hidden)) return
    get('cancel').disabled = true
    stopReview()
    try {
      // A tap may never authorize the next disclosure on the same stream.
      const version = reviewVersion
      const proposal = op === 'decide' ? await fresh(signal) : {}
      if (version !== reviewVersion) return
      const request = client({op,approve,...proposal})
      await api('command', signal, request)
      if (current(signal)) status(op === 'cancel' ? 'Cancellation requested.' : 'Decision recorded.')
    } catch {
      if (current(signal)) status('Action unavailable or changed. Refresh to check its outcome.')
    } finally {
      if (current(signal)) get('cancel').disabled = false
    }
  }

  function append(event) {
    const timeline = get('timeline')
    const last = timeline.lastElementChild
    if (event.label === 'Assistant' && last?.dataset.kind === event.label) {
      last.lastElementChild.append(event.text)
    } else {
      const item = document.createElement('article')
      item.dataset.kind = event.label
      const label = document.createElement('small')
      label.textContent = event.label
      const text = document.createElement('pre')
      text.textContent = event.text
      item.append(label,text)
      timeline.append(item)
      if (timeline.childElementCount > 200) timeline.firstElementChild.remove()
    }
    show('count','Event ' + event.sequence)
  }
  function receive(data, signal) {
    const event = client({op:'event',data:data + '\n'})
    if (event.sequence) append(event)
    if (event.ready) {
      ready = true
      get('session').hidden = false
      get('cancel').disabled = false
      status('')
    }
    if (event.active !== undefined) {
      get('cancel').hidden = !event.active
      show('activity', event.active ? 'Run in progress' : 'Session history')
    }
    if (event.clearReport) stopSampling()
    if (event.clearReview) stopReview()
    if (event.refresh) review(signal)
  }

  async function stream(signal, after) {
    const response = await api(`events?session=${selected}&after=${after}`, signal)
    const target = response.headers.get('x-symbiote-target')
    const prefix = [account.actor,segment.value,worker,''].join(' / ')
    if (!target?.startsWith(prefix)) throw Error('Target changed')
    show('worker',worker)
    show('account',account.actor + ' / ' + segment.value)
    show('root',worker + ' / local')
    show('model',target.slice(prefix.length))
    // Gateway sends one JSON data line per frame and heartbeats every second.
    const reader = response.body.pipeThrough(new TextDecoderStream()).getReader()
    let buffer = ''
    while (current(signal)) {
      const watchdog = setTimeout(() => { if (current(signal)) connect() }, 6000)
      const part = await reader.read().finally(() => clearTimeout(watchdog))
      if (part.done || !current(signal)) return
      buffer += part.value
      const lines = buffer.split('\n')
      buffer = lines.pop()
      if (buffer.length > 65536) throw Error('Oversize event')
      for (const line of lines) {
        if (line.startsWith('data:')) receive(line.slice(5).trim(),signal)
      }
    }
  }

  async function connect(wanted = selected) {
    let after = pause()
    if (!visible() || lifetime.signal.aborted) return
    if (!segment.value) { status('No shared segments available.'); return }
    connection = new AbortController()
    const signal = connection.signal
    try {
      const [list,discovery] = await Promise.all(['sessions','discover'].map(async path => (await api(path,signal)).json()))
      if (!current(signal)) return
      options('sessions',list.sessions.map(s => [s.session,
        (s.active ? 'Running · ' : '') + s.worker + ' / ' + s.profile + ' · ' + s.session.slice(0,8)]))
      if (list.sessions.some(s => s.session === wanted)) sessions.value = wanted
      const item = list.sessions.find(s => s.session === sessions.value)
      if (!item) { clear(); status('No sessions here yet. Start one in your terminal.'); return }
      if (item.session !== selected) {
        clear()
        selected = item.session
        worker = item.worker
        client({op:'open',id:selected})
        after = 0
      }
      const peer = discovery.workers.find(w => w.worker === worker)
      const sections = peer?.online ? peer.sections : []
      options('section', sections.map(s => [s,s[0].toUpperCase()+s.slice(1)]))
      get('inspector').hidden = !sections.length
      await stream(signal,after)
    } catch {
      if (current(signal)) { clear(); options('sessions',[]) }
    }
    if (current(signal)) {
      pause()
      retry = setTimeout(() => connect(),1000)
    }
  }

  options('segment',account.segments.map(s => [s,s]))
  on(segment,'change',() => { clear(); options('sessions',[]); connect() })
  on(sessions,'change',() => connect(sessions.value))
  on(get('reload'),'click',() => connect())
  on(get('allow'),'click',() => action('decide',true))
  on(get('deny'),'click',() => action('decide',false))
  on(get('cancel'),'click',() => action('cancel'))
  const observer = new IntersectionObserver(([entry]) => {
    inspectorVisible = entry.isIntersecting
    sample()
  })
  observer.observe(get('inspector'))
  on(get('inspector'),'toggle',sample)
  on(get('section'),'change',sample)
  on(window,'offline',pause)
  on(window,'online',() => connect())
  // A browser can retain a navigated-away document in its back/forward
  // cache. Drop the transcript and restart replay on an authorized return.
  // Ordinary visibility changes and dropped connections retain the cursor.
  on(window,'pagehide',() => {
    pause()
    show('timeline','')
    show('count','')
    options('sessions',[])
    if (selected) client({op:'open',id:selected})
  })
  on(window,'pageshow',e => { if (e.persisted) connect() })
  on(document,'visibilitychange',() => visible() ? connect() : pause())
  get('workspace').hidden = false
  connect()
  return { close() {
    observer.disconnect()
    lifetime.abort()
    pause()
    clear()
    options('sessions',[])
    options('segment',[])
    get('workspace').hidden = true
  } }
}
