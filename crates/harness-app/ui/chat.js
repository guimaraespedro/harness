// harness Mac app: a chat (M13). Draws the patches Rust sends for one chat (rows, question
// cards, the box) and turns clicks and keys into chat commands. What a row says, how actions
// fold together and the Markdown's HTML come from Rust; this only puts them on screen.
// Loaded before app.js, which defines `invoke`, `Channel` and `esc`.
'use strict';

const TOOL_ICONS = {
  edit: '✎', command: '$', read: '◎', web: '⌁', agent: '◇', todo: '☑', question: '?', plan: '☰', other: '•',
};
const MAX_IMAGE_BYTES = 5 * 1024 * 1024;

function toolStateHtml(state) {
  if (state === 'running') return '<span class="spin" title="Running"></span>';
  if (state === 'ok') return '<span class="tok" title="Done">✓</span>';
  if (state === 'error') return '<span class="terr" title="Failed">✗</span>';
  return '<span class="tstop" title="Stopped">■</span>';
}
// `+24 −0`: the added part green, the removed part red.
function statHtml(stat) {
  if (!stat) return '';
  const m = /^\+(\d+) −(\d+)$/.exec(stat);
  if (m) return `<span class="tstat"><span class="add">+${m[1]}</span> <span class="del">−${m[2]}</span></span>`;
  return `<span class="tstat">${esc(stat)}</span>`;
}
function detailLabel(d) {
  if (!d || d.type === 'none') return '';
  return { diff: 'diff', output: 'output', list: 'list' }[d.type] || '';
}
function detailHtml(d) {
  if (!d || d.type === 'none') return '';
  if (d.type === 'diff') {
    const lines = d.diff.lines.map(([c, t]) => {
      const cls = c === '+' ? 'add' : c === '-' ? 'del' : c === '…' ? 'gap' : 'ctx';
      const sign = c === '…' ? '⋯' : c === ' ' ? ' ' : c === '-' ? '−' : c;
      return `<div class="dl ${cls}"><span class="sg">${esc(sign)}</span>${esc(t)}</div>`;
    }).join('');
    return `<div class="cdiff">${lines || '<div class="dl ctx">(no change)</div>'}</div>`;
  }
  if (d.type === 'output') return `<pre class="cout">${esc(d.text || '(no output)')}</pre>`;
  if (d.type === 'list') return `<ul class="clist">${d.items.map((i) => `<li>${esc(i)}</li>`).join('')}</ul>`;
  return '';
}
// One action as a line (`✎ src/a.ts +24 −0 · diff ▸`), opened: its detail underneath.
function toolLineHtml(t, key, open, children) {
  const label = detailLabel(t.detail);
  const canOpen = !!label || (children && children.length);
  const more = children && children.length ? `${children.length} step${children.length === 1 ? '' : 's'}` : label;
  let html = `<div class="tline k-${t.kind} s-${t.state} ${canOpen ? 'can-open' : ''} ${open ? 'open' : ''}" data-key="${esc(key)}">
    <span class="ticon">${esc(TOOL_ICONS[t.kind] || '•')}</span><span class="tverb">${esc(t.verb)}</span>
    <span class="ttarget" title="${esc(t.target)}">${esc(t.target)}</span>${statHtml(t.stat)}${toolStateHtml(t.state)}
    <span class="tspace"></span>${canOpen ? `<span class="tmore">${esc(more)} ${open ? '▾' : '▸'}</span>` : ''}</div>`;
  if (open) {
    html += detailHtml(t.detail);
    if (children && children.length) {
      html += `<div class="tchildren">${children.map((c) => toolLineHtml(c, '', false, null)).join('')}</div>`;
    }
  }
  return html;
}

class ChatView {
  static views = 0;
  // `host`: the element to draw in. `opts.onHead(head)`: the header numbers changed;
  // `opts.onSent()`: a message went out; `opts.onError(text)`.
  constructor(host, opts = {}) {
    this.host = host;
    this.opts = opts;
    this.id = null;
    this.gen = 0;
    // Names this view to Rust: two views can show the same chat.
    this.view = `chat${++ChatView.views}`;
    this.rows = new Map();   // key -> { el, data }
    this.openRows = new Set();
    this.cwd = '';
    this.agent = 'Claude';
    this.listed = true;
    this.head = {};
    this.box = null;
    this.asksJson = '';
    this.boxJson = '';
    this.images = [];       // { media_type, data, url }
    this.pop = null;        // { kind: 'file' | 'command', items, at, start, end }
    this.popSeq = 0;
    this.connected = false;
    host.classList.add('chat');
    host.innerHTML = `<div class="chat-scroll"><div class="chat-rows"></div>
        <div class="chat-working" hidden><span class="spin"></span> <span class="cw-text">working…</span></div></div>
      <div class="chat-error" hidden></div>
      <div class="chat-asks"></div>
      <div class="chat-box">
        <div class="cb-queued"></div>
        <div class="cb-images"></div>
        <div class="cb-pop" hidden></div>
        <textarea class="cb-input" rows="1" spellcheck="true" placeholder="Ask, plan or build…"></textarea>
        <div class="cb-bar">
          <button class="cb-at" title="Mention a file (@)">@</button>
          <button class="cb-slash" title="Commands (/)">/</button>
          <button class="cb-img" title="Attach an image (or paste / drop one)">+</button>
          <input type="file" accept="image/*" multiple hidden class="cb-file">
          <select class="cb-model" title="Model"></select>
          <select class="cb-mode" title="Permission mode"></select>
          <span class="cb-space"></span>
          <button class="cb-stop" hidden title="Stop this step (Esc)">■ Stop</button>
          <button class="cb-send primary" title="Send (Enter) · new line: Shift-Enter">⏎</button>
        </div>
      </div>`;
    this.$ = (sel) => host.querySelector(sel);
    this.scroll = this.$('.chat-scroll');
    this.rowsEl = this.$('.chat-rows');
    this.input = this.$('.cb-input');
    this.wire();
  }

  // ------------------------------------------------------------------- following a chat

  // Show chat `id` (`force`: open it again even if it's the one shown).
  show(id, force) {
    if (this.id === id && this.connected && !force) return;
    if (this.id !== id) {
      this.close();
      this.id = id;
      this.rows.clear();
      this.openRows.clear();
      this.rowsEl.innerHTML = '';
      this.asksJson = '';
      this.boxJson = '';
      this.$('.chat-asks').innerHTML = '';
      this.images = [];
      this.renderImages();
      this.input.value = '';
      this.autosize();
      this.setError(null);
    }
    this.connect();
  }
  connect() {
    const id = this.id;
    const gen = ++this.gen;
    this.connected = true;
    const output = new Channel();
    output.onmessage = (p) => { if (gen === this.gen) this.apply(p); };
    invoke('chat_open', { id, view: this.view, output }).catch((e) => {
      if (gen !== this.gen || e === 'superseded') return;
      this.connected = false;
      this.setError(`Couldn't open this chat: ${e}`);
    });
  }
  // Stop following it (the view keeps what it shows).
  close() {
    if (!this.id || !this.connected) return;
    this.gen++;
    this.connected = false;
    invoke('chat_close', { view: this.view }).catch(() => {});
  }
  // The link ended by itself (the daemon restarted): try again shortly.
  ended() {
    this.connected = false;
    const id = this.id;
    setTimeout(() => { if (this.id === id && !this.connected) this.connect(); }, 800);
  }
  setError(text) {
    const el = this.$('.chat-error');
    el.hidden = !text;
    el.textContent = text || '';
  }
  focus() { this.input.focus(); }

  atBottom() { return this.scroll.scrollHeight - this.scroll.scrollTop - this.scroll.clientHeight < 40; }

  apply(p) {
    const stick = p.reset || this.atBottom();
    this.cwd = p.cwd;
    this.agent = p.agent;
    this.listed = p.listed;
    if (p.reset) { this.rows.clear(); this.rowsEl.innerHTML = ''; }
    for (const r of p.rows) {
      const el = this.rowEl(r);
      const old = this.rows.get(r.key);
      if (old) old.el.replaceWith(el);
      this.rows.set(r.key, { el, data: r });
    }
    if (p.order) {
      const keep = new Set(p.order);
      for (const [k, v] of this.rows) if (!keep.has(k)) { v.el.remove(); this.rows.delete(k); }
      for (const k of p.order) { const r = this.rows.get(k); if (r) this.rowsEl.appendChild(r.el); }
    }
    this.head = p.head;
    const last = this.rowsEl.lastElementChild;
    this.$('.chat-working').hidden = !p.head.working || p.asks.length > 0 || !!(last && last.classList.contains('streaming'));
    this.renderAsks(p.asks);
    this.renderBox(p.box);
    this.opts.onHead?.(p.head);
    if (stick) this.scroll.scrollTop = this.scroll.scrollHeight;
  }

  rowEl(r) {
    const el = document.createElement('div');
    el.dataset.key = r.key;
    if (r.type === 'user') {
      el.className = 'crow user';
      const imgs = r.images ? `<div class="cimgs">🖼 ${r.images} image${r.images === 1 ? '' : 's'}</div>` : '';
      el.innerHTML = `<div class="bubble">${esc(r.text)}${imgs}</div>`;
    } else if (r.type === 'answer') {
      el.className = `crow answer md${r.streaming ? ' streaming' : ''}`;
      el.innerHTML = r.html || '';
    } else if (r.type === 'note') {
      el.className = 'crow note';
      el.textContent = r.text;
    } else if (r.type === 'tool') {
      el.className = 'crow tool';
      el.innerHTML = toolLineHtml(r.tool, r.key, this.openRows.has(r.key), r.children);
    } else if (r.type === 'group') {
      el.className = 'crow group';
      const open = this.openRows.has(r.key);
      el.innerHTML = `<div class="tline k-read can-open ${open ? 'open' : ''} ${r.running ? 's-running' : ''}" data-key="${esc(r.key)}">
          <span class="ticon">${open ? '▾' : '▸'}</span><span class="ttarget gsum">${esc(r.summary)}</span>
          ${r.running ? '<span class="spin"></span>' : ''}</div>` +
        (open ? `<div class="tchildren">${r.tools.map((t) => toolLineHtml(t, '', false, null)).join('')}</div>` : '');
    }
    return el;
  }

  // ------------------------------------------------------------------- question cards

  renderAsks(asks) {
    const json = JSON.stringify(asks);
    if (json === this.asksJson) return;
    this.asksJson = json;
    this.asks = asks;
    this.$('.chat-asks').innerHTML = asks.map((a) => this.askHtml(a)).join('');
  }
  askHtml(a) {
    let body = '';
    let buttons = '';
    if (a.kind === 'permission') {
      body = detailHtml(a.detail);
      buttons = `<button data-act="allow" class="primary">Allow once</button>
        <button data-act="always" title="Don't ask again for this in this session">Always allow</button>
        <button data-act="deny">Deny…</button>`;
    } else if (a.kind === 'plan') {
      body = `<div class="ask-plan md">${a.html || ''}</div>`;
      buttons = `<button data-act="allow" class="primary">Approve</button><button data-act="deny">Keep planning…</button>`;
    } else {
      const many = a.questions.length > 1 || a.questions.some((q) => q.multi);
      body = a.questions.map((q, i) => `<div class="q" data-q="${i}">
          ${q.header ? `<div class="q-head">${esc(q.header)}</div>` : ''}<div class="q-text">${esc(q.question)}${q.multi ? ' <span class="q-multi">(pick any)</span>' : ''}</div>
          <div class="q-opts">${q.options.map(([label, desc], j) => `<button data-act="opt" data-q="${i}" data-o="${j}" title="${esc(desc)}">${esc(label)}${desc ? `<small>${esc(desc)}</small>` : ''}</button>`).join('')}
            <button data-act="other" data-q="${i}" class="q-otherb">Other…</button></div>
          <input class="q-other" data-q="${i}" placeholder="Your answer" hidden></div>`).join('');
      if (many) buttons = '<button data-act="answers" class="primary">Send answers</button>';
    }
    const deny = a.kind === 'questions' ? '' : `<div class="ask-deny" hidden>
        <input placeholder="${a.kind === 'plan' ? 'What should change? (optional)' : `Why not? (optional, ${esc(this.agent)} is told)`}">
        <button data-act="deny-send" class="danger">${a.kind === 'plan' ? 'Keep planning' : 'Deny'}</button></div>`;
    return `<div class="ask k-${a.kind}" data-id="${esc(a.id)}">
      <div class="ask-title"><span class="ask-dot">!</span>${esc(a.title)}</div>${body}
      ${buttons ? `<div class="ask-btns">${buttons}</div>` : ''}${deny}</div>`;
  }
  async answer(askId, answer) {
    try { await invoke('chat_answer', { id: this.id, ask: askId, answer }); this.setError(null); }
    catch (e) { this.setError(String(e)); }
  }
  // A click in a card.
  onAsk(e) {
    const b = e.target.closest('button');
    const card = e.target.closest('.ask');
    if (!b || !card) return;
    const id = card.dataset.id;
    const a = this.asks.find((x) => x.id === id);
    if (!a) return;
    const act = b.dataset.act;
    if (act === 'allow') this.answer(id, { type: 'allow' });
    else if (act === 'always') this.answer(id, { type: 'allow_always' });
    else if (act === 'deny') {
      const d = card.querySelector('.ask-deny');
      d.hidden = false;
      d.querySelector('input').focus();
    } else if (act === 'deny-send') {
      this.answer(id, { type: 'deny', reason: card.querySelector('.ask-deny input').value.trim() });
    } else if (act === 'opt') {
      const q = a.questions[+b.dataset.q];
      const many = a.questions.length > 1 || a.questions.some((x) => x.multi);
      if (!many) { this.answer(id, { type: 'answers', answers: { [q.question]: q.options[+b.dataset.o][0] } }); return; }
      if (!q.multi) card.querySelectorAll(`.q[data-q="${b.dataset.q}"] button[data-act="opt"]`).forEach((x) => { if (x !== b) x.classList.remove('on'); });
      b.classList.toggle('on');
      const other = card.querySelector(`.q-other[data-q="${b.dataset.q}"]`);
      if (!q.multi && b.classList.contains('on')) { other.hidden = true; other.value = ''; }
    } else if (act === 'other') {
      const other = card.querySelector(`.q-other[data-q="${b.dataset.q}"]`);
      other.hidden = false;
      other.focus();
    } else if (act === 'answers') {
      this.sendAnswers(card, a);
    }
  }
  sendAnswers(card, a) {
    const answers = {};
    a.questions.forEach((q, i) => {
      const picked = [...card.querySelectorAll(`.q[data-q="${i}"] button.on`)].map((x) => q.options[+x.dataset.o][0]);
      const other = card.querySelector(`.q-other[data-q="${i}"]`).value.trim();
      if (other) picked.push(other);
      if (picked.length) answers[q.question] = picked.join(', ');
    });
    if (Object.keys(answers).length < a.questions.length) { this.setError('Answer every question first.'); return; }
    this.answer(a.id, { type: 'answers', answers });
  }
  onAskKey(e) {
    if (e.key !== 'Enter') return;
    const card = e.target.closest('.ask');
    if (!card) return;
    e.preventDefault();
    const a = this.asks.find((x) => x.id === card.dataset.id);
    if (!a) return;
    if (e.target.closest('.ask-deny')) this.answer(a.id, { type: 'deny', reason: e.target.value.trim() });
    else if (e.target.classList.contains('q-other')) {
      const many = a.questions.length > 1 || a.questions.some((x) => x.multi);
      const q = a.questions[+e.target.dataset.q];
      if (!many && e.target.value.trim()) this.answer(a.id, { type: 'answers', answers: { [q.question]: e.target.value.trim() } });
      else this.sendAnswers(card, a);
    }
  }

  // ------------------------------------------------------------------- the box

  renderBox(b) {
    this.box = b;
    this.input.placeholder = b.placeholder;
    const json = JSON.stringify([b.queued, b.models, b.model, b.modes, b.mode, b.can_stop, this.listed]);
    if (json === this.boxJson) return;
    this.boxJson = json;
    this.$('.cb-queued').innerHTML = b.queued.map((q) => `<div class="chip queued" title="Goes in when this step ends">
        <span class="ql">queued</span><span class="qt">${esc(q.text)}</span><button data-n="${q.n}" title="Take it back">×</button></div>`).join('');
    const model = this.$('.cb-model');
    if (document.activeElement !== model) {
      model.innerHTML = b.models.map((m) => `<option value="${esc(m.value)}" title="${esc(m.description)}">${esc(m.label)}</option>`).join('');
      model.value = b.model;
    }
    const mode = this.$('.cb-mode');
    if (document.activeElement !== mode) {
      mode.innerHTML = b.modes.map((m) => `<option value="${esc(m.value)}">${esc(m.label)}</option>`).join('');
      mode.value = b.mode;
    }
    // A past chat: just the box (what it continues with is set once it runs again).
    model.hidden = !this.listed;
    mode.hidden = !this.listed;
    this.$('.cb-stop').hidden = !b.can_stop;
  }
  autosize() {
    this.input.style.height = 'auto';
    // Hidden (its pane shows a terminal, or the window is away): nothing to measure.
    if (!this.input.offsetParent) return;
    this.input.style.height = `${Math.min(this.input.scrollHeight, 220)}px`;
  }
  putBack(texts) {
    const all = [...texts, this.input.value].filter((t) => t && t.trim());
    this.input.value = all.join('\n\n');
    this.autosize();
    this.input.focus();
  }
  async send() {
    const text = this.input.value.trim();
    if (!text && !this.images.length) return;
    const images = this.images.map(({ media_type, data }) => ({ media_type, data }));
    const saved = { text: this.input.value, images: this.images };
    this.input.value = '';
    this.images = [];
    this.renderImages();
    this.autosize();
    this.closePop();
    try {
      await invoke('chat_send', { id: this.id, text, images });
      this.setError(null);
      this.opts.onSent?.();
    } catch (e) {
      // Nothing is lost: it goes back in the box.
      if (!this.input.value) this.input.value = saved.text;
      this.images = saved.images;
      this.renderImages();
      this.autosize();
      this.setError(String(e));
    }
  }
  async stop() {
    try { this.putBack(await invoke('chat_stop', { id: this.id })); } catch (e) { this.setError(String(e)); }
  }
  // ↑ in an empty box: my last message.
  recall() {
    let last = null;
    for (const { data } of this.rows.values()) if (data.type === 'user') last = data;
    if (!last) return false;
    this.input.value = last.text;
    this.autosize();
    this.input.setSelectionRange(this.input.value.length, this.input.value.length);
    return true;
  }

  // Images: pasted, dropped or picked.
  addFiles(files) {
    for (const f of files) {
      if (!f.type.startsWith('image/')) continue;
      if (f.size > MAX_IMAGE_BYTES) { this.setError(`${f.name || 'That image'} is over 5 MB.`); continue; }
      const reader = new FileReader();
      reader.onload = () => {
        const url = String(reader.result);
        const data = url.slice(url.indexOf(',') + 1);
        this.images.push({ media_type: f.type, data, url });
        this.renderImages();
      };
      reader.readAsDataURL(f);
    }
  }
  renderImages() {
    this.$('.cb-images').innerHTML = this.images.map((im, i) => `<div class="chip img"><img src="${esc(im.url)}" alt=""><button data-i="${i}" title="Remove">×</button></div>`).join('');
  }

  // `@` files and `/` commands: a list above the box.
  trigger() {
    const v = this.input.value;
    const caret = this.input.selectionStart;
    const before = v.slice(0, caret);
    const at = /(^|\s)@([^\s@]*)$/.exec(before);
    if (at) {
      const start = caret - at[2].length - 1;
      this.findFiles(at[2], start, caret);
      return;
    }
    const slash = /^\/(\S*)$/.exec(before);
    if (slash && this.box) {
      const q = slash[1].toLowerCase();
      const items = this.box.commands
        .filter((c) => c.name.toLowerCase().includes(q))
        .sort((a, b) => (b.name.toLowerCase().startsWith(q) - a.name.toLowerCase().startsWith(q)) || a.name.localeCompare(b.name))
        .slice(0, 30)
        .map((c) => ({ value: `/${c.name}`, label: `/${c.name}`, hint: c.hint, desc: c.description }));
      this.showPop('command', items, 0, caret, items.length ? '' : 'No commands match');
      return;
    }
    this.closePop();
  }
  async findFiles(query, start, end) {
    const seq = ++this.popSeq;
    let files = [];
    try { files = await invoke('chat_files', { cwd: this.cwd, query }); } catch (e) { /* none */ }
    if (seq !== this.popSeq) return;
    this.showPop('file', files.map((f) => ({ value: `@${f}`, label: f })), start, end, files.length ? '' : 'No files match');
  }
  showPop(kind, items, start, end, empty) {
    this.pop = { kind, items, at: 0, start, end };
    const el = this.$('.cb-pop');
    el.hidden = false;
    el.innerHTML = items.length
      ? items.map((it, i) => `<div class="pi ${i === 0 ? 'on' : ''}" data-i="${i}"><span class="pl">${esc(it.label)}</span>${it.hint ? `<span class="ph">${esc(it.hint)}</span>` : ''}${it.desc ? `<span class="pd">${esc(it.desc)}</span>` : ''}</div>`).join('')
      : `<div class="pnone">${esc(empty)}</div>`;
  }
  closePop() {
    this.popSeq++;
    this.pop = null;
    this.$('.cb-pop').hidden = true;
  }
  movePop(d) {
    const p = this.pop;
    if (!p || !p.items.length) return;
    p.at = (p.at + d + p.items.length) % p.items.length;
    this.$('.cb-pop').querySelectorAll('.pi').forEach((el, i) => el.classList.toggle('on', i === p.at));
    this.$('.cb-pop .pi.on')?.scrollIntoView({ block: 'nearest' });
  }
  pick(i) {
    const p = this.pop;
    if (!p || !p.items[i]) return;
    const v = this.input.value;
    const ins = `${p.items[i].value} `;
    this.input.value = v.slice(0, p.start) + ins + v.slice(p.end);
    const c = p.start + ins.length;
    this.input.setSelectionRange(c, c);
    this.closePop();
    this.autosize();
    this.input.focus();
  }
  insertAtCaret(text) {
    const v = this.input.value;
    const s = this.input.selectionStart;
    const pre = s > 0 && !/\s/.test(v[s - 1]) && text === '@' ? ' ' : '';
    this.input.value = v.slice(0, s) + pre + text + v.slice(this.input.selectionEnd);
    const c = s + pre.length + text.length;
    this.input.focus();
    this.input.setSelectionRange(c, c);
    this.trigger();
  }

  wire() {
    const inp = this.input;
    inp.addEventListener('input', () => { this.autosize(); this.trigger(); });
    inp.addEventListener('click', () => this.trigger());
    inp.addEventListener('keydown', (e) => {
      if (e.isComposing) return;
      if (this.pop && this.pop.items.length) {
        if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); this.movePop(e.key === 'ArrowDown' ? 1 : -1); return; }
        if (e.key === 'Enter' || e.key === 'Tab') { e.preventDefault(); this.pick(this.pop.at); return; }
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        if (this.pop) this.closePop();
        else if (this.head.working) this.stop();
        return;
      }
      if (e.key === 'Enter' && !e.shiftKey && !e.altKey) { e.preventDefault(); this.send(); return; }
      if (e.key === 'ArrowUp' && !inp.value && this.recall()) e.preventDefault();
    });
    inp.addEventListener('blur', () => setTimeout(() => { if (document.activeElement !== inp) this.closePop(); }, 150));
    inp.addEventListener('paste', (e) => {
      const files = [...(e.clipboardData?.items || [])].filter((i) => i.kind === 'file').map((i) => i.getAsFile()).filter(Boolean);
      if (files.some((f) => f.type.startsWith('image/'))) { e.preventDefault(); this.addFiles(files); }
    });
    this.host.addEventListener('dragover', (e) => {
      if ([...(e.dataTransfer?.types || [])].includes('Files')) { e.preventDefault(); e.stopPropagation(); }
    });
    this.host.addEventListener('drop', (e) => {
      if (!e.dataTransfer?.files?.length) return;
      e.preventDefault();
      e.stopPropagation();
      this.addFiles([...e.dataTransfer.files]);
    });
    const pop = this.$('.cb-pop');
    pop.addEventListener('mousedown', (e) => {
      const it = e.target.closest('.pi');
      if (it) { e.preventDefault(); this.pick(+it.dataset.i); }
    });
    this.$('.cb-send').onclick = () => this.send();
    this.$('.cb-stop').onclick = () => this.stop();
    this.$('.cb-at').onclick = () => this.insertAtCaret('@');
    this.$('.cb-slash').onclick = () => {
      if (!this.input.value) { this.input.value = '/'; this.input.focus(); this.input.setSelectionRange(1, 1); this.trigger(); } else this.input.focus();
    };
    const file = this.$('.cb-file');
    this.$('.cb-img').onclick = () => file.click();
    file.onchange = () => { this.addFiles([...file.files]); file.value = ''; this.input.focus(); };
    this.$('.cb-images').addEventListener('click', (e) => {
      const b = e.target.closest('button[data-i]');
      if (b) { this.images.splice(+b.dataset.i, 1); this.renderImages(); }
    });
    this.$('.cb-queued').addEventListener('click', async (e) => {
      const b = e.target.closest('button[data-n]');
      if (!b) return;
      try { this.putBack(await invoke('chat_unqueue', { id: this.id, n: +b.dataset.n })); } catch (err) { this.setError(String(err)); }
    });
    this.$('.cb-model').onchange = (e) => invoke('chat_set', { id: this.id, model: e.target.value, mode: null }).catch((err) => this.setError(String(err)));
    this.$('.cb-mode').onchange = (e) => invoke('chat_set', { id: this.id, model: null, mode: e.target.value }).catch((err) => this.setError(String(err)));
    this.$('.chat-asks').addEventListener('click', (e) => this.onAsk(e));
    this.$('.chat-asks').addEventListener('keydown', (e) => this.onAskKey(e));
    this.rowsEl.addEventListener('click', (e) => {
      const copy = e.target.closest('.code .copy');
      if (copy) {
        const code = copy.parentElement.querySelector('code');
        navigator.clipboard?.writeText(code ? code.innerText : '').catch(() => {});
        copy.textContent = 'Copied';
        setTimeout(() => { copy.textContent = 'Copy'; }, 1200);
        return;
      }
      const a = e.target.closest('a[href]');
      if (a) { e.preventDefault(); invoke('open_url', { url: a.getAttribute('href') }); return; }
      const line = e.target.closest('.tline.can-open');
      if (!line || !line.dataset.key || window.getSelection()?.toString()) return;
      const key = line.dataset.key;
      if (this.openRows.has(key)) this.openRows.delete(key); else this.openRows.add(key);
      const r = this.rows.get(key);
      if (r) { const el = this.rowEl(r.data); r.el.replaceWith(el); r.el = el; }
    });
  }
}
