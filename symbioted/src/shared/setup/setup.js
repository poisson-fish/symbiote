const el = id => document.getElementById(id)
const field = (form, name) => el(form).elements.namedItem(name)
const show = (id, visible = true) => { el(id).hidden = !visible }
const text = (id, value) => { el(id).textContent = value }
const button = id => el(id).querySelector("button.primary")
let token = location.hash.slice(1)
history.replaceState(null, "", "/")
let session, info, workerName

async function call(op, data = {}) {
  const response = await fetch("/setup", {
    method: "POST", cache: "no-store", redirect: "error", credentials: "omit",
    mode: "same-origin", referrerPolicy: "strict-origin",
    headers: {"Content-Type":"application/json","X-Setup":token},
    body: JSON.stringify({...data, op})
  }).catch(() => null)
  if (!response || response.status === 403) throw Error("Setup closed or link already used. Run the setup command again for a new link.")
  const value = await response.json()
  if (!response.ok) throw Error(value.error || "Could not update this device.")
  return value
}

function message(value, kind = "notice") {
  show("error", false)
  show("notice", false)
  if (value) {
    text(kind, value)
    show(kind)
    el(kind).scrollIntoView({block:"nearest"})
  }
}

function on(id, action) {
  const target = el(id)
  const form = target.tagName === "FORM"
  target.addEventListener(form ? "submit" : "click", async event => {
    event.preventDefault()
    const submit = form ? event.submitter : target
    if (submit?.disabled) return
    if (submit) submit.disabled = true
    message("")
    try {
      await action(form ? Object.fromEntries(new FormData(target)) : {})
    } catch (e) {
      message(e.message, "error")
    } finally {
      if (submit) submit.disabled = false
    }
  })
}

function fingerprint(parent, value) {
  const label = document.createElement("h3")
  label.textContent = "SHA-256 check"
  const code = document.createElement("code")
  code.className = "block"
  code.textContent = value.match(/.{1,8}/g).join(" ")
  parent.append(label, code)
}

function copy(id, label, value, check) {
  const area = document.createElement("textarea")
  area.readOnly = true
  area.spellcheck = false
  area.setAttribute("aria-label", label)
  area.value = value
  const btn = document.createElement("button")
  btn.type = "button"
  btn.textContent = "Copy " + label
  btn.onclick = async () => {
    try {
      await navigator.clipboard.writeText(value)
      btn.textContent = "Copied"
      setTimeout(() => { btn.textContent = "Copy " + label }, 1800)
    } catch { area.select() }
  }
  el(id).replaceChildren(area, btn)
  if (check) fingerprint(el(id), check)
}

function options(input, values) {
  const selected = input.value
  input.replaceChildren(...values.map(value => new Option(value, value)))
  if (values.includes(selected)) input.value = selected
}

function ownerInvite({invite,owner}) {
  show("ownerInvite")
  copy("invitation", "invitation for " + owner, invite)
}

function commandOptions(form) {
  const execution = field(form,"execution").value
  const active = execution !== "disabled"
  show(form+"Approval",active)
  show(form+"Scope",active)
  show(form+"Trust",active && field(form,"approval").value === "unattended")
  text(form+"Scope",execution === "sandbox"
    ? "Runs /bin/sh on a disposable copy without external networking. The worker needs Docker with Linux containers. On the worker, run docker pull debian:bookworm-slim once. Changes are discarded."
    : "Runs Windows PowerShell or /bin/sh with the worker account’s access to all its files, network, credentials and Symbiote settings. A command can change these settings.")
}

function loadGrant() {
  const saved = info.commands?.find(item => ["actor","segment","worker","model"].every(key =>
    item[key] === field("grant",key).value))
  field("grant","execution").value = saved?.execution || "disabled"
  field("grant","approval").value = saved?.approval || "ask"
  commandOptions("grant")
}
for (const form of ["accept","grant"]) {
  for (const key of ["execution","approval"]) field(form,key).onchange = () => {
    if (key === "execution") field(form,"approval").value = "ask"
    commandOptions(form)
  }
  commandOptions(form)
}
for (const key of ["segment","worker","model"]) field("grant",key).oninput = loadGrant

function models() {
  const actor = field("grant","actor").value
  options(field("grant","model"), Object.keys(info.profiles || {}).filter(id =>
    !info.profiles[id].owner || info.profiles[id].owner === actor))
  loadGrant()
}

async function refresh() {
  info = await call("info")
  const gateway = session.role === "gateway"
  const link = "https://symbiote.nexus/#enroll=" + session.role + "." + info.link.certificate
  el("register").href = link
  copy("link","enrollment link",link,info.link.pin)
  show("nexus")
  show("relay",gateway && !info.link.configured)
  show("relayOption",info.link.configured)
  show("useRelay",info.link.configured)
  field("start","relay").checked = info.link.configured
  show("start",!!(info.origin || info.policy))
  button("start").textContent = "Start " + session.role
  show("initialize",gateway && !info.origin)
  show("gateway",!!info.origin)
  show("worker",!gateway)
  if (info.origin) {
    text("address",info.origin)
    text("accounts",info.accounts.length + " account(s) · " + info.workers.length + " worker(s)")
    show("ownerInvite",info.pending.length>0)
    show("permissions",info.workers.length>0)
    text("models",Object.entries(info.profiles || {}).map(([id,p]) =>
      id + " · " + (p.owner || "shared") + " · " + p.daily_runs + " runs/day").join("  /  ") || "No direct profiles")
    options(field("profile","owner"),info.accounts)
    options(field("grant","actor"),info.accounts)
    options(field("grant","worker"),info.workers)
    models()
  }
  if (info.policy) {
    workerName = info.policy.worker
    show("request",false)
    show("outgoing",false)
    show("accept")
    text("policyTitle",workerName + " · Workspace")
    field("accept","workspace").value = info.policy.workspace
    field("accept","workspace").readOnly = true
    field("accept","execution").value = info.policy.execution || "disabled"
    field("accept","approval").value = info.policy.approval || "ask"
    commandOptions("accept")
    for (const key of ["patch","test","independent"]) field("accept",key).checked = !!info.policy[key]
    for (const check of el("sections").querySelectorAll("input")) check.checked = info.policy.sections?.includes(check.value)
    show("incoming",false)
    field("accept","code").required = false
    field("accept","code").value = ""
    button("accept").textContent = "Save permissions"
    el("retry")?.remove()
    if (info.pending) {
      const retry = document.createElement("button")
      retry.id = "retry"
      retry.type = "button"
      retry.textContent = "Renew expired approval"
      retry.onclick = async () => {
        try {
          await request({worker:workerName})
          retry.remove()
        } catch (error) { message(error.message,"error") }
      }
      el("incoming").after(retry)
    }
  }
}

on("initialize",async data => {
  const result = await call("initialize",data)
  await refresh()
  ownerInvite(result)
  el("pairWorker").open = true
})
on("refresh",async () => ownerInvite(await call("invite",{owner:info.pending[0]})))
on("relay",async data => {
  await call("relay",data)
  await refresh()
  message("Relay saved. Enroll both public link identities before connecting.")
})
on("profile",async data => {
  const features = ["read","sandbox","host"].filter(key => data[key])
  const profile = {
    model:data.model, destination:data.destination, endpoint:data.endpoint,
    context_tokens:Number(data.context_tokens),
    outbound:features.length ? "workspace" : "prompt_only", features
  }
  if (data.secret_file) profile.secret_file = data.secret_file
  if (data.destination === "tailnet") profile.tailnet_ip = data.tailnet_ip
  await call("profile",{id:data.id,owner:data.owner,daily_runs:Number(data.daily_runs),profile})
  el("profile").reset()
  field("profile","destination").onchange()
  await refresh()
  field("grant","actor").value = data.owner
  models()
  field("grant","model").value = data.id
  loadGrant()
  el("profiles").open = false
  el("permissions").open = true
  message("Profile saved. Grant access for each worker that should use it.")
})
field("profile","destination").onchange = () => {
  const destination = field("profile","destination").value
  show("peer",destination === "tailnet")
  field("profile","endpoint").value = destination === "local" ? "http://127.0.0.1:11434/v1" : ""
}
field("grant","actor").onchange = models
on("grant", async data => {
  await call("grant",data)
  await refresh()
  message("Saved " + data.actor + " access to " + data.worker + " with " + data.model + " in " + data.segment + ". Agent commands · " + data.execution + ".")
})

async function request(data) {
  const result = await call("request",data)
  workerName = data.worker
  show("request",false)
  show("outgoing")
  show("incoming")
  show("accept")
  field("accept","code").required = true
  button("accept").textContent = "Review gateway"
  copy("workerRequest","request",result.code,result.check)
}
on("request",request)

for (const id of ["approve","accept"]) {
  const gateway = id === "approve"
  const box = el(gateway ? "workerCheck" : "gatewayCheck")
  const source = field(id,"code")
  let reviewed
  function reset() {
    reviewed = undefined
    box.replaceChildren()
    button(id).textContent = gateway ? "Review request" : "Review gateway"
  }
  source.oninput = reset
  on(id, async data => {
    const policy = {
      sections:new FormData(el("accept")).getAll("sections"),
      execution:data.execution,approval:data.approval,
      independent:!!data.independent,patch:!!data.patch,test:!!data.test
    }
    if (!gateway && el("incoming").hidden) {
      await call("policy",policy)
      message("Worker permissions saved.")
      return
    }
    if (!reviewed || reviewed.code !== data.code) {
      const preview = await call("preview",{code:data.code,worker:workerName})
      if (source.value !== data.code) return
      reviewed = {...preview,code:data.code}
      const label = document.createElement("label")
      label.className = "check"
      const agree = document.createElement("input")
      agree.type = "checkbox"
      agree.required = true
      fingerprint(box,preview.check)
      const name = gateway ? "worker " + preview.worker : "gateway " + preview.gateway + (preview.relay ? " with relay" : "")
      label.append(agree,"I compared every group directly with " + name + " and they all match.")
      box.append(label)
      button(id).textContent = gateway ? "Approve worker" : "Pair worker"
      return
    }
    if (gateway) {
      const result = await call("approve",{code:data.code,check:reviewed.check,relay:!!data.relay})
      const name = reviewed.worker
      source.value = ""
      reset()
      copy("approval","approval",result.code,result.check)
      show("reply")
      await refresh()
      field("grant","worker").value = name
      loadGrant()
      el("permissions").open = true
      el("reply").scrollIntoView({block:"nearest"})
    } else {
      await call("accept",{...policy,workspace:data.workspace,worker:workerName,code:data.code,check:reviewed.check})
      reset()
      await refresh()
      message("Approval saved. Start the worker within 10 minutes of approval.")
    }
  })
}

on("start",async data => {
  await call("start",{relay:!!data.relay})
  token = ""
  for (const id of ["start","gateway","worker","nexus"]) show(id,false)
  text("title","Starting " + session.role)
  text("sub","Setup has closed. Check the terminal for connection status.")
  if (info.origin) {
    const link = document.createElement("a")
    link.href = info.origin
    link.rel = "noreferrer"
    link.target = "_blank"
    link.textContent = "Open " + info.origin + " ↗"
    el("sub").after(el("ownerInvite"),link)
    show("refresh",false)
  }
})

try {
  session = await call("claim")
  token = session.token
  text("title",session.role === "gateway" ? "Gateway setup" : "Worker setup")
  const windows = session.platform === "windows"
  const dir = windows && session.dir.startsWith("\\\\?\\") ? session.dir.slice(4) : session.dir
  text("sub","Private state · " + dir)
  show("umask",!windows)
  if (windows) {
    field("profile","secret_file").placeholder = dir + "\\model.key"
    field("accept","workspace").placeholder = "C:\\Projects\\example"
  }
  show("writeTools",!windows)
  show("tests",session.platform === "linux")
  for (const section of ["system","gpus","software","network","tasks"]) {
    const label = document.createElement("label")
    label.className = "check"
    const input = document.createElement("input")
    input.type = "checkbox"
    input.name = "sections"
    input.value = section
    label.append(input,section)
    el("sections").append(label)
  }
  await refresh()
  if (info.origin) el("pairWorker").open = true
} catch (error) {
  text("sub","")
  message(error.message,"error")
}
