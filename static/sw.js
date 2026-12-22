// claude-hub service worker: makes the hub installable as an app and routes
// notification clicks back to the right session. No caching: the hub is live-only.
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (e) => e.waitUntil(self.clients.claim()));

self.addEventListener('notificationclick', (e) => {
  e.notification.close();
  const { id, todo } = e.notification.data || {};
  e.waitUntil((async () => {
    const wins = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
    const win = wins.find((w) => w.focused) || wins[0];
    if (win) {
      await win.focus();
      if (id) win.postMessage({ select: id });
      if (todo) win.postMessage({ todo });
    } else {
      await self.clients.openWindow(todo ? `/?todo=${encodeURIComponent(todo)}` : id ? `/#${encodeURIComponent(id)}` : '/');
    }
  })());
});
