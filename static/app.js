'use strict';
const $ = (s) => document.querySelector(s);
const wsBase = (location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host;
const enc = new TextEncoder();

let state = { host: '', sessions: [], ended: [] };
let current = (location.hash !== '#new' && decodeURIComponent(location.hash.slice(1))) || localStorageGet('current');
let firstState = true;
const TOUCH = window.matchMedia('(pointer: coarse)').matches; // phone/tablet: compose bar
let lastFocused = null; // terminal the user last tapped
const terms = new Map(); // id -> { id, term, fit, el, ws, retry, timer }
const lastStatus = new Map();
const unseen = new Set();

// Sessions of other hubs (see the server's peers.rs) have ids "<hub>:<id>"; requests for them
// go through this hub, with ?hub=<name> where the path has no session id.
/** Hub of session `id`: '' for this hub. */
function hubOf(id) { return id?.includes(':') ? id.slice(0, id.indexOf(':')) : ''; }
/** The session's id on its own hub. */
function rawId(id) { return id.slice(id.indexOf(':') + 1); }
/** host, home, platform, access, default_cwd of hub `hub`. */
function hubInfo(hub) { return (hub && state.hubs?.find((h) => h.name === hub)) || (hub ? {} : state); }
/** `path` sent to hub `hub`. */
function onHub(path, hub) { return hub ? `${path}${path.includes('?') ? '&' : '?'}hub=${encodeURIComponent(hub)}` : path; }
/** Session id on this page for id `id` returned by hub `hub`. */
function hubId(id, hub) { return hub ? `${hub}:${id}` : id; }

function localStorageGet(k) { try { return localStorage.getItem('hub.' + k); } catch { return null; } }
function localStorageSet(k, v) { try { localStorage.setItem('hub.' + k, v); } catch { } }

// ------------------------------------------------------------ events

function connectEvents() {
  const ws = new WebSocket(wsBase + '/api/events');
  ws.onopen = () => $('#conn').classList.add('ok');
  ws.onmessage = (e) => {
    const msg = JSON.parse(e.data);
    if (msg.open) { openFor(msg.open.session, msg.open.path, msg.open.dir, msg.open.hub, !!msg.open.edit); return; }
    if (msg.code) { codeRequest(msg.code.path, msg.code.hub); return; }
    if (msg.copy) { onCopy(msg.copy); return; }
    checkBuild(msg.build);
    state = msg;
    onState();
    renderUsage(msg.usage);
  };
  ws.onclose = () => { $('#conn').classList.remove('ok'); setTimeout(connectEvents, 1000); };
}

// ------------------------------------------------------------ usage

// Subscription limits (from hub sessions' status line) and transcript token totals.
function renderUsage(u) {
  const box = $('#usage');
  const windows = u?.limits?.windows || {};
  const tok = u?.tokens;
  const rows = [];
  const fmtTok = (n) => n >= 1e9 ? (n / 1e9).toFixed(1) + 'B' : n >= 1e8 ? Math.round(n / 1e6) + 'M' : n >= 1e6 ? (n / 1e6).toFixed(1) + 'M'
    : n >= 1e3 ? Math.round(n / 1e3) + 'k' : String(n);
  const resets = (s) => {
    const d = new Date(s * 1000), now = new Date();
    const hm = d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
    return d.toDateString() === now.toDateString() ? hm : d.toLocaleDateString([], { weekday: 'short' }) + ' ' + hm;
  };
  const ago = u?.limits?.at ? Math.round((Date.now() / 1000 - u.limits.at) / 60) : null;
  const seen = ago == null ? '' : ago < 1 ? 'just now' : ago < 60 ? `${ago} min ago` : `${Math.round(ago / 60)} h ago`;
  // Older than 15 minutes: no hub Claude session has drawn its status line since.
  const stale = ago != null && ago > 15 ? ' stale' : '';
  for (const [key, label] of [['five_hour', 'Session'], ['seven_day', 'Weekly']]) {
    const w = windows[key];
    if (!w) continue;
    const pct = Math.min(100, Math.round(w.used_percentage));
    const cls = pct >= 90 ? 'full' : pct >= 70 ? 'warn' : '';
    const tip = `${label} limit ${w.used_percentage.toFixed(1)}% used, resets ${resets(w.resets_at)} (seen ${seen})`;
    rows.push(`<div class="lim${stale}" title="${tip}">${label} <b>${pct}%</b>`
      + `<div class="bar"><i class="${cls}" style="width:${pct}%"></i></div></div>`);
  }
  if (tok?.day) {
    const total = (c) => c.input + c.output + c.cache_read + c.cache_write;
    const line = (name, c) => `${name}: ${fmtTok(total(c))} (in ${fmtTok(c.input)}, out ${fmtTok(c.output)}, `
      + `cache read ${fmtTok(c.cache_read)}, cache write ${fmtTok(c.cache_write)})`;
    const tip = ['Claude tokens on this machine, cache included', line('All time', tok.all), line('24 h', tok.day),
      line('7 days', tok.week), line('30 days', tok.month)].join('\n');
    rows.push(`<div class="tok" title="${tip}"><b>${fmtTok(total(tok.all))}</b> tokens</div>`);
  }
  const html = rows.join('');
  if (box.dataset.html !== html) { box.innerHTML = html; box.dataset.html = html; }
  box.hidden = !html;
}

// ------------------------------------------------------------ self-update

let loadedBuild = null;
// The hub restarts on upgrade; the events socket reconnects and reports the new build.
function checkBuild(build) {
  if (!build) return;
  loadedBuild ??= build;
  if (build === loadedBuild) return;
  // Nobody is looking: take the update right away (tmux keeps the sessions).
  if (document.hidden) { hardReload(); return; }
  const n = $('#update');
  n.hidden = false;
}

async function hardReload() {
  try {
    const reg = await navigator.serviceWorker?.getRegistration();
    await reg?.update();
    for (const k of await caches.keys()) await caches.delete(k);
  } catch { }
  location.reload();
}

document.addEventListener('visibilitychange', () => { if (document.hidden && !$('#update').hidden) hardReload(); });

let listOrder = [];  // session ids as last shown in the list

function onState() {
  $('#host').textContent = [state.host || 'hub', ...(state.hubs || []).filter((h) => h.online).map((h) => h.name)].join(' + ');
  if (firstState) initCopySeen();
  const ids = new Set(state.sessions.map((s) => s.id));
  let answered = false;
  for (const s of state.sessions) {
    const prev = lastStatus.get(s.id);
    // Only when the user typed here recently: Claude also resumes on its own (background tasks).
    const typed = Date.now() - (terms.get(s.id)?.typedAt || 0) < 15000;
    if (s.id === current && typed && (prev === 'waiting' || prev === 'idle') && s.status === 'working') answered = true;
    if (!firstState && prev !== undefined && prev !== s.status && s.kind === 'claude') {
      const away = document.hidden || !document.hasFocus() || s.id !== current;
      if (s.status === 'waiting') attention(s, WAITING[s.reason] || WAITING.permission, away);
      else if (s.status === 'idle' && prev === 'working') attention(s, 'finished, your turn', away);
    }
    lastStatus.set(s.id, s.status);
  }
  if (answered && !firstState && $('#auto-next').checked) {
    const next = nextPending(current);
    if (next) { select(next.id); toast(`Next: ${next.name}`); }
  }
  for (const id of [...terms.keys()]) if (!ids.has(id)) disposeTerm(id);
  for (const id of [...unseen]) if (!ids.has(id)) unseen.delete(id);
  for (const id of [...drawerOpen]) if (!ids.has(id) || !companion(id)) { if (!firstState) { drawerOpen.delete(id); saveDrawers(); } }
  if (!firstState) layout();
  // A peer that is offline hides its sessions for a while: keep their drafts.
  for (const id of [...drafts.keys()]) if (!ids.has(id) && !hubOf(id) && !firstState) { drafts.delete(id); saveDrafts(); }
  // The current session ended: move to its nearest neighbour in the list (the next one, else the previous).
  if (current && !ids.has(current) && !firstState) {
    const i = listOrder.indexOf(current);
    const after = listOrder.slice(i + 1).find((id) => ids.has(id));
    const before = listOrder.slice(0, Math.max(i, 0)).reverse().find((id) => ids.has(id));
    current = null;
    const next = i < 0 ? null : after || before;
    if (next) select(next);
  }
  if (firstState) {
    firstState = false;
    if (current && ids.has(current)) select(current);
    else { current = null; restorePanel(); }
  } else {
    for (const id of Object.keys(panels)) if (id && !ids.has(id)) { delete panels[id]; pvHist.delete(id); }
    localStorageSet('panels', JSON.stringify(panels));
  }
  render();
  remindTodos();
  listOrder = ordered().flat().map((x) => x.id);
}

/** Claude session that needs the user and has waited longest (excluding `except`). */
function nextPending(except) {
  return state.sessions
    .filter((s) => s.kind === 'claude' && s.id !== except
      && (s.status === 'waiting' || (s.status === 'idle' && unseen.has(s.id))))
    .sort((a, b) => a.since - b.since)[0];
}

{
  const box = $('#auto-next');
  box.checked = localStorageGet('autoNext') === '1';
  box.onchange = () => { localStorageSet('autoNext', box.checked ? '1' : '0'); focusSession(); };
}

const WAITING = {
  permission: 'needs your permission',
  question: 'has a question for you',
  plan: 'wants you to approve a plan',
};

function attention(s, what, away) {
  if (!away) return;
  unseen.add(s.id);
  notify(`${s.name}: ${what}`, { body: cleanTitle(s) || s.cwd, tag: s.id, data: { id: s.id } }, () => select(s.id));
}

/** Desktop notification. `data` tells the service worker where a click goes; `onclick` is for when there is none. */
async function notify(title, opts, onclick) {
  if (!('Notification' in window) || Notification.permission !== 'granted') return;
  opts = { renotify: true, icon: '/static/icon-192.png', ...opts };
  // Via the service worker when available: works in the installed app and routes clicks.
  const reg = await navigator.serviceWorker?.getRegistration().catch(() => null);
  if (reg) { reg.showNotification(title, opts); return; }
  const n = new Notification(title, opts);
  n.onclick = () => { window.focus(); onclick(); n.close(); };
}

// ------------------------------------------------------------ sidebar

function cleanTitle(s) {
  const t = (s.title || '').replace(/^[^\p{L}\p{N}]+/u, '').trim();
  if (!t || t === hubInfo(s.hub).host || /^claude code$/i.test(t) || t === s.command) return '';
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
  const shells = state.sessions.filter((s) => s.kind !== 'claude' && !s.parent);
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
  renderFoundryNav();
  showComposer();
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
    if (s.status === 'waiting') badge = el('span', { class: 'badge waiting' }, s.reason === 'question' ? 'question' : s.reason === 'plan' ? 'plan' : 'needs you');
    else if (s.kind === 'claude' && s.status === 'idle' && unseen.has(s.id)) badge = el('span', { class: 'badge idle' }, 'done');
    const item = el('div', {
      class: `item${s.id === current && !page ? ' active' : ''}${unseen.has(s.id) ? ' unseen' : ''}`,
      title: `${s.name}\n${s.cwd}${title ? '\n' + title : ''}\nstatus: ${s.status}`,
      onclick: () => select(s.id),
    },
      el('span', { class: `dot ${s.kind} ${s.status}` }),
      el('div', { class: 'txt' },
        el('div', { class: 'name', ondblclick: (e) => { e.stopPropagation(); rename(s); } }, s.hub ? el('span', { class: 'hubtag', title: `On ${s.hub}` }, s.hub) : null,
          s.foundry ? el('span', { class: 'hubtag foundry', title: 'Runs via claude-foundry (Azure AI Foundry)' }, 'foundry') : null, s.name,
          s.id !== current && shown(s.id).length ? el('span', { class: 'clip', title: 'Files shown in this session' }, ` 📎${shown(s.id).length}`) : '',
          ...(s.id !== current ? linkCounts(s.links) : []),
          s.id !== current && pendingCopy(s.id) ? el('span', { class: 'clip copy-wait', title: 'Text to copy is waiting: switch to this session to see it' }, ' ⧉') : ''),
        el('div', { class: 'sub' }, sub)),
      el('div', { class: 'meta' },
        badge || el('span', { class: 'age' }, s.kind === 'claude' ? age(s.since) : ''),
        n <= 9 ? el('span', { class: 'key' }, `Alt+${n}`) : null),
      s.kind === 'claude' ? el('button', {
        class: `icon sh${companion(s.id) ? ' has' : ''}`,
        title: `Shell for this session (Ctrl+\`)${companion(s.id) ? ': open' : ''}`,
        onclick: (e) => { e.stopPropagation(); if (s.id !== current) select(s.id); toggleShell(); },
      }, '>_') : null,
      el('button', { class: 'icon x', title: 'Close session (ends the process)', onclick: (e) => { e.stopPropagation(); kill(s); } }, '×'),
    );
    list.append(item);
    if (s.id === current && shown(s.id).length) list.append(shownList(s.id));
    if (s.id === current && s.links?.length) list.append(linkList(s.links));
    if (s.id === current && copies(s.id).length) list.append(copyList(s.id));
  };
  if (claude.length) { list.append(el('div', { class: 'group' }, 'Claude')); claude.forEach(row); }
  if (shells.length) { list.append(el('div', { class: 'group' }, 'Shells')); shells.forEach(row); }
  for (const h of (state.hubs || []).filter((x) => !x.online)) {
    list.append(el('div', { class: 'hub-off', title: 'Its sessions show again when it reconnects' }, `${h.name} offline`));
  }

  const ended = $('#ended');
  ended.replaceChildren();
  $('#ended-count').textContent = state.ended.length ? `(${state.ended.length})` : '';
  $('#ended-box').hidden = state.ended.length === 0;
  for (const e of state.ended) {
    const title = (e.title || '').replace(/^[^\p{L}\p{N}]+/u, '');
    ended.append(el('div', { class: 'item', title: `${e.cwd}\n${e.claude_sid}` },
      el('div', { class: 'txt' },
        el('div', { class: 'name' }, e.hub ? el('span', { class: 'hubtag' }, e.hub) : null, e.name),
        el('div', { class: 'sub' }, `${title ? title + ' · ' : ''}${e.cwd} · ${age(e.ended)}`)),
      el('button', { title: 'claude --resume in a new hub session', onclick: () => resume(e) }, 'Resume'),
      el('button', { class: 'icon', title: 'Forget', onclick: () => forget(e) }, '×'),
    ));
  }

  const waiting = state.sessions.filter((s) => s.status === 'waiting').length + unseen.size;
  if (waiting) navigator.setAppBadge?.(waiting).catch(() => {});
  else navigator.clearAppBadge?.().catch(() => {});
  document.title = `${waiting ? `(${waiting}) ` : ''}${current ? (state.sessions.find((s) => s.id === current)?.name + ' · ') : ''}${state.host || 'hub'}`;
  $('#empty').hidden = !!current || !!page;
  $('#prs-nav').classList.toggle('active', page === 'prs');
  $('#issues-nav').classList.toggle('active', page === 'issues');
  $('#files-nav').classList.toggle('active', page === 'files');
  $('#ports-nav').classList.toggle('active', page === 'ports');
  renderTodos();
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
  term.textarea.addEventListener('focus', () => { lastFocused = t; });
  if (TOUCH) term.textarea.readOnly = true; // keyboard only via the compose bar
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
    // The size may have changed while connecting (e.g. the session's side panel opening right
    // after), and resizes are only sent on an open socket.
    ws.send(JSON.stringify({ cols: t.term.cols, rows: t.term.rows }));
    if (t.id === current) $('#overlay').hidden = true;
  };
  ws.onmessage = (e) => t.term.write(new Uint8Array(e.data), () => { if (t.id === current) readModeSoon(); });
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
  closePage();
  current = id;
  localStorageSet('current', id);
  history.replaceState(null, '', '#' + encodeURIComponent(id));
  unseen.delete(id);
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
  peek = false;
  cameFromTerminal = false;
  showComposer();
  layout();
  if (panelFor !== id) restorePanel();
  $('#overlay').hidden = !t.ws || t.ws.readyState === 1 || t.ws.readyState === 0;
  if (window.matchMedia('(max-width: 760px)').matches) document.body.classList.add('side-hidden');
  focusSession();
  render();
  pollChat();
  showPendingCopy();
}

new ResizeObserver(() => {
  for (const t of terms.values()) if (t.el.classList.contains('shown')) safeFit(t);
}).observe($('#terms'));

// ------------------------------------------------------------ companion shell

// Claude session ids whose shell drawer is open.
const drawerOpen = new Set(JSON.parse(localStorageGet('drawers') || '[]'));
const saveDrawers = () => localStorageSet('drawers', JSON.stringify([...drawerOpen]));

function companion(id) {
  return state.sessions.find((s) => s.parent === id);
}

/** Show the current session's terminal, plus its shell drawer when open. */
function layout() {
  const sh = current && drawerOpen.has(current) ? companion(current) : null;
  for (const t of terms.values()) {
    const shown = t.id === current || t.id === sh?.id;
    const was = t.el.classList.contains('shown');
    t.el.classList.toggle('shown', shown);
    t.el.classList.toggle('top', t.id === current && !!sh);
    t.el.classList.toggle('drawer', t.id === sh?.id);
    if (shown && !was) requestAnimationFrame(() => safeFit(t));
  }
  if (sh && !terms.has(sh.id)) {
    const t = makeTerm(sh.id);
    t.el.classList.add('shown', 'drawer');
    connectTerm(t);
    requestAnimationFrame(() => safeFit(t));
  }
  $('#drawer-grip').hidden = !sh;
  const t = terms.get(current);
  if (t) requestAnimationFrame(() => safeFit(t));
}

/** Ctrl+`: open the shell (creating it in the session's directory), focus it, or close it. */
async function toggleShell() {
  const s = state.sessions.find((x) => x.id === current);
  if (!s || s.kind !== 'claude') { toast('Open a Claude session first'); return; }
  let sh = companion(s.id);
  const shTerm = sh && terms.get(sh.id);
  if (drawerOpen.has(s.id) && sh) {
    if (shTerm && shTerm.el.contains(document.activeElement)) {
      drawerOpen.delete(s.id);
      saveDrawers();
      layout();
      focusSession();
    } else {
      shTerm?.term.focus();
    }
    return;
  }
  if (!sh) {
    try {
      const hub = hubOf(s.id);
      const { id } = await api('POST', '/api/sessions', { kind: 'shell', cwd: s.cwd, name: `${s.name} shell`, parent: rawId(s.id) }, hub);
      await waitFor(hubId(id, hub));
      sh = companion(s.id);
    } catch (err) { toast(`Shell failed: ${err.message}`, true); return; }
  }
  drawerOpen.add(s.id);
  saveDrawers();
  layout();
  render();
  setTimeout(() => terms.get(sh.id)?.term.focus(), 50);
}

// Drag the drawer's top edge to resize.
{
  const saved = localStorageGet('drawerH');
  if (saved) document.documentElement.style.setProperty('--drawer-h', saved);
  $('#drawer-grip').addEventListener('pointerdown', (e) => {
    e.preventDefault();
    document.body.classList.add('resizing');
    const box = $('#terms').getBoundingClientRect();
    const move = (ev) => {
      const h = Math.max(80, Math.min(box.height - 120, box.bottom - ev.clientY));
      document.documentElement.style.setProperty('--drawer-h', h + 'px');
    };
    const up = () => {
      document.body.classList.remove('resizing');
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      localStorageSet('drawerH', getComputedStyle(document.documentElement).getPropertyValue('--drawer-h'));
      for (const t of terms.values()) if (t.el.classList.contains('shown')) safeFit(t);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  });
}

window.addEventListener('focus', () => {
  if (!current) return;
  unseen.delete(current);
  render();
  // A full-screen page keeps the keys; the terminal under it is hidden.
  if (!page && !document.activeElement?.closest('.term, #composer')) focusSession();
});
document.addEventListener('visibilitychange', () => {
  if (!document.hidden && current) { unseen.delete(current); render(); }
});

// ------------------------------------------------------------ keys

const SHORTCUTS = [
  ['Sessions', [
    ['Alt+1 … 9', 'Switch to session 1–9'],
    ['Alt+↑ / ↓', 'Previous / next session'],
    ['Alt+J', 'Jump to the session that has waited longest for you'],
    ['Alt+A', 'Toggle Auto-next (jump on after you answer)'],
    ['Alt+Enter', 'New Claude session right away (current folder)'],
    ['Alt+Backspace', 'Close current session (asks unless Claude is idle)'],
    ['Alt+N', 'New Claude session…'],
    ['Alt+T', 'New shell'],
    ['Ctrl+`', 'Session shell: open → focus → close'],
    ['Double-click name', 'Rename session'],
  ]],
  ['Panels', [
    ['Alt+F', 'Toggle the Files page'],
    ['Alt+P', 'Toggle your open pull requests'],
    ['Alt+I', 'Toggle your Azure DevOps work items'],
    ['Alt+D', 'Toggle your TODOs'],
    ['Alt+C / Alt+R / Alt+→', 'PR / work item / TODO page: Claude, Review (TODO: Resolve), linked session for the selected row'],
    ['Alt+O', 'Toggle the Ports page'],
    ['Alt+V', 'Paste big text as a file: the session gets only its path'],
    ['Alt+C', 'New file in the editor (a draft until Ctrl+S saves it somewhere)'],
    ['Ctrl+S', 'Editor: save (JSON is formatted first)'],
    ['Alt+E / Esc', 'Edit the file shown (Files page or side panel; Enter on a Files page text file too) / Files page: back to its preview (unsaved edits are kept)'],
    ['Alt+Y', 'Switch the Claude session to Foundry (founder token) and back; resumes the conversation'],
    ['Alt+←', 'Close the side panel'],
    ['Esc', 'Close preview (when focused) or page'],
    ['↑ ↓ Enter Backspace', 'Files page: move (previews on the right), open folder or edit file, parent folder (also ← →, Home/End, PgUp/PgDn)'],
    ['↑ ↓ Enter C R →', 'PR / work item pages: move, open in browser, new Claude session, Review (PRs), go to its session (also Home/End, PgUp/PgDn)'],
    ['↑ ↓ Enter Space C R → Del', 'TODO page: move, edit, mark done, chat, resolve, go to its session, delete'],
    ['F1 / Alt+?', 'This list'],
  ]],
  ['Prompt box (Claude sessions)', [
    ['Enter / Shift+Enter', 'Send / newline'],
    ['Alt+K', 'Switch between the prompt box and the terminal'],
    ['Alt+Shift+K', 'Hide or show the prompt box'],
    ['Alt+L', 'Chat view or terminal view'],
    ['PgUp / PgDn', 'Scroll the chat'],
    ['Tab / →', 'Use the suggested prompt (grey text in the empty box)'],
    ['Shift+Tab', 'Next permission mode'],
    ['Esc', 'Stop Claude while it is working'],
    ['↑ ↓', 'Earlier prompts sent from the box (when it is empty)'],
    ['/ or !', 'As first character: continue in the terminal, which has the command menu'],
    ['Ctrl+Enter', 'Send even though Claude is waiting for an answer in the terminal'],
  ]],
  ['Terminal', [
    ['Shift+Enter', 'Newline in Claude\'s prompt'],
    ['Ctrl+V', 'Paste (images/files are uploaded)'],
    ['Ctrl+C', 'Copy when text is selected, else interrupt'],
    ['Ctrl+= / Ctrl+- / Ctrl+0', 'Font size bigger / smaller / reset'],
    ['Shift+drag', 'Browser\'s own text selection'],
    ['Drop a file', 'Upload it and paste its path'],
  ]],
];

function showKeys() {
  const d = $('#keys');
  if (d.open) { d.close(); return; }
  $('#keys-list').replaceChildren(...SHORTCUTS.map(([group, rows]) => el('section', {},
    el('h4', {}, group),
    ...rows.map(([k, what]) => el('div', { class: 'krow' },
      el('span', { class: 'kk' }, ...k.split(' / ').flatMap((part, i) => [i ? ' / ' : null, el('kbd', {}, part)])),
      el('span', {}, what))))));
  d.showModal();
}
$('#keys-btn').onclick = showKeys;
$('#update-btn').onclick = hardReload;
$('#reload-btn').onclick = hardReload;
$('#keys').addEventListener('close', () => focusSession());

// `claude-hub copy` from a session you are not looking at waits until you switch to it.
// copySeen: session id -> time of its newest copy popup already shown (survives reloads).
const copySeen = JSON.parse(localStorageGet('copySeen') || '{}');

function copies(id) {
  return [...(state.copies?.[id] || [])].reverse();
}

function markCopySeen(id, at) {
  if (!id || (copySeen[id] || 0) >= at) return;
  copySeen[id] = at;
  saveCopySeen();
}

function saveCopySeen() {
  if (state.sessions) for (const k of Object.keys(copySeen)) if (!state.sessions.some((s) => s.id === k)) delete copySeen[k];
  localStorageSet('copySeen', JSON.stringify(copySeen));
}

/** First state in this browser: copy popups from before it count as seen, so they do not pop up. */
function initCopySeen() {
  if (localStorageGet('copySeen') !== null) return;
  for (const [id, list] of Object.entries(state.copies || {})) copySeen[id] = list[list.length - 1]?.at || 0;
  saveCopySeen();
}

/** Newest copy popup of session `id` not shown yet, if any. */
function pendingCopy(id) {
  const c = copies(id)[0];
  return c && c.at > (copySeen[id] || 0) ? c : null;
}

/** A copy popup arrived: show it when it comes from the current session, else let it wait. */
function onCopy({ text, session, at }) {
  if (!session || session === current) {
    showCopy(text, session);
    markCopySeen(session, at);
  }
  render();
}

/** Show the copy popup waiting for the current session, if any. */
function showPendingCopy() {
  const c = pendingCopy(current);
  if (!c || $('#copy').open) return;
  showCopy(c.text, current);
  markCopySeen(current, c.at);
}

// ------------------------------------------------------------ paste as file

/** Big text goes into a file under uploads; only its path is typed into the session. */
function pasteAsFile() {
  if (!terms.get(current)) { toast('Open a session first', true); return; }
  const d = $('#paste');
  if (d.open) return;
  $('#paste-text').value = '';
  pasteSize();
  d.returnValue = '';
  d.showModal();
  $('#paste-text').focus();
}

function pasteSize() {
  const v = $('#paste-text').value;
  $('#paste-size').textContent = v ? `${v.split('\n').length} lines · ${v.length.toLocaleString()} chars` : '';
}
$('#paste-text').addEventListener('input', pasteSize);
$('#paste-text').addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); $('#paste').close('ok'); }
});
$('#paste').addEventListener('close', () => {
  const v = $('#paste-text').value;
  $('#paste-text').value = '';
  if ($('#paste').returnValue === 'ok' && v) uploadFiles([new File([v], 'paste.txt', { type: 'text/plain' })]);
  else focusSession();
});
$('#paste-nav').onclick = pasteAsFile;

// ------------------------------------------------------------ foundry

/** Local Claude session the Foundry switch acts on (peers have no claude-foundry). */
function foundryTarget() {
  const s = state.sessions.find((x) => x.id === current);
  return s && s.kind === 'claude' && !s.hub && s.claude_sid ? s : null;
}

function renderFoundryNav() {
  const s = foundryTarget();
  $('#foundry-nav').hidden = !s;
  if (s) $('#foundry-label').textContent = s.foundry ? 'Switch to Anthropic' : 'Switch to Foundry';
}

/** Restarts the current conversation (claude --resume) under the other account. */
async function switchFoundry() {
  const s = foundryTarget();
  if (!s) { toast('Open a Claude session first', true); return; }
  const to = s.foundry ? 'the normal account' : 'Foundry';
  if (s.status !== 'idle') {
    const ok = await ask({ title: `Switch to ${to}?`, text: 'Claude is not idle: restarting interrupts what it is doing. The conversation is resumed.', ok: 'Switch', danger: true });
    if (!ok) return;
  }
  try {
    await api('POST', `/api/sessions/${s.id}/foundry`, { foundry: !s.foundry });
    toast(`Resuming on ${to}`);
  } catch (err) { toast(err.message, true); }
}
$('#foundry-nav').onclick = switchFoundry;

/** `claude-hub copy`: put the text straight on the clipboard; the popup is the fallback
 * (browsers refuse while the window is unfocused, and on plain http). */
async function showCopy(text, sid) {
  if (document.hasFocus() && navigator.clipboard && !$('#copy').open) {
    try {
      await navigator.clipboard.writeText(text);
      const line = text.trim().split('\n')[0];
      toastAction(`Copied: ${line.length > 60 ? line.slice(0, 60) + '…' : line}`, 'Show', () => copyDialog(text, sid), 5000);
      return;
    } catch { /* fall back to the popup */ }
  }
  copyDialog(text, sid);
}

/** The copy popup: the text with a Copy button (Esc or Copy closes it). */
function copyDialog(text, sid) {
  const name = state.sessions?.find((s) => s.id === sid)?.name;
  $('#copy-title').textContent = name ? `Copy from ${name}` : 'Copy';
  $('#copy-text').textContent = text;
  const d = $('#copy');
  if (!d.open) d.showModal();
  $('#copy-btn').focus();
}
$('#copy-btn').onclick = async () => {
  try {
    await navigator.clipboard.writeText($('#copy-text').textContent);
    $('#copy').close();
    toast('Copied');
  } catch (e) { toast(`Copy failed: ${e.message}`, true); }
};
$('#copy').addEventListener('close', () => focusSession());

function globalShortcut(e) {
  if (e.type === 'keydown' && e.code === 'F1' && !e.ctrlKey && !e.altKey) { showKeys(); return true; }
  if (e.type !== 'keydown' || !e.altKey || e.ctrlKey || e.metaKey) return false;
  if (e.shiftKey && e.code === 'Slash') { showKeys(); return true; }
  const m = /^Digit([1-9])$/.exec(e.code);
  if (m && !e.shiftKey) {
    const all = ordered().flat();
    const s = all[Number(m[1]) - 1];
    if (s) select(s.id);
    return true;
  }
  if (!e.shiftKey && e.code === 'Enter') { quickClaude(); return true; }
  // Alt+Left closes the right-side panel; with nothing open the key goes on to the terminal (word left).
  if (!e.shiftKey && e.code === 'ArrowLeft' && !$('#preview').hidden) { closePreview(); return true; }
  if (!e.shiftKey && e.code === 'Backspace') {
    const s = state.sessions.find((x) => x.id === current);
    if (s) kill(s);
    return true;
  }
  if (e.code === 'KeyN') { openDialog('claude'); return true; }
  if (e.code === 'KeyT') { openDialog('shell'); return true; }
  if (e.code === 'KeyF') { toggleFiles(); return true; }
  if (e.code === 'KeyP') { togglePrs(); return true; }
  if (e.code === 'KeyI') { toggleIssues(); return true; }
  if (e.code === 'KeyD') { toggleTodos(); return true; }
  if (e.code === 'KeyO') { togglePorts(); return true; }
  if (e.code === 'KeyV') { pasteAsFile(); return true; }
  if (e.code === 'KeyC' && !['prs', 'issues', 'todos'].includes(page)) { newFile(); return true; }
  if (e.code === 'KeyL') { toggleChat(); return true; }
  if (e.code === 'KeyK') { toggleComposer(e.shiftKey); return true; }
  if (e.code === 'KeyY') { switchFoundry(); return true; }
  if (e.code === 'KeyE') { toggleEdit(); return true; }
  if (e.code === 'KeyJ') {
    const next = nextPending(current);
    if (next) select(next.id); else toast('Nothing waiting for you');
    return true;
  }
  if (e.code === 'KeyA') {
    const box = $('#auto-next');
    box.checked = !box.checked;
    box.onchange();
    toast(`Auto-next ${box.checked ? 'on' : 'off'}`);
    return true;
  }
  if (e.code === 'ArrowUp' || e.code === 'ArrowDown') {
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
  if (e.type === 'keydown' && e.ctrlKey && !e.altKey && e.code === 'Backquote') { e.preventDefault(); toggleShell(); return false; }
  if (e.type !== 'keydown') return true;
  t.typedAt = Date.now();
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
  // Already handled by the terminal's key handler (the event still bubbles up here).
  if (e.defaultPrevented) return;
  if (e.ctrlKey && !e.altKey && e.code === 'Backquote' && !e.target.closest?.('.term')) { e.preventDefault(); toggleShell(); return; }
  if (globalShortcut(e)) e.preventDefault();
});

// ------------------------------------------------------------ actions

async function api(method, path, body, hub) {
  const r = await fetch(onHub(path, hub), {
    method,
    headers: body ? { 'Content-Type': 'application/json' } : {},
    body: body ? JSON.stringify(body) : undefined,
  });
  if (!r.ok) throw new Error((await r.text()) || r.statusText);
  return r.status === 204 ? null : r.json();
}

async function create(body, hub) {
  const { id } = await api('POST', '/api/sessions', body, hub);
  await waitFor(hubId(id, hub));
  select(hubId(id, hub));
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

// In-app replacement for prompt/confirm/alert. Resolves to the input value (or true
// without an input) on OK, null on cancel. `value` set => text input; `ok: null` => no Cancel.
function ask({ title, text = '', value, ok = 'OK', danger = false }) {
  const d = $('#ask');
  const input = $('#ask-input');
  $('#ask-title').textContent = title;
  $('#ask-text').textContent = text;
  $('#ask-text').hidden = !text;
  input.hidden = value === undefined;
  input.value = value ?? '';
  $('#ask-ok').textContent = ok ?? 'OK';
  $('#ask-ok').classList.toggle('danger', danger);
  $('#ask-cancel').hidden = ok === null;
  d.returnValue = '';
  d.showModal();
  if (value !== undefined) input.select(); else $('#ask-ok').focus();
  return new Promise((resolve) => d.addEventListener('close', () => {
    focusSession();
    resolve(d.returnValue === 'ok' ? (value !== undefined ? input.value : true) : null);
  }, { once: true }));
}

async function rename(s) {
  const name = await ask({ title: 'Rename session', value: s.name, ok: 'Rename' });
  if (name && name.trim() && name !== s.name) await api('POST', `/api/sessions/${s.id}/rename`, { name });
}

async function kill(s) {
  // Idle (green) Claude sessions have nothing in flight and can be resumed from Ended: no confirmation.
  const idle = s.kind === 'claude' && s.status === 'idle';
  if (!idle) {
    const what = s.kind === 'claude' ? 'Claude session' : 'shell';
    const text = `This ends the process${s.kind === 'claude' ? ' (it can be resumed later from Ended)' : ''}.`;
    if (!await ask({ title: `Close ${what} "${s.name}"?`, text, ok: 'Close', danger: true })) return;
  }
  await api('DELETE', `/api/sessions/${s.id}`);
}

async function resume(e) {
  try { await create({ kind: 'claude', cwd: e.cwd, name: e.name, resume: e.claude_sid }, e.hub); }
  catch (err) { toast(err.message, true); }
}

async function forget(e) {
  await api('DELETE', `/api/ended/${encodeURIComponent(e.claude_sid)}`, undefined, e.hub);
}

// ------------------------------------------------------------ new-session dialog

const dlg = $('#dlg');
let convTimer = null;

// The cwd the new-session dialog would suggest on hub `hub`: the current session's when it is
// on that hub, else the last used there.
function defaultCwd(hub = hubOf(current)) {
  const cur = state.sessions.find((s) => s.id === current && hubOf(s.id) === hub);
  // Claude Code never remembers trust for ~ itself, so default to a trusted subfolder.
  const prev = cur?.cwd || localStorageGet(hub ? `lastCwd.${hub}` : 'lastCwd');
  return !prev || prev === '~' ? (hubInfo(hub).default_cwd || '~/hub') : prev;
}

async function quickClaude() {
  const hub = hubOf(current);
  try { await create({ kind: 'claude', cwd: defaultCwd(hub), name: '' }, hub); }
  catch (err) { toast(err.message, true); }
}

/** Hub picked in the new-session dialog. */
const FOUNDRY = '@foundry';
function dlgHub() { const v = $('#f-hub').value; return v === FOUNDRY ? '' : v; }
/** "<host> (foundry)" machine: this hub, Claude via claude-foundry. */
function dlgFoundry() { return $('#f-hub').value === FOUNDRY; }

/** Hub choices in the new-session dialog; this hub also as "(foundry)". */
function hubChoices(selected) {
  const online = (state.hubs || []).filter((h) => h.online);
  $('#f-hub').replaceChildren(
    el('option', { value: '' }, state.host || 'this hub'),
    el('option', { value: FOUNDRY }, `${state.host || 'this hub'} (foundry)`),
    ...online.map((h) => el('option', { value: h.name }, h.host && h.host !== h.name ? `${h.name} (${h.host})` : h.name)));
  $('#f-hub').value = selected === FOUNDRY || online.some((h) => h.name === selected) ? selected : '';
}

async function loadDirs() {
  const hub = dlgHub();
  try {
    const dirs = await api('GET', '/api/dirs', undefined, hub);
    if (dlgHub() === hub) $('#dirs').replaceChildren(...dirs.map((d) => el('option', { value: d })));
  } catch { }
}

async function openDialog(kind) {
  dlg.querySelector(`input[name=kind][value=${kind}]`).checked = true;
  dlg.classList.toggle('shell', kind === 'shell');
  hubChoices(state.sessions.find((x) => x.id === current)?.foundry ? FOUNDRY : hubOf(current));
  $('#f-cwd').value = defaultCwd(dlgHub());
  $('#f-name').value = '';
  $('#dlg-err').textContent = '';
  dlg.showModal();
  $('#f-cwd').select();
  loadConversations();
  loadDirs();
}

$('#f-hub').addEventListener('change', () => {
  $('#f-cwd').value = defaultCwd(dlgHub());
  $('#dirs').replaceChildren();
  loadConversations();
  loadDirs();
});

async function loadConversations() {
  const sel = $('#f-conv');
  const base = [el('option', { value: '' }, 'New conversation'), el('option', { value: '@continue' }, 'Continue most recent')];
  sel.replaceChildren(...base);
  const cwd = $('#f-cwd').value.trim();
  if (!cwd) return;
  try {
    const hub = dlgHub();
    const list = await api('GET', `/api/history?cwd=${encodeURIComponent(cwd)}`, undefined, hub);
    if ($('#f-cwd').value.trim() !== cwd || dlgHub() !== hub) return;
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
  const hub = dlgHub();
  const cwd = $('#f-cwd').value.trim() || hubInfo(hub).default_cwd || '~/hub';
  const conv = $('#f-conv').value;
  const body = { kind, cwd, name: $('#f-name').value.trim() };
  if (kind === 'claude' && dlgFoundry()) body.foundry = true;
  if (kind === 'claude' && conv === '@continue') body.cont = true;
  else if (kind === 'claude' && conv) body.resume = conv;
  $('#dlg-ok').disabled = true;
  try {
    await create(body, hub);
    localStorageSet(hub ? `lastCwd.${hub}` : 'lastCwd', cwd);
    dlg.close();
  } catch (err) {
    $('#dlg-err').textContent = err.message;
  } finally {
    $('#dlg-ok').disabled = false;
  }
});
dlg.addEventListener('close', () => focusSession());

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
if ('serviceWorker' in navigator) {
  navigator.serviceWorker.register('/sw.js').catch(() => {});
  navigator.serviceWorker.addEventListener('message', (e) => { if (e.data?.select) select(e.data.select); if (e.data?.todo) goTodo(e.data.todo); });
}
{
  const files = new URLSearchParams(location.search).get('files');
  if (files) { history.replaceState(null, '', '/' + location.hash); setTimeout(() => showFiles(files), 300); }
}
{
  const todo = new URLSearchParams(location.search).get('todo');
  if (todo) { history.replaceState(null, '', '/' + location.hash); setTimeout(() => goTodo(todo), 300); }
}
if (location.hash === '#new') setTimeout(() => openDialog('claude'), 300);

// ------------------------------------------------------------ files: preview, links, upload

const IMAGE = 'png|jpe?g|gif|webp|svg|bmp|avif|ico';
const VIDEO = 'mp4|webm|mov';
const AUDIO = 'mp3|wav|ogg|oga|m4a|flac';
const DOC = 'md|markdown|mdx|txt|log|json|jsonl|csv|tsv|ya?ml|toml|xml|ini|conf|cfg|env|rs|py|ts|tsx|js|mjs|sh|fish|ps1|cs|go|sql|kql|diff|patch';
const PREVIEWABLE = `${IMAGE}|pdf|html?|${VIDEO}|${AUDIO}|${DOC}`;
// Windows drive paths (C:\x\y.png, C:/x/y.png) first, then Unix-style and relative paths
// (relative ones may use \ too).
const FILE_RE = new RegExp(String.raw`[a-z]:[\\/](?:[\w.@%+~-]+[\\/])*[\w.@%+~-]+\.(?:${PREVIEWABLE})\b|(?:~|\.{1,2})?(?:/[\w.@%+~-]+)+\.(?:${PREVIEWABLE})\b|[\w.@%+-]+(?:[\\/][\w.@%+~-]+)*\.(?:${PREVIEWABLE})\b`, 'gi');

/** Paths with `/` separators (the server accepts both; names are split on `/`). */
function slashes(path, hub = '') {
  return hubInfo(hub).platform === 'windows' ? path.replace(/\\/g, '/') : path;
}

// The side panel is per session: what is open (persisted across reloads) and the preview history.
// A session's files are on its hub (hubOf(session id)).
const panels = JSON.parse(localStorageGet('panels') || '{}'); // session id -> {mode, path, cwd, dir}
const pvHist = new Map(); // session id -> {list, index}
let panelFor; // session whose panel is on screen

function pvh(id = current || '') {
  if (!pvHist.has(id)) pvHist.set(id, { list: [], index: -1 });
  return pvHist.get(id);
}

function savePanel(p, id = current || '') {
  if (p) panels[id] = { ...panels[id], ...p };
  else if (panels[id]) panels[id] = { dir: panels[id].dir };
  localStorageSet('panels', JSON.stringify(panels));
}

/** Show the current session's panel as it was left (or hide it). */
function restorePanel() {
  panelFor = current;
  const p = panels[current || ''];
  const h = pvh();
  if (p?.mode === 'view') {
    if (!h.list.length) pushPreview(h, p.path, p.cwd, hubOf(current), !!p.edit);
    showPreview();
  } else if (p?.mode === 'list') showShown();
  else hidePanel();
}

/** `claude-hub open` from session `sid` (on hub `hub`): show it if that session is on screen, else keep it for later. */
function openFor(sid, path, dir, hub = '', edit = false) {
  if (sid && sid !== current) {
    if (dir) savePanel({ dir: path }, sid); // the Files page opens there next time
    else { pushPreview(pvh(sid), path, undefined, hubOf(sid), edit); savePanel({ mode: 'view', path, cwd: undefined, edit }, sid); }
    return;
  }
  // Without a session (run outside the hub's sessions): only when it is from the current session's hub.
  if (!sid && hub !== hubOf(current)) return;
  if (dir) showFiles(path); else preview(path, undefined, edit);
}

function pushPreview(h, path, cwd, hub, edit = false) {
  const url = fileUrl(path, cwd, 'file', hub);
  const existing = h.list.findIndex((x) => x.url === url);
  if (existing >= 0) h.list.splice(existing, 1);
  h.list.push({ path, url, cwd, hub, edit });
  if (h.list.length > 50) h.list.shift();
  h.index = h.list.length - 1;
}

function sessionCwd(id) {
  return state.sessions.find((s) => s.id === id)?.cwd || '~';
}

function fileUrl(path, cwd, api = 'file', hub = '') {
  const q = new URLSearchParams({ path });
  if (cwd) q.set('cwd', cwd);
  if (hub) q.set('hub', hub);
  return `/api/${api}?${q}`;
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
          activate: (ev, txt) => preview(slashes(txt, hubOf(t.id)), sessionCwd(t.id)),
        });
      }
      callback(links.length ? links : undefined);
    },
  };
}

function preview(path, cwd, edit = false) {
  pushPreview(pvh(), path, cwd, hubOf(current), edit);
  showPreview();
}

function showPreview() {
  const { list, index } = pvh();
  const h = list[index];
  if (!h) return;
  setPanel();
  const edit = !!h.edit && canEdit(h.path);
  savePanel({ mode: 'view', path: h.path, cwd: h.cwd, edit });
  $('#pv-name').textContent = h.path.split('/').pop();
  $('#pv-name').title = h.path;
  $('#pv-pos').textContent = `${index + 1}/${list.length}`;
  $('#pv-edit').hidden = !canEdit(h.path);
  $('#pv-edit').classList.toggle('on', edit);
  $('#pv-edit').textContent = edit ? 'View' : 'Edit';
  $('#pv-tab').href = showFile($('#pv-body'), h.path, h.cwd, h.hub, edit);
  fitCurrent();
  render();
}

/** Render file `path` (on hub `hub`) into `body`; returns the URL for opening it in a new tab. */
function showFile(body, path, cwd, hub = '', edit = false) {
  closeEditor(body);
  body._edToken = null;
  if (edit) { openEditor(body, path, cwd, hub); return `${fileUrl(path, cwd, 'view', hub)}&t=${Date.now()}`; }
  const src = `${fileUrl(path, cwd, 'file', hub)}&t=${Date.now()}`;
  const ext = (path.split('.').pop() || '').toLowerCase();
  const is = (group) => new RegExp(`^(${group})$`).test(ext);
  let node;
  let tab = src;
  if (is(IMAGE)) {
    node = el('img', { src, alt: path, onclick: (e) => e.target.classList.toggle('full') });
    node.onerror = () => body.replaceChildren(el('div', { class: 'msg' }, `Cannot load ${path}`));
  } else if (is(VIDEO)) {
    node = el('video', { src, controls: '' });
  } else if (is(AUDIO)) {
    node = el('audio', { src, controls: '' });
  } else if (ext === 'pdf') {
    node = el('iframe', { src });
  } else if (/^html?$/.test(ext)) {
    node = el('iframe', { src, sandbox: 'allow-scripts allow-popups' });
  } else {
    // Markdown, text, code, data (and anything else): rendered server-side, no scripts.
    tab = `${fileUrl(path, cwd, 'view', hub)}&t=${Date.now()}`;
    node = el('iframe', { src: tab, class: 'doc', sandbox: 'allow-same-origin allow-popups allow-popups-to-escape-sandbox' });
  }
  body.replaceChildren(node);
  return tab;
}

function closePreview() {
  savePanel(null);
  hidePanel();
  focusSession();
}

function hidePanel() {
  if ($('#preview').hidden) return;
  $('#preview').hidden = true;
  closeEditor($('#pv-body'));
  $('#pv-body').replaceChildren();
  fitCurrent();
  render();
}

/** Show the side panel (file preview). */
function setPanel() {
  const wasHidden = $('#preview').hidden;
  $('#pv-list').classList.remove('on');
  $('#preview').hidden = false;
  if (wasHidden) fitCurrent();
}

/** Files Claude showed in session `id` (`claude-hub open`), newest first. */
function shown(id) {
  return [...(state.shown?.[id] || [])].reverse();
}

const SHOWN_MAX = 8;

/** The current session's shown files, listed under it in the sidebar. */
function shownList(id) {
  const items = shown(id);
  const open = !$('#preview').hidden && !$('#pv-view').hidden && !$('#pv-list').classList.contains('on') ? pvh().list[pvh().index]?.path : null;
  const box = el('div', { class: 'shown-side' }, ...items.slice(0, SHOWN_MAX).map((it) => el('div', {
    class: `sf${it.path === open ? ' on' : ''}`,
    title: `${it.path.replace(hubInfo(hubOf(id)).home, '~')}\nshown: ${age(it.at)}`,
    onclick: () => preview(it.path),
  }, it.path.split('/').pop())));
  if (items.length > SHOWN_MAX) box.append(el('div', { class: 'sf more', onclick: showShown }, `all ${items.length}…`));
  return box;
}

/** Copy popups of the current session, newest first: click one to open it again. */
function copyList(id) {
  const items = copies(id);
  const box = el('div', { class: 'shown-side' }, ...items.slice(0, SHOWN_MAX).map((c) => el('div', {
    class: 'sf',
    title: `${c.text.length > 400 ? c.text.slice(0, 400) + '…' : c.text}\n\ncopy popup: ${age(c.at)} (click to open again)`,
    onclick: () => showCopy(c.text, id),
  }, `⧉ ${c.text.trim().split('\n')[0] || '(empty)'}`)));
  return box;
}

/** Kind of a session link: 'pr', 'issue' (Azure DevOps work item) or 'artifact'. */
function linkKind(url) {
  if (/^https:\/\/claude\.ai\//.test(url)) return 'artifact';
  return /\/_workitems\/edit\/\d+/.test(url) ? 'issue' : 'pr';
}

const LINK_ICON = { pr: '🔀', issue: '📋', artifact: '✦' };
const LINK_NAMES = { pr: 'Pull requests worked on', issue: 'Work items worked on', artifact: 'Artifacts published' };

/** PRs and artifacts worked on in the current session, newest first, under it in the sidebar. */
function linkList(links) {
  return el('div', { class: 'shown-side links' }, ...[...links].reverse().map(({ url, title }) => {
    const kind = linkKind(url);
    const label = kind === 'pr' ? prLabel(url) : kind === 'issue' ? `${url.split('/').pop()} ${title}` : title || 'artifact';
    return el('a', { class: 'sf', href: url, target: '_blank', rel: 'noopener', title: title ? `${title}\n${url}` : url },
      `${LINK_ICON[kind]} ${label}`);
  }));
}

/** " 🔀2 📋1 ✦1" badges for a session that is not on screen. */
function linkCounts(links = []) {
  return ['pr', 'issue', 'artifact'].map((kind) => {
    const n = links.filter((l) => linkKind(l.url) === kind).length;
    return n ? el('span', { class: 'clip', title: LINK_NAMES[kind] }, ` ${LINK_ICON[kind]}${n}`) : '';
  });
}

/** "repo #12" (GitHub) or "repo !4928" (Azure DevOps). */
function prLabel(url) {
  const p = url.split('/');
  const n = p.pop();
  return p.includes('github.com') ? `${p[4]} #${n}` : `${p[p.length - 2]} !${n}`;
}

/** List of files Claude showed in the current session (`claude-hub open`), newest first. */
function showShown() {
  setPanel();
  $('#pv-list').classList.add('on');
  savePanel({ mode: 'list' });
  render();
  const s = state.sessions.find((x) => x.id === current);
  const items = [...(state.shown?.[current] || [])].reverse();
  $('#pv-name').textContent = s ? `Shown in ${s.name}` : 'Shown files';
  $('#pv-pos').textContent = '';
  const body = $('#pv-body');
  if (!items.length) {
    body.replaceChildren(el('div', { class: 'msg' }, 'Nothing shown in this session yet.'));
    return;
  }
  body.replaceChildren(el('div', { class: 'shown' }, ...items.map((it) => el('div', {
    class: 'row-f', title: it.path, onclick: () => preview(it.path),
  },
  el('span', { class: 'nm' }, it.path.split('/').pop()),
  el('span', { class: 'meta' }, `${it.path.replace(/\/[^/]*$/, '').replace(hubInfo(hubOf(current)).home, '~')} · ${age(it.at)}`)))));
}
$('#pv-list').onclick = () => ($('#pv-list').classList.contains('on') && pvh().list.length ? showPreview() : showShown());

// ------------------------------------------------------------ Files page

const fx = { path: '', hub: '', sel: 0, hidden: localStorageGet('fxHidden') === '1' };

function toggleFiles() {
  if (page === 'files') closePage(); else showFiles(filesDir());
}
$('#files-nav').onclick = () => showFiles(filesDir());
$('#fx-close').onclick = () => closePage();

/** Folder the Files page last showed for the current session, else its working directory. */
function filesDir() {
  return panels[current || '']?.dir || sessionCwd(current);
}

/** Full-screen Files page listing folder `path`. */
async function showFiles(path) {
  const id = current || '';
  const hub = hubOf(id);
  const opening = page !== 'files';
  openPage('files');
  const list = $('#fx-list');
  if (opening) focusSearch('fx');
  let data;
  try {
    const r = await fetch(onHub(`/api/ls?${new URLSearchParams({ path })}`, hub));
    if (!r.ok) throw new Error(await r.text());
    data = await r.json();
  } catch (err) {
    list.replaceChildren(el('div', { class: 'msg' }, err.message));
    $('#fx-path').value = path;
    return;
  }
  if (id !== (current || '') || page !== 'files') return; // moved on meanwhile
  if (fx.hub !== hub) { fx.path = ''; fx.shownPath = undefined; }
  fx.hub = hub;
  $('#fx-hub').textContent = hub;
  $('#fx-hub').hidden = !hub;
  const from = fx.path.startsWith(data.path) ? fx.path.slice(data.path.replace(/\/$/, '').length + 1).split('/')[0] : '';
  if (fx.path !== data.path) $('#fx-q').value = ''; // the filter is for one folder
  fx.path = data.path;
  fx.data = data;
  savePanel({ dir: data.path }, id);
  $('#fx-path').value = data.display;
  $('#fx-path').scrollLeft = $('#fx-path').scrollWidth;
  $('#fx-hidden').classList.toggle('on', fx.hidden);
  fxDraw(from);
}

/** Draw the Files page's folder listing, filtered by the search box; select entry `from` (else the first). */
function fxDraw(from) {
  const { data, hub } = fx;
  const list = $('#fx-list');
  const q = $('#fx-q').value.trim();
  const match = matcher(q);
  // Hidden entries count when shown, or when the filter itself starts with a dot.
  const entries = data.entries.filter((e) => (fx.hidden || !e.name.startsWith('.') || q.startsWith('.')) && match(e.name));
  const join = (name) => `${data.path.replace(/\/$/, '')}/${name}`;
  list.replaceChildren(...entries.map((e, i) => el('div', {
    class: `row-f${e.dir ? ' dir' : ''}`,
    title: join(e.name),
    onclick: () => { fxSelect(i, true); if (e.dir) showFiles(join(e.name)); },
  },
  el('span', { class: 'ico' }, e.dir ? '▸' : '·'),
  el('span', { class: 'nm' }, e.name + (e.dir ? '/' : '')),
  el('span', { class: 'meta' }, e.dir ? '' : size(e.size)),
  el('button', { class: 'icon vs', title: 'Open in VS Code', onclick: (ev) => { ev.stopPropagation(); openInCode(join(e.name), undefined, hub); } }, '⧉'),
  )));
  if (!entries.length) list.append(el('div', { class: 'msg' }, q ? 'No matches' : 'Empty folder'));
  list.scrollTop = 0;
  fx.entries = entries.map((e) => ({ ...e, path: join(e.name) }));
  fxSelect(Math.max(0, entries.findIndex((e) => e.name === from)), true); // back up: land on the folder we came from
}
$('#fx-q').oninput = () => { if (fx.data) fxDraw(fx.entries?.[fx.sel]?.name); };

/** Select row `i` on the Files page and preview it on the right (debounced while scrolling with keys). */
function fxSelect(i, now) {
  const rows = $('#fx-list').querySelectorAll('.row-f');
  if (!rows.length) { fxPreview(null); return; }
  fx.sel = Math.max(0, Math.min(rows.length - 1, i));
  rows.forEach((r, j) => r.classList.toggle('sel', j === fx.sel));
  rows[fx.sel].scrollIntoView({ block: 'nearest' });
  clearTimeout(fx.timer);
  const e = fx.entries?.[fx.sel];
  if (now) fxPreview(e); else fx.timer = setTimeout(() => fxPreview(e), 150);
}

/** Preview entry `e` (a file) in the Files page's right pane. */
function fxPreview(e) {
  if (e && fx.shownPath === e.path) return;
  fx.shownPath = e?.path;
  const pane = $('#fx-pv');
  const file = e && !e.dir;
  pane.toggleAttribute('data-empty', !file);
  $('#fx-name').textContent = e ? e.name + (e.dir ? '/' : '') : '';
  $('#fx-name').title = e?.path || '';
  const edit = file && fx.edit && canEdit(e.path);
  $('#fx-edit').hidden = !file || !canEdit(e.path);
  $('#fx-edit').classList.toggle('on', !!edit);
  $('#fx-edit').textContent = edit ? 'View' : 'Edit';
  if (file) $('#fx-tab').href = showFile($('#fx-body'), e.path, undefined, fx.hub, edit);
  else closeEditor($('#fx-body')), $('#fx-body').replaceChildren(el('div', { class: 'msg' }, e ? 'Folder · Enter to open' : 'Nothing selected'));
}

function fxKey(e) {
  const rows = $('#fx-list').querySelectorAll('.row-f');
  const pageRows = Math.max(1, Math.floor($('#fx-list').clientHeight / (rows[0]?.offsetHeight || 24)) - 1);
  const move = { ArrowDown: 1, ArrowUp: -1, PageDown: pageRows, PageUp: -pageRows }[e.key];
  if (move) fxSelect(fx.sel + move);
  else if (e.key === 'Home') fxSelect(0);
  else if (e.key === 'End') fxSelect(rows.length - 1);
  else if (e.key === 'Enter' && fxEditable()) fxEdit(true);
  else if (e.key === 'Enter' || e.key === 'ArrowRight') { if (fx.entries?.[fx.sel]?.dir) rows[fx.sel].click(); }
  else if (e.key === 'Backspace' || e.key === 'ArrowLeft') $('#fx-up').click();
  else if (e.key === '/') $('#fx-q').focus();
  else if (e.key.length === 1 && e.key !== ' ') { $('#fx-q').focus(); return false; } // type-ahead: the key lands in the filter
  else return false;
  return true;
}

/** "Show in session" on the Files page: back to the session, previewed in its side panel and listed
 * under it, like `claude-hub open` (the server sends it back as an open event). */
async function openFile(path) {
  closePage();
  if (!current) { preview(path); return; }
  try { await api('POST', '/api/open', { path, session: rawId(current) }, hubOf(current)); } catch (err) { toast(err.message, true); }
}

function size(n) {
  if (n < 1024) return `${n} B`;
  if (n < 1024 ** 2) return `${(n / 1024).toFixed(1)} kB`;
  if (n < 1024 ** 3) return `${(n / 1024 ** 2).toFixed(1)} MB`;
  return `${(n / 1024 ** 3).toFixed(1)} GB`;
}

// Up from C:/x is C:/ (a bare "C:" would mean the drive's current folder).
$('#fx-up').onclick = () => showFiles((fx.path.replace(/\/[^/]+\/?$/, '') || '/').replace(/^([a-z]:)$/i, '$1/'));
$('#fx-hidden').onclick = () => { fx.hidden = !fx.hidden; localStorageSet('fxHidden', fx.hidden ? '1' : '0'); showFiles(fx.path); };
$('#fx-path').addEventListener('keydown', (e) => { if (e.key === 'Enter') showFiles($('#fx-path').value.trim() || '~'); });
// Keys work anywhere on the page except while typing a path (or with a dialog open).
document.addEventListener('keydown', (e) => {
  if (page !== 'files' || e.altKey || e.ctrlKey || e.metaKey || e.target.closest?.('input, .monaco-editor') || document.querySelector('dialog[open]')) return;
  if (fxKey(e)) e.preventDefault();
});
searchKeys('fx', (e) => {
  if (e.ctrlKey) return false;
  if (['ArrowDown', 'ArrowUp', 'PageDown', 'PageUp', 'Enter'].includes(e.key) || (e.key === 'Backspace' && !$('#fx-q').value)) return fxKey(e);
  return false;
});
/** The file selected on the Files page, if the editor can open it. */
function fxEditable() {
  const e = fx.entries?.[fx.sel];
  return e && !e.dir && canEdit(e.path);
}

/** Alt+E: editor on/off for the Files page's selected file, else for the side panel's file. */
function toggleEdit() {
  if (page === 'files') { if (fxEditable()) fxEdit(!fx.edit); }
  else if (!page && !$('#preview').hidden && !$('#pv-edit').hidden) $('#pv-edit').click();
}

/** Files page: edit the selected file (Alt+E; the editor takes focus) or back to its preview (Esc). */
function fxEdit(on) {
  fx.edit = on;
  fx.shownPath = null;
  fxPreview(fx.entries?.[fx.sel]);
  if (!on) $('#fx-list').focus();
}
$('#fx-edit').onclick = () => fxEdit(!fx.edit);
$('#pv-edit').onclick = () => { const h = pvh(); const x = h.list[h.index]; if (x) { x.edit = !x.edit; showPreview(); } };
$('#fx-show').onclick = () => { if (fx.shownPath) openFile(fx.shownPath); };
$('#fx-pv-code').onclick = () => { if (fx.shownPath) openInCode(fx.shownPath, undefined, fx.hub); };
$('#fx-code').onclick = (e) => { if (e.shiftKey && hubInfo(fx.hub).access !== 'local') askSshHost(fx.hub); else openInCode(fx.path, undefined, fx.hub); };
$('#pv-code').onclick = () => { const { list, index } = pvh(); const h = list[index]; if (h) openInCode(h.path, h.cwd, h.hub); };

// ------------------------------------------------------------ open pull requests

const prs = { data: null, at: 0, loading: null };
const PR_STALE_MS = 2 * 60 * 1000;
let page = null; // 'prs' / 'issues' / 'todos' / 'files' / 'ports' while a full-screen page covers the terminal

function togglePrs() {
  if (page === 'prs') closePage(); else showPrs();
}
$('#prs-nav').onclick = () => showPrs();
$('#prs-refresh').onclick = () => showPrs(true);
$('#prs-close').onclick = () => closePage();

/** Full-screen page of the user's open PRs on GitHub and Azure DevOps. */
function showPrs(refresh) {
  if (page !== 'prs') { openPage('prs'); focusSearch('prs'); }
  if (prs.data) drawPrs();
  else $('#prs-list').replaceChildren(el('div', { class: 'msg' }, 'Loading…'));
  if (refresh || !prs.data || Date.now() - prs.at > PR_STALE_MS) loadPrs();
}

/** Cover the terminal with full-screen page `name` ('prs', 'issues', 'todos', 'files' or 'ports'). */
function openPage(name) {
  if (page === name) return;
  page = name;
  document.body.classList.add('page');
  $('#prs').hidden = name !== 'prs';
  $('#issues').hidden = name !== 'issues';
  $('#todos').hidden = name !== 'todos';
  $('#files').hidden = name !== 'files';
  $('#ports').hidden = name !== 'ports';
  if (window.matchMedia('(max-width: 760px)').matches) document.body.classList.add('side-hidden');
  render();
}

function closePage() {
  if (!page) return;
  page = null;
  document.body.classList.remove('page');
  $('#prs').hidden = true;
  $('#issues').hidden = true;
  $('#todos').hidden = true;
  $('#files').hidden = true;
  $('#ports').hidden = true;
  fitCurrent();
  render();
  focusSession();
}

async function loadPrs() {
  $('#prs-refresh').classList.add('spin');
  prs.loading ||= fetch('/api/prs').then(async (r) => {
    if (!r.ok) throw new Error(await r.text());
    prs.data = await r.json();
    prs.at = Date.now();
  }).catch((err) => { prs.data ||= { prs: [], errors: [] }; prs.data.errors = [err.message]; })
    .finally(() => { prs.loading = null; });
  await prs.loading;
  $('#prs-refresh').classList.remove('spin');
  const waiting = prs.data.prs.filter((p) => p.pending).length;
  $('#prs-count').replaceChildren(
    el('span', { title: 'Open PRs you authored' }, String(prs.data.prs.filter((p) => p.role === 'author').length)),
    waiting ? el('span', { class: 'badge waiting', title: 'Reviews waiting for you' }, String(waiting)) : '');
  if (page === 'prs') drawPrs();
}
loadPrs();
setInterval(() => { if (Date.now() - prs.at > PR_STALE_MS) loadPrs(); }, PR_STALE_MS);

const REVIEW = {
  approved: ['✓', 'Approved'],
  changes: ['✗', 'Changes requested / rejected'],
  waiting: ['⏸', 'Waiting for author'],
  review: ['○', 'Needs review'],
};
const CHECKS = { success: ['●', 'Checks passed'], failure: ['●', 'Checks failed'], pending: ['●', 'Checks running'] };

/** "gh:owner/repo#12" / "ado:repo#4928": the same PR whatever URL form a session saw. */
function prKey(url) {
  let m = /github\.com\/([^/]+\/[^/]+)\/pull\/(\d+)/i.exec(url);
  if (m) return `gh:${m[1]}#${m[2]}`.toLowerCase();
  m = /_git\/([^/?#]+)\/pullrequest\/(\d+)/i.exec(url);
  return m ? `ado:${decodeURIComponent(m[1])}#${m[2]}`.toLowerCase() : url;
}

/** Live Claude sessions that worked on the PR (newest first). */
function prSessions(url) {
  const key = prKey(url);
  return state.sessions.filter((s) => s.kind === 'claude' && s.links?.some((l) => prKey(l.url) === key)).reverse();
}

/** New Claude session about PR `p`; with `review`, it starts by running `/code-review` on it. */
async function prClaude(p, btn, review = false) {
  const label = [...btn.childNodes];
  btn.disabled = true;
  btn.textContent = 'Starting…';
  try {
    const { id } = await api('POST', '/api/prs/session', { ...p, review });
    await waitFor(id);
    select(id);
  } catch (err) {
    toast(err.message, true);
    btn.disabled = false;
    btn.replaceChildren(...label);
  }
}

function prRow(p) {
  const r = REVIEW[p.review];
  const c = CHECKS[p.checks];
  const sessions = prSessions(p.url);
  const mark = p.source === 'github' ? '#' : '!';
  const claudeBtn = el('button', { class: 'go new claude', title: 'New Claude session with this PR in its context, in its local checkout (Alt+C)' }, 'Claude', el('span', { class: 'key' }, 'Alt+C'));
  claudeBtn.onclick = (e) => { e.preventDefault(); e.stopPropagation(); prClaude(p, claudeBtn); };
  const reviewBtn = el('button', { class: 'go new review', title: 'New Claude session that runs /code-review on this PR (nothing is posted) (Alt+R)' }, 'Review', el('span', { class: 'key' }, 'Alt+R'));
  reviewBtn.onclick = (e) => { e.preventDefault(); e.stopPropagation(); prClaude(p, reviewBtn, true); };
  return el('div', { class: `pr${p.draft ? ' draft' : ''}`, 'data-key': p.url },
    el('span', { class: 'num' }, `${mark}${p.number}`),
    el('a', { class: 'ti', href: p.url, target: '_blank', rel: 'noopener', title: `${p.title}\n${p.branch} → ${p.target}\n${p.url}` }, p.title),
    p.role === 'reviewer' ? el('span', { class: 'by' }, p.author) : null,
    p.pending ? el('span', { class: 'tag you', title: 'Your review is outstanding' }, 'your review') : null,
    p.draft ? el('span', { class: 'tag' }, 'draft') : null,
    p.conflicts ? el('span', { class: 'tag bad', title: 'Merge conflicts' }, 'conflict') : null,
    el('span', { class: `st ck-${p.checks}`, title: c?.[1] || '' }, c?.[0] || ''),
    el('span', { class: `st rv-${p.review}`, title: r?.[1] || '' }, r?.[0] || ''),
    el('span', { class: 'meta', title: p.source === 'github' ? 'last updated' : 'opened' }, age(Date.parse(p.at))),
    ...sessions.slice(0, 2).map((s) => el('button', { class: 'go jump', title: `Go to session ${s.name} (Alt+→)`, onclick: () => select(s.id) }, `↪ ${s.name}`, el('span', { class: 'key' }, 'Alt+→'))),
    reviewBtn,
    claudeBtn);
}

/** Text a PR is searched by. */
function prText(p) {
  return [`${p.source === 'github' ? '#' : '!'}${p.number}`, p.title, p.repo, p.author, p.branch, p.target, p.draft && 'draft', p.pending && 'your review', p.conflicts && 'conflict', REVIEW[p.review]?.[1], CHECKS[p.checks]?.[1]].filter(Boolean).join(' ');
}

function drawPrs() {
  const q = $('#prs-q').value.trim();
  const match = matcher(q);
  const { errors } = prs.data;
  const items = prs.data.prs.filter((p) => match(prText(p)));
  const mine = items.filter((p) => p.role === 'author');
  const review = items.filter((p) => p.role === 'reviewer').sort((a, b) => b.pending - a.pending);
  const pending = review.filter((p) => p.pending).length;
  $('#prs-info').textContent = `${age(prs.at) === 'now' ? 'updated just now' : `updated ${age(prs.at)} ago`}`;
  const list = $('#prs-list');
  list.replaceChildren(...errors.map((e) => el('div', { class: 'err' }, e)));
  const section = (title, group, note) => {
    list.append(el('h3', {}, title, el('span', { class: 'cnt' }, ` ${group.length}`), note ? el('span', { class: 'note' }, note) : null));
    if (!group.length) { list.append(el('div', { class: 'msg' }, 'None.')); return; }
    const byRepo = new Map();
    for (const p of group) {
      if (!byRepo.has(p.repo)) byRepo.set(p.repo, []);
      byRepo.get(p.repo).push(p);
    }
    for (const [repo, prsOfRepo] of byRepo) {
      list.append(el('div', { class: 'repo' }, `${prsOfRepo[0].source === 'github' ? '' : '⧫ '}${repo}`));
      for (const p of prsOfRepo) list.append(prRow(p));
    }
  };
  if (q && !items.length) list.append(el('div', { class: 'msg' }, 'No matches'));
  else {
    if (!q || mine.length) section('Mine', mine);
    if (!q || review.length) section('To review', review, pending ? ` · ${pending} waiting for you` : '');
  }
  listSelect('prs');
}

$('#prs-q').oninput = () => { if (prs.data) drawPrs(); };

// ------------------------------------------------------------ Azure DevOps work items

const issues = { data: null, at: 0, loading: null };

function toggleIssues() {
  if (page === 'issues') closePage(); else showIssues();
}
$('#issues-nav').onclick = () => showIssues();
$('#issues-refresh').onclick = () => showIssues(true);
$('#issues-close').onclick = () => closePage();

/** Full-screen page of the open Azure DevOps work items assigned to the user. */
function showIssues(refresh) {
  if (page !== 'issues') { openPage('issues'); focusSearch('issues'); }
  if (issues.data) drawIssues();
  else $('#issues-list').replaceChildren(el('div', { class: 'msg' }, 'Loading…'));
  if (refresh || !issues.data || Date.now() - issues.at > PR_STALE_MS) loadIssues();
}

async function loadIssues() {
  $('#issues-refresh').classList.add('spin');
  issues.loading ||= fetch('/api/issues').then(async (r) => {
    if (!r.ok) throw new Error(await r.text());
    issues.data = await r.json();
    issues.at = Date.now();
  }).catch((err) => { issues.data ||= { issues: [], errors: [] }; issues.data.errors = [err.message]; })
    .finally(() => { issues.loading = null; });
  await issues.loading;
  $('#issues-refresh').classList.remove('spin');
  const n = issues.data.issues.length;
  $('#issues-count').replaceChildren(n ? el('span', { title: 'Open work items assigned to you' }, String(n)) : '');
  if (page === 'issues') drawIssues();
}
loadIssues();
setInterval(() => { if (Date.now() - issues.at > PR_STALE_MS) loadIssues(); }, PR_STALE_MS);

/** Live Claude sessions about the work item (newest first). */
function issueSessions(i) {
  const key = `/_workitems/edit/${i.id}`;
  return state.sessions.filter((s) => s.kind === 'claude' && s.links?.some((l) => l.url.includes(key) && l.url.startsWith(i.org))).reverse();
}

async function issueClaude(i, btn) {
  const label = [...btn.childNodes];
  btn.disabled = true;
  btn.textContent = 'Starting…';
  try {
    const { id } = await api('POST', '/api/issues/session', i);
    await waitFor(id);
    select(id);
  } catch (err) {
    toast(err.message, true);
    btn.disabled = false;
    btn.replaceChildren(...label);
  }
}

// Section order on the page; other states follow in the order they first appear.
const ISSUE_STATES = ['Doing', 'Active', 'In Progress', 'Committed', 'Review', 'Blocked', 'To Do', 'Defining', 'Approved', 'New', 'Proposed'];

function issueRow(i) {
  const sessions = issueSessions(i);
  const claudeBtn = el('button', { class: 'go new claude', title: 'New Claude session with this work item in its context (Alt+C)' }, 'Claude', el('span', { class: 'key' }, 'Alt+C'));
  claudeBtn.onclick = (e) => { e.preventDefault(); e.stopPropagation(); issueClaude(i, claudeBtn); };
  return el('div', { class: 'pr', 'data-key': i.url },
    el('span', { class: 'num' }, String(i.id)),
    el('a', { class: 'ti', href: i.url, target: '_blank', rel: 'noopener', title: `${i.kind}: ${i.title}\n${i.project}${i.iteration ? ` · ${i.iteration}` : ''}\n${i.url}` }, i.title),
    el('span', { class: 'tag' }, i.kind),
    i.iteration ? el('span', { class: 'by' }, i.iteration) : null,
    el('span', { class: 'meta', title: 'last changed' }, age(Date.parse(i.at))),
    ...sessions.slice(0, 2).map((s) => el('button', { class: 'go jump', title: `Go to session ${s.name} (Alt+→)`, onclick: () => select(s.id) }, `↪ ${s.name}`, el('span', { class: 'key' }, 'Alt+→'))),
    claudeBtn);
}

function drawIssues() {
  const q = $('#issues-q').value.trim();
  const match = matcher(q);
  const { errors } = issues.data;
  const items = issues.data.issues.filter((i) => match([i.id, i.title, i.kind, i.state, i.iteration, i.project].filter(Boolean).join(' ')));
  $('#issues-info').textContent = `${age(issues.at) === 'now' ? 'updated just now' : `updated ${age(issues.at)} ago`}`;
  const list = $('#issues-list');
  list.replaceChildren(...errors.map((e) => el('div', { class: 'err' }, e)));
  if (!items.length) { list.append(el('div', { class: 'msg' }, q ? 'No matches' : errors.length ? '' : 'No open work items assigned to you.')); return; }
  const byState = new Map(ISSUE_STATES.map((s) => [s, []]));
  for (const i of items) {
    if (!byState.has(i.state)) byState.set(i.state, []);
    byState.get(i.state).push(i);
  }
  const cls = (s) => (s === 'Blocked' ? 'state-blocked' : ISSUE_STATES.indexOf(s) >= 0 && ISSUE_STATES.indexOf(s) < 5 ? 'state-active' : '');
  for (const [st, group] of byState) {
    if (!group.length) continue;
    list.append(el('h3', {}, el('span', { class: `tag ${cls(st)}` }, st), el('span', { class: 'cnt' }, ` ${group.length}`)));
    for (const i of group) list.append(issueRow(i));
  }
  listSelect('issues');
}

$('#issues-q').oninput = () => { if (issues.data) drawIssues(); };

// ------------------------------------------------------------ TODOs

// The list itself is part of the hub's state (state.todos), so every window follows changes.
let todosDrawn = ''; // what the page shows now: other state changes leave its rows alone

function toggleTodos() {
  if (page === 'todos') closePage(); else showTodos();
}
$('#todos-nav').onclick = () => showTodos();
$('#todos-close').onclick = () => closePage();

/** Full-screen page of the user's TODOs. */
function showTodos() {
  if (page === 'todos') return;
  const cwd = defaultCwd('');
  $('#todos-cwd').value = cwd === (state.default_cwd || '~/hub') ? '' : cwd;
  $('#todos-q').value = '';
  todosDrawn = '';
  openPage('todos');
  if (!document.body.classList.contains('touch')) $('#todos-text').focus();
  api('GET', '/api/dirs').then((dirs) => $('#todo-dirs').replaceChildren(...dirs.map((d) => el('option', { value: d })))).catch(() => {});
}

/** Count in the sidebar, and the page when it is open. */
function renderTodos() {
  $('#todos-nav').classList.toggle('active', page === 'todos');
  const n = (state.todos || []).filter((t) => !t.done).length;
  const due = (state.todos || []).filter((t) => t.due).length;
  $('#todos-count').replaceChildren(due ? el('span', { class: 'due', title: 'Reminders that have passed' }, `🔔 ${due}`) : '', n ? el('span', { title: 'Open TODOs' }, String(n)) : '');
  if (page === 'todos') drawTodos();
}

/** Show TODO `id` on the TODO page. */
function goTodo(id) {
  listSel.todos = id;
  showTodos();
  $('#todos-q').value = '';
  todosDrawn = '';
  renderTodos();
}

let dueBefore = new Set(); // reminders that had passed in the previous state

/** Tell about reminders that have passed: a message in every window, a sound and notification once per browser. */
async function remindTodos() {
  const key = (t) => `${t.id}@${t.remind}`;
  const due = (state.todos || []).filter((t) => t.due);
  const fresh = due.filter((t) => !dueBefore.has(key(t)));
  dueBefore = new Set(due.map(key));
  if (!fresh.length) return;
  const claim = () => {
    let rang = [];
    try { rang = JSON.parse(localStorageGet('rang')) || []; } catch { }
    localStorageSet('rang', JSON.stringify(due.map(key)));
    return fresh.filter((t) => !rang.includes(key(t)));
  };
  // The lock keeps two windows from both ringing (not available on plain http).
  const mine = navigator.locks ? await navigator.locks.request('hub.rang', claim) : claim();
  // Already rung here before this page was loaded: the sidebar still shows it.
  if (!mine.length && fresh.every((t) => Date.now() - t.remind > 60000)) return;
  const first = fresh[0];
  toastAction(`🔔 ${first.text.length > 80 ? first.text.slice(0, 79) + '…' : first.text}${fresh.length > 1 ? ` (+${fresh.length - 1} more)` : ''}`, 'Show', () => goTodo(first.id), 30000);
  if (!mine.length) return;
  const silent = pling();
  if (document.hidden || !document.hasFocus()) {
    for (const t of mine) notify(`🔔 ${t.text}`, { body: t.notes, tag: `todo-${t.id}`, silent, data: { todo: t.id } }, () => goTodo(t.id));
  }
}

// Browsers only let a page make sound after the user has clicked or typed in it.
let audio = null;
for (const type of ['pointerdown', 'keydown']) {
  document.addEventListener(type, () => {
    if (!window.AudioContext) return;
    audio ??= new AudioContext();
    if (audio.state !== 'running') audio.resume().catch(() => {});
  }, { capture: true });
}

/** Two-tone chime; false when the browser does not allow sound yet. */
function pling() {
  if (audio?.state !== 'running') return false;
  for (const [freq, delay] of [[880, 0], [1318.5, 0.16]]) {
    const at = audio.currentTime + delay;
    const osc = audio.createOscillator(), gain = audio.createGain();
    osc.frequency.value = freq;
    gain.gain.setValueAtTime(0, at);
    gain.gain.linearRampToValueAtTime(0.25, at + 0.01);
    gain.gain.exponentialRampToValueAtTime(0.001, at + 0.9);
    osc.connect(gain).connect(audio.destination);
    osc.start(at);
    osc.stop(at + 0.9);
  }
  return true;
}

/** Reminder time for a row: "14:30", "tomorrow 09:00" or "24 Dec 09:00". */
function remindLabel(ms) {
  const d = new Date(ms), tomorrow = new Date();
  const time = localTime(d).slice(11);
  if (d.toDateString() === tomorrow.toDateString()) return time;
  tomorrow.setDate(tomorrow.getDate() + 1);
  if (d.toDateString() === tomorrow.toDateString()) return `tomorrow ${time}`;
  const year = d.getFullYear() === new Date().getFullYear() ? undefined : 'numeric';
  return `${d.toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year })} ${time}`;
}

/** Date as a datetime-local field has it: local time, "2026-12-24T09:00". */
function localTime(d) {
  const p = (n, len = 2) => String(n).padStart(len, '0');
  return `${p(d.getFullYear(), 4)}-${p(d.getMonth() + 1)}-${p(d.getDate())}T${p(d.getHours())}:${p(d.getMinutes())}`;
}

/** Live sessions started from the TODO (newest first). */
function todoSessions(t) {
  return state.sessions.filter((s) => !s.hub && t.sessions.some((x) => x.id === s.id)).reverse();
}

/** Save a change to TODO `t`; the page follows from the hub's state. */
async function saveTodo(t, change) {
  try { await api('POST', `/api/todos/${t.id}`, change); }
  catch (err) { toast(err.message, true); }
}

async function deleteTodo(t) {
  const ok = await ask({ title: 'Delete this TODO?', text: t.text, ok: 'Delete', danger: true });
  $('#todos-list').focus();
  if (!ok) return;
  try { await api('DELETE', `/api/todos/${t.id}`); }
  catch (err) { toast(err.message, true); }
}

/** New Claude session about the TODO; with `resolve`, it starts working on it right away. */
async function todoClaude(t, btn, resolve = false) {
  const label = [...btn.childNodes];
  btn.disabled = true;
  btn.textContent = 'Starting…';
  try {
    const { id } = await api('POST', `/api/todos/${t.id}/session`, { resolve });
    await waitFor(id);
    select(id);
  } catch (err) {
    toast(err.message, true);
    btn.disabled = false;
    btn.replaceChildren(...label);
  }
}

function todoRow(t) {
  const live = todoSessions(t);
  const last = t.sessions.at(-1);
  const resolveBtn = el('button', { class: 'go new review', title: 'New Claude session that starts working on this TODO (Alt+R)' }, 'Resolve', el('span', { class: 'key' }, 'Alt+R'));
  resolveBtn.onclick = () => todoClaude(t, resolveBtn, true);
  const chatBtn = el('button', { class: 'go new claude', title: 'New Claude session that knows about this TODO and waits for your message (Alt+C)' }, 'Chat', el('span', { class: 'key' }, 'Alt+C'));
  chatBtn.onclick = () => todoClaude(t, chatBtn);
  return el('div', { class: `pr${t.done ? ' done' : ''}`, 'data-key': t.id },
    el('button', { class: 'check', role: 'checkbox', 'aria-checked': String(!!t.done), 'aria-label': 'Done', title: t.done ? 'Open again (Space)' : 'Mark as done (Space)', onclick: () => saveTodo(t, { done: !t.done }) }, t.done ? '✓' : ''),
    el('button', { class: 'ti', title: `${t.text}${t.notes ? `\n\n${t.notes}` : ''}\n\nClick to edit`, onclick: () => editTodo(t) }, t.text),
    t.notes ? el('span', { class: 'tag', title: t.notes }, 'notes') : null,
    t.remind && !t.done ? el('button', { class: `tag${t.due ? ' due' : ''}`, title: 'Change the reminder', onclick: () => editTodo(t, true) }, `🔔 ${remindLabel(t.remind)}`) : null,
    t.cwd ? el('span', { class: 'by', title: t.cwd }, t.cwd.split(/[\\/]/).filter(Boolean).pop() || t.cwd) : null,
    el('span', { class: 'meta', title: t.done ? 'done' : 'added' }, age(t.done || t.created)),
    ...live.slice(0, 2).map((s) => el('button', { class: 'go jump', title: `Go to session ${s.name} (Alt+→)`, onclick: () => select(s.id) }, `↪ ${s.name}`, el('span', { class: 'key' }, 'Alt+→'))),
    !live.length && last?.sid ? el('button', { class: 'go jump', title: `Resume the conversation "${last.name}" (Alt+→)`, onclick: () => resume({ cwd: last.cwd, name: last.name, claude_sid: last.sid }) }, 'Resume', el('span', { class: 'key' }, 'Alt+→')) : null,
    ...(t.done ? [] : [t.remind ? null : el('button', { class: 'go new', title: 'Set a reminder', onclick: () => editTodo(t, true) }, 'Remind'), resolveBtn, chatBtn]),
    el('button', { class: 'icon del', title: 'Delete (Del)', 'aria-label': 'Delete', onclick: () => deleteTodo(t) }, '×'));
}

function drawTodos() {
  const q = $('#todos-q').value.trim();
  const all = state.todos || [];
  const sig = JSON.stringify([q, new Date().toDateString(), all, all.map((t) => todoSessions(t).map((s) => [s.id, s.name]))]);
  if (sig === todosDrawn) return;
  todosDrawn = sig;
  const match = matcher(q);
  const items = all.filter((t) => match([t.text, t.notes, t.cwd].join(' ')));
  const open = items.filter((t) => !t.done).sort((a, b) => b.due - a.due || b.created - a.created);
  const done = items.filter((t) => t.done).sort((a, b) => b.done - a.done);
  const list = $('#todos-list');
  list.replaceChildren();
  if (!items.length) { list.append(el('div', { class: 'msg' }, q ? 'No matches' : 'No TODOs yet. Write one above and press Enter.')); return; }
  for (const [title, group] of [['Open', open], ['Done', done]]) {
    if (!group.length) continue;
    list.append(el('h3', {}, title, el('span', { class: 'cnt' }, ` ${group.length}`)), ...group.map(todoRow));
  }
  listSelect('todos');
}

$('#todos-q').oninput = () => drawTodos();
$('#todos-form').onsubmit = async (e) => {
  e.preventDefault();
  const text = $('#todos-text').value.trim();
  if (!text) return;
  $('#todos-text').value = '';
  try {
    const t = await api('POST', '/api/todos', { text, cwd: $('#todos-cwd').value });
    listSel.todos = t.id;
  } catch (err) {
    if (!$('#todos-text').value) $('#todos-text').value = text;
    toast(err.message, true);
  }
};
$('#todos-text').addEventListener('keydown', (e) => {
  if (e.altKey || e.ctrlKey || e.isComposing || (e.key !== 'ArrowDown' && e.key !== 'ArrowUp')) return;
  e.preventDefault();
  $('#todos-list').focus();
});

let editing = null; // TODO in the edit dialog

function editTodo(t, reminder = false) {
  editing = t;
  $('#todo-text').value = t.text;
  $('#todo-notes').value = t.notes;
  $('#todo-cwd').value = t.cwd;
  $('#todo-remind').value = t.remind ? localTime(new Date(t.remind)) : '';
  $('#todo-err').textContent = '';
  $('#todo-dlg').showModal();
  if (reminder) $('#todo-remind').focus();
}
for (const b of document.querySelectorAll('[data-remind]')) {
  b.onclick = () => {
    const d = new Date();
    if (b.dataset.remind === 'hour') d.setHours(d.getHours() + 1);
    else { d.setDate(d.getDate() + 1); d.setHours(9, 0); }
    $('#todo-remind').value = b.dataset.remind ? localTime(d) : '';
  };
}
$('#todo-form').onsubmit = async (e) => {
  e.preventDefault();
  const remind = $('#todo-remind').value ? new Date($('#todo-remind').value).getTime() : 0;
  try {
    await api('POST', `/api/todos/${editing.id}`, { text: $('#todo-text').value, notes: $('#todo-notes').value, cwd: $('#todo-cwd').value, remind });
    $('#todo-dlg').close();
  } catch (err) { $('#todo-err').textContent = err.message; }
};
$('#todo-notes').addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); $('#todo-form').requestSubmit(); }
});
$('#todo-dlg').addEventListener('close', () => { if (page === 'todos') $('#todos-list').focus(); });

// ------------------------------------------------------------ PR / work item / TODO page keys

const listSel = {}; // page → key (URL) of the selected row, kept across reloads

/** Select row `i` (default: the remembered one, else the first) on list page `name`. */
function listSelect(name, i) {
  const rows = [...$(`#${name}-list`).querySelectorAll('.pr')];
  if (!rows.length) return;
  if (i === undefined) i = Math.max(0, rows.findIndex((r) => r.dataset.key === listSel[name]));
  i = Math.max(0, Math.min(rows.length - 1, i));
  rows.forEach((r, j) => r.classList.toggle('sel', j === i));
  listSel[name] = rows[i].dataset.key;
  rows[i].scrollIntoView({ block: 'nearest' });
}

function listKey(e) {
  const list = $(`#${page}-list`);
  const rows = [...list.querySelectorAll('.pr')];
  if (!rows.length) return false;
  const i = Math.max(0, rows.findIndex((r) => r.classList.contains('sel')));
  const row = rows[i];
  const pageRows = Math.max(1, Math.floor(list.clientHeight / (row.offsetHeight || 28)) - 2);
  const move = { ArrowDown: 1, ArrowUp: -1, PageDown: pageRows, PageUp: -pageRows }[e.key];
  const button = (sel) => { const b = row.querySelector(sel); if (b && !b.disabled) b.click(); };
  if (move) listSelect(page, i + move);
  else if (e.key === 'Home') listSelect(page, 0);
  else if (e.key === 'End') listSelect(page, rows.length - 1);
  else if (e.key === '/') $(`#${page}-q`).focus();
  else if (page === 'todos' && e.key === 'Enter') button('.ti');
  else if (page === 'todos' && e.key === ' ') button('.check');
  else if (page === 'todos' && e.key === 'Delete') button('.del');
  else if (e.key === 'Enter') window.open(row.dataset.key, '_blank', 'noopener');
  else if (e.code === 'ArrowRight') button('.go.jump');
  else if (e.code === 'KeyC' && !e.shiftKey) button('.go.claude');
  else if (e.code === 'KeyR' && !e.shiftKey && page !== 'issues') button('.go.review');
  else return false;
  return true;
}
document.addEventListener('keydown', (e) => {
  if (!['prs', 'issues', 'todos'].includes(page) || e.ctrlKey || e.metaKey || document.querySelector('dialog[open]')) return;
  // Row actions: C / R / → in the list, Alt+C / Alt+R / Alt+→ anywhere (also while typing a search).
  if (e.altKey ? !['KeyC', 'KeyR', 'ArrowRight'].includes(e.code) : e.target.closest?.('input, textarea, .term')) return;
  // A TODO button reached with Tab keeps its own Enter and Space.
  if (page === 'todos' && (e.key === 'Enter' || e.key === ' ') && e.target.closest?.('button')) return;
  if (listKey(e)) e.preventDefault();
});

for (const name of ['prs', 'issues', 'todos']) {
  searchKeys(name, (e) => !e.ctrlKey && ['ArrowDown', 'ArrowUp', 'PageDown', 'PageUp', 'Enter'].includes(e.key) && listKey(e));
}

// ------------------------------------------------------------ list search

/** Case-insensitive filter: text matches when it contains every word of `q`. */
function matcher(q) {
  const words = q.toLowerCase().split(/\s+/).filter(Boolean);
  return (text) => { const t = String(text).toLowerCase(); return words.every((w) => t.includes(w)); };
}

/** Empty the search box of page `name` and put the cursor in it (not on touch, where it would pop up the keyboard). */
function focusSearch(name) {
  const q = $(`#${name}-q`);
  if (q.value) { q.value = ''; q.dispatchEvent(new Event('input')); }
  if (!document.body.classList.contains('touch')) q.focus();
}

/** Keys in page `name`'s search box: `onKey(e)` handles list keys (true = handled); Esc clears the box,
 * then closes the page; Tab moves to the list, where the single-letter keys work. */
function searchKeys(name, onKey) {
  const q = $(`#${name}-q`);
  q.addEventListener('keydown', (e) => {
    if (e.altKey || e.metaKey || e.isComposing) return;
    if (e.key === 'Escape' && q.value) { q.value = ''; q.dispatchEvent(new Event('input')); }
    else if (e.key === 'Tab' && !e.shiftKey) $(`#${name}-list`).focus();
    else if (!onKey(e)) return;
    e.preventDefault();
    e.stopPropagation();
  });
}

// ------------------------------------------------------------ ports

// The hub proxies http://<port>.localhost:<hub port> to localhost:<port> on the host; browsers
// send every *.localhost name to loopback, i.e. into the existing tunnel.
const ports = { data: null, loading: null };

function togglePorts() {
  if (page === 'ports') closePage(); else showPorts();
}
$('#ports-nav').onclick = () => showPorts();
$('#ports-refresh').onclick = () => loadPorts();
$('#ports-close').onclick = () => closePage();
$('#ports-form').onsubmit = (e) => {
  e.preventDefault();
  const port = Number($('#ports-input').value);
  if (port >= 1 && port <= 65535) openPort(port);
};
$('#ports-fwd').onclick = () => {
  const port = Number($('#ports-input').value);
  if (port >= 1 && port <= 65535) setForward(port, true);
  else $('#ports-input').focus();
};

/** Ask the laptop's tunnel script to forward (or stop forwarding) `port` as its own localhost:<port>. */
async function setForward(port, on) {
  try {
    if (on) await api('POST', '/api/forwards', { port });
    else await api('DELETE', `/api/forwards/${port}`);
  } catch (err) { toast(`Forward failed: ${err.message}`, true); }
  loadPorts();
}

function showPorts() {
  openPage('ports');
  $('#ports-input').focus();
  if (ports.data) drawPorts();
  else $('#ports-list').replaceChildren(el('div', { class: 'msg' }, 'Loading…'));
  loadPorts();
}
setInterval(() => { if (page === 'ports' && !document.hidden) loadPorts(); }, 5000);

async function loadPorts() {
  $('#ports-refresh').classList.add('spin');
  ports.loading ||= fetch('/api/ports').then(async (r) => {
    if (!r.ok) throw new Error(await r.text());
    ports.data = await r.json();
    ports.error = null;
  }).catch((err) => { ports.error = err.message; })
    .finally(() => { ports.loading = null; });
  await ports.loading;
  $('#ports-refresh').classList.remove('spin');
  const mine = ports.data?.ports.filter((p) => p.session).length;
  $('#ports-count').textContent = mine ? String(mine) : '';
  $('#ports-count').title = 'Ports opened from hub sessions';
  if (page === 'ports') drawPorts();
}

/** http://4200.localhost:1820 / http://4200.claude.localhost: the port in front of the hub's own name. */
function portOrigin(port) {
  const name = location.hostname.endsWith('localhost') ? location.hostname : 'localhost';
  return `http://${port}.${name}${location.port ? `:${location.port}` : ''}`;
}

function portUrl(port) {
  if (!ports.data) return `${portOrigin(port)}/`;
  return `${portOrigin(port)}${ports.data.auth_path}?k=${ports.data.key}&to=%2F`;
}

async function openPort(port) {
  if (!ports.data) await loadPorts();
  window.open(portUrl(port), '_blank', 'noopener');
}

function portRow(p) {
  const s = p.session && state.sessions.find((x) => x.id === p.session);
  const fwd = ports.data.forwards.some((f) => f.port === p.port);
  return el('div', { class: 'port' },
    el('span', { class: 'num' }, `:${p.port}`),
    el('span', { class: 'proc', title: p.pid ? `pid ${p.pid}` : 'another user\'s process' }, p.process || '—'),
    el('span', { class: 'cmd', title: p.cmd }, p.cmd),
    s ? el('button', { class: 'go jump', title: `Go to session ${s.name}`, onclick: () => select(s.id) }, `↪ ${s.name}`) : null,
    el('button', {
      class: `go fwd${fwd ? ' on' : ''}`,
      title: fwd ? 'Forwarded to the laptop (see the top of the page)' : `Forward to the laptop as its own localhost:${p.port} (for logins that only allow that origin)`,
      onclick: () => setForward(p.port, !fwd),
    }, fwd ? '⇄ Forwarded' : '⇄ Laptop'),
    el('a', { class: 'go open', href: portUrl(p.port), target: '_blank', rel: 'noopener', title: `Open ${portOrigin(p.port)} in a new tab` }, 'Open ↗'));
}

const FWD_STATE = {
  active: 'Active', starting: 'Starting…', pending: 'Pending…', busy: 'Port busy', failed: 'Failed', offline: 'Laptop offline',
};

/** A port forwarded to the laptop: status from its tunnel script, link to the laptop's own localhost. */
function forwardRow(f) {
  const listener = ports.data.ports.find((p) => p.port === f.port);
  const url = `${f.tls ? 'https' : 'http'}://localhost:${f.port}/`;
  const detail = f.detail || {
    active: `Forwarded: localhost:${f.port} on the laptop reaches localhost:${f.port} here`,
    busy: `Something else listens on localhost:${f.port} on the laptop`,
    pending: 'Waiting for the laptop\'s tunnel script to pick it up',
  }[f.state] || '';
  return el('div', { class: 'port' },
    el('span', { class: 'num' }, `:${f.port}`),
    el('span', { class: `fstate ${f.state}`, title: detail }, FWD_STATE[f.state] || f.state),
    el('span', { class: 'cmd', title: detail }, [listener ? listener.process : 'nothing listens here yet', detail].filter(Boolean).join(' · ')),
    el('a', {
      class: `go open${f.state === 'active' ? '' : ' off'}`, href: url, target: '_blank', rel: 'noopener',
      title: `Open ${url} on the laptop`,
    }, `${url.replace(/\/$/, '')} ↗`),
    el('button', { class: 'go stop', title: 'Stop forwarding', onclick: () => setForward(f.port, false) }, '×'));
}

function drawPorts() {
  const list = $('#ports-list');
  list.replaceChildren(ports.error ? el('div', { class: 'err' }, ports.error) : '');
  if (!ports.data) return;
  const own = ports.data.ports.filter((p) => p.session);
  const other = ports.data.ports.filter((p) => !p.session);
  const section = (title, group) => {
    list.append(el('h3', {}, title, el('span', { class: 'cnt' }, ` ${group.length}`)));
    if (!group.length) list.append(el('div', { class: 'msg' }, 'None.'));
    for (const p of group) list.append(portRow(p));
  };
  if (ports.data.forwards.length) {
    list.append(el('h3', {}, 'Forwarded to laptop', el('span', { class: 'cnt' }, ` ${ports.data.forwards.length}`)));
    for (const f of ports.data.forwards) list.append(forwardRow(f));
  }
  section('From hub sessions', own);
  section('Other listeners', other);
}
loadPorts();

// ------------------------------------------------------------ VS Code (Remote-SSH)

function sshHost(hub = '') {
  return localStorageGet(hub ? `sshHost.${hub}` : 'sshHost') || hubInfo(hub).host || 'localhost';
}

async function askSshHost(hub = '') {
  const h = await ask({ title: 'VS Code SSH host', text: `Host alias in your ~/.ssh/config that Remote-SSH uses for ${hub || 'this machine'}.`, value: sshHost(hub), ok: 'Save' });
  if (h && h.trim()) localStorageSet(hub ? `sshHost.${hub}` : 'sshHost', h.trim());
}

function codeUri(path, cwd, hub = '') {
  const info = hubInfo(hub);
  // The browser runs elsewhere, so ~ is expanded with the hub's home directory.
  const abs = (x) => (x.startsWith('~') ? info.home + x.slice(1) : x);
  const isAbs = (x) => x.startsWith('/') || /^[a-z]:\//i.test(x);
  let p = slashes(abs(path), hub);
  if (!isAbs(p)) p = `${slashes(abs(cwd || fx.path || '~'), hub).replace(/\/$/, '')}/${p}`;
  // URI paths start with / (Windows paths too: /C:/x).
  if (!p.startsWith('/')) p = `/${p}`;
  // A browser on the hub's machine opens the path locally, else through Remote-SSH.
  if (info.access === 'local') return `vscode://file${encodeURI(p)}`;
  return `vscode://vscode-remote/ssh-remote+${encodeURIComponent(sshHost(hub))}${encodeURI(p)}`;
}

function openInCode(path, cwd, hub = '') {
  const a = el('a', { href: codeUri(path, cwd, hub) });
  a.click();
}

/** `claude-hub code <dir>` from a session (on hub `hub`): launch directly if allowed, else offer a button. */
function codeRequest(path, hub = '') {
  if (navigator.userActivation?.isActive && document.hasFocus()) { openInCode(path, undefined, hub); return; }
  const name = path.split('/').filter(Boolean).pop() || path;
  toastAction(`Open ${name} in VS Code?`, 'Open', () => openInCode(path, undefined, hub), 30000);
}

function fitCurrent() {
  const t = terms.get(current);
  if (t) requestAnimationFrame(() => safeFit(t));
}

$('#pv-close').onclick = closePreview;
$('#pv-prev').onclick = () => { const h = pvh(); if (h.index > 0) { h.index--; showPreview(); } };
$('#pv-next').onclick = () => { const h = pvh(); if (h.index < h.list.length - 1) { h.index++; showPreview(); } };
document.addEventListener('keydown', (e) => {
  // Esc in the editor (when it had nothing of its own to close): back to the preview on the Files page.
  if (e.key === 'Escape' && e.target.closest?.('.monaco-editor')) {
    if (page === 'files' && e.target.closest('#fx-body')) fxEdit(false);
    return;
  }
  if (e.key === 'Escape' && page && !document.querySelector('dialog[open]')) {
    closePage();
    return;
  }
  if (e.key === 'Escape' && !$('#preview').hidden && !$('#dlg').open && document.activeElement?.closest('#preview')) closePreview();
});

/** Drag `grip` to set CSS width variable `cssVar` (remembered as `key`); `width(x)` maps the pointer to a width. */
function resizable(grip, cssVar, key, width) {
  const saved = localStorageGet(key);
  if (saved) document.documentElement.style.setProperty(cssVar, saved);
  grip.addEventListener('pointerdown', (e) => {
    e.preventDefault();
    document.body.classList.add('resizing');
    const move = (ev) => document.documentElement.style.setProperty(cssVar, `${width(ev.clientX)}px`);
    const up = () => {
      document.body.classList.remove('resizing');
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      localStorageSet(key, getComputedStyle(document.documentElement).getPropertyValue(cssVar));
      fitCurrent();
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  });
}
resizable($('#pv-grip'), '--pv-width', 'pvWidth', (x) => Math.max(200, Math.min(window.innerWidth - 300, window.innerWidth - x)));
resizable($('#side-grip'), '--side-width', 'sideWidth', (x) => Math.max(200, Math.min(window.innerWidth / 2, x)));

let toastTimer = null;
function toastAction(text, label, fn, ms) {
  const n = $('#toast');
  n.replaceChildren(text, el('button', { class: 'primary', onclick: () => { n.hidden = true; fn(); } }, label));
  n.classList.remove('err');
  n.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { n.hidden = true; }, ms);
}

function toast(text, isErr = false) {
  const n = $('#toast');
  n.textContent = text;
  n.classList.toggle('err', isErr);
  n.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { n.hidden = true; }, isErr ? 6000 : 2500);
}

/** Paths as one bracketed paste, so Claude Code treats image paths like a dropped file. */
function quotePaths(paths) { return paths.map((p) => (/\s/.test(p) ? `"${p}"` : p)).join(' ') + ' '; }

async function uploadFiles(files) {
  const t = terms.get(current), sid = current;
  const box = composerShown() && !document.activeElement?.closest('.term');
  if (!t) { toast('Open a session first', true); return; }
  const paths = [];
  for (const f of files) {
    const name = f.name && f.name !== 'image.png' ? f.name : `pasted.${(f.type.split('/')[1] || 'bin').replace('jpeg', 'jpg')}`;
    toast(`Uploading ${name}…`);
    try {
      const r = await fetch(onHub(`/api/upload?name=${encodeURIComponent(name)}`, hubOf(sid)), { method: 'POST', body: f });
      if (!r.ok) throw new Error(await r.text());
      paths.push((await r.json()).path);
    } catch (err) {
      toast(`Upload failed: ${err.message}`, true);
      return;
    }
  }
  if (box) {
    attachFiles(sid, paths.map((path, i) => ({
      path, name: files[i].name || 'pasted', url: files[i].type.startsWith('image/') ? URL.createObjectURL(files[i]) : '',
    })));
    $('#toast').hidden = true;
    return;
  }
  t.term.paste(quotePaths(paths));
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

// ------------------------------------------------------------ prompt box (Claude sessions, not on touch)

// The unsent prompt per session: { text, files: [{ path, name, url }] }. Kept in localStorage
// because the page reloads by itself when the hub is upgraded.
const drafts = new Map(Object.entries(JSON.parse(localStorageGet('drafts') || '{}')));
const sentPrompts = new Map(); // session id -> prompts sent from the box, oldest first
let composerFor = null;        // session whose draft is in the box
let recall = -1;               // index in sentPrompts while browsing with ↑/↓

const currentSession = () => state.sessions.find((s) => s.id === current);
function composerShown() { return !TOUCH && localStorageGet('composer') !== '0' && currentSession()?.kind === 'claude'; }

/** Focus where the user types: the prompt box, or the terminal (shells, and questions Claude asks there). */
function focusSession() {
  if (composerShown() && currentSession().status !== 'waiting') $('#cx-text').focus();
  else terms.get(current)?.term.focus();
}

function draftOf(id) {
  if (!drafts.has(id)) drafts.set(id, { text: '', files: [] });
  return drafts.get(id);
}

function saveDrafts() {
  const keep = [...drafts].filter(([, d]) => d.text || d.files.length)
    .map(([id, d]) => [id, { text: d.text, files: d.files.map((f) => ({ ...f, url: '' })) }]);
  localStorageSet('drafts', JSON.stringify(Object.fromEntries(keep)));
}

function growComposer() {
  const text = $('#cx-text');
  text.style.height = 'auto';
  text.style.height = text.scrollHeight + 'px';
}

function setComposerText(v) {
  $('#cx-text').value = v;
  draftOf(composerFor).text = v;
  growComposer();
  $('#cx-suggest').hidden = !suggestion || !!v;
}

/** Bring the box in line with the current session: visibility, draft and status. */
function showComposer() {
  const on = composerShown();
  $('#composer').hidden = !on;
  document.body.classList.toggle('composer', on);
  $('#cx-show').hidden = on || TOUCH || currentSession()?.kind !== 'claude';
  if (currentSession()?.status === 'working') peek = false;
  layoutChat();
  if (!on) return;
  const s = currentSession();
  if (composerFor !== s.id) {
    composerFor = s.id;
    recall = -1;
    setComposerText(draftOf(s.id).text);
    renderAttachments();
    readMode();
  }
  $('#cx-stop').hidden = s.status !== 'working';
  $('#cx-wait').hidden = s.status !== 'waiting';
  $('#cx-wait-text').textContent = `Claude ${WAITING[s.reason] || WAITING.permission}: answer in the terminal above.`;
  showSuggestion();
}

function renderAttachments() {
  const d = draftOf(composerFor);
  $('#cx-files').hidden = !d.files.length;
  $('#cx-files').replaceChildren(...d.files.map((f) => el('span', { class: 'cx-file', title: f.path },
    f.url ? el('img', { src: f.url, alt: '' }) : null,
    el('span', { class: 'cx-name' }, f.name),
    el('button', { type: 'button', class: 'icon', title: 'Remove', 'aria-label': `Remove ${f.name}`, onclick: () => {
      d.files.splice(d.files.indexOf(f), 1);
      if (f.url) URL.revokeObjectURL(f.url);
      saveDrafts();
      renderAttachments();
      $('#cx-text').focus();
    } }, '×'))));
}

function attachFiles(id, files) {
  draftOf(id).files.push(...files);
  saveDrafts();
  if (id === composerFor) { renderAttachments(); $('#cx-text').focus(); }
}

// Claude Code prints its permission mode under its prompt; there is no hook for it.
function readMode() {
  const b = terms.get(current)?.term.buffer.active;
  let mode = '';
  // The last lines with text: the screen below them is empty while the conversation is short.
  for (let y = (b?.length || 0) - 1, seen = 0; y >= 0 && seen < 12 && !mode; y--) {
    const line = b.getLine(y)?.translateToString(true) || '';
    if (line.trim()) seen++;
    mode = /(?:⏵⏵|⏸)\s*(.+?) on\b/.exec(line)?.[1] || '';
  }
  $('#cx-mode-name').textContent = mode ? mode[0].toUpperCase() + mode.slice(1) : 'Mode';
}

let suggestion = ''; // what Claude Code proposes as the next prompt, shown grey in the box

/** Row of Claude Code's own prompt in terminal buffer `b`, or -1 (starting up, or a dialog is open). */
function promptRow(b) {
  let y = b.length - 1;
  // Its prompt has a no-break space after the ❯; earlier messages and dialog choices do not.
  while (y >= 0 && !b.getLine(y)?.translateToString(true).startsWith('❯\u00a0')) y--;
  return y;
}

/** Claude Code's suggested next prompt: the dim text after the ❯ of its own (covered) prompt. */
function readSuggestion() {
  const b = terms.get(current)?.term.buffer.active;
  if (!b || currentSession()?.status !== 'idle') return '';
  let y = promptRow(b);
  const rows = [];
  for (let first = y; y >= 0 && y < b.length; y++) {
    const line = b.getLine(y), text = line.translateToString(true).slice(2).trim();
    if (!text || (y > first && line.translateToString(true).startsWith('─'))) break;
    for (let x = 2; x < line.length; x++) {
      const cell = line.getCell(x);
      if (cell.getChars().trim() && !cell.isDim()) return ''; // typed text
    }
    rows.push(text);
  }
  const text = rows.join(' ');
  return /^Try "/.test(text) ? '' : text; // the example in a new session
}

function showSuggestion() {
  suggestion = readSuggestion();
  $('#cx-text').placeholder = suggestion
    || (currentSession()?.status === 'working' ? 'Claude is working. Send a message to queue it' : 'Message Claude   ( / for commands )');
  $('#cx-suggest').hidden = !suggestion || !!$('#cx-text').value;
}

/** Put the suggestion in the box, to edit or send. */
function takeSuggestion() {
  if (!suggestion || $('#cx-text').value) return false;
  setComposerText(suggestion);
  saveDrafts();
  $('#cx-text').focus();
  return true;
}

let modeTimer = null;
function readModeSoon() { modeTimer ??= setTimeout(() => { modeTimer = null; readMode(); showSuggestion(); layoutChat(); }, 300); }

/** Send keys to the session as if typed in its terminal; false when it is not connected. */
function typeKeys(t, s) {
  if (t?.ws?.readyState !== 1) { toast('Not connected to the session', true); return false; }
  t.typedAt = Date.now();
  sendInput(t, enc.encode(s));
  return true;
}

async function sendComposer(force) {
  const s = currentSession(), t = terms.get(current), d = draftOf(composerFor);
  if (!s || !t || (!d.text.trim() && !d.files.length)) return;
  // Enter would pick an answer in the open question or permission dialog.
  if (s.status === 'waiting' && !force) { toast('Claude is waiting for an answer in the terminal. Ctrl+Enter sends anyway.', true); return; }
  if (t.ws?.readyState !== 1) { toast('Not connected to the session: nothing was sent', true); return; }
  const text = d.text, paths = d.files.map((f) => f.path);
  for (const f of d.files) if (f.url) URL.revokeObjectURL(f.url);
  drafts.delete(s.id);
  saveDrafts();
  if (text.trim()) sentPrompts.set(s.id, [...(sentPrompts.get(s.id) || []), text].slice(-50));
  recall = -1;
  setComposerText('');
  renderAttachments();
  peek = false;
  addPending(s.id, [quotePaths(paths).trim(), text].filter(Boolean).join(' '));
  layoutChat();
  // Paths are a paste of their own, and each paste gets a moment to land before the next key.
  const pause = (ms) => new Promise((r) => setTimeout(r, ms));
  if (paths.length) { t.term.paste(quotePaths(paths)); await pause(250); }
  if (text) { t.term.paste(text); await pause(60); }
  typeKeys(t, '\r');
}

/** Alt+K: move between box and terminal (showing the box if hidden); with Shift: hide or show it. */
function toggleComposer(hide) {
  if (TOUCH || currentSession()?.kind !== 'claude') { toast('Open a Claude session first'); return; }
  const shown = composerShown();
  if (hide || !shown) {
    localStorageSet('composer', shown ? '0' : '1');
    showComposer();
  }
  if (composerShown() && document.activeElement !== $('#cx-text')) $('#cx-text').focus();
  else openTerminal();
}

{
  const form = $('#composer'), text = $('#cx-text');
  new ResizeObserver(() => document.body.style.setProperty('--cx-h', form.offsetHeight + 'px')).observe(form);
  text.addEventListener('input', () => { recall = -1; cameFromTerminal = false; draftOf(composerFor).text = text.value; growComposer(); saveDrafts(); $('#cx-suggest').hidden = !suggestion || !!text.value; });
  $('#cx-suggest').onclick = takeSuggestion;
  form.addEventListener('submit', (e) => { e.preventDefault(); sendComposer(false); text.focus(); });
  // Clicking anywhere in the box puts the cursor in the text.
  $('#cx-box').addEventListener('click', (e) => { if (!e.target.closest('button, textarea')) text.focus(); });
  $('#cx-stop').onclick = () => { typeKeys(terms.get(current), '\x1b'); text.focus(); };
  $('#cx-mode').onclick = () => { typeKeys(terms.get(current), '\x1b[Z'); text.focus(); };
  $('#cx-answer').onclick = openTerminal;
  text.addEventListener('focus', () => { if (peek) { peek = false; layoutChat(); } });
  $('#cx-hide').onclick = () => toggleComposer(true);
  $('#cx-show').onclick = () => toggleComposer(false);
  $('#cx-attach').onclick = () => $('#cx-pick').click();
  $('#cx-pick').onchange = async (e) => { const files = [...e.target.files]; e.target.value = ''; text.focus(); if (files.length) await uploadFiles(files); };
  text.addEventListener('keydown', (e) => {
    if (e.isComposing || e.altKey || e.metaKey) return;
    const t = terms.get(current);
    if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); sendComposer(e.ctrlKey); return; }
    if (e.key === 'Tab' && e.shiftKey) { e.preventDefault(); typeKeys(t, '\x1b[Z'); return; }
    if ((e.key === 'Tab' || e.key === 'ArrowRight') && !e.shiftKey && !e.ctrlKey && takeSuggestion()) { e.preventDefault(); return; }
    if (e.key === 'Escape' && currentSession()?.status === 'working') { e.preventDefault(); typeKeys(t, '\x1b'); return; }
    if (!text.value && (e.key === '/' || e.key === '!') && currentSession()?.status !== 'waiting') {
      e.preventDefault();
      if (typeKeys(t, e.key)) openTerminal();
      return;
    }
    const c = chatOf(currentSession());
    if (c && (e.key === 'PageUp' || e.key === 'PageDown')) {
      e.preventDefault();
      c.el.scrollBy({ top: (e.key === 'PageUp' ? -0.85 : 0.85) * c.el.clientHeight });
      return;
    }
    const list = sentPrompts.get(composerFor) || [];
    if ((e.key === 'ArrowUp' || e.key === 'ArrowDown') && list.length && (!text.value || recall >= 0)) {
      const i = recall < 0 ? list.length : recall;
      const next = i + (e.key === 'ArrowUp' ? -1 : 1);
      if (next < 0 || (recall < 0 && e.key === 'ArrowDown')) return;
      e.preventDefault();
      recall = next < list.length ? next : -1;
      setComposerText(recall < 0 ? '' : list[recall]);
      saveDrafts();
    }
  });
}

// ------------------------------------------------------------ chat view (over a Claude session's terminal)

// The conversation as text, read from Claude Code's transcript (server: chat.rs). The terminal
// keeps running underneath, and shows below the chat for what only it can do: answering
// questions and permissions, and Claude's / menus.
const chats = new Map(); // session id -> { sid, next, el, body, tools, group, pending, items, isNew, ready }
let peek = false;        // the user asked for the terminal
let cameFromTerminal = false; // focus was moved to the box when the terminal was covered again
let chatTimer = null;

/** The session's chat, when it is to be shown: needs the prompt box, since the terminal is covered. */
function chatOf(s) {
  if (!s || !composerShown() || localStorageGet('chat') === '0') return null;
  const c = chats.get(s.id);
  if (!c || c.sid !== s.claude_sid) return null;
  // No messages yet: once Claude shows its prompt, so start-up questions stay visible.
  const b = terms.get(s.id)?.term.buffer.active;
  if (c.isNew && !c.ready && b && promptRow(b) >= 0) c.ready = true;
  return c.items || c.ready ? c : null;
}

/** Show chat, terminal or both, for the current session's state. */
function layoutChat() {
  const s = currentSession(), c = chatOf(s), b = document.body.classList;
  for (const [id, x] of chats) {
    if (!state.sessions.some((y) => y.id === id)) { x.el.remove(); chats.delete(id); } else x.el.hidden = x !== c;
  }
  const split = !!c && (peek || s.status === 'waiting');
  const was = [b.contains('chat'), b.contains('chat-split')];
  b.toggle('chat', !!c);
  b.toggle('chat-split', split);
  $('#cx-view').hidden = !composerShown() || !(chats.get(current)?.items || chats.get(current)?.ready);
  $('#cx-view').textContent = c ? 'Terminal view' : 'Chat view';
  if (c) {
    c.busy.hidden = s.status !== 'working';
    c.empty.hidden = c.items > 0 || c.pending.length > 0;
    for (const p of c.pending) {
      const lost = s.status === 'idle' && Date.now() - p.at > 8000;
      p.label.textContent = lost ? 'Not received yet: look in the terminal' : s.status === 'working' ? 'Queued' : 'Sending…';
    }
  }
  if (was[0] === !!c && was[1] === split) return;
  const t = terms.get(current);
  if (t) { safeFit(t); t.term.scrollToBottom(); }
  if (c) toBottom(c);
  const inTerm = t?.el.contains(document.activeElement);
  if (c && !split && inTerm) { $('#cx-text').focus(); cameFromTerminal = true; }
  // The next question of a series: go on answering in the terminal.
  else if (split && s.status === 'waiting' && cameFromTerminal && document.activeElement === $('#cx-text')) t?.term.focus();
}

/** Put the user in the terminal, showing it if the chat covers it. */
function openTerminal() {
  peek = true;
  layoutChat();
  terms.get(current)?.term.focus();
}

const atBottom = (c) => c.el.scrollHeight - c.el.scrollTop - c.el.clientHeight < 60;
function toBottom(c) { c.el.scrollTop = c.el.scrollHeight; }

function makeChat(s) {
  chats.get(s.id)?.el.remove();
  const body = el('div', { class: 'cv-body' });
  const empty = el('div', { class: 'cv-empty' }, el('b', {}, 'New conversation'), el('div', { class: 'cv-dim' }, s.cwd));
  const busy = el('div', { class: 'cv-busy' }, el('i'), 'Working…');
  const node = el('div', { class: 'cv', tabindex: '-1' }, el('div', { class: 'cv-col' }, empty, body, busy));
  node.hidden = true;
  $('#chat').append(node);
  const c = { sid: s.claude_sid, next: 0, el: node, body, busy, empty, isNew: false, ready: false, tools: new Map(), group: null, pending: [], items: 0 };
  chats.set(s.id, c);
  return c;
}

async function pollChat() {
  clearTimeout(chatTimer);
  const s = currentSession();
  if (s?.claude_sid && !document.hidden && composerShown() && localStorageGet('chat') !== '0') {
    let c = chats.get(s.id);
    if (!c || c.sid !== s.claude_sid) c = makeChat(s);
    try { await loadChat(s, c); } catch { /* an older hub, or not reachable: the terminal shows */ }
    layoutChat();
  }
  clearTimeout(chatTimer);
  chatTimer = setTimeout(pollChat, 1000);
}

async function loadChat(s, c, all) {
  if (c.loading) return;
  c.loading = true;
  try {
    const r = await fetch(onHub(`/api/chat?sid=${encodeURIComponent(c.sid)}&from=${all ? 0 : c.next}&all=${!!all}`, hubOf(s.id)));
    // The transcript is made with the first message. (An older hub answers 404 without this text.)
    if (r.status === 404) c.isNew = await r.text() === 'no transcript';
    if (!r.ok) return;
    const chunk = await r.json();
    const stick = atBottom(c) || !c.items;
    const fromEnd = c.el.scrollHeight - c.el.scrollTop;
    if (chunk.reset || all) { c.body.replaceChildren(); c.tools.clear(); c.group = null; c.items = 0; }
    c.next = chunk.next;
    if (chunk.skipped) {
      c.body.append(el('button', { class: 'cv-older', onclick: () => loadChat(s, c, true) }, `Show ${chunk.skipped} earlier items`));
    }
    for (const i of chunk.items) addItem(c, i);
    c.items += chunk.items.length;
    if (all) c.el.scrollTop = c.el.scrollHeight - fromEnd;
    else if (stick && chunk.items.length) { layoutChat(); toBottom(c); }
  } finally { c.loading = false; }
}

/** Append to the conversation, above messages that are still on their way. */
function put(c, node) {
  c.body.insertBefore(node, c.pending[0]?.node || null);
  return node;
}

function addItem(c, i) {
  if (i.k === 'result') { addResult(c, i); return; }
  if (i.k === 'tool') { addTool(c, i); return; }
  c.group = null;
  if (i.k === 'user') {
    const n = c.pending.findIndex((p) => p.text.trim() === i.text.trim());
    for (const p of c.pending.splice(0, n < 0 ? Math.min(1, c.pending.length) : n + 1)) p.node.remove();
    put(c, el('div', { class: 'cv-user' }, i.text, i.images ? el('div', { class: 'cv-dim' }, `${i.images} image${i.images > 1 ? 's' : ''}`) : null));
  } else if (i.k === 'text') {
    const node = put(c, el('div', { class: `cv-text${i.error ? ' err' : ''}` }));
    node.innerHTML = i.text; // made safe by the server (chat.rs, markdown)
    dressText(node);
  } else put(c, el('div', { class: 'cv-note' }, i.text));
}

/** Code gets a copy button, and file names open the preview. */
function dressText(node) {
  for (const pre of node.querySelectorAll('pre')) {
    const code = pre.textContent;
    const wrap = el('div', { class: 'cv-code' });
    pre.replaceWith(wrap);
    wrap.append(pre, el('button', { class: 'icon', title: 'Copy', onclick: async () => {
      try { await navigator.clipboard.writeText(code); toast('Copied'); } catch (e) { toast(`Copy failed: ${e.message}`, true); }
    } }, 'Copy'));
  }
  for (const t of node.querySelectorAll('table')) { const w = el('div', { class: 'cv-table' }); t.replaceWith(w); w.append(t); }
  for (const code of node.querySelectorAll('code')) {
    if (code.closest('pre, a')) continue;
    const path = code.textContent.replace(/:\d+(:\d+)?$/, '');
    if ([...path.matchAll(FILE_RE)].some((m) => m[0] === path)) code.dataset.path = path;
  }
  for (const a of node.querySelectorAll('a')) {
    const href = a.getAttribute('href') || '';
    if (href.startsWith('hubfile:')) {
      let path = href.slice(8);
      try { path = decodeURIComponent(path); } catch { }
      a.removeAttribute('href');
      if (!path.startsWith('#')) a.dataset.path = path.replace(/#.*$/, '').replace(/:\d+(:\d+)?$/, '');
    } else { a.target = '_blank'; a.rel = 'noopener noreferrer'; }
  }
}

const TOOL_WORDS = {
  Bash: ['Ran', 'command'], PowerShell: ['Ran', 'command'], Edit: ['Edited', 'file'], Write: ['Wrote', 'file'],
  Read: ['Read', 'file'], Grep: ['Searched', 'time'], Glob: ['Searched', 'time'], WebSearch: ['Searched the web', 'time'],
  Agent: ['Started', 'agent'], Task: ['Started', 'agent'],
};

/** "Ran 3 commands, edited 1 file": what a run of tool calls did. */
function toolSummary({ names, failed }) {
  const n = new Map();
  for (const name of names) {
    const w = (TOOL_WORDS[name] || ['Used', 'tool']).join('|');
    n.set(w, (n.get(w) || 0) + 1);
  }
  const text = [...n].map(([w, k]) => { const [verb, noun] = w.split('|'); return `${verb} ${k} ${noun}${k > 1 ? 's' : ''}`; }).join(', ').toLowerCase();
  return text[0].toUpperCase() + text.slice(1) + (failed ? ` (${failed} failed)` : '');
}

function addTool(c, i) {
  if (!c.group) {
    const sum = el('span', {}), last = el('span', { class: 'cv-dim' });
    const node = put(c, el('details', { class: 'cv-tools' }, el('summary', {}, sum, last)));
    c.group = { node, sum, last, names: [], failed: 0 };
  }
  const g = c.group;
  g.names.push(i.name);
  g.sum.textContent = toolSummary(g);
  const name = i.name.replace(/^mcp__(?:claude_ai_)?(.+?)__/, '$1: ');
  const title = /^(Edit|Write|Read)$/.test(i.name) ? i.title.split(/[\\/]/).pop() : i.title;
  g.last.textContent = title;
  const lines = (text, cls) => text ? text.replace(/\n$/, '').split('\n').map((l) => el('div', { class: cls }, l || ' ')) : [];
  const node = el('details', { class: 'cv-tool' },
    el('summary', { title: i.title }, el('b', {}, name), ' ', el('span', { class: 'cv-dim' }, title)),
    i.input ? el('pre', {}, i.input) : null,
    i.old || i.new ? el('pre', { class: 'cv-diff' }, ...lines(i.old, 'd'), ...lines(i.new, 'a')) : null);
  g.node.append(node);
  c.tools.set(i.id, { node, group: g });
}

function addResult(c, i) {
  const t = c.tools.get(i.id);
  if (!t) return;
  if (i.text) t.node.append(el('pre', { class: i.error ? 'cv-out err' : 'cv-out' }, i.text));
  if (i.error) {
    t.node.classList.add('failed');
    t.group.failed++;
    t.group.sum.textContent = toolSummary(t.group);
  }
}

/** Show a message as sent before Claude Code has it in the transcript. */
function addPending(id, text) {
  const c = chatOf(state.sessions.find((s) => s.id === id));
  if (!c) return;
  const label = el('div', { class: 'cv-dim' }, 'Sending…');
  const node = el('div', { class: 'cv-user pending' }, text, label);
  c.body.append(node);
  c.pending.push({ text, node, label, at: Date.now() });
  toBottom(c);
}

$('#chat').addEventListener('click', (e) => {
  const path = e.target.closest('[data-path]')?.dataset.path;
  if (path) { e.preventDefault(); preview(slashes(path, hubOf(current)), sessionCwd(current)); }
});
$('#cx-view').onclick = () => toggleChat();

/** Alt+L: chat or terminal only. */
function toggleChat() {
  if (!composerShown()) { toast('The chat view needs the prompt box (Alt+K)'); return; }
  localStorageSet('chat', localStorageGet('chat') === '0' ? '1' : '0');
  peek = false;
  layoutChat();
  pollChat();
  focusSession();
}
document.addEventListener('visibilitychange', () => { if (!document.hidden) pollChat(); });
pollChat();

// ------------------------------------------------------------ compose bar (touch devices)

// Target: the last tapped terminal (main or its shell drawer) if it is on screen, else the session.
function composeTarget() {
  if (lastFocused && lastFocused.el.classList.contains('shown') && terms.get(lastFocused.id) === lastFocused) return lastFocused;
  return terms.get(current);
}
if (TOUCH) {
  document.body.classList.add('touch');
  const form = $('#compose'), text = $('#cb-text');
  form.hidden = false;
  new ResizeObserver(() => document.body.style.setProperty('--cb-h', form.offsetHeight + 'px')).observe(form);
  const KEYS = { esc: '\x1b', tab: '\t', stab: '\x1b[Z', up: '\x1b[A', down: '\x1b[B', enter: '\r', ctrlc: '\x03' };
  const send = (s) => { const t = composeTarget(); if (t) { t.typedAt = Date.now(); sendInput(t, enc.encode(s)); } };
  const grow = () => { text.style.height = 'auto'; text.style.height = text.scrollHeight + 'px'; };
  text.addEventListener('input', grow);
  // Keep the phone keyboard up: don't let the buttons take focus from the text box.
  for (const b of form.querySelectorAll('button')) b.addEventListener('pointerdown', (e) => e.preventDefault());
  $('#cb-keys').addEventListener('click', (e) => { const k = e.target.closest('button')?.dataset.key; if (k) send(KEYS[k]); });
  form.addEventListener('submit', (e) => {
    e.preventDefault();
    const t = composeTarget(), v = text.value;
    if (!t) return;
    if (v) t.term.paste(v); // bracketed paste when the app asks for it, so newlines don't submit early
    // Give the app a moment to take the paste before Enter.
    setTimeout(() => send('\r'), v ? 60 : 0);
    text.value = ''; grow();
  });
  text.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); form.requestSubmit(); }
  });
}

// ------------------------------------------------------------ editor (Monaco, VS Code's editor)

// Loaded from the CDN on first use; workers come from there too (via a data: URL that imports them).
const MONACO = 'https://cdn.jsdelivr.net/npm/monaco-editor@0.52.2/min';
const SCRATCH = '~/.cache/claude-hub/scratch';
const FORMATS = [
  ['json', 'JSON'], ['md', 'Markdown'], ['yaml', 'YAML'], ['txt', 'Plain text'], ['toml', 'TOML'],
  ['xml', 'XML'], ['csv', 'CSV'], ['html', 'HTML'], ['sh', 'Shell'], ['ps1', 'PowerShell'], ['py', 'Python'],
  ['js', 'JavaScript'], ['ts', 'TypeScript'], ['rs', 'Rust'], ['cs', 'C#'], ['sql', 'SQL'], ['kql', 'KQL'],
];
const draftDirs = new Map(); // draft path -> folder to suggest on Save as (the Files page folder it was made from)
const docs = new Map(); // `${hub}|${path}` -> {model, path, hub, mtime, saved} (models keep unsaved edits across panel switches)
let monacoLoad;

function loadMonaco() {
  monacoLoad ??= new Promise((resolve, reject) => {
    const worker = `self.MonacoEnvironment={baseUrl:'${MONACO}/'};importScripts('${MONACO}/vs/base/worker/workerMain.js');`;
    window.MonacoEnvironment = { getWorkerUrl: () => `data:text/javascript;charset=utf-8,${encodeURIComponent(worker)}` };
    const s = el('script', { src: `${MONACO}/vs/loader.js` });
    s.onload = () => {
      window.require.config({ paths: { vs: `${MONACO}/vs` } });
      window.require(['vs/editor/editor.main'], () => { setupMonaco(window.monaco); resolve(window.monaco); }, reject);
    };
    s.onerror = () => { monacoLoad = null; reject(new Error('Could not load the editor from cdn.jsdelivr.net')); };
    document.head.append(s);
  });
  return monacoLoad;
}

function setupMonaco(monaco) {
  // Syntax validation; $schema files are validated against schemas the hub fetches (useSchema).
  monaco.languages.json.jsonDefaults.setDiagnosticsOptions({ validate: true, enableSchemaRequest: false, allowComments: false, schemas: [] });
  monaco.editor.defineTheme('hub', {
    base: 'vs-dark', inherit: true, rules: [],
    colors: { 'editor.background': '#15171c', 'editorGutter.background': '#15171c', 'minimap.background': '#1a1c22' },
  });
}

const isScratch = (path) => /\/\.cache\/claude-hub\/scratch\/[^/]+$/.test(path);
/** "1734350000-name.json" (scratch file) -> "name.json". */
const draftName = (path) => path.split('/').pop().replace(/^\d+-[0-9a-f]+-/, '');

function canEdit(path) {
  const ext = (path.split('.').pop() || '').toLowerCase();
  return !new RegExp(`^(${IMAGE}|${VIDEO}|${AUDIO}|pdf)$`).test(ext) || ext === 'svg';
}

async function editFetch(method, path, cwd, hub, body) {
  const q = new URLSearchParams({ path });
  if (cwd) q.set('cwd', cwd);
  const r = await fetch(onHub(`/api/edit?${q}`, hub), {
    method,
    headers: body ? { 'Content-Type': 'application/json' } : {},
    body: body ? JSON.stringify(body) : undefined,
  });
  if (r.status === 409) return { conflict: (await r.json()).conflict };
  if (!r.ok) throw new Error((await r.text()) || r.statusText);
  return r.status === 204 ? null : r.json();
}

const schemas = new Map(); // schema URL -> {schema, files: Set(model URI)}

/** Fetch schema `url` and the schemas it $refs (the editor cannot fetch them itself). */
async function loadSchema(url, hub, depth = 0) {
  if (schemas.has(url) || schemas.size > 30) return;
  const entry = { files: new Set() };
  schemas.set(url, entry);
  try {
    const r = await fetch(onHub(`/api/schema?${new URLSearchParams({ url })}`, hub));
    if (!r.ok) throw new Error(await r.text());
    entry.schema = await r.json();
  } catch (err) { schemas.delete(url); if (depth === 0) throw err; return; }
  const refs = new Set();
  const walk = (v) => {
    if (Array.isArray(v)) v.forEach(walk);
    else if (v && typeof v === 'object') for (const [k, x] of Object.entries(v)) {
      if (k === '$ref' && typeof x === 'string' && !x.startsWith('#')) {
        try { const u = new URL(x.split('#')[0], url); if (u.protocol === 'https:') refs.add(u.href); } catch { /* not a URL */ }
      }
      else walk(x);
    }
  };
  walk(entry.schema);
  if (depth < 3) await Promise.all([...refs].map((ref) => loadSchema(ref, hub, depth + 1)));
}

/** Validate JSON model `d` against its "$schema" (fetched by the hub: most schema hosts send no CORS headers). */
async function useSchema(d) {
  if (d.model.isDisposed() || d.model.getLanguageId() !== 'json') return;
  const url = /"\$schema"\s*:\s*"(https:\/\/[^"]+)"/.exec(d.model.getValue())?.[1];
  const uri = d.model.uri.toString();
  if (url === d.schemaUrl) return;
  for (const s of schemas.values()) s.files.delete(uri);
  d.schemaUrl = url;
  if (url && !schemas.has(url)) {
    try { await loadSchema(url, d.hub); } catch (err) { toast(`Schema ${url}: ${err.message}`, true); d.schemaUrl = null; return; }
  }
  if (url) schemas.get(url).files.add(uri);
  window.monaco.languages.json.jsonDefaults.setDiagnosticsOptions({
    ...window.monaco.languages.json.jsonDefaults.diagnosticsOptions,
    schemas: [...schemas].filter(([, s]) => s.schema).map(([u, s]) => ({ uri: u, fileMatch: [...s.files], schema: s.schema })),
  });
}

const dirty = (d) => d.model.getAlternativeVersionId() !== d.saved;

/** Remove the editor in `body` (its model, with any unsaved edits, stays in `docs`). */
function closeEditor(body) {
  body._ed?.dispose();
  body._ed = null;
  body.classList.remove('editing');
}

/** Open `path` in the editor inside `body` (side panel or Files page preview). */
async function openEditor(body, path, cwd, hub = '') {
  closeEditor(body);
  body.classList.add('editing');
  body.replaceChildren(el('div', { class: 'msg' }, 'Loading editor…'));
  const token = (body._edToken = {});
  let monaco, file;
  try {
    [monaco, file] = await Promise.all([loadMonaco(), editFetch('GET', path, cwd, hub)]);
  } catch (err) {
    if (body._edToken === token) body.replaceChildren(el('div', { class: 'msg' }, err.message));
    return;
  }
  if (body._edToken !== token) return; // something else was opened meanwhile
  const key = `${hub}|${file.path}`;
  let d = docs.get(key);
  if (!d || d.model.isDisposed()) {
    const uri = monaco.Uri.from({ scheme: 'file', authority: hub ? `hub-${hub}` : '', path: file.path.startsWith('/') ? file.path : `/${file.path}` });
    const model = monaco.editor.getModel(uri) || monaco.editor.createModel(file.text, undefined, uri);
    model.detectIndentation(true, 4);
    d = { model, path: file.path, hub, mtime: file.mtime, saved: model.getAlternativeVersionId() };
    docs.set(key, d);
    model.onDidChangeContent(() => onDocChange(d));
  } else if (!dirty(d) && d.mtime !== file.mtime) {
    reloadDoc(d, file);
  }

  const status = el('span', { class: 'ed-status' });
  const json = d.model.getLanguageId() === 'json';
  const bar = el('div', { class: 'ed-bar' },
    status,
    json ? el('button', { title: 'Sort object keys recursively (also in the F1 command palette)', onclick: () => sortKeys(ed) }, 'Sort keys') : null,
    el('button', { title: 'Reload from disk (drops unsaved changes)', onclick: () => reloadFromDisk(d, ed) }, 'Reload'),
    el('button', { class: 'primary', title: isScratch(d.path) ? 'Save as… (Ctrl+S)' : 'Save (Ctrl+S)', onclick: () => saveDoc(d, ed) },
      isScratch(d.path) ? 'Save as…' : 'Save'));
  const host = el('div', { class: 'ed-host' });
  body.replaceChildren(bar, host);
  const ed = monaco.editor.create(host, {
    model: d.model, theme: 'hub', automaticLayout: true, fontSize: 13,
    fontFamily: '"JetBrains Mono", "Cascadia Mono", "Cascadia Code", Consolas, "DejaVu Sans Mono", monospace', scrollBeyondLastLine: false,
    minimap: { enabled: true }, renderWhitespace: 'selection', bracketPairColorization: { enabled: true },
  });
  body._ed = ed;
  ed._status = status;
  ed.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyS, () => saveDoc(d, ed));
  ed.addCommand(monaco.KeyMod.Alt | monaco.KeyCode.KeyC, newFile); // instead of find's "match case"
  useSchema(d);
  if (json) ed.addAction({ id: 'hub.sortKeys', label: 'Sort JSON keys', contextMenuGroupId: '1_modification', run: () => sortKeys(ed) });
  // Pick up changes made on disk meanwhile (e.g. by Claude) while there are no unsaved edits.
  ed.onDidFocusEditorText(async () => {
    if (dirty(d) || isScratch(d.path)) return;
    try {
      const f = await editFetch('GET', d.path, undefined, d.hub);
      if (f.mtime !== d.mtime && !dirty(d)) { reloadDoc(d, f); toast('Reloaded: the file changed on disk'); }
    } catch { /* keep what we have */ }
  });
  showStatus(d, ed);
  ed.focus();
}

function reloadDoc(d, file) {
  d.model.pushEditOperations([], [{ range: d.model.getFullModelRange(), text: file.text }], () => null);
  d.model.pushStackElement();
  d.mtime = file.mtime;
  d.saved = d.model.getAlternativeVersionId();
}

async function reloadFromDisk(d, ed) {
  if (dirty(d) && !await ask({ title: 'Drop unsaved changes?', text: `Reload ${d.path.split('/').pop()} from disk.`, ok: 'Reload', danger: true })) return;
  try { reloadDoc(d, await editFetch('GET', d.path, undefined, d.hub)); } catch (err) { toast(err.message, true); }
  showStatus(d, ed);
}

function showStatus(d, ed, error) {
  const s = ed?._status;
  if (!s) return;
  s.classList.toggle('err', !!error);
  s.classList.toggle('dirty', !error && dirty(d));
  if (error) s.textContent = error;
  else if (isScratch(d.path)) s.textContent = `Draft ${draftName(d.path)} · kept in scratch until saved`;
  else s.textContent = dirty(d) ? '● Unsaved changes' : 'Saved';
  s.title = d.path;
}

function editorsOf(d) {
  return [$('#pv-body')._ed, $('#fx-body')._ed].filter((e) => e && e.getModel() === d.model);
}

function onDocChange(d) {
  for (const ed of editorsOf(d)) showStatus(d, ed);
  clearTimeout(d.schemaTimer);
  d.schemaTimer = setTimeout(() => useSchema(d), 800);
  // Drafts are written to the scratch folder as you type.
  if (isScratch(d.path)) {
    clearTimeout(d.autosave);
    d.autosave = setTimeout(async () => {
      try {
        const r = await editFetch('PUT', d.path, undefined, d.hub, { text: d.model.getValue(), mtime: d.mtime, force: true });
        d.mtime = r.mtime;
      } catch (err) { for (const ed of editorsOf(d)) showStatus(d, ed, `Draft not saved: ${err.message}`); }
    }, 600);
  }
}

async function saveDoc(d, ed) {
  if (d.model.getLanguageId() === 'json') await ed.getAction('editor.action.formatDocument')?.run();
  if (isScratch(d.path)) return saveDraftAs(d, ed);
  const text = d.model.getValue();
  const version = d.model.getAlternativeVersionId();
  try {
    let r = await editFetch('PUT', d.path, undefined, d.hub, { text, mtime: d.mtime });
    if (r.conflict) {
      const ok = await ask({ title: 'File changed on disk', text: `${d.path} was changed since you opened it (maybe by Claude). Overwrite it with your version?\nCancel keeps your edits; Reload shows the disk version.`, ok: 'Overwrite', danger: true });
      ed.focus();
      if (!ok) return;
      r = await editFetch('PUT', d.path, undefined, d.hub, { text, mtime: d.mtime, force: true });
    }
    d.mtime = r.mtime;
    d.saved = version;
    showStatus(d, ed);
  } catch (err) { showStatus(d, ed, `Save failed: ${err.message}`); }
}

/** Save a draft under a real name, then continue editing that file. */
async function saveDraftAs(d, ed) {
  const dir = draftDirs.get(d.path) || sessionCwd(current);
  let target = await ask({ title: 'Save as', text: 'Path on ' + (hubInfo(d.hub).name || 'this machine') + ' (~ and relative to the session folder work).', value: `${dir.replace(/\/$/, '')}/${draftName(d.path)}`, ok: 'Save' });
  ed.focus();
  if (!target?.trim()) return;
  target = target.trim();
  const cwd = sessionCwd(current);
  try {
    let r = await editFetch('PUT', target, cwd, d.hub, { text: d.model.getValue(), mtime: null });
    if (r.conflict) {
      if (!await ask({ title: 'File exists', text: `${target} already exists. Replace it?`, ok: 'Replace', danger: true })) { ed.focus(); return; }
      r = await editFetch('PUT', target, cwd, d.hub, { text: d.model.getValue(), mtime: null, force: true });
    }
    clearTimeout(d.autosave);
    await editFetch('DELETE', d.path, undefined, d.hub).catch(() => {});
    docs.delete(`${d.hub}|${d.path}`);
    d.model.dispose();
    // The panel now shows the saved file (in place of the draft).
    const h = pvh();
    const at = h.list.findIndex((x) => x.path === d.path);
    if (at >= 0) h.list.splice(at, 1);
    pushPreview(h, r.path, undefined, d.hub, true);
    showPreview();
    toast(`Saved ${r.path}`);
  } catch (err) { showStatus(d, ed, `Save failed: ${err.message}`); }
}

function sortKeys(ed) {
  const model = ed.getModel();
  let value;
  try { value = JSON.parse(model.getValue()); } catch (err) { toast(`Not valid JSON: ${err.message}`, true); return; }
  const sort = (v) => Array.isArray(v) ? v.map(sort)
    : v && typeof v === 'object' ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, sort(v[k])])) : v;
  const { insertSpaces, tabSize } = model.getOptions();
  const text = JSON.stringify(sort(value), null, insertSpaces ? tabSize : '\t') + (model.getValue().endsWith('\n') ? '\n' : '');
  ed.pushUndoStop();
  ed.executeEdits('sort-keys', [{ range: model.getFullModelRange(), text }]);
  ed.pushUndoStop();
}

// Leaving with unsaved edits (drafts are on disk already).
window.addEventListener('beforeunload', (e) => {
  for (const d of docs.values()) if (!d.model.isDisposed() && !isScratch(d.path) && dirty(d)) { e.preventDefault(); return; }
});

// ---- New file (Alt+C): a draft in the scratch folder, opened in the side panel.

$('#nf-format').replaceChildren(...FORMATS.map(([ext, label]) => el('option', { value: ext }, `${label} (.${ext})`)));

function newFile() {
  const d = $('#newfile');
  if (d.open) return;
  $('#nf-format').value = localStorageGet('newFormat') || 'json';
  $('#nf-name').value = '';
  d.returnValue = '';
  d._dir = page === 'files' ? fx.path : undefined; // from the Files page: save there by default
  d.showModal();
  $('#nf-format').focus();
}
$('#newfile-nav').onclick = newFile;
$('#newfile').addEventListener('close', async () => {
  const d = $('#newfile');
  if (d.returnValue !== 'ok') { terms.get(current)?.term.focus(); return; }
  const ext = $('#nf-format').value;
  localStorageSet('newFormat', ext);
  const base = ($('#nf-name').value.trim() || 'untitled').replace(new RegExp(`\\.${ext}$`), '').replace(/[^\w.-]+/g, '_');
  const hub = hubOf(current);
  const path = `${SCRATCH}/${Math.floor(Date.now() / 1000)}-${Math.random().toString(16).slice(2, 6)}-${base}.${ext}`;
  try {
    const r = await editFetch('PUT', path, undefined, hub, { text: '', mtime: null });
    if (page) closePage();
    if (d._dir) draftDirs.set(r.path, d._dir);
    pushPreview(pvh(), r.path, undefined, hub, true);
    showPreview();
  } catch (err) { toast(err.message, true); }
});
