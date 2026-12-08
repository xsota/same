//! ⌘K / Ctrl+K command palette: a root-level overlay (works from Chat, Quest Board and
//! Settings) over a pure, filterable command list.
//!
//! Quest run control reuses [`primary_action_for`] and the same disabled rules as the
//! header primary button. "完了確認" only opens the Quest Clear confirmation view and
//! "計画を確認" only opens the plan review, so approval gates stay with the user.

use super::quest::{primary_action_for, QuestPrimaryAction};
use super::quest_board::QuestBoardTab;
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PaletteCommand {
    OpenBoard,
    BackToChat,
    BoardTab(QuestBoardTab),
    OpenInbox,
    QuestPrimary(QuestPrimaryAction),
    ReviewPlan,
    NewSession,
    ToggleSidebar,
    ToggleRightPane,
    OpenSettings(SettingsSection),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PaletteEntry {
    pub command: PaletteCommand,
    pub label: String,
    pub hint: String,
    pub enabled: bool,
}

/// What the palette needs to know about the app (plain data, testable).
#[derive(Debug, Clone)]
pub(super) struct PaletteContext {
    pub quest_enabled: bool,
    pub on_board: bool,
    /// Title of the Quest run-control commands target.
    pub quest_title: Option<String>,
    pub primary: Option<QuestPrimaryAction>,
    /// A session of the target Quest is running (Start / Review Clear are disabled then).
    pub quest_busy: bool,
    pub plan_pending: bool,
    pub inbox_count: usize,
}

impl Default for PaletteContext {
    fn default() -> Self {
        Self {
            quest_enabled: true,
            on_board: false,
            quest_title: None,
            primary: None,
            quest_busy: false,
            plan_pending: false,
            inbox_count: 0,
        }
    }
}

/// Every command available in `ctx`, in display order.
pub(super) fn palette_entries(ctx: &PaletteContext, lang: Language) -> Vec<PaletteEntry> {
    let mut out = Vec::new();
    let mut push = |command, label: String, hint: String, enabled: bool| {
        out.push(PaletteEntry {
            command,
            label,
            hint,
            enabled,
        })
    };
    push(
        PaletteCommand::OpenInbox,
        t(lang, "要対応インボックスを開く", "Open needs-action inbox").into(),
        match lang {
            Language::Ja => format!("{} 件", ctx.inbox_count),
            Language::En => format!("{} items", ctx.inbox_count),
        },
        true,
    );
    if ctx.quest_enabled {
        if ctx.on_board {
            push(
                PaletteCommand::BackToChat,
                t(lang, "チャットへ戻る", "Back to chat").into(),
                "Esc".into(),
                true,
            );
        } else {
            push(
                PaletteCommand::OpenBoard,
                t(lang, "クエストボードを開く", "Open Quest Board").into(),
                String::new(),
                true,
            );
        }
        let quest = ctx.quest_title.clone().unwrap_or_default();
        if let Some(action) = ctx.primary {
            let enabled = match action {
                QuestPrimaryAction::Start | QuestPrimaryAction::ReviewClear => !ctx.quest_busy,
                QuestPrimaryAction::Pausing => false,
                QuestPrimaryAction::Pause | QuestPrimaryAction::Resume => true,
            };
            let label = match action {
                QuestPrimaryAction::ReviewClear => {
                    t(lang, "完了確認を開く…", "Review Quest Clear…")
                }
                other => other.label(lang),
            };
            push(
                PaletteCommand::QuestPrimary(action),
                format!("{}: {label}", t(lang, "クエスト", "Quest")),
                quest.clone(),
                enabled,
            );
        }
        if ctx.plan_pending {
            push(
                PaletteCommand::ReviewPlan,
                t(lang, "計画を確認して承認…", "Review & approve plan…").into(),
                quest.clone(),
                true,
            );
        }
        for tab in QuestBoardTab::ALL {
            push(
                PaletteCommand::BoardTab(tab),
                format!("{}: {}", t(lang, "ボード", "Board"), tab.label(lang)),
                String::new(),
                true,
            );
        }
    }
    push(
        PaletteCommand::NewSession,
        t(lang, "新しいセッション", "New session").into(),
        "Ctrl+N".into(),
        true,
    );
    push(
        PaletteCommand::ToggleSidebar,
        t(lang, "サイドバー / レールの開閉", "Toggle sidebar / rail").into(),
        String::new(),
        true,
    );
    push(
        PaletteCommand::ToggleRightPane,
        t(lang, "右パネルの開閉", "Toggle right pane").into(),
        "Ctrl+B".into(),
        true,
    );
    for section in [
        SettingsSection::General,
        SettingsSection::Memory,
        SettingsSection::Extensions,
        SettingsSection::Usage,
        SettingsSection::Providers,
    ] {
        push(
            PaletteCommand::OpenSettings(section),
            format!("{}: {}", t(lang, "設定", "Settings"), section.title(lang)),
            String::new(),
            true,
        );
    }
    out
}

/// Case-insensitive filter: every whitespace-separated term must appear in the label or hint.
pub(super) fn filter_palette(entries: Vec<PaletteEntry>, query: &str) -> Vec<PaletteEntry> {
    let terms: Vec<String> = query.split_whitespace().map(|s| s.to_lowercase()).collect();
    if terms.is_empty() {
        return entries;
    }
    entries
        .into_iter()
        .filter(|e| {
            let hay = format!("{} {}", e.label, e.hint).to_lowercase();
            terms.iter().all(|term| hay.contains(term.as_str()))
        })
        .collect()
}

pub(super) struct CommandPaletteState {
    pub open: bool,
    pub selected: usize,
    pub input: Entity<InputState>,
    pub scroll: gpui::ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl CommandPaletteState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SameAppView>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        let _subscriptions = vec![cx.subscribe_in(
            &input,
            window,
            |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    this.command_palette.selected = 0;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.run_selected_palette_entry(window, cx);
                    cx.notify();
                }
                _ => {}
            },
        )];
        Self {
            open: false,
            selected: 0,
            input,
            scroll: gpui::ScrollHandle::new(),
            _subscriptions,
        }
    }
}

impl SameAppView {
    /// The Quest run-control commands target: the Board's Quest on the Board, otherwise the
    /// chat's active Quest.
    fn palette_context(&self, cx: &App) -> (PaletteContext, Option<(Quest, Option<String>)>) {
        let _ = cx;
        let quest_enabled = self.is_quest_enabled();
        if !quest_enabled {
            let ctx = PaletteContext {
                quest_enabled: false,
                on_board: false,
                quest_title: None,
                primary: None,
                quest_busy: false,
                plan_pending: false,
                inbox_count: global_inbox::actionable_count(&self.collect_inbox_items()),
            };
            return (ctx, None);
        }
        let (quest, run) = if self.active_view == MainView::QuestBoard {
            (
                self.quest_board_selected_quest().cloned(),
                self.quest_board_ui.latest_run.clone(),
            )
        } else {
            let qid = self.quest_ui.active_quest_id.as_deref();
            (
                qid.and_then(|id| self.quests.iter().find(|q| q.id == id).cloned()),
                self.quest_ui.latest_run.clone(),
            )
        };
        let run = run.filter(|r| quest.as_ref().is_some_and(|q| q.id == r.quest_id));
        let busy = quest
            .as_ref()
            .is_some_and(|q| self.quest_has_running_session(&q.id));
        let plan_pending = quest.as_ref().is_some_and(|q| {
            self.quest_digests
                .get(&q.id)
                .is_some_and(|d| d.priority.has_pending_plan_approval)
        });
        let ctx = PaletteContext {
            quest_enabled: true,
            on_board: self.active_view == MainView::QuestBoard,
            quest_title: quest.as_ref().map(|q| q.title.clone()),
            primary: quest
                .as_ref()
                .and_then(|q| primary_action_for(q, run.as_ref())),
            quest_busy: busy,
            plan_pending,
            inbox_count: global_inbox::actionable_count(&self.collect_inbox_items()),
        };
        (ctx, quest.map(|q| (q, run.map(|r| r.id))))
    }

    fn palette_visible_entries(&self, cx: &App) -> Vec<PaletteEntry> {
        let (ctx, _) = self.palette_context(cx);
        let query = self.command_palette.input.read(cx).value().to_string();
        filter_palette(palette_entries(&ctx, self.config.language), &query)
    }

    pub(super) fn toggle_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_palette.open {
            self.close_command_palette(window, cx);
            return;
        }
        self.global_inbox.open = false;
        self.command_palette.open = true;
        self.command_palette.selected = 0;
        let placeholder = t(
            self.config.language,
            "コマンドを検索… (↑↓ で選択 · Enter で実行)",
            "Search commands… (↑↓ select · Enter run)",
        );
        self.command_palette.input.update(cx, |s, cx| {
            s.set_placeholder(placeholder, window, cx);
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
    }

    pub(super) fn close_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.command_palette.open = false;
        window.focus(&self.focus_handle, cx);
    }

    fn run_selected_palette_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.command_palette.open {
            return;
        }
        let entries = self.palette_visible_entries(cx);
        let ix = self
            .command_palette
            .selected
            .min(entries.len().saturating_sub(1));
        if let Some(entry) = entries.get(ix).filter(|e| e.enabled) {
            let command = entry.command;
            self.run_palette_command(command, window, cx);
        }
    }

    pub(super) fn run_palette_command(
        &mut self,
        command: PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (_, target) = self.palette_context(cx);
        self.close_command_palette(window, cx);
        match command {
            PaletteCommand::OpenInbox => self.toggle_global_inbox(window, cx),
            PaletteCommand::OpenBoard => {
                if !self.is_quest_enabled() {
                    return;
                }
                let qid = self
                    .current_session()
                    .and_then(|s| s.quest_id.clone())
                    .or_else(|| self.selected_quest_filter.clone());
                self.open_quest_board(qid, None);
            }
            PaletteCommand::BackToChat => {
                if self.active_view == MainView::QuestBoard {
                    self.close_quest_board(window, cx);
                } else {
                    self.close_settings(window, cx);
                }
            }
            PaletteCommand::BoardTab(tab) => {
                if !self.is_quest_enabled() {
                    return;
                }
                if self.active_view == MainView::QuestBoard {
                    self.quest_board_ui.active_tab = tab;
                    self.quest_board_ui.overlay = quest_board::QuestBoardOverlay::None;
                } else {
                    let qid = self
                        .current_session()
                        .and_then(|s| s.quest_id.clone())
                        .or_else(|| self.selected_quest_filter.clone());
                    self.open_quest_board(qid, Some(tab));
                }
            }
            PaletteCommand::QuestPrimary(action) => {
                if !self.is_quest_enabled() {
                    return;
                }
                let Some((quest, run_id)) = target else {
                    return;
                };
                let rid = run_id.unwrap_or_default();
                match action {
                    QuestPrimaryAction::Start => self.start_quest_execution(&quest.id, cx),
                    QuestPrimaryAction::Pause => self.pause_quest_execution(&rid, cx),
                    QuestPrimaryAction::Pausing => {}
                    QuestPrimaryAction::Resume => self.resume_quest_execution(&rid, cx),
                    QuestPrimaryAction::ReviewClear => {
                        self.open_quest_board_in(&quest.project_id, &quest.id);
                        self.open_quest_clear_confirmation(&quest.id, window, cx);
                    }
                }
                if self.active_view == MainView::QuestBoard {
                    self.refresh_quest_board_state();
                }
            }
            PaletteCommand::ReviewPlan => {
                if !self.is_quest_enabled() {
                    return;
                }
                if let Some((quest, _)) = target {
                    self.open_quest_board_in(&quest.project_id, &quest.id);
                    self.open_plan_review(&quest.id);
                }
            }
            PaletteCommand::NewSession => {
                if self.active_view != MainView::Chat {
                    if self.active_view == MainView::QuestBoard {
                        self.close_quest_board(window, cx);
                    } else {
                        self.close_settings(window, cx);
                    }
                }
                self.create_new_session(window, cx);
            }
            PaletteCommand::ToggleSidebar => {
                if self.active_view == MainView::QuestBoard {
                    self.board_rail_user_expanded = Some(!self.board_rail_expanded());
                } else {
                    self.sidebar_user_expanded = Some(!self.sidebar_expanded());
                }
            }
            PaletteCommand::ToggleRightPane => self.toggle_right_pane(),
            PaletteCommand::OpenSettings(section) => self.open_settings(section),
        }
    }

    /// Ctrl+B / palette "Toggle right pane": the Quest Board's detail / Leader pane while
    /// on the Board, the chat right panel everywhere else.
    pub(super) fn toggle_right_pane(&mut self) {
        if self.active_view == MainView::QuestBoard {
            self.quest_board_ui.right_pane_open = !self.quest_board_ui.right_pane_open;
        } else {
            self.show_right_panel = !self.show_right_panel;
        }
    }

    pub(super) fn render_command_palette(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.command_palette.open {
            return None;
        }
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let entries = self.palette_visible_entries(cx);
        let selected = self
            .command_palette
            .selected
            .min(entries.len().saturating_sub(1));
        let len = entries.len();
        let rows: Vec<AnyElement> = entries
            .into_iter()
            .enumerate()
            .map(|(ix, entry)| {
                let active = ix == selected;
                let command = entry.command;
                let enabled = entry.enabled;
                div()
                    .id(("cmd-palette-row", ix))
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1p5()
                    .rounded(px(6.0))
                    .when(active, |d| d.bg(theme.list_active))
                    .when(enabled, |d| {
                        d.cursor_pointer().hover(|s| s.bg(theme.list_hover))
                    })
                    .when(!enabled, |d| d.opacity(0.5))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(entry.label),
                    )
                    .when(!entry.hint.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_shrink_1()
                                .min_w_0()
                                .max_w(px(180.0))
                                .truncate()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(entry.hint),
                        )
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if enabled {
                            this.run_palette_command(command, window, cx);
                            cx.notify();
                        }
                    }))
                    .into_any_element()
            })
            .collect();
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(gpui::black().opacity(0.25))
                .v_flex()
                .items_center()
                .pt(px(72.0))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.close_command_palette(window, cx);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .id("cmd-palette")
                        .w(self.modal_w(560.0))
                        .max_h(px(440.0))
                        .v_flex()
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .shadow_lg()
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .capture_key_down(cx.listener(
                            move |this, ev: &gpui::KeyDownEvent, window, cx| {
                                let k = &ev.keystroke;
                                let ctrl = k.modifiers.control;
                                match k.key.as_str() {
                                    "down" => {
                                        this.command_palette.selected = global_inbox::move_cursor(
                                            this.command_palette.selected,
                                            1,
                                            len,
                                        )
                                    }
                                    "n" if ctrl => {
                                        this.command_palette.selected = global_inbox::move_cursor(
                                            this.command_palette.selected,
                                            1,
                                            len,
                                        )
                                    }
                                    "up" => {
                                        this.command_palette.selected = global_inbox::move_cursor(
                                            this.command_palette.selected,
                                            -1,
                                            len,
                                        )
                                    }
                                    "p" if ctrl => {
                                        this.command_palette.selected = global_inbox::move_cursor(
                                            this.command_palette.selected,
                                            -1,
                                            len,
                                        )
                                    }
                                    "escape" => {
                                        this.escape_held = true;
                                        this.close_command_palette(window, cx);
                                    }
                                    _ => return,
                                }
                                this.command_palette
                                    .scroll
                                    .scroll_to_item(this.command_palette.selected);
                                cx.stop_propagation();
                                cx.notify();
                            },
                        ))
                        .child(
                            div()
                                .p_2()
                                .border_b_1()
                                .border_color(theme.border)
                                .child(Input::new(&self.command_palette.input).small()),
                        )
                        .child(
                            div()
                                .id("cmd-palette-list")
                                .track_scroll(&self.command_palette.scroll)
                                .v_flex()
                                .p_1()
                                .gap_0p5()
                                .overflow_y_scroll()
                                .when(rows.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .px_3()
                                            .py_3()
                                            .text_sm()
                                            .text_color(theme.muted_foreground)
                                            .child(t(
                                                lang,
                                                "一致するコマンドはありません",
                                                "No matching commands",
                                            )),
                                    )
                                })
                                .children(rows),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_offers_board_tabs_inbox_and_run_control() {
        let ctx = PaletteContext {
            quest_enabled: true,
            on_board: false,
            quest_title: Some("Q".into()),
            primary: Some(QuestPrimaryAction::Start),
            quest_busy: false,
            plan_pending: true,
            inbox_count: 2,
        };
        let entries = palette_entries(&ctx, Language::En);
        let has = |c: PaletteCommand| entries.iter().any(|e| e.command == c);
        assert!(has(PaletteCommand::OpenInbox));
        assert!(has(PaletteCommand::OpenBoard));
        assert!(!has(PaletteCommand::BackToChat));
        assert!(has(PaletteCommand::ReviewPlan));
        assert!(has(PaletteCommand::QuestPrimary(QuestPrimaryAction::Start)));
        for tab in QuestBoardTab::ALL {
            assert!(has(PaletteCommand::BoardTab(tab)));
        }
    }

    #[test]
    fn palette_run_control_follows_busy_rules() {
        let mut ctx = PaletteContext {
            on_board: true,
            quest_title: Some("Q".into()),
            primary: Some(QuestPrimaryAction::ReviewClear),
            quest_busy: true,
            ..Default::default()
        };
        let find = |entries: &[PaletteEntry], c| {
            entries.iter().find(|e| e.command == c).map(|e| e.enabled)
        };
        let e = palette_entries(&ctx, Language::Ja);
        assert_eq!(
            find(
                &e,
                PaletteCommand::QuestPrimary(QuestPrimaryAction::ReviewClear)
            ),
            Some(false)
        );
        assert!(e.iter().any(|x| x.command == PaletteCommand::BackToChat));
        ctx.primary = Some(QuestPrimaryAction::Pausing);
        let e = palette_entries(&ctx, Language::Ja);
        assert_eq!(
            find(
                &e,
                PaletteCommand::QuestPrimary(QuestPrimaryAction::Pausing)
            ),
            Some(false)
        );
        ctx.primary = Some(QuestPrimaryAction::Pause);
        let e = palette_entries(&ctx, Language::Ja);
        assert_eq!(
            find(&e, PaletteCommand::QuestPrimary(QuestPrimaryAction::Pause)),
            Some(true)
        );
    }

    #[test]
    fn palette_filter_matches_all_terms_case_insensitively() {
        let entries = palette_entries(&PaletteContext::default(), Language::En);
        let out = filter_palette(entries.clone(), "board TIME");
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].command,
            PaletteCommand::BoardTab(QuestBoardTab::Timeline)
        );
        assert_eq!(filter_palette(entries.clone(), "  ").len(), entries.len());
        assert!(filter_palette(entries, "zzz-nothing").is_empty());
    }

    #[test]
    fn palette_hides_quest_commands_when_quest_extension_disabled() {
        let ctx = PaletteContext {
            quest_enabled: false,
            on_board: true,
            quest_title: Some("Q".into()),
            primary: Some(QuestPrimaryAction::Start),
            quest_busy: false,
            plan_pending: true,
            inbox_count: 1,
        };
        let entries = palette_entries(&ctx, Language::En);
        let has = |c: PaletteCommand| entries.iter().any(|e| e.command == c);
        assert!(!has(PaletteCommand::OpenBoard));
        assert!(!has(PaletteCommand::BackToChat));
        assert!(!has(PaletteCommand::ReviewPlan));
        assert!(!has(PaletteCommand::QuestPrimary(
            QuestPrimaryAction::Start
        )));
        for tab in QuestBoardTab::ALL {
            assert!(!has(PaletteCommand::BoardTab(tab)));
        }
        assert!(has(PaletteCommand::OpenInbox));
        assert!(has(PaletteCommand::NewSession));
        assert!(has(PaletteCommand::OpenSettings(
            SettingsSection::Extensions
        )));
    }
}
