//! The daemon's chat requests (M13): starting and continuing chats, following them,
//! sending messages and answers, switching views, past chats and projects' checkouts.

use super::*;
use crate::chat::{KeyAction, LineEditor};
use harness_core::chat::{
    AskKind, ChatAnswer, ChatBody, ChatEvent, ChatImage, ChatItem, ChatMeta, ChatState, ChatUpdate,
    Effects,
};
use harness_core::checkout::{is_older, ProjectCheckouts};
use harness_core::McpContext;

/// Size a chat is drawn at for the dashboard until a client says otherwise.
const DEFAULT_SIZE: (u16, u16) = (40, 100);

impl Daemon {
    /// The chat of session `id`: the one already known, else its saved history, else a new
    /// one.
    pub(super) fn chat_side(
        &self,
        id: &str,
        cwd: &Path,
        adapter: Option<&Arc<dyn Adapter>>,
        model: Option<String>,
    ) -> Arc<ChatSide> {
        let mut chats = self.chats.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = chats.get(id) {
            return Arc::clone(c);
        }
        let agent = adapter
            .and_then(|a| a.chat())
            .map(|p| p.agent_name().to_string())
            .unwrap_or_else(|| "The agent".into());
        let state = match ChatSide::load(&self.paths.chats_dir(), id) {
            Some(saved) => ChatState::restore(saved),
            None => {
                // A new chat starts in the mode last picked (e.g. auto), sent at start.
                let mut st = ChatState::new(model);
                let mode = Settings::load_or_default(&self.paths.config_file()).chat_mode;
                if let Some(m) = mode.filter(|m| harness_core::chat::MODES.contains(&m.as_str())) {
                    let _ = st.set_mode(&m);
                }
                st
            }
        };
        let side = ChatSide::new(id, cwd, &agent, state);
        chats.insert(id.to_string(), Arc::clone(&side));
        side
    }

    /// Start (or continue) a session as a chat.
    pub(super) fn start_chat(self: &Arc<Self>, plan: StartPlan) -> anyhow::Result<Arc<Session>> {
        let StartPlan {
            id,
            name,
            auto_title,
            tool,
            adapter,
            opts,
            rows,
            cols,
            worktree,
            created_at,
            native_id,
            ..
        } = plan;
        let proto = adapter
            .chat()
            .ok_or_else(|| anyhow::anyhow!("{tool} can't run as a chat"))?;
        let resume = native_id.as_deref().filter(|n| !n.is_empty());
        let mut spec = proto.spawn(&opts, resume)?;
        spec.env.insert(
            HOME_ENV.into(),
            self.paths.home.to_string_lossy().into_owned(),
        );
        let codec = proto.codec();
        let side = self.chat_side(&id, &opts.cwd, Some(&adapter), opts.model.clone());
        let mode = side.meta().mode;
        let for_events = Arc::downgrade(self);
        let for_exit = Arc::downgrade(self);
        let prompt = opts.prompt.clone();
        let session = Session::spawn_chat(
            NewSession {
                id: id.clone(),
                name,
                auto_title,
                tool,
                adapter,
                uses_hooks: true,
                spec,
                client_env: opts.env,
                rows,
                cols,
                model: opts.model,
                args: opts.args,
                worktree,
                created_at,
                native_id,
                history: Vec::new(),
            },
            Arc::clone(&side),
            codec,
            move |s, events| {
                if let Some(d) = for_events.upgrade() {
                    d.chat_events(s, events);
                }
            },
            move |s, code, expected, stderr| {
                let Some(d) = for_exit.upgrade() else { return };
                let shutting_down = d.shutting_down.load(Ordering::SeqCst);
                if let Some(c) = &s.chat {
                    let fx = c.ended(code, expected || shutting_down, &stderr);
                    if !shutting_down {
                        d.chat_effects(s, fx);
                    }
                    if let Err(e) = c.save(&d.paths.chats_dir()) {
                        tracing::warn!(session = %s.id, "saving the chat failed: {e:#}");
                    }
                }
                if !shutting_down {
                    d.save(s);
                }
            },
        )?;
        tracing::info!(session = %id, command = ?session.command, "chat started");
        self.save(&session);
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, Arc::clone(&session));
        // The permission mode chosen earlier carries over to a continued chat.
        if !mode.is_empty() && mode != "default" {
            let fx = side.with(|st| st.set_mode(&mode));
            self.chat_effects(&session, fx);
        }
        if let Some(p) = prompt.filter(|p| !p.trim().is_empty()) {
            let fx = side.with(|st| st.send(&p, Vec::new()));
            self.chat_effects(&session, fx);
        }
        Ok(session)
    }

    /// What a chat's agent printed.
    fn chat_events(self: &Arc<Self>, s: &Arc<Session>, events: Vec<ChatEvent>) {
        let Some(side) = &s.chat else { return };
        let mut fx = Effects::default();
        for ev in events {
            if let ChatEvent::Started { native_id, .. } = &ev {
                if !native_id.is_empty() {
                    self.apply_status(s, StatusEvent::default().with_native_id(Some(native_id)));
                }
            }
            let one = side.with(|st| st.apply(ev));
            fx.merge(one);
        }
        self.chat_effects(s, fx);
    }

    /// Carry out what handling something in a chat calls for.
    pub(super) fn chat_effects(&self, s: &Arc<Session>, fx: Effects) {
        let Some(side) = &s.chat else { return };
        if let Err(e) = side.write(&fx.send) {
            tracing::warn!(session = %s.id, "writing to the chat failed: {e}");
        }
        if let Some(ev) = fx.status {
            self.apply_status(s, ev);
        }
        if fx.changed {
            s.touch();
            side.changed();
        }
    }

    /// The session `id` as a chat, running (continued first if it isn't; a past chat is
    /// put back in the list).
    fn running_chat(
        self: &Arc<Self>,
        id: &str,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<Arc<Session>> {
        let s = match self.find(id) {
            Ok(s) => s,
            Err(_) => self.reopen(id, env.clone(), DEFAULT_SIZE.0, DEFAULT_SIZE.1)?,
        };
        if s.chat.is_none() {
            anyhow::bail!("{} isn't a chat", s.name());
        }
        if s.is_running() {
            return Ok(s);
        }
        let (rows, cols) = s.size();
        self.resume(&s, env, rows, cols)
    }

    /// A chat session that's in the list (not continued if it isn't running).
    fn listed_chat(&self, id: &str) -> Result<(Arc<Session>, Arc<ChatSide>), String> {
        let s = self.find(id)?;
        match s.chat.clone() {
            Some(c) => Ok((s, c)),
            None => Err(format!("{} isn't a chat", s.name())),
        }
    }

    pub(super) fn chat_send(
        self: &Arc<Self>,
        id: &str,
        text: &str,
        images: Vec<ChatImage>,
        env: BTreeMap<String, String>,
    ) -> Response {
        if text.trim().is_empty() && images.is_empty() {
            return Response::Error {
                message: "nothing to send".into(),
            };
        }
        let s = match self.running_chat(id, env) {
            Ok(s) => s,
            Err(e) => {
                return Response::Error {
                    message: format!("{e:#}"),
                }
            }
        };
        let Some(side) = s.chat.clone() else {
            return Response::Error {
                message: "not a chat".into(),
            };
        };
        let fx = side.with(|st| st.send(text, images));
        self.chat_effects(&s, fx);
        Response::Ok
    }

    pub(super) fn chat_answer(&self, id: &str, ask: &str, answer: ChatAnswer) -> Response {
        let (s, side) = match self.listed_chat(id) {
            Ok(x) => x,
            Err(message) => return Response::Error { message },
        };
        match side.with(|st| st.answer(ask, answer)) {
            Some(fx) => {
                self.chat_effects(&s, fx);
                Response::Ok
            }
            None => Response::Error {
                message: "that question isn't waiting any more".into(),
            },
        }
    }

    /// `1`–`9` typed in a chat's terminal view while a question waits.
    fn chat_choose(&self, id: &str, n: usize) {
        let Ok((_, side)) = self.listed_chat(id) else {
            return;
        };
        let Some(ask) = side.meta().asks.first().cloned() else {
            return;
        };
        let answer = match (ask.kind(), n) {
            (AskKind::Permission | AskKind::Plan, 1) => ChatAnswer::Allow,
            (AskKind::Permission, 2) => ChatAnswer::AllowAlways,
            (AskKind::Permission | AskKind::Plan, 3) => ChatAnswer::Deny {
                reason: String::new(),
            },
            (AskKind::Questions, n) => {
                let view = harness_core::chat::ask_view(&ask, &side.agent, &side.cwd);
                let Some(q) = view.questions.first() else {
                    return;
                };
                let Some((label, _)) = q.options.get(n - 1) else {
                    return;
                };
                let mut answers = BTreeMap::new();
                answers.insert(q.question.clone(), label.clone());
                ChatAnswer::Answers { answers }
            }
            _ => return,
        };
        self.chat_answer(id, &ask.id, answer);
    }

    pub(super) fn chat_stop(&self, id: &str) -> Response {
        let (s, side) = match self.listed_chat(id) {
            Ok(x) => x,
            Err(message) => return Response::Error { message },
        };
        let (fx, texts) = side.with(|st| st.stop());
        self.chat_effects(&s, fx);
        Response::Unsent { texts }
    }

    pub(super) fn chat_unqueue(&self, id: &str, n: u64) -> Response {
        let (_, side) = match self.listed_chat(id) {
            Ok(x) => x,
            Err(message) => return Response::Error { message },
        };
        let texts: Vec<String> = side.with(|st| st.unqueue(n)).into_iter().collect();
        side.changed();
        Response::Unsent { texts }
    }

    pub(super) fn chat_set(
        &self,
        id: &str,
        model: Option<String>,
        mode: Option<String>,
    ) -> Response {
        let (s, side) = match self.listed_chat(id) {
            Ok(x) => x,
            Err(message) => return Response::Error { message },
        };
        let live = s.is_running() && side.is_live();
        let mut fx = Effects::default();
        if let Some(m) = model {
            let m = Some(m.trim().to_string()).filter(|m| !m.is_empty() && m != "default");
            fx.merge(side.with(|st| st.set_model(m)));
        }
        if let Some(m) = mode {
            if !harness_core::chat::MODES.contains(&m.as_str()) {
                return Response::Error {
                    message: format!("unknown permission mode `{m}`"),
                };
            }
            fx.merge(side.with(|st| st.set_mode(&m)));
        }
        if !live {
            fx.send.clear(); // applied when it's continued
        }
        self.chat_effects(&s, fx);
        Response::Ok
    }

    /// Put a past chat back in the list and continue it (or, if it's still in the list,
    /// just continue it).
    pub(super) fn reopen(
        self: &Arc<Self>,
        id: &str,
        env: BTreeMap<String, String>,
        rows: u16,
        cols: u16,
    ) -> anyhow::Result<Arc<Session>> {
        if let Some(s) = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
        {
            return if s.is_running() {
                Ok(s)
            } else {
                self.resume(&s, env, rows, cols)
            };
        }
        let saved = self
            .store
            .reopen(id)?
            .ok_or_else(|| anyhow::anyhow!("there's no past chat `{id}`"))?;
        let registry = Registry::load(&self.paths.config_file())?;
        let adapter = registry.get(&saved.info.tool);
        let chat = saved.info.chat.then(|| {
            self.chat_side(
                id,
                &saved.info.cwd,
                adapter.as_ref(),
                saved.info.model.clone(),
            )
        });
        let project = match &saved.info.worktree {
            Some(w) => w.repo.clone(),
            None => project_root(&saved.info.cwd),
        };
        let s = Session::restored(saved.info, adapter, rows, cols, &[], chat);
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string(), Arc::clone(&s));
        match self.resume(&s, env, rows, cols) {
            Ok(s) => {
                tracing::info!(session = %id, "past chat reopened");
                Ok(s)
            }
            Err(e) => {
                // It stays a past chat.
                self.sessions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(id);
                self.chats
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(id);
                let _ = self.store.remove(id, &project);
                Err(e)
            }
        }
    }

    /// Switch a session between the chat and the tool's own terminal view.
    pub(super) async fn switch_view(
        self: &Arc<Self>,
        id: &str,
        chat: bool,
        env: BTreeMap<String, String>,
        rows: u16,
        cols: u16,
    ) -> Response {
        match self.switch_view_inner(id, chat, env, rows, cols).await {
            Ok(s) => Response::Created { session: s.info() },
            Err(e) => Response::Error {
                message: format!("{e:#}"),
            },
        }
    }

    async fn switch_view_inner(
        self: &Arc<Self>,
        id: &str,
        chat: bool,
        env: BTreeMap<String, String>,
        rows: u16,
        cols: u16,
    ) -> anyhow::Result<Arc<Session>> {
        let s = self.find(id).map_err(|e| anyhow::anyhow!(e))?;
        if s.chat.is_some() == chat {
            return Ok(s);
        }
        let adapter = s
            .adapter
            .clone()
            .ok_or_else(|| anyhow::anyhow!("the tool `{}` isn't configured", s.tool))?;
        if chat && adapter.chat().is_none() {
            anyhow::bail!("{} can't run as a chat", s.tool);
        }
        if s.is_running() {
            let busy = match &s.chat {
                Some(c) => c.meta().working,
                None => s.info().status == Status::Running,
            };
            if busy {
                anyhow::bail!(
                    "{} is working; wait until it's done or stop it first",
                    s.name()
                );
            }
            s.kill();
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !s.is_finished() && std::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        let side = self.chat_side(&s.id, &s.cwd, Some(&adapter), s.model.clone());
        side.with(|st| {
            st.note(if chat {
                "Continued here from the terminal view (what happened there isn't shown)."
            } else {
                "Continued in the terminal view."
            })
        });
        side.changed();
        let d = Arc::clone(self);
        let s2 = Arc::clone(&s);
        tokio::task::spawn_blocking(move || d.resume_as(&s2, env, rows, cols, Some(chat))).await?
    }

    /// Follow a chat: everything so far, then every change.
    pub(super) async fn chat_open<R, W>(
        self: &Arc<Self>,
        id: &str,
        mut reader: BufReader<R>,
        mut write: W,
    ) -> anyhow::Result<()>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let listed = self.find(id).ok();
        let Some((s, side)) = listed
            .as_ref()
            .and_then(|s| s.chat.clone().map(|c| (Arc::clone(s), c)))
        else {
            let resp = self.history_of(id, listed.as_ref());
            write.write_all(&encode_line(&resp)?).await?;
            return Ok(());
        };
        let _viewer = side.viewer();
        if s.seen() {
            self.save(&s);
        }
        let (items, meta) = side.everything();
        let mut last = meta.rev;
        let resp = Response::Chat {
            items,
            meta,
            cwd: side.cwd.clone(),
            agent: side.agent.clone(),
            live: true,
        };
        write.write_all(&encode_line(&resp)?).await?;
        let mut rx = side.subscribe();
        let mut buf = [0u8; 256];
        loop {
            tokio::select! {
                n = reader.read(&mut buf) => match n {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                },
                ch = rx.changed() => {
                    if ch.is_err() {
                        break;
                    }
                    // Let a burst of changes (streamed text) go out as one update.
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    let (items, meta) = side.changed_since(last);
                    last = meta.rev;
                    write.write_all(&encode_line(&ChatUpdate { items, meta })?).await?;
                    if let Ok(cur) = self.find(&side.id) {
                        if cur.seen() {
                            self.save(&cur);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The history of a chat that isn't in the list (or of a session in the tool's
    /// terminal view): its saved chat, or else the tool's own record of the conversation.
    fn history_of(&self, id: &str, listed: Option<&Arc<Session>>) -> Response {
        let past = || {
            self.store
                .past_chats()
                .ok()
                .and_then(|p| p.into_iter().find(|p| p.id == id))
        };
        let (cwd, tool, native_id, model) = match (listed, past()) {
            (Some(s), _) => {
                let i = s.info();
                (i.cwd, i.tool, i.native_id, i.model)
            }
            (None, Some(p)) => (p.cwd, p.tool, p.native_id, p.model),
            (None, None) => {
                return Response::Error {
                    message: format!("no chat matches `{id}`"),
                }
            }
        };
        let registry = Registry::load(&self.paths.config_file()).unwrap_or_default();
        let adapter = registry.get(&tool);
        let agent = adapter
            .as_ref()
            .and_then(|a| a.chat())
            .map(|p| p.agent_name().to_string())
            .unwrap_or_else(|| tool.clone());
        let saved = if listed.is_none() {
            ChatSide::load(&self.paths.chats_dir(), id)
        } else {
            None
        };
        let (items, meta) = match saved {
            Some(saved) => {
                let st = ChatState::restore(saved);
                (st.items().to_vec(), st.meta())
            }
            None => {
                let entries = match (&adapter, &native_id) {
                    (Some(a), Some(n)) => a
                        .saved_conversation(
                            n,
                            &McpContext {
                                home: std::env::var_os("HOME")
                                    .map(PathBuf::from)
                                    .unwrap_or_default(),
                                cwd: cwd.clone(),
                                env: std::env::vars().collect(),
                            },
                        )
                        .unwrap_or_default(),
                    _ => Vec::new(),
                };
                let meta = ChatMeta {
                    model,
                    ..Default::default()
                };
                (items_from_record(&entries), meta)
            }
        };
        Response::Chat {
            items,
            meta,
            cwd,
            agent,
            live: false,
        }
    }

    /// Projects' checkouts and the past chats.
    pub(super) async fn projects(self: &Arc<Self>, roots: Vec<PathBuf>) -> Response {
        let past = match self.store.past_chats() {
            Ok(p) => p,
            Err(e) => {
                return Response::Error {
                    message: format!("{e:#}"),
                }
            }
        };
        let now = crate::session::now_secs();
        let mut all: BTreeSet<PathBuf> = roots.into_iter().collect();
        all.extend(
            past.iter()
                .filter(|p| !is_older(p, now))
                .map(|p| p.project.clone()),
        );
        let d = Arc::clone(self);
        let projects = tokio::task::spawn_blocking(move || {
            all.into_iter()
                .map(|root| ProjectCheckouts {
                    checkouts: d.checkouts.get(&root),
                    root,
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        Response::Projects { projects, past }
    }

    /// Delete the git worktree at `path` (see `Request::DeleteCheckout`).
    pub(super) async fn delete_checkout(&self, path: &Path, force: bool) -> anyhow::Result<()> {
        let path = path.to_path_buf();
        let p = path.clone();
        let (main, real) = tokio::task::spawn_blocking(move || {
            let real = p.canonicalize().unwrap_or_else(|_| p.clone());
            (crate::checkouts::main_folder(&real), real)
        })
        .await?;
        let Some(main) = main else {
            anyhow::bail!("{} isn't a git worktree", path.display());
        };
        if main == real {
            anyhow::bail!("that's the project's main folder; only worktrees can be deleted");
        }
        // Close its sessions first (they're kept as past chats), and let them exit.
        let inside: Vec<Arc<Session>> = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|s| {
                let cwd = s.cwd.canonicalize().unwrap_or_else(|_| s.cwd.clone());
                cwd.starts_with(&real)
            })
            .cloned()
            .collect();
        if !force {
            let r = real.clone();
            let dirty = tokio::task::spawn_blocking(move || crate::checkouts::is_dirty(&r)).await?;
            if dirty {
                anyhow::bail!("it has uncommitted changes");
            }
        }
        for s in &inside {
            self.remove_session(&s.id, false).await?;
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while inside.iter().any(|s| !s.is_finished()) && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let m = main.clone();
        tokio::task::spawn_blocking(move || crate::checkouts::remove(&m, &real, force)).await??;
        self.checkouts.forget(&main);
        self.checkouts.forget(&path);
        tracing::info!(path = %path.display(), "worktree deleted");
        Ok(())
    }

    /// A chat shown as a terminal (the dashboard's pane, `harness attach`): the chat drawn
    /// as text with a one-line message box; Enter sends, `1`–`3` answer a question, Esc
    /// stops.
    pub(super) async fn attach_chat<R, W>(
        self: &Arc<Self>,
        session: Arc<Session>,
        rows: u16,
        cols: u16,
        env: BTreeMap<String, String>,
        mut reader: BufReader<R>,
        mut write: W,
    ) -> anyhow::Result<()>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let Some(side) = session.chat.clone() else {
            anyhow::bail!("not a chat");
        };
        session.resize(rows, cols);
        let resp = Response::Attached {
            session: session.info(),
        };
        write.write_all(&encode_line(&resp)?).await?;
        let _viewer = side.viewer();
        if session.seen() {
            self.save(&session);
        }
        let id = session.id.clone();
        let mut editor = LineEditor::default();
        let mut rx = side.subscribe();
        let mut size = (rows, cols);
        write.write_all(&side.frame(&editor.input, size)).await?;
        let mut tick = tokio::time::interval(Duration::from_millis(200));
        let mut buf = vec![0u8; 4096];
        loop {
            tokio::select! {
                n = reader.read(&mut buf) => match n {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let asking = !side.meta().asks.is_empty();
                        for act in editor.feed(&buf[..n], asking) {
                            match act {
                                KeyAction::Send(text) => {
                                    let d = Arc::clone(self);
                                    let (id, env) = (id.clone(), env.clone());
                                    let resp = tokio::task::spawn_blocking(move || {
                                        d.chat_send(&id, &text, Vec::new(), env)
                                    })
                                    .await?;
                                    if let Response::Error { message } = resp {
                                        side.with(|st| st.note(message));
                                        side.changed();
                                    }
                                }
                                KeyAction::Choose(n) => self.chat_choose(&id, n),
                                KeyAction::Stop => {
                                    self.chat_stop(&id);
                                }
                            }
                        }
                        write.write_all(&side.frame(&editor.input, size)).await?;
                    }
                },
                ch = rx.changed() => {
                    if ch.is_err() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    rx.borrow_and_update();
                    write.write_all(&side.frame(&editor.input, size)).await?;
                }
                _ = tick.tick() => {
                    let now = self.find(&id).map(|s| s.size()).unwrap_or(size);
                    if now != size {
                        size = now;
                        write.write_all(&side.frame(&editor.input, size)).await?;
                    }
                }
            }
        }
        write.write_all(b"\x1b[?25h").await?;
        write.flush().await?;
        Ok(())
    }
}

/// Entries of a tool's own record of a conversation (`User: …`, `Agent: …`, tool lines) as
/// chat entries, to read a past terminal-view session.
fn items_from_record(entries: &[String]) -> Vec<ChatItem> {
    entries
        .iter()
        .enumerate()
        .map(|(n, e)| {
            let body = if let Some(t) = e.strip_prefix("User: ") {
                ChatBody::User {
                    text: t.to_string(),
                    images: 0,
                }
            } else if let Some(t) = e.strip_prefix("Agent: ") {
                ChatBody::Answer {
                    text: t.to_string(),
                    done: true,
                    key: String::new(),
                }
            } else {
                ChatBody::Note {
                    text: e.trim().to_string(),
                }
            };
            ChatItem {
                n: n as u64,
                rev: n as u64 + 1,
                body,
            }
        })
        .collect()
}
