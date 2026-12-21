//! Global "needs action" inbox.
//!
//! * [`InboxItem`] — one line of the global inbox. [`build_inbox_items`] is a pure function
//!   over plain data; [`SameAppView::collect_inbox_items`] only gathers that data and asks
//!   every **enabled** extension for its items (`ext::NativeUiExtension::inbox_items`).
//! * Title bar indicator (bell + count) and an anchored panel with j/k/↑/↓ + Enter.
//!
//! Human in Control: activating an item only **navigates** to the existing review surface
//! (the permission / question card in its session, the worktree confirmation banner, or an
//! extension's review surface via `InboxTarget::Extension`). Nothing is approved from the
//! inbox itself.

use super::ext::{ExtInboxKind, ExtNavTarget};
use super::*;
use gpui_kit_assets::IconName as LucideIcon;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher as _};
use std::rc::Rc;

// ---------------------------------------------------------------------------------------
// Inbox items
// ---------------------------------------------------------------------------------------

/// Urgency; the derived order (`Critical` first) is the display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum InboxSeverity {
    Critical,
    Warning,
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InboxKind {
    Permission,
    UserInput,
    Worktree,
    Alert,
    Extension(ExtInboxKind),
    Wasm { actionable: bool },
}

impl InboxKind {
    fn label(self, lang: Language) -> &'static str {
        match self {
            InboxKind::Permission => t(lang, "権限要求", "Permission"),
            InboxKind::UserInput => t(lang, "入力待ち", "Input needed"),
            InboxKind::Worktree => t(lang, "Worktree 確認", "Worktree"),
            InboxKind::Alert => t(lang, "通知", "Notice"),
            InboxKind::Extension(k) => t(lang, k.label_ja, k.label_en),
            InboxKind::Wasm { .. } => t(lang, "拡張機能", "Extension"),
        }
    }

    fn icon(self) -> Icon {
        match self {
            InboxKind::Permission => Icon::new(LucideIcon::Lock),
            InboxKind::UserInput => Icon::new(LucideIcon::CircleQuestionMark),
            InboxKind::Worktree => Icon::new(IconName::GalleryVerticalEnd),
            InboxKind::Alert => Icon::new(IconName::Bell),
            InboxKind::Extension(k) => match ext::registered(k.extension_id) {
                Some(e) => e.inbox_icon(k.key),
                None => Icon::new(IconName::Bell),
            },
            InboxKind::Wasm { .. } => Icon::new(IconName::Bell),
        }
    }

    /// Whether the item blocks someone until the user acts (counted by the bell).
    fn actionable(self) -> bool {
        match self {
            InboxKind::Permission | InboxKind::UserInput | InboxKind::Worktree => true,
            InboxKind::Alert => false,
            InboxKind::Extension(k) => k.actionable,
            InboxKind::Wasm { actionable } => actionable,
        }
    }
}

/// Where Enter / click on an item goes. Every target is a review surface, never an approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum InboxTarget {
    Session {
        project_id: Option<String>,
        session_id: String,
    },
    WorktreeBanner,
    Alert {
        alert_id: String,
        project_id: String,
        session_id: String,
    },
    Extension(ExtNavTarget),
    Wasm {
        extension_id: String,
        target_surface: String,
        action_label: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InboxItem {
    pub severity: InboxSeverity,
    pub kind: InboxKind,
    pub text: String,
    /// Extension item / session the item belongs to.
    pub context: String,
    pub target: InboxTarget,
}

impl InboxItem {
    pub(super) fn action_label(&self, lang: Language) -> &str {
        match &self.target {
            InboxTarget::Session { .. } | InboxTarget::Alert { .. } => t(lang, "開く", "Open"),
            InboxTarget::WorktreeBanner => t(lang, "確認…", "Review…"),
            InboxTarget::Extension(target) => t(lang, target.action_ja, target.action_en),
            InboxTarget::Wasm { action_label, .. } => {
                if action_label.is_empty() {
                    t(lang, "開く", "Open")
                } else {
                    action_label.as_str()
                }
            }
        }
    }
}

/// A session referenced by an inbox source (title / project), resolved by the caller.
#[derive(Debug, Clone, Default)]
pub(super) struct InboxSession {
    pub title: String,
    pub project_id: Option<String>,
}

/// Plain data the inbox is built from (no `SameAppView` needed in tests).
#[derive(Default)]
pub(super) struct InboxSources<'a> {
    /// `(request_id, session_id, title)`.
    pub permissions: Vec<(&'a str, &'a str, &'a str)>,
    /// `(session_id, first question)`.
    pub inputs: Vec<(&'a str, String)>,
    pub worktree: Option<String>,
    /// `(alert id, project id, session id, is error, title, detail)`.
    pub alerts: Vec<(&'a str, &'a str, &'a str, bool, &'a str, &'a str)>,
    pub sessions: HashMap<&'a str, InboxSession>,
}

/// Builds every inbox item, sorted by severity (stable within a severity). `ext_items` (from
/// enabled extensions) go after the worktree item and before plain notifications.
pub(super) fn build_inbox_items(
    src: &InboxSources<'_>,
    ext_items: Vec<InboxItem>,
) -> Vec<InboxItem> {
    let mut items = Vec::new();
    let session = |sid: &str| src.sessions.get(sid).cloned().unwrap_or_default();

    for (_, sid, title) in &src.permissions {
        let s = session(sid);
        items.push(InboxItem {
            severity: InboxSeverity::Critical,
            kind: InboxKind::Permission,
            text: (*title).to_string(),
            context: s.title,
            target: InboxTarget::Session {
                project_id: s.project_id,
                session_id: (*sid).to_string(),
            },
        });
    }
    for (sid, question) in &src.inputs {
        let s = session(sid);
        items.push(InboxItem {
            severity: InboxSeverity::Critical,
            kind: InboxKind::UserInput,
            text: question.clone(),
            context: s.title,
            target: InboxTarget::Session {
                project_id: s.project_id,
                session_id: (*sid).to_string(),
            },
        });
    }
    if let Some(msg) = &src.worktree {
        items.push(InboxItem {
            severity: InboxSeverity::Warning,
            kind: InboxKind::Worktree,
            text: msg.clone(),
            context: String::new(),
            target: InboxTarget::WorktreeBanner,
        });
    }
    items.extend(ext_items);
    for (aid, pid, sid, is_error, title, detail) in &src.alerts {
        items.push(InboxItem {
            severity: if *is_error {
                InboxSeverity::Warning
            } else {
                InboxSeverity::Info
            },
            kind: InboxKind::Alert,
            text: if detail.is_empty() {
                (*title).to_string()
            } else {
                format!("{title}: {detail}")
            },
            context: session(sid).title,
            target: InboxTarget::Alert {
                alert_id: (*aid).to_string(),
                project_id: (*pid).to_string(),
                session_id: (*sid).to_string(),
            },
        });
    }
    items.sort_by_key(|i| i.severity);
    items
}

/// Items that block someone until the user acts (the bell count); triage and plain
/// notifications are listed but not counted.
pub(super) fn actionable_count(items: &[InboxItem]) -> usize {
    items.iter().filter(|i| i.kind.actionable()).count()
}

/// Feeds `items` into `state` independently of their order (for `HashMap` sources, whose
/// iteration order is arbitrary).
pub(super) fn hash_unordered<T: Hash>(
    state: &mut DefaultHasher,
    items: impl IntoIterator<Item = T>,
) {
    let (mut count, mut sum) = (0usize, 0u64);
    for item in items {
        let mut h = DefaultHasher::new();
        item.hash(&mut h);
        sum = sum.wrapping_add(h.finish());
        count += 1;
    }
    count.hash(state);
    sum.hash(state);
}

/// The inbox items last built, keyed by a fingerprint of everything they were built from.
/// `render()` reads the inbox every frame (hover, keystrokes, streaming tokens); with the
/// cache it rebuilds and re-sorts only when an input actually changed.
#[derive(Default)]
pub(super) struct InboxCache {
    key: Option<u64>,
    items: Rc<[InboxItem]>,
}

impl InboxCache {
    /// The cached items when `key` matches the one they were built for, else `build()`'s.
    pub(super) fn get_or_build(
        &mut self,
        key: u64,
        build: impl FnOnce() -> Vec<InboxItem>,
    ) -> Rc<[InboxItem]> {
        if self.key != Some(key) {
            self.items = build().into();
            self.key = Some(key);
        }
        self.items.clone()
    }

    /// The cached items if they were built for `key`.
    pub(super) fn get(&self, key: u64) -> Option<Rc<[InboxItem]>> {
        (self.key == Some(key)).then(|| self.items.clone())
    }
}

/// Moves a list cursor by `delta`, clamped to `0..len` (no wrap).
pub(super) fn move_cursor(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let max = len as isize - 1;
    (current as isize + delta).clamp(0, max) as usize
}

// ---------------------------------------------------------------------------------------
// View state + rendering
// ---------------------------------------------------------------------------------------

pub(super) struct GlobalInboxState {
    pub open: bool,
    pub selected: usize,
    pub focus: FocusHandle,
    pub scroll: gpui::ScrollHandle,
}

impl GlobalInboxState {
    pub(super) fn new(cx: &mut Context<SameAppView>) -> Self {
        Self {
            open: false,
            selected: 0,
            focus: cx.focus_handle(),
            scroll: gpui::ScrollHandle::new(),
        }
    }
}

impl SameAppView {
    /// Everything across all sessions and enabled extensions that waits for the user.
    pub(super) fn collect_inbox_items(&self) -> Vec<InboxItem> {
        let lang = self.config.language;
        let mut sessions: HashMap<&str, InboxSession> = HashMap::new();
        for s in self
            .active_session_meta
            .values()
            .chain(self.sessions.iter())
        {
            sessions.insert(
                s.id.as_str(),
                InboxSession {
                    title: self.session_title(s),
                    project_id: Some(s.project_id.clone()),
                },
            );
        }
        let worktree = self.pending_worktree_confirm.as_ref().map(|c| match c {
            parallel::PendingWorktreeConfirm::Merge {
                branch,
                target_branch,
                ..
            } => match lang {
                Language::Ja => format!("'{branch}' を '{target_branch}' へマージ"),
                Language::En => format!("Merge '{branch}' into '{target_branch}'"),
            },
            parallel::PendingWorktreeConfirm::Remove { path, .. } => match lang {
                Language::Ja => format!("Worktree '{}' を削除", path.display()),
                Language::En => format!("Remove worktree '{}'", path.display()),
            },
        });
        let mut ext_items: Vec<InboxItem> = self
            .enabled_ui_extensions()
            .into_iter()
            .flat_map(|e| e.inbox_items(self, &sessions, lang))
            .collect();
        for witem in self.wasm_ui.manager.inbox_items() {
            if !self
                .wasm_ui
                .is_active_ui_extension(&witem.extension_id, &self.extensions_ui.enabled)
            {
                continue;
            }
            let severity = match witem.severity.as_str() {
                "critical" => InboxSeverity::Critical,
                "warning" => InboxSeverity::Warning,
                _ => InboxSeverity::Info,
            };
            ext_items.push(InboxItem {
                severity,
                kind: InboxKind::Wasm {
                    actionable: witem.actionable,
                },
                text: witem.title,
                context: witem.context,
                target: InboxTarget::Wasm {
                    extension_id: witem.extension_id,
                    target_surface: witem.target_surface,
                    action_label: witem.action_label,
                },
            });
        }
        let src = InboxSources {
            permissions: self
                .pending_permissions
                .iter()
                .map(|p| {
                    (
                        p.request_id.as_str(),
                        p.session_id.as_str(),
                        p.title.as_str(),
                    )
                })
                .collect(),
            inputs: self
                .pending_inputs
                .iter()
                .map(|p| {
                    (
                        p.request.session_id.as_str(),
                        p.request
                            .questions
                            .first()
                            .map(|q| q.question.clone())
                            .unwrap_or_default(),
                    )
                })
                .collect(),
            worktree,
            alerts: self
                .background_alerts
                .iter()
                .map(|a| {
                    (
                        a.id.as_str(),
                        a.project_id.as_str(),
                        a.session_id.as_str(),
                        matches!(a.kind, NoteKind::Error | NoteKind::Warning),
                        a.title.as_str(),
                        a.detail.as_str(),
                    )
                })
                .collect(),
            sessions,
        };
        build_inbox_items(&src, ext_items)
    }

    /// A fingerprint of every input of [`Self::collect_inbox_items`], hashed straight from
    /// the borrowed fields (no titles cloned, no map built, nothing sorted).
    pub(super) fn inbox_fingerprint(&self) -> u64 {
        let mut state = DefaultHasher::new();
        std::mem::discriminant(&self.config.language).hash(&mut state);
        fn session_key(s: &Session) -> (&str, &str, &str) {
            (&s.id, &s.project_id, &s.title)
        }
        // `sessions` entries override `active_session_meta` ones with the same id, so
        // keep the two apart (and `sessions` in order).
        hash_unordered(
            &mut state,
            self.active_session_meta.values().map(session_key),
        );
        self.sessions.len().hash(&mut state);
        for s in &self.sessions {
            session_key(s).hash(&mut state);
        }
        self.pending_permissions.len().hash(&mut state);
        for p in &self.pending_permissions {
            (&p.request_id, &p.session_id, &p.title).hash(&mut state);
        }
        self.pending_inputs.len().hash(&mut state);
        for p in &self.pending_inputs {
            p.request.session_id.hash(&mut state);
            p.request
                .questions
                .first()
                .map(|q| q.question.as_str())
                .hash(&mut state);
        }
        match &self.pending_worktree_confirm {
            None => 0u8.hash(&mut state),
            Some(parallel::PendingWorktreeConfirm::Merge {
                branch,
                target_branch,
                ..
            }) => (1u8, branch, target_branch).hash(&mut state),
            Some(parallel::PendingWorktreeConfirm::Remove { path, .. }) => {
                (2u8, path).hash(&mut state)
            }
        }
        self.background_alerts.len().hash(&mut state);
        for a in &self.background_alerts {
            (
                &a.id,
                &a.project_id,
                &a.session_id,
                matches!(a.kind, NoteKind::Error | NoteKind::Warning),
                &a.title,
                &a.detail,
            )
                .hash(&mut state);
        }
        for e in self.enabled_ui_extensions() {
            e.extension_id().hash(&mut state);
            e.hash_inbox_inputs(self, &mut state);
        }
        let wasm_items = self.wasm_ui.manager.inbox_items();
        wasm_items.len().hash(&mut state);
        for witem in &wasm_items {
            (
                &witem.extension_id,
                &witem.id,
                &witem.severity,
                &witem.title,
                &witem.context,
                &witem.target_surface,
                &witem.action_label,
                witem.actionable,
                self.wasm_ui
                    .is_active_ui_extension(&witem.extension_id, &self.extensions_ui.enabled),
            )
                .hash(&mut state);
        }
        state.finish()
    }

    /// The inbox items without updating the cache (for `&self` paths): the cached ones when
    /// still current, else freshly built.
    pub(super) fn inbox_items_peek(&self) -> Rc<[InboxItem]> {
        self.inbox_cache
            .get(self.inbox_fingerprint())
            .unwrap_or_else(|| self.collect_inbox_items().into())
    }

    /// The inbox items, rebuilt only when [`Self::inbox_fingerprint`] changed.
    pub(super) fn inbox_items(&mut self) -> Rc<[InboxItem]> {
        let key = self.inbox_fingerprint();
        let mut cache = std::mem::take(&mut self.inbox_cache);
        let items = cache.get_or_build(key, || self.collect_inbox_items());
        self.inbox_cache = cache;
        debug_assert!(
            {
                let fresh = self.collect_inbox_items();
                fresh.len() == items.len() && fresh.iter().all(|i| items.contains(i))
            },
            "inbox cache is stale: an input of collect_inbox_items is missing from inbox_fingerprint"
        );
        items
    }

    pub(super) fn toggle_global_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.global_inbox.open {
            self.close_global_inbox(window, cx);
        } else {
            self.command_palette.open = false;
            self.global_inbox.open = true;
            self.global_inbox.selected = 0;
            window.focus(&self.global_inbox.focus, cx);
        }
    }

    pub(super) fn close_global_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.global_inbox.open = false;
        window.focus(&self.focus_handle, cx);
    }

    /// Navigates to the review surface of `item` (never approves anything).
    pub(super) fn activate_inbox_item(
        &mut self,
        item: &InboxItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.global_inbox.open = false;
        let mut focus_root = !matches!(
            item.target,
            InboxTarget::Session { .. } | InboxTarget::Alert { .. }
        );
        match &item.target {
            InboxTarget::Extension(target) => {
                // Gate: a stale item of a now-disabled extension does nothing.
                let Some(ext) = self.enabled_ui_extension(target.extension_id) else {
                    return;
                };
                focus_root = ext.open_inbox_target(self, target, window, cx);
            }
            InboxTarget::Wasm {
                extension_id,
                target_surface,
                ..
            } => {
                if !self
                    .wasm_ui
                    .is_active_ui_extension(extension_id, &self.extensions_ui.enabled)
                {
                    return;
                }
                let resolved = self
                    .wasm_ui
                    .installed
                    .iter()
                    .find(|(r, _)| r.id == *extension_id)
                    .map(|(_, manifest)| {
                        let view_id = manifest
                            .contributions
                            .views
                            .iter()
                            .find(|v| v.id == *target_surface)
                            .or_else(|| manifest.contributions.views.first())
                            .map(|v| v.id.clone());
                        let panel_id = manifest
                            .contributions
                            .panels
                            .first()
                            .map(|p| p.id.clone());
                        (view_id, panel_id)
                    });
                if let Some((view_id, panel_id)) = resolved {
                    if let Some(vid) = view_id {
                        self.open_wasm_view(extension_id, &vid);
                    } else if let Some(pid) = panel_id {
                        self.active_view = MainView::Chat;
                        self.show_right_panel = true;
                        self.right_tab = RightTab::Extension {
                            extension_id: extension_id.clone(),
                            panel_id: pid.clone(),
                        };
                        self.request_wasm_surface(extension_id, "panel", &pid);
                    }
                }
            }
            InboxTarget::Session {
                project_id,
                session_id,
            } => {
                self.jump_to_session(project_id.clone(), session_id.clone(), window, cx);
                self.active_view = MainView::Chat;
            }
            InboxTarget::WorktreeBanner => {
                // The confirmation banner is shown on Chat and the Board; switching the
                // session would discard it, so only leave Settings.
                if self.active_view == MainView::Settings {
                    self.close_settings(window, cx);
                }
            }
            InboxTarget::Alert {
                alert_id,
                project_id,
                session_id,
            } => {
                let aid = alert_id.clone();
                self.background_alerts.retain(|a| a.id != aid);
                self.jump_to_session(Some(project_id.clone()), session_id.clone(), window, cx);
                self.active_view = MainView::Chat;
            }
        }
        if focus_root {
            window.focus(&self.focus_handle, cx);
        }
    }

    /// Title bar bell with the actionable count (always visible).
    pub(super) fn render_inbox_indicator(
        &self,
        items: &[InboxItem],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let count = actionable_count(items);
        let total = items.len();
        let open = self.global_inbox.open;
        div()
            .id("tb-inbox")
            .h_flex()
            .items_center()
            .gap_1()
            .h(px(24.0))
            .px_1p5()
            .rounded(px(6.0))
            .flex_shrink_0()
            .cursor_pointer()
            .when(open, |d| d.bg(theme.list_active))
            .hover(|s| s.bg(theme.list_hover))
            .child(Icon::new(IconName::Bell).small().text_color(if count > 0 {
                Hsla::from(status_amber())
            } else {
                theme.muted_foreground
            }))
            .when(total > 0, |d| {
                d.child(
                    div()
                        .min_w(px(16.0))
                        .h(px(16.0))
                        .px_1()
                        .rounded_full()
                        .h_flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .when(count > 0, |d| {
                            d.bg(status_amber()).text_color(gpui::black())
                        })
                        .when(count == 0, |d| {
                            d.bg(theme.muted).text_color(theme.muted_foreground)
                        })
                        .child(if count > 0 { count } else { total }.to_string()),
                )
            })
            .tooltip(move |window, cx| {
                let key = if cfg!(target_os = "macos") {
                    "Cmd+Shift+A"
                } else {
                    "Ctrl+Shift+A"
                };
                gpui_component::tooltip::Tooltip::new(match lang {
                    Language::Ja => format!("要対応 {count} 件 ({key})"),
                    Language::En => format!("{count} need action ({key})"),
                })
                .build(window, cx)
            })
            .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_global_inbox(window, cx);
                cx.notify();
            }))
            .into_any_element()
    }

    /// The anchored inbox panel under the title bar (root overlay).
    pub(super) fn render_inbox_panel(
        &self,
        items: &[InboxItem],
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.global_inbox.open {
            return None;
        }
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let selected = self
            .global_inbox
            .selected
            .min(items.len().saturating_sub(1));
        let width = self.modal_w(440.0);
        let rows: Vec<AnyElement> = items
            .iter()
            .enumerate()
            .map(|(ix, item)| {
                let active = ix == selected;
                let color: Hsla = match item.severity {
                    InboxSeverity::Critical => status_red().into(),
                    InboxSeverity::Warning => status_amber().into(),
                    InboxSeverity::Info => theme.muted_foreground,
                };
                let action = item.action_label(lang).to_string();
                let kind_label = item.kind.label(lang);
                let item_click = item.clone();
                div()
                    .id(("global-inbox-row", ix))
                    .h_flex()
                    .items_start()
                    .gap_2()
                    .px_2()
                    .py_1p5()
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .when(active, |d| d.bg(theme.list_active))
                    .hover(|s| s.bg(theme.list_hover))
                    .child(
                        div()
                            .pt(px(2.0))
                            .child(item.kind.icon().small().text_color(color)),
                    )
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(if item.context.is_empty() {
                                        kind_label.to_string()
                                    } else {
                                        format!("{kind_label} · {}", item.context)
                                    }),
                            )
                            .child(div().text_sm().line_clamp(2).child(item.text.clone())),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(if active {
                                Hsla::from(accent_text())
                            } else {
                                theme.muted_foreground
                            })
                            .child(action),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.activate_inbox_item(&item_click, window, cx);
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        let empty = rows.is_empty();
        Some(
            div()
                .absolute()
                .top(TITLE_BAR_HEIGHT)
                .right(px(8.0))
                .w(width)
                .max_h(px(480.0))
                .v_flex()
                .occlude()
                .rounded(px(8.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .shadow_lg()
                .track_focus(&self.global_inbox.focus)
                .key_context("GlobalInbox")
                .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                    let items = this.inbox_items();
                    let len = items.len();
                    match ev.keystroke.key.as_str() {
                        "j" | "down" => {
                            this.global_inbox.selected =
                                move_cursor(this.global_inbox.selected, 1, len);
                        }
                        "k" | "up" => {
                            this.global_inbox.selected =
                                move_cursor(this.global_inbox.selected, -1, len);
                        }
                        "enter" => {
                            if let Some(item) =
                                items.get(this.global_inbox.selected.min(len.saturating_sub(1)))
                            {
                                let item = item.clone();
                                this.activate_inbox_item(&item, window, cx);
                            }
                        }
                        "escape" => {
                            this.escape_held = true;
                            this.close_global_inbox(window, cx);
                        }
                        _ => return,
                    }
                    this.global_inbox
                        .scroll
                        .scroll_to_item(this.global_inbox.selected);
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t(
                            lang,
                            "要対応インボックス",
                            "Needs action",
                        )))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(t(
                                    lang,
                                    "j/k で移動 · Enter で開く · Esc で閉じる",
                                    "j/k move · Enter open · Esc close",
                                )),
                        ),
                )
                .child(
                    div()
                        .id("global-inbox-list")
                        .track_scroll(&self.global_inbox.scroll)
                        .v_flex()
                        .p_1()
                        .gap_0p5()
                        .overflow_y_scroll()
                        .when(empty, |d| {
                            d.child(
                                div()
                                    .px_3()
                                    .py_4()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child(t(
                                        lang,
                                        "対応が必要な項目はありません",
                                        "Nothing needs your attention",
                                    )),
                            )
                        })
                        .children(rows),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbox_aggregates_shell_sources_and_sorts_by_severity() {
        let mut sessions = HashMap::new();
        sessions.insert(
            "s1",
            InboxSession {
                title: "Member A".into(),
                project_id: Some("p1".into()),
            },
        );
        let src = InboxSources {
            permissions: vec![("req1", "s1", "Run cargo test")],
            inputs: vec![("s1", "Pick one".into())],
            worktree: Some("Merge".into()),
            alerts: vec![("a1", "p2", "s9", true, "Failed", "boom")],
            sessions,
        };
        let items = build_inbox_items(&src, Vec::new());
        let kinds: Vec<InboxKind> = items.iter().map(|i| i.kind).collect();
        assert_eq!(
            kinds,
            vec![
                InboxKind::Permission,
                InboxKind::UserInput,
                InboxKind::Worktree,
                InboxKind::Alert,
            ]
        );
        assert_eq!(items[0].context, "Member A");
        assert_eq!(
            items[0].target,
            InboxTarget::Session {
                project_id: Some("p1".into()),
                session_id: "s1".into()
            }
        );
        assert_eq!(items[3].text, "Failed: boom");
        assert_eq!(actionable_count(&items), 3);
        assert!(!items
            .iter()
            .any(|i| matches!(i.kind, InboxKind::Extension(_))));
    }

    fn alert_item(text: &str) -> InboxItem {
        InboxItem {
            severity: InboxSeverity::Info,
            kind: InboxKind::Alert,
            text: text.into(),
            context: String::new(),
            target: InboxTarget::WorktreeBanner,
        }
    }

    #[test]
    fn inbox_cache_reuses_items_until_the_fingerprint_changes() {
        let mut cache = InboxCache::default();
        assert!(cache.get(1).is_none(), "an empty cache is never fresh");

        let mut builds = 0;
        let first = cache.get_or_build(1, || {
            builds += 1;
            vec![alert_item("a")]
        });
        assert_eq!(builds, 1);
        assert_eq!(first[0].text, "a");

        // Same inputs: no rebuild, the same allocation is handed out.
        let again = cache.get_or_build(1, || {
            builds += 1;
            vec![alert_item("stale")]
        });
        assert_eq!(builds, 1);
        assert!(Rc::ptr_eq(&first, &again));
        assert!(cache.get(1).is_some_and(|items| Rc::ptr_eq(&items, &first)));

        // Changed inputs: rebuilt at once, never the old items.
        assert!(cache.get(2).is_none());
        let changed = cache.get_or_build(2, || {
            builds += 1;
            vec![alert_item("b"), alert_item("c")]
        });
        assert_eq!(builds, 2);
        assert_eq!(changed.len(), 2);
        assert_eq!(changed[0].text, "b");

        // Going back to earlier inputs rebuilds too (only the latest key is kept).
        let back = cache.get_or_build(1, || {
            builds += 1;
            vec![alert_item("a")]
        });
        assert_eq!(builds, 3);
        assert_eq!(back[0].text, "a");
    }

    fn unordered_key<T: Hash>(items: impl IntoIterator<Item = T>) -> u64 {
        let mut state = DefaultHasher::new();
        hash_unordered(&mut state, items);
        state.finish()
    }

    #[test]
    fn unordered_hash_ignores_order_but_not_content() {
        assert_eq!(
            unordered_key([("s1", "Run tests"), ("s2", "Edit file")]),
            unordered_key([("s2", "Edit file"), ("s1", "Run tests")])
        );
        // A changed title, an added or a removed entry all change the fingerprint.
        let base = unordered_key([("s1", "Run tests"), ("s2", "Edit file")]);
        assert_ne!(
            base,
            unordered_key([("s1", "Run tests"), ("s2", "Edit files")])
        );
        assert_ne!(
            base,
            unordered_key([("s1", "Run tests"), ("s2", "Edit file"), ("s3", "x")])
        );
        assert_ne!(base, unordered_key([("s1", "Run tests")]));
        // Duplicates are not mistaken for an empty set.
        assert_ne!(unordered_key(["a", "a"]), unordered_key::<&str>([]));
    }

    #[test]
    fn quest_digest_changes_change_the_fingerprint() {
        use crate::app::ext::quest::chat_strip::QuestPrioritySummary;
        use crate::app::ext::quest::inbox::QuestDigest;
        let digest = QuestDigest {
            project_id: "p1".into(),
            quest_id: "q1".into(),
            title: "Ship it".into(),
            status: same_ext_quest::QuestStatus::Clarifying,
            has_parent: false,
            leader_session_id: None,
            priority: QuestPrioritySummary {
                needs_completion_confirmation: false,
                open_question_count: 0,
                has_pending_plan_approval: false,
            },
            progress: None,
            stuck: 0,
            run_id: None,
            run_status: None,
            first_question: None,
            plan_revision: None,
            member_proposal: false,
        };
        let base = unordered_key([&digest]);
        assert_eq!(base, unordered_key([&digest.clone()]));

        let mut asked = digest.clone();
        asked.first_question = Some(("qq".into(), "Which DB?".into()));
        assert_ne!(base, unordered_key([&asked]));

        let mut awaiting = digest.clone();
        awaiting.status = same_ext_quest::QuestStatus::AwaitingCompletion;
        assert_ne!(base, unordered_key([&awaiting]));
    }

    #[test]
    fn cursor_moves_are_clamped() {
        assert_eq!(move_cursor(0, -1, 3), 0);
        assert_eq!(move_cursor(0, 1, 3), 1);
        assert_eq!(move_cursor(2, 1, 3), 2);
        assert_eq!(move_cursor(5, 1, 0), 0);
    }
}
