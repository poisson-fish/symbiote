// Never intercept API calls, credentials, queries or non-GET requests.
// A new worker replaces the shell as one unit when old pages are closed.
const cacheName = self.chat ? 'symbiote-shell-chat-v1' : 'symbiote-shell-v3'
const assets = ['/', '/style.css', '/signin.js', '/app.js', '/client.wasm',
  '/manifest.webmanifest', '/icon-192.png', '/icon-512.png']
if (self.chat) assets.push('/mark.png', '/geist.woff2')
self.addEventListener('install', event => {
  event.waitUntil(caches.open(cacheName).then(cache => cache.addAll(
    assets.map(path => new Request(path, { credentials: 'omit', cache: 'reload' }))
  )))
})
self.addEventListener('activate', event => {
  event.waitUntil(caches.keys().then(keys => Promise.all(keys
    .filter(k => k.startsWith('symbiote-shell-') && k !== cacheName)
    .map(k => caches.delete(k)))))
})
self.addEventListener('fetch', event => {
  const request = event.request
  const url = new URL(request.url)
  if (request.method !== 'GET' || url.origin !== location.origin ||
      url.search || !assets.includes(url.pathname)) return
  event.respondWith(fetch(request).catch(() => caches.open(cacheName)
    .then(cache => cache.match(url.pathname))))
})
