import { start } from './app.js'

const get = id => document.getElementById(id)
let csrf, view, reviewed
async function request(body) {
  const headers = { 'Content-Type': 'application/json' }
  if (csrf) headers['X-Symbiote-CSRF'] = csrf
  const response = await fetch('/auth', {
    method: 'POST', headers, body: JSON.stringify(body), cache: 'no-store', redirect: 'error'
  })
  if (!response.ok) throw Error('Request failed')
  if (response.status !== 204) return response.json()
}

function reset() {
  view?.close()
  view = csrf = reviewed = undefined
  get('signed').hidden = get('signout').hidden = get('approve').hidden = true
  get('signin').hidden = false
  get('actor').textContent = get('pairStatus').textContent = ''
  get('pair').reset()
  get('status').textContent = navigator.onLine ? '' : 'Offline. Reconnect to sign in.'
}

async function resume() {
  const account = await request({ op: 'session' })
  csrf = account.csrf
  get('signin').reset()
  get('signin').hidden = true
  get('signed').hidden = get('signout').hidden = false
  get('actor').textContent = account.actor
  get('status').textContent = ''
  get('pairing').open = !account.segments.length
  const token = csrf
  try {
    const client = await start(account, reset)
    if (token === csrf) view = client
    else client.close()
  } catch {
    get('status').textContent = 'Session view unavailable. Pairing is still available.'
  }
}

function handle(id, fn) {
  const form = get(id)
  form.addEventListener(form.tagName === 'FORM' ? 'submit' : 'click', async event => {
    event.preventDefault()
    const button = form.querySelector('button') || form
    button.disabled = get('approve').hidden = true
    try { await fn(form.tagName === 'FORM' ? new FormData(form) : null) }
    catch { get('status').textContent = 'Could not continue. Check your connection, account and access.' }
    finally { button.disabled = false }
  })
}

handle('signin', async data => {
  const invite = data.get('invite') || undefined
  const {id, options} = await request({op:'begin', user:data.get('user'), invite})
  const credential = invite
    ? await navigator.credentials.create({publicKey:PublicKeyCredential.parseCreationOptionsFromJSON(options.publicKey)})
    : await navigator.credentials.get({publicKey:PublicKeyCredential.parseRequestOptionsFromJSON(options.publicKey)})
  await request({op:'finish', id, credential:credential.toJSON()})
  await resume()
})
handle('signout', async () => {
  await request({op:'sign_out'})
  reset()
})
handle('pair', async data => {
  const code = data.get('code')
  const {actor,label,segment} = await request({op:'preview',code})
  if (code !== get('pair').elements.code.value || !csrf) return
  get('pairStatus').textContent = `Allow terminal “${label}” with code ${code} to use your permissions as ${actor} in segment “${segment}” for 30 days? Only approve a code you requested yourself.`
  reviewed = code
  get('approve').hidden = false
})
get('pair').oninput = () => { get('approve').hidden = true }
handle('approve', async () => {
  await request({op:'confirm',code:reviewed})
  get('pairStatus').textContent = 'Confirmed. Return to your terminal.'
  get('pair').reset()
})

if ('serviceWorker' in navigator) navigator.serviceWorker.register('/sw.js').catch(() => {})
resume().catch(reset)
