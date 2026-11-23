// harness Mac app: the page. It draws the model the Rust side sends (`model` events),
// shows the selected session in xterm.js fed by the attach stream, and forwards clicks
// and keys. Rules (order, grouping, selection, notifications) live in Rust.
'use strict';

const { invoke, Channel } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

let model = null;
let page = 'sessions'; // or 'mcp'
let renaming = null; // { id, where: 'list' | 'header' } while a name is being edited

// ---------------------------------------------------------------------------------------
// The terminal view

const term = new Terminal({
  fontFamily: 'Menlo, "SF Mono", Monaco, monospace',
  fontSize: 13,
  lineHeight: 1.0,
  scrollback: 12000,
  cursorBlink: true,
  allowProposedApi: true,
  macOptionIsMeta: false,
  macOptionClickForcesSelection: true,
  rightClickSelectsWord: false,
  // Claude Code and Codex switch on the kitty keyboard protocol when the terminal has it.
  vtExtensions: { kittyKeyboard: true },
  theme: {
    background: '#0f1115', foreground: '#d8dee6', cursor: '#d8dee6', cursorAccent: '#0f1115',
    selectionBackground: '#3a5a8c',
    black: '#1b1f27', red: '#f85149', green: '#3fb950', yellow: '#d29922', blue: '#58a6ff',
    magenta: '#bc8cff', cyan: '#39c5cf', white: '#c9d1d9',
    brightBlack: '#6e7681', brightRed: '#ff7b72', brightGreen: '#56d364', brightYellow: '#e3b341',
    brightBlue: '#79c0ff', brightMagenta: '#d2a8ff', brightCyan: '#56d4dd', brightWhite: '#f0f6fc',
  },
});
const fit = new FitAddon.FitAddon();
term.loadAddon(fit);
term.loadAddon(new Unicode11Addon.Unicode11Addon());
term.unicode.activeVersion = '11';
term.loadAddon(new WebLinksAddon.WebLinksAddon((ev, uri) => {
  if (ev.metaKey) invoke('open_url', { url: uri });
}));
term.open($('term'));
try {
  const gl = new WebglAddon.WebglAddon();
  gl.onContextLoss(() => gl.dispose());
  term.loadAddon(gl);
} catch (e) { /* the DOM renderer is fine */ }
fit.fit();

// ⌘ shortcuts belong to the app (menus, copy/paste), everything else to the session.
term.attachCustomKeyEventHandler((e) => !e.metaKey);

let attached = null;     // session id whose stream feeds the view
let streamOpen = false;
let attachGen = 0;
let sentSize = {};       // id -> "cols x rows" last sent

// Keys typed go out in order, batched while a send is in flight.
const enc = new TextEncoder();
let pending = [];
let sending = false;
function sendBytes(bytes) {
  if (!attached || !streamOpen) return;
  pending.push(bytes);
  pump();
}
async function pump() {
  if (sending) return;
  sending = true;
  while (pending.length) {
    const n = pending.reduce((a, b) => a + b.length, 0);
    const buf = new Uint8Array(n);
    let o = 0;
    for (const b of pending) { buf.set(b, o); o += b.length; }
    pending = [];
    try { await invoke('input', buf, { headers: { 'x-session': attached || '' } }); } catch (e) { console.warn(e); }
  }
  sending = false;
}
term.onData((d) => sendBytes(enc.encode(d)));
term.onBinary((d) => sendBytes(Uint8Array.from(d, (c) => c.charCodeAt(0) & 255)));

async function attach(id) {
  const gen = ++attachGen;
  attached = id;
  streamOpen = false;
  pending = [];
  term.reset();
  fit.fit();
  sentSize[id] = `${term.cols}x${term.rows}`;
  const output = new Channel();
  output.onmessage = (data) => {
    if (gen !== attachGen) return;
    term.write(data instanceof ArrayBuffer ? new Uint8Array(data) : Uint8Array.from(data));
  };
  try {
    await invoke('attach', { id, cols: term.cols, rows: term.rows, output });
    if (gen === attachGen) { streamOpen = true; setBanner(null); }
  } catch (e) {
    if (gen === attachGen && e !== 'superseded') {
      attached = null;
      setBanner(`Couldn't open this session: ${e}`, [], true);
    }
  }
  if (gen === attachGen && page === 'sessions' && !isTyping()) term.focus();
}

function detach() {
  attachGen++;
  attached = null;
  streamOpen = false;
  invoke('detach');
}

// A session that isn't running: its last screen, read-only.
async function showSaved(id) {
  detach();
  term.reset();
  try {
    const snap = await invoke('screen', { id });
    if (model?.list.selected === id) term.write(snap.formatted);
  } catch (e) { /* nothing saved */ }
}

function isTyping() {
  const a = document.activeElement;
  return a && (a.tagName === 'INPUT' || a.tagName === 'TEXTAREA' || a.tagName === 'SELECT');
}

// The session follows the view's size.
let resizeTimer = null;
function sendSize(force) {
  fit.fit();
  if (!attached || !streamOpen) return;
  const size = `${term.cols}x${term.rows}`;
  if (!force && sentSize[attached] === size) return;
  sentSize[attached] = size;
  invoke('resize', { id: attached, cols: term.cols, rows: term.rows }).catch(() => {});
}
new ResizeObserver(() => {
  clearTimeout(resizeTimer);
  resizeTimer = setTimeout(() => sendSize(false), 40);
}).observe($('term-wrap'));
// Coming back to the app: if the session was resized elsewhere (the terminal dashboard),
// it's sized to this view again.
window.addEventListener('focus', () => sendSize(true));
// The window was closed (the app keeps running in the Dock): let go of the session, so
// it counts as unwatched; take it back when the window comes back.
let windowShown = true;
listen('window-hidden', () => { windowShown = false; if (attached) detach(); });
listen('window-shown', () => { windowShown = true; syncView(true); });

// ---------------------------------------------------------------------------------------
// Drawing the model

function render(m) {
  const prev = model;
  model = m;
  renderList();
  renderMarks();
  renderHeader();
  renderMcpBar();
  syncView(false, prev);
}

function rowHtml(r, selected) {
  const cls = ['row', `state-${r.class}`];
  if (r.id === selected) cls.push('selected');
  if (r.marked) cls.push('marked');
  const title = `${r.name} · ${r.tool} · ${r.label}${r.branch ? ' · ' + r.branch : ''}`;
  return `<div class="${cls.join(' ')}" data-id="${esc(r.id)}" title="${esc(title)}">
    <span class="glyph ${r.class}">${esc(r.glyph)}</span>
    <span class="name">${esc(r.name)}</span>
    <span class="tool">${esc(r.tool)}</span>
    <span class="age">${esc(r.age)}</span>
    <span class="key">${r.shortcut ? '⌘' + r.shortcut : ''}</span>
  </div>`;
}

function renderList() {
  if (renaming?.where === 'list') return; // don't wipe the rename box
  const list = $('list');
  const m = model;
  if (m.daemon.state === 'starting') { list.innerHTML = '<div class="list-note">Starting…</div>'; return; }
  if (!m.list.projects.length) {
    list.innerHTML = m.list.total ? '<div class="list-note">No sessions match the filter.</div>' : '';
    return;
  }
  let html = '';
  for (const p of m.list.projects) {
    html += `<div class="project"><div class="project-head" data-root="${esc(p.root)}" title="${esc(p.root)}">
      <span class="caret">${p.collapsed ? '▸' : '▾'}</span><span class="pname">${esc(p.name)}</span>
      ${p.waiting ? `<span class="pwait">${p.waiting} waiting</span>` : ''}
      ${p.cleanable ? `<button class="cleanup" data-root="${esc(p.root)}" title="Remove ended and idle sessions">Clean up</button>` : ''}
      ${p.collapsed ? `<span class="pcount">${p.count}</span>` : ''}</div>`;
    if (!p.collapsed) {
      for (const r of p.agents) html += rowHtml(r, m.list.selected);
      if (p.terminals.length) {
        html += '<div class="subhead">TERMINALS</div>';
        for (const r of p.terminals) html += rowHtml(r, m.list.selected);
      }
    }
    html += '</div>';
  }
  list.innerHTML = html;
}

function renderMarks() {
  const n = model.list.marked;
  $('marks-bar').hidden = !n;
  $('marks-count').textContent = `${n} selected`;
  $('marks-kill').textContent = n > 1 ? `Kill ${n}…` : 'Kill…';
}
function firstMarked() {
  for (const p of model?.list.projects || []) {
    for (const r of [...p.agents, ...p.terminals]) if (r.marked) return r.id;
  }
  return null;
}

function renderHeader() {
  if (renaming?.where === 'header') return;
  const c = model.list.current;
  $('empty').hidden = !(model.daemon.state === 'running' && model.list.total === 0) || page !== 'sessions';
  if (!c) { $('title').innerHTML = ''; $('status').innerHTML = ''; return; }
  const meta = [c.tool, c.model, c.branch && `⎇ ${c.branch}`].filter(Boolean).map(esc).join(' · ');
  $('title').innerHTML = `<span class="tname">${esc(c.name)}</span> <span class="tmeta">· ${meta}</span><span class="tfolder">${esc(c.folder)}</span>`;
  $('status').innerHTML = `<span class="${c.class}">${esc(c.glyph)} ${esc(c.label)}</span>`;
}

function renderMcpBar() {
  const bar = model.mcp_bar;
  const el = $('mcpbar');
  if (!bar) { el.innerHTML = model.list.current?.terminal ? '<span class="label">MCP</span>a terminal has no MCP servers' : ''; return; }
  const items = bar.items.map((i) => `<span class="item"><span class="${i.class}">${esc(i.glyph)}</span> ${esc(i.text)}</span>`).join('');
  el.innerHTML = `<span class="label">MCP</span>${items || esc(bar.empty || '')}`;
}

function setBanner(text, buttons = [], error = false) {
  const b = $('banner');
  if (!text) { b.hidden = true; b.innerHTML = ''; return; }
  b.hidden = false;
  b.className = error ? 'error' : '';
  b.innerHTML = `<span>${esc(text)}</span><span class="spacer"></span>` +
    buttons.map((x, i) => `<button data-i="${i}" class="${x.primary ? 'primary' : ''}">${esc(x.label)}</button>`).join(' ');
  b.querySelectorAll('button').forEach((el) => { el.onclick = buttons[+el.dataset.i].run; });
}

// Make the terminal view show the selected session.
function syncView(force, prev) {
  const m = model;
  if (!m) return;
  if (m.daemon.state === 'down') {
    setBanner("harness's background process isn't running, so sessions can't be shown.",
      [{ label: 'Start it', primary: true, run: () => invoke('start_daemon').catch((e) => setBanner(String(e), [], true)) }], true);
    if (attached) detach();
    return;
  }
  const c = m.list.current;
  if (!c) { if (attached) detach(); term.reset(); setBanner(null); return; }
  if (!windowShown) return;
  const was = prev?.list.current;
  const changed = force || !was || was.id !== c.id || was.running !== c.running;
  if (c.running) {
    if (attached !== c.id || (force && !streamOpen)) attach(c.id);
    return;
  }
  // Not running: show its last screen, and how to get it going again.
  if (changed) showSaved(c.id);
  const restart = { label: c.terminal ? 'Restart' : 'Resume', primary: true, run: () => attach(c.id) };
  const remove = { label: c.terminal ? 'Remove' : 'Kill…', run: () => askKill(c.id) };
  if (c.terminal) setBanner(`This terminal's shell has ended (${c.label}).`, [restart, remove]);
  else if (c.stopped) setBanner('This session stopped when harness restarted. Resume picks the conversation up where it left off.', [restart, remove]);
  else setBanner(`This session has ended (${c.label}).`, [restart, remove]);
}

// ---------------------------------------------------------------------------------------
// Clicks

$('list').addEventListener('click', (e) => {
  const clean = e.target.closest('.cleanup');
  if (clean) { askCleanup(clean.dataset.root); return; }
  const head = e.target.closest('.project-head');
  if (head) { invoke('toggle_project', { root: head.dataset.root }); return; }
  const row = e.target.closest('.row');
  // ⌘-click / Shift-click: select several (the list keeps the keys: ⌘A, ⌫, Esc).
  if (row && !e.target.closest('input') && (e.metaKey || e.shiftKey)) {
    invoke('mark', { id: row.dataset.id, mode: e.metaKey ? 'toggle' : 'range' });
    $('list').focus();
    return;
  }
  if (row && !e.target.closest('input')) {
    invoke('select', { id: row.dataset.id });
    if (page === 'mcp') showPage('sessions');
    // Not while a name is being edited: the click that starts a double-click would
    // otherwise take the focus from the rename box and close it.
    setTimeout(() => { if (!renaming) term.focus(); }, 0);
  }
});
$('list').addEventListener('keydown', (e) => {
  if (e.target !== $('list')) return; // not while renaming
  if ((e.key === 'Backspace' || e.key === 'Delete') && !e.metaKey) {
    e.preventDefault();
    const id = firstMarked() || model?.list.selected;
    if (id) askKill(id);
  } else if (e.key === 'Escape' && model?.list.marked) {
    e.preventDefault();
    invoke('mark', { mode: 'clear' });
  }
});
$('marks-kill').onclick = () => { const id = firstMarked(); if (id) askKill(id); };
$('marks-clear').onclick = () => { invoke('mark', { mode: 'clear' }); term.focus(); };
$('list').addEventListener('dblclick', (e) => {
  const row = e.target.closest('.row');
  if (row && e.target.closest('.name')) startRename(row.dataset.id);
});
$('title').addEventListener('dblclick', (e) => {
  const c = model?.list.current;
  if (c && e.target.closest('.tname')) startRename(c.id, 'header');
});
$('list').addEventListener('contextmenu', (e) => {
  const row = e.target.closest('.row');
  if (!row) return;
  e.preventDefault();
  invoke('session_menu', { id: row.dataset.id });
});
document.addEventListener('contextmenu', (e) => {
  if (!e.target.closest('input, textarea')) e.preventDefault();
});

// Edit a session's name in place: in its list row, or in the header (double-clicked
// there, or when the row isn't shown because its project is collapsed or filtered out).
function startRename(id, prefer) {
  if (renaming) return;
  let where = 'list';
  let nameEl = prefer === 'header' ? null : document.querySelector(`.row[data-id="${CSS.escape(id)}"] .name`);
  if (!nameEl && model?.list.current?.id === id) {
    where = 'header';
    nameEl = $('title').querySelector('.tname');
  }
  if (!nameEl) return;
  const before = nameEl.textContent;
  const editing = { id, where };
  renaming = editing;
  const input = document.createElement('input');
  input.className = 'rename';
  input.value = before;
  input.spellcheck = false;
  input.autocomplete = 'off';
  nameEl.replaceWith(input);
  input.focus();
  input.select();
  // Enter/Escape go back to the session; a click elsewhere leaves the focus where it went.
  const finish = async (save, refocus) => {
    if (renaming !== editing) return;
    renaming = null;
    const name = input.value.trim();
    if (save && name && name !== before) {
      try { await invoke('rename', { id, name }); } catch (e) { setBanner(`Rename failed: ${e}`, [], true); }
    }
    if (!renaming) { renderList(); renderHeader(); }
    if (refocus && !renaming) term.focus();
  };
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') { e.preventDefault(); finish(true, true); }
    if (e.key === 'Escape') { e.preventDefault(); finish(false, true); }
    e.stopPropagation();
  });
  input.addEventListener('blur', () => finish(true, false));
}

function findRow(id) {
  for (const p of model?.list.projects || []) {
    for (const r of [...p.agents, ...p.terminals]) if (r.id === id) return r;
  }
  return null;
}

let killTarget = null;
async function askKill(id) {
  const list = await invoke('kill_list', { id }).catch(() => null);
  if (!list) return;
  if (!list.confirm) {
    // Only exited terminals: nothing to lose.
    const failed = await invoke('kill_many', { ids: list.items.map((i) => i.id), deleteWorktrees: false }).catch((e) => [String(e)]);
    if (failed.length) setBanner(failed.join('\n'), [], true);
    return;
  }
  if (list.items.length > 1) { showBulk(list); return; }
  const r = findRow(id) || (model.list.current?.id === id ? model.list.current : null);
  if (!r) return;
  killTarget = id;
  $('kill-title').textContent = `Kill ${r.name}?`;
  $('kill-text').textContent = r.terminal
    ? 'Its shell and anything running in it stop, and it is removed from the list.'
    : `The ${r.tool} session stops and is removed from the list.` + (r.branch ? ` Its worktree (branch ${r.branch}) is kept unless you delete it too.` : '');
  $('kill-worktree').hidden = !r.branch;
  $('kill-error').textContent = '';
  $('kill-dialog').showModal();
  $('kill-cancel').focus();
}
async function doKill(deleteWorktree) {
  try {
    await invoke('kill', { id: killTarget, deleteWorktree });
    $('kill-dialog').close();
    term.focus();
  } catch (e) { $('kill-error').textContent = String(e); }
}
// Several at once: marked sessions, or "Clean up". Each can be unticked.
let bulkDone = false;
function showBulk(list) {
  bulkDone = false;
  $('bulk-title').textContent = list.title;
  $('bulk-items').innerHTML = list.items.map((i) => `<label class="check"><input type="checkbox" checked data-id="${esc(i.id)}"><span>${esc(i.name)}<small>${esc(i.detail)}</small>${i.branch ? `<span class="wt">⎇ ${esc(i.branch)}</span>` : ''}</span></label>`).join('');
  $('bulk-wt-row').hidden = !list.items.some((i) => i.branch);
  $('bulk-wt').checked = true;
  $('bulk-error').textContent = '';
  $('bulk-ok').hidden = false;
  $('bulk-cancel').textContent = 'Cancel';
  bulkCount();
  $('bulk-dialog').showModal();
  $('bulk-ok').focus();
}
function bulkIds() {
  return [...$('bulk-items').querySelectorAll('input:checked')].map((el) => el.dataset.id);
}
function bulkCount() {
  const n = bulkIds().length;
  $('bulk-ok').textContent = n === 1 ? 'Kill 1 session' : `Kill ${n} sessions`;
  $('bulk-ok').disabled = n === 0;
}
$('bulk-items').addEventListener('change', bulkCount);
$('bulk-ok').onclick = async () => {
  const ids = bulkIds();
  if (!ids.length) return;
  $('bulk-ok').disabled = true;
  $('bulk-ok').textContent = 'Killing…';
  let failed;
  try {
    failed = await invoke('kill_many', { ids, deleteWorktrees: !$('bulk-wt-row').hidden && $('bulk-wt').checked });
  } catch (e) { failed = [String(e)]; }
  if (!failed.length) { $('bulk-dialog').close(); term.focus(); return; }
  // Some couldn't go all the way (e.g. a worktree with changes): say which, then Close.
  bulkDone = true;
  $('bulk-error').textContent = failed.join('\n');
  $('bulk-ok').hidden = true;
  $('bulk-cancel').textContent = 'Close';
  $('bulk-cancel').focus();
};
$('bulk-cancel').onclick = () => { $('bulk-dialog').close(); term.focus(); };
async function askCleanup(root) {
  const list = await invoke('cleanup_list', { root }).catch(() => null);
  if (list?.items.length) showBulk(list);
}

$('kill-ok').onclick = () => doKill(false);
$('kill-worktree').onclick = () => doKill(true);
$('kill-cancel').onclick = () => { $('kill-dialog').close(); term.focus(); };

// ---------------------------------------------------------------------------------------
// New session

let toolsCache = null;
async function openNew() {
  $('new-error').textContent = '';
  $('new-start').disabled = false;
  $('new-start').textContent = 'Start';
  try { toolsCache = await invoke('tools'); } catch (e) { toolsCache = toolsCache || ['claude']; }
  const sel = $('new-tool');
  const prevTool = sel.value;
  sel.innerHTML = toolsCache.map((t) => `<option value="${esc(t)}">${t === 'shell' ? 'terminal' : esc(t)}</option>`).join('');
  sel.value = toolsCache.includes(prevTool) ? prevTool : (toolsCache.includes('claude') ? 'claude' : toolsCache[0]);
  $('new-name').value = '';
  $('new-model').value = '';
  $('new-prompt').value = '';
  $('new-worktree').checked = false;
  const projects = model?.list.all_projects || [];
  $('new-project').innerHTML = projects.map((p) => `<option value="${esc(p.root)}">${esc(p.name)}</option>`).join('') +
    '<option value="">Other folder</option>';
  $('new-folder').value = model?.list.folder || '';
  folderChanged();
  toolChanged();
  $('new-dialog').showModal();
  $('new-prompt').focus();
}
function toolChanged() {
  const terminal = $('new-tool').value === 'shell';
  document.querySelectorAll('#new-form .agent-only').forEach((el) => { el.hidden = terminal; });
  $('new-name').placeholder = terminal ? "the folder's name" : 'from the first prompt';
}
// The Project list follows the folder: a project's folder picks it, anything else is
// "Other folder".
function folderChanged() {
  const f = $('new-folder').value.trim().replace(/\/+$/, '');
  const home = model?.list.home || '';
  const full = f.startsWith('~') && home ? home + f.slice(1) : f;
  const match = [...$('new-project').options].find((o) => o.value && o.value === full);
  $('new-project').value = match ? match.value : '';
}
$('new-folder').addEventListener('input', folderChanged);
$('new-project').onchange = () => {
  if ($('new-project').value) $('new-folder').value = $('new-project').value;
  else { $('new-folder').focus(); $('new-folder').select(); }
};
$('new-tool').onchange = toolChanged;
$('new-pick').onclick = async () => {
  const picked = await invoke('pick_folder', { start: $('new-folder').value }).catch(() => null);
  if (picked) { $('new-folder').value = picked; folderChanged(); }
};
$('new-cancel').onclick = () => { $('new-dialog').close(); term.focus(); };
$('new-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  $('new-start').disabled = true;
  $('new-start').textContent = $('new-worktree').checked ? 'Creating the worktree…' : 'Starting…';
  $('new-error').textContent = '';
  fit.fit();
  const spec = {
    tool: $('new-tool').value, name: $('new-name').value, model: $('new-model').value, prompt: $('new-prompt').value,
    folder: $('new-folder').value, worktree: $('new-worktree').checked, cols: term.cols, rows: term.rows,
  };
  try {
    await invoke('create', { spec });
    $('new-dialog').close();
    showPage('sessions');
    term.focus();
  } catch (err) {
    $('new-error').textContent = String(err);
    $('new-start').disabled = false;
    $('new-start').textContent = 'Start';
  }
});
// Enter in the prompt starts it; Shift-Enter is a new line.
$('new-prompt').addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); $('new-form').requestSubmit(); }
});

async function newTerminal() {
  fit.fit();
  try {
    await invoke('new_terminal', { cols: term.cols, rows: term.rows });
    showPage('sessions');
    term.focus();
  } catch (e) { setBanner(`Couldn't open a terminal: ${e}`, [], true); }
}

// ---------------------------------------------------------------------------------------
// MCP page

let mcpTimer = null;
let mcpOpen = new Set();
let mcpData = null;
function showPage(p) {
  page = p;
  $('mcp-page').hidden = p !== 'mcp';
  clearTimeout(mcpTimer);
  if (p === 'mcp') loadMcp(false);
  else { renderHeader(); setTimeout(() => { fit.fit(); if (!renaming) term.focus(); }, 0); }
}
async function loadMcp(refresh) {
  clearTimeout(mcpTimer);
  try {
    mcpData = await invoke('mcp_page', { refresh });
    renderMcp();
  } catch (e) {
    $('mcp-summary').textContent = String(e);
  }
  if (page === 'mcp') mcpTimer = setTimeout(() => loadMcp(false), mcpData?.busy ? 1000 : 5000);
}
function renderMcp() {
  const d = mcpData;
  $('mcp-summary').textContent = d.summary;
  $('mcp-errors').innerHTML = d.config_errors.map((e) => `<div>⚠ ${esc(e)}</div>`).join('');
  if (!d.servers.length) {
    $('mcp-table').innerHTML = '<div class="list-note">No MCP servers are configured in any of your AI tools for your sessions\' folders.</div>';
    return;
  }
  let html = '<table><thead><tr><th>STATUS</th><th>NAME</th><th>TOOLS</th><th>TYPE</th><th>TARGET</th><th>FROM</th><th>LATENCY</th></tr></thead><tbody>';
  for (const s of d.servers) {
    const open = mcpOpen.has(s.key);
    html += `<tr class="server ${open ? 'open' : ''}" data-key="${esc(s.key)}">
      <td><span class="${s.class}">${esc(s.glyph)}</span> ${esc(s.status)}</td>
      <td><b>${esc(s.name)}</b></td><td class="num">${s.tools ?? ''}</td><td>${esc(s.kind)}</td>
      <td class="target" title="${esc(s.target)}">${esc(s.target)}</td><td class="from">${esc(s.from)}</td><td class="lat">${esc(s.latency)}</td></tr>`;
    if (open) {
      const tools = s.tool_list.length
        ? s.tool_list.map((t) => `<div><b>${esc(t.name)}</b><span>${esc((t.description || '').split('\n')[0])}</span></div>`).join('')
        : (s.status === 'ok' ? '<div><span>This server offers no tools.</span></div>' : '');
      html += `<tr class="detail"><td colspan="7" class="detail"><dl>
        <dt>Target</dt><dd>${esc(s.target)}</dd>
        <dt>From</dt><dd>${s.origins.map(esc).join('<br>')}</dd>
        <dt>Used by</dt><dd>${s.used_by.length ? s.used_by.map(esc).join(', ') : 'no session right now'}</dd>
        <dt>Checked</dt><dd>${esc(s.checked)}</dd></dl>
        ${s.error ? `<div>${s.status === 'needs auth' ? 'Needs a login (harness never logs in for you):' : 'Error:'}</div><pre>${esc(s.error)}</pre>` : ''}
        ${tools ? `<div class="tools">${tools}</div>` : ''}</td></tr>`;
    }
  }
  $('mcp-table').innerHTML = html + '</tbody></table>';
}
$('mcp-table').addEventListener('click', (e) => {
  const tr = e.target.closest('tr.server');
  if (!tr) return;
  const k = tr.dataset.key;
  if (mcpOpen.has(k)) mcpOpen.delete(k); else mcpOpen.add(k);
  renderMcp();
});
$('mcp-recheck').onclick = () => loadMcp(true);
$('mcp-close').onclick = () => showPage('sessions');

// ---------------------------------------------------------------------------------------
// Buttons, menus and shortcuts

$('btn-new').onclick = openNew;
$('btn-term').onclick = newTerminal;
$('btn-mcp').onclick = () => showPage(page === 'mcp' ? 'sessions' : 'mcp');
$('empty-new').onclick = openNew;
$('empty-term').onclick = newTerminal;

let filterTimer = null;
$('filter').addEventListener('input', () => {
  clearTimeout(filterTimer);
  filterTimer = setTimeout(() => invoke('set_filter', { text: $('filter').value }), 60);
});
$('filter').addEventListener('keydown', (e) => {
  if (e.key === 'Escape') {
    $('filter').value = '';
    invoke('set_filter', { text: '' });
    term.focus();
  } else if (e.key === 'Enter' || e.key === 'ArrowDown') {
    e.preventDefault();
    term.focus();
  }
});

const actions = {
  new_session: openNew,
  new_terminal: newTerminal,
  filter: () => { $('filter').focus(); $('filter').select(); },
  mcp: () => showPage('mcp'),
  sessions: () => showPage('sessions'),
  prev: () => invoke('step', { delta: -1 }),
  next: () => invoke('step', { delta: 1 }),
  rename: (id) => { const s = id || model?.list.selected; if (s) { showPage('sessions'); startRename(s); } },
  kill: (id) => { const s = id || model?.list.selected; if (s) askKill(s); },
  resume: (id) => { invoke('select', { id }); attach(id); },
  select_all: () => {
    const a = document.activeElement;
    if (a?.classList.contains('xterm-helper-textarea')) { term.selectAll(); return; }
    if (a && (a.tagName === 'INPUT' || a.tagName === 'TEXTAREA')) { a.select(); return; }
    if (a === $('list') && page === 'sessions') { invoke('mark', { mode: 'all' }); return; }
    if (page === 'sessions') term.selectAll();
  },
};
listen('menu', (e) => {
  const f = actions[e.payload.action];
  if (f) f(e.payload.id);
});

document.addEventListener('keydown', (e) => {
  if (e.metaKey && !e.ctrlKey && !e.altKey && /^[1-9]$/.test(e.key)) {
    e.preventDefault();
    invoke('nth', { n: +e.key });
    if (page === 'mcp') showPage('sessions');
    term.focus();
  } else if (e.key === 'Escape' && page === 'mcp' && !document.querySelector('dialog[open]')) {
    showPage('sessions');
  }
}, true);

listen('model', (e) => render(e.payload));
listen('attach-ended', (e) => {
  if (e.payload === attached) { streamOpen = false; attached = null; }
});
listen('reveal', () => { showPage('sessions'); term.focus(); });

invoke('model').then(render);
term.focus();
