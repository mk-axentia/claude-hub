'use strict';
const $ = (s) => document.querySelector(s);
const wsBase = (location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host;
const enc = new TextEncoder();

let state = { host: '', sessions: [], ended: [] };
let current = (location.hash !== '#new' && decodeURIComponent(location.hash.slice(1))) || localStorageGet('current');
let firstState = true;
const terms = new Map(); // id -> { id, term, fit, el, ws, retry, timer }
const lastStatus = new Map();
const unseen = new Set();

function localStorageGet(k) { try { return localStorage.getItem('hub.' + k); } catch { return null; } }
function localStorageSet(k, v) { try { localStorage.setItem('hub.' + k, v); } catch { } }

// ------------------------------------------------------------ events

function connectEvents() {
  const ws = new WebSocket(wsBase + '/api/events');
  ws.onopen = () => $('#conn').classList.add('ok');
  ws.onmessage = (e) => {
    const msg = JSON.parse(e.data);
    if (msg.open) { preview(msg.open.path); return; }
    state = msg;
    onState();
  };
  ws.onclose = () => { $('#conn').classList.remove('ok'); setTimeout(connectEvents, 1000); };
}

function onState() {
  $('#host').textContent = state.host || 'hub';
  const ids = new Set(state.sessions.map((s) => s.id));
  for (const s of state.sessions) {
    const prev = lastStatus.get(s.id);
    if (!firstState && prev !== undefined && prev !== s.status && s.kind === 'claude') {
      const away = document.hidden || s.id !== current;
      if (s.status === 'waiting') attention(s, 'needs your permission', away);
      else if (s.status === 'idle' && prev === 'working') attention(s, 'finished', away);
    }
    lastStatus.set(s.id, s.status);
  }
  for (const id of [...terms.keys()]) if (!ids.has(id)) disposeTerm(id);
  for (const id of [...unseen]) if (!ids.has(id)) unseen.delete(id);
  if (current && !ids.has(current) && !firstState) current = null;
  if (firstState) {
    firstState = false;
    if (current && ids.has(current)) select(current);
    else current = null;
  }
  render();
}

function attention(s, what, away) {
  if (!away) return;
  unseen.add(s.id);
  if ('Notification' in window && Notification.permission === 'granted') {
    const n = new Notification(`${s.name}: ${what}`, { body: cleanTitle(s) || s.cwd, tag: s.id });
    n.onclick = () => { window.focus(); select(s.id); n.close(); };
  }
}

// ------------------------------------------------------------ sidebar

function cleanTitle(s) {
  const t = (s.title || '').replace(/^[^\p{L}\p{N}]+/u, '').trim();
  if (!t || t === state.host || /^claude code$/i.test(t) || t === s.command) return '';
  return t;
}

function age(ms) {
  if (!ms) return '';
  const s = Math.max(0, (Date.now() - ms) / 1000);
  if (s < 60) return 'now';
  if (s < 3600) return Math.floor(s / 60) + 'm';
  if (s < 86400) return Math.floor(s / 3600) + 'h';
  return Math.floor(s / 86400) + 'd';
}

function ordered() {
  const claude = state.sessions.filter((s) => s.kind === 'claude');
  const shells = state.sessions.filter((s) => s.kind !== 'claude');
  return [claude, shells];
}

function el(tag, attrs = {}, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
    else if (k === 'class') e.className = v;
    else e.setAttribute(k, v);
  }
  for (const k of kids) if (k != null) e.append(k);
  return e;
}

function render() {
  const list = $('#list');
  list.replaceChildren();
  const [claude, shells] = ordered();
  let n = 0;
  const row = (s) => {
    n += 1;
    const title = cleanTitle(s);
    const sub = s.kind === 'claude'
      ? (title ? `${title} · ${s.cwd}` : s.cwd)
      : (s.status === 'busy' ? `${s.command} · ${s.cwd}` : s.cwd);
    let badge = null;
    if (s.status === 'waiting') badge = el('span', { class: 'badge waiting' }, 'needs you');
    else if (s.kind === 'claude' && s.status === 'idle' && unseen.has(s.id)) badge = el('span', { class: 'badge idle' }, 'done');
    const item = el('div', {
      class: `item${s.id === current ? ' active' : ''}${unseen.has(s.id) ? ' unseen' : ''}`,
      title: `${s.name}\n${s.cwd}${title ? '\n' + title : ''}\nstatus: ${s.status}`,
      onclick: () => select(s.id),
    },
      el('span', { class: `dot ${s.kind} ${s.status}` }),
      el('div', { class: 'txt' },
        el('div', { class: 'name', ondblclick: (e) => { e.stopPropagation(); rename(s); } }, s.name),
        el('div', { class: 'sub' }, sub)),
      el('div', { class: 'meta' },
        badge || el('span', { class: 'age' }, s.kind === 'claude' ? age(s.since) : ''),
        n <= 9 ? el('span', { class: 'key' }, `Alt+${n}`) : null),
      el('button', { class: 'icon x', title: 'Close session (ends the process)', onclick: (e) => { e.stopPropagation(); kill(s); } }, '×'),
    );
    list.append(item);
  };
  if (claude.length) { list.append(el('div', { class: 'group' }, 'Claude')); claude.forEach(row); }
  if (shells.length) { list.append(el('div', { class: 'group' }, 'Shells')); shells.forEach(row); }

  const ended = $('#ended');
  ended.replaceChildren();
  $('#ended-count').textContent = state.ended.length ? `(${state.ended.length})` : '';
  $('#ended-box').hidden = state.ended.length === 0;
  for (const e of state.ended) {
    const title = (e.title || '').replace(/^[^\p{L}\p{N}]+/u, '');
    ended.append(el('div', { class: 'item', title: `${e.cwd}\n${e.claude_sid}` },
      el('div', { class: 'txt' },
        el('div', { class: 'name' }, e.name),
        el('div', { class: 'sub' }, `${title ? title + ' · ' : ''}${e.cwd} · ${age(e.ended)}`)),
      el('button', { title: 'claude --resume in a new hub session', onclick: () => resume(e) }, 'Resume'),
      el('button', { class: 'icon', title: 'Forget', onclick: () => forget(e) }, '×'),
    ));
  }

  const waiting = state.sessions.filter((s) => s.status === 'waiting').length + unseen.size;
  document.title = `${waiting ? `(${waiting}) ` : ''}${current ? (state.sessions.find((s) => s.id === current)?.name + ' · ') : ''}${state.host || 'hub'}`;
  $('#empty').hidden = !!current;
}

setInterval(render, 30000);

// ------------------------------------------------------------ terminals

const THEME = {
  background: '#101216', foreground: '#d7dae0', cursor: '#d7dae0', selectionBackground: '#3a4252',
  black: '#1c1f26', red: '#ff6b6b', green: '#4cc38a', yellow: '#f0c674', blue: '#5aa2ff',
  magenta: '#c792ea', cyan: '#56d4dd', white: '#d7dae0', brightBlack: '#5c6370', brightRed: '#ff8787',
  brightGreen: '#69db9c', brightYellow: '#ffd88a', brightBlue: '#7cb7ff', brightMagenta: '#d8a8f5',
  brightCyan: '#7ee3ea', brightWhite: '#ffffff',
};

function makeTerm(id) {
  const elDiv = el('div', { class: 'term' });
  $('#terms').append(elDiv);
  const term = new Terminal({
    fontFamily: '"JetBrains Mono", "Cascadia Mono", "Cascadia Code", Consolas, "DejaVu Sans Mono", monospace',
    fontSize: Number(localStorageGet('fontSize')) || 14,
    theme: THEME,
    allowProposedApi: true,
    scrollback: 1000,
    cursorBlink: false,
    macOptionIsMeta: true,
  });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.loadAddon(new WebLinksAddon.WebLinksAddon());
  term.loadAddon(new Unicode11Addon.Unicode11Addon());
  term.unicode.activeVersion = '11';
  term.loadAddon(new ClipboardAddon.ClipboardAddon());
  term.open(elDiv);
  const t = { id, term, fit, el: elDiv, ws: null, retry: 0, timer: null };
  term.onData((d) => sendInput(t, enc.encode(d)));
  term.onBinary((d) => sendInput(t, Uint8Array.from(d, (c) => c.charCodeAt(0))));
  term.onResize(({ cols, rows }) => {
    if (t.ws && t.ws.readyState === 1) t.ws.send(JSON.stringify({ cols, rows }));
  });
  term.attachCustomKeyEventHandler((e) => keyHandler(e, t));
  term.registerLinkProvider(fileLinks(t));
  terms.set(id, t);
  return t;
}

function sendInput(t, bytes) {
  if (t.ws && t.ws.readyState === 1) t.ws.send(bytes);
}

function connectTerm(t) {
  clearTimeout(t.timer);
  if (t.ws) { t.ws.onclose = null; t.ws.close(); }
  if (t.el.classList.contains('shown')) safeFit(t);
  const { cols, rows } = t.term;
  const ws = new WebSocket(`${wsBase}/api/term/${encodeURIComponent(t.id)}?cols=${cols}&rows=${rows}`);
  ws.binaryType = 'arraybuffer';
  t.ws = ws;
  ws.onopen = () => {
    t.retry = 0;
    t.term.reset();
    if (t.id === current) $('#overlay').hidden = true;
  };
  ws.onmessage = (e) => t.term.write(new Uint8Array(e.data));
  ws.onclose = () => {
    if (!terms.has(t.id) || t.ws !== ws) return;
    if (!state.sessions.some((s) => s.id === t.id)) return;
    if (t.id === current) $('#overlay').hidden = false;
    t.retry = Math.min(t.retry + 1, 6);
    t.timer = setTimeout(() => connectTerm(t), 250 * 2 ** t.retry);
  };
}

function disposeTerm(id) {
  const t = terms.get(id);
  if (!t) return;
  terms.delete(id);
  clearTimeout(t.timer);
  if (t.ws) { t.ws.onclose = null; t.ws.close(); }
  t.term.dispose();
  t.el.remove();
}

function safeFit(t) {
  try { t.fit.fit(); } catch { }
}

function select(id) {
  if (!state.sessions.some((s) => s.id === id) && !firstState) return;
  current = id;
  localStorageSet('current', id);
  history.replaceState(null, '', '#' + encodeURIComponent(id));
  unseen.delete(id);
  for (const t of terms.values()) t.el.classList.toggle('shown', t.id === id);
  let t = terms.get(id);
  if (!t) {
    t = makeTerm(id);
    t.el.classList.add('shown');
    safeFit(t);
    connectTerm(t);
  } else {
    safeFit(t);
    if (!t.ws || t.ws.readyState > 1) connectTerm(t);
  }
  $('#overlay').hidden = !t.ws || t.ws.readyState === 1 || t.ws.readyState === 0;
  if (window.matchMedia('(max-width: 760px)').matches) document.body.classList.add('side-hidden');
  t.term.focus();
  render();
}

new ResizeObserver(() => {
  const t = terms.get(current);
  if (t) safeFit(t);
}).observe($('#terms'));

window.addEventListener('focus', () => {
  if (current) { unseen.delete(current); render(); terms.get(current)?.term.focus(); }
});
document.addEventListener('visibilitychange', () => {
  if (!document.hidden && current) { unseen.delete(current); render(); }
});

// ------------------------------------------------------------ keys

function globalShortcut(e) {
  if (e.type !== 'keydown' || !e.altKey || e.ctrlKey || e.metaKey) return false;
  const m = /^Digit([1-9])$/.exec(e.code);
  if (m && !e.shiftKey) {
    const all = ordered().flat();
    const s = all[Number(m[1]) - 1];
    if (s) select(s.id);
    return true;
  }
  if (e.shiftKey && e.code === 'KeyN') { openDialog('claude'); return true; }
  if (e.shiftKey && e.code === 'KeyT') { openDialog('shell'); return true; }
  if (e.shiftKey && (e.code === 'ArrowUp' || e.code === 'ArrowDown')) {
    const all = ordered().flat();
    if (!all.length) return true;
    const i = all.findIndex((s) => s.id === current);
    const next = all[(i + (e.code === 'ArrowDown' ? 1 : -1) + all.length) % all.length];
    select(next.id);
    return true;
  }
  return false;
}

function keyHandler(e, t) {
  if (globalShortcut(e)) { e.preventDefault(); return false; }
  if (e.type !== 'keydown') return true;
  const ctrlOnly = e.ctrlKey && !e.altKey && !e.metaKey;
  // Let the browser paste (xterm handles the paste event).
  if (ctrlOnly && !e.shiftKey && e.code === 'KeyV') return false;
  if (ctrlOnly && e.shiftKey && e.code === 'KeyV') return false;
  if (ctrlOnly && e.code === 'KeyC' && (e.shiftKey || t.term.hasSelection())) {
    if (t.term.hasSelection()) navigator.clipboard?.writeText(t.term.getSelection());
    t.term.clearSelection();
    e.preventDefault();
    return false;
  }
  if (ctrlOnly && (e.key === '=' || e.key === '+' || e.key === '-' || e.key === '0')) {
    const size = e.key === '0' ? 14 : t.term.options.fontSize + (e.key === '-' ? -1 : 1);
    setFontSize(Math.max(8, Math.min(28, size)));
    e.preventDefault();
    return false;
  }
  // Shift+Enter → newline in Claude's prompt (sent as Meta+Enter).
  const s = state.sessions.find((x) => x.id === t.id);
  if (s?.kind === 'claude' && e.key === 'Enter' && e.shiftKey && !e.ctrlKey && !e.altKey) {
    sendInput(t, enc.encode('\x1b\r'));
    e.preventDefault();
    return false;
  }
  return true;
}

function setFontSize(n) {
  localStorageSet('fontSize', String(n));
  for (const t of terms.values()) { t.term.options.fontSize = n; }
  const t = terms.get(current);
  if (t) safeFit(t);
}

document.addEventListener('keydown', (e) => {
  if ($('#dlg').open) return;
  if (globalShortcut(e)) e.preventDefault();
});

// ------------------------------------------------------------ actions

async function api(method, path, body) {
  const r = await fetch(path, {
    method,
    headers: body ? { 'Content-Type': 'application/json' } : {},
    body: body ? JSON.stringify(body) : undefined,
  });
  if (!r.ok) throw new Error((await r.text()) || r.statusText);
  return r.status === 204 ? null : r.json();
}

async function create(body) {
  const { id } = await api('POST', '/api/sessions', body);
  await waitFor(id);
  select(id);
}

function waitFor(id) {
  return new Promise((resolve) => {
    const t0 = Date.now();
    const check = () => {
      if (state.sessions.some((s) => s.id === id) || Date.now() - t0 > 4000) resolve();
      else setTimeout(check, 50);
    };
    check();
  });
}

async function rename(s) {
  const name = prompt('Rename session', s.name);
  if (name && name.trim() && name !== s.name) await api('POST', `/api/sessions/${s.id}/rename`, { name });
}

async function kill(s) {
  const what = s.kind === 'claude' ? 'Claude session' : 'shell';
  if (!confirm(`Close ${what} "${s.name}"? This ends the process${s.kind === 'claude' ? ' (it can be resumed later from Ended)' : ''}.`)) return;
  await api('DELETE', `/api/sessions/${s.id}`);
}

async function resume(e) {
  try { await create({ kind: 'claude', cwd: e.cwd, name: e.name, resume: e.claude_sid }); }
  catch (err) { alert(err.message); }
}

async function forget(e) {
  await api('DELETE', `/api/ended/${encodeURIComponent(e.claude_sid)}`);
}

// ------------------------------------------------------------ new-session dialog

const dlg = $('#dlg');
let convTimer = null;

async function openDialog(kind) {
  const cur = state.sessions.find((s) => s.id === current);
  dlg.querySelector(`input[name=kind][value=${kind}]`).checked = true;
  dlg.classList.toggle('shell', kind === 'shell');
  $('#f-cwd').value = cur?.cwd || localStorageGet('lastCwd') || '~';
  $('#f-name').value = '';
  $('#dlg-err').textContent = '';
  dlg.showModal();
  $('#f-cwd').select();
  loadConversations();
  try {
    const dirs = await api('GET', '/api/dirs');
    $('#dirs').replaceChildren(...dirs.map((d) => el('option', { value: d })));
  } catch { }
}

async function loadConversations() {
  const sel = $('#f-conv');
  const base = [el('option', { value: '' }, 'New conversation'), el('option', { value: '@continue' }, 'Continue most recent')];
  sel.replaceChildren(...base);
  const cwd = $('#f-cwd').value.trim();
  if (!cwd) return;
  try {
    const list = await api('GET', `/api/history?cwd=${encodeURIComponent(cwd)}`);
    if ($('#f-cwd').value.trim() !== cwd) return;
    const live = new Set(state.sessions.map((s) => s.claude_sid));
    sel.append(...list.map((c) => el('option', { value: c.sid },
      `${live.has(c.sid) ? '● ' : ''}${age(c.modified)} — ${c.title}`)));
  } catch { }
}

$('#f-cwd').addEventListener('input', () => {
  clearTimeout(convTimer);
  convTimer = setTimeout(loadConversations, 250);
});
for (const r of dlg.querySelectorAll('input[name=kind]')) {
  r.addEventListener('change', () => dlg.classList.toggle('shell', r.value === 'shell' && r.checked));
}

$('#dlg-form').addEventListener('submit', async (e) => {
  if (e.submitter?.value !== 'ok') return;
  e.preventDefault();
  const kind = dlg.querySelector('input[name=kind]:checked').value;
  const cwd = $('#f-cwd').value.trim() || '~';
  const conv = $('#f-conv').value;
  const body = { kind, cwd, name: $('#f-name').value.trim() };
  if (kind === 'claude' && conv === '@continue') body.cont = true;
  else if (kind === 'claude' && conv) body.resume = conv;
  $('#dlg-ok').disabled = true;
  try {
    await create(body);
    localStorageSet('lastCwd', cwd);
    dlg.close();
  } catch (err) {
    $('#dlg-err').textContent = err.message;
  } finally {
    $('#dlg-ok').disabled = false;
  }
});
dlg.addEventListener('close', () => terms.get(current)?.term.focus());

$('#new-claude').onclick = () => openDialog('claude');
$('#new-shell').onclick = () => openDialog('shell');
for (const b of document.querySelectorAll('[data-new]')) b.onclick = () => openDialog(b.dataset.new);
$('#hide-side').onclick = () => document.body.classList.add('side-hidden');
$('#show-side').onclick = () => document.body.classList.remove('side-hidden');

// Ask for notification permission on first interaction (needs a user gesture).
document.addEventListener('click', () => {
  if ('Notification' in window && Notification.permission === 'default') Notification.requestPermission();
}, { once: true });

connectEvents();
if (location.hash === '#new') setTimeout(() => openDialog('claude'), 300);

// ------------------------------------------------------------ files: preview, links, upload

const PREVIEWABLE = 'png|jpe?g|gif|webp|svg|bmp|avif|ico|pdf|html?|mp4|webm';
const FILE_RE = new RegExp(String.raw`(?:~|\.{1,2})?(?:/[\w.@%+~-]+)+\.(?:${PREVIEWABLE})\b|[\w.@%+-]+(?:/[\w.@%+~-]+)*\.(?:${PREVIEWABLE})\b`, 'gi');
const pvHistory = [];
let pvIndex = -1;

function sessionCwd(id) {
  return state.sessions.find((s) => s.id === id)?.cwd || '~';
}

function fileUrl(path, cwd) {
  const q = new URLSearchParams({ path });
  if (cwd) q.set('cwd', cwd);
  return `/api/file?${q}`;
}

/** Make previewable file paths in terminal output clickable. */
function fileLinks(t) {
  return {
    provideLinks(y, callback) {
      const line = t.term.buffer.active.getLine(y - 1);
      if (!line) return callback(undefined);
      // Map string index -> cell column (wide chars take two cells).
      let text = '';
      const col = [];
      for (let x = 0; x < line.length; x++) {
        const cell = line.getCell(x);
        if (!cell || cell.getWidth() === 0) continue;
        const ch = cell.getChars() || ' ';
        for (let i = 0; i < ch.length; i++) col.push(x);
        text += ch;
      }
      const links = [];
      for (const m of text.matchAll(FILE_RE)) {
        const before = text.slice(0, m.index);
        if (/[a-z]+:\/\/\S*$/i.test(before)) continue; // part of a URL; web-links handles it
        const start = col[m.index];
        const end = col[m.index + m[0].length - 1];
        links.push({
          range: { start: { x: start + 1, y }, end: { x: end + 1, y } },
          text: m[0],
          decorations: { underline: true, pointerCursor: true },
          activate: (ev, txt) => preview(txt, sessionCwd(t.id)),
        });
      }
      callback(links.length ? links : undefined);
    },
  };
}

function preview(path, cwd) {
  const url = fileUrl(path, cwd);
  const existing = pvHistory.findIndex((h) => h.url === url);
  if (existing >= 0) pvHistory.splice(existing, 1);
  pvHistory.push({ path, url });
  if (pvHistory.length > 50) pvHistory.shift();
  pvIndex = pvHistory.length - 1;
  showPreview();
}

function showPreview() {
  const h = pvHistory[pvIndex];
  if (!h) return;
  $('#preview').hidden = false;
  $('#pv-name').textContent = h.path.split('/').pop();
  $('#pv-name').title = h.path;
  $('#pv-pos').textContent = `${pvIndex + 1}/${pvHistory.length}`;
  const src = `${h.url}&t=${Date.now()}`;
  $('#pv-tab').href = src;
  const ext = (h.path.split('.').pop() || '').toLowerCase();
  const body = $('#pv-body');
  let node;
  if (/^(png|jpe?g|gif|webp|svg|bmp|avif|ico)$/.test(ext)) {
    node = el('img', { src, alt: h.path, onclick: (e) => e.target.classList.toggle('full') });
    node.onerror = () => body.replaceChildren(el('div', { class: 'msg' }, `Cannot load ${h.path}`));
  } else if (/^(mp4|webm)$/.test(ext)) {
    node = el('video', { src, controls: '' });
  } else {
    node = el('iframe', { src, sandbox: 'allow-scripts allow-popups' });
  }
  body.replaceChildren(node);
  fitCurrent();
}

function closePreview() {
  $('#preview').hidden = true;
  $('#pv-body').replaceChildren();
  fitCurrent();
  terms.get(current)?.term.focus();
}

function fitCurrent() {
  const t = terms.get(current);
  if (t) requestAnimationFrame(() => safeFit(t));
}

$('#pv-close').onclick = closePreview;
$('#pv-prev').onclick = () => { if (pvIndex > 0) { pvIndex--; showPreview(); } };
$('#pv-next').onclick = () => { if (pvIndex < pvHistory.length - 1) { pvIndex++; showPreview(); } };
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && !$('#preview').hidden && !$('#dlg').open && document.activeElement?.closest('#preview')) closePreview();
});

// Resizable preview width.
{
  const saved = localStorageGet('pvWidth');
  if (saved) document.documentElement.style.setProperty('--pv-width', saved);
  $('#pv-grip').addEventListener('pointerdown', (e) => {
    e.preventDefault();
    document.body.classList.add('resizing');
    const move = (ev) => {
      const w = Math.max(200, Math.min(window.innerWidth - 300, window.innerWidth - ev.clientX));
      document.documentElement.style.setProperty('--pv-width', w + 'px');
    };
    const up = () => {
      document.body.classList.remove('resizing');
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      localStorageSet('pvWidth', getComputedStyle(document.documentElement).getPropertyValue('--pv-width'));
      fitCurrent();
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  });
}

let toastTimer = null;
function toast(text, isErr = false) {
  const n = $('#toast');
  n.textContent = text;
  n.classList.toggle('err', isErr);
  n.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { n.hidden = true; }, isErr ? 6000 : 2500);
}

async function uploadFiles(files) {
  const t = terms.get(current);
  if (!t) { toast('Open a session first', true); return; }
  const paths = [];
  for (const f of files) {
    const name = f.name && f.name !== 'image.png' ? f.name : `pasted.${(f.type.split('/')[1] || 'bin').replace('jpeg', 'jpg')}`;
    toast(`Uploading ${name}…`);
    try {
      const r = await fetch(`/api/upload?name=${encodeURIComponent(name)}`, { method: 'POST', body: f });
      if (!r.ok) throw new Error(await r.text());
      paths.push((await r.json()).path);
    } catch (err) {
      toast(`Upload failed: ${err.message}`, true);
      return;
    }
  }
  // Bracketed paste, so Claude Code treats image paths like a dropped file.
  t.term.paste(paths.map((p) => (/\s/.test(p) ? `"${p}"` : p)).join(' ') + ' ');
  t.term.focus();
  toast(`Uploaded ${paths.length} file${paths.length > 1 ? 's' : ''}`);
}

// Paste with files (e.g. a screenshot) -> upload instead of text paste.
document.addEventListener('paste', (e) => {
  const files = [...(e.clipboardData?.files || [])];
  if (!files.length || $('#dlg').open) return;
  e.preventDefault();
  e.stopImmediatePropagation();
  uploadFiles(files);
}, true);

{
  const main = document.querySelector('main');
  let depth = 0;
  const hasFiles = (e) => [...(e.dataTransfer?.types || [])].includes('Files');
  main.addEventListener('dragenter', (e) => { if (hasFiles(e)) { depth++; $('#drop').hidden = false; } });
  main.addEventListener('dragleave', () => { if (--depth <= 0) { depth = 0; $('#drop').hidden = true; } });
  main.addEventListener('dragover', (e) => { if (hasFiles(e)) e.preventDefault(); });
  main.addEventListener('drop', (e) => {
    depth = 0;
    $('#drop').hidden = true;
    if (!hasFiles(e)) return;
    e.preventDefault();
    uploadFiles([...e.dataTransfer.files]);
  });
}

window.addEventListener('hashchange', () => {
  const id = decodeURIComponent(location.hash.slice(1));
  if (id === 'new') openDialog('claude');
  else if (id && id !== current) select(id);
});
