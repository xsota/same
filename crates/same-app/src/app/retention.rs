//! Retention in the app: runs the archive sweep (`same_core::retention`)
//! shortly after start and then every hour, and the Settings → Archive page
//! where the archive period is set and archived items are restored or deleted
//! manually (never deleted automatically).

use super::{
    settings_card, settings_header, settings_row, NoteKind, SameAppView, SettingsSection,
    UiAsyncMsg,
};
use crate::i18n::t;
use chrono::{Local, Utc};
use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, AppContext as _, Context, Div, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement as _, Styled, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, Theme};
use same_core::paths::simplify_path;
use same_core::worktree::{
    has_uncommitted_changes, is_same_managed_worktree, is_worktree_locked, remove_worktree,
    repo_root,
};
use same_core::{ArchivedItem, ArchivedKind, Language, RetentionReport, MAX_RETENTION_DAYS};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The first sweep waits this long so it does not slow down start-up.
const RETENTION_FIRST_SWEEP: Duration = Duration::from_secs(20);
const RETENTION_TICK: Duration = Duration::from_secs(60 * 60);

/// Choices of the day stepper; 0 turns automatic archiving off.
const RETENTION_STEPS: [u32; 9] = [0, 1, 3, 7, 14, 30, 60, 90, 180];

/// The step after (or before) `current`, also from a value set by hand in
/// the config file that is not one of the steps.
fn step_days(current: u32, up: bool) -> u32 {
    if up {
        RETENTION_STEPS
            .iter()
            .copied()
            .find(|&d| d > current)
            .unwrap_or(current)
            .min(MAX_RETENTION_DAYS)
    } else {
        RETENTION_STEPS
            .iter()
            .rev()
            .copied()
            .find(|&d| d < current)
            .unwrap_or(0)
    }
}

fn days_label(days: u32, lang: Language) -> String {
    if days == 0 {
        t(lang, "しない", "Off").to_string()
    } else {
        match lang {
            Language::Ja => format!("{days} 日"),
            Language::En if days == 1 => "1 day".to_string(),
            Language::En => format!("{days} days"),
        }
    }
}

/// Returns true if `candidate` is equal to or located inside `wt_root`
/// (comparing canonicalized path components when possible).
fn worktree_contains_path(wt_root: &Path, candidate: &str) -> bool {
    let wt_canon = wt_root
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(simplify_path(&wt_root.to_string_lossy())));
    let p = PathBuf::from(simplify_path(candidate));
    let p_canon = p.canonicalize().unwrap_or(p);
    p_canon.starts_with(&wt_canon)
}

/// Returns true if any registered project working directory is equal to or
/// located inside `wt_root` (so removing `wt_root` would delete that project).
fn worktree_contains_project(wt_root: &Path, project_workdirs: &[&str]) -> bool {
    project_workdirs
        .iter()
        .any(|pw| worktree_contains_path(wt_root, pw))
}

impl SameAppView {
    /// Starts the periodic sweep (first one shortly after start-up).
    pub(super) fn start_retention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(RETENTION_FIRST_SWEEP).await;
            loop {
                let alive = this.update_in(cx, |view, window, cx| view.run_retention(window, cx));
                if alive.is_err() {
                    break;
                }
                cx.background_executor().timer(RETENTION_TICK).await;
            }
        })
        .detach();
    }

    /// Sessions the sweep must not touch: the one on screen, running ones
    /// and ones waiting for the user.
    fn retention_protected(&self) -> Vec<String> {
        let mut ids: HashSet<String> = HashSet::new();
        ids.extend(self.selected_session_id.clone());
        ids.extend(self.live_drafts.keys().cloned());
        ids.extend(self.active_runs.keys().cloned());
        ids.extend(
            self.pending_permissions
                .iter()
                .map(|p| p.session_id.clone()),
        );
        ids.extend(
            self.pending_inputs
                .iter()
                .map(|p| p.request.session_id.clone()),
        );
        ids.into_iter().collect()
    }

    fn run_retention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(archive_after) = self.config.retention.archive_after() else {
            return;
        };
        let protected = self.retention_protected();
        let storage = self.storage.clone();
        let task = cx.background_spawn(async move {
            // Fail-Closed: on DB read error, treat group archiving as disabled so retention
            // never sweeps extension-owned groups while extension state is unknown.
            let include_groups = super::ext::NATIVE_UI_EXTENSIONS
                .iter()
                .any(|ext| ext.retention_archive_groups_enabled(&storage));
            storage.apply_retention(Utc::now(), Some(archive_after), &protected, include_groups)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                match result {
                    Ok(mut report) => {
                        // Revalidate against sessions that became selected,
                        // running, waiting, or pinned while the sweep ran in
                        // the background, restoring any that were just archived.
                        let now_protected: HashSet<String> =
                            view.retention_protected().into_iter().collect();
                        let mut restored_quests: HashSet<String> = HashSet::new();
                        let mut restored_standalone: HashSet<String> = HashSet::new();
                        let now = Utc::now();
                        for sid in &report.newly_archived_session_ids {
                            let sess = view.storage.get_session(sid).ok().flatten();
                            let unarchived_by_pin = sess.as_ref().is_some_and(|s| !s.archived);
                            if !now_protected.contains(sid) && !unarchived_by_pin {
                                continue;
                            }
                            match sess.and_then(|s| s.group_id) {
                                Some(qid) => {
                                    if restored_quests.insert(qid.clone()) {
                                        let restored = unarchived_by_pin
                                            || super::ext::NATIVE_UI_EXTENSIONS.iter().any(|ext| {
                                                ext.restore_archived_group(&view.storage, &qid, now)
                                                    .unwrap_or(false)
                                            });
                                        if restored {
                                            report.archived_groups =
                                                report.archived_groups.saturating_sub(1);
                                        }
                                    }
                                }
                                None => {
                                    if restored_standalone.insert(sid.clone()) {
                                        if unarchived_by_pin
                                            || view.storage.restore_session(sid, now).is_ok()
                                        {
                                            report.archived_sessions =
                                                report.archived_sessions.saturating_sub(1);
                                        }
                                    }
                                }
                            }
                        }

                        // Archived sessions do not need their agent kept alive,
                        // unless they (or their Quest) were restored above.
                        for sid in &report.newly_archived_session_ids {
                            if now_protected.contains(sid) || restored_standalone.contains(sid) {
                                continue;
                            }
                            if !restored_quests.is_empty()
                                && view
                                    .storage
                                    .get_session(sid)
                                    .ok()
                                    .flatten()
                                    .and_then(|s| s.group_id)
                                    .is_some_and(|qid| restored_quests.contains(&qid))
                            {
                                continue;
                            }
                            view.agent_manager.release_session(sid);
                        }
                        if !report.is_empty() {
                            view.after_retention_change(window, cx);
                            let msg = retention_report_text(&report, view.config.language);
                            view.note(NoteKind::Info, msg);
                        }
                    }
                    Err(e) => {
                        tracing::warn!("retention sweep failed: {e:#}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Reloads what an archive, restore or delete may have changed.
    fn after_retention_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pid) = self.selected_project_id.clone() {
            self.sessions = self.storage.list_sessions(&pid).unwrap_or_default();
            self.session_workdirs = self
                .storage
                .list_session_workdirs_for_project(&pid)
                .unwrap_or_default()
                .into_iter()
                .map(|sw| (sw.session_id.clone(), sw))
                .collect();
            let selected_gone = self
                .selected_session_id
                .as_deref()
                .is_some_and(|id| !self.sessions.iter().any(|s| s.id == id));
            if selected_gone || self.sessions.is_empty() {
                self.reload_project_state(window, cx);
            }
        }
        for ext in self.enabled_ui_extensions() {
            ext.on_retention_changed(self);
        }
        if self.is_viewing_section(SettingsSection::Archive) {
            self.reload_archived_items_async();
        }
    }

    pub(super) fn reload_archived_items(&mut self) {
        // A synchronous reload is the freshest state: drop in-flight background ones.
        self.archived_generation.bump();
        let result = self.storage.list_archived().map_err(|e| format!("{e:#}"));
        self.set_archived_items(result);
    }

    /// [`Self::reload_archived_items`] on a blocking worker
    /// (`UiAsyncMsg::ArchivedItemsLoaded`); the current list stays visible meanwhile.
    pub(super) fn reload_archived_items_async(&mut self) {
        let generation = self.archived_generation.bump();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        self.rt.spawn_blocking(move || {
            let result = storage.list_archived().map_err(|e| format!("{e:#}"));
            let _ = tx.send(UiAsyncMsg::ArchivedItemsLoaded { generation, result });
        });
    }

    /// Applies a background load if it is still the latest one. Returns whether
    /// anything changed.
    pub(super) fn apply_archived_items(
        &mut self,
        generation: u64,
        result: Result<Vec<ArchivedItem>, String>,
    ) -> bool {
        if !self.archived_generation.is_current(generation) {
            return false;
        }
        self.set_archived_items(result);
        true
    }

    fn set_archived_items(&mut self, result: Result<Vec<ArchivedItem>, String>) {
        let groups_enabled = self
            .enabled_ui_extensions()
            .iter()
            .any(|ext| ext.archived_group_label(self.config.language).is_some());
        match result {
            Ok(items) => {
                self.archived_items = items
                    .into_iter()
                    .filter(|item| groups_enabled || item.kind != ArchivedKind::Group)
                    .collect();
            }
            Err(e) => self.note(NoteKind::Error, e),
        }
    }

    fn restore_archived(
        &mut self,
        item: &ArchivedItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = match item.kind {
            ArchivedKind::Session => self.storage.restore_session(&item.id, Utc::now()),
            ArchivedKind::Group => {
                let mut restored = Ok(());
                for ext in super::ext::NATIVE_UI_EXTENSIONS {
                    match ext.restore_archived_group(&self.storage, &item.id, Utc::now()) {
                        Ok(true) => break,
                        Ok(false) => {}
                        Err(e) => {
                            restored = Err(e);
                            break;
                        }
                    }
                }
                restored
            }
        };
        if let Err(e) = result {
            self.note(NoteKind::Error, format!("{e:#}"));
            return;
        }
        self.after_retention_change(window, cx);
        self.reload_archived_items();
    }

    /// Removes git worktrees owned exclusively by `item` (refusing if any has
    /// uncommitted changes) and returns how many were removed on disk.
    fn remove_archived_worktrees(&mut self, item: &ArchivedItem) -> Result<usize, ()> {
        let lang = self.config.language;
        let worktrees = match self.storage.archived_worktrees(item.kind, &item.id) {
            Ok(w) => w,
            Err(e) => {
                self.note(NoteKind::Error, format!("{e:#}"));
                return Err(());
            }
        };
        if worktrees.is_empty() {
            return Ok(0);
        }

        let Some(project) = self.storage.get_project(&item.project_id).ok().flatten() else {
            return Ok(0);
        };
        let repo = PathBuf::from(&project.workdir);
        let main_repo_root = repo_root(&repo).map(|p| simplify_path(&p.to_string_lossy()));
        let owned_sessions: HashSet<&str> =
            worktrees.iter().map(|w| w.session_id.as_str()).collect();

        let all_session_workdirs = match self.storage.list_all_session_workdirs() {
            Ok(wds) => wds,
            Err(e) => {
                self.note(NoteKind::Error, format!("{e:#}"));
                return Err(());
            }
        };
        let project_workdirs: Vec<&str> =
            self.projects.iter().map(|p| p.workdir.as_str()).collect();

        let mut root_index: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut to_remove: Vec<(PathBuf, Vec<String>)> = Vec::new();
        for wd in &worktrees {
            let wt_path = PathBuf::from(&wd.path);
            if !wt_path.exists() {
                continue;
            }
            let wt_root = repo_root(&wt_path).unwrap_or(wt_path);
            let wt_root_str = simplify_path(&wt_root.to_string_lossy());
            if let Some(&idx) = root_index.get(&wt_root_str) {
                to_remove[idx].1.push(wd.session_id.clone());
                continue;
            }
            // Only remove worktrees created by SAME; user-created worktrees
            // that were merely attached to a session are preserved.
            if !is_same_managed_worktree(&repo, &wt_root) {
                continue;
            }
            // Never remove the main repository or any worktree that is (or
            // contains) a registered project root.
            if main_repo_root.as_deref() == Some(wt_root_str.as_str()) {
                continue;
            }
            if worktree_contains_project(&wt_root, &project_workdirs) {
                continue;
            }
            // Keep the worktree if any other session outside this item is bound
            // to the worktree root or any directory inside it.
            let used_elsewhere = all_session_workdirs.iter().any(|(sid, path)| {
                !owned_sessions.contains(sid.as_str()) && worktree_contains_path(&wt_root, path)
            });
            if used_elsewhere {
                continue;
            }
            root_index.insert(wt_root_str, to_remove.len());
            to_remove.push((wt_root, vec![wd.session_id.clone()]));
        }

        // Pre-flight check: never remove any worktree if one of them has
        // uncommitted changes or is Git-locked.
        for (wt_root, _) in &to_remove {
            match is_worktree_locked(wt_root) {
                Ok(true) => {
                    self.note(
                        NoteKind::Warning,
                        match lang {
                            Language::Ja => format!(
                                "Worktree がロックされているため削除を中止しました: {}",
                                wt_root.display()
                            ),
                            Language::En => format!(
                                "Worktree is locked; deletion aborted: {}",
                                wt_root.display()
                            ),
                        },
                    );
                    return Err(());
                }
                Ok(false) => {}
                Err(e) => {
                    self.note(NoteKind::Error, format!("{e:#}"));
                    return Err(());
                }
            }
            match has_uncommitted_changes(wt_root) {
                Ok(true) => {
                    self.note(
                        NoteKind::Warning,
                        match lang {
                            Language::Ja => format!(
                                "未コミットの変更があるため削除を中止しました: {}",
                                wt_root.display()
                            ),
                            Language::En => format!(
                                "Worktree has uncommitted changes; deletion aborted: {}",
                                wt_root.display()
                            ),
                        },
                    );
                    return Err(());
                }
                Ok(false) => {}
                Err(e) => {
                    self.note(NoteKind::Error, format!("{e:#}"));
                    return Err(());
                }
            }
        }

        let mut removed = 0usize;
        for (wt_root, sids) in &to_remove {
            if let Err(e) = remove_worktree(&repo, wt_root, false) {
                let msg = if removed > 0 {
                    match lang {
                        Language::Ja => format!(
                            "Worktree を {removed} 件削除しましたが、残りの削除に失敗しました: {e:#}"
                        ),
                        Language::En => format!(
                            "Removed {removed} worktree(s), but failed to remove another: {e:#}"
                        ),
                    }
                } else {
                    format!("{e:#}")
                };
                self.note(NoteKind::Error, msg);
                return Err(());
            }
            removed += 1;
            for sid in sids {
                let _ = self.storage.delete_session_workdir(sid);
                self.agent_manager.release_session(sid);
            }
        }

        Ok(removed)
    }

    fn delete_archived(
        &mut self,
        item: &ArchivedItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        match self.storage.is_archived(item.kind, &item.id) {
            Ok(true) => {}
            Ok(false) => {
                self.note(
                    NoteKind::Info,
                    t(
                        lang,
                        "この項目はすでに復元または削除されています",
                        "This item has already been restored or deleted",
                    ),
                );
                self.after_retention_change(window, cx);
                self.reload_archived_items();
                return;
            }
            Err(e) => {
                self.note(NoteKind::Error, format!("{e:#}"));
                return;
            }
        }
        let Ok(removed_worktrees) = self.remove_archived_worktrees(item) else {
            return;
        };
        // "No project" folders go with the item, once its rows are gone.
        let scratch_root = self.scratch_root_of_project(&item.project_id);
        let group_session_ids: Vec<String> = match (&scratch_root, item.kind) {
            (Some(_), ArchivedKind::Group) => self
                .storage
                .list_group_session_ids(&item.id)
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let recorded_workdir = match (&scratch_root, item.kind) {
            (Some(_), ArchivedKind::Session) => self
                .storage
                .get_session_workdir(&item.id)
                .ok()
                .flatten()
                .map(|w| w.path),
            _ => None,
        };
        let result = match item.kind {
            ArchivedKind::Session => {
                self.agent_manager.release_session(&item.id);
                self.storage.delete_archived_session(&item.id)
            }
            ArchivedKind::Group => {
                let mut deleted = Ok(false);
                for ext in super::ext::NATIVE_UI_EXTENSIONS {
                    match ext.delete_archived_group(&self.storage, &item.id) {
                        Ok(true) => {
                            deleted = Ok(true);
                            break;
                        }
                        Ok(false) => {}
                        Err(e) => {
                            deleted = Err(e);
                            break;
                        }
                    }
                }
                deleted
            }
        };
        match result {
            Ok(true) => {
                if let Some(root) = scratch_root.as_deref() {
                    match item.kind {
                        ArchivedKind::Session => self.remove_scratch_dirs_of_deleted_session(
                            root,
                            &item.id,
                            recorded_workdir.as_deref(),
                        ),
                        ArchivedKind::Group => {
                            for sid in &group_session_ids {
                                self.remove_scratch_session_dir(root, sid);
                            }
                            self.remove_scratch_quest_dir_if_unused(root, &item.id);
                        }
                    }
                }
                if removed_worktrees > 0 {
                    self.note(
                        NoteKind::Success,
                        match lang {
                            Language::Ja => {
                                format!(
                                    "アーカイブと Worktree（{removed_worktrees} 件）を削除しました"
                                )
                            }
                            Language::En if removed_worktrees == 1 => {
                                "Deleted archived item and its worktree".to_string()
                            }
                            Language::En => {
                                format!("Deleted archived item and {removed_worktrees} worktrees")
                            }
                        },
                    );
                }
            }
            Ok(false) => {
                self.note(
                    NoteKind::Info,
                    t(
                        lang,
                        "この項目はすでに復元または削除されています",
                        "This item has already been restored or deleted",
                    ),
                );
            }
            Err(e) => {
                self.note(NoteKind::Error, format!("{e:#}"));
                return;
            }
        }
        self.after_retention_change(window, cx);
        self.reload_archived_items();
    }

    pub(super) fn toggle_session_pinned(&mut self, session_id: &str) {
        let Some(s) = self.sessions.iter_mut().find(|s| s.id == session_id) else {
            return;
        };
        let pinned = !s.pinned;
        match self.storage.set_session_pinned(session_id, pinned) {
            Ok(()) => s.pinned = pinned,
            Err(e) => self.note(NoteKind::Error, format!("{e:#}")),
        }
    }

    /// ★ when pinned (kept from archiving), ☆ on row hover otherwise.
    pub(super) fn pin_button(
        &self,
        id: String,
        pinned: bool,
        theme: &Theme,
        on_toggle: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.config.language;
        div()
            .id(SharedString::from(id))
            .flex_shrink_0()
            .px_1()
            .rounded(px(4.0))
            .text_xs()
            .cursor_pointer()
            .when(pinned, |d| d.text_color(theme.foreground).child("★"))
            .when(!pinned, |d| {
                d.text_color(theme.muted_foreground)
                    .opacity(0.0)
                    .group_hover("row", |s| s.opacity(1.0))
                    .child("☆")
            })
            .hover(|s| s.bg(theme.list_hover).text_color(theme.foreground))
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(if pinned {
                    t(lang, "ピン留めを外す", "Unpin")
                } else {
                    t(
                        lang,
                        "ピン留め（自動アーカイブしない）",
                        "Pin (never archived automatically)",
                    )
                })
                .build(window, cx)
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                on_toggle(this, window, cx);
                cx.notify();
            }))
            .into_any_element()
    }

    fn archive_after_stepper(&self, cx: &mut Context<Self>) -> Div {
        let lang = self.config.language;
        let days = self.config.retention.archive_after_days;
        let set = move |this: &mut Self, up: bool| {
            this.config.retention.archive_after_days =
                step_days(this.config.retention.archive_after_days, up);
            this.save_config();
        };
        div()
            .h_flex()
            .items_center()
            .gap_1()
            .child(
                Button::new("retention-archive-dec")
                    .small()
                    .ghost()
                    .disabled(days == 0)
                    .label("−")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        set(this, false);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .min_w(px(56.0))
                    .text_center()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(days_label(days, lang)),
            )
            .child(
                Button::new("retention-archive-inc")
                    .small()
                    .ghost()
                    .disabled(days >= *RETENTION_STEPS.last().unwrap())
                    .label("+")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        set(this, true);
                        cx.notify();
                    })),
            )
    }

    /// Settings → Archive.
    pub(super) fn render_archive_settings(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let lang = self.config.language;

        let list: AnyElement = if self.archived_items.is_empty() {
            div()
                .px_4()
                .py_3()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(t(
                    lang,
                    "アーカイブされた項目はありません",
                    "Nothing is archived",
                ))
                .into_any_element()
        } else {
            div()
                .v_flex()
                .children(
                    self.archived_items
                        .iter()
                        .enumerate()
                        .map(|(i, item)| self.render_archived_row(i, item, &theme, cx)),
                )
                .into_any_element()
        };

        div()
            .v_flex()
            .gap_4()
            .child(settings_header(
                SettingsSection::Archive.title(lang),
                t(
                    lang,
                    "使われなくなったセッションとクリア済みのクエストを自動でアーカイブします。自動削除は行わず、ここから手動で戻すか削除できます。ピン留め（★）・実行中・入力待ち・未完了のクエストは対象外です",
                    "Automatically archives idle sessions and cleared Quests. Nothing is deleted automatically — restore or delete items manually here. Pinned (★), running or waiting items, and unfinished Quests are never touched",
                ),
                &theme,
                None,
            ))
            .child(settings_card(&theme).child(settings_row(
                t(lang, "自動アーカイブ", "Archive after"),
                t(
                    lang,
                    "この日数操作のないセッションと、クリア後この日数経ったクエストを一覧から隠します（あとで戻せます）",
                    "Hides sessions idle this long, and Quests this long after they were cleared (restorable)",
                ),
                self.archive_after_stepper(cx),
                false,
                &theme,
            )))
            .child(
                div()
                    .v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!(
                                "{} ({})",
                                t(lang, "アーカイブ済み", "Archived"),
                                self.archived_items.len()
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(t(
                                lang,
                                "削除すると会話・ツール出力・専用の Worktree（未コミット変更がない場合）が削除されます。プロジェクトメモリーは残ります",
                                "Deleting removes conversations, tool output, and dedicated worktrees (if clean). Project memory is kept",
                            )),
                    ),
            )
            .child(settings_card(&theme).child(list))
    }

    fn render_archived_row(
        &self,
        index: usize,
        item: &ArchivedItem,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.config.language;
        let kind = match item.kind {
            ArchivedKind::Session => t(lang, "セッション", "Session"),
            ArchivedKind::Group => self
                .enabled_ui_extensions()
                .into_iter()
                .find_map(|ext| ext.archived_group_label(lang))
                .unwrap_or_else(|| t(lang, "グループ", "Group")),
        };
        let title = if item.title == super::DEFAULT_SESSION_TITLE {
            t(lang, "新しいセッション", "New Session").to_string()
        } else {
            item.title.clone()
        };
        let archived_on = item.archived_at.with_timezone(&Local).format("%Y-%m-%d");
        let project_name = if item.project_scratch {
            t(lang, "プロジェクトなし", "No project").to_string()
        } else {
            item.project_name.clone()
        };
        let meta = if item.has_worktree {
            format!(
                "{project_name} · {archived_on} · {}",
                t(
                    lang,
                    "削除時に Worktree も削除",
                    "Deleting also removes worktree"
                )
            )
        } else {
            format!("{project_name} · {archived_on}")
        };
        let restore_item = item.clone();
        let delete_item = item.clone();
        let key = match item.kind {
            ArchivedKind::Session => format!("archived-sess:{}", item.id),
            ArchivedKind::Group => format!("archived-quest:{}", item.id),
        };
        let armed = self.confirm_delete.as_deref() == Some(key.as_str());

        div()
            .id(SharedString::from(format!("archived-row-{index}")))
            .group("row")
            .h_flex()
            .items_center()
            .gap_3()
            .px_4()
            .py_2()
            .when(index > 0, |d| d.border_t_1().border_color(theme.border))
            .child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .rounded(px(4.0))
                    .text_xs()
                    .bg(theme.secondary)
                    .text_color(theme.muted_foreground)
                    .child(kind),
            )
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().truncate().child(title))
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(theme.muted_foreground)
                            .child(meta),
                    ),
            )
            .child(
                Button::new(SharedString::from(format!("restore-archived-{index}")))
                    .xsmall()
                    .ghost()
                    .label(t(lang, "戻す", "Restore"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.restore_archived(&restore_item, window, cx);
                        cx.notify();
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("delete-archived-{index}")))
                    .xsmall()
                    .map(|b| if armed { b.danger() } else { b.ghost() })
                    .label(if armed {
                        t(lang, "本当に削除?", "Delete?")
                    } else {
                        t(lang, "削除", "Delete")
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.confirm_or_arm_delete(key.clone(), cx) {
                            this.delete_archived(&delete_item, window, cx);
                        }
                        cx.notify();
                    })),
            )
            .into_any_element()
    }
}

fn retention_report_text(r: &RetentionReport, lang: Language) -> String {
    let body = match (r.archived_sessions, r.archived_groups) {
        (s, 0) => match lang {
            Language::Ja => format!("{s} 件のセッションをアーカイブしました"),
            Language::En if s == 1 => "Archived 1 session".to_string(),
            Language::En => format!("Archived {s} sessions"),
        },
        (0, q) => match lang {
            Language::Ja => format!("{q} 件のクエストをアーカイブしました"),
            Language::En if q == 1 => "Archived 1 Quest".to_string(),
            Language::En => format!("Archived {q} Quests"),
        },
        (s, q) => match lang {
            Language::Ja => {
                format!("{s} 件のセッションと {q} 件のクエストをアーカイブしました")
            }
            Language::En => format!("Archived {s} sessions and {q} Quests"),
        },
    };
    let hint = t(lang, "（設定 → アーカイブ）", " (Settings → Archive)");
    format!("{body}{hint}")
}

#[cfg(test)]
mod tests {
    use super::{step_days, worktree_contains_project};
    use std::path::Path;

    #[test]
    fn steps_walk_the_list_and_snap_custom_values() {
        assert_eq!(step_days(14, true), 30);
        assert_eq!(step_days(14, false), 7);
        assert_eq!(step_days(0, false), 0);
        assert_eq!(step_days(180, true), 180);
        // 10 days set by hand in the config file.
        assert_eq!(step_days(10, true), 14);
        assert_eq!(step_days(10, false), 7);
    }

    #[test]
    fn worktree_contains_project_detects_exact_and_nested_projects() {
        let wt = Path::new("/repo/.worktrees/feature-1");
        assert!(worktree_contains_project(
            wt,
            &["/repo/.worktrees/feature-1"]
        ));
        assert!(worktree_contains_project(
            wt,
            &["/repo/.worktrees/feature-1/packages/app"]
        ));
        // Sibling with shared string prefix must not match.
        assert!(!worktree_contains_project(
            wt,
            &["/repo/.worktrees/feature-10"]
        ));
        // Parent repo containing the worktree must not block removing the worktree.
        assert!(!worktree_contains_project(wt, &["/repo"]));
    }
}
