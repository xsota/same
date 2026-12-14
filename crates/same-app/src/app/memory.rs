use super::refresh::{reconcile_selection, RefreshGeneration};
use super::*;
use gpui_component::scroll::ScrollableElement;
use same_core::{
    MemoryApprovalStatus, MemoryCategory, MemoryItem, MemoryScope, MemorySearchQuery,
    MemorySourceKind, MemoryStatus,
};

/// Result of a background memory list refresh (`UiAsyncMsg::MemoryLoaded`).
pub(super) struct MemoryRefresh {
    generation: u64,
    /// Project the list and counter were read for.
    project_id: Option<String>,
    /// Pending proposal count of every known project.
    pending_by_project: HashMap<String, usize>,
    items: Vec<MemoryItem>,
    /// Details of the selection the worker reconciled against `items`.
    details: Option<MemoryDetails>,
}

/// History / superseded target of one memory item (`UiAsyncMsg::MemoryDetailsLoaded`).
pub(super) struct MemoryDetails {
    generation: u64,
    selected_id: String,
    history: Vec<MemoryItem>,
    superseded: Option<MemoryItem>,
}

/// What a memory list refresh reads, snapshotted on the UI thread.
struct MemoryListQuery {
    project_id: Option<String>,
    project_ids: Vec<String>,
    scope: MemoryScope,
    status: MemoryStatus,
    category: Option<MemoryCategory>,
    text: String,
    selected_id: Option<String>,
}

/// Pending proposal counts for `project_ids` (plus `viewing`, if missing).
fn load_pending_by_project(
    storage: &Storage,
    project_ids: &[String],
    viewing: Option<&str>,
) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = project_ids
        .iter()
        .map(|pid| {
            let n = storage
                .count_pending_memory_proposals(Some(pid))
                .unwrap_or(0);
            (pid.clone(), n)
        })
        .collect();
    if let Some(pid) = viewing {
        if !counts.contains_key(pid) {
            let n = storage
                .count_pending_memory_proposals(Some(pid))
                .unwrap_or(0);
            counts.insert(pid.to_string(), n);
        }
    }
    counts
}

fn load_memory_items(storage: &Storage, q: &MemoryListQuery) -> Vec<MemoryItem> {
    let trimmed = q.text.trim();
    if !trimmed.is_empty() {
        let (q_proj, inc_personal) = match q.scope {
            MemoryScope::Project => (q.project_id.clone(), false),
            MemoryScope::Personal => (None, true),
        };
        storage
            .search_memories(&MemorySearchQuery {
                project_id: q_proj,
                include_personal: inc_personal,
                query: trimmed.to_string(),
                category: q.category,
                status: q.status,
                limit: 100,
                match_redacted_only: false,
            })
            .map(|hits| hits.into_iter().map(|h| h.item).collect())
            .unwrap_or_default()
    } else {
        storage
            .list_memories(
                q.scope,
                q.project_id.as_deref(),
                Some(q.status),
                q.category,
                false,
                200,
            )
            .unwrap_or_default()
    }
}

fn load_memory_details(
    storage: &Storage,
    selected: &MemoryItem,
    project_id: Option<&str>,
    generation: u64,
) -> MemoryDetails {
    let allow_personal = selected.scope == MemoryScope::Personal;
    let history = storage
        .list_memory_history(&selected.id, project_id, allow_personal)
        .unwrap_or_default();
    let superseded = selected.supersedes_id.as_deref().and_then(|sup_id| {
        storage
            .get_memory_scoped(sup_id, project_id, allow_personal)
            .ok()
            .flatten()
    });
    MemoryDetails {
        generation,
        selected_id: selected.id.clone(),
        history,
        superseded,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MemoryPanelMode {
    Detail,
    Create,
    Edit,
    EditProposal,
}

pub(super) struct MemoryUiState {
    /// Independent project selector inside the Memory settings screen (not tied to Chat's active project).
    pub(super) viewing_project_id: Option<String>,
    pub(super) items: Vec<MemoryItem>,
    pub(super) pending_proposals_count: usize,
    /// Pending proposal count per project (read in the background, never during render).
    pub(super) pending_proposals_by_project: HashMap<String, usize>,
    pub(super) selected_id: Option<String>,
    pub(super) selected_history: Vec<MemoryItem>,
    pub(super) superseded_target: Option<MemoryItem>,
    /// Item that `selected_history` / `superseded_target` belong to.
    pub(super) details_for_id: Option<String>,
    /// Tags background list refreshes.
    pub(super) list_generation: RefreshGeneration,
    /// Tags background detail loads (a list refresh claims one too).
    pub(super) details_generation: RefreshGeneration,
    pub(super) scope_filter: MemoryScope,
    pub(super) status_filter: MemoryStatus,
    pub(super) category_filter: Option<MemoryCategory>,
    pub(super) search_input: Entity<InputState>,
    pub(super) last_search_query: String,
    pub(super) mode: MemoryPanelMode,

    // Consolidation state & model override input
    pub(super) consolidating: bool,
    pub(super) consolidation_request_id: u64,
    pub(super) consolidation_model_input: Entity<InputState>,

    // Create / Edit / EditProposal form
    pub(super) editing_id: Option<String>,
    pub(super) editing_revision: i64,
    pub(super) title_input: Entity<InputState>,
    pub(super) content_input: Entity<TextareaState>,
    pub(super) tags_input: Entity<InputState>,
    pub(super) source_ref_input: Entity<InputState>,
    pub(super) form_category: MemoryCategory,
    pub(super) form_pinned: bool,
    pub(super) form_error: Option<String>,
}

impl MemoryUiState {
    pub(super) fn new(
        initial_consolidation_model: Option<&str>,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search memories..."));
        let consolidation_model_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Model override (optional)");
            if let Some(m) = initial_consolidation_model {
                if !m.trim().is_empty() {
                    input.set_value(m.to_string(), window, cx);
                }
            }
            input
        });
        let title_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Short, clear title"));
        let content_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Durable knowledge, rule, decision rationale, or lesson...")
        });
        let tags_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("tag1, tag2 (optional)"));
        let source_ref_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Optional reference (URL, file path, ADR...)")
        });
        Self {
            viewing_project_id: None,
            items: Vec::new(),
            pending_proposals_count: 0,
            pending_proposals_by_project: HashMap::new(),
            selected_id: None,
            selected_history: Vec::new(),
            superseded_target: None,
            details_for_id: None,
            list_generation: RefreshGeneration::default(),
            details_generation: RefreshGeneration::default(),
            scope_filter: MemoryScope::Project,
            status_filter: MemoryStatus::Active,
            category_filter: None,
            search_input,
            last_search_query: String::new(),
            mode: MemoryPanelMode::Detail,
            consolidating: false,
            consolidation_request_id: 0,
            consolidation_model_input,
            editing_id: None,
            editing_revision: 1,
            title_input,
            content_input,
            tags_input,
            source_ref_input,
            form_category: MemoryCategory::Decision,
            form_pinned: false,
            form_error: None,
        }
    }
}

impl SameAppView {
    /// Resolves the project currently viewed in the Memory settings screen,
    /// completely independent of the sidebar's active chat project.
    pub(super) fn memory_viewing_project_id(&self) -> Option<String> {
        if let Some(ref pid) = self.memory_ui.viewing_project_id {
            if self.projects.iter().any(|p| &p.id == pid) {
                return Some(pid.clone());
            }
        }
        self.selected_project_id
            .clone()
            .or_else(|| self.default_project_id())
    }

    /// The project is the built-in "No project".
    pub(super) fn project_is_scratch(&self, project_id: &str) -> bool {
        self.project_by_id(project_id).is_some_and(|p| p.scratch)
    }

    /// The memory settings a project runs with ("No project" defaults to
    /// Project Memory off until set in Settings → Memory).
    pub(super) fn project_memory_config(&self, project_id: &str) -> same_core::ProjectMemoryConfig {
        self.config
            .memory
            .effective_project_config(project_id, self.project_is_scratch(project_id))
    }

    /// Whether Project Memory (injection, Native MCP, extraction) is on for
    /// the project. Use this rather than `MemoryConfig::is_project_enabled`.
    pub(super) fn is_project_memory_enabled(&self, project_id: &str) -> bool {
        self.project_memory_config(project_id).project_enabled
    }

    pub(super) fn refresh_memory_state_on_open(&mut self) {
        self.memory_ui.mode = MemoryPanelMode::Detail;
        self.memory_ui.form_error = None;
        let query = self.memory_ui.last_search_query.clone();
        self.refresh_memory_state_with_query(&query);
    }

    /// Opens Settings → Memory directly filtered to pending `Proposed` Project Memory items
    /// for `project_id` (used after Quest Clear / QuestExtracted consolidation).
    pub(super) fn open_project_pending_memory(&mut self, project_id: &str) {
        self.memory_ui.viewing_project_id = Some(project_id.to_string());
        self.memory_ui.scope_filter = MemoryScope::Project;
        self.memory_ui.status_filter = MemoryStatus::Proposed;
        self.memory_ui.category_filter = None;
        self.memory_ui.last_search_query.clear();
        self.open_settings(SettingsSection::Memory);
    }

    /// Refreshes the memory list and pending proposal counter without resetting
    /// an active Create/Edit/EditProposal form.
    pub(super) fn refresh_memory_list_preserving_mode(&mut self) {
        let query = self.memory_ui.last_search_query.clone();
        self.refresh_memory_state_with_query(&query);
    }

    pub(super) fn refresh_memory_state(&mut self, cx: &mut Context<Self>) {
        let query_text = self.memory_ui.search_input.read(cx).value().to_string();
        self.memory_ui.last_search_query = query_text.clone();
        self.refresh_memory_state_with_query(&query_text);
    }

    /// Reloads the memory list, the per-project proposal counters and the selected
    /// item's details on a blocking worker (`UiAsyncMsg::MemoryLoaded`). The current
    /// list stays visible until the result lands; a newer refresh wins.
    fn refresh_memory_state_with_query(&mut self, query_text: &str) {
        let project_id = self.memory_viewing_project_id();
        self.memory_ui.viewing_project_id = project_id.clone();
        let generation = self.memory_ui.list_generation.bump();
        let details_generation = self.memory_ui.details_generation.bump();
        let query = MemoryListQuery {
            project_id: project_id.clone(),
            project_ids: self.projects.iter().map(|p| p.id.clone()).collect(),
            scope: self.memory_ui.scope_filter,
            status: self.memory_ui.status_filter,
            category: self.memory_ui.category_filter,
            text: query_text.to_string(),
            selected_id: self.memory_ui.selected_id.clone(),
        };
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        self.rt.spawn_blocking(move || {
            let pending_by_project =
                load_pending_by_project(&storage, &query.project_ids, project_id.as_deref());
            let items = load_memory_items(&storage, &query);
            let details =
                reconcile_selection(query.selected_id.as_deref(), &items, |m| m.id.as_str())
                    .and_then(|id| items.iter().find(|m| m.id == id))
                    .map(|item| {
                        load_memory_details(
                            &storage,
                            item,
                            project_id.as_deref(),
                            details_generation,
                        )
                    });
            let _ = tx.send(UiAsyncMsg::MemoryLoaded(Box::new(MemoryRefresh {
                generation,
                project_id,
                pending_by_project,
                items,
                details,
            })));
        });
    }

    /// Applies a background list refresh if it is still the latest one. Returns
    /// whether anything changed.
    pub(super) fn apply_memory_refresh(&mut self, refresh: MemoryRefresh) -> bool {
        if !self
            .memory_ui
            .list_generation
            .is_current(refresh.generation)
        {
            return false;
        }
        self.memory_ui.pending_proposals_count = refresh
            .project_id
            .as_deref()
            .and_then(|pid| refresh.pending_by_project.get(pid).copied())
            .unwrap_or(0);
        self.memory_ui.pending_proposals_by_project = refresh.pending_by_project;
        self.memory_ui.items = refresh.items;
        self.memory_ui.selected_id = reconcile_selection(
            self.memory_ui.selected_id.as_deref(),
            &self.memory_ui.items,
            |m| m.id.as_str(),
        );
        match refresh.details {
            Some(details)
                if self
                    .memory_ui
                    .details_generation
                    .is_current(details.generation)
                    && self.memory_ui.selected_id.as_deref()
                        == Some(details.selected_id.as_str()) =>
            {
                self.set_memory_details(details);
            }
            // The selection moved on since the worker started (or nothing is selected).
            _ => self.refresh_selected_memory_details(),
        }
        true
    }

    /// Loads the selected item's history / superseded target on a blocking worker
    /// (`UiAsyncMsg::MemoryDetailsLoaded`). Details of a different item are cleared
    /// right away; the same item's stay visible while refreshing.
    pub(super) fn refresh_selected_memory_details(&mut self) {
        let generation = self.memory_ui.details_generation.bump();
        let Some(selected) = self
            .memory_ui
            .selected_id
            .as_deref()
            .and_then(|id| self.memory_ui.items.iter().find(|m| m.id == id))
            .cloned()
        else {
            self.clear_memory_details();
            return;
        };
        if self.memory_ui.details_for_id.as_deref() != Some(selected.id.as_str()) {
            self.clear_memory_details();
        }
        let project_id = self.memory_viewing_project_id();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        self.rt.spawn_blocking(move || {
            let details =
                load_memory_details(&storage, &selected, project_id.as_deref(), generation);
            let _ = tx.send(UiAsyncMsg::MemoryDetailsLoaded(details));
        });
    }

    /// Applies loaded details if they are the latest request and that item is still
    /// selected. Returns whether anything changed.
    pub(super) fn apply_memory_details(&mut self, details: MemoryDetails) -> bool {
        if !self
            .memory_ui
            .details_generation
            .is_current(details.generation)
            || self.memory_ui.selected_id.as_deref() != Some(details.selected_id.as_str())
        {
            return false;
        }
        self.set_memory_details(details);
        true
    }

    fn set_memory_details(&mut self, details: MemoryDetails) {
        self.memory_ui.selected_history = details.history;
        self.memory_ui.superseded_target = details.superseded;
        self.memory_ui.details_for_id = Some(details.selected_id);
    }

    fn clear_memory_details(&mut self) {
        self.memory_ui.selected_history.clear();
        self.memory_ui.superseded_target = None;
        self.memory_ui.details_for_id = None;
    }

    fn begin_create_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.memory_ui.mode = MemoryPanelMode::Create;
        self.memory_ui.editing_id = None;
        self.memory_ui.editing_revision = 1;
        self.memory_ui.form_category = self
            .memory_ui
            .category_filter
            .unwrap_or(MemoryCategory::Decision);
        self.memory_ui.form_pinned = false;
        self.memory_ui.form_error = None;
        self.memory_ui
            .title_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.memory_ui
            .content_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.memory_ui
            .tags_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.memory_ui
            .source_ref_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    fn begin_edit_memory(
        &mut self,
        item: &MemoryItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.memory_ui.mode = MemoryPanelMode::Edit;
        self.memory_ui.editing_id = Some(item.id.clone());
        self.memory_ui.editing_revision = item.revision;
        self.memory_ui.form_category = item.category;
        self.memory_ui.form_pinned = item.pinned;
        self.memory_ui.form_error = None;
        let title = item.title.clone();
        let content = item.content.clone();
        let tags = item.tags.join(", ");
        let source_ref = item.source_ref.clone().unwrap_or_default();
        self.memory_ui
            .title_input
            .update(cx, |s, cx| s.set_value(title, window, cx));
        self.memory_ui
            .content_input
            .update(cx, |s, cx| s.set_value(content, window, cx));
        self.memory_ui
            .tags_input
            .update(cx, |s, cx| s.set_value(tags, window, cx));
        self.memory_ui
            .source_ref_input
            .update(cx, |s, cx| s.set_value(source_ref, window, cx));
        cx.notify();
    }

    fn begin_edit_proposal(
        &mut self,
        item: &MemoryItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_edit_memory(item, window, cx);
        self.memory_ui.mode = MemoryPanelMode::EditProposal;
        cx.notify();
    }

    pub(super) fn resolve_consolidation_provider(
        &self,
        scope: same_core::ProviderEnvScope,
    ) -> Result<(ProviderConfig, Option<String>), String> {
        let lang = self.config.language;
        let scoped_providers = self.config.providers_for_scope(scope);
        let eligible = |p: &&ProviderConfig| {
            p.enabled && same_agent::AgentManager::provider_capabilities(p).supports_read_only
        };
        let provider = if let Some(explicit_id) = self
            .config
            .memory
            .consolidation_provider_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match scoped_providers
                .iter()
                .find(|p| eligible(p) && p.id == explicit_id)
            {
                Some(p) => p.clone(),
                None => {
                    return Err(match lang {
                        Language::Ja => format!(
                            "メモリー整理用に指定されたプロバイダ '{}' は利用できません。設定 → メモリーから整理用プロバイダを再選択してください。",
                            explicit_id
                        ),
                        Language::En => format!(
                            "Configured consolidation provider '{}' is unavailable. Please select a replacement in Settings → Memory.",
                            explicit_id
                        ),
                    });
                }
            }
        } else {
            scoped_providers
                .iter()
                .find(|p| eligible(p) && p.id == self.config.default_provider_id)
                .or_else(|| scoped_providers.iter().find(eligible))
                .cloned()
                .ok_or_else(|| {
                    t(
                        lang,
                        "メモリー整理に対応する AI プロバイダを有効にしてください。",
                        "Enable an AI provider that supports memory consolidation.",
                    )
                    .to_string()
                })?
        };
        let model = self
            .config
            .memory
            .consolidation_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        Ok((provider, model))
    }

    pub(super) fn exec_pref_for_project(&self, project_id: &str) -> (ExecPreference, PathBuf) {
        let workdir_str = self
            .projects
            .iter()
            .find(|p| p.id == project_id)
            .map(|p| p.workdir.as_str())
            .unwrap_or(".");
        let mode = self.config.exec_mode_for(workdir_str);
        let pref = match mode {
            ExecMode::Auto => ExecPreference::Auto,
            ExecMode::Host => ExecPreference::Host,
            ExecMode::Wsl => ExecPreference::Wsl,
        };
        (pref, PathBuf::from(workdir_str))
    }

    pub(super) fn start_session_consolidation(
        &mut self,
        project_id: String,
        session_id: String,
        _cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        if self.memory_ui.consolidating {
            return;
        }
        let scope = self.project_provider_scope(&project_id);
        let (provider, model) = match self.resolve_consolidation_provider(scope) {
            Ok(pair) => pair,
            Err(msg) => {
                self.note(NoteKind::Warning, msg);
                return;
            }
        };
        self.memory_ui.consolidating = true;
        self.memory_ui.consolidation_request_id =
            self.memory_ui.consolidation_request_id.wrapping_add(1);
        let request_id = self.memory_ui.consolidation_request_id;
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        let (exec, project_workdir) = self.exec_pref_for_project(&project_id);

        self.rt.spawn(async move {
            let target = same_agent::exec::resolve_target(exec, &project_workdir).await;
            let result = same_agent::consolidate_session(
                storage,
                &provider,
                model.as_deref(),
                &target,
                &project_id,
                &session_id,
                lang,
            )
            .await
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(UiAsyncMsg::MemoryConsolidationCompleted { request_id, result });
        });
    }

    pub(super) fn start_project_consolidation(
        &mut self,
        project_id: String,
        _cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        if self.memory_ui.consolidating {
            return;
        }
        let scope = self.project_provider_scope(&project_id);
        let (provider, model) = match self.resolve_consolidation_provider(scope) {
            Ok(pair) => pair,
            Err(msg) => {
                self.note(NoteKind::Warning, msg);
                return;
            }
        };
        self.memory_ui.consolidating = true;
        self.memory_ui.consolidation_request_id =
            self.memory_ui.consolidation_request_id.wrapping_add(1);
        let request_id = self.memory_ui.consolidation_request_id;
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        let (exec, project_workdir) = self.exec_pref_for_project(&project_id);

        self.rt.spawn(async move {
            let target = same_agent::exec::resolve_target(exec, &project_workdir).await;
            let result = same_agent::consolidate_project_memories(
                storage,
                &provider,
                model.as_deref(),
                &target,
                &project_id,
                lang,
            )
            .await
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(UiAsyncMsg::MemoryConsolidationCompleted { request_id, result });
        });
    }

    fn save_memory_form(&mut self, cx: &mut Context<Self>) {
        let lang = self.config.language;
        let title = self
            .memory_ui
            .title_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let content = self
            .memory_ui
            .content_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if title.is_empty() || content.is_empty() {
            self.memory_ui.form_error = Some(
                t(
                    lang,
                    "タイトルと本文を入力してください。",
                    "Title and content are required.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let tags: Vec<String> = self
            .memory_ui
            .tags_input
            .read(cx)
            .value()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let source_ref_raw = self
            .memory_ui
            .source_ref_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let source_ref = if source_ref_raw.is_empty() {
            None
        } else {
            Some(source_ref_raw)
        };
        let category = self.memory_ui.form_category;
        let pinned = self.memory_ui.form_pinned;
        let project_id = self.memory_viewing_project_id();

        match self.memory_ui.mode {
            MemoryPanelMode::Create => {
                let scope = self.memory_ui.scope_filter;
                if scope == MemoryScope::Project && project_id.is_none() {
                    self.memory_ui.form_error = Some(
                        t(
                            lang,
                            "プロジェクトを選択してから追加してください。",
                            "Select a project before adding a project memory.",
                        )
                        .to_string(),
                    );
                    cx.notify();
                    return;
                }
                let item = MemoryItem::new_user_active(
                    scope,
                    project_id.clone(),
                    category,
                    title,
                    content,
                    tags,
                    source_ref,
                    pinned,
                );
                match self.storage.insert_memory(&item) {
                    Ok(()) => {
                        self.memory_ui.selected_id = Some(item.id);
                        self.memory_ui.mode = MemoryPanelMode::Detail;
                        self.memory_ui.form_error = None;
                        self.memory_ui.status_filter = MemoryStatus::Active;
                        self.refresh_memory_state(cx);
                    }
                    Err(err) => {
                        self.memory_ui.form_error = Some(format!("{err:#}"));
                    }
                }
            }
            MemoryPanelMode::Edit => {
                let Some(target_id) = self.memory_ui.editing_id.clone() else {
                    return;
                };
                let allow_personal = self.memory_ui.scope_filter == MemoryScope::Personal;
                match self.storage.revise_memory(
                    &target_id,
                    project_id.as_deref(),
                    allow_personal,
                    self.memory_ui.editing_revision,
                    category,
                    title,
                    content,
                    tags,
                    source_ref,
                    pinned,
                ) {
                    Ok(revised) => {
                        self.memory_ui.selected_id = Some(revised.id);
                        self.memory_ui.mode = MemoryPanelMode::Detail;
                        self.memory_ui.form_error = None;
                        self.refresh_memory_state(cx);
                    }
                    Err(err) => {
                        self.memory_ui.form_error = Some(format!("{err:#}"));
                    }
                }
            }
            MemoryPanelMode::EditProposal => {
                let Some(proposal_id) = self.memory_ui.editing_id.clone() else {
                    return;
                };
                let allow_personal = self.memory_ui.scope_filter == MemoryScope::Personal;
                match self.storage.approve_memory_proposal(
                    &proposal_id,
                    project_id.as_deref(),
                    allow_personal,
                    Some((category, title, content, tags, pinned)),
                ) {
                    Ok(approved) => {
                        self.note(
                            NoteKind::Success,
                            t(
                                lang,
                                "メモリー提案を編集して承認しました。",
                                "Edited and approved memory proposal.",
                            ),
                        );
                        self.memory_ui.status_filter = MemoryStatus::Active;
                        self.memory_ui.selected_id = Some(approved.id);
                        self.memory_ui.mode = MemoryPanelMode::Detail;
                        self.memory_ui.form_error = None;
                        self.refresh_memory_state(cx);
                    }
                    Err(err) => {
                        self.memory_ui.form_error = Some(format!("{err:#}"));
                    }
                }
            }
            MemoryPanelMode::Detail => {}
        }
        cx.notify();
    }

    fn save_memory_config(&mut self) {
        if let Err(err) = self.config.save(&self.paths) {
            self.note(NoteKind::Error, format!("Failed to save config: {err:#}"));
        }
    }

    pub(super) fn render_memory_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let viewing_project_id = self.memory_viewing_project_id();

        let selected_item = self
            .memory_ui
            .selected_id
            .as_deref()
            .and_then(|id| self.memory_ui.items.iter().find(|m| m.id == id))
            .cloned();

        let pending_count = self.memory_ui.pending_proposals_count;
        let scope_filter = self.memory_ui.scope_filter;
        let status_filter = self.memory_ui.status_filter;
        let category_filter = self.memory_ui.category_filter;

        // Left pane: filters + search + memory list
        let list_pane = div()
            .v_flex()
            .w(self.list_pane_w(340.0))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(theme.border)
            .bg(theme.background)
            .p_3()
            .gap_2()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t(lang, "メモリー", "Memory")),
                    ),
            )
            // Scope toggle: Project / Personal
            .child(
                div()
                    .h_flex()
                    .gap_1()
                    .child(
                        Button::new("mem-scope-project")
                            .xsmall()
                            .when(scope_filter == MemoryScope::Project, |b| b.primary())
                            .when(scope_filter != MemoryScope::Project, |b| b.ghost())
                            .label(t(lang, "プロジェクト", "Project"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.memory_ui.scope_filter = MemoryScope::Project;
                                this.memory_ui.mode = MemoryPanelMode::Detail;
                                this.refresh_memory_state(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("mem-scope-personal")
                            .xsmall()
                            .when(scope_filter == MemoryScope::Personal, |b| b.primary())
                            .when(scope_filter != MemoryScope::Personal, |b| b.ghost())
                            .label(t(lang, "グローバル", "Global"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.memory_ui.scope_filter = MemoryScope::Personal;
                                if this.memory_ui.status_filter == MemoryStatus::Proposed {
                                    this.memory_ui.status_filter = MemoryStatus::Active;
                                }
                                this.memory_ui.mode = MemoryPanelMode::Detail;
                                this.refresh_memory_state(cx);
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("mem-add-btn")
                            .xsmall()
                            .primary()
                            .label(t(lang, "+ 追加", "+ Add"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.begin_create_memory(window, cx);
                            })),
                    ),
            )
            // Independent project switcher inside Memory settings screen
            .when(scope_filter == MemoryScope::Project, |el| {
                el.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(div().text_xs().text_color(theme.muted_foreground).child(t(
                            lang,
                            "対象プロジェクト",
                            "Project",
                        )))
                        .child(
                            div()
                                .h_flex()
                                .flex_wrap()
                                .gap_1()
                                .when(self.projects.is_empty(), |row| {
                                    row.child(
                                        div().text_xs().text_color(theme.muted_foreground).child(
                                            t(
                                                lang,
                                                "プロジェクトがありません。",
                                                "No projects available.",
                                            ),
                                        ),
                                    )
                                })
                                .children(self.projects.iter().map(|proj| {
                                    let is_active =
                                        viewing_project_id.as_deref() == Some(proj.id.as_str());
                                    let pid = proj.id.clone();
                                    let pending = self
                                        .memory_ui
                                        .pending_proposals_by_project
                                        .get(&proj.id)
                                        .copied()
                                        .unwrap_or(0);
                                    let name = self.project_label(proj);
                                    let lbl = if pending > 0 {
                                        format!("{name} ({pending})")
                                    } else {
                                        name
                                    };
                                    Button::new(SharedString::from(format!("mem-proj-{}", proj.id)))
                                        .xsmall()
                                        .when(is_active, |b| b.primary())
                                        .when(!is_active, |b| b.ghost())
                                        .label(lbl)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.memory_ui.viewing_project_id = Some(pid.clone());
                                            this.memory_ui.selected_id = None;
                                            this.memory_ui.mode = MemoryPanelMode::Detail;
                                            this.memory_ui.form_error = None;
                                            this.refresh_memory_state(cx);
                                            cx.notify();
                                        }))
                                })),
                        ),
                )
            })
            // Status filter tabs: Active / Proposed / Archived
            .child(
                div()
                    .h_flex()
                    .gap_1()
                    .child(
                        Button::new("mem-status-active")
                            .xsmall()
                            .when(status_filter == MemoryStatus::Active, |b| b.primary())
                            .when(status_filter != MemoryStatus::Active, |b| b.ghost())
                            .label(t(lang, "確定済み", "Active"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.memory_ui.status_filter = MemoryStatus::Active;
                                this.memory_ui.mode = MemoryPanelMode::Detail;
                                this.refresh_memory_state(cx);
                                cx.notify();
                            })),
                    )
                    .child({
                        let label = if pending_count > 0 {
                            match lang {
                                Language::Ja => format!("承認待ち ({pending_count})"),
                                Language::En => format!("Proposals ({pending_count})"),
                            }
                        } else {
                            t(lang, "承認待ち", "Proposals").to_string()
                        };
                        Button::new("mem-status-proposed")
                            .xsmall()
                            .when(status_filter == MemoryStatus::Proposed, |b| b.primary())
                            .when(status_filter != MemoryStatus::Proposed, |b| b.ghost())
                            .label(label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.memory_ui.scope_filter = MemoryScope::Project;
                                this.memory_ui.status_filter = MemoryStatus::Proposed;
                                this.memory_ui.mode = MemoryPanelMode::Detail;
                                this.refresh_memory_state(cx);
                                cx.notify();
                            }))
                    })
                    .child(
                        Button::new("mem-status-archived")
                            .xsmall()
                            .when(status_filter == MemoryStatus::Archived, |b| b.primary())
                            .when(status_filter != MemoryStatus::Archived, |b| b.ghost())
                            .label(t(lang, "履歴・アーカイブ", "Archived"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.memory_ui.status_filter = MemoryStatus::Archived;
                                this.memory_ui.mode = MemoryPanelMode::Detail;
                                this.refresh_memory_state(cx);
                                cx.notify();
                            })),
                    ),
            )
            // Search input + button
            .child(
                div()
                    .h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.memory_ui.search_input).small()),
                    )
                    .child(
                        Button::new("mem-search-btn")
                            .xsmall()
                            .ghost()
                            .label(t(lang, "検索", "Search"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.refresh_memory_state(cx);
                                cx.notify();
                            })),
                    ),
            )
            // Category filter pills (compact horizontal wrap)
            .child(
                div()
                    .h_flex()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        Button::new("mem-cat-all")
                            .xsmall()
                            .when(category_filter.is_none(), |b| b.primary())
                            .when(category_filter.is_some(), |b| b.ghost())
                            .label(t(lang, "すべて", "All"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.memory_ui.category_filter = None;
                                this.refresh_memory_state(cx);
                                cx.notify();
                            })),
                    )
                    .children(MemoryCategory::ALL.into_iter().map(|cat| {
                        let active = category_filter == Some(cat);
                        let lbl = match lang {
                            Language::Ja => cat.label_ja(),
                            Language::En => cat.label_en(),
                        };
                        Button::new(SharedString::from(format!("mem-cat-{}", cat.as_str())))
                            .xsmall()
                            .when(active, |b| b.primary())
                            .when(!active, |b| b.ghost())
                            .label(lbl)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.memory_ui.category_filter = Some(cat);
                                this.refresh_memory_state(cx);
                                cx.notify();
                            }))
                    })),
            )
            // Items list
            .child(
                div()
                    .id("memory-list-scroll")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .gap_1()
                    .when(self.memory_ui.items.is_empty(), |el| {
                        el.child(
                            div()
                                .p_3()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(t(
                                    lang,
                                    "該当するメモリーがありません。",
                                    "No memories found.",
                                )),
                        )
                    })
                    .children(self.memory_ui.items.iter().map(|item| {
                        let is_selected = self.memory_ui.selected_id.as_deref() == Some(&item.id);
                        let item_id = item.id.clone();
                        let cat_lbl = match lang {
                            Language::Ja => item.category.label_ja(),
                            Language::En => item.category.label_en(),
                        };
                        let src_lbl = match item.source_kind {
                            MemorySourceKind::UserExplicit => "User",
                            MemorySourceKind::AiInferred => "AI",
                            MemorySourceKind::SessionExtracted => "Session",
                            MemorySourceKind::QuestExtracted => "Quest",
                        };
                        let pin_prefix = if item.pinned { "★ " } else { "" };
                        let title_text = format!("{pin_prefix}{}", item.title);
                        let meta_text = format!("{cat_lbl} · {src_lbl} · v{}", item.revision);

                        div()
                            .id(SharedString::from(format!("mem-item-{}", item.id)))
                            .v_flex()
                            .w_full()
                            .px_2p5()
                            .py_2()
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .border_1()
                            .border_color(if is_selected {
                                accent().into()
                            } else {
                                theme.border
                            })
                            .bg(if is_selected {
                                theme.secondary
                            } else {
                                theme.background
                            })
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(title_text),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(meta_text),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.memory_ui.selected_id = Some(item_id.clone());
                                this.memory_ui.mode = MemoryPanelMode::Detail;
                                this.memory_ui.form_error = None;
                                this.refresh_selected_memory_details();
                                cx.notify();
                            }))
                    })),
            );

        // Right pane: simplified policy bar (Global: 1 toggle; Project: 2 per-project toggles)
        let global_enabled = self.config.memory.global_enabled;
        let policy_bar = match scope_filter {
            MemoryScope::Personal => div()
                .h_flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .pb_3()
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .px_2p5()
                        .py_1()
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.background)
                        .child(div().text_xs().text_color(theme.muted_foreground).child(t(
                            lang,
                            "グローバルメモリー",
                            "Global Memory",
                        )))
                        .child(div().h_flex().gap_1().children([true, false].map(|val| {
                            Button::new(SharedString::from(format!("mem-global-enabled-{val}")))
                                .xsmall()
                                .label(if val {
                                    t(lang, "オン", "On")
                                } else {
                                    t(lang, "オフ", "Off")
                                })
                                .toggled(global_enabled == val)
                                .when(global_enabled == val, |b| b.primary())
                                .when(global_enabled != val, |b| b.ghost())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.config.memory.global_enabled = val;
                                    this.save_memory_config();
                                    cx.notify();
                                }))
                        }))),
                ),
            MemoryScope::Project => {
                let mut bar = div()
                    .h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .pb_3()
                    .border_b_1()
                    .border_color(theme.border);
                if let Some(pid) = viewing_project_id.clone() {
                    let pcfg = self.project_memory_config(&pid);
                    let pid_a = pid.clone();
                    let pid_b = pid;
                    bar = bar
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .px_2p5()
                                .py_1()
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.background)
                                .child(div().text_xs().text_color(theme.muted_foreground).child(t(
                                    lang,
                                    "プロジェクトメモリー",
                                    "Project Memory",
                                )))
                                .child(div().h_flex().gap_1().children([true, false].map(|val| {
                                    let pid_click = pid_a.clone();
                                    Button::new(SharedString::from(format!(
                                        "mem-proj-enabled-{val}"
                                    )))
                                    .xsmall()
                                    .label(if val {
                                        t(lang, "オン", "On")
                                    } else {
                                        t(lang, "オフ", "Off")
                                    })
                                    .toggled(pcfg.project_enabled == val)
                                    .when(pcfg.project_enabled == val, |b| b.primary())
                                    .when(pcfg.project_enabled != val, |b| b.ghost())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let scratch = this.project_is_scratch(&pid_click);
                                        this.config
                                            .memory
                                            .effective_project_config_mut(&pid_click, scratch)
                                            .project_enabled = val;
                                        this.save_memory_config();
                                        cx.notify();
                                    }))
                                }))),
                        )
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .px_2p5()
                                .py_1()
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.background)
                                .child(div().text_xs().text_color(theme.muted_foreground).child(t(
                                    lang,
                                    "グローバルメモリーを参照",
                                    "Use Global Memory",
                                )))
                                .child(div().h_flex().gap_1().children([true, false].map(|val| {
                                    let pid_click = pid_b.clone();
                                    Button::new(SharedString::from(format!(
                                        "mem-proj-use-global-{val}"
                                    )))
                                    .xsmall()
                                    .label(if val {
                                        t(lang, "オン", "On")
                                    } else {
                                        t(lang, "オフ", "Off")
                                    })
                                    .toggled(pcfg.use_global == val)
                                    .when(pcfg.use_global == val, |b| b.primary())
                                    .when(pcfg.use_global != val, |b| b.ghost())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let scratch = this.project_is_scratch(&pid_click);
                                        this.config
                                            .memory
                                            .effective_project_config_mut(&pid_click, scratch)
                                            .use_global = val;
                                        this.save_memory_config();
                                        cx.notify();
                                    }))
                                }))),
                        )
                        .when(!global_enabled && pcfg.use_global, |el| {
                            el.child(div().text_xs().text_color(theme.muted_foreground).child(t(
                                lang,
                                "※グローバルメモリー本体がオフのため無効です",
                                "Global Memory is currently turned off",
                            )))
                        });
                }
                bar
            }
        };

        let right_body: AnyElement = match self.memory_ui.mode {
            MemoryPanelMode::Create | MemoryPanelMode::Edit | MemoryPanelMode::EditProposal => {
                self.render_memory_form(&theme, lang, cx).into_any_element()
            }
            MemoryPanelMode::Detail => match selected_item {
                Some(item) => self
                    .render_memory_detail(&item, &theme, lang, cx)
                    .into_any_element(),
                None => div()
                    .p_4()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(t(
                        lang,
                        "メモリーを選択するか、「+ 追加」から新しいプロジェクト知識を登録してください。",
                        "Select a memory or click '+ Add' to store project knowledge.",
                    ))
                    .into_any_element(),
            },
        };

        let consolidation_bar = {
            let selected_prov = self.config.memory.consolidation_provider_id.clone();
            let busy = self.memory_ui.consolidating;
            let pid_for_consolidate = viewing_project_id.clone();
            let scope = viewing_project_id
                .as_deref()
                .map(|pid| self.project_provider_scope(pid))
                .unwrap_or_else(|| self.workspace_provider_scope());
            let enabled_providers: Vec<(String, String)> = self
                .config
                .providers_for_scope(scope)
                .into_iter()
                .filter(|p| {
                    p.enabled
                        && same_agent::AgentManager::provider_capabilities(p).supports_read_only
                })
                .map(|p| (p.id, p.name))
                .collect();

            div()
                .h_flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .pb_2()
                .border_b_1()
                .border_color(theme.border)
                .child(div().text_xs().text_color(theme.muted_foreground).child(t(
                    lang,
                    "整理用モデル",
                    "Consolidation Model",
                )))
                .child(
                    Button::new("mem-cons-prov-default")
                        .xsmall()
                        .when(selected_prov.is_none(), |b| b.primary())
                        .when(selected_prov.is_some(), |b| b.ghost())
                        .label(t(lang, "既定", "Default"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.config.memory.consolidation_provider_id = None;
                            this.save_memory_config();
                            cx.notify();
                        })),
                )
                .children(enabled_providers.into_iter().map(|(pid, pname)| {
                    let active = selected_prov.as_deref() == Some(pid.as_str());
                    let pid_click = pid.clone();
                    Button::new(SharedString::from(format!("mem-cons-prov-{pid}")))
                        .xsmall()
                        .when(active, |b| b.primary())
                        .when(!active, |b| b.ghost())
                        .label(pname)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.config.memory.consolidation_provider_id = Some(pid_click.clone());
                            this.save_memory_config();
                            cx.notify();
                        }))
                }))
                .child(
                    div()
                        .w(px(170.0))
                        .child(Input::new(&self.memory_ui.consolidation_model_input).small()),
                )
                .child(
                    Button::new("mem-cons-model-save")
                        .xsmall()
                        .ghost()
                        .label(t(lang, "モデル保存", "Save Model"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            let val = this
                                .memory_ui
                                .consolidation_model_input
                                .read(cx)
                                .value()
                                .trim()
                                .to_string();
                            this.config.memory.consolidation_model =
                                if val.is_empty() { None } else { Some(val) };
                            this.save_memory_config();
                            this.note(
                                NoteKind::Info,
                                t(
                                    this.config.language,
                                    "メモリー整理用モデル設定を保存しました。",
                                    "Saved memory consolidation model setting.",
                                ),
                            );
                            cx.notify();
                        })),
                )
                .when(
                    scope_filter == MemoryScope::Project && pid_for_consolidate.is_some(),
                    |el| {
                        let pid = pid_for_consolidate.unwrap();
                        el.child(div().flex_1()).child(
                            Button::new("mem-run-project-consolidate")
                                .xsmall()
                                .primary()
                                .disabled(busy)
                                .label(if busy {
                                    t(lang, "整理中...", "Consolidating...")
                                } else {
                                    t(lang, "重複・矛盾を整理", "Consolidate")
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.start_project_consolidation(pid.clone(), cx);
                                    cx.notify();
                                })),
                        )
                    },
                )
        };

        let right_pane = div()
            .id("memory-detail-scroll")
            .v_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .overflow_y_scrollbar()
            .p_4()
            .gap_3()
            .child(policy_bar)
            .child(consolidation_bar)
            .child(right_body);

        div()
            .h_flex()
            .w_full()
            .h_full()
            .min_h_0()
            .child(list_pane)
            .child(right_pane)
    }

    fn render_memory_form(
        &self,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let heading = match self.memory_ui.mode {
            MemoryPanelMode::Edit => t(
                lang,
                "メモリーを改訂（新リビジョン作成）",
                "Revise Memory (Creates New Revision)",
            ),
            MemoryPanelMode::EditProposal => t(
                lang,
                "メモリー提案を編集して承認",
                "Edit & Approve Memory Proposal",
            ),
            MemoryPanelMode::Create | MemoryPanelMode::Detail => {
                t(lang, "新しいメモリーを追加", "Add New Memory")
            }
        };
        let selected_cat = self.memory_ui.form_category;
        let pinned = self.memory_ui.form_pinned;

        div()
            .v_flex()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(heading),
            )
            .when_some(self.memory_ui.form_error.clone(), |el, err| {
                el.child(
                    div()
                        .p_2()
                        .rounded(px(6.0))
                        .bg(theme.danger)
                        .text_color(theme.danger_foreground)
                        .text_xs()
                        .child(err),
                )
            })
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(theme.muted_foreground).child(t(
                        lang,
                        "カテゴリ",
                        "Category",
                    )))
                    .child(div().h_flex().flex_wrap().gap_1().children(
                        MemoryCategory::ALL.into_iter().map(|cat| {
                            let active = selected_cat == cat;
                            let lbl = match lang {
                                Language::Ja => cat.label_ja(),
                                Language::En => cat.label_en(),
                            };
                            Button::new(SharedString::from(format!(
                                "mem-form-cat-{}",
                                cat.as_str()
                            )))
                            .xsmall()
                            .when(active, |b| b.primary())
                            .when(!active, |b| b.ghost())
                            .label(lbl)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.memory_ui.form_category = cat;
                                    cx.notify();
                                },
                            ))
                        }),
                    )),
            )
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(theme.muted_foreground).child(t(
                        lang,
                        "タイトル",
                        "Title",
                    )))
                    .child(Input::new(&self.memory_ui.title_input).small()),
            )
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(t(lang, "内容", "Content")),
                    )
                    .child(
                        div()
                            .h(px(180.0))
                            .child(Textarea::new(&self.memory_ui.content_input)),
                    ),
            )
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(theme.muted_foreground).child(t(
                        lang,
                        "タグ（カンマ区切り）",
                        "Tags (comma-separated)",
                    )))
                    .child(Input::new(&self.memory_ui.tags_input).small()),
            )
            .when(self.memory_ui.mode != MemoryPanelMode::EditProposal, |el| {
                el.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(div().text_xs().text_color(theme.muted_foreground).child(t(
                            lang,
                            "情報源（任意）",
                            "Source Reference (optional)",
                        )))
                        .child(Input::new(&self.memory_ui.source_ref_input).small()),
                )
            })
            .child(
                div().h_flex().items_center().gap_2().child(
                    Button::new("mem-form-pin-toggle")
                        .xsmall()
                        .when(pinned, |b| b.primary())
                        .when(!pinned, |b| b.ghost())
                        .label(if pinned {
                            t(
                                lang,
                                "★ ピン留め（セッション開始時に優先注入）",
                                "★ Pinned (priority session injection)",
                            )
                        } else {
                            t(lang, "☆ ピン留めする", "☆ Pin memory")
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.memory_ui.form_pinned = !this.memory_ui.form_pinned;
                            cx.notify();
                        })),
                ),
            )
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(
                        Button::new("mem-form-save")
                            .small()
                            .primary()
                            .label(t(lang, "保存", "Save"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save_memory_form(cx);
                            })),
                    )
                    .child(
                        Button::new("mem-form-cancel")
                            .small()
                            .ghost()
                            .label(t(lang, "キャンセル", "Cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.memory_ui.mode = MemoryPanelMode::Detail;
                                this.memory_ui.form_error = None;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_memory_detail(
        &self,
        item: &MemoryItem,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let item_for_edit = item.clone();
        let id_pin = item.id.clone();
        let id_approve = item.id.clone();
        let id_reject = item.id.clone();
        let id_archive = item.id.clone();
        let id_delete = item.id.clone();
        let is_personal = item.scope == MemoryScope::Personal;
        let is_pinned = item.pinned;
        let is_proposed = item.status == MemoryStatus::Proposed
            && item.approval_status == MemoryApprovalStatus::Pending;
        let is_active = item.status == MemoryStatus::Active;

        let cat_lbl = match lang {
            Language::Ja => item.category.label_ja(),
            Language::En => item.category.label_en(),
        };
        let meta_line = format!(
            "{} · {} · source={} · approval={} · status={} · rev=v{}",
            item.scope.as_str(),
            cat_lbl,
            item.source_kind.as_str(),
            item.approval_status.as_str(),
            item.status.as_str(),
            item.revision,
        );

        let mut container = div()
            .v_flex()
            .gap_3()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(item.title.clone()),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_1()
                            .when(is_active, |el| {
                                el.child(
                                    Button::new("mem-detail-pin")
                                        .xsmall()
                                        .ghost()
                                        .label(if is_pinned { "★" } else { "☆" })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let pid = this.memory_viewing_project_id();
                                            if let Err(err) = this.storage.set_memory_pinned(
                                                &id_pin,
                                                pid.as_deref(),
                                                is_personal,
                                                !is_pinned,
                                            ) {
                                                this.note(NoteKind::Error, format!("{err:#}"));
                                            }
                                            this.refresh_memory_state(cx);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("mem-detail-edit")
                                        .xsmall()
                                        .ghost()
                                        .label(t(lang, "改訂", "Revise"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.begin_edit_memory(&item_for_edit, window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("mem-detail-archive")
                                        .xsmall()
                                        .ghost()
                                        .label(t(lang, "アーカイブ", "Archive"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let pid = this.memory_viewing_project_id();
                                            if let Err(err) = this.storage.archive_memory(
                                                &id_archive,
                                                pid.as_deref(),
                                                is_personal,
                                            ) {
                                                this.note(NoteKind::Error, format!("{err:#}"));
                                            }
                                            this.refresh_memory_state(cx);
                                            cx.notify();
                                        })),
                                )
                            })
                            .child({
                                let del_key = format!("mem:{id_delete}");
                                let armed =
                                    self.confirm_delete.as_deref() == Some(del_key.as_str());
                                Button::new("mem-detail-delete")
                                    .xsmall()
                                    .when(armed, |b| b.danger())
                                    .when(!armed, |b| b.ghost())
                                    .label(if armed {
                                        t(lang, "本当に削除？", "Confirm?")
                                    } else {
                                        t(lang, "削除", "Delete")
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !this.confirm_or_arm_delete(del_key.clone(), cx) {
                                            cx.notify();
                                            return;
                                        }
                                        let pid = this.memory_viewing_project_id();
                                        if let Err(err) = this.storage.delete_memory(
                                            &id_delete,
                                            pid.as_deref(),
                                            is_personal,
                                        ) {
                                            this.note(NoteKind::Error, format!("{err:#}"));
                                        }
                                        this.refresh_memory_state(cx);
                                        cx.notify();
                                    }))
                            }),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(meta_line),
            );

        if is_proposed {
            let item_for_edit_prop = item.clone();
            container = container.child(
                div()
                    .v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(accent())
                    .bg(theme.secondary)
                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child(t(
                        lang,
                        "AI からのメモリー提案（承認後も元の情報源 source_kind は保持されます）",
                        "AI Memory Proposal (original source_kind is preserved after approval)",
                    )))
                    .when_some(item.source_ref.clone(), |el, rationale| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(rationale),
                        )
                    })
                    .when_some(self.memory_ui.superseded_target.clone(), |el, prev| {
                        el.child(
                            div()
                                .v_flex()
                                .gap_1()
                                .p_2()
                                .rounded(px(4.0))
                                .bg(theme.background)
                                .border_1()
                                .border_color(theme.border)
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.muted_foreground)
                                        .child(format!(
                                            "{} (v{}): {}",
                                            t(lang, "更新対象の現在内容", "Current Target"),
                                            prev.revision,
                                            prev.title
                                        )),
                                )
                                .child(div().text_xs().child(prev.content)),
                        )
                    })
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .child(
                                Button::new("mem-proposal-approve")
                                    .small()
                                    .primary()
                                    .label(t(lang, "承認して反映", "Approve"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let pid = this.memory_viewing_project_id();
                                        match this.storage.approve_memory_proposal(
                                            &id_approve,
                                            pid.as_deref(),
                                            is_personal,
                                            None,
                                        ) {
                                            Ok(approved) => {
                                                this.note(
                                                    NoteKind::Success,
                                                    t(
                                                        this.config.language,
                                                        "メモリー提案を承認しました。",
                                                        "Memory proposal approved.",
                                                    ),
                                                );
                                                this.memory_ui.status_filter = MemoryStatus::Active;
                                                this.memory_ui.selected_id = Some(approved.id);
                                                this.refresh_memory_state(cx);
                                            }
                                            Err(err) => {
                                                this.note(NoteKind::Warning, format!("{err:#}"));
                                            }
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("mem-proposal-edit-approve")
                                    .small()
                                    .ghost()
                                    .label(t(lang, "編集して承認", "Edit & Approve"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.begin_edit_proposal(&item_for_edit_prop, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("mem-proposal-reject")
                                    .small()
                                    .ghost()
                                    .label(t(lang, "却下", "Reject"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let pid = this.memory_viewing_project_id();
                                        if let Err(err) = this.storage.reject_memory_proposal(
                                            &id_reject,
                                            pid.as_deref(),
                                            is_personal,
                                        ) {
                                            this.note(NoteKind::Error, format!("{err:#}"));
                                        }
                                        this.refresh_memory_state(cx);
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }

        container = container.child(
            div()
                .p_3()
                .rounded(px(6.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .text_sm()
                .child(item.content.clone()),
        );

        if !item.tags.is_empty() || item.source_ref.is_some() {
            let mut meta_box = div()
                .v_flex()
                .gap_1()
                .text_xs()
                .text_color(theme.muted_foreground);
            if !item.tags.is_empty() {
                meta_box = meta_box.child(format!("Tags: {}", item.tags.join(", ")));
            }
            if let Some(ref sr) = item.source_ref {
                meta_box = meta_box.child(format!("Source: {sr}"));
            }
            container = container.child(meta_box);
        }

        if self.memory_ui.selected_history.len() > 1 {
            container =
                container.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .pt_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted_foreground)
                                .child(t(lang, "変更履歴", "Revision History")),
                        )
                        .children(self.memory_ui.selected_history.iter().skip(1).map(|rev| {
                            div()
                                .v_flex()
                                .p_2()
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(theme.border)
                                .gap_1()
                                .child(div().text_xs().font_weight(FontWeight::MEDIUM).child(
                                    format!(
                                        "v{} · {} · source={}",
                                        rev.revision,
                                        rev.title,
                                        rev.source_kind.as_str()
                                    ),
                                ))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(rev.content.clone()),
                                )
                        })),
                );
        }

        container
    }
}
