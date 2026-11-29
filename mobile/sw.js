// PWA Service Worker：缓存静态资源，离线仍可打开界面（消息需后端）。
const CACHE = 'pexus-mesh-v2';
const ASSETS = [
  './index.html',
  './styles/chat.css',
  '../ui/styles/tokens.css',
  './src/i18n-mobile.js',
  './src/chat.js',
  './manifest.webmanifest',
];

self.addEventListener('install', (e) => {
  e.waitUntil(caches.open(CACHE).then((c) => c.addAll(ASSETS)).then(() => self.skipWaiting()));
});

self.addEventListener('activate', (e) => {
  e.waitUntil(
    caches.keys()
      .then((keys) => Promise.all(keys.filter((k) => k !== CACHE).map((k) => caches.delete(k))))
      .then(() => self.clients.claim())
  );
});

self.addEventListener('fetch', (e) => {
  // RPC 请求不缓存，始终走网络。
  if (e.request.method !== 'GET' || e.request.url.includes('/mcp')) return;
  const req = e.request;
  const pathname = new URL(req.url).pathname;
  // 导航与 JS/CSS 必须拿到最新版本：cache-first 会让同版本下发的新文件永久命中旧缓存。
  const networkFirst = req.mode === 'navigate' || /\.(?:js|css)$/.test(pathname);

  if (networkFirst) {
    e.respondWith(
      fetch(req).then((res) => {
        if (res.ok) {
          const copy = res.clone();
          caches.open(CACHE).then((c) => c.put(req, copy));
        }
        return res;
      }).catch(() => caches.match(req).then((cached) =>
        // 导航离线时退回已缓存的入口页，保证界面仍可打开。
        cached || (req.mode === 'navigate' ? caches.match('./index.html') : undefined)
      ))
    );
    return;
  }

  // 其余静态资源保持 cache-first。
  e.respondWith(
    caches.match(req).then((cached) => cached || fetch(req).then((res) => {
      if (res.ok) {
        const copy = res.clone();
        caches.open(CACHE).then((c) => c.put(req, copy));
      }
      return res;
    }).catch(() => cached))
  );
});
