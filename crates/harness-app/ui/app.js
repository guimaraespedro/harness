// harness Mac app: the page. It draws the model the Rust side sends (`model` events),
// shows the selected session in xterm.js fed by the attach stream, and forwards clicks
// and keys. Rules (order, grouping, selection, notifications) live in Rust.
'use strict';

const { invoke, Channel } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

let model = null;
let page = 'sessions'; // or 'mcp', 'board', 'reviews'
let renaming = null; // { id, where: 'list' | 'header' } while a name is being edited

// ---------------------------------------------------------------------------------------
// Panes: up to four sessions side by side, each in its own xterm.js fed by its own attach
// stream. Which sessions, where, how big, and which pane gets the keys come from Rust
// (`model.panes`); the focused pane is the session selected in the list.

const TERM_OPTIONS = {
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
    background: '#0d0d0d', foreground: '#e6e6e6', cursor: '#e6e6e6', cursorAccent: '#0d0d0d',
    selectionBackground: '#3a5a8c',
    black: '#1e1e1e', red: '#f85149', green: '#3fb950', yellow: '#d29922', blue: '#58a6ff',
    magenta: '#bc8cff', cyan: '#39c5cf', white: '#c9d1d9',
    brightBlack: '#6e6e6e', brightRed: '#ff7b72', brightGreen: '#56d364', brightYellow: '#e3b341',
    brightBlue: '#79c0ff', brightMagenta: '#d2a8ff', brightCyan: '#56d4dd', brightWhite: '#f0f6fc',
  },
};
const enc = new TextEncoder();
const panes = new Map(); // session id -> Pane
let windowShown = true;
let lastFocused = null;  // the session whose pane last got the keys

function isTyping() {
  const a = document.activeElement;
  return a && (a.tagName === 'INPUT' || a.tagName === 'TEXTAREA' || a.tagName === 'SELECT');
}
// May a terminal take the keyboard now (nothing else is being used)?
function canFocusTerm() {
  return page === 'sessions' && !renaming && !isTyping() && !document.querySelector('dialog[open]') &&
    $('catchup').hidden;
}
function focusedId() {
  const p = model?.panes;
  return p?.items[p.focused]?.current.id ?? null;
}
function fp() { return panes.get(focusedId()) || null; }
function focusTerm() { fp()?.focusTerm(); }
// For scripts (scripts/appcheck.sh): `term` is the focused pane's terminal.
Object.defineProperty(window, 'term', { get: () => fp()?.term });
// The size a new session starts at: the focused pane's.
function termSize() {
  const p = fp();
  if (!p) return { cols: 120, rows: 36 };
  if (p.mode === 'chat') return p.cellsGuess();
  p.fit.fit();
  return { cols: p.term.cols, rows: p.term.rows };
}
// The size of a character in the terminal's font (to guess a terminal's size from a chat's).
let cellSize = null;
function cell() {
  if (!cellSize) {
    const c = document.createElement('canvas').getContext('2d');
    c.font = `${TERM_OPTIONS.fontSize}px ${TERM_OPTIONS.fontFamily}`;
    cellSize = { w: c.measureText('MMMMMMMMMM').width / 10 || 7.8, h: Math.ceil(TERM_OPTIONS.fontSize * 1.2) };
  }
  return cellSize;
}

class Pane {
  constructor() {
    this.id = null;        // the session shown
    this.synced = null;    // its header (`current`) when last synced
    this.index = 0;
    this.gen = 0;
    this.attached = false; // its stream is open or opening
    this.streamOpen = false;
    this.sentSize = '';
    this.pending = [];
    this.sending = false;
    this.mcpShown = false;
    this.mode = 'term';     // or 'chat' (M13)
    this.chat = null;       // its ChatView, made the first time it shows a chat
    const el = document.createElement('div');
    el.className = 'pane';
    el.innerHTML = `<header class="phead">
        <div class="ptitle"></div><span class="pstats"></span><div class="pstatus"></div>
        <button class="p-view"></button>
        <button class="p-sum" title="Summarize: what did this session do? (⌥⌘S)"><span class="t">Summarize</span><svg class="i" viewBox="0 0 12 12" width="12" height="12" aria-hidden="true"><rect x="1" y="2" width="10" height="1.4" rx=".7"/><rect x="1" y="5.3" width="10" height="1.4" rx=".7"/><rect x="1" y="8.6" width="6" height="1.4" rx=".7"/></svg></button>
        <button class="p-mcp" title="This session's MCP servers">MCP</button>
        <button class="p-close" title="Close this pane (⌘W) · the session keeps running">✕</button>
      </header>
      <div class="pbanner" hidden></div>
      <div class="pterm-wrap"><div class="pterm"></div></div>
      <div class="pchat" hidden></div>
      <div class="pmcp"></div>
      <div class="pdrop"><span></span></div>`;
    $('panes').appendChild(el);
    this.el = el;
    const term = new Terminal({ ...TERM_OPTIONS });
    this.term = term;
    this.fit = new FitAddon.FitAddon();
    term.loadAddon(this.fit);
    term.loadAddon(new Unicode11Addon.Unicode11Addon());
    term.unicode.activeVersion = '11';
    term.loadAddon(new WebLinksAddon.WebLinksAddon((ev, uri) => {
      if (ev.metaKey) invoke('open_url', { url: uri });
    }));
    term.open(el.querySelector('.pterm'));
    try {
      const gl = new WebglAddon.WebglAddon();
      gl.onContextLoss(() => gl.dispose());
      term.loadAddon(gl);
    } catch (e) { /* the DOM renderer is fine */ }
    // ⌘ shortcuts belong to the app (menus, copy/paste), everything else to the session.
    term.attachCustomKeyEventHandler((e) => !e.metaKey);
    term.onData((d) => this.send(enc.encode(d)));
    term.onBinary((d) => this.send(Uint8Array.from(d, (c) => c.charCodeAt(0) & 255)));
    // The session follows its pane's size.
    this.resizeTimer = null;
    this.ro = new ResizeObserver(() => {
      clearTimeout(this.resizeTimer);
      this.resizeTimer = setTimeout(() => this.sendSize(false), 40);
    });
    this.ro.observe(el.querySelector('.pterm-wrap'));
    el.querySelector('.p-close').onclick = () => { if (this.id) invoke('close_pane', { id: this.id }); };
    el.querySelector('.p-sum').onclick = () => { if (this.id) summarize('summarize_session', { id: this.id }); };
    el.querySelector('.p-mcp').onclick = () => { this.mcpShown = !this.mcpShown; this.renderMcp(); };
    el.querySelector('.p-view').onclick = () => this.switchView();
    // A click in a pane gives it the keys (not a click on its buttons).
    el.addEventListener('mousedown', (e) => {
      if (e.target.closest('button, input, textarea, select') || !this.id || this.id === focusedId()) return;
      this.markFocused();
      invoke('select', { id: this.id });
    }, true);
    el.querySelector('.ptitle').addEventListener('dblclick', (e) => {
      if (this.id && e.target.closest('.tname')) startRename(this.id, 'header');
    });
  }

  // Show session `id` here (the pane is new, or showed another session).
  setSession(id) {
    if (this.id === id) return;
    if (this.attached) this.detach();
    this.chat?.close();
    this.id = id;
    this.synced = null;
    this.mcpShown = false;
    this.sentSize = '';
    this.term.reset();
    this.setBanner(null);
  }

  // Give this pane's terminal (or its chat's box) the keyboard.
  focusTerm() { if (this.mode === 'chat') this.chat?.focus(); else this.term.focus(); }

  // Terminal or chat (M13).
  setMode(mode) {
    if (this.mode === mode) return;
    this.mode = mode;
    this.el.querySelector('.pterm-wrap').hidden = mode === 'chat';
    this.el.querySelector('.pchat').hidden = mode !== 'chat';
    this.el.querySelector('.pstats').textContent = '';
    if (mode === 'chat') {
      if (this.attached) this.detach();
      if (!this.chat) {
        this.chat = new ChatView(this.el.querySelector('.pchat'), {
          onHead: (h) => this.renderStats(h),
        });
      }
    } else {
      this.chat?.close();
      this.term.reset();
      setTimeout(() => this.fit.fit(), 0);
    }
  }
  renderStats(h) {
    const parts = [h.context && `context ${h.context}`, h.cost].filter(Boolean);
    const el = this.el.querySelector('.pstats');
    el.textContent = parts.join(' · ');
    el.title = h.context ? `How full the conversation is: ${h.context}${h.cost ? ` · spent so far: ${h.cost}` : ''}` : '';
    this.chatWorking = !!h.working;
    this.renderViewButton();
  }
  // A terminal's size from the chat's (the chat has no terminal to measure).
  cellsGuess() {
    const r = this.el.querySelector(this.mode === 'chat' ? '.pchat' : '.pterm-wrap').getBoundingClientRect();
    const c = cell();
    return { cols: Math.max(20, Math.floor((r.width - 14) / c.w)), rows: Math.max(5, Math.floor((r.height - 10) / c.h)) };
  }
  renderViewButton() {
    const b = this.el.querySelector('.p-view');
    const c = this.item?.current;
    if (!c) return;
    b.hidden = !(c.chat || c.can_chat);
    b.textContent = c.chat ? 'Open as terminal' : 'Open as chat';
    const busy = c.chat ? this.chatWorking : c.class === 'running';
    b.disabled = busy;
    b.title = busy ? 'Only while it isn\'t working (stop it first)'
      : c.chat ? "Continue this conversation in the tool's own terminal view" : 'Continue this conversation as a chat';
  }
  async switchView() {
    const c = this.item?.current;
    if (!c) return;
    const b = this.el.querySelector('.p-view');
    b.disabled = true;
    b.textContent = 'Switching…';
    try {
      await invoke('switch_view', { id: c.id, chat: !c.chat, ...this.cellsGuess() });
      this.setBanner(null);
    } catch (e) {
      this.setBanner(String(e), [], true);
    }
    this.renderViewButton();
  }

  markFocused() {
    for (const p of panes.values()) p.el.classList.toggle('focused', p === this);
    lastFocused = this.id;
  }

  send(bytes) {
    if (!this.id || !this.streamOpen) return;
    this.pending.push(bytes);
    this.pump();
  }
  // Keys go out in order, batched while a send is in flight.
  async pump() {
    if (this.sending) return;
    this.sending = true;
    while (this.pending.length) {
      const n = this.pending.reduce((a, b) => a + b.length, 0);
      const buf = new Uint8Array(n);
      let o = 0;
      for (const b of this.pending) { buf.set(b, o); o += b.length; }
      this.pending = [];
      try { await invoke('input', buf, { headers: { 'x-session': this.id || '' } }); } catch (e) { console.warn(e); }
    }
    this.sending = false;
  }

  async attach() {
    const id = this.id;
    const gen = ++this.gen;
    this.attached = true;
    this.streamOpen = false;
    this.pending = [];
    this.term.reset();
    this.fit.fit();
    this.sentSize = `${this.term.cols}x${this.term.rows}`;
    const output = new Channel();
    output.onmessage = (data) => {
      if (gen !== this.gen) return;
      this.term.write(data instanceof ArrayBuffer ? new Uint8Array(data) : Uint8Array.from(data));
    };
    try {
      await invoke('attach', { id, cols: this.term.cols, rows: this.term.rows, output });
      if (gen === this.gen) { this.streamOpen = true; this.setBanner(null); }
    } catch (e) {
      if (gen === this.gen && e !== 'superseded') {
        this.attached = false;
        this.setBanner(`Couldn't open this session: ${e}`, [], true);
      }
    }
    if (gen === this.gen && id === focusedId() && canFocusTerm()) this.focusTerm();
  }

  detach() {
    this.gen++;
    this.attached = false;
    this.streamOpen = false;
    if (this.id) invoke('detach', { id: this.id });
  }

  // A session that isn't running: its last screen, read-only.
  async showSaved() {
    if (this.attached) this.detach();
    const id = this.id;
    const gen = this.gen;
    this.term.reset();
    try {
      const snap = await invoke('screen', { id });
      if (this.id === id && gen === this.gen && !this.attached) this.term.write(snap.formatted);
    } catch (e) { /* nothing saved */ }
  }

  sendSize(force) {
    this.fit.fit();
    if (!this.attached || !this.streamOpen) return;
    const size = `${this.term.cols}x${this.term.rows}`;
    if (!force && this.sentSize === size) return;
    this.sentSize = size;
    invoke('resize', { id: this.id, cols: this.term.cols, rows: this.term.rows }).catch(() => {});
  }

  // Make the terminal show the session: its live stream if it runs, else its last screen
  // and how to get it going again.
  sync(c, force) {
    const was = this.synced;
    this.synced = c;
    if (!windowShown) return;
    if (c.chat) {
      // A chat: no terminal. Typing into it continues it if it isn't running.
      this.setMode('chat');
      this.setBanner(null);
      this.chat.show(c.id, force);
      return;
    }
    if (this.mode === 'chat') { this.setMode('term'); this.attached = false; }
    const changed = force || !was || was.id !== c.id || was.running !== c.running;
    if (c.running) {
      if (!this.attached || (force && !this.streamOpen)) this.attach();
      return;
    }
    if (changed) this.showSaved();
    const restart = { label: c.terminal ? 'Restart' : 'Resume', primary: true, run: () => this.attach() };
    const remove = { label: c.terminal ? 'Remove' : 'Kill…', run: () => askKill(c.id) };
    if (c.terminal) this.setBanner(`This terminal's shell has ended (${c.label}).`, [restart, remove]);
    else if (c.stopped) this.setBanner('This session stopped when harness restarted. Resume picks the conversation up where it left off.', [restart, remove]);
    else this.setBanner(`This session has ended (${c.label}).`, [restart, remove]);
  }

  setBanner(text, buttons = [], error = false) {
    fillBanner(this.el.querySelector('.pbanner'), text, buttons, error);
  }

  render(item, count) {
    this.item = item;
    const c = item.current;
    this.el.classList.toggle('focused', item.focused);
    const head = this.el.querySelector('.phead');
    // The top row's headers are where the window is dragged from, as before.
    const top = this.index < (model.panes.ncols || 1);
    for (const el of [head, head.querySelector('.ptitle'), head.querySelector('.pstatus')]) {
      el.toggleAttribute('data-tauri-drag-region', top);
    }
    head.querySelector('.p-close').hidden = count < 2;
    head.querySelector('.p-mcp').hidden = count < 2 || c.terminal;
    head.querySelector('.p-mcp').classList.toggle('on', this.mcpShown);
    if (!c.chat) head.querySelector('.pstats').textContent = '';
    this.renderViewButton();
    if (!(renaming?.where === 'header' && renaming.id === c.id)) {
      const where = c.place ? placeHtml(c.place) : (c.branch ? esc(`⎇ ${c.branch}`) : '');
      const meta = [c.tool, c.model].filter(Boolean).map(esc).concat(where ? [where] : []).join(' · ');
      head.querySelector('.ptitle').innerHTML = `<span class="tname">${esc(c.name)}</span> <span class="tmeta">· ${meta}</span><span class="tfolder">${esc(c.folder)}</span>`;
    }
    const st = head.querySelector('.pstatus');
    st.innerHTML = `<span class="${c.class}">${esc(c.glyph)}<span class="lbl"> ${esc(c.label)}</span></span>`;
    st.title = c.label;
    this.renderMcp();
  }

  // One pane: the MCP bar under it, as before. Side by side: behind the MCP button.
  renderMcp() {
    const el = this.el.querySelector('.pmcp');
    const item = this.item;
    if (!item) return;
    const multi = (model?.panes.items.length || 1) > 1;
    this.el.querySelector('.p-mcp').classList.toggle('on', this.mcpShown);
    el.hidden = multi && !this.mcpShown;
    const bar = item.mcp_bar;
    if (!bar) { el.innerHTML = item.current.terminal ? '<span class="label">MCP</span>a terminal has no MCP servers' : ''; return; }
    const items = bar.items.map((i) => `<span class="item"><span class="${i.class}">${esc(i.glyph)}</span> ${esc(i.text)}</span>`).join('');
    el.innerHTML = `<span class="label">MCP</span>${items || esc(bar.empty || '')}`;
  }

  dispose() {
    if (this.attached) this.detach();
    this.chat?.close();
    clearTimeout(this.resizeTimer);
    this.ro.disconnect();
    this.term.dispose();
    this.el.remove();
  }
}

// The panes follow the model: new sessions get a pane (reusing one whose session left, so
// replacing the session in a pane doesn't make a new terminal), gone ones are closed.
function renderPanes() {
  const m = model;
  const pv = m.panes;
  $('empty').hidden = !(m.daemon.state === 'running' && m.list.total === 0) || page !== 'sessions';
  if (m.daemon.state === 'down') {
    daemonBanner = true;
    setBanner("harness's background process isn't running, so sessions can't be shown.",
      [{ label: 'Start it', primary: true, run: () => invoke('start_daemon').catch((e) => setBanner(String(e), [], true)) }], true);
    for (const p of panes.values()) if (p.attached) p.detach();
    return;
  }
  if (daemonBanner) { daemonBanner = false; setBanner(null); }
  const ids = pv.items.map((i) => i.current.id);
  const gone = [...panes.keys()].filter((id) => !ids.includes(id));
  for (const id of ids) {
    if (panes.has(id)) continue;
    const reuse = gone.shift();
    let p;
    if (reuse) { p = panes.get(reuse); panes.delete(reuse); } else p = new Pane();
    p.setSession(id);
    panes.set(id, p);
  }
  for (const id of gone) { panes.get(id).dispose(); panes.delete(id); }
  const box = $('panes');
  box.style.gridTemplateColumns = pv.cols.map((f) => `minmax(0, ${f}fr)`).join(' ') || '1fr';
  box.style.gridTemplateRows = pv.rows.map((f) => `minmax(0, ${f}fr)`).join(' ') || '1fr';
  box.classList.toggle('multi', ids.length > 1);
  pv.items.forEach((item, i) => {
    const p = panes.get(item.current.id);
    p.index = i;
    p.el.style.gridColumn = String((i % pv.ncols) + 1);
    p.el.style.gridRow = String(Math.floor(i / pv.ncols) + 1);
    // One pane going wrong never blanks the others.
    try {
      p.render(item, ids.length);
      p.sync(item.current, false);
    } catch (e) { console.error(e); }
  });
  renderDividers(pv);
  // The focus moved (a click, ⌘1–⌘9, ⌥⌘ + arrow…): that pane's terminal gets the keys.
  const f = focusedId();
  if (f !== lastFocused) {
    lastFocused = f;
    if (f && canFocusTerm()) panes.get(f).focusTerm();
  }
}

// The lines between panes: drag to share the space differently, double-click for equal.
let splitDrag = null; // { axis, boundary } while a line is dragged
function renderDividers(pv) {
  const box = $('panes');
  box.querySelectorAll('.pdiv').forEach((el) => el.remove());
  const add = (axis, boundary, share) => {
    const d = document.createElement('div');
    d.className = `pdiv ${axis}`;
    d.dataset.axis = axis;
    d.dataset.boundary = String(boundary);
    d.title = 'Drag to resize · double-click for equal sizes';
    if (axis === 'cols') d.style.left = `calc(${share * 100}% - 3px)`;
    else d.style.top = `calc(${share * 100}% - 3px)`;
    box.appendChild(d);
  };
  let at = 0;
  for (let b = 0; b + 1 < pv.cols.length; b++) { at += pv.cols[b]; add('cols', b, at); }
  at = 0;
  for (let b = 0; b + 1 < pv.rows.length; b++) { at += pv.rows[b]; add('rows', b, at); }
}
function applySplits(s) {
  const box = $('panes');
  box.style.gridTemplateColumns = s.cols.map((f) => `minmax(0, ${f}fr)`).join(' ');
  box.style.gridTemplateRows = s.rows.map((f) => `minmax(0, ${f}fr)`).join(' ');
  renderDividers(s);
}
async function moveSplit(e, commit) {
  const r = $('panes').getBoundingClientRect();
  const { axis, boundary } = splitDrag;
  const at = axis === 'cols' ? (e.clientX - r.left) / r.width : (e.clientY - r.top) / r.height;
  try { applySplits(await invoke('set_split', { axis, boundary, at, commit })); } catch (err) { /* next time */ }
}
$('panes').addEventListener('mousedown', (e) => {
  const d = e.target.closest('.pdiv');
  if (!d || e.button !== 0) return;
  e.preventDefault();
  splitDrag = { axis: d.dataset.axis, boundary: +d.dataset.boundary };
  document.body.classList.add(d.dataset.axis === 'cols' ? 'resizing' : 'resizing-rows');
});
document.addEventListener('mousemove', (e) => { if (splitDrag) moveSplit(e, false); });
document.addEventListener('mouseup', async (e) => {
  if (!splitDrag) return;
  await moveSplit(e, true);
  splitDrag = null;
  document.body.classList.remove('resizing', 'resizing-rows');
});
$('panes').addEventListener('dblclick', (e) => {
  const d = e.target.closest('.pdiv');
  if (d) invoke('equal_split', { axis: d.dataset.axis });
});

// Drag a session from the list onto a pane: it opens beside that pane (or, with four
// open, takes its place).
let listDrag = null;
$('list').addEventListener('dragstart', (e) => {
  const row = e.target.closest?.('.row');
  if (!row || row.classList.contains('past') || renaming) { e.preventDefault(); return; }
  listDrag = row.dataset.id;
  e.dataTransfer.effectAllowed = 'copy';
  e.dataTransfer.setData('text/plain', listDrag);
});
function clearPaneDrop() {
  document.querySelectorAll('.pane.drop').forEach((el) => el.classList.remove('drop'));
}
$('list').addEventListener('dragend', () => { listDrag = null; clearPaneDrop(); });
$('panes').addEventListener('dragover', (e) => {
  const el = e.target.closest?.('.pane');
  if (!listDrag || !el) return;
  e.preventDefault();
  e.dataTransfer.dropEffect = 'copy';
  if (el.classList.contains('drop')) return;
  clearPaneDrop();
  el.classList.add('drop');
  el.querySelector('.pdrop span').textContent = panes.has(listDrag) ? 'Already open'
    : model?.panes.full ? 'Show it here' : 'Open beside';
});
$('panes').addEventListener('dragleave', (e) => {
  if (!e.relatedTarget || !$('panes').contains(e.relatedTarget)) clearPaneDrop();
});
$('panes').addEventListener('drop', (e) => {
  e.preventDefault();
  const el = e.target.closest?.('.pane');
  const id = listDrag;
  listDrag = null;
  clearPaneDrop();
  if (!id || !el) return;
  const p = [...panes.values()].find((x) => x.el === el);
  if (!p) return;
  if (model?.catch_up) invoke('close_catch_up');
  invoke('drop_on_pane', { id, target: p.index });
});

// Coming back to the app: sessions resized elsewhere (the terminal dashboard) are sized to
// their pane again.
window.addEventListener('focus', () => { for (const p of panes.values()) p.sendSize(true); });
// The window was closed (the app keeps running in the Dock): let go of the sessions, so
// they count as unwatched; take them back when the window comes back.
listen('window-hidden', () => {
  windowShown = false;
  for (const p of panes.values()) { if (p.attached) p.detach(); p.chat?.close(); }
  pastView?.close();
});
listen('window-shown', () => {
  windowShown = true;
  for (const p of panes.values()) if (p.synced) p.sync(p.synced, true);
  if (model) renderPast(true);
});
listen('chat-ended', (e) => {
  for (const p of panes.values()) if (p.mode === 'chat' && p.chat?.view === e.payload) p.chat.ended();
  if (pastView?.view === e.payload) pastView.ended();
});

// ---------------------------------------------------------------------------------------
// Drawing the model

function render(m) {
  const prev = model;
  model = m;
  renderList();
  renderMarks();
  renderTabs();
  renderPanes();
  renderPast(false);
  renderCatchUp(prev);
  if (page === 'board') renderBoard();
  if (page === 'reviews') renderReviews();
}

const icon = (name) => `<svg class="i"><use href="#i-${name}"/></svg>`;
// "local · main" or "⎇ worktree · fix-login": which checkout a session is in.
function placeHtml(place) {
  if (!place) return '';
  return place.worktree
    ? `<span class="place wt" title="A git worktree: its own folder and branch">⎇ worktree · ${esc(place.label)}</span>`
    : `<span class="place local" title="The project's own folder">local · ${esc(place.label)}</span>`;
}

function rowHtml(r, selected) {
  const cls = ['row', `state-${r.class}`, `st-${r.class}`];
  if (r.id === selected) cls.push('selected');
  if (r.marked) cls.push('marked');
  const title = `${r.name} · ${r.tool} · ${r.label}${r.branch ? ' · ' + r.branch : ''}`;
  return `<div class="${cls.join(' ')}" data-id="${esc(r.id)}" title="${esc(title)}" draggable="true">
    <span class="glyph ${r.class}">${esc(r.glyph)}</span>
    <span class="name">${esc(r.name)}</span>
    <span class="tool">${esc(r.tool)}</span>
    <span class="age">${esc(r.age)}</span>
    <span class="key">${r.shortcut ? '⌘' + r.shortcut : ''}</span>
  </div>`;
}

// `+42 −7`: added green, removed red.
function changesHtml(text) {
  const m = /^\+(\d+) −(\d+)$/.exec(text || '');
  if (!m) return text ? `<span class="co-changes">${esc(text)}</span>` : '';
  return `<span class="co-changes"><span class="add">+${m[1]}</span> <span class="del">−${m[2]}</span></span>`;
}
function pastRowHtml(r) {
  const cls = ['row', 'past'];
  if (r.selected) cls.push('selected');
  if (r.marked) cls.push('marked');
  const title = `${r.name} · ${r.tool} · ended ${r.when}${r.chat ? '' : ' · ran in its terminal'} · click to read it, type to continue it`;
  return `<div class="${cls.join(' ')}" data-past="${esc(r.id)}" title="${esc(title)}">
    <span class="glyph ended">${r.chat ? '✓' : '·'}</span>
    <span class="name">${esc(r.name)}</span>
    <span class="age">${esc(r.when)}</span>
    <span class="key"></span>
  </div>`;
}
function checkoutHtml(c, m) {
  let html = '<div class="co">';
  if (c.head) {
    const what = c.main ? `The project's own folder, on ${c.label}` : `A git worktree on ${c.label}`;
    const title = `${what}\n${c.path}${c.dirty ? '\nuncommitted changes' : ''}${c.changes ? `\n${c.changes} on this branch` : ''}${c.ahead ? `\n${c.ahead} commit${c.ahead === 1 ? '' : 's'} not pushed` : ''}`;
    const name = c.main
      ? `${icon('local')}<span class="co-kind">local</span><span class="co-sep">·</span><span class="co-branch">${esc(c.label)}</span>`
      : `${icon('worktree')}<span class="co-branch">${esc(c.label)}</span>`;
    html += `<div class="co-head ${c.main ? 'main' : 'wt'} ${c.open ? 'open' : ''}" data-path="${esc(c.path)}" data-main="${c.main ? 1 : ''}" title="${esc(title)}">
      ${name}${c.dirty ? '<span class="co-dirty" title="Uncommitted changes">●</span>' : ''}
      ${changesHtml(c.changes)}${c.ahead ? `<span class="co-ahead" title="Commits not pushed">↑${c.ahead}</span>` : ''}
      <span class="co-space"></span>${!c.open && c.count ? `<span class="pcount">${c.count}</span>` : ''}
      ${c.delete ? `<button class="ib co-del" data-path="${esc(c.path)}" title="Delete this worktree…">${icon('trash')}</button>` : ''}
      <button class="ib co-new" data-path="${esc(c.path)}" title="New chat in ${esc(c.main ? 'the project folder' : 'this worktree')}">${icon('plus')}</button></div>`;
  }
  if (c.open || !c.head) {
    // While a past chat is shown, it's the one highlighted.
    const sel = m.list.past ? null : m.list.selected;
    for (const r of c.agents) html += rowHtml(r, sel);
    for (const r of c.past) html += pastRowHtml(r);
    if (c.older.length) {
      html += `<div class="older-head" data-path="${esc(c.path)}"><span class="caret">${c.older_open ? '▾' : '▸'}</span>Older (${c.older.length})</div>`;
      if (c.older_open) for (const r of c.older) html += pastRowHtml(r);
    }
  }
  return html + '</div>';
}

function renderList() {
  if (renaming?.where === 'list') return; // don't wipe the rename box
  const list = $('list');
  const m = model;
  if (m.daemon.state === 'starting') { list.innerHTML = '<div class="list-note">Starting…</div>'; return; }
  if (!m.list.projects.length && !m.list.terminals.length) {
    list.innerHTML = m.list.total ? '<div class="list-note">No sessions match the search.</div>' : '';
    return;
  }
  const scroll = list.scrollTop;
  const sel = m.list.past ? null : m.list.selected;
  let html = '';
  // What needs me, on top (also listed under its project).
  if (m.list.needs.length) {
    html += '<div class="needs"><div class="sec">Needs you</div>';
    for (const r of m.list.needs) html += rowHtml(r, sel);
    html += '</div>';
  }
  if (m.list.projects.length) html += `<div class="sec">Projects<span class="spacer"></span><button class="ib sec-add" title="New session in a folder… (⌘N)">${icon('plus')}</button></div>`;
  for (const p of m.list.projects) {
    html += `<div class="project ${p.git ? 'git' : ''}"><div class="project-head" data-root="${esc(p.root)}" title="${esc(p.root)}">
      ${icon('repo')}<span class="pname">${esc(p.name)}</span>
      ${p.waiting ? `<span class="pwait">${p.waiting} waiting</span>` : ''}
      ${p.cleanable ? `<button class="cleanup" data-root="${esc(p.root)}" title="Remove ended and idle sessions">Clean up</button>` : ''}
      ${p.collapsed && p.count ? `<span class="pcount">${p.count}</span>` : ''}</div>`;
    if (!p.collapsed) {
      for (const c of p.checkouts) html += checkoutHtml(c, m);
      if (p.git) html += `<div class="new-wt" data-root="${esc(p.root)}" title="A new branch and folder for parallel work, with a chat in it">${icon('plus')}New worktree…</div>`;
    }
    html += '</div>';
  }
  // Terminals belong to no project: their own section, after the projects.
  if (m.list.terminals.length) {
    html += `<div class="terminals"><div class="sec">Terminals<span class="spacer"></span><button class="ib sec-term" title="New terminal (⌘T)">${icon('plus')}</button></div>`;
    for (const r of m.list.terminals) html += rowHtml(r, sel);
    html += '</div>';
  }
  list.innerHTML = html;
  list.scrollTop = scroll;
}

// A past chat, read-only until something is typed into it (then it's a live session again
// and shows in a pane like the others).
let pastView = null;
function renderPast(force) {
  const pv = model.list.past;
  const el = $('past');
  const showing = !!pv && page === 'sessions';
  el.hidden = !showing;
  $('panes').hidden = showing;
  if (showing) $('empty').hidden = true;
  if (!showing) { if (pastView?.id) { pastView.close(); pastView.id = null; } return; }
  if (!pastView) pastView = new ChatView($('past-chat'), { onSent: () => {} });
  const place = pv.place ? placeHtml(pv.place) : (pv.branch ? esc(`⎇ ${pv.branch}`) : '');
  $('past-title').innerHTML = `<span class="tname">${esc(pv.name)}</span> <span class="tmeta">· ${esc(pv.tool)}${place ? ' · ' + place : ''}</span><span class="tfolder">${esc(pv.folder)}</span>`;
  $('past-when').textContent = `ended ${pv.when}`;
  // A session that ran in its terminal view continues there; a chat continues by typing.
  $('past-chat').hidden = false;
  $('past-chat').querySelector('.chat-box').hidden = !pv.can_chat;
  fillBanner($('past-banner'), pv.chat ? null : (pv.can_chat
    ? 'This session ran in its terminal view. Type below to continue it as a chat, or continue it there.'
    : 'This session ran in its terminal view.'),
    pv.chat ? [] : [{ label: 'Continue in terminal', primary: !pv.can_chat, run: () => reopenPast(pv.id) }]);
  if (pastView.id !== pv.id || force) {
    pastView.show(pv.id, force);
    if (canFocusTerm() || document.activeElement === $('list')) setTimeout(() => pastView.focus(), 0);
  }
}
async function reopenPast(id) {
  try { await invoke('reopen', { id, ...termSize() }); } catch (e) { setBanner(String(e), [], true); }
}

function renderMarks() {
  const n = model.list.marked;
  $('marks-bar').hidden = !n;
  $('marks-count').textContent = `${n} selected`;
  $('marks-kill').textContent = 'Close…';
}
// The selection's sessions (`live`) and / or past chats (`past`): to close or delete.
async function askMarked(live, past) {
  const list = await invoke('marked_list', { live, past }).catch(() => null);
  if (list && (list.items.length || list.past.length)) showBulk(list);
}

// The banner above the panes (the app's own messages); each pane has one for its session.
let daemonBanner = false;
function setBanner(text, buttons = [], error = false) {
  // A message without buttons can be put away (nothing else clears it).
  if (text && !buttons.length) buttons = [{ label: 'OK', run: () => { setBanner(null); focusTerm(); } }];
  fillBanner($('banner'), text, buttons, error);
}
function fillBanner(b, text, buttons = [], error = false) {
  if (!text) { b.hidden = true; b.innerHTML = ''; return; }
  b.hidden = false;
  b.classList.toggle('error', error);
  b.innerHTML = `<span>${esc(text)}</span><span class="spacer"></span>` +
    buttons.map((x, i) => `<button data-i="${i}" class="${x.primary ? 'primary' : ''}">${esc(x.label)}</button>`).join(' ');
  b.querySelectorAll('button').forEach((el) => { el.onclick = buttons[+el.dataset.i].run; });
}

// ---------------------------------------------------------------------------------------
// Clicks

$('list').addEventListener('click', (e) => {
  const clean = e.target.closest('.cleanup');
  if (clean) { askCleanup(clean.dataset.root); return; }
  if (e.target.closest('.sec-add')) { openNew(); return; }
  if (e.target.closest('.sec-term')) { newTerminal(); return; }
  const coDel = e.target.closest('.co-del');
  if (coDel) { askDeleteWorktree(coDel.dataset.path); return; }
  const coNew = e.target.closest('.co-new');
  if (coNew) { newChat(coNew.dataset.path); return; }
  const coHead = e.target.closest('.co-head');
  if (coHead) { invoke('toggle_checkout', { path: coHead.dataset.path }); return; }
  const older = e.target.closest('.older-head');
  if (older) { invoke('toggle_older', { path: older.dataset.path }); return; }
  const wt = e.target.closest('.new-wt');
  if (wt) { openWorktree(wt.dataset.root); return; }
  const past = e.target.closest('.row.past');
  if (past && (e.metaKey || e.shiftKey)) {
    invoke('mark', { id: past.dataset.past, mode: e.metaKey ? 'toggle' : 'range' });
    $('list').focus();
    return;
  }
  if (past) {
    invoke('open_past', { id: past.dataset.past });
    if (model?.catch_up) invoke('close_catch_up');
    if (page !== 'sessions') showPage('sessions');
    return;
  }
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
    if (model?.catch_up) invoke('close_catch_up'); // picked a session: that's where you go
    if (page !== 'sessions') showPage('sessions');
    // Not while a name is being edited: the click that starts a double-click would
    // otherwise take the focus from the rename box and close it.
    setTimeout(() => { if (!renaming) focusTerm(); }, 0);
  }
});
$('list').addEventListener('keydown', (e) => {
  if (e.target !== $('list')) return; // not while renaming
  if ((e.key === 'Backspace' || e.key === 'Delete') && !e.metaKey) {
    e.preventDefault();
    if (model?.list.marked > 1) askMarked(true, true);
    else if (model?.list.selected) askKill(model.list.selected);
  } else if (e.key === 'Escape' && model?.list.marked) {
    e.preventDefault();
    invoke('mark', { mode: 'clear' });
  }
});
$('marks-kill').onclick = () => askMarked(true, true);
$('marks-clear').onclick = () => { invoke('mark', { mode: 'clear' }); focusTerm(); };
$('list').addEventListener('dblclick', (e) => {
  const row = e.target.closest('.row:not(.past)');
  if (row && e.target.closest('.name')) startRename(row.dataset.id);
});
$('list').addEventListener('contextmenu', (e) => {
  const row = e.target.closest('.row');
  const co = e.target.closest('.co-head');
  const head = e.target.closest('.project-head');
  if (!row && !co && !head) return;
  e.preventDefault();
  if (row?.classList.contains('past')) invoke('past_menu', { id: row.dataset.past });
  else if (row) invoke('session_menu', { id: row.dataset.id });
  else if (co) invoke('place_menu', { path: co.dataset.path, project: false });
  else invoke('place_menu', { path: head.dataset.root, project: true });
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
  if (!nameEl && panes.has(id)) {
    where = 'header';
    nameEl = panes.get(id).el.querySelector('.ptitle .tname');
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
    if (!renaming) { renderList(); renderPanes(); }
    if (refocus && !renaming) focusTerm();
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
    for (const r of p.agents) if (r.id === id) return r;
  }
  for (const r of model?.list.terminals || []) if (r.id === id) return r;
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
  if (list.items.length > 1 || list.past.length) { showBulk(list); return; }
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
    focusTerm();
  } catch (e) { $('kill-error').textContent = String(e); }
}
// Several at once: the selection, "Clean up", or "… here" on a project or checkout.
// Sessions are closed (agents kept as past chats); past chats are deleted for good. Each can
// be unticked.
let bulkDone = false;
function showBulk(list) {
  bulkDone = false;
  $('bulk-title').textContent = list.title;
  $('bulk-lines').innerHTML = list.lines.map((l) => `<p>${esc(l)}</p>`).join('');
  $('bulk-warning').textContent = list.warning || '';
  $('bulk-items').innerHTML =
    list.items.map((i) => `<label class="check"><input type="checkbox" checked data-id="${esc(i.id)}"><span>${esc(i.name)}<small>${esc(i.detail)}</small>${i.branch ? `<span class="wt">⎇ ${esc(i.branch)}</span>` : ''}</span></label>`).join('') +
    list.past.map((i) => `<label class="check past"><input type="checkbox" checked data-past="${esc(i.id)}"><span>${esc(i.name)}<small>${esc(i.detail)}</small></span></label>`).join('');
  $('bulk-wt-row').hidden = !list.items.some((i) => i.branch);
  $('bulk-wt').checked = true;
  $('bulk-error').textContent = '';
  $('bulk-ok').hidden = false;
  $('bulk-cancel').textContent = 'Cancel';
  bulkCount();
  $('bulk-dialog').showModal();
  $('bulk-cancel').focus();
}
function bulkIds() {
  return [...$('bulk-items').querySelectorAll('input[data-id]:checked')].map((el) => el.dataset.id);
}
function bulkPast() {
  return [...$('bulk-items').querySelectorAll('input[data-past]:checked')].map((el) => el.dataset.past);
}
function bulkCount() {
  const n = bulkIds().length;
  const m = bulkPast().length;
  const close = n === 1 ? 'Close 1 session' : `Close ${n} sessions`;
  const del = m === 1 ? '1 past chat' : `${m} past chats`;
  $('bulk-ok').textContent = n && m ? `${close} and delete ${del}` : m ? `Delete ${del}` : close;
  $('bulk-ok').disabled = n + m === 0;
}
$('bulk-items').addEventListener('change', bulkCount);
$('bulk-ok').onclick = async () => {
  const ids = bulkIds();
  const past = bulkPast();
  if (!ids.length && !past.length) return;
  $('bulk-ok').disabled = true;
  $('bulk-ok').textContent = ids.length ? 'Closing…' : 'Deleting…';
  let failed;
  try {
    failed = await invoke('close_many', { ids, past, deleteWorktrees: !$('bulk-wt-row').hidden && $('bulk-wt').checked });
  } catch (e) { failed = [String(e)]; }
  if (!failed.length) { $('bulk-dialog').close(); focusTerm(); return; }
  // Some couldn't go all the way (e.g. a worktree with changes): say which, then Close.
  bulkDone = true;
  $('bulk-error').textContent = failed.join('\n');
  $('bulk-ok').hidden = true;
  $('bulk-cancel').textContent = 'Close';
  $('bulk-cancel').focus();
};
$('bulk-cancel').onclick = () => { $('bulk-dialog').close(); focusTerm(); };
async function askCleanup(root) {
  const list = await invoke('cleanup_list', { root }).catch(() => null);
  if (list?.items.length) showBulk(list);
}
// "Close all / idle and finished / Delete past chats here…" (`what`: all, idle, past).
async function askHere(path, what) {
  const list = await invoke('here_list', { path, what }).catch((e) => { setBanner(String(e), [], true); return null; });
  if (list && (list.items.length || list.past.length)) showBulk(list);
}

// "Delete worktree…": what will happen (from Rust), then the daemon removes it.
let wtDelete = null; // { path, force }
function askDeleteWorktree(path) {
  const c = (model?.list.projects || []).flatMap((p) => p.checkouts).find((x) => x.path === path);
  if (!c?.delete) return;
  const d = c.delete;
  wtDelete = { path, force: d.force };
  $('wtdel-title').textContent = d.title;
  $('wtdel-lines').innerHTML = d.lines.map((l) => `<p>${esc(l)}</p>`).join('');
  $('wtdel-warning').textContent = d.warning || '';
  $('wtdel-error').textContent = '';
  $('wtdel-ok').textContent = d.button;
  $('wtdel-ok').disabled = false;
  $('wtdel-dialog').showModal();
  $('wtdel-cancel').focus();
}
$('wtdel-cancel').onclick = () => { $('wtdel-dialog').close(); focusTerm(); };
$('wtdel-ok').onclick = async () => {
  if (!wtDelete) return;
  const label = $('wtdel-ok').textContent;
  $('wtdel-ok').disabled = true;
  $('wtdel-ok').textContent = 'Deleting…';
  try {
    await invoke('delete_worktree', wtDelete);
    $('wtdel-dialog').close();
    wtDelete = null;
    focusTerm();
  } catch (e) {
    $('wtdel-error').textContent = String(e);
    $('wtdel-ok').disabled = false;
    $('wtdel-ok').textContent = label;
  }
};

$('kill-ok').onclick = () => doKill(false);
$('kill-worktree').onclick = () => doKill(true);
$('kill-cancel').onclick = () => { $('kill-dialog').close(); focusTerm(); };

// ---------------------------------------------------------------------------------------
// New session

let toolsCache = null;
let chatInfo = { default: true, tools: ['claude'] }; // which tools can chat, and the setting
let newTodo = null; // the card being started ("▶ Start"), if any: { id, text, title, root }
async function openNew(todo) {
  newTodo = todo && todo.id != null ? todo : null;
  $('new-title').textContent = newTodo ? 'Start an agent on the card' : 'New session';
  $('new-error').textContent = '';
  $('new-start').disabled = false;
  $('new-start').textContent = 'Start';
  try { toolsCache = await invoke('tools'); } catch (e) { toolsCache = toolsCache || ['claude']; }
  try { chatInfo = await invoke('chat_info'); } catch (e) { /* as before */ }
  $('new-chat').checked = chatInfo.default;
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
  $('new-chat-row').hidden = !chatInfo.tools.includes($('new-tool').value);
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
$('new-cancel').onclick = () => { $('new-dialog').close(); focusTerm(); };
$('new-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  $('new-start').disabled = true;
  $('new-start').textContent = $('new-worktree').checked ? 'Creating the worktree…' : 'Starting…';
  $('new-error').textContent = '';
  const size = termSize();
  const spec = {
    tool: $('new-tool').value, name: $('new-name').value, model: $('new-model').value, prompt: $('new-prompt').value,
    folder: $('new-folder').value, worktree: $('new-worktree').checked, cols: size.cols, rows: size.rows,
    todo: newTodo && $('new-tool').value !== 'shell' ? newTodo.id : null,
    chat: !$('new-chat-row').hidden && $('new-chat').checked,
  };
  try {
    await invoke('create', { spec });
    $('new-dialog').close();
    // Started from the board: stay there and watch the card go.
    if (spec.todo != null && page === 'board') { renderBoard(true); $('board-cols').focus(); return; }
    showPage('sessions');
    focusTerm();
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

// "+ New chat": a chat in `folder` (a checkout), or in the selected session's checkout.
async function newChat(folder) {
  try {
    await invoke('new_chat', { folder: folder || model?.list.chat_folder || '', worktree: false, branch: null, ...termSize() });
    showPage('sessions');
    setTimeout(focusTerm, 0);
  } catch (e) { setBanner(`Couldn't start a chat: ${e}`, [], true); }
}

// "+ New worktree…": a branch name (new, from the main branch; or an existing branch), then a
// chat in it.
let wtRoot = null;
async function openWorktree(root) {
  wtRoot = root;
  const name = root.split('/').filter(Boolean).pop() || root;
  $('wt-title').textContent = `New worktree in ${name}`;
  $('wt-branch').value = '';
  $('wt-error').textContent = '';
  $('wt-start').disabled = false;
  $('wt-start').textContent = 'Create and start a chat';
  const branches = await invoke('branches', { root }).catch(() => []);
  $('wt-branches').innerHTML = branches.map((b) => `<option value="${esc(b)}"></option>`).join('');
  $('wt-dialog').dataset.branches = JSON.stringify(branches);
  wtHint();
  $('wt-dialog').showModal();
  $('wt-branch').focus();
}
function wtHint() {
  const b = $('wt-branch').value.trim();
  const known = JSON.parse($('wt-dialog').dataset.branches || '[]');
  $('wt-hint').textContent = !b ? 'A new branch from the current one, or pick an existing branch to work on it.'
    : known.includes(b) ? `Checks out the existing branch ${b} in a new folder.`
    : `Makes the new branch ${b} from the current one.`;
}
$('wt-branch').addEventListener('input', wtHint);
$('wt-cancel').onclick = () => { $('wt-dialog').close(); focusTerm(); };
$('wt-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const branch = $('wt-branch').value.trim();
  if (!branch) { $('wt-error').textContent = 'Give the branch a name.'; return; }
  $('wt-start').disabled = true;
  $('wt-start').textContent = 'Creating the worktree…';
  $('wt-error').textContent = '';
  try {
    await invoke('new_chat', { folder: wtRoot, worktree: true, branch, ...termSize() });
    $('wt-dialog').close();
    showPage('sessions');
    setTimeout(focusTerm, 0);
  } catch (err) {
    $('wt-error').textContent = String(err);
    $('wt-start').disabled = false;
    $('wt-start').textContent = 'Create and start a chat';
  }
});

async function newTerminal() {
  try {
    await invoke('new_terminal', termSize());
    showPage('sessions');
    focusTerm();
  } catch (e) { setBanner(`Couldn't open a terminal: ${e}`, [], true); }
}

// ---------------------------------------------------------------------------------------
// MCP page

let mcpTimer = null;
let mcpOpen = new Set();
let mcpData = null;
function showPage(p) {
  const was = page;
  page = p;
  $('mcp-page').hidden = p !== 'mcp';
  $('board-page').hidden = p !== 'board';
  $('reviews-page').hidden = p !== 'reviews';
  renderTabs();
  if (model) renderCatchUp(model);
  clearTimeout(mcpTimer);
  if (was === 'reviews' && p !== 'reviews') invoke('reviews_open', { open: false }).catch(() => {});
  if (p === 'mcp') loadMcp(false);
  else if (p === 'board') { renderBoard(true); $('board-cols').focus(); }
  else if (p === 'reviews') {
    rvShownKey = null;
    renderReviews();
    $('rv-list').focus();
    // Opening the tab asks GitHub again (in the background).
    invoke('reviews_open', { open: true }).catch((e) => rvMessage(String(e), true));
  }
  else {
    if (model) { renderPanes(); renderPast(false); }
    setTimeout(() => { for (const x of panes.values()) x.fit.fit(); if (!renaming && $('catchup').hidden) focusTerm(); }, 0);
  }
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
// Board: cards in four columns (to do, in progress, to review, done), each optionally
// tagged with a project. A card can start an agent; the daemon then moves it along as the
// agent works and finishes. What's shown comes from Rust (`board_view`); this draws it and
// turns clicks, keys and drags into `todo_op`s.

let boardSel = null;    // selected card id
let boardDrag = null;   // id of the card being dragged
let composing = null;   // column whose "Add a card" box is open
let boardChips = [];    // the filter buttons, in order
let cardEditing = null; // the card in the dialog (null: a new one)
let newCardColumn = 'todo';

function renderTabs() {
  const b = model?.board;
  document.querySelectorAll('.tab-count').forEach((el) => {
    el.textContent = b && b.open ? String(b.open) : '';
    el.classList.toggle('review', !!(b && b.review));
  });
  document.querySelectorAll('.nav[data-page="board"]').forEach((el) => {
    el.title = b && b.review ? `Board (⌘B) · ${b.review} to review` : 'Board (⌘B)';
  });
  const r = model?.reviews;
  document.querySelectorAll('.rv-count').forEach((el) => {
    el.textContent = r && r.count ? String(r.count) : '';
    el.classList.toggle('review', !!(r && r.to_review));
  });
  document.querySelectorAll('.nav[data-page="reviews"]').forEach((el) => {
    el.title = r && r.to_review ? `PR reviews (⌘P) · ${r.to_review} to review` : 'PR reviews (⌘P)';
  });
  document.querySelectorAll('.nav[data-page]').forEach((t) => t.classList.toggle('on', t.dataset.page === page));
}
// A page's button opens it; again, back to the sessions.
document.querySelectorAll('.nav[data-page]').forEach((t) => {
  t.onclick = () => showPage(page === t.dataset.page ? 'sessions' : t.dataset.page);
});

function boardColumns() { return model ? model.board.columns : []; }
function cardById(id) {
  for (const c of boardColumns()) { const t = c.cards.find((x) => x.id === id); if (t) return t; }
  return null;
}
function sameFilter(a, b) { return a.kind === b.kind && (a.project || null) === (b.project || null); }
function filterProject() { const f = model?.board.filter; return f && f.kind === 'project' ? f.project : null; }

function renderBoard(force) {
  if (page !== 'board' || !model || boardDrag != null) return;
  const b = model.board;
  boardChips = [{ f: { kind: 'all' }, label: 'All', n: b.open }];
  for (const t of b.tags) boardChips.push({ f: { kind: 'project', project: t.root }, label: t.name, n: t.count, color: t.color, title: t.root });
  if (b.personal != null) boardChips.push({ f: { kind: 'no_project' }, label: 'No project', n: b.personal, title: 'Cards without a project' });
  $('board-filters').innerHTML = boardChips.map((c, i) => `<button class="chip${sameFilter(c.f, b.filter) ? ' on' : ''}" data-i="${i}" title="${esc(c.title || '')}">${c.color != null ? `<span class="dot tag-${c.color}"></span>` : ''}${esc(c.label)}${c.n ? ` <span class="n">${c.n}</span>` : ''}</button>`).join('');
  // Not while a card is being typed in the "Add a card" box (unless asked to).
  const box = document.querySelector('.bcol-add textarea');
  const typing = box && document.activeElement === box;
  if (typing && !force) return;
  const draft = box ? box.value : '';
  if (boardSel != null && !cardById(boardSel)) boardSel = null;
  $('board-cols').innerHTML = b.columns.map(columnHtml).join('');
  const again = document.querySelector('.bcol-add textarea');
  if (again) { again.value = draft; if (typing || force) again.focus(); }
}

const emptyColumn = {
  todo: 'Nothing to do.',
  doing: 'Cards whose agent is working show up here.',
  review: 'Cards whose agent finished show up here.',
  done: 'Nothing done yet.',
};
function columnHtml(c) {
  const clear = c.key === 'done' && c.cards.length ? '<button class="bclear" title="Delete the done cards shown">Clear</button>' : '';
  const cards = c.cards.length ? c.cards.map(cardHtml).join('') : `<div class="bcol-empty">${emptyColumn[c.key]}</div>`;
  const add = c.key === 'done' ? '' : composing === c.key
    ? '<div class="bcol-add"><textarea rows="2" placeholder="Title for the card…" spellcheck="false"></textarea><div class="hint">Return adds it · Esc closes</div></div>'
    : '<div class="bcol-add"><button class="badd">+ Add a card</button></div>';
  return `<div class="bcol" data-col="${c.key}"><div class="bcol-head"><span>${esc(c.label)}</span><span class="n">${c.cards.length}</span><span class="spacer"></span>${clear}</div>
    <div class="bcol-cards">${cards}</div>${add}</div>`;
}
function cardHtml(t) {
  const cls = ['card'];
  if (t.id === boardSel) cls.push('selected');
  if (t.done) cls.push('is-done');
  const notes = t.notes ? `<div class="cnotes">${esc(t.notes)}</div>` : '';
  const tag = t.tag ? `<span class="ctag tag-${t.color}" title="${esc(t.project)}">${esc(t.tag)}</span>` : '';
  const agent = t.session ? `<span class="cagent" data-sid="${esc(t.session)}" title="Go to the agent"><span class="glyph ${t.class}">${esc(t.glyph)}</span>${esc(t.session_name)} <span class="what">· ${esc(t.agent)}</span></span>` : '';
  const start = t.can_start ? '<button class="cstart" title="Start an agent on this card">▶ Start</button>' : '';
  return `<div class="${cls.join(' ')}" data-id="${t.id}" draggable="true">${start}<div class="ctitle">${esc(t.text)}</div>${notes}<div class="cmeta">${tag}${agent}</div></div>`;
}

async function todoOp(op) {
  try { return await invoke('todo_op', { op }); } catch (e) { setBanner(`Board: ${e}`, [], true); return null; }
}
// The model right now (after a change), so the board shows it at once.
async function refreshModel() {
  try { render(await invoke('model')); } catch (e) { /* the next model event will do */ }
}
function goToSession(id) {
  invoke('select', { id });
  showPage('sessions');
}
function startCard(t) {
  boardSel = t.id;
  openNew({ id: t.id, text: t.prompt, title: t.title, root: t.project || model?.list.folder || '' });
}
// The card at `id` goes away from where it is: select its neighbour in the column.
function selectNeighbour(id) {
  for (const c of boardColumns()) {
    const i = c.cards.findIndex((x) => x.id === id);
    if (i >= 0) { boardSel = (c.cards[i + 1] || c.cards[i - 1] || {}).id ?? null; return; }
  }
}

$('board-filters').addEventListener('click', (e) => {
  const chip = e.target.closest('.chip');
  if (!chip) return;
  invoke('board_filter', { filter: boardChips[+chip.dataset.i].f });
  $('board-cols').focus();
});

$('board-cols').addEventListener('click', (e) => {
  if (e.target.closest('textarea')) return;
  if (e.target.closest('.bclear')) {
    const done = boardColumns().find((c) => c.key === 'done');
    todoOp({ op: 'clear_done', ids: done ? done.cards.map((t) => t.id) : [] }).then(refreshModel);
    return;
  }
  const add = e.target.closest('.badd');
  if (add) { composing = add.closest('.bcol').dataset.col; renderBoard(true); return; }
  const agent = e.target.closest('.cagent');
  if (agent) { goToSession(agent.dataset.sid); return; }
  const el = e.target.closest('.card');
  if (!el) return;
  const t = cardById(+el.dataset.id);
  if (!t) return;
  boardSel = t.id;
  renderBoard(true);
  if (e.target.closest('.cstart')) { startCard(t); return; }
  openCard(t);
});

// "Add a card": Return adds it (tagged with the project being shown) and keeps the box
// open for the next one; Esc (or leaving it empty) closes it.
$('board-cols').addEventListener('keydown', async (e) => {
  const box = e.target.closest('.bcol-add textarea');
  if (!box) return;
  e.stopPropagation();
  if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault();
    const text = box.value.trim();
    if (!text) { composing = null; renderBoard(true); $('board-cols').focus(); return; }
    box.value = '';
    const t = await todoOp({ op: 'add', project: filterProject(), text, column: box.closest('.bcol').dataset.col });
    if (t) boardSel = t.id;
    await refreshModel();
    renderBoard(true);
  } else if (e.key === 'Escape') {
    e.preventDefault();
    composing = null;
    renderBoard(true);
    $('board-cols').focus();
  }
});
$('board-cols').addEventListener('focusout', (e) => {
  const box = e.target.closest?.('.bcol-add textarea');
  if (box && !box.value.trim()) setTimeout(() => {
    if (document.activeElement !== document.querySelector('.bcol-add textarea')) { composing = null; renderBoard(); }
  }, 150);
});

// Keys on the board: arrows select, Return opens, Space done / not done, ⌫ deletes.
$('board-cols').addEventListener('keydown', (e) => {
  if (e.target !== $('board-cols') || document.querySelector('dialog[open]')) return;
  const cols = boardColumns();
  let ci = cols.findIndex((c) => c.cards.some((t) => t.id === boardSel));
  let i = ci >= 0 ? cols[ci].cards.findIndex((t) => t.id === boardSel) : -1;
  const t = ci >= 0 ? cols[ci].cards[i] : null;
  const select = (c, j) => {
    const col = cols[c];
    if (!col || !col.cards.length) return false;
    boardSel = col.cards[Math.max(0, Math.min(col.cards.length - 1, j))].id;
    renderBoard(true);
    return true;
  };
  if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
    e.preventDefault();
    if (!t) { select(cols.findIndex((c) => c.cards.length), 0); return; }
    select(ci, i + (e.key === 'ArrowDown' ? 1 : -1));
  } else if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
    e.preventDefault();
    const d = e.key === 'ArrowRight' ? 1 : -1;
    for (let c = (ci < 0 ? 0 : ci + d); c >= 0 && c < cols.length; c += d) if (select(c, Math.max(i, 0))) return;
  } else if (!t) {
    return;
  } else if (e.key === 'Enter') {
    e.preventDefault();
    openCard(t);
  } else if (e.key === ' ') {
    e.preventDefault();
    selectNeighbour(t.id);
    todoOp({ op: 'done', id: t.id, done: !t.done }).then(refreshModel);
  } else if (e.key === 'Backspace' || e.key === 'Delete') {
    e.preventDefault();
    selectNeighbour(t.id);
    todoOp({ op: 'delete', id: t.id }).then(refreshModel);
  }
});

// Drag a card to another place or column.
function clearDropMarks() {
  document.querySelectorAll('.drop-before, .drop-end').forEach((el) => el.classList.remove('drop-before', 'drop-end'));
}
$('board-cols').addEventListener('dragstart', (e) => {
  const el = e.target.closest?.('.card');
  if (!el) return;
  boardDrag = +el.dataset.id;
  el.classList.add('dragging');
  e.dataTransfer.effectAllowed = 'move';
  e.dataTransfer.setData('text/plain', String(boardDrag));
});
$('board-cols').addEventListener('dragover', (e) => {
  const col = e.target.closest?.('.bcol');
  if (boardDrag == null || !col) return;
  e.preventDefault();
  clearDropMarks();
  const cards = [...col.querySelectorAll('.card')].filter((c) => +c.dataset.id !== boardDrag);
  const before = cards.find((c) => { const r = c.getBoundingClientRect(); return e.clientY < r.top + r.height / 2; });
  if (before) before.classList.add('drop-before'); else col.classList.add('drop-end');
});
$('board-cols').addEventListener('drop', (e) => {
  e.preventDefault();
  const id = boardDrag;
  const before = document.querySelector('.card.drop-before');
  const col = (before || document.querySelector('.bcol.drop-end'))?.closest('.bcol');
  clearDropMarks();
  if (id == null || !col) return;
  const column = col.dataset.col;
  const beforeId = before ? +before.dataset.id : null;
  // Dropped where it already is: nothing to do.
  const ids = [...col.querySelectorAll('.card')].map((c) => +c.dataset.id);
  const at = ids.indexOf(id);
  if (at >= 0 && (beforeId === null ? at === ids.length - 1 : ids[at + 1] === beforeId)) return;
  boardSel = id;
  todoOp({ op: 'move', id, column, before: beforeId }).then(refreshModel);
});
$('board-cols').addEventListener('dragend', () => {
  boardDrag = null;
  clearDropMarks();
  renderBoard(true);
});

// The card dialog: title, notes, project; Delete; Start agent.
let cardProject = '';
function openCard(t, column) {
  cardEditing = t || null;
  newCardColumn = column || 'todo';
  $('card-heading').textContent = t ? 'Card' : 'New card';
  $('card-title').value = t ? t.text : '';
  $('card-notes').value = t ? t.notes : '';
  const projects = model?.list.all_projects || [];
  cardProject = t ? (t.project || '') : (filterProject() || '');
  let opts = '<option value="">No project</option>' + projects.map((p) => `<option value="${esc(p.root)}">${esc(p.name)}</option>`).join('');
  if (cardProject && !projects.some((p) => p.root === cardProject)) opts += `<option value="${esc(cardProject)}">${esc(cardProject.split('/').pop())}</option>`;
  opts += '<option value="__pick">Choose a folder…</option>';
  $('card-project').innerHTML = opts;
  $('card-project').value = cardProject;
  $('card-agent').textContent = t && t.session ? `Agent: ${t.session_name} · ${t.agent}` : '';
  $('card-agent').hidden = !(t && t.session);
  $('card-delete').hidden = !t;
  $('card-start').hidden = t ? !t.can_start : false;
  $('card-error').textContent = '';
  $('card-dialog').showModal();
  $('card-title').focus();
}
$('card-project').onchange = async () => {
  const sel = $('card-project');
  if (sel.value !== '__pick') { cardProject = sel.value; return; }
  const picked = await invoke('pick_folder', { start: cardProject || model?.list.folder || '' }).catch(() => null);
  if (picked) {
    if (![...sel.options].some((o) => o.value === picked)) {
      const o = document.createElement('option');
      o.value = picked;
      o.textContent = picked.split('/').pop();
      sel.insertBefore(o, sel.lastElementChild);
    }
    cardProject = picked;
  }
  sel.value = cardProject;
};
// Save the dialog's card; returns its id (null if it couldn't).
async function saveCard() {
  const text = $('card-title').value.trim();
  if (!text) { $('card-error').textContent = 'A card needs a title.'; $('card-title').focus(); return null; }
  const notes = $('card-notes').value;
  const project = cardProject || null;
  const t = cardEditing;
  if (!t) {
    const added = await todoOp({ op: 'add', project, text, notes, column: newCardColumn });
    return added ? added.id : null;
  }
  if (text !== t.text || notes !== t.notes) if (!await todoOp({ op: 'edit', id: t.id, text, notes })) return null;
  if (project !== (t.project || null)) if (!await todoOp({ op: 'tag', id: t.id, project })) return null;
  return t.id;
}
$('card-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const id = await saveCard();
  if (id == null) return;
  boardSel = id;
  $('card-dialog').close();
  await refreshModel();
  $('board-cols').focus();
});
$('card-start').onclick = async () => {
  const id = await saveCard();
  if (id == null) return;
  $('card-dialog').close();
  await refreshModel();
  const t = cardById(id);
  if (t && t.can_start) startCard(t);
};
$('card-delete').onclick = async () => {
  const t = cardEditing;
  $('card-dialog').close();
  if (!t) return;
  selectNeighbour(t.id);
  await todoOp({ op: 'delete', id: t.id });
  await refreshModel();
  $('board-cols').focus();
};
$('card-cancel').onclick = () => { $('card-dialog').close(); $('board-cols').focus(); };
// ⌘Return saves from anywhere in the dialog (Return in the notes is a new line).
$('card-dialog').addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && e.metaKey) { e.preventDefault(); $('card-form').requestSubmit(); }
});

// ---------------------------------------------------------------------------------------
// PR reviews: my open PRs on GitHub (asked for review, or mine), each reviewed by an agent
// when asked. What's shown comes from Rust (`model.reviews`); this draws it and turns
// clicks into commands.

let rvShownKey = null;   // the PR whose review is drawn on the right
let rvShownJson = '';    // … and how it was drawn (don't redraw an unchanged one: keeps a selection)
function rvMessage(text, error) {
  const b = $('rv-msg');
  if (!text) { b.hidden = true; b.innerHTML = ''; return; }
  fillBanner(b, text, [{ label: 'OK', run: () => rvMessage(null) }], error);
}

function renderReviews() {
  if (page !== 'reviews' || !model) return;
  const r = model.reviews;
  $('rv-all').textContent = r.to_review ? `Review all (${r.to_review})` : 'Review all';
  $('rv-all').disabled = !r.to_review;
  $('rv-checked').textContent = r.busy ? `${r.checked} · ${r.busy} reviewing` : r.checked;
  $('rv-checked').classList.toggle('busy', r.checking || r.busy > 0);
  $('rv-refresh').disabled = r.checking;
  $('rv-login').textContent = r.login ? `@${r.login}` : '';
  const list = $('rv-list');
  const scroll = list.scrollTop;
  let html = r.problem ? `<div class="rv-problem"><b>Can't list your PRs.</b> ${esc(r.problem)}</div>` : '';
  if (!r.loaded) html += '<div class="list-note">Asking GitHub…</div>';
  else if (!r.groups.length && !r.problem) {
    html += `<div class="list-note">${r.checking ? 'Asking GitHub…' : 'No open pull requests waiting for you, and none of your own.'}</div>`;
  }
  for (const g of r.groups) {
    html += `<div class="rv-group">${esc(g.title)} <span class="n">${g.rows.length}</span></div>`;
    for (const row of g.rows) html += rvRowHtml(row);
  }
  list.innerHTML = html;
  list.scrollTop = scroll;
  renderReviewDetail(r.detail);
}
function rvRowHtml(row) {
  const status = row.needs_folder
    ? `<button class="rv-choose" data-repo="${esc(row.repo)}" title="Where is ${esc(row.repo)} cloned on this Mac?">Choose folder…</button><span class="rv-nofolder">no folder for ${esc(row.repo)}</span>`
    : `<span class="rv-status ${row.class}">${esc(row.status)}</span>`;
  return `<div class="rv-row${row.selected ? ' selected' : ''}" data-key="${esc(row.key)}" title="${esc(row.key)} · ${esc(row.title)}">
    <span class="rv-mark ${row.class}">${esc(row.mark)}</span>
    <div class="rv-main"><div class="rv-l1"><span class="rv-short">${esc(row.short)}</span><span class="rv-title">${esc(row.title)}</span>${row.draft ? '<span class="rv-draft">draft</span>' : ''}</div>
      <div class="rv-l2"><span class="rv-author">@${esc(row.author)}</span>${status}</div></div>
    <span class="rv-age">${esc(row.age)}</span></div>`;
}
const SEV_TITLE = { bug: 'A bug', risk: 'A risk', question: 'A question for the author', nit: 'A small thing' };
function renderReviewDetail(d) {
  const el = $('rv-detail');
  const json = JSON.stringify(d);
  if (json === rvShownJson && el.innerHTML) return;
  const moved = (d?.key || null) !== rvShownKey;
  rvShownJson = json;
  rvShownKey = d?.key || null;
  const scroll = el.scrollTop;
  if (!d) { el.innerHTML = '<div class="list-note">Pick a pull request on the left.</div>'; return; }
  const meta = [`@${d.author}`, d.branches, d.group, d.draft ? 'draft' : ''].filter(Boolean).map(esc).join(' · ');
  const busy = d.state === 'working' || d.state === 'waiting';
  const btn = (id, label, on, title, cls = '') => `<button id="${id}" class="${cls}" ${on ? '' : 'disabled'} title="${esc(title)}">${esc(label)}</button>`;
  let body = '';
  if (d.needs_folder) {
    body += `<div class="rv-box"><p>harness doesn't know where <b>${esc(d.repo)}</b> is cloned on this Mac. Choose its folder once; reviews run in a separate checkout, so your folder and branches are never touched.</p>
      <button class="rv-choose primary" data-repo="${esc(d.repo)}">Choose folder…</button></div>`;
  }
  if (d.error) body += `<div class="rv-error"><b>The review failed.</b> ${esc(d.error)}</div>`;
  if (busy) body += `<div class="rv-working">${d.state === 'working' ? 'Reviewing… (this can take a few minutes)' : 'Waiting for a free reviewer…'}</div>`;
  if (d.verdict || d.what || d.findings.length || d.other) {
    const stale = busy || d.outdated ? ' stale' : '';
    body += `<div class="rv-review${stale}">`;
    if (d.verdict) body += `<div class="rv-verdict ${d.verdict_class}">${esc(d.verdict)}</div>`;
    if (d.what) body += `<h3>What it does</h3><p class="rv-what">${esc(d.what)}</p>`;
    body += `<h3>Findings <span class="n">${d.findings.length}</span></h3>`;
    body += d.findings.length
      ? `<ol class="rv-findings">${d.findings.map((f) => `<li><span class="sev sev-${f.severity}" title="${esc(SEV_TITLE[f.severity] || '')}">${esc(f.severity)}</span>${f.place ? `<code>${esc(f.place)}</code>` : ''}<span class="ftext">${esc(f.text)}</span></li>`).join('')}</ol>`
      : '<p class="rv-none">Nothing to report.</p>';
    if (d.other) body += `<h3>Also said</h3><pre class="rv-other">${esc(d.other)}</pre>`;
    body += '</div>';
  } else if (!busy && !d.needs_folder && !d.error) {
    body += '<p class="rv-none">Not reviewed yet. <b>Review</b> has an agent read the change and the code around it; nothing is posted anywhere.</p>';
  }
  const notes = [d.reviewed, d.posted, d.discussing ? 'a session is discussing it' : ''].filter(Boolean);
  el.innerHTML = `<div class="rv-dhead">
      <div class="rv-dtitle"><span class="rv-short">${esc(d.short)}</span> ${esc(d.title)}</div>
      <div class="rv-dmeta">${meta}</div>
      <div class="rv-actions">
        ${btn('rv-review', d.review_label, d.can_review, d.needs_folder ? 'Choose its folder first' : 'Have the agent review it (only this PR)', 'primary')}
        ${btn('rv-discuss', d.discussing ? 'Go to discussion' : 'Discuss', d.can_discuss, 'Open the review as a session, to ask about it or go deeper')}
        ${btn('rv-post', 'Post…', d.can_post, 'Post the review on GitHub as a comment (you check it first)')}
        ${btn('rv-open', 'Open on GitHub', !!d.url, d.url)}
        <span class="spacer"></span><span class="rv-notes">${notes.map(esc).join(' · ')}</span>
      </div></div>
    <div class="rv-dbody">${body}</div>`;
  el.scrollTop = moved ? 0 : scroll;
}
function rvDetail() { return model?.reviews.detail || null; }

async function rvChooseFolder(repo) {
  const picked = await invoke('pick_folder', { start: model?.list.home || '' }).catch(() => null);
  if (!picked) return;
  try { await invoke('review_folder', { repo, folder: picked }); rvMessage(null); }
  catch (e) { rvMessage(String(e), true); }
}
async function rvStart(keys, all) {
  try { await invoke('review_start', { keys, all }); } catch (e) { rvMessage(String(e), true); }
}
$('rv-all').onclick = () => rvStart([], true);
$('rv-refresh').onclick = () => invoke('reviews_refresh').catch((e) => rvMessage(String(e), true));
$('rv-list').addEventListener('click', (e) => {
  const choose = e.target.closest('.rv-choose');
  if (choose) { rvChooseFolder(choose.dataset.repo); return; }
  const row = e.target.closest('.rv-row');
  if (row) { invoke('review_select', { key: row.dataset.key }); $('rv-list').focus(); }
});
$('rv-list').addEventListener('keydown', (e) => {
  if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
    e.preventDefault();
    invoke('review_step', { delta: e.key === 'ArrowDown' ? 1 : -1 });
  }
});
$('rv-detail').addEventListener('click', async (e) => {
  const d = rvDetail();
  if (!d) return;
  const choose = e.target.closest('.rv-choose');
  if (choose) { rvChooseFolder(choose.dataset.repo); return; }
  const b = e.target.closest('button');
  if (!b) return;
  if (b.id === 'rv-review') rvStart([d.key], false);
  else if (b.id === 'rv-open') invoke('open_url', { url: d.url });
  else if (b.id === 'rv-post') openPost(d);
  else if (b.id === 'rv-discuss') {
    b.disabled = true;
    b.textContent = 'Opening…';
    try {
      await invoke('review_discuss', { key: d.key, ...termSize() });
      showPage('sessions');
      focusTerm();
    } catch (err) {
      rvMessage(String(err), true);
      rvShownJson = '';
      renderReviews();
    }
  }
});

// Post…: tick the findings to post, edit the text, confirm, post.
let postKey = null;
let postEdited = false;
let postConfirming = false;
function postKeep() {
  return [...document.querySelectorAll('#post-items input')].filter((c) => c.checked).map((c) => +c.dataset.i);
}
async function postRegenerate() {
  if (postEdited || !postKey) return;
  const text = await invoke('review_post_text', { key: postKey, keep: postKeep() }).catch(() => null);
  if (text != null) $('post-body').value = text;
}
function postReset() {
  postConfirming = false;
  $('post-confirm').hidden = true;
  $('post-ok').textContent = 'Post to GitHub';
  $('post-ok').disabled = false;
}
function openPost(d) {
  postKey = d.key;
  postEdited = false;
  postReset();
  $('post-title').textContent = `Post the review on ${d.short}`;
  $('post-error').textContent = '';
  $('post-items').innerHTML = d.findings.length
    ? d.findings.map((f, i) => `<label class="check"><input type="checkbox" data-i="${i}" checked><span><span class="sev sev-${f.severity}">${esc(f.severity)}</span>${f.place ? `<code>${esc(f.place)}</code>` : ''}${esc(f.text)}</span></label>`).join('')
    : '<div class="note">No findings: just the verdict and what it does.</div>';
  $('post-items').hidden = false;
  $('post-body').value = '';
  $('post-dialog').showModal();
  postRegenerate().then(() => $('post-body').focus());
}
$('post-items').addEventListener('change', () => { postReset(); postRegenerate(); });
$('post-body').addEventListener('input', () => { postEdited = true; postReset(); });
$('post-cancel').onclick = () => $('post-dialog').close();
$('post-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const d = model?.reviews.groups.flatMap((g) => g.rows).find((r) => r.key === postKey);
  const body = $('post-body').value;
  if (!body.trim()) { $('post-error').textContent = "There's nothing to post."; return; }
  if (!postConfirming) {
    postConfirming = true;
    $('post-confirm').hidden = false;
    $('post-confirm').textContent = `This posts the text above on ${d ? d.short : postKey} as a comment, from your GitHub account. Everyone on the PR sees it.`;
    $('post-ok').textContent = 'Yes, post it';
    return;
  }
  $('post-ok').disabled = true;
  $('post-ok').textContent = 'Posting…';
  $('post-error').textContent = '';
  try {
    await invoke('review_post', { key: postKey, body });
    $('post-confirm').textContent = 'Posted.';
    $('post-ok').textContent = 'Posted';
    setTimeout(() => { if ($('post-dialog').open) $('post-dialog').close(); }, 900);
  } catch (err) {
    $('post-error').textContent = String(err);
    postReset();
  }
});
listen('show-reviews', () => showPage('reviews'));

// ---------------------------------------------------------------------------------------
// Catch up: a short summary per session (what it was asked, what it did, where it is, and
// whether it needs you), written in the background by the user's agent CLI. Rust decides
// what's shown (`catch_up` in the model); this draws it.

function renderCatchUp(prev) {
  const c = model.catch_up;
  const el = $('catchup');
  if (!c || page !== 'sessions') { el.hidden = true; return; }
  const opening = el.hidden || !prev?.catch_up || prev.catch_up.title !== c.title || prev.catch_up.single !== c.single;
  // One session: a box over the top of its pane. A project: over all the panes.
  const pane = c.single && c.items[0] ? panes.get(c.items[0].id) : null;
  const host = pane ? pane.el : $('main');
  if (el.parentElement !== host) host.appendChild(el);
  el.hidden = false;
  el.classList.toggle('single', c.single);
  $('cu-title').textContent = c.single ? `What ${c.title} did` : `Catch up · ${c.title}`;
  const parts = [c.single ? '' : `${c.items.length} session${c.items.length === 1 ? '' : 's'}`];
  if (c.working) parts.push(`${c.working} being summarized`);
  $('cu-status').innerHTML = parts.filter(Boolean).map(esc).join(' · ') +
    (c.need_you ? `${parts.some(Boolean) ? ' · ' : ''}<span class="needs">${c.need_you} need${c.need_you === 1 ? 's' : ''} you</span>` : '');
  const scroll = $('cu-items').scrollTop;
  $('cu-items').innerHTML = c.items.map(itemHtml).join('') ||
    '<div class="list-note">These sessions are gone.</div>';
  $('cu-items').scrollTop = scroll;
  if (opening) { $('cu-items').scrollTop = 0; $('catchup').focus(); }
}
function itemHtml(i) {
  const cls = ['ci'];
  if (i.needs_you) cls.push('needs');
  if (i.stale) cls.push('stale');
  const noteCls = i.state === 'ready' && i.note.startsWith('it has') ? 'outdated' : i.state;
  const lines = i.lines.length
    ? `<dl class="ci-lines">${i.lines.map((l) => `<dt class="${l.alert ? 'alert' : ''}">${esc(l.alert ? '! ' + l.label : l.label)}</dt><dd class="${l.alert ? 'alert' : ''}">${esc(l.text)}</dd>`).join('')}</dl>`
    : (i.state === 'working' || i.state === 'none' ? '<div class="ci-wait">Summarizing…</div>' : '');
  return `<div class="${cls.join(' ')}" data-id="${esc(i.id)}">
    <div class="ci-head"><span class="glyph ${i.class}">${esc(i.glyph)}</span><span class="ci-name" title="Open ${esc(i.name)}">${esc(i.name)}</span>
      <span class="ci-meta">${esc(i.meta)}</span><span class="spacer"></span><span class="ci-note ${noteCls}">${esc(i.note)}</span></div>
    ${i.error ? `<div class="ci-error">${esc(i.error)}</div>` : ''}${lines}</div>`;
}
async function summarize(cmd, args) {
  if (page !== 'sessions') showPage('sessions');
  try { await invoke(cmd, args || {}); } catch (e) { setBanner(String(e), [], true); }
}
function closeCatchUp() {
  invoke('close_catch_up');
  $('catchup').hidden = true;
  if (page === 'sessions') focusTerm();
}
$('btn-summarize').onclick = () => summarize('summarize_project');
$('cu-again').onclick = () => summarize('summarize_again');
$('cu-close').onclick = closeCatchUp;
// A session's name opens it.
$('cu-items').addEventListener('click', (e) => {
  const name = e.target.closest('.ci-name');
  if (!name) return;
  invoke('select', { id: name.closest('.ci').dataset.id });
  closeCatchUp();
});
$('catchup').addEventListener('keydown', (e) => {
  if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); closeCatchUp(); }
});

// ---------------------------------------------------------------------------------------
// The edge between the list and the terminal: drag it to make the list wider or narrower
// (not narrower than the Sessions/Board tabs need, not wider than half the window: the
// rule is in Rust); double-click puts it back. The width is remembered after quitting.

let savedSidebar = null; // what it was dragged to (null: the default)
let sidebarSeq = 0;
function minSidebar() { return 230; }
async function applySidebar(want) {
  const seq = ++sidebarSeq;
  let w;
  try {
    w = await invoke('sidebar_width', { saved: want, min: minSidebar(), window: window.innerWidth });
  } catch (e) { return null; }
  if (seq !== sidebarSeq) return null; // a newer one is on its way
  const root = document.documentElement.style;
  root.setProperty('--sidebar-w', `${w}px`);
  return w;
}
let resizing = false;
$('splitter').addEventListener('mousedown', (e) => {
  if (e.button !== 0) return;
  e.preventDefault();
  resizing = true;
  document.body.classList.add('resizing');
});
document.addEventListener('mousemove', (e) => {
  if (resizing) applySidebar(e.clientX);
});
document.addEventListener('mouseup', async (e) => {
  if (!resizing) return;
  resizing = false;
  document.body.classList.remove('resizing');
  const w = await applySidebar(e.clientX);
  if (w == null) return;
  savedSidebar = w;
  invoke('set_sidebar_width', { width: w }).catch(() => {});
});
$('splitter').addEventListener('dblclick', () => {
  savedSidebar = null;
  applySidebar(null);
  invoke('set_sidebar_width', { width: null }).catch(() => {});
});
window.addEventListener('resize', () => applySidebar(savedSidebar));
invoke('ui_state').then((ui) => {
  savedSidebar = ui.sidebar_width ?? null;
  applySidebar(savedSidebar);
  setCollapsed(!!ui.sidebar_collapsed, false);
}).catch(() => applySidebar(null));

// The sidebar folded to its icons (remembered).
function setCollapsed(on, save = true) {
  document.body.classList.toggle('sb-collapsed', on);
  $('sb-toggle').title = on ? 'Show the sidebar' : 'Hide the sidebar';
  if (save) invoke('set_sidebar_collapsed', { collapsed: on }).catch(() => {});
  setTimeout(() => { for (const x of panes.values()) x.sendSize(false); }, 0);
}
$('sb-toggle').onclick = () => setCollapsed(!document.body.classList.contains('sb-collapsed'));

// Settings (the gear): the one setting the app has.
$('sb-gear').onclick = async (e) => {
  e.stopPropagation();
  const pop = $('settings-pop');
  if (!pop.hidden) { pop.hidden = true; return; }
  try { chatInfo = await invoke('chat_info'); } catch (err) { /* keep what we had */ }
  $('set-chat').checked = chatInfo.default;
  $('set-error').textContent = '';
  pop.hidden = false;
};
$('set-chat').onchange = async () => {
  const on = $('set-chat').checked;
  try {
    await invoke('set_chat_default', { on });
    chatInfo.default = on;
    $('set-error').textContent = '';
  } catch (e) {
    $('set-chat').checked = !on;
    $('set-error').textContent = String(e);
  }
};
document.addEventListener('mousedown', (e) => {
  const pop = $('settings-pop');
  if (!pop.hidden && !pop.contains(e.target) && !e.target.closest('#sb-gear')) pop.hidden = true;
});
document.addEventListener('keydown', (e) => {
  const pop = $('settings-pop');
  if (e.key === 'Escape' && !pop.hidden) { pop.hidden = true; e.stopPropagation(); }
}, true);

// ---------------------------------------------------------------------------------------
// Buttons, menus and shortcuts

$('sb-new').onclick = () => openNew();
$('btn-term').onclick = newTerminal;
$('empty-new').onclick = () => openNew();
$('empty-chat').onclick = () => newChat();
$('past-close').onclick = () => { invoke('close_past'); };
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
    focusTerm();
  } else if (e.key === 'Enter' || e.key === 'ArrowDown') {
    e.preventDefault();
    focusTerm();
  }
});

const actions = {
  new_session: () => openNew(),
  new_terminal: newTerminal,
  filter: () => {
    if (document.body.classList.contains('sb-collapsed')) setCollapsed(false);
    $('filter').focus(); $('filter').select();
  },
  mcp: () => showPage('mcp'),
  board: () => showPage(page === 'board' ? 'sessions' : 'board'),
  reviews: () => showPage(page === 'reviews' ? 'sessions' : 'reviews'),
  sessions: () => showPage('sessions'),
  summarize_project: () => summarize('summarize_project'),
  summarize_session: () => { const c = model?.list.current; if (c) summarize('summarize_session', { id: c.id }); },
  close: () => {
    const many = (model?.panes.items.length || 0) > 1;
    if (page === 'sessions' && many && !document.querySelector('dialog[open]')) {
      const id = focusedId();
      if (id) invoke('close_pane', { id });
    } else invoke('hide_window');
  },
  close_pane: (id) => invoke('close_pane', { id }),
  beside: (id) => {
    showPage('sessions');
    invoke('open_beside', { id }).catch((e) => setBanner(String(e), [], true));
  },
  side_by_side: () => { showPage('sessions'); invoke('open_side_by_side'); },
  pane_left: () => invoke('focus_pane', { dir: 'left' }),
  pane_right: () => invoke('focus_pane', { dir: 'right' }),
  pane_up: () => invoke('focus_pane', { dir: 'up' }),
  pane_down: () => invoke('focus_pane', { dir: 'down' }),
  prev: () => invoke('step', { delta: -1 }),
  next: () => invoke('step', { delta: 1 }),
  rename: (id) => { const s = id || model?.list.selected; if (s) { showPage('sessions'); startRename(s); } },
  kill: (id) => { const s = id || model?.list.selected; if (s) askKill(s); },
  close_marked: () => askMarked(true, false),
  forget_marked: () => askMarked(false, true),
  close_here_all: (path) => askHere(path, 'all'),
  close_here_idle: (path) => askHere(path, 'idle'),
  forget_here: (path) => askHere(path, 'past'),
  delete_worktree: (path) => askDeleteWorktree(path),
  new_chat_here: (path) => newChat(path),
  resume: async (id) => {
    await invoke('select', { id });
    await refreshModel();
    panes.get(id)?.attach();
  },
  select_all: () => {
    const a = document.activeElement;
    const inPane = [...panes.values()].find((p) => p.el.contains(a));
    if (inPane && a.classList.contains('xterm-helper-textarea')) { inPane.term.selectAll(); return; }
    if (a && (a.tagName === 'INPUT' || a.tagName === 'TEXTAREA')) { a.select(); return; }
    if (a === $('list') && page === 'sessions') { invoke('mark', { mode: 'all' }); return; }
    if (page === 'sessions') fp()?.term.selectAll();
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
    focusTerm();
  } else if (e.key === 'Escape' && (page === 'mcp' || page === 'board' || page === 'reviews') && !document.querySelector('dialog[open]')
             && !e.target.closest?.('.bcol-add')) {
    showPage('sessions');
  }
}, true);

listen('model', (e) => render(e.payload));
listen('attach-ended', (e) => {
  const p = panes.get(e.payload);
  if (p) { p.streamOpen = false; p.attached = false; }
});
listen('reveal', () => { showPage('sessions'); focusTerm(); });

invoke('model').then(render);
focusTerm();
