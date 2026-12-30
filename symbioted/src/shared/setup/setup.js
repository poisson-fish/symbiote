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

const picker = el("folderPicker")
for (const form of ["localPolicy", "accept", "extraFolder"]) {
  const input = field(form, "workspace")
  const browse = document.createElement("button")
  browse.type = "button"
  browse.textContent = "Browse folders"
  browse.id = form + "Browse"
  input.closest("label").after(browse)
  const open = async (folder = "", offset = 0) => {
    try {
      const page = await call("directories", { folder, offset })
      const list = el("directories")
      const action = (caption, path, start = 0) => {
        const item = document.createElement("button")
        item.textContent = caption
        item.onclick = () => open(path, start)
        list.append(item)
      }
      text("currentFolder", page.path)
      list.replaceChildren()
      list.scrollTop = 0
      if (offset) action("Previous folders", folder, offset - 100)
      for (const entry of page.entries) action(entry.name, entry.folder)
      if (page.more) action("More folders", folder, offset + 100)
      if (!list.childElementCount) list.textContent = "No subfolders"
      show("upFolder", page.parent !== null)
      el("upFolder").onclick = () => open(page.parent)
      el("cancelFolder").onclick = () => picker.close()
      el("selectFolder").onclick = () => {
        input.value = page.path
        if (form !== "localPolicy") {
          const name = field(form, "label")
          if (!name.value || name.value === name.dataset.suggested) {
            const folder = page.path.split(/[\/]/).pop()
            name.value = name.dataset.suggested = folder.length <= 80 ? folder : ""
          }
        }
        picker.close()
        input.focus()
      }
      if (!picker.open) picker.showModal()
    } catch (error) {
      picker.close()
      message(error.message, "error")
    }
  }
  browse.onclick = () => open()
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
field("accept","models_only").onchange = event => {
  show("initialFolder",!event.target.checked)
  field("accept","workspace").required = !event.target.checked
  field("accept","label").disabled = event.target.checked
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

const modes = {
  nexus:"Nexus relay", local:"Local only", lan:"Local network", tailscale:"Tailscale"
}
function chooseNetwork() {
  const mode = field("initialize","network").value
  show("tailnet",mode === "tailscale")
  el("tailnet").disabled = mode !== "tailscale"
  show("lanAddress",mode === "lan")
  field("initialize","lan").disabled = mode !== "lan"
  text("networkHint",{
    nexus:"Sign in and register each device with Nexus after setup. Connections are outbound and encrypted end to end. No router changes are needed.",
    local:"Chat and linked machines stay on this computer. No Nexus account is needed.",
    lan:info?.lan?.length ? "Choose a trusted network. Only paired devices can connect. No Nexus account is needed." : "No private IPv4 interface found. Connect to your LAN and reopen setup.",
    tailscale:"Use the gateway’s Tailscale address and a browser-trusted HTTPS name. Keep both ports private."
  }[mode])
}
el("modes").onchange = chooseNetwork

async function refresh() {
  info = await call("info")
  const gateway = session.role === "gateway"
  const client = session.role === "client"
  const mode = info.network || info.policy?.network || "tailscale"
  const managed = mode === "nexus"
  const manual = mode === "tailscale" && !!(info.origin || info.policy)
  const link = info.link.nexus + "/#enroll=" + session.role + "." + info.link.certificate
  el("register").href = link
  copy("link","enrollment link",link,info.link.pin)
  show("nexus",managed || manual)
  if (managed && !el("nexus").dataset.shown) {
    el("nexus").open = true
    el("nexus").dataset.shown = "true"
    if (gateway) el("gateway").before(el("nexus"))
  }
  text("registerHint",managed
    ? "Sign in as the Nexus team owner or send the enrollment link to them. " + (gateway ? "Register this gateway first. " : "Assign this device to your registered gateway. ") + "Compare the check below, confirm metering and return here to start."
    : "Optional. Direct connections work without a relay. For private relay access, configure the gateway before pairing and register both devices.")
  show("relay",manual && gateway && !info.link.configured)
  show("relayOption",manual && info.link.configured)
  show("useRelay",manual && info.link.configured)
  field("start","relay").checked = manual && info.link.configured
  show("start",!!(info.origin || info.policy))
  button("start").textContent = "Start " + (client ? "chat client" : session.role)
  show("initialize",gateway && !info.origin)
  if (gateway && !info.origin) {
    field("initialize","lan").replaceChildren(...info.lan.map(n => new Option(n.name + " · " + n.ip,n.ip)))
    chooseNetwork()
  }
  show("gateway",gateway && !!info.origin)
  show("worker",session.role === "worker")
  show("client",client && !info.origin)
  if (client && !info.origin) copy("clientRequest","chat request",info.code,info.check)
  if (client && info.origin) text("sub","Paired · " + modes[mode] + " · " + info.origin)
  if (gateway && info.origin) {
    show("browserChat",managed)
    show("localWorker",info.combined)
    el("folderList").replaceChildren(...info.workspaces.map(item=>{
      const row = document.createElement("p")
      row.textContent = item.label + " · " + item.workspace + " "
      const toggle = document.createElement("button")
      toggle.textContent = item.enabled ? "Pause" : "Resume"
      toggle.onclick = async () => {
        try {
          await call("local_workspace",{worker:item.worker,enabled:!item.enabled})
          await refresh()
        } catch (error) {message(error.message,"error")}
      }
      row.append(toggle)
      return row
    }))
    field("providerAccess","enabled").checked = !!info.browser_providers
    show("disconnectPlan",!!info.chatgpt?.connected)
    text("planStatus",info.chatgpt?.connected ? info.chatgpt.email+" · ChatGPT plan enabled" : "Sign in on this computer, then check the connection to choose your model.")
    const preset = field("profile","preset")
    if (!preset.options.length) {
      preset.add(new Option("Custom · OpenAI-compatible",""))
      for (const [name,url] of info.presets) preset.add(new Option(name,url))
      preset.onchange()
    }
    info.access = Object.assign(Object.create(null),info.access)
    options(field("browserAccess","actor"),info.accounts)
    show("startChat",managed)
    if (managed) updateAccess()
    const chat = managed || mode === "lan"
    text("address",mode === "tailscale" ? info.origin : modes[mode])
    text("accounts",info.accounts.length + " account(s) · " + info.targets.length + " workspace(s)")
    text("pairTitle",chat ? "Pair a machine or chat client" : "Pair a machine")
    text("pairHint","Run setup-worker " + (mode === "local" ? "on this computer" : "where your project lives") + ". Paste the request here and compare all groups directly with that device.")
    show("clientHint",chat)
    text("clientCommand",session.platform === "windows" ? '.\\symbioted.exe shared setup-client "$HOME\\.symbiote-client"' : "./symbioted shared setup-client ~/.symbiote-client")
    show("ownerInvite",info.pending.length>0)
    show("permissions",info.targets.length>0)
    text("models",Object.entries(info.profiles || {}).map(([id,p]) =>
      id + " · " + (p.owner || "shared") + " · " + p.daily_runs + " runs/day").join("  /  ") || "No direct profiles")
    options(field("profile","owner"),info.accounts)
    options(field("grant","actor"),info.accounts)
    const target = field("grant","worker")
    const selected = target.value
    target.replaceChildren(...info.targets.map(({id,label,machine}) =>
      new Option([label,machine!==label && machine,id!==label && id.slice(-8)].filter(Boolean).join(" · "),id)))
    if (info.targets.some(item=>item.id===selected)) target.value = selected
    models()
  }
  if (info.policy) {
    workerName = info.policy.worker
    show("request",false)
    show("outgoing",false)
    show("publishing",info.publishing)
    el("publications").replaceChildren(...info.published.map(id=>{
      const row=document.createElement("p")
      row.textContent=info.policy.worker+"/"+id+" "
      const remove=document.createElement("button")
      remove.textContent="Remove"
      remove.onclick=async()=>{
        if(!confirm("Remove "+id+" and its saved key?"))return
        try{await call("unpublish",{id}); await refresh()}
        catch(error){message(error.message,"error")}
      }
      row.append(remove)
      return row
    }))
    show("extraFolders")
    const folders = info.policy.workspace ? [info.policy,...info.workspaces] : info.workspaces
    const selectFolder = w => {
      el("accept").dataset.id = w.worker
      show("initialFolder")
      show("accept")
      button("accept").hidden = false
      text("policyTitle",(w.label || workerName)+" · Permissions")
      field("accept","workspace").value = w.workspace
      field("accept","execution").value = w.execution || "disabled"
      field("accept","approval").value = w.approval || "ask"
      commandOptions("accept")
      for (const key of ["patch","test","independent"]) field("accept",key).checked = !!w[key]
      for (const check of el("sections").querySelectorAll("input")) check.checked = w.sections?.includes(check.value)
    }
    el("extraList").replaceChildren(...folders.map(w=>{
      const row=document.createElement("p")
      row.textContent=(w.label || w.worker)+" · "+w.workspace+" "
      const edit=document.createElement("button")
      edit.textContent="Permissions"
      edit.onclick=()=>{ selectFolder(w);el("accept").scrollIntoView({block:"nearest"}) }
      row.append(edit)
      const remove=document.createElement("button")
      remove.textContent="Disconnect"
      remove.onclick=async()=>{
        if(!confirm("Disconnect "+(w.label || w.worker)+"? Its grants and chats will be unavailable after reconnection."))return
        try{await call("remove_folder",{id:w.worker}); await refresh()}
        catch(error){message(error.message,"error")}
      }
      if (!info.pending || w!==info.policy) row.append(remove)
      return row
    }))
    show("modelsOnly",false)
    show("initialFolder",false)
    show("accept",info.pending || !info.publishing)
    button("accept").hidden = true
    text("policyTitle",workerName)
    field("accept","workspace").readOnly = true
    field("accept","label").disabled = true
    show("initialName",false)
    show("acceptBrowse",false)
    if (folders.length) selectFolder(folders.find(w=>w.worker===el("accept").dataset.id) || folders[0])
    show("incoming",false)
    field("accept","code").required = false
    field("accept","code").value = ""
    button("accept").textContent = "Save permissions"
    el("retry")?.remove()
    if (info.pending || !info.publishing) {
      const retry = document.createElement("button")
      retry.id = "retry"
      retry.type = "button"
      retry.textContent = info.pending ? "Renew expired approval" : "Request model publishing"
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

let offer, registration, pendingAccess
const gatewayUser = () => field("browserAccess","actor").value
function updateAccess() {
  const actor = gatewayUser()
  const saved = Object.hasOwn(info.access,actor) ? info.access[actor] : undefined
  const pending = pendingAccess?.actor === actor && !saved
  text("startActor",actor)
  show("linkOnStart",pending)
  show("startChat",!saved && (!pending || !field("start","link").checked))
  show("unlinkAccess",!!saved)
  show("manageAccess",!saved && !pending)
  text("accessStatus",saved ? "Linked to Nexus account " + saved.split("/")[2] :
    pending ? "Ready to link " + pendingAccess.email + " when you start." : "No Nexus account linked yet.")
  if (pending) text("linkDescription","Allow " + pendingAccess.email + " to chat as " + actor +
    " on any browser after verified Nexus sign-in. Clear this to require strict browser pairing.")
}
field("start","link").onchange = () => {
  field("start","chat").checked = !field("start","link").checked
  updateAccess()
}
field("browserAccess","actor").onchange = () => {
  field("start","chat").checked = false
  field("browserAccess","principal").value = ""
  updateAccess()
}
on("linkAccess",async ()=>{
  const principal=field("browserAccess","principal").value.trim()
  if(!principal)throw Error("Enter the chat access ID shown in Nexus.")
  const actor=gatewayUser()
  if(!confirm("Give Nexus account " + principal.split("/")[2] + " chat access as " + actor + "?"))return
  await call("access",{actor,principal})
  field("browserAccess","principal").value = ""
  field("start","chat").checked = false
  await refresh()
  message("Account linked. Sign in with a passkey, a linked provider or two-factor authentication to open chat.")
})
on("unlinkAccess",async ()=>{
  const actor=gatewayUser()
  if(!confirm("Disconnect account-based chat for " + actor + "? Existing strictly paired browsers keep their keys."))return
  await call("access",{actor,principal:""})
  pendingAccess=undefined
  await refresh()
  message("Nexus account unlinked. This user now needs a paired browser.")
})
// No setup token or private invitation goes to the registration tab. Only
// accept a reply for this exact enrollment, from the Nexus window we opened.
el("register").onclick = event => {
  if (session.role!=="gateway" || info.network!=="nexus")return
  event.preventDefault()
  registration=window.open(el("register").href,"_blank")
  if(!registration)message("Allow pop-ups or copy the public link and link your account manually.","error")
}
window.addEventListener("message", event=>{
  if(!registration || event.source!==registration || event.origin!==info.link.nexus || !token)return
  if(event.data==="symbiote-enrolling"){
    registration.postMessage({type:"symbiote-gateway",pin:info.link.pin},info.link.nexus)
    return
  }
  const data=event.data
  if(data?.type!=="symbiote-registered" || data.pin!==info.link.pin ||
      typeof data.email!=="string" || typeof data.principal!=="string" ||
      !/^[a-f0-9-]{36}\/[a-f0-9-]{36}\/[a-f0-9-]{36}$/.test(data.principal))return
  registration=undefined
  const actor=info.accounts[0]
  if(info.access?.[actor])return
  pendingAccess={actor,principal:data.principal,email:data.email}
  field("browserAccess","actor").value=actor
  field("start","chat").checked=false
  field("start","link").checked=true
  updateAccess()
  message("Registered. Check the Nexus account before starting the gateway.")
})
on("browserAccess",async ({actor})=>{
  const result=await call("browser",{actor})
  copy("browserCode","browser code",result.code)
  show("otherBrowser")
  el("otherBrowser").open = true
  if(pendingAccess?.actor===actor)field("start","link").checked=false
  field("start","chat").checked = false
  updateAccess()
  message("Start the gateway and enter this private code in Nexus on the other device.")
})
on("initialize",async data => {
  if (data.network === "lan") data.ip = data.lan
  const result = await call("initialize",{...data, browser_providers:!!data.browser_providers})
  await refresh()
  ownerInvite(result)
  field("start","chat").checked = false
  el(info.combined ? "localWorker" : "pairWorker").open = true
})
on("refresh",async () => ownerInvite(await call("invite",{owner:info.pending[0]})))
on("relay",async data => {
  await call("relay",data)
  await refresh()
  message("Relay saved. Enroll both public link identities before connecting.")
})
on("localPolicy",async data=>{
  await call("local_workspace",{...data,sandbox:!!data.sandbox})
  el("localPolicy").reset()
  await refresh()
  field("grant","worker").value=data.worker
  loadGrant()
  el("profiles").open = true
  message("Workspace added. Choose a provider and grant access, or start with the offline mock.")
})
field("publish","destination").onchange=()=>{
  field("publish","key").value=""
  field("publish","endpoint").value=field("publish","destination").value==="local"?"http://127.0.0.1:11434/v1":""
}
field("publish","endpoint").oninput=()=>{field("publish","key").value=""}
on("publish",async data=>{
  if(!confirm("Let the paired host owner use "+data.model+" at "+data.endpoint+"?"))return
  field("publish","key").value=""
  await call("publish",{...data,read:!!data.read})
  el("publish").reset()
  await refresh()
  message("Model saved. Start the machine and authorize the model for selected workspaces on the chat host.")
})
on("extraFolder",async data=>{
  await call("add_folder",data)
  el("extraFolder").reset()
  await refresh()
  message("Workspace added. Grant access on the chat host after connecting.")
})
on("signInPlan",async ()=>{
  const tab=window.open("about:blank","_blank")
  if (!tab) throw Error("Allow pop-ups for this setup page and try again.")
  tab.opener=null
  try {
    const result=await call("chatgpt_login")
    tab.location.replace(result.url)
    show("planProfile",false)
    text("planStatus","After granting access, return here and choose Check connection.")
  } catch (error) {
    tab.close()
    throw error
  }
})
on("checkPlan",async ()=>{
  const first=!info.chatgpt
  await refresh()
  if (!info.chatgpt?.connected) throw Error("Finish signing in and granting plan access on this computer.")
  if (first) alert("Eligible requests on this profile use your ChatGPT plan. Manage usage in ChatGPT settings.")
  const result=await call("chatgpt_models")
  const choices=field("planProfile","model")
  choices.replaceChildren(...result.models.map(([id,name])=>new Option(name,id)))
  const prior=info.profiles.chatgpt
  if (prior?.chatgpt_model) {
    choices.value=prior.chatgpt_model
    field("planProfile","daily_runs").value=prior.daily_runs
  }
  show("planProfile")
})
on("disconnectPlan",async ()=>{
  const result=await call("chatgpt_logout")
  show("planProfile",false)
  await refresh()
  message(result.revoked ? "Signed out of ChatGPT." : "Signed out locally. Revocation was not confirmed. Disconnect Symbiote in ChatGPT settings.")
})
on("planProfile",async data=>{
  const {owner}=await call("chatgpt_profile",{model:data.model,daily_runs:Number(data.daily_runs)})
  await refresh()
  field("grant","actor").value=owner
  models()
  field("grant","model").value="chatgpt"
  loadGrant()
  el("permissions").open=true
  message("ChatGPT saved. Grant the owner access in the desired workspace.")
})
on("providerAccess",async data=>{
  await call("browser_providers",{enabled:!!data.enabled})
  await refresh()
  message(data.enabled ? "Manage providers in the model picker or Nexus gateway settings after starting." : "Browser-managed profiles disabled.")
})
field("profile","preset").onchange = () => {
  const endpoint=field("profile","preset").value
  const destination=field("profile","destination")
  destination.value=endpoint.startsWith("https:") ? "hosted" : "local"
  destination.onchange()
  if (endpoint) field("profile","endpoint").value=endpoint
  field("profile","key").value=""
  field("profile","secret_file").value=""
  text("providerHint",endpoint.includes("googleapis.com") ? "Use a Google AI Studio API key. Eligible Google AI subscribers can apply developer credits to the project’s Cloud Billing account."
      : endpoint.includes("openai.com") ? "Use a separately billed OpenAI API key. ChatGPT plan access uses a separate sign-in."
      : "Use a streaming Chat Completions base ending in /v1 or the full /chat/completions URL.")
}
on("profile",async data => {
  if (Number(data.reply_tokens) >= Number(data.context_tokens)) throw Error("Reply tokens must be less than context tokens.")
  if (data.key && data.secret_file) throw Error("Use either a pasted key or a private key file.")
  if ((data.key || data.secret_file) && !confirm("Use this API key for " + data.endpoint + "?")) return
  const features = ["read","sandbox","host"].filter(key => data[key])
  const profile = {
    model:data.model, destination:data.destination, endpoint:data.endpoint,
    context_tokens:Number(data.context_tokens),
    outbound:features.length ? "workspace" : "prompt_only", features
  }
  if (data.usage) features.push("usage")
  profile.limits = {reply_tokens:Number(data.reply_tokens),run_tokens:Math.max(16384,profile.context_tokens)}
  if (data.ca_file) profile.ca_file = data.ca_file
  if (data.secret_file) profile.secret_file = data.secret_file
  if (data.destination === "tailnet") profile.tailnet_ip = data.tailnet_ip
  field("profile","key").value=""
  await call("profile",{id:data.id,owner:data.owner,daily_runs:Number(data.daily_runs),profile,key:data.key || undefined})
  el("profile").reset()
  field("profile","preset").onchange()
  await refresh()
  field("grant","actor").value = data.owner
  models()
  field("grant","model").value = data.id
  loadGrant()
  el("profiles").open = false
  el("permissions").open = true
  message("Profile saved. Grant access for each workspace that should use it.")
})
field("profile","destination").onchange = () => {
  const destination = field("profile","destination").value
  field("profile","key").value=""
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
  button("accept").hidden = false
  button("accept").textContent = "Review gateway"
  copy("workerRequest","request",result.code,result.check)
}
on("request",request)

for (const id of ["approve","accept","chatPair"]) {
  const client = id === "chatPair"
  const gateway = id === "approve"
  const box = el(gateway ? "workerCheck" : client ? "chatCheck" : "gatewayCheck")
  const source = field(id,"code")
  let reviewed
  function reset() {
    if(gateway){show("allowPublishing",false);field("approve","publish").checked=false}
    reviewed = undefined
    box.replaceChildren()
    button(id).textContent = gateway ? "Review request" : "Review gateway"
  }
  source.oninput = () => {
    reset()
    if (gateway) {
      el("approval").replaceChildren()
      show("reply",false)
    }
  }
  on(id, async data => {
    const policy = {
      sections:new FormData(el("accept")).getAll("sections"),
      execution:data.execution,approval:data.approval,
      independent:!!data.independent,patch:!!data.patch,test:!!data.test
    }
    if (!gateway && !client && el("incoming").hidden) {
      await call("policy",{...policy,id:el("accept").dataset.id})
      await refresh()
      message("Workspace permissions saved.")
      return
    }
    if (!reviewed || reviewed.code !== data.code) {
      const preview = await call("preview",{code:data.code,worker:workerName})
      if (source.value !== data.code) return
      reviewed = {...preview,code:data.code}
      if(gateway)show("allowPublishing",!!preview.worker)
      const label = document.createElement("label")
      label.className = "check"
      const agree = document.createElement("input")
      agree.type = "checkbox"
      agree.required = true
      fingerprint(box,preview.check)
      const name = gateway ? (preview.client ? "the chat client" : "machine " + preview.worker)
        : "the gateway (" + modes[preview.network] + (preview.network === "tailscale" && preview.relay ? " with private relay" : "") + ")"
      label.append(agree,"I compared every group directly with " + name + " and they all match.")
      box.append(label)
      button(id).textContent = gateway ? (preview.client ? "Approve chat client" : "Approve machine") : (client ? "Pair chat client" : "Pair machine")
      return
    }
    if (gateway) {
      const result = await call("approve",{code:data.code,check:reviewed.check,relay:!!data.relay,publish:!!data.publish})
      const name = reviewed.worker
      text("returnTitle", "Return this approval to the " + (name ? "machine" : "chat client"))
      text("replyHint","Send privately and compare the check on both machines." + (name ? " The invitation expires in 10 minutes and works once." : " Sign in with a gateway passkey after connecting."))
      show("grantHint",!!name)
      source.value = ""
      reset()
      copy("approval","approval",result.code,result.check)
      show("reply")
      await refresh()
      if (name) {
        field("grant","worker").value = name
        loadGrant()
        el("permissions").open = true
      }
      el("reply").scrollIntoView({block:"nearest"})
    } else if (client) {
      await call("accept",{code:data.code,check:reviewed.check})
      reset()
      await refresh()
      message(info.network === "nexus"
        ? "Chat client paired. Register this client in Nexus, then start it to open chat."
        : "Chat client paired. Start the client to open chat on this computer.")
    } else {
      await call("accept",{...policy,models_only:!!data.models_only,label:data.label,workspace:data.workspace,worker:workerName,code:data.code,check:reviewed.check})
      reset()
      await refresh()
      message(info.policy.network === "nexus"
        ? "Approval saved. Register the machine in Nexus and start it within 10 minutes."
        : "Approval saved. Start the machine within 10 minutes of approval.")
    }
  })
}

on("start",async data => {
  const link=data.link && pendingAccess && pendingAccess.actor===gatewayUser() && !info.access?.[gatewayUser()]
    ? {actor:pendingAccess.actor,principal:pendingAccess.principal} : undefined
  if (data.chat && session.role === "gateway" && info.network === "nexus") {
    const actor = field("browserAccess","actor").value
    const result = await call("browser",{actor})
    offer = {code:result.code,actor}
    copy("browserCode","browser code",offer.code)
    show("otherBrowser")
    el("otherBrowser").open = false
  }
  await call("start",{relay:!!data.relay,link})
  if(link)info.access[link.actor]=link.principal
  token = ""
  for (const id of ["start","gateway","worker","nexus","client"]) show(id,false)
  text("title","Starting " + session.role)
  text("sub","Setup has closed. Check the terminal for connection status.")
  if (info.origin) {
    const link = document.createElement("a")
    link.href = info.origin
    link.rel = "noreferrer"
    link.target = "_blank"
    link.textContent = "Open chat ↗"
    if (session.role === "gateway" && info.network === "nexus") {
      const hosted = document.createElement("a")
      const linked=info.access?.[gatewayUser()]
      hosted.href = info.link.nexus + (linked ? "/#chat=" + linked.split("/").slice(0,2).join("/") : "")
      text("browserHint",linked ? "Sign in to Nexus to chat as " + gatewayUser() + "." : "This gateway requires a paired browser for this account.")
      hosted.target = "_blank"
      hosted.rel = "noreferrer"
      hosted.textContent = "Open Nexus chat ↗"
      const box = el("browserChat")
      box.open = true
      show("browserAccess",false)
      el("otherBrowser").before(hosted)
      if (offer) {
        // No private material goes into the launch URL. Only reply to the
        // window we opened, once, at the configured HTTPS Nexus origin.
        hosted.textContent = "Pair this browser in Nexus ↗"
        let child
        hosted.onclick = event => {
          event.preventDefault()
          child = window.open(info.link.nexus + "/#pair-browser","_blank")
          if (!child) el("otherBrowser").open = true
        }
        const deliver = event => {
          if (!child || event.source !== child || event.origin !== info.link.nexus ||
              event.data !== "symbiote-ready") return
          child.postMessage({type:"symbiote-pair",...offer},info.link.nexus)
          window.removeEventListener("message",deliver)
          hosted.onclick = null
          hosted.textContent = "Open Nexus chat ↗"
          offer = undefined
        }
        window.addEventListener("message",deliver)
        setTimeout(()=>window.removeEventListener("message",deliver),600000)
      }
      link.textContent = "Open local chat ↗"
      el("title").after(box)
    }
    el("sub").after(el("ownerInvite"),link)
    show("refresh",false)
  }
})

try {
  session = await call("claim")
  token = session.token
  text("title",session.role === "gateway" ? "Chat host setup" : session.role === "client" ? "Chat client setup" : "Machine setup")
  const windows = session.platform === "windows"
  const dir = windows && session.dir.startsWith("\\\\?\\") ? session.dir.slice(4) : session.dir
  text("sub","Private state · " + dir)
  show("umask",!windows)
  if (windows) {
    field("localPolicy","workspace").placeholder = "C:\\Projects\\example"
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
  if (session.role === "gateway" && info.origin) el(info.combined && !info.targets.length ? "localWorker" : "profiles").open = true
} catch (error) {
  text("sub","")
  message(error.message,"error")
}
