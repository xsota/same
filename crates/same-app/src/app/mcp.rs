use super::*;
use gpui_component::scroll::ScrollableElement;
use same_core::{
    McpAuthType, McpCallLog, McpExecMode, McpPermissionMode, McpScope, McpSecretBundle,
    McpServerAssignment, McpServerConfig, McpToolRule, McpTransportKind, DEFAULT_MCP_TIMEOUT_SECS,
};
use same_mcp::{McpHealthCheckResult, McpRegistry};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum McpPanelMode {
    Detail,
    Create,
    Edit,
    ImportJson,
}

pub(super) struct McpUiState {
    pub(super) registry: McpRegistry,
    pub(super) servers: Vec<McpServerConfig>,
    pub(super) assignments: Vec<McpServerAssignment>,
    pub(super) tool_rules: Vec<McpToolRule>,
    pub(super) logs: Vec<McpCallLog>,
    pub(super) selected_id: Option<String>,
    pub(super) health: HashMap<String, McpHealthCheckResult>,
    pub(super) health_generations: HashMap<String, u64>,
    pub(super) testing_ids: HashSet<String>,
    pub(super) mode: McpPanelMode,

    // Manual create/edit form state
    pub(super) editing_id: Option<String>,
    pub(super) name_input: Entity<InputState>,
    pub(super) desc_input: Entity<InputState>,
    pub(super) command_input: Entity<InputState>,
    pub(super) args_input: Entity<InputState>,
    pub(super) env_input: Entity<TextareaState>,
    pub(super) url_input: Entity<InputState>,
    pub(super) headers_input: Entity<TextareaState>,
    pub(super) auth_header_input: Entity<InputState>,
    pub(super) secret_input: Entity<InputState>,
    pub(super) secret_headers_input: Entity<TextareaState>,
    pub(super) secret_env_input: Entity<TextareaState>,
    pub(super) timeout_input: Entity<InputState>,
    pub(super) wsl_distro_input: Entity<InputState>,
    pub(super) form_transport: McpTransportKind,
    pub(super) form_auth_type: McpAuthType,
    pub(super) form_exec_mode: McpExecMode,
    pub(super) form_scope: McpScope,
    pub(super) form_permission: McpPermissionMode,
    pub(super) form_read_only_allowed: bool,
    pub(super) form_clear_secrets: bool,
    pub(super) form_error: Option<String>,

    // JSON import state
    pub(super) json_import_input: Entity<TextareaState>,
    pub(super) import_scope: McpScope,
    pub(super) import_enable_after: bool,
}

impl McpUiState {
    pub(super) fn new(
        storage: Arc<Storage>,
        events: EventBus,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) -> Self {
        let registry = McpRegistry::new(storage, events);
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. github"));
        let desc_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Optional description of this MCP server")
        });
        let command_input = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. npx"));
        let args_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("e.g. -y @modelcontextprotocol/server-github")
        });
        let env_input =
            cx.new(|cx| TextareaState::new(window, cx).placeholder("KEY=VALUE (one per line)"));
        let url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("https://api.githubcopilot.com/mcp/")
        });
        let headers_input = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder("Header-Name: value (one per line)")
        });
        let auth_header_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("e.g. X-API-Key or ENV_VAR"));
        let secret_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Stored in OS credential store (optional)")
                .masked(true)
        });
        let secret_headers_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("CF-Access-Client-Secret: value (one per line, stored in OS keyring)")
        });
        let secret_env_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("GITHUB_TOKEN=value (one per line, stored in OS keyring)")
        });
        let timeout_input = cx.new(|cx| InputState::new(window, cx).placeholder("30"));
        let wsl_distro_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Default WSL distro"));
        let json_import_input = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder(
                "{\n  \"mcpServers\": {\n    \"playwright\": {\n      \"command\": \"npx\",\n      \"args\": [\"@playwright/mcp@latest\"]\n    }\n  }\n}",
            )
        });

        let mut state = Self {
            registry,
            servers: Vec::new(),
            assignments: Vec::new(),
            tool_rules: Vec::new(),
            logs: Vec::new(),
            selected_id: None,
            health: HashMap::new(),
            health_generations: HashMap::new(),
            testing_ids: HashSet::new(),
            mode: McpPanelMode::Detail,
            editing_id: None,
            name_input,
            desc_input,
            command_input,
            args_input,
            env_input,
            url_input,
            headers_input,
            auth_header_input,
            secret_input,
            secret_headers_input,
            secret_env_input,
            timeout_input,
            wsl_distro_input,
            form_transport: McpTransportKind::Stdio,
            form_auth_type: McpAuthType::None,
            form_exec_mode: McpExecMode::Auto,
            form_scope: McpScope::Global,
            form_permission: McpPermissionMode::Allow,
            form_read_only_allowed: false,
            form_clear_secrets: false,
            form_error: None,
            json_import_input,
            import_scope: McpScope::Global,
            import_enable_after: false,
        };
        state.reload();
        state
    }

    pub(super) fn reload(&mut self) {
        self.servers = self.registry.list_servers().unwrap_or_default();
        self.assignments = self.registry.list_assignments().unwrap_or_default();
        self.tool_rules = self.registry.list_tool_rules(None).unwrap_or_default();
        if self
            .selected_id
            .as_deref()
            .is_some_and(|id| !self.servers.iter().any(|s| s.id == id))
        {
            self.selected_id = None;
        }
        if self.selected_id.is_none() {
            self.selected_id = self.servers.first().map(|s| s.id.clone());
        }
    }
}

/// Extracts `(server_name, tool_name)` if a tool call title came from SAME's
/// MCP Gateway (e.g. `mcp__same__github__search_repositories` or
/// `github__search_repositories`).
pub(super) fn parse_mcp_tool_origin(title: &str) -> Option<(String, String)> {
    let first_word = title.split_whitespace().next().unwrap_or(title);
    let stripped = first_word
        .strip_prefix("mcp__same__")
        .or_else(|| first_word.strip_prefix("same__"))
        .or_else(|| first_word.strip_prefix("same."))
        .or_else(|| {
            // Codex collision-free gateway names: `same_mcp_gateway.<srv>__<tool>`
            // or `same_mcp_gateway_<suffix>.<srv>__<tool>`.
            first_word
                .strip_prefix("same_mcp_gateway")
                .and_then(|rest| rest.split_once('.').map(|(_, after)| after))
        })?;
    let (srv, tool) = stripped.split_once("__")?;
    if !srv.is_empty() && !tool.is_empty() {
        Some((srv.to_string(), tool.to_string()))
    } else {
        None
    }
}

fn parse_kv_lines(raw: &str, sep: char) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(sep) {
            let key = k.trim();
            if !key.is_empty() {
                map.insert(key.to_string(), v.trim().to_string());
            }
        }
    }
    map
}

fn format_kv_lines(map: &BTreeMap<String, String>, sep: &str) -> String {
    map.iter()
        .map(|(k, v)| format!("{k}{sep}{v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_args_string(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.is_empty()
                || arg
                    .chars()
                    .any(|c| c.is_whitespace() || c == '"' || c == '\'' || c == '\\')
            {
                let escaped = arg.replace('\\', "\\\\").replace('"', "\\\"");
                format!("\"{escaped}\"")
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn split_args_string(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut escape = false;
    for ch in raw.chars() {
        if escape {
            current.push(ch);
            in_token = true;
            escape = false;
            continue;
        }
        match quote {
            Some(q) => {
                if ch == '\\' && q == '"' {
                    escape = true;
                } else if ch == q {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                    in_token = true;
                } else if ch.is_whitespace() {
                    if in_token {
                        out.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                } else {
                    current.push(ch);
                    in_token = true;
                }
            }
        }
    }
    if in_token {
        out.push(current);
    }
    out
}

impl SameAppView {
    pub(super) fn refresh_mcp_state(&mut self) {
        self.mcp_ui.reload();
        let selected = self.mcp_ui.selected_id.clone();
        self.mcp_ui.logs = self
            .storage
            .list_mcp_call_logs(selected.as_deref(), 50)
            .unwrap_or_default();
    }

    fn begin_create_mcp_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mcp_ui.mode = McpPanelMode::Create;
        self.mcp_ui.editing_id = None;
        self.focus_settings_root = true;
        self.mcp_ui.form_transport = McpTransportKind::Stdio;
        self.mcp_ui.form_auth_type = McpAuthType::None;
        self.mcp_ui.form_exec_mode = McpExecMode::Auto;
        self.mcp_ui.form_scope = McpScope::Global;
        self.mcp_ui.form_permission = McpPermissionMode::Allow;
        self.mcp_ui.form_read_only_allowed = false;
        self.mcp_ui.form_clear_secrets = false;
        self.mcp_ui.form_error = None;
        self.mcp_ui
            .name_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.mcp_ui
            .desc_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.mcp_ui
            .command_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.mcp_ui
            .args_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.mcp_ui
            .env_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.mcp_ui
            .url_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.mcp_ui
            .headers_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.mcp_ui
            .auth_header_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.mcp_ui
            .secret_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.mcp_ui
            .secret_headers_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.mcp_ui
            .secret_env_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.mcp_ui.timeout_input.update(cx, |s, cx| {
            s.set_value(DEFAULT_MCP_TIMEOUT_SECS.to_string(), window, cx)
        });
        self.mcp_ui
            .wsl_distro_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    fn begin_edit_mcp_server(
        &mut self,
        server: &McpServerConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mcp_ui.mode = McpPanelMode::Edit;
        self.mcp_ui.editing_id = Some(server.id.clone());
        self.focus_settings_root = true;
        self.mcp_ui.form_transport = server.transport;
        self.mcp_ui.form_auth_type = server.auth_type;
        self.mcp_ui.form_exec_mode = server.exec_mode.clone();
        self.mcp_ui.form_scope = server.scope;
        self.mcp_ui.form_permission = server.default_permission;
        self.mcp_ui.form_read_only_allowed = server.read_only_allowed;
        self.mcp_ui.form_clear_secrets = false;
        self.mcp_ui.form_error = None;
        let name = server.name.clone();
        let desc = server.description.clone();
        let cmd = server.command.clone();
        let args = format_args_string(&server.args);
        let env = format_kv_lines(&server.env, "=");
        let url = server.url.clone();
        let headers = format_kv_lines(&server.headers, ": ");
        let auth_hdr = server.auth_header.clone().unwrap_or_default();
        let timeout = server.timeout_secs.to_string();
        let distro = match &server.exec_mode {
            McpExecMode::Wsl(Some(d)) => d.clone(),
            _ => String::new(),
        };
        self.mcp_ui
            .name_input
            .update(cx, |s, cx| s.set_value(name, window, cx));
        self.mcp_ui
            .desc_input
            .update(cx, |s, cx| s.set_value(desc, window, cx));
        self.mcp_ui
            .command_input
            .update(cx, |s, cx| s.set_value(cmd, window, cx));
        self.mcp_ui
            .args_input
            .update(cx, |s, cx| s.set_value(args, window, cx));
        self.mcp_ui
            .env_input
            .update(cx, |s, cx| s.set_value(env, window, cx));
        self.mcp_ui
            .url_input
            .update(cx, |s, cx| s.set_value(url, window, cx));
        self.mcp_ui
            .headers_input
            .update(cx, |s, cx| s.set_value(headers, window, cx));
        self.mcp_ui
            .auth_header_input
            .update(cx, |s, cx| s.set_value(auth_hdr, window, cx));
        self.mcp_ui
            .secret_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.mcp_ui
            .secret_headers_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.mcp_ui
            .secret_env_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.mcp_ui
            .timeout_input
            .update(cx, |s, cx| s.set_value(timeout, window, cx));
        self.mcp_ui
            .wsl_distro_input
            .update(cx, |s, cx| s.set_value(distro, window, cx));
        cx.notify();
    }

    fn save_mcp_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.mcp_ui.name_input.read(cx).value().trim().to_string();
        let description = self.mcp_ui.desc_input.read(cx).value().trim().to_string();
        let command = self
            .mcp_ui
            .command_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let args = split_args_string(self.mcp_ui.args_input.read(cx).value().as_ref());
        let env = parse_kv_lines(self.mcp_ui.env_input.read(cx).value().as_ref(), '=');
        if let Some(secret_key) = env.keys().find(|k| same_core::looks_like_secret_key(k)) {
            self.mcp_ui.form_error = Some(match self.config.language {
                Language::Ja => format!(
                    "環境変数 '{secret_key}' には認証情報が含まれるため、下の「認証方式」→「認証シークレット」欄（OS資格情報ストア）へ入力してください"
                ),
                Language::En => format!(
                    "Environment variable '{secret_key}' looks like a credential; use the Authentication Secret field (OS credential store) instead"
                ),
            });
            cx.notify();
            return;
        }
        let url = self.mcp_ui.url_input.read(cx).value().trim().to_string();
        let headers = parse_kv_lines(self.mcp_ui.headers_input.read(cx).value().as_ref(), ':');
        if let Some(secret_hdr) = headers.keys().find(|k| same_core::looks_like_secret_key(k)) {
            self.mcp_ui.form_error = Some(match self.config.language {
                Language::Ja => format!(
                    "HTTPヘッダー '{secret_hdr}' には認証情報が含まれるため、下の「認証方式」→「認証シークレット」欄（OS資格情報ストア）へ入力してください"
                ),
                Language::En => format!(
                    "HTTP header '{secret_hdr}' looks like a credential; use the Authentication Secret field (OS credential store) instead"
                ),
            });
            cx.notify();
            return;
        }
        let auth_header_raw = self
            .mcp_ui
            .auth_header_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let auth_header = (!auth_header_raw.is_empty()).then_some(auth_header_raw);
        let secret = self.mcp_ui.secret_input.read(cx).value().trim().to_string();
        let secret_headers = parse_kv_lines(
            self.mcp_ui.secret_headers_input.read(cx).value().as_ref(),
            ':',
        );
        let secret_env =
            parse_kv_lines(self.mcp_ui.secret_env_input.read(cx).value().as_ref(), '=');
        let timeout_secs = self
            .mcp_ui
            .timeout_input
            .read(cx)
            .value()
            .trim()
            .parse::<u64>()
            .unwrap_or(DEFAULT_MCP_TIMEOUT_SECS)
            .max(1);
        let distro = self
            .mcp_ui
            .wsl_distro_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let exec_mode = match self.mcp_ui.form_exec_mode {
            McpExecMode::Wsl(_) => McpExecMode::Wsl((!distro.is_empty()).then_some(distro)),
            ref other => other.clone(),
        };

        let existing = self
            .mcp_ui
            .editing_id
            .as_deref()
            .and_then(|id| self.mcp_ui.servers.iter().find(|s| s.id == id))
            .cloned();

        let scope = self.mcp_ui.form_scope;
        let scope_id = match scope {
            McpScope::Project => {
                // Preserve the server's existing project binding when editing
                // a project-scoped server so viewing another project doesn't
                // silently move it.
                if let Some(prev) = existing
                    .as_ref()
                    .filter(|e| e.scope == McpScope::Project && e.scope_id.is_some())
                {
                    prev.scope_id.clone()
                } else {
                    self.selected_project_id.clone()
                }
            }
            _ => None,
        };
        if scope == McpScope::Project && scope_id.is_none() {
            self.mcp_ui.form_error = Some(
                t(
                    self.config.language,
                    "プロジェクトスコープを使うにはプロジェクトを選択してください",
                    "Select a project first to use Project scope",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }

        let now = Utc::now();
        let cfg = McpServerConfig {
            id: existing
                .as_ref()
                .map(|e| e.id.clone())
                .unwrap_or_else(|| Uuid::new_v4().to_string()),
            name,
            description,
            transport: self.mcp_ui.form_transport,
            command,
            args,
            env,
            url,
            headers,
            auth_type: self.mcp_ui.form_auth_type,
            auth_header,
            credential_ref: existing.as_ref().and_then(|e| e.credential_ref.clone()),
            exec_mode,
            scope,
            scope_id,
            timeout_secs,
            enabled: existing.as_ref().map(|e| e.enabled).unwrap_or(true),
            default_permission: self.mcp_ui.form_permission,
            read_only_allowed: self.mcp_ui.form_read_only_allowed,
            created_at: existing.as_ref().map(|e| e.created_at).unwrap_or(now),
            updated_at: now,
        };

        let secret_bundle = McpSecretBundle {
            primary: (!secret.is_empty()).then_some(secret),
            headers: secret_headers,
            env: secret_env,
        };
        let secrets_opt = (!secret_bundle.is_empty()).then_some(&secret_bundle);
        match self
            .mcp_ui
            .registry
            .save_server(cfg, secrets_opt, self.mcp_ui.form_clear_secrets)
        {
            Ok(outcome) => {
                let saved = outcome.server;
                // Invalidate cached health/tools and bump generation so any
                // in-flight connection test for the previous config is ignored.
                self.mcp_ui.health.remove(&saved.id);
                let gen_entry = self
                    .mcp_ui
                    .health_generations
                    .entry(saved.id.clone())
                    .or_insert(0);
                *gen_entry += 1;
                self.mcp_ui.form_clear_secrets = false;
                self.mcp_ui
                    .secret_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.mcp_ui
                    .secret_headers_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.mcp_ui
                    .secret_env_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.mcp_ui.selected_id = Some(saved.id.clone());
                self.mcp_ui.mode = McpPanelMode::Detail;
                self.mcp_ui.form_error = None;
                self.focus_settings_root = true;
                self.refresh_mcp_state();
                if let Some(warning) = outcome.cleanup_warning {
                    self.note(NoteKind::Warning, warning);
                } else {
                    self.note(
                        NoteKind::Info,
                        format!(
                            "{}: {}",
                            t(
                                self.config.language,
                                "MCPサーバーを保存しました",
                                "Saved MCP server"
                            ),
                            saved.name
                        ),
                    );
                }
            }
            Err(err) => {
                self.mcp_ui.form_error = Some(format!("{err:#}"));
            }
        }
        cx.notify();
    }

    fn run_mcp_json_import(&mut self, cx: &mut Context<Self>) {
        let raw = self.mcp_ui.json_import_input.read(cx).value().to_string();
        let scope = self.mcp_ui.import_scope;
        let scope_id = match scope {
            McpScope::Project => self.selected_project_id.clone(),
            _ => None,
        };
        if scope == McpScope::Project && scope_id.is_none() {
            self.mcp_ui.form_error = Some(
                t(
                    self.config.language,
                    "プロジェクトを選択してください",
                    "Select a project first",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        match self.mcp_ui.registry.import_json(
            &raw,
            scope,
            scope_id,
            self.mcp_ui.import_enable_after,
        ) {
            Ok(imported) => {
                let count = imported.len();
                for srv in &imported {
                    self.mcp_ui.health.remove(&srv.id);
                    let gen_entry = self
                        .mcp_ui
                        .health_generations
                        .entry(srv.id.clone())
                        .or_insert(0);
                    *gen_entry += 1;
                }
                if let Some(first) = imported.first() {
                    self.mcp_ui.selected_id = Some(first.id.clone());
                }
                self.mcp_ui.mode = McpPanelMode::Detail;
                self.mcp_ui.form_error = None;
                self.focus_settings_root = true;
                self.refresh_mcp_state();
                self.note(
                    NoteKind::Info,
                    match self.config.language {
                        Language::Ja => format!("{count} 件のMCPサーバーをインポートしました"),
                        Language::En => format!("Imported {count} MCP server(s)"),
                    },
                );
            }
            Err(err) => {
                self.mcp_ui.form_error = Some(format!("{err:#}"));
            }
        }
        cx.notify();
    }

    pub(super) fn start_test_mcp_server(&mut self, server_id: String, cx: &mut Context<Self>) {
        let Some(server) = self
            .mcp_ui
            .servers
            .iter()
            .find(|s| s.id == server_id)
            .cloned()
        else {
            return;
        };
        let generation = *self.mcp_ui.health_generations.get(&server_id).unwrap_or(&0);
        self.mcp_ui.testing_ids.insert(server_id.clone());
        let cwd = self
            .current_project()
            .map(|p| PathBuf::from(&p.workdir))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let pref = self.exec_pref();
        let tx = self.ui_tx.clone();
        self.rt.spawn(async move {
            let target = agent_exec::resolve_target(pref, &cwd).await;
            let result = same_mcp::test_server_connection(&server, &cwd, &target).await;
            let _ = tx.send(UiAsyncMsg::McpHealthChecked { generation, result });
        });
        cx.notify();
    }

    pub(super) fn render_mcp_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let project_name = self
            .current_project()
            .map(|p| self.project_label(p))
            .unwrap_or_else(|| t(lang, "プロジェクト未選択", "No Project").to_string());

        let list_pane = div()
            .v_flex()
            .w(self.list_pane_w(300.0))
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
                            .child(t(lang, "MCP サーバー", "MCP Servers")),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .px_1p5()
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(theme.secondary)
                            .text_color(theme.secondary_foreground)
                            .child(project_name),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .gap_1()
                    .child(
                        Button::new("mcp-add-btn")
                            .xsmall()
                            .primary()
                            .label(t(lang, "+ 追加", "+ Add"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.begin_create_mcp_server(window, cx);
                            })),
                    )
                    .child(
                        Button::new("mcp-import-json-btn")
                            .xsmall()
                            .ghost()
                            .label(t(lang, "JSON取込", "Import JSON"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mcp_ui.mode = McpPanelMode::ImportJson;
                                this.mcp_ui.form_error = None;
                                this.focus_settings_root = true;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("mcp-export-json-btn")
                            .xsmall()
                            .ghost()
                            .label(t(lang, "書出", "Export"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                match this.mcp_ui.registry.export_json() {
                                    Ok(val) => {
                                        let text = serde_json::to_string_pretty(&val)
                                            .unwrap_or_default();
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            text,
                                        ));
                                        this.note(
                                            NoteKind::Info,
                                            t(
                                                this.config.language,
                                                "MCP設定JSONをクリップボードにコピーしました（認証情報は除外）",
                                                "Copied MCP JSON to clipboard (credentials excluded)",
                                            ),
                                        );
                                    }
                                    Err(err) => {
                                        this.note(NoteKind::Warning, format!("{err:#}"));
                                    }
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("mcp-server-list")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .gap_1()
                    .when(self.mcp_ui.servers.is_empty(), |el| {
                        el.child(
                            div()
                                .p_3()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(t(
                                    lang,
                                    "登録されたMCPサーバーはありません。「+ 追加」または「JSON取込」から登録してください。",
                                    "No MCP servers registered. Click '+ Add' or 'Import JSON' to get started.",
                                )),
                        )
                    })
                    .children(self.mcp_ui.servers.iter().map(|srv| {
                        let id = srv.id.clone();
                        let selected = self.mcp_ui.selected_id.as_deref() == Some(srv.id.as_str())
                            && self.mcp_ui.mode == McpPanelMode::Detail;
                        let testing = self.mcp_ui.testing_ids.contains(&srv.id);
                        let health = self.mcp_ui.health.get(&srv.id);
                        let status_text = if testing {
                            t(lang, "接続テスト中...", "Testing...").to_string()
                        } else if let Some(h) = health {
                            if h.ok {
                                format!("OK · {} tools ({}ms)", h.tools.len(), h.latency_ms)
                            } else {
                                t(lang, "接続エラー", "Connection error").to_string()
                            }
                        } else if srv.enabled {
                            t(lang, "有効", "Enabled").to_string()
                        } else {
                            t(lang, "無効", "Disabled").to_string()
                        };
                        let status_color: Hsla = if testing {
                            theme.muted_foreground
                        } else if let Some(h) = health {
                            if h.ok {
                                status_green().into()
                            } else {
                                status_red().into()
                            }
                        } else {
                            theme.muted_foreground
                        };
                        div()
                            .id(SharedString::from(format!("mcp-srv-{}", srv.id)))
                            .v_flex()
                            .p_2()
                            .gap_1()
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .border_1()
                            .border_color(if selected {
                                Hsla::from(accent())
                            } else {
                                theme.border
                            })
                            .bg(if selected {
                                theme.secondary
                            } else {
                                theme.background
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.mcp_ui.selected_id = Some(id.clone());
                                if this.mcp_ui.mode != McpPanelMode::Detail {
                                    this.focus_settings_root = true;
                                }
                                this.mcp_ui.mode = McpPanelMode::Detail;
                                this.mcp_ui.logs = this
                                    .storage
                                    .list_mcp_call_logs(Some(&id), 50)
                                    .unwrap_or_default();
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .truncate()
                                            .child(srv.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .px_1p5()
                                            .rounded(px(4.0))
                                            .bg(theme.muted)
                                            .text_color(theme.muted_foreground)
                                            .child(srv.transport.label()),
                                    ),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .text_xs()
                                    .child(div().text_color(status_color).child(status_text))
                                    .child(
                                        div()
                                            .text_color(theme.muted_foreground)
                                            .child(format!(
                                                "{} · {}",
                                                srv.scope.as_str(),
                                                srv.exec_mode.label()
                                            )),
                                    ),
                            )
                    })),
            );

        let right_pane = match self.mcp_ui.mode {
            McpPanelMode::Create | McpPanelMode::Edit => {
                self.render_mcp_form(cx).into_any_element()
            }
            McpPanelMode::ImportJson => self.render_mcp_import_json(cx).into_any_element(),
            McpPanelMode::Detail => self.render_mcp_detail(cx).into_any_element(),
        };

        div()
            .h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(list_pane)
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .p_4()
                    .child(right_pane),
            )
    }

    fn render_mcp_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let is_edit = self.mcp_ui.mode == McpPanelMode::Edit;
        let is_stdio = self.mcp_ui.form_transport == McpTransportKind::Stdio;
        let is_wsl = matches!(self.mcp_ui.form_exec_mode, McpExecMode::Wsl(_));

        div()
            .id("mcp-form-scroll")
            .v_flex()
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .gap_3()
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if is_edit {
                        t(lang, "MCPサーバーを編集", "Edit MCP Server")
                    } else {
                        t(lang, "MCPサーバーを追加", "Add MCP Server")
                    }),
            )
            .when_some(self.mcp_ui.form_error.clone(), |el, err| {
                el.child(
                    div()
                        .p_2()
                        .rounded(px(6.0))
                        .bg(Hsla::from(status_red()).opacity(0.15))
                        .text_xs()
                        .text_color(status_red())
                        .child(err),
                )
            })
            .child(
                self.form_row(
                    t(lang, "サーバー名 *", "Server Name *"),
                    Input::new(&self.mcp_ui.name_input)
                        .small()
                        .into_any_element(),
                    &theme,
                ),
            )
            .child(
                self.form_row(
                    t(lang, "説明", "Description"),
                    Input::new(&self.mcp_ui.desc_input)
                        .small()
                        .into_any_element(),
                    &theme,
                ),
            )
            .child(
                self.form_row(
                    t(lang, "トランスポート", "Transport"),
                    div()
                        .h_flex()
                        .gap_2()
                        .child(
                            Button::new("mcp-tr-stdio")
                                .xsmall()
                                .label("stdio")
                                .when(is_stdio, |b| b.primary())
                                .when(!is_stdio, |b| b.ghost())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mcp_ui.form_transport = McpTransportKind::Stdio;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("mcp-tr-http")
                                .xsmall()
                                .label("Streamable HTTP")
                                .when(!is_stdio, |b| b.primary())
                                .when(is_stdio, |b| b.ghost())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mcp_ui.form_transport = McpTransportKind::StreamableHttp;
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                    &theme,
                ),
            )
            .when(is_stdio, |el| {
                el.child(
                    self.form_row(
                        t(lang, "コマンド *", "Command *"),
                        Input::new(&self.mcp_ui.command_input)
                            .small()
                            .into_any_element(),
                        &theme,
                    ),
                )
                .child(
                    self.form_row(
                        t(lang, "引数", "Arguments"),
                        Input::new(&self.mcp_ui.args_input)
                            .small()
                            .into_any_element(),
                        &theme,
                    ),
                )
                .child(
                    self.form_row(
                        t(
                            lang,
                            "環境変数 (KEY=VALUE)",
                            "Environment Variables (KEY=VALUE)",
                        ),
                        div()
                            .h(px(76.0))
                            .child(Textarea::new(&self.mcp_ui.env_input).h_full())
                            .into_any_element(),
                        &theme,
                    ),
                )
                .child(
                    self.form_row(
                        t(lang, "実行環境", "Execution Environment"),
                        div()
                            .h_flex()
                            .gap_1()
                            .child(
                                Button::new("mcp-exec-auto")
                                    .xsmall()
                                    .label("Auto")
                                    .when(
                                        matches!(self.mcp_ui.form_exec_mode, McpExecMode::Auto),
                                        |b| b.primary(),
                                    )
                                    .when(
                                        !matches!(self.mcp_ui.form_exec_mode, McpExecMode::Auto),
                                        |b| b.ghost(),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.mcp_ui.form_exec_mode = McpExecMode::Auto;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("mcp-exec-host")
                                    .xsmall()
                                    .label("Host")
                                    .when(
                                        matches!(self.mcp_ui.form_exec_mode, McpExecMode::Host),
                                        |b| b.primary(),
                                    )
                                    .when(
                                        !matches!(self.mcp_ui.form_exec_mode, McpExecMode::Host),
                                        |b| b.ghost(),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.mcp_ui.form_exec_mode = McpExecMode::Host;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("mcp-exec-wsl")
                                    .xsmall()
                                    .label("WSL")
                                    .when(is_wsl, |b| b.primary())
                                    .when(!is_wsl, |b| b.ghost())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.mcp_ui.form_exec_mode = McpExecMode::Wsl(None);
                                        cx.notify();
                                    })),
                            )
                            .into_any_element(),
                        &theme,
                    ),
                )
                .when(is_wsl, |el| {
                    el.child(
                        self.form_row(
                            t(
                                lang,
                                "WSL ディストリビューション (任意)",
                                "WSL Distribution (optional)",
                            ),
                            Input::new(&self.mcp_ui.wsl_distro_input)
                                .small()
                                .into_any_element(),
                            &theme,
                        ),
                    )
                })
            })
            .when(!is_stdio, |el| {
                el.child(
                    self.form_row(
                        "URL *",
                        Input::new(&self.mcp_ui.url_input)
                            .small()
                            .into_any_element(),
                        &theme,
                    ),
                )
                .child(
                    self.form_row(
                        t(
                            lang,
                            "HTTPヘッダー (Name: Value)",
                            "HTTP Headers (Name: Value)",
                        ),
                        div()
                            .h(px(76.0))
                            .child(Textarea::new(&self.mcp_ui.headers_input).h_full())
                            .into_any_element(),
                        &theme,
                    ),
                )
            })
            .child(
                self.form_row(
                    t(lang, "認証方式", "Authentication"),
                    div()
                        .h_flex()
                        .gap_1()
                        .flex_wrap()
                        .children(
                            [
                                (McpAuthType::None, "None"),
                                (McpAuthType::BearerToken, "Bearer"),
                                (McpAuthType::ApiKey, "API Key"),
                                (McpAuthType::Env, "Env Var"),
                                (McpAuthType::CustomHeaders, "Header"),
                            ]
                            .into_iter()
                            .map(|(auth, lbl)| {
                                let active = self.mcp_ui.form_auth_type == auth;
                                Button::new(SharedString::from(format!(
                                    "mcp-auth-{}",
                                    auth.as_str()
                                )))
                                .xsmall()
                                .label(lbl)
                                .when(active, |b| b.primary())
                                .when(!active, |b| b.ghost())
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.mcp_ui.form_auth_type = auth;
                                        cx.notify();
                                    },
                                ))
                            }),
                        )
                        .into_any_element(),
                    &theme,
                ),
            )
            .when(self.mcp_ui.form_auth_type != McpAuthType::None, |el| {
                el.child(
                    self.form_row(
                        t(
                            lang,
                            "ヘッダー名 / 環境変数名",
                            "Header / Env Variable Name",
                        ),
                        Input::new(&self.mcp_ui.auth_header_input)
                            .small()
                            .into_any_element(),
                        &theme,
                    ),
                )
                .child(
                    self.form_row(
                        t(
                            lang,
                            "認証シークレット (OS資格情報ストアに保存)",
                            "Secret (saved in OS credential store)",
                        ),
                        Input::new(&self.mcp_ui.secret_input)
                            .small()
                            .mask_toggle()
                            .into_any_element(),
                        &theme,
                    ),
                )
            })
            .when(!is_stdio, |el| {
                el.child(
                    self.form_row(
                        t(
                            lang,
                            "追加シークレットヘッダー (Name: Value · OS資格情報ストアに保存)",
                            "Additional Secret Headers (Name: Value · OS credential store)",
                        ),
                        div()
                            .h(px(68.0))
                            .child(Textarea::new(&self.mcp_ui.secret_headers_input).h_full())
                            .into_any_element(),
                        &theme,
                    ),
                )
            })
            .when(is_stdio, |el| {
                el.child(
                    self.form_row(
                        t(
                            lang,
                            "シークレット環境変数 (KEY=VALUE · OS資格情報ストアに保存)",
                            "Secret Environment Variables (KEY=VALUE · OS credential store)",
                        ),
                        div()
                            .h(px(68.0))
                            .child(Textarea::new(&self.mcp_ui.secret_env_input).h_full())
                            .into_any_element(),
                        &theme,
                    ),
                )
            })
            .when(
                is_edit
                    && self
                        .mcp_ui
                        .editing_id
                        .as_deref()
                        .and_then(|id| self.mcp_ui.servers.iter().find(|s| s.id == id))
                        .is_some_and(|s| s.credential_ref.is_some()),
                |el| {
                    let clearing = self.mcp_ui.form_clear_secrets;
                    el.child(
                        div().h_flex().items_center().gap_2().child(
                            Button::new("mcp-clear-secrets-toggle")
                                .xsmall()
                                .label(if clearing {
                                    t(
                                        lang,
                                        "保存済みシークレットをクリア: ON（保存時に削除）",
                                        "Clear stored secrets on save: ON",
                                    )
                                } else {
                                    t(lang, "保存済みシークレットをクリア", "Clear stored secrets")
                                })
                                .when(clearing, |b| b.primary())
                                .when(!clearing, |b| b.ghost())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mcp_ui.form_clear_secrets =
                                        !this.mcp_ui.form_clear_secrets;
                                    cx.notify();
                                })),
                        ),
                    )
                },
            )
            .child(
                self.form_row(
                    t(lang, "適用スコープ", "Scope"),
                    div()
                        .h_flex()
                        .gap_2()
                        .child(
                            Button::new("mcp-scope-global")
                                .xsmall()
                                .label("Global")
                                .when(self.mcp_ui.form_scope == McpScope::Global, |b| b.primary())
                                .when(self.mcp_ui.form_scope != McpScope::Global, |b| b.ghost())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mcp_ui.form_scope = McpScope::Global;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("mcp-scope-project")
                                .xsmall()
                                .label(t(lang, "現在のプロジェクト", "Current Project"))
                                .when(self.mcp_ui.form_scope == McpScope::Project, |b| b.primary())
                                .when(self.mcp_ui.form_scope != McpScope::Project, |b| b.ghost())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mcp_ui.form_scope = McpScope::Project;
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                    &theme,
                ),
            )
            .child(
                self.form_row(
                    t(
                        lang,
                        "デフォルト権限 / Read Only",
                        "Default Permission / Read Only",
                    ),
                    div()
                        .h_flex()
                        .gap_2()
                        .child(
                            Button::new("mcp-perm-allow")
                                .xsmall()
                                .label("Allow")
                                .when(
                                    self.mcp_ui.form_permission == McpPermissionMode::Allow,
                                    |b| b.primary(),
                                )
                                .when(
                                    self.mcp_ui.form_permission != McpPermissionMode::Allow,
                                    |b| b.ghost(),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mcp_ui.form_permission = McpPermissionMode::Allow;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("mcp-perm-deny")
                                .xsmall()
                                .label("Deny")
                                .when(
                                    self.mcp_ui.form_permission == McpPermissionMode::Deny,
                                    |b| b.primary(),
                                )
                                .when(
                                    self.mcp_ui.form_permission != McpPermissionMode::Deny,
                                    |b| b.ghost(),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mcp_ui.form_permission = McpPermissionMode::Deny;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("mcp-ro-toggle")
                                .xsmall()
                                .label(if self.mcp_ui.form_read_only_allowed {
                                    t(lang, "Read Only許可: ON", "Read Only Safe: ON")
                                } else {
                                    t(lang, "Read Only許可: OFF", "Read Only Safe: OFF")
                                })
                                .when(self.mcp_ui.form_read_only_allowed, |b| b.primary())
                                .when(!self.mcp_ui.form_read_only_allowed, |b| b.ghost())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mcp_ui.form_read_only_allowed =
                                        !this.mcp_ui.form_read_only_allowed;
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                    &theme,
                ),
            )
            .child(
                self.form_row(
                    t(lang, "タイムアウト (秒)", "Timeout (seconds)"),
                    div()
                        .w(px(120.0))
                        .child(Input::new(&self.mcp_ui.timeout_input).small())
                        .into_any_element(),
                    &theme,
                ),
            )
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .pt_2()
                    .child(
                        Button::new("mcp-save-btn")
                            .small()
                            .primary()
                            .label(t(lang, "保存", "Save"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_mcp_form(window, cx);
                            })),
                    )
                    .child(
                        Button::new("mcp-cancel-btn")
                            .small()
                            .ghost()
                            .label(t(lang, "キャンセル", "Cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mcp_ui.mode = McpPanelMode::Detail;
                                this.mcp_ui.form_error = None;
                                this.focus_settings_root = true;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_mcp_import_json(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;

        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(t(
                lang,
                "JSONからMCPサーバーを登録",
                "Import MCP Servers from JSON",
            )))
            .child(div().text_xs().text_color(theme.muted_foreground).child(t(
                lang,
                "一般的な mcpServers JSON 形式を貼り付けて複数サーバーを一括登録できます。",
                "Paste standard mcpServers JSON to register one or more MCP servers at once.",
            )))
            .when_some(self.mcp_ui.form_error.clone(), |el, err| {
                el.child(
                    div()
                        .p_2()
                        .rounded(px(6.0))
                        .bg(Hsla::from(status_red()).opacity(0.15))
                        .text_xs()
                        .text_color(status_red())
                        .child(err),
                )
            })
            .child(
                div()
                    .h(px(220.0))
                    .child(Textarea::new(&self.mcp_ui.json_import_input).h_full()),
            )
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("mcp-imp-scope-global")
                            .xsmall()
                            .label("Global")
                            .when(self.mcp_ui.import_scope == McpScope::Global, |b| {
                                b.primary()
                            })
                            .when(self.mcp_ui.import_scope != McpScope::Global, |b| b.ghost())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mcp_ui.import_scope = McpScope::Global;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("mcp-imp-scope-project")
                            .xsmall()
                            .label(t(lang, "現在のプロジェクト", "Current Project"))
                            .when(self.mcp_ui.import_scope == McpScope::Project, |b| {
                                b.primary()
                            })
                            .when(self.mcp_ui.import_scope != McpScope::Project, |b| b.ghost())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mcp_ui.import_scope = McpScope::Project;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("mcp-imp-enable-toggle")
                            .xsmall()
                            .label(if self.mcp_ui.import_enable_after {
                                t(lang, "登録後に有効化: ON", "Enable after import: ON")
                            } else {
                                t(
                                    lang,
                                    "登録後に有効化: OFF (確認後)",
                                    "Enable after import: OFF",
                                )
                            })
                            .when(self.mcp_ui.import_enable_after, |b| b.primary())
                            .when(!self.mcp_ui.import_enable_after, |b| b.ghost())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mcp_ui.import_enable_after = !this.mcp_ui.import_enable_after;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(
                        Button::new("mcp-do-import-btn")
                            .small()
                            .primary()
                            .label(t(lang, "インポート実行", "Import"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_mcp_json_import(cx);
                            })),
                    )
                    .child(
                        Button::new("mcp-cancel-import-btn")
                            .small()
                            .ghost()
                            .label(t(lang, "キャンセル", "Cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mcp_ui.mode = McpPanelMode::Detail;
                                this.mcp_ui.form_error = None;
                                this.focus_settings_root = true;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_mcp_detail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;

        let Some(server) = self
            .mcp_ui
            .selected_id
            .as_deref()
            .and_then(|id| self.mcp_ui.servers.iter().find(|s| s.id == id))
            .cloned()
        else {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(t(
                    lang,
                    "左の一覧からMCPサーバーを選択するか、新しく追加してください。",
                    "Select an MCP server on the left or add a new one.",
                ))
                .into_any_element();
        };

        let srv_id = server.id.clone();
        let srv_for_edit = server.clone();
        let testing = self.mcp_ui.testing_ids.contains(&server.id);
        let health = self.mcp_ui.health.get(&server.id).cloned();
        let project_id = self.selected_project_id.clone();
        let proj_assignment = project_id.as_deref().and_then(|pid| {
            self.mcp_ui
                .assignments
                .iter()
                .find(|a| {
                    a.server_id == server.id && a.scope == McpScope::Project && a.scope_id == pid
                })
                .cloned()
        });

        div()
            .id("mcp-detail-scroll")
            .v_flex()
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .gap_3()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(server.name.clone()),
                            )
                            .when(!server.description.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(server.description.clone()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_1()
                            .child({
                                let id = srv_id.clone();
                                let enabled = server.enabled;
                                Button::new("mcp-toggle-enabled")
                                    .xsmall()
                                    .label(if enabled {
                                        t(lang, "有効", "Enabled")
                                    } else {
                                        t(lang, "無効", "Disabled")
                                    })
                                    .when(enabled, |b| b.primary())
                                    .when(!enabled, |b| b.ghost())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let _ = this.mcp_ui.registry.set_enabled(&id, !enabled);
                                        this.refresh_mcp_state();
                                        cx.notify();
                                    }))
                            })
                            .child({
                                let id = srv_id.clone();
                                Button::new("mcp-test-btn")
                                    .xsmall()
                                    .ghost()
                                    .disabled(testing)
                                    .label(if testing {
                                        t(lang, "テスト中...", "Testing...")
                                    } else {
                                        t(lang, "接続テスト", "Test Connection")
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.start_test_mcp_server(id.clone(), cx);
                                    }))
                            })
                            .child(
                                Button::new("mcp-edit-btn")
                                    .xsmall()
                                    .ghost()
                                    .label(t(lang, "編集", "Edit"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.begin_edit_mcp_server(&srv_for_edit, window, cx);
                                    })),
                            )
                            .child({
                                let id = srv_id.clone();
                                Button::new("mcp-delete-btn")
                                    .xsmall()
                                    .ghost()
                                    .label(t(lang, "削除", "Delete"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let _ = this.mcp_ui.registry.delete_server(&id);
                                        this.mcp_ui.health.remove(&id);
                                        this.refresh_mcp_state();
                                        cx.notify();
                                    }))
                            }),
                    ),
            )
            // Config summary card
            .child(
                div()
                    .v_flex()
                    .p_3()
                    .gap_1p5()
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary.opacity(0.4))
                    .text_xs()
                    .child(format!(
                        "{}: {}",
                        t(lang, "トランスポート", "Transport"),
                        server.transport.label()
                    ))
                    .when(server.transport == McpTransportKind::Stdio, |el| {
                        el.child(format!(
                            "{}: {} {}",
                            t(lang, "コマンド", "Command"),
                            server.command,
                            server.args.join(" ")
                        ))
                        .child(format!(
                            "{}: {}",
                            t(lang, "実行環境", "Execution"),
                            server.exec_mode.label()
                        ))
                    })
                    .when(server.transport == McpTransportKind::StreamableHttp, |el| {
                        el.child(format!("URL: {}", server.url))
                    })
                    .child(format!(
                        "{}: {} · {}: {}s · {}: {} · Read Only: {}",
                        t(lang, "スコープ", "Scope"),
                        server.scope.as_str(),
                        t(lang, "タイムアウト", "Timeout"),
                        server.timeout_secs,
                        t(lang, "権限", "Permission"),
                        server.default_permission.as_str(),
                        if server.read_only_allowed {
                            "Allowed"
                        } else {
                            "Blocked"
                        }
                    ))
                    .when_some(project_id.clone(), |el, pid| {
                        if server.scope != McpScope::Global {
                            return el;
                        }
                        let cur = proj_assignment.as_ref().and_then(|a| a.enabled);
                        let id_inh = srv_id.clone();
                        let pid_inh = pid.clone();
                        let id_on = srv_id.clone();
                        let pid_on = pid.clone();
                        let id_off = srv_id.clone();
                        let pid_off = pid.clone();
                        el.child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1()
                                .pt_1()
                                .child(div().text_color(theme.muted_foreground).child(t(
                                    lang,
                                    "現在のプロジェクト:",
                                    "Current Project:",
                                )))
                                .child(
                                    Button::new("mcp-proj-inherit")
                                        .xsmall()
                                        .label(t(lang, "継承", "Inherit"))
                                        .when(cur.is_none(), |b| b.primary())
                                        .when(cur.is_some(), |b| b.ghost())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let _ = this.mcp_ui.registry.set_project_assignment(
                                                &id_inh, &pid_inh, None, None,
                                            );
                                            this.refresh_mcp_state();
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("mcp-proj-enable")
                                        .xsmall()
                                        .label(t(lang, "有効", "Enable"))
                                        .when(cur == Some(true), |b| b.primary())
                                        .when(cur != Some(true), |b| b.ghost())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let _ = this.mcp_ui.registry.set_project_assignment(
                                                &id_on,
                                                &pid_on,
                                                Some(true),
                                                None,
                                            );
                                            this.refresh_mcp_state();
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("mcp-proj-disable")
                                        .xsmall()
                                        .label(t(lang, "無効", "Disable"))
                                        .when(cur == Some(false), |b| b.primary())
                                        .when(cur != Some(false), |b| b.ghost())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let _ = this.mcp_ui.registry.set_project_assignment(
                                                &id_off,
                                                &pid_off,
                                                Some(false),
                                                None,
                                            );
                                            this.refresh_mcp_state();
                                            cx.notify();
                                        })),
                                ),
                        )
                    }),
            )
            // Health check error or tool list
            .when_some(health, |el, h| {
                if let Some(err) = h.error {
                    el.child(
                        div()
                            .p_2()
                            .rounded(px(6.0))
                            .bg(theme.red.opacity(0.15))
                            .text_xs()
                            .text_color(theme.red)
                            .child(format!(
                                "{}: {err}",
                                t(lang, "接続エラー", "Connection Error")
                            )),
                    )
                } else {
                    el.child(
                        div()
                            .v_flex()
                            .gap_1p5()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(
                                format!(
                                    "{} ({}) · {}ms",
                                    t(lang, "提供ツール", "Available Tools"),
                                    h.tools.len(),
                                    h.latency_ms
                                ),
                            ))
                            .children(h.tools.into_iter().map(|tool| {
                                let rule = self.mcp_ui.tool_rules.iter().find(|r| {
                                    r.server_id == server.id && r.tool_name == tool.original_name
                                });
                                let perm = rule
                                    .map(|r| r.permission)
                                    .unwrap_or(server.default_permission);
                                let ro_safe = rule
                                    .map(|r| r.read_only_safe)
                                    .unwrap_or(server.read_only_allowed);
                                let sid_perm = server.id.clone();
                                let tname_perm = tool.original_name.clone();
                                let sid_ro = server.id.clone();
                                let tname_ro = tool.original_name.clone();
                                div()
                                    .v_flex()
                                    .p_2()
                                    .gap_1()
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(theme.border)
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(tool.exposed_name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .gap_1()
                                                    .child(
                                                        Button::new(SharedString::from(format!(
                                                            "mcp-tool-perm-{}",
                                                            tool.exposed_name
                                                        )))
                                                        .xsmall()
                                                        .label(match perm {
                                                            McpPermissionMode::Allow => "Allow",
                                                            McpPermissionMode::Ask => {
                                                                "Ask (blocked)"
                                                            }
                                                            McpPermissionMode::Deny => "Deny",
                                                        })
                                                        .when(
                                                            perm == McpPermissionMode::Allow,
                                                            |b| b.primary(),
                                                        )
                                                        .when(
                                                            perm != McpPermissionMode::Allow,
                                                            |b| b.ghost(),
                                                        )
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                let next = if perm
                                                                    == McpPermissionMode::Allow
                                                                {
                                                                    McpPermissionMode::Deny
                                                                } else {
                                                                    McpPermissionMode::Allow
                                                                };
                                                                let _ = this
                                                                    .mcp_ui
                                                                    .registry
                                                                    .set_tool_rule(&McpToolRule {
                                                                        server_id: sid_perm.clone(),
                                                                        tool_name: tname_perm
                                                                            .clone(),
                                                                        permission: next,
                                                                        read_only_safe: ro_safe,
                                                                    });
                                                                this.refresh_mcp_state();
                                                                cx.notify();
                                                            },
                                                        )),
                                                    )
                                                    .child(
                                                        Button::new(SharedString::from(format!(
                                                            "mcp-tool-ro-{}",
                                                            tool.exposed_name
                                                        )))
                                                        .xsmall()
                                                        .label(if ro_safe {
                                                            "RO: Safe"
                                                        } else {
                                                            "RO: Block"
                                                        })
                                                        .when(ro_safe, |b| b.primary())
                                                        .when(!ro_safe, |b| b.ghost())
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                let _ = this
                                                                    .mcp_ui
                                                                    .registry
                                                                    .set_tool_rule(&McpToolRule {
                                                                        server_id: sid_ro.clone(),
                                                                        tool_name: tname_ro.clone(),
                                                                        permission: perm,
                                                                        read_only_safe: !ro_safe,
                                                                    });
                                                                this.refresh_mcp_state();
                                                                cx.notify();
                                                            },
                                                        )),
                                                    ),
                                            ),
                                    )
                                    .when(!tool.description.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(tool.description),
                                        )
                                    })
                            })),
                    )
                }
            })
            // Execution logs
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .pt_2()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t(
                        lang,
                        "実行ログ",
                        "Recent Execution Logs",
                    )))
                    .when(self.mcp_ui.logs.is_empty(), |el| {
                        el.child(div().text_xs().text_color(theme.muted_foreground).child(t(
                            lang,
                            "ログはまだありません",
                            "No execution logs yet",
                        )))
                    })
                    .children(self.mcp_ui.logs.iter().take(20).map(|log| {
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(theme.secondary.opacity(0.3))
                            .text_xs()
                            .child(format!(
                                "{} · {} ({}ms)",
                                log.tool_name, log.status, log.duration_ms
                            ))
                            .when_some(log.error.clone(), |el, err| {
                                el.child(div().text_color(status_red()).truncate().child(err))
                            })
                    })),
            )
            .into_any_element()
    }

    fn form_row(
        &self,
        label: &str,
        control: AnyElement,
        theme: &gpui_component::Theme,
    ) -> impl IntoElement {
        div()
            .v_flex()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(label.to_string()),
            )
            .child(control)
    }
}
