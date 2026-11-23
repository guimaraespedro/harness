// harness Mac app: the page. It draws the model the Rust side sends (`model` events),
// shows the selected session in xterm.js fed by the attach stream, and forwards clicks
// and keys. Rules (order, grouping, selection, notifications) live in Rust.
'use strict';

const { invoke, Channel } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

let model = null;
let page = 'sessions'; // or 'mcp', 'todo'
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
  if (page === 'todo') renderTodoPage();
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
      html += todoSidebarHtml(p);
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

// A project's "To do" heading (click: the list on the right; caret: fold) and the to-dos
// not done yet, each with its state and the session started for it.
function todoSidebarHtml(p) {
  const n = p.todos.length;
  let html = `<div class="todo-head" data-root="${esc(p.root)}" title="Open ${esc(p.name)}'s to-do list">
    <span class="tcaret">${n ? (p.todos_collapsed ? '▸' : '▾') : ''}</span><span class="tlabel">TO DO</span>
    <span class="tcount">${n || ''}</span></div>`;
  if (p.todos_collapsed) return html;
  for (const t of p.todos) {
    html += `<div class="todo-row" data-root="${esc(p.root)}" data-id="${t.id}" title="${esc(t.text)} · ${esc(t.label)}">
      <span class="glyph t-${t.state}">${esc(t.glyph)}</span><span class="ttext">${esc(t.text)}</span>
      ${t.session ? `<span class="tsess" data-sid="${esc(t.session)}" title="Go to ${esc(t.session_name)}">▸ ${esc(t.session_name)}</span>` : ''}</div>`;
  }
  return html;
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
  const sess = e.target.closest('.tsess');
  if (sess) { goToSession(sess.dataset.sid); return; }
  const thead = e.target.closest('.todo-head');
  if (thead) {
    if (e.target.closest('.tcaret') && thead.querySelector('.tcaret').textContent) invoke('toggle_todos', { root: thead.dataset.root });
    else openTodos(thead.dataset.root);
    return;
  }
  const trow = e.target.closest('.todo-row');
  if (trow) { openTodos(trow.dataset.root, +trow.dataset.id); return; }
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
    if (page !== 'sessions') showPage('sessions');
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
let newTodo = null; // the to-do being started ("▶ Start"), if any
async function openNew(todo) {
  newTodo = todo && todo.id != null ? todo : null;
  $('new-title').textContent = newTodo ? 'Start the to-do' : 'New session';
  $('new-error').textContent = '';
  $('new-start').disabled = false;
  $('new-start').textContent = 'Start';
  try { toolsCache = await invoke('tools'); } catch (e) { toolsCache = toolsCache || ['claude']; }
  const sel = $('new-tool');
  const prevTool = sel.value;
  sel.innerHTML = toolsCache.map((t) => `<option value="${esc(t)}">${t === 'shell' ? 'terminal' : esc(t)}</option>`).join('');
  sel.value = toolsCache.includes(prevTool) ? prevTool : (toolsCache.includes('claude') ? 'claude' : toolsCache[0]);
  $('new-name').value = newTodo ? newTodo.title : '';
  $('new-model').value = '';
  $('new-prompt').value = newTodo ? newTodo.text : '';
  $('new-worktree').checked = false;
  const projects = model?.list.all_projects || [];
  $('new-project').innerHTML = projects.map((p) => `<option value="${esc(p.root)}">${esc(p.name)}</option>`).join('') +
    '<option value="">Other folder</option>';
  $('new-folder').value = newTodo ? newTodo.root : (model?.list.folder || '');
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
    todo: newTodo && $('new-tool').value !== 'shell' ? newTodo.id : null,
  };
  try {
    await invoke('create', { spec });
    $('new-dialog').close();
    // Started from the to-do list: stay there and watch it go.
    if (spec.todo != null && page === 'todo') { renderTodoPage(); $('todo-list').focus(); return; }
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
  $('todo-page').hidden = p !== 'todo';
  clearTimeout(mcpTimer);
  if (p === 'mcp') loadMcp(false);
  else if (p === 'todo') renderTodoPage();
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
// To-do page: one project's list. Add, edit (double-click), reorder (drag), tick, delete
// (⌫ or ×), start (▶: the new-session dialog with the to-do as its first prompt), and
// jump to the session started for it.

let todoRoot = null;     // project whose list is shown
let todoSel = null;      // selected to-do id
let todoEditing = null;  // id being edited in place
let todoDrag = null;     // id being dragged
const doneOpen = new Set(); // projects whose "Done" section is unfolded

function openTodos(root, id) {
  todoRoot = root;
  if (id != null) todoSel = id;
  showPage('todo');
  if (id != null) $('todo-list').focus(); else $('todo-add').focus();
}
function todoProject() {
  return model?.list.projects.find((p) => p.root === todoRoot) || null;
}
function todoById(id) {
  const p = todoProject();
  return p && [...p.todos, ...p.done].find((t) => t.id === id);
}
function goToSession(id) {
  invoke('select', { id });
  showPage('sessions');
}

function todoItemHtml(t, draggable) {
  const cls = ['todo-item', `t-row-${t.state}`];
  if (t.id === todoSel) cls.push('selected');
  if (t.done) cls.push('is-done');
  const state = t.state === 'open' || t.state === 'done' ? '' : t.label;
  return `<div class="${cls.join(' ')}" data-id="${t.id}" ${draggable ? 'draggable="true"' : ''}>
    <input type="checkbox" class="tick" ${t.done ? 'checked' : ''} title="${t.done ? 'Not done' : 'Done'}">
    <span class="glyph t-${t.state}" title="${esc(t.label)}">${esc(t.glyph)}</span>
    <span class="ttext" title="${esc(t.text)}">${esc(t.text)}</span>
    ${t.session ? `<span class="tsess" data-sid="${esc(t.session)}" title="Go to the session">▸ ${esc(t.session_name)}</span>` : ''}
    <span class="tstate t-${t.state}">${esc(state)}</span>
    ${t.can_start ? '<button class="tstart" title="Start a session on it">▶ Start</button>' : ''}
    <button class="tdel" title="Delete (⌫)">×</button>
  </div>`;
}

function renderTodoPage() {
  if (page !== 'todo' || todoEditing != null || todoDrag != null) return;
  const p = todoProject();
  const name = p ? p.name : (model?.list.all_projects.find((x) => x.root === todoRoot)?.name || '');
  $('todo-title').textContent = `${name} — To do`;
  if (!p) { $('todo-summary').textContent = ''; $('todo-list').innerHTML = '<div class="todo-empty">No to-dos match the filter.</div>'; return; }
  const count = (s) => p.todos.filter((t) => t.state === s).length;
  $('todo-summary').textContent = `${p.todos.length} to do · ${count('in_progress')} in progress · ${count('to_review')} to review · ${p.done.length} done`;
  const filtering = !!model.filter.trim();
  let html = p.todos.length ? p.todos.map((t) => todoItemHtml(t, !filtering)).join('')
    : `<div class="todo-empty">${p.done.length ? 'All done.' : 'Nothing to do yet.'} Type one above and press Return.</div>`;
  if (p.done.length) {
    const open = doneOpen.has(p.root);
    html += `<div class="todo-section foldable" id="done-head"><span class="caret">${open ? '▾' : '▸'}</span>DONE (${p.done.length})
      <span class="spacer"></span><button id="todo-clear" title="Delete the done to-dos">Clear</button></div>`;
    if (open) html += p.done.map((t) => todoItemHtml(t, false)).join('');
  }
  $('todo-list').innerHTML = html;
}

async function todoOp(op) {
  try { return await invoke('todo_op', { op }); } catch (e) { setBanner(`To-do: ${e}`, [], true); return null; }
}
function startTodo(t) {
  openNew({ id: t.id, text: t.text, title: t.title, root: todoRoot });
}
function deleteTodo(id) {
  const p = todoProject();
  const all = p ? [...p.todos, ...(doneOpen.has(p.root) ? p.done : [])] : [];
  const i = all.findIndex((t) => t.id === id);
  todoSel = (all[i + 1] || all[i - 1] || {}).id ?? null;
  todoOp({ op: 'delete', id });
}

$('todo-add').addEventListener('keydown', async (e) => {
  if (e.key === 'Enter') {
    e.preventDefault();
    const text = $('todo-add').value.trim();
    if (!text || !todoRoot) return;
    $('todo-add').value = '';
    const t = await todoOp({ op: 'add', project: todoRoot, text });
    if (t) { todoSel = t.id; renderTodoPage(); }
  } else if (e.key === 'Escape') {
    e.preventDefault();
    if ($('todo-add').value) $('todo-add').value = ''; else showPage('sessions');
  } else if (e.key === 'ArrowDown') {
    e.preventDefault();
    $('todo-list').focus();
  }
});
$('todo-close').onclick = () => showPage('sessions');

$('todo-list').addEventListener('click', (e) => {
  if (e.target.closest('#todo-clear')) { todoOp({ op: 'clear_done', project: todoRoot }); return; }
  if (e.target.closest('#done-head')) {
    if (doneOpen.has(todoRoot)) doneOpen.delete(todoRoot); else doneOpen.add(todoRoot);
    renderTodoPage();
    return;
  }
  const item = e.target.closest('.todo-item');
  if (!item || e.target.closest('input.edit')) return;
  const id = +item.dataset.id;
  const t = todoById(id);
  if (!t) return;
  if (e.target.closest('.tick')) { todoOp({ op: 'done', id, done: !t.done }); return; }
  if (e.target.closest('.tsess')) { goToSession(t.session); return; }
  if (e.target.closest('.tstart')) { todoSel = id; startTodo(t); return; }
  if (e.target.closest('.tdel')) { deleteTodo(id); return; }
  todoSel = id;
  renderTodoPage();
  $('todo-list').focus();
});
$('todo-list').addEventListener('dblclick', (e) => {
  const item = e.target.closest('.todo-item');
  if (item && e.target.closest('.ttext')) editTodo(+item.dataset.id);
});
$('todo-list').addEventListener('keydown', (e) => {
  if (e.target !== $('todo-list')) return; // not while editing
  const p = todoProject();
  if (!p) return;
  const all = [...p.todos, ...(doneOpen.has(p.root) ? p.done : [])];
  const i = all.findIndex((t) => t.id === todoSel);
  const t = all[i];
  if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
    e.preventDefault();
    const next = all[Math.max(0, Math.min(all.length - 1, i + (e.key === 'ArrowDown' ? 1 : -1)))];
    if (next) { todoSel = next.id; renderTodoPage(); }
  } else if (!t) {
    return;
  } else if (e.key === 'Backspace' || e.key === 'Delete') {
    e.preventDefault();
    deleteTodo(t.id);
  } else if (e.key === ' ') {
    e.preventDefault();
    todoOp({ op: 'done', id: t.id, done: !t.done });
  } else if (e.key === 'Enter') {
    e.preventDefault();
    if (t.can_start) startTodo(t); else if (t.session) goToSession(t.session); else editTodo(t.id);
  }
});

// Edit a to-do's text in place.
function editTodo(id) {
  const el = document.querySelector(`.todo-item[data-id="${id}"] .ttext`);
  const t = todoById(id);
  if (!el || !t || todoEditing != null) return;
  todoEditing = id;
  const input = document.createElement('input');
  input.className = 'edit';
  input.value = t.text;
  input.spellcheck = false;
  el.replaceWith(input);
  input.focus();
  input.select();
  const finish = async (save) => {
    if (todoEditing !== id) return;
    todoEditing = null;
    const text = input.value.trim();
    if (save && text && text !== t.text) await todoOp({ op: 'edit', id, text });
    renderTodoPage();
    $('todo-list').focus();
  };
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') { e.preventDefault(); finish(true); }
    if (e.key === 'Escape') { e.preventDefault(); finish(false); }
    e.stopPropagation();
  });
  input.addEventListener('blur', () => finish(true));
}

// Drag to reorder (to-dos not done yet).
function clearDropMarks() {
  document.querySelectorAll('.drop-before, .drop-after').forEach((el) => el.classList.remove('drop-before', 'drop-after'));
}
$('todo-list').addEventListener('dragstart', (e) => {
  const item = e.target.closest('.todo-item[draggable="true"]');
  if (!item) return;
  todoDrag = +item.dataset.id;
  item.classList.add('dragging');
  e.dataTransfer.effectAllowed = 'move';
  e.dataTransfer.setData('text/plain', String(todoDrag));
});
$('todo-list').addEventListener('dragover', (e) => {
  const item = e.target.closest('.todo-item[draggable="true"]');
  if (todoDrag == null || !item) return;
  e.preventDefault();
  clearDropMarks();
  const r = item.getBoundingClientRect();
  item.classList.add(e.clientY < r.top + r.height / 2 ? 'drop-before' : 'drop-after');
});
$('todo-list').addEventListener('drop', (e) => {
  e.preventDefault();
  const target = document.querySelector('.drop-before, .drop-after');
  const id = todoDrag;
  if (target && id != null) {
    const ids = [...document.querySelectorAll('.todo-item[draggable="true"]')].map((el) => +el.dataset.id);
    let to = ids.indexOf(+target.dataset.id) + (target.classList.contains('drop-after') ? 1 : 0);
    if (ids.indexOf(id) < to) to -= 1;
    if (to !== ids.indexOf(id)) todoOp({ op: 'move', id, to });
  }
  clearDropMarks();
});
$('todo-list').addEventListener('dragend', () => {
  todoDrag = null;
  clearDropMarks();
  renderTodoPage();
});

// ---------------------------------------------------------------------------------------
// Buttons, menus and shortcuts

$('btn-new').onclick = () => openNew();
$('btn-term').onclick = newTerminal;
$('btn-mcp').onclick = () => showPage(page === 'mcp' ? 'sessions' : 'mcp');
$('empty-new').onclick = () => openNew();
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
  new_session: () => openNew(),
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
    if (page !== 'sessions') showPage('sessions');
    term.focus();
  } else if (e.key === 'Escape' && (page === 'mcp' || page === 'todo') && !document.querySelector('dialog[open]') && !todoEditing) {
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
