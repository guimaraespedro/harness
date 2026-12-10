//! Native notifications: when a session starts waiting for the user or finishes, and
//! whether to show one. Clicking one opens the app on that session.

use harness_core::protocol::Event;
use harness_core::Status;
use std::io::Write;
use std::path::PathBuf;

/// What the app knows when an event comes in.
#[derive(Debug, Clone, Default)]
pub struct Context {
    /// The sessions shown in the app's panes (the app is attached to them).
    pub viewed: Vec<String>,
    /// The app's window is in front.
    pub focused: bool,
    /// `notifications.os` in `config.json`.
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub title: String,
    pub body: String,
    pub session: String,
}

/// Show a notification for this event? Not for terminals, not for a session you can see
/// in one of the app's panes while it's in front, and not for a session someone is attached
/// to elsewhere (e.g. typing into it in the terminal dashboard).
pub fn decide(ev: &Event, ctx: &Context) -> Option<Note> {
    let (s, status) = match ev {
        Event::NeedsYou { session, status } => (session, status),
        // "Review all" finished: unless the app is in front (the list shows it). Clicking
        // it opens the Reviews tab.
        Event::ReviewsDone { text } => {
            return (ctx.enabled && !ctx.focused).then(|| Note {
                title: "harness · PR reviews".into(),
                body: text.clone(),
                session: REVIEWS_TARGET.into(),
            });
        }
    };
    if !ctx.enabled || s.is_terminal() {
        return None;
    }
    let viewing = ctx.viewed.iter().any(|v| v == &s.id);
    if viewing && ctx.focused {
        return None;
    }
    let attached_elsewhere = s.attached.saturating_sub(usize::from(viewing));
    if attached_elsewhere > 0 {
        return None;
    }
    let what = match status {
        Status::Waiting => "is waiting for you",
        Status::Done => "is done",
        _ => return None,
    };
    let project = harness_core::listing::project_name(&harness_core::listing::project_root(&s.cwd));
    Some(Note {
        title: format!("harness · {project}"),
        body: format!("{} ({}) {what}", s.name, s.tool),
        session: s.id.clone(),
    })
}

/// What a notification about PR reviews opens (instead of a session id).
pub const REVIEWS_TARGET: &str = "reviews";

/// Tests set this to a file: notifications are appended to it (`title\tbody\tsession`
/// lines) instead of being shown.
pub const NOTIFY_LOG_ENV: &str = "HARNESS_NOTIFY_LOG";

/// Shows notifications: in Notification Center, or into a log file for tests.
pub struct Notifier {
    log: Option<PathBuf>,
}

impl Notifier {
    /// Set up; `on_click` gets the session id of a clicked notification.
    pub fn new(on_click: impl Fn(String) + Send + Sync + 'static) -> Self {
        let log = std::env::var_os(NOTIFY_LOG_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        if log.is_none() {
            #[cfg(target_os = "macos")]
            mac::init(Box::new(on_click));
            #[cfg(not(target_os = "macos"))]
            drop(on_click);
        }
        Self { log }
    }

    pub fn show(&self, note: &Note) {
        if let Some(path) = &self.log {
            let line = format!("{}\t{}\t{}\n", note.title, note.body, note.session);
            let res = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .and_then(|mut f| f.write_all(line.as_bytes()));
            if let Err(e) = res {
                tracing::warn!("writing {}: {e}", path.display());
            }
            return;
        }
        #[cfg(target_os = "macos")]
        mac::show(note);
    }
}

#[cfg(target_os = "macos")]
mod mac {
    //! `UNUserNotificationCenter`, with a delegate that reports clicks. The session id
    //! rides in the notification's identifier.

    use super::Note;
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{Bool, ProtocolObject};
    use objc2::{define_class, msg_send, AllocAnyThread};
    use objc2_foundation::{NSBundle, NSError, NSObject, NSObjectProtocol, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
        UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
        UNNotificationSound, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
    };
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::OnceLock;

    type OnClick = Box<dyn Fn(String) + Send + Sync>;
    static ON_CLICK: OnceLock<OnClick> = OnceLock::new();
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    const PREFIX: &str = "harness-session.";

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "HarnessNotificationDelegate"]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl UNUserNotificationCenterDelegate for Delegate {
            /// Show banners even while the app is in front (for other sessions).
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(
                &self,
                _center: &UNUserNotificationCenter,
                _notification: &UNNotification,
                handler: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                handler.call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List
                    | UNNotificationPresentationOptions::Sound,));
            }

            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive(
                &self,
                _center: &UNUserNotificationCenter,
                response: &UNNotificationResponse,
                handler: &block2::DynBlock<dyn Fn()>,
            ) {
                let ident = response.notification().request().identifier().to_string();
                if let Some(rest) = ident.strip_prefix(PREFIX) {
                    let session = rest.split('.').next().unwrap_or(rest).to_string();
                    if let Some(f) = ON_CLICK.get() {
                        f(session);
                    }
                }
                handler.call(());
            }
        }
    );

    /// Notification Center only works for an app bundle (a bare binary, e.g. under
    /// `cargo run`, would crash asking for it).
    fn available() -> bool {
        *AVAILABLE.get_or_init(|| NSBundle::mainBundle().bundleIdentifier().is_some())
    }

    pub fn init(on_click: Box<dyn Fn(String) + Send + Sync>) {
        let _ = ON_CLICK.set(on_click);
        if !available() {
            tracing::warn!("not running as an app bundle: notifications are off");
            return;
        }
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(), init] };
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        // The center only keeps a weak reference; the delegate lives as long as the app.
        std::mem::forget(delegate);
        let done = RcBlock::new(|granted: Bool, _err: *mut NSError| {
            tracing::info!(granted = granted.as_bool(), "notification permission");
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &done,
        );
    }

    pub fn show(note: &Note) {
        if !available() {
            return;
        }
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&note.title));
        content.setBody(&NSString::from_str(&note.body));
        content.setSound(Some(&UNNotificationSound::defaultSound()));
        content.setThreadIdentifier(&NSString::from_str(&note.session));
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let ident = NSString::from_str(&format!("{PREFIX}{}.{n}", note.session));
        let request =
            UNNotificationRequest::requestWithIdentifier_content_trigger(&ident, &content, None);
        let done = RcBlock::new(|err: *mut NSError| {
            if !err.is_null() {
                let msg = unsafe { (*err).localizedDescription() };
                tracing::warn!("showing a notification failed: {msg}");
            }
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .addNotificationRequest_withCompletionHandler(&request, Some(&done));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::{SessionInfo, SessionKind, SessionState};

    fn ev(id: &str, attached: usize, status: Status) -> Event {
        Event::NeedsYou {
            session: SessionInfo {
                id: id.into(),
                name: "fix-login".into(),
                tool: "claude".into(),
                cwd: "/nonexistent/hevy".into(),
                command: vec![],
                created_at: 0,
                state: SessionState::Running,
                attached,
                status,
                status_since: 0,
                native_id: None,
                model: None,
                args: vec![],
                auto_title: false,
                worktree: None,
                kind: SessionKind::Agent,
                finished_turn: false,
                chat: false,
            },
            status,
        }
    }

    fn ctx(viewed: Option<&str>, focused: bool) -> Context {
        Context {
            viewed: viewed.into_iter().map(String::from).collect(),
            focused,
            enabled: true,
        }
    }

    #[test]
    fn notifies_unless_you_are_looking() {
        let note = decide(&ev("a1", 0, Status::Waiting), &ctx(Some("b2"), true)).unwrap();
        assert_eq!(note.title, "harness · hevy");
        assert_eq!(note.body, "fix-login (claude) is waiting for you");
        assert_eq!(note.session, "a1");
        assert_eq!(
            decide(&ev("a1", 0, Status::Done), &ctx(None, false))
                .unwrap()
                .body,
            "fix-login (claude) is done"
        );
        // Looking at it in the app, app in front: no.
        assert!(decide(&ev("a1", 1, Status::Waiting), &ctx(Some("a1"), true)).is_none());
        // Shown in the app but the app is in the background: yes.
        assert!(decide(&ev("a1", 1, Status::Done), &ctx(Some("a1"), false)).is_some());
        // Someone is attached to it in a terminal: no.
        assert!(decide(&ev("a1", 1, Status::Waiting), &ctx(Some("b2"), false)).is_none());
        assert!(decide(&ev("a1", 2, Status::Waiting), &ctx(Some("a1"), false)).is_none());
        // Side by side: any pane counts as looking at it.
        let both = Context {
            viewed: vec!["b2".into(), "a1".into()],
            focused: true,
            enabled: true,
        };
        assert!(decide(&ev("a1", 1, Status::Waiting), &both).is_none());
        // Turned off in config.json: no.
        let mut off = ctx(None, false);
        off.enabled = false;
        assert!(decide(&ev("a1", 0, Status::Waiting), &off).is_none());
    }

    #[test]
    fn never_for_terminals() {
        let mut e = ev("t1", 0, Status::Done);
        let Event::NeedsYou { session, .. } = &mut e else {
            unreachable!()
        };
        session.kind = SessionKind::Terminal;
        assert!(decide(&e, &ctx(None, false)).is_none());
    }
}
