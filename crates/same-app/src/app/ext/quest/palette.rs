//! `same.quest` command-palette entries (`PaletteCommand::Extension`).
//!
//! Quest run control reuses [`primary_action_for`] and the same disabled rules as the
//! header primary button. "完了確認" only opens the Quest Clear confirmation view and
//! "計画を確認" only opens the plan review, so approval gates stay with the user: there is
//! no approve / reject [`QuestCommand`].

use super::board::QuestBoardTab;
use super::chat_strip::{primary_action_for, QuestPrimaryAction};
use crate::app::command_palette::{PaletteCommand, PaletteEntry};
use crate::app::ext::ExtCommandId;
use crate::app::*;
use same_ext_quest::QUEST_EXTENSION_ID;

/// Every palette command of `same.quest`. Navigation and run control only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum QuestCommand {
    OpenBoard,
    BackToChat,
    BoardTab(QuestBoardTab),
    Primary(QuestPrimaryAction),
    /// Opens the plan review (approval happens there, by the user).
    ReviewPlan,
}

const PRIMARY_ACTIONS: [QuestPrimaryAction; 5] = [
    QuestPrimaryAction::Start,
    QuestPrimaryAction::Pause,
    QuestPrimaryAction::Pausing,
    QuestPrimaryAction::Resume,
    QuestPrimaryAction::ReviewClear,
];

impl QuestCommand {
    pub(in crate::app) fn id(self) -> ExtCommandId {
        let code = match self {
            Self::OpenBoard => 1,
            Self::BackToChat => 2,
            Self::ReviewPlan => 3,
            Self::BoardTab(tab) => {
                0x100
                    + QuestBoardTab::ALL
                        .iter()
                        .position(|t| *t == tab)
                        .unwrap_or(0) as u16
            }
            Self::Primary(action) => {
                0x200
                    + PRIMARY_ACTIONS
                        .iter()
                        .position(|a| *a == action)
                        .unwrap_or(0) as u16
            }
        };
        ExtCommandId {
            extension_id: QUEST_EXTENSION_ID,
            code,
        }
    }

    pub(in crate::app) fn from_id(id: ExtCommandId) -> Option<Self> {
        if id.extension_id != QUEST_EXTENSION_ID {
            return None;
        }
        match id.code {
            1 => Some(Self::OpenBoard),
            2 => Some(Self::BackToChat),
            3 => Some(Self::ReviewPlan),
            c @ 0x100..=0x1ff => QuestBoardTab::ALL
                .get(usize::from(c - 0x100))
                .map(|t| Self::BoardTab(*t)),
            c @ 0x200..=0x2ff => PRIMARY_ACTIONS
                .get(usize::from(c - 0x200))
                .map(|a| Self::Primary(*a)),
            _ => None,
        }
    }
}

/// What the Quest palette entries need to know about the app (plain data, testable).
#[derive(Debug, Clone, Default)]
pub(in crate::app) struct QuestPaletteContext {
    pub on_board: bool,
    /// Title of the Quest run-control commands target.
    pub quest_title: Option<String>,
    pub primary: Option<QuestPrimaryAction>,
    /// A session of the target Quest is running (Start / Review Clear are disabled then).
    pub quest_busy: bool,
    pub plan_pending: bool,
}

/// Quest palette entries in display order (the shell inserts them after "Open inbox").
pub(in crate::app) fn quest_palette_entries(
    ctx: &QuestPaletteContext,
    lang: Language,
) -> Vec<PaletteEntry> {
    let mut out = Vec::new();
    let mut push = |command: QuestCommand, label: String, hint: String, enabled: bool| {
        out.push(PaletteEntry {
            command: PaletteCommand::Extension(command.id()),
            label,
            hint,
            enabled,
        })
    };
    if ctx.on_board {
        push(
            QuestCommand::BackToChat,
            t(lang, "チャットへ戻る", "Back to chat").into(),
            "Esc".into(),
            true,
        );
    } else {
        push(
            QuestCommand::OpenBoard,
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
            QuestPrimaryAction::ReviewClear => t(lang, "完了確認を開く…", "Review Quest Clear…"),
            other => other.label(lang),
        };
        push(
            QuestCommand::Primary(action),
            format!("{}: {label}", t(lang, "クエスト", "Quest")),
            quest.clone(),
            enabled,
        );
    }
    if ctx.plan_pending {
        push(
            QuestCommand::ReviewPlan,
            t(lang, "計画を確認して承認…", "Review & approve plan…").into(),
            quest.clone(),
            true,
        );
    }
    for tab in QuestBoardTab::ALL {
        push(
            QuestCommand::BoardTab(tab),
            format!("{}: {}", t(lang, "ボード", "Board"), tab.label(lang)),
            String::new(),
            true,
        );
    }
    out
}

impl SameAppView {
    /// The Quest run-control commands target: the Board's Quest on the Board, otherwise the
    /// chat's active Quest.
    fn quest_palette_target(&self) -> (QuestPaletteContext, Option<(Quest, Option<String>)>) {
        let on_board = self.on_quest_board();
        let (quest, run) = if on_board {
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
        let ctx = QuestPaletteContext {
            on_board,
            quest_title: quest.as_ref().map(|q| q.title.clone()),
            primary: quest
                .as_ref()
                .and_then(|q| primary_action_for(q, run.as_ref())),
            quest_busy: busy,
            plan_pending,
        };
        (ctx, quest.map(|q| (q, run.map(|r| r.id))))
    }

    pub(in crate::app) fn quest_palette_entries(&self, lang: Language) -> Vec<PaletteEntry> {
        quest_palette_entries(&self.quest_palette_target().0, lang)
    }

    pub(in crate::app) fn run_quest_palette_command(
        &mut self,
        command: ExtCommandId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_quest_enabled() {
            return;
        }
        let Some(command) = QuestCommand::from_id(command) else {
            return;
        };
        let (_, target) = self.quest_palette_target();
        match command {
            QuestCommand::OpenBoard => {
                let qid = self
                    .current_session()
                    .and_then(|s| s.group_id.clone())
                    .or_else(|| self.selected_quest_filter.clone());
                self.open_quest_board(qid, None);
            }
            QuestCommand::BackToChat => self.close_main_view(window, cx),
            QuestCommand::BoardTab(tab) => {
                if self.on_quest_board() {
                    self.quest_board_ui.active_tab = tab;
                    self.quest_board_ui.overlay = super::board::QuestBoardOverlay::None;
                } else {
                    let qid = self
                        .current_session()
                        .and_then(|s| s.group_id.clone())
                        .or_else(|| self.selected_quest_filter.clone());
                    self.open_quest_board(qid, Some(tab));
                }
            }
            QuestCommand::Primary(action) => {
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
                if self.on_quest_board() {
                    self.refresh_quest_board_state();
                }
            }
            QuestCommand::ReviewPlan => {
                if let Some((quest, _)) = target {
                    self.open_quest_board_in(&quest.project_id, &quest.id);
                    self.open_plan_review(&quest.id);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::command_palette::{filter_palette, palette_entries, PaletteContext};

    fn cmd(c: QuestCommand) -> PaletteCommand {
        PaletteCommand::Extension(c.id())
    }

    #[test]
    fn command_ids_round_trip_and_reject_other_extensions() {
        let mut all = vec![
            QuestCommand::OpenBoard,
            QuestCommand::BackToChat,
            QuestCommand::ReviewPlan,
        ];
        all.extend(QuestBoardTab::ALL.map(QuestCommand::BoardTab));
        all.extend(PRIMARY_ACTIONS.map(QuestCommand::Primary));
        for c in &all {
            assert_eq!(QuestCommand::from_id(c.id()), Some(*c));
        }
        let mut codes: Vec<u16> = all.iter().map(|c| c.id().code).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), all.len());
        let foreign = ExtCommandId {
            extension_id: "dev.example.sample",
            code: QuestCommand::OpenBoard.id().code,
        };
        assert_eq!(QuestCommand::from_id(foreign), None);
        assert_eq!(
            QuestCommand::from_id(ExtCommandId {
                extension_id: QUEST_EXTENSION_ID,
                code: 0xffff,
            }),
            None
        );
    }

    #[test]
    fn palette_offers_board_tabs_inbox_and_run_control() {
        let ctx = QuestPaletteContext {
            on_board: false,
            quest_title: Some("Q".into()),
            primary: Some(QuestPrimaryAction::Start),
            quest_busy: false,
            plan_pending: true,
        };
        let entries = palette_entries(
            &PaletteContext { inbox_count: 2 },
            quest_palette_entries(&ctx, Language::En),
            Language::En,
        );
        let has = |c: PaletteCommand| entries.iter().any(|e| e.command == c);
        assert!(has(PaletteCommand::OpenInbox));
        assert!(has(cmd(QuestCommand::OpenBoard)));
        assert!(!has(cmd(QuestCommand::BackToChat)));
        assert!(has(cmd(QuestCommand::ReviewPlan)));
        assert!(has(cmd(QuestCommand::Primary(QuestPrimaryAction::Start))));
        for tab in QuestBoardTab::ALL {
            assert!(has(cmd(QuestCommand::BoardTab(tab))));
        }
        // Inbox first, then the Quest commands, then the shell's commands.
        assert_eq!(entries[0].command, PaletteCommand::OpenInbox);
        assert_eq!(entries[1].command, cmd(QuestCommand::OpenBoard));
        let new_session = entries
            .iter()
            .position(|e| e.command == PaletteCommand::NewSession)
            .unwrap();
        assert!(entries[..new_session]
            .iter()
            .any(|e| e.command == cmd(QuestCommand::BoardTab(QuestBoardTab::ALL[4]))));
    }

    #[test]
    fn palette_run_control_follows_busy_rules() {
        let mut ctx = QuestPaletteContext {
            on_board: true,
            quest_title: Some("Q".into()),
            primary: Some(QuestPrimaryAction::ReviewClear),
            quest_busy: true,
            ..Default::default()
        };
        let find = |entries: &[PaletteEntry], c| {
            entries.iter().find(|e| e.command == c).map(|e| e.enabled)
        };
        let e = quest_palette_entries(&ctx, Language::Ja);
        assert_eq!(
            find(
                &e,
                cmd(QuestCommand::Primary(QuestPrimaryAction::ReviewClear))
            ),
            Some(false)
        );
        assert!(e.iter().any(|x| x.command == cmd(QuestCommand::BackToChat)));
        ctx.primary = Some(QuestPrimaryAction::Pausing);
        let e = quest_palette_entries(&ctx, Language::Ja);
        assert_eq!(
            find(&e, cmd(QuestCommand::Primary(QuestPrimaryAction::Pausing))),
            Some(false)
        );
        ctx.primary = Some(QuestPrimaryAction::Pause);
        let e = quest_palette_entries(&ctx, Language::Ja);
        assert_eq!(
            find(&e, cmd(QuestCommand::Primary(QuestPrimaryAction::Pause))),
            Some(true)
        );
    }

    #[test]
    fn palette_filter_matches_all_terms_case_insensitively() {
        let entries = palette_entries(
            &PaletteContext::default(),
            quest_palette_entries(&QuestPaletteContext::default(), Language::En),
            Language::En,
        );
        let out = filter_palette(entries.clone(), "board TIME");
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].command,
            cmd(QuestCommand::BoardTab(QuestBoardTab::Timeline))
        );
        assert_eq!(filter_palette(entries.clone(), "  ").len(), entries.len());
        assert!(filter_palette(entries, "zzz-nothing").is_empty());
    }
}
