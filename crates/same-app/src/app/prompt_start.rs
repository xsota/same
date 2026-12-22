//! Chat prompt submission off the UI thread.
//!
//! `send_current_prompt` only validates, updates the feed and hands a
//! [`PromptStartJob`] to a blocking worker. The worker persists the user
//! turn, composes the agent prompt (Quest / Memory / handoff context, which
//! need SQLite reads and possibly `git`), and starts the agent. It reports
//! back through [`UiAsyncMsg::PromptPrepared`] and
//! [`UiAsyncMsg::PromptStartFinished`].

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// A chat prompt whose preparation is still running off the UI thread. Stop
/// (or deleting the session) sets its flag so the agent is never started, or
/// is cancelled at once if it already was.
pub(super) struct PendingPromptStart {
    pub run_id: String,
    cancelled: Arc<AtomicBool>,
}

impl PendingPromptStart {
    pub fn new(run_id: String) -> Self {
        Self {
            run_id,
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn flag(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }
}

/// What a composed prompt does to the session prefix it owes (Memory / Party
/// Leader context withheld from a slash command turn).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PrefixOwed {
    /// Unchanged.
    Keep,
    /// A command took the turn as typed: the next real turn owes the prefix.
    Owe,
    /// The prefix was sent (or there is none): nothing is owed.
    Settle,
}

/// The prefix decision for a turn: `prefix_due` when the provider session is
/// new, Fresh, or a prefix is still owed.
pub(super) fn session_prefix_action(
    prefix_due: bool,
    has_prefix: bool,
    is_command: bool,
) -> PrefixOwed {
    match (prefix_due, has_prefix, is_command) {
        (false, _, _) => PrefixOwed::Keep,
        (true, true, true) => PrefixOwed::Owe,
        (true, _, _) => PrefixOwed::Settle,
    }
}

/// The legacy unscoped `session.external_session_id` is only a fallback when
/// no scoped provider session matched, on the default project folder, and
/// only if no scoped provider sessions exist yet. The listing is needed only
/// when that fallback could apply.
pub(super) fn should_list_provider_sessions(
    has_active_provider_session: bool,
    consume_fresh: bool,
    is_default_project_workdir: bool,
    has_legacy_external_id: bool,
) -> bool {
    !has_active_provider_session
        && !consume_fresh
        && is_default_project_workdir
        && has_legacy_external_id
}

/// How a prompt start ended, from the UI's point of view.
pub(super) enum PromptStartOutcome {
    /// The agent took the turn; its events take over.
    Started,
    /// It could not start (the run is already recorded as failed).
    Failed(String),
    /// Stop was pressed before the agent started.
    Cancelled,
}

/// Everything the worker needs, snapshotted on the UI thread.
pub(super) struct PromptStartJob {
    pub storage: Arc<Storage>,
    pub run_id: String,
    /// The session as it was before this turn (title not yet updated).
    pub session: Session,
    pub project: Project,
    pub provider: ProviderConfig,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub text: String,
    pub user_msg: Message,
    /// Persisted before `user_msg` when the session still had the default title.
    pub new_title: Option<String>,
    /// History before this turn; empty (not cloned) on a Fresh handoff.
    pub prior_messages: Vec<Message>,
    pub had_prior_messages: bool,
    pub cwd: PathBuf,
    /// A "No project" folder to create before the agent uses it.
    pub ensure_dir: Option<PathBuf>,
    pub norm_workdir: String,
    pub workdir_mode: WorkdirMode,
    pub is_default_project_workdir: bool,
    pub exec_key: &'static str,
    pub exec: ExecPreference,
    /// The mode validated on the UI thread; re-read before starting.
    pub mode: ApprovalMode,
    pub default_mode: ApprovalMode,
    pub handoff_mode: HandoffMode,
    pub consume_fresh: bool,
    pub prefix_owed: bool,
    pub agent_command: Option<AgentCommandTurn>,
    pub cached_branch: Option<String>,
    pub proj_mem_enabled: bool,
    pub global_mem_enabled: bool,
    pub memory_budget_tokens: usize,
    pub attachments: Vec<PathBuf>,
    pub explicit_skills: Vec<(String, PathBuf)>,
    pub skill_synchronizer: same_agent::skills::SkillSynchronizer,
    pub skill_resolution: same_core::SkillResolution,
    pub project_id: Option<String>,
    pub workspace_id: Option<String>,
    pub db_path: PathBuf,
}

/// A composed prompt, ready for the agent.
pub(super) struct ReadyPrompt {
    pub request: PromptRequest,
    pub provider_session_id: Option<String>,
    pub withheld_context: bool,
    pub prefix: PrefixOwed,
}

pub(super) enum Preparation {
    Ready(Box<ReadyPrompt>),
    Cancelled,
}

/// The mode a prepared turn starts with: the narrower of the one validated on
/// the UI thread and the one persisted now, so a switch made meanwhile can
/// only ever narrow it (a widening is applied once the agent has started; see
/// `on_prompt_start_finished`). A storage error keeps `validated`.
fn approval_mode_rank(mode: ApprovalMode) -> u8 {
    match mode {
        ApprovalMode::Plan => 0,
        ApprovalMode::Ask => 1,
        ApprovalMode::AcceptEdits => 2,
        ApprovalMode::FullAccess => 3,
    }
}

fn start_mode(
    storage: &Storage,
    session_id: &str,
    default_mode: ApprovalMode,
    validated: ApprovalMode,
) -> ApprovalMode {
    let persisted = match storage.get_session(session_id) {
        Ok(Some(s)) => s.approval_mode.unwrap_or(default_mode),
        _ => return validated,
    };
    if approval_mode_rank(persisted) < approval_mode_rank(validated) {
        persisted
    } else {
        validated
    }
}

impl PromptStartJob {
    /// Persists the user turn, composes the agent prompt and records the
    /// agent run. Returns `Cancelled` (with no run recorded) if Stop was
    /// pressed meanwhile.
    pub fn prepare(self, cancelled: &AtomicBool) -> Preparation {
        let storage = self.storage.as_ref();
        let session = &self.session;
        let project = &self.project;
        let provider = &self.provider;

        // Persist the user turn first, so it is stored as soon as possible.
        if let Some(title) = self.new_title.as_deref() {
            let _ = storage.update_session_meta(&session.id, Some(title), None, None, None, None);
        }
        let _ = storage.append_message(&self.user_msg);

        // Resolve reusable ProviderSession for `(session, provider, exec_mode, workdir)`.
        // Only suppress reuse on the initial turn of an explicit Fresh handoff;
        // subsequent turns on the newly created native session continue normally.
        let consume_fresh = self.consume_fresh;
        let active_ps = if consume_fresh {
            None
        } else {
            storage
                .get_active_provider_session(
                    &session.id,
                    &provider.id,
                    self.exec_key,
                    &self.norm_workdir,
                )
                .ok()
                .flatten()
        };
        let external_session_id = active_ps
            .as_ref()
            .map(|ps| ps.external_session_id.clone())
            .or_else(|| {
                // Only fall back to legacy unscoped `session.external_session_id`
                // when still on the default project workdir and no scoped
                // `provider_sessions` exist yet.
                should_list_provider_sessions(
                    active_ps.is_some(),
                    consume_fresh,
                    self.is_default_project_workdir,
                    session.external_session_id.is_some(),
                )
                .then(|| {
                    storage
                        .list_provider_sessions(&session.id)
                        .unwrap_or_default()
                        .is_empty()
                })
                .filter(|no_scoped| *no_scoped)
                .and_then(|_| session.external_session_id.clone())
            });

        let ext_contrib = ext::compose_prompt_extensions(
            storage,
            session,
            project,
            self.had_prior_messages,
            external_session_id.is_some(),
            consume_fresh,
        );

        let text = &self.text;
        let mut base_prompt = text.clone();
        if let Some(prefix) = ext_contrib.user_prompt_prefix.as_deref() {
            base_prompt = format!("{prefix}{base_prompt}");
        }

        // Build Project/Global Memory context prefix (strictly scoped to the active project,
        // secret-redacted, framed as untrusted reference data, plus mandatory memory usage guidance).
        let proj_mem_enabled = self.proj_mem_enabled;
        let global_mem_enabled = self.global_mem_enabled;
        let memory_prefix: Option<String> = if proj_mem_enabled || global_mem_enabled {
            let proj_memories = if proj_mem_enabled {
                storage
                    .list_memories_for_injection(
                        same_core::MemoryScope::Project,
                        Some(&project.id),
                        200,
                    )
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let personal_memories = if global_mem_enabled {
                storage
                    .list_memories_for_injection(same_core::MemoryScope::Personal, None, 50)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let payload = same_core::MemoryContextBuilder::build_injection(
                if proj_mem_enabled {
                    Some(project.id.as_str())
                } else {
                    None
                },
                &proj_memories,
                &personal_memories,
                &same_core::MemoryInjectionOptions {
                    budget_tokens: self.memory_budget_tokens,
                    include_personal: global_mem_enabled,
                    native_mcp_enabled: proj_mem_enabled || global_mem_enabled,
                },
            );
            payload.rendered_prompt
        } else {
            None
        };

        let ext_leader_prefix = ext_contrib.session_prefix;

        let session_prefix: Option<String> =
            match (memory_prefix.as_deref(), ext_leader_prefix.as_deref()) {
                (Some(mp), Some(qp)) => Some(format!("{mp}{qp}")),
                (Some(mp), None) => Some(mp.to_string()),
                (None, Some(qp)) => Some(qp.to_string()),
                (None, None) => None,
            };

        // Inject memory + Party Leader prefix on brand-new provider sessions (or explicit Fresh handoff),
        // or on the first real turn after a slash command took a new session's first turn.
        let is_command = self.agent_command.is_some();
        // The prompt without the session prefix, for fallbacks that add it themselves.
        let unprefixed_base = base_prompt.clone();
        let prefix = session_prefix_action(
            external_session_id.is_none() || consume_fresh || self.prefix_owed,
            session_prefix.is_some(),
            is_command,
        );
        if prefix == PrefixOwed::Settle {
            if let Some(sp) = session_prefix.as_deref() {
                base_prompt = format!("{sp}{base_prompt}");
            }
        }

        // Build Context Handoff (delta sync on resume, or Smart/Full handoff on new provider session).
        let mut full_prompt = base_prompt.clone();
        let mut fallback_handoff_prompt: Option<String> = if external_session_id.is_some() {
            session_prefix
                .as_ref()
                .map(|prefix| format!("{prefix}{unprefixed_base}"))
        } else {
            None
        };

        let prior_messages = &self.prior_messages;
        // Respect any persisted Fresh history cutoff so pre-Fresh messages are
        // never disclosed on retries or later native-session fallbacks.
        let raw_handoff_messages: &[Message] = match session.handoff_cutoff_message_id.as_deref() {
            Some(cutoff_id) => match prior_messages.iter().position(|m| m.id == cutoff_id) {
                Some(pos) => &prior_messages[pos + 1..],
                None => prior_messages,
            },
            None => prior_messages,
        };
        // If Global Memory is disabled for this project, strip any prior Personal Memory
        // tool outputs before building a provider handoff so opted-out Global Memory
        // never crosses into a new provider session.
        let filtered_handoff_messages: Vec<Message>;
        let handoff_messages: &[Message] = if !global_mem_enabled {
            filtered_handoff_messages = raw_handoff_messages
                .iter()
                .map(|m| {
                    if m.tool_calls.is_empty() {
                        return m.clone();
                    }
                    let mut cloned = m.clone();
                    for tc in &mut cloned.tool_calls {
                        let mentions_personal = tc
                            .output
                            .as_deref()
                            .is_some_and(same_core::tool_output_contains_personal_memory);
                        if mentions_personal {
                            tc.output = Some(
                                "[Global Memory tool output omitted: Global Memory is disabled for this project]"
                                    .to_string(),
                            );
                        }
                    }
                    cloned
                })
                .collect();
            &filtered_handoff_messages
        } else {
            raw_handoff_messages
        };

        if !handoff_messages.is_empty() && !consume_fresh {
            let env_snapshot = ContextEnvironment {
                workdir: self.norm_workdir.clone(),
                branch: self
                    .cached_branch
                    .clone()
                    .or_else(|| same_core::current_branch(&self.cwd)),
                workdir_mode: self.workdir_mode,
            };
            let existing_cp = storage
                .get_latest_context_checkpoint(&session.id)
                .ok()
                .flatten();
            let from_provider = prior_messages
                .iter()
                .rev()
                .find_map(|m| m.provider_id.as_deref());
            if external_session_id.is_some() {
                // Reusing an existing native session: if we have a scoped
                // ProviderSession, send only the unsynced delta since its cursor.
                if let Some(ref ps) = active_ps {
                    let delta_payload = ContextManager::build_handoff_payload(&HandoffRequest {
                        session_id: &session.id,
                        mode: self.handoff_mode,
                        messages: handoff_messages,
                        last_synced_message_id: ps.last_synced_message_id.as_deref(),
                        existing_checkpoint: existing_cp.as_ref(),
                        environment: env_snapshot.clone(),
                        max_budget_tokens: None,
                        from_provider_id: from_provider,
                        to_provider_id: &provider.id,
                    });
                    if let Some(prefix) = delta_payload.rendered_prompt {
                        full_prompt = format!("{prefix}{base_prompt}");
                    }
                }
                // Always prepare a fallback handoff prompt when resuming any
                // external ID (including legacy sessions) in case native resume fails.
                let fb_payload = ContextManager::build_handoff_payload(&HandoffRequest {
                    session_id: &session.id,
                    mode: self.handoff_mode,
                    messages: handoff_messages,
                    last_synced_message_id: None,
                    existing_checkpoint: existing_cp.as_ref(),
                    environment: env_snapshot,
                    max_budget_tokens: None,
                    from_provider_id: from_provider,
                    to_provider_id: &provider.id,
                });
                if let Some(fb_prefix) = fb_payload.rendered_prompt {
                    let combined = match session_prefix.as_deref() {
                        Some(sp) => format!("{sp}{fb_prefix}{unprefixed_base}"),
                        None => format!("{fb_prefix}{base_prompt}"),
                    };
                    fallback_handoff_prompt = Some(combined);
                }
            } else {
                let payload = ContextManager::build_handoff_payload(&HandoffRequest {
                    session_id: &session.id,
                    mode: self.handoff_mode,
                    messages: handoff_messages,
                    last_synced_message_id: None,
                    existing_checkpoint: existing_cp.as_ref(),
                    environment: env_snapshot,
                    max_budget_tokens: None,
                    from_provider_id: from_provider,
                    to_provider_id: &provider.id,
                });
                if let Some(cp) = payload.new_checkpoint {
                    let _ = storage.insert_context_checkpoint(&cp);
                }
                if let Some(prefix) = payload.rendered_prompt {
                    full_prompt = format!("{prefix}{base_prompt}");
                }
            }
        }

        // On resumed extension-managed turns, prepend any dynamic extension state snapshot.
        if let Some(ref state_prefix) = ext_contrib.resume_snapshot_prefix {
            full_prompt = format!("{state_prefix}{full_prompt}");
        }

        // An agent slash command must reach the agent as typed (it only runs
        // as a command at the start of the message), without SAME's context.
        // Context left out this way stays unsynced for the next real turn.
        let withheld_context = is_command && full_prompt != base_prompt;
        if is_command {
            full_prompt = text.clone();
            fallback_handoff_prompt = None;
        }
        let codex_command = self.agent_command.as_ref().and_then(|c| c.codex.clone());

        if cancelled.load(Ordering::SeqCst) {
            return Preparation::Cancelled;
        }
        // Only (re)create the scratch directory once we know the turn was not
        // cancelled, so a concurrent `delete_session` cannot be undone here.
        if let Some(dir) = self.ensure_dir.as_deref() {
            SameAppView::ensure_dir(dir);
        }

        let provider_session_id = active_ps.as_ref().map(|p| p.id.clone());
        let _ = storage.insert_agent_run(&AgentRun {
            id: self.run_id.clone(),
            session_id: session.id.clone(),
            provider_session_id: provider_session_id.clone(),
            provider_id: provider.id.clone(),
            model: self.model.clone(),
            status: AgentRunStatus::Running,
            started_at: Utc::now(),
            finished_at: None,
            error: None,
        });

        // The mode may have changed while this turn was being prepared; never
        // start with a stale, wider one.
        let mode = start_mode(storage, &session.id, self.default_mode, self.mode);
        let native_mcp_enabled =
            proj_mem_enabled || global_mem_enabled || ext_contrib.force_native_mcp;
        let request = PromptRequest {
            session_id: session.id.clone(),
            external_session_id,
            provider: self.provider,
            model: self.model,
            effort: self.effort,
            cwd: self.cwd,
            prompt: full_prompt,
            attachments: self.attachments,
            exec: self.exec,
            mode,
            fallback_handoff_prompt,
            codex_command,
            skill_delivery: None,
            skill_sync: Some(same_agent::PromptSkillSync {
                synchronizer: self.skill_synchronizer,
                project_id: self.project_id.clone(),
                resolution: self.skill_resolution,
                // A command is sent as typed: `$skill` mentions in it must not
                // add a skill header in front of the `/name`.
                explicit_skills: if is_command {
                    Vec::new()
                } else {
                    self.explicit_skills
                },
            }),
            mcp_context: Some(same_agent::PromptMcpContext {
                storage: self.storage.clone(),
                db_path: self.db_path,
                workspace_id: self.workspace_id,
                project_id: self.project_id,
                extension: ext_contrib.mcp_extension,
                native_mcp_enabled,
                allow_project_memory: proj_mem_enabled,
                allow_personal_memory_read: global_mem_enabled,
            }),
        };
        Preparation::Ready(Box::new(ReadyPrompt {
            request,
            provider_session_id,
            withheld_context,
            prefix,
        }))
    }

    /// Runs on a blocking worker: prepares the prompt and starts the agent,
    /// always ending with exactly one `PromptStartFinished`.
    pub fn run(
        self,
        cancelled: Arc<AtomicBool>,
        agent_manager: AgentManager,
        ui_tx: mpsc::UnboundedSender<UiAsyncMsg>,
        rt: tokio::runtime::Handle,
    ) {
        let session_id = self.session.id.clone();
        let run_id = self.run_id.clone();
        let storage = self.storage.clone();
        let finished = |outcome| {
            let _ = ui_tx.send(UiAsyncMsg::PromptStartFinished {
                session_id: session_id.clone(),
                run_id: run_id.clone(),
                outcome,
            });
        };
        let ready = match self.prepare(&cancelled) {
            Preparation::Ready(ready) => *ready,
            Preparation::Cancelled => return finished(PromptStartOutcome::Cancelled),
        };
        // Stop pressed while the run was being recorded.
        if cancelled.load(Ordering::SeqCst) {
            let _ = storage.finish_agent_run(&run_id, AgentRunStatus::Cancelled, None);
            return finished(PromptStartOutcome::Cancelled);
        }
        // Sent before the agent starts: the channel is FIFO and the agent's
        // events reach it only afterwards, so the run info is complete before
        // any of them is handled.
        let _ = ui_tx.send(UiAsyncMsg::PromptPrepared {
            session_id: session_id.clone(),
            run_id: run_id.clone(),
            provider_session_id: ready.provider_session_id,
            withheld_context: ready.withheld_context,
            prefix: ready.prefix,
        });
        if let Err(err) = agent_manager.try_start_prompt(ready.request) {
            let err_str = format!("{err:#}");
            let _ = storage.finish_agent_run(&run_id, AgentRunStatus::Failed, Some(&err_str));
            return finished(PromptStartOutcome::Failed(err_str));
        }
        finished(PromptStartOutcome::Started);

        // Stop pressed while the agent was being started: its cancel handle
        // is registered asynchronously, so keep trying until it stops.
        if cancelled.load(Ordering::SeqCst) {
            for _ in 0..30 {
                if !agent_manager.is_session_running(&session_id) {
                    break;
                }
                rt.block_on(agent_manager.cancel_session(&session_id));
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

impl SameAppView {
    /// Stops a chat prompt still being prepared off the UI thread, if any.
    pub(super) fn cancel_pending_prompt_start(&self, session_id: &str) {
        if let Some(pending) = self.pending_prompt_starts.get(session_id) {
            pending.cancel();
        }
    }

    /// The composed prompt's run info, sent just before the agent starts.
    pub(super) fn on_prompt_prepared(
        &mut self,
        session_id: String,
        run_id: &str,
        provider_session_id: Option<String>,
        withheld_context: bool,
        prefix: PrefixOwed,
    ) {
        match prefix {
            PrefixOwed::Keep => {}
            PrefixOwed::Owe => {
                self.pending_session_prefix.insert(session_id.clone());
            }
            PrefixOwed::Settle => {
                self.pending_session_prefix.remove(&session_id);
            }
        }
        if let Some(run) = self
            .active_runs
            .get_mut(&session_id)
            .filter(|r| r.run_id == run_id)
        {
            // A binding recorded meanwhile is newer: keep it.
            if run.provider_session_id.is_none() {
                run.provider_session_id = provider_session_id;
            }
            run.withheld_context = withheld_context;
        }
    }

    pub(super) fn on_prompt_start_finished(
        &mut self,
        session_id: String,
        run_id: &str,
        outcome: PromptStartOutcome,
    ) {
        if self
            .pending_prompt_starts
            .get(&session_id)
            .is_some_and(|p| p.run_id == run_id)
        {
            self.pending_prompt_starts.remove(&session_id);
        }
        let error = match outcome {
            PromptStartOutcome::Started => {
                // `try_start_prompt` set the mode the turn was prepared with,
                // overwriting any switch made meanwhile: re-apply the current
                // one (a no-op when unchanged).
                if let Some(mode) = self
                    .sessions
                    .iter()
                    .find(|s| s.id == session_id)
                    .map(|s| self.session_mode(s))
                {
                    self.agent_manager.set_session_mode(&session_id, mode);
                }
                return;
            }
            PromptStartOutcome::Failed(err) => Some(err),
            PromptStartOutcome::Cancelled => None,
        };
        let still_ours = self
            .active_runs
            .get(&session_id)
            .is_some_and(|r| r.run_id == run_id);
        if still_ours {
            self.live_drafts.remove(&session_id);
            self.active_runs.remove(&session_id);
            self.active_session_meta.remove(&session_id);
            if self.is_selected_session(&session_id) {
                // The turn never started: drop the anchor reserved for it so the
                // feed does not keep the empty live-turn spacer.
                self.clear_turn_anchor();
            }
            self.mark_feed_tail_dirty();
        }
        if let Some(err) = error {
            self.note(NoteKind::Warning, err);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_action_owes_prefix_only_for_commands() {
        assert_eq!(session_prefix_action(false, true, true), PrefixOwed::Keep);
        assert_eq!(session_prefix_action(false, false, false), PrefixOwed::Keep);
        assert_eq!(session_prefix_action(true, true, true), PrefixOwed::Owe);
        assert_eq!(session_prefix_action(true, true, false), PrefixOwed::Settle);
        // No prefix to owe: a command settles it too.
        assert_eq!(session_prefix_action(true, false, true), PrefixOwed::Settle);
        assert_eq!(
            session_prefix_action(true, false, false),
            PrefixOwed::Settle
        );
    }

    #[test]
    fn provider_sessions_listed_only_for_legacy_fallback() {
        assert!(should_list_provider_sessions(false, false, true, true));
        assert!(!should_list_provider_sessions(true, false, true, true));
        assert!(!should_list_provider_sessions(false, true, true, true));
        assert!(!should_list_provider_sessions(false, false, false, true));
        assert!(!should_list_provider_sessions(false, false, true, false));
    }

    #[test]
    fn pending_prompt_start_cancel_sets_shared_flag() {
        let pending = PendingPromptStart::new("run".into());
        let flag = pending.flag();
        assert!(!flag.load(Ordering::SeqCst));
        pending.cancel();
        assert!(flag.load(Ordering::SeqCst));
    }

    fn job(storage: Arc<Storage>, project: Project, session: Session) -> PromptStartJob {
        let provider = same_core::config::default_providers().remove(0);
        let user_msg = Message {
            id: Uuid::new_v4().to_string(),
            session_id: session.id.clone(),
            role: MessageRole::User,
            content: "hello".into(),
            thinking: None,
            tool_calls: vec![],
            provider_id: Some(provider.id.clone()),
            model: None,
            created_at: Utc::now(),
        };
        PromptStartJob {
            storage: storage.clone(),
            run_id: Uuid::new_v4().to_string(),
            session,
            project: project.clone(),
            provider,
            model: None,
            effort: None,
            text: "hello".into(),
            user_msg,
            new_title: Some("hello".into()),
            prior_messages: Vec::new(),
            had_prior_messages: false,
            cwd: PathBuf::from(&project.workdir),
            ensure_dir: None,
            norm_workdir: simplify_path(&project.workdir),
            workdir_mode: WorkdirMode::Shared,
            is_default_project_workdir: true,
            exec_key: "auto",
            exec: ExecPreference::Auto,
            mode: ApprovalMode::Plan,
            default_mode: ApprovalMode::Ask,
            handoff_mode: HandoffMode::Smart,
            consume_fresh: false,
            prefix_owed: false,
            agent_command: None,
            cached_branch: None,
            proj_mem_enabled: false,
            global_mem_enabled: false,
            memory_budget_tokens: 0,
            attachments: Vec::new(),
            explicit_skills: Vec::new(),
            skill_synchronizer: same_agent::skills::SkillSynchronizer::new(
                std::env::temp_dir(),
                storage,
                EventBus::new(8),
            ),
            skill_resolution: Default::default(),
            project_id: Some(project.id.clone()),
            workspace_id: Some(project.workspace_id.clone()),
            db_path: PathBuf::new(),
        }
    }

    fn fixture() -> anyhow::Result<(Arc<Storage>, Project, Session)> {
        let storage = Arc::new(Storage::open_in_memory_with(
            crate::native_extensions::storage_extensions(),
        )?);
        let workspace = storage.create_workspace("Workspace")?;
        let project = storage.create_project(&workspace.id, "Project", "/tmp/same-ps", "")?;
        let session =
            storage.create_session(&project.id, None, DEFAULT_SESSION_TITLE, "codex", None)?;
        Ok((storage, project, session))
    }

    #[test]
    fn cancelled_before_start_persists_turn_but_records_no_run() -> anyhow::Result<()> {
        let (storage, project, session) = fixture()?;
        let job = job(storage.clone(), project, session.clone());
        let msg_id = job.user_msg.id.clone();
        let cancelled = AtomicBool::new(true);
        assert!(matches!(job.prepare(&cancelled), Preparation::Cancelled));
        let msgs = storage.list_messages(&session.id)?;
        assert!(msgs.iter().any(|m| m.id == msg_id));
        assert_eq!(
            storage.get_session(&session.id)?.unwrap().title,
            "hello".to_string()
        );
        assert!(storage.list_agent_runs(&session.id)?.is_empty());
        Ok(())
    }

    #[test]
    fn cancelled_before_start_does_not_recreate_scratch_dir() -> anyhow::Result<()> {
        let (storage, project, session) = fixture()?;
        let scratch = std::env::temp_dir().join(format!("same-ps-scratch-{}", Uuid::new_v4()));
        assert!(!scratch.exists());
        let mut job = job(storage, project, session);
        job.ensure_dir = Some(scratch.clone());
        let cancelled = AtomicBool::new(true);
        assert!(matches!(job.prepare(&cancelled), Preparation::Cancelled));
        assert!(
            !scratch.exists(),
            "a cancelled start must not recreate a deleted scratch dir"
        );
        Ok(())
    }

    #[test]
    fn start_mode_never_widens_validated_mode() -> anyhow::Result<()> {
        let (storage, _project, session) = fixture()?;
        let start = |validated| start_mode(&storage, &session.id, ApprovalMode::Ask, validated);
        // Nothing persisted: the default (Ask) is wider than Plan.
        assert_eq!(start(ApprovalMode::Plan), ApprovalMode::Plan);
        assert_eq!(start(ApprovalMode::FullAccess), ApprovalMode::Ask);
        // Persisted wider than validated: keep the validated one.
        storage.set_session_approval_mode(&session.id, Some(ApprovalMode::FullAccess))?;
        assert_eq!(start(ApprovalMode::Plan), ApprovalMode::Plan);
        assert_eq!(start(ApprovalMode::AcceptEdits), ApprovalMode::AcceptEdits);
        // Unreadable session: keep the validated one.
        assert_eq!(
            start_mode(
                &storage,
                "missing",
                ApprovalMode::FullAccess,
                ApprovalMode::Plan
            ),
            ApprovalMode::Plan
        );
        Ok(())
    }

    #[test]
    fn prepare_records_run_and_narrows_to_persisted_mode() -> anyhow::Result<()> {
        let (storage, project, session) = fixture()?;
        // Switched to Plan while the prompt was prepared with a wider snapshot.
        storage.set_session_approval_mode(&session.id, Some(ApprovalMode::Plan))?;
        let mut job = job(storage.clone(), project, session.clone());
        job.mode = ApprovalMode::FullAccess;
        let run_id = job.run_id.clone();
        let Preparation::Ready(ready) = job.prepare(&AtomicBool::new(false)) else {
            panic!("expected a ready prompt");
        };
        assert_eq!(ready.request.mode, ApprovalMode::Plan);
        assert_eq!(
            ready.request.prompt,
            format!("{}\n\nhello", same_ext_generative_ui::mcp::PROMPT_GUIDANCE)
        );
        assert_eq!(ready.prefix, PrefixOwed::Settle);
        let runs = storage.list_agent_runs(&session.id)?;
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, run_id);
        assert_eq!(runs[0].status, AgentRunStatus::Running);
        Ok(())
    }

    #[tokio::test]
    async fn generative_ui_guidance_and_tool_follow_the_extension_switch() -> anyhow::Result<()> {
        use rmcp::{model::CallToolRequestParams, ServiceExt};
        let extension = same_ext_generative_ui::EXTENSION_ID;
        let (storage, project, session) = fixture()?;
        // Memory is off in `job`, so only the extension can turn native MCP on.
        let prepare = |job: PromptStartJob| {
            let Preparation::Ready(ready) = job.prepare(&AtomicBool::new(false)) else {
                panic!("expected a ready prompt");
            };
            ready.request
        };
        let policy_for = |request: &PromptRequest| {
            let mcp = request.mcp_context.as_ref().expect("mcp context");
            same_mcp::resolve_mcp_policy(
                &storage,
                &same_mcp::McpScopeContext {
                    project_id: mcp.project_id.clone(),
                    session_id: Some(session.id.clone()),
                    native_mcp_enabled: mcp.native_mcp_enabled,
                    disable_project_memory: !mcp.allow_project_memory,
                    allow_personal_memory_read: mcp.allow_personal_memory_read,
                    extension: mcp.extension.clone(),
                    ..Default::default()
                },
            )
        };
        let tool_names = |request: &PromptRequest| -> anyhow::Result<Vec<String>> {
            let policy = policy_for(request)?;
            Ok(crate::native_extensions::native_tools()
                .list_tools(&policy.native, false)
                .into_iter()
                .map(|tool| tool.name.to_string())
                .collect())
        };
        let guidance = same_ext_generative_ui::mcp::PROMPT_GUIDANCE;

        let request = prepare(job(storage.clone(), project.clone(), session.clone()));
        assert!(request.prompt.starts_with(guidance));
        assert!(request.prompt.ends_with("hello"));
        // Forcing native MCP on must not bring the disabled memory tools along.
        assert_eq!(
            tool_names(&request)?,
            [same_ext_generative_ui::mcp::SPEC_TOOL_NAME]
        );

        // A new provider session after a switch gets the hint and the
        // message a block's submit action sent.
        let mut switched = job(storage.clone(), project.clone(), session.clone());
        let mut chosen = switched.user_msg.clone();
        chosen.id = Uuid::new_v4().to_string();
        chosen.content = "I choose plan B".into();
        switched.prior_messages = vec![chosen];
        switched.had_prior_messages = true;
        let request = prepare(switched);
        assert!(request.prompt.contains(guidance));
        assert!(request.prompt.contains("I choose plan B"));

        storage.set_extension_enabled(extension, false)?;
        let request = prepare(job(storage.clone(), project.clone(), session.clone()));
        assert_eq!(request.prompt, "hello");
        assert!(tool_names(&request)?.is_empty());

        let mut memory_on = job(storage.clone(), project, session.clone());
        memory_on.proj_mem_enabled = true;
        let request = prepare(memory_on);
        assert!(request.mcp_context.as_ref().unwrap().native_mcp_enabled);
        let spec = same_ext_generative_ui::mcp::SPEC_TOOL_NAME;
        storage.set_extension_enabled(extension, true)?;
        let gateway = same_mcp::McpGatewayServer::with_native_tools(
            "generative-ui-test".into(),
            Some(session.id.clone()),
            policy_for(&request)?,
            std::env::temp_dir(),
            same_agent::ExecTarget::Host,
            Some(storage.clone()),
            None,
            crate::native_extensions::native_tools(),
        );
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (server, client) = tokio::join!(gateway.serve(server_io), ().serve(client_io));
        let (server, client) = (server?, client?);
        let tools = client.peer().list_all_tools().await?;
        assert!(tools.iter().any(|tool| tool.name == spec));

        storage.set_extension_enabled(extension, false)?;
        let tools = client.peer().list_all_tools().await?;
        assert!(tools.iter().any(|tool| tool.name == "memory_search"));
        assert!(!tools.iter().any(|tool| tool.name == spec));
        let result = client
            .peer()
            .call_tool(CallToolRequestParams::new(spec))
            .await?;
        assert_eq!(result.is_error, Some(true));
        assert!(serde_json::to_string(&result)?.contains("disabled"));
        client.cancel().await?;
        server.waiting().await?;
        Ok(())
    }
}
