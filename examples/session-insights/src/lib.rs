use same_ext_sdk::{
    export_extension, log, navigation, notifications, serde::{Deserialize, Serialize},
    sessions, storage, DeclarativeUiTree, ExtensionGuest, InboxItemInput, NotifyLevel,
    UiActionResponse, UiAlign, UiButtonVariant, UiListItem, UiNode, UiTextSize, UiTone,
};

const METRICS_KEY: &str = "metrics_v1";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Metrics {
    sessions_started: u64,
    sessions_completed: u64,
    sessions_cancelled: u64,
    sessions_failed: u64,
    tools_completed: u64,
    project_switches: u64,
    last_tool_name: Option<String>,
    last_project_id: Option<String>,
    last_session_id: Option<String>,
}

fn load_metrics() -> Result<Metrics, String> {
    Ok(storage::get_json::<Metrics>(METRICS_KEY)?.unwrap_or_default())
}

fn save_metrics(m: &Metrics) -> Result<(), String> {
    storage::set_json(METRICS_KEY, m)
}

struct SessionInsightsExt;

impl ExtensionGuest for SessionInsightsExt {
    fn on_init() -> Result<(), String> {
        let _ = log::info("Session Insights initialized");
        Ok(())
    }

    fn on_event(topic: &str, payload_json: &str) -> Result<(), String> {
        let payload: serde_json::Value =
            serde_json::from_str(payload_json).unwrap_or(serde_json::Value::Null);
        let mut metrics = load_metrics()?;
        match topic {
            "session.started" => {
                metrics.sessions_started += 1;
                if let Some(sid) = payload.get("session_id").and_then(|v| v.as_str()) {
                    metrics.last_session_id = Some(sid.to_string());
                }
            }
            "session.finished" => {
                let outcome = payload
                    .get("outcome")
                    .and_then(|v| v.as_str())
                    .unwrap_or("completed");
                match outcome {
                    "failed" => {
                        metrics.sessions_failed += 1;
                        let sid = payload
                            .get("session_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("unknown");
                        let _ = notifications::upsert_inbox_item(&InboxItemInput {
                            id: format!("failed:{sid}"),
                            severity: "error".to_string(),
                            title: format!("Session failed ({sid})"),
                            context: "Recorded by Session Insights".to_string(),
                            target_surface: "dashboard".to_string(),
                            action_label: "Open".to_string(),
                            actionable: true,
                        });
                    }
                    "cancelled" => metrics.sessions_cancelled += 1,
                    _ => metrics.sessions_completed += 1,
                }
            }
            "tool.completed" => {
                metrics.tools_completed += 1;
                if let Some(tool) = payload.get("tool_name").and_then(|v| v.as_str()) {
                    metrics.last_tool_name = Some(tool.to_string());
                }
            }
            "project.switched" => {
                metrics.project_switches += 1;
                if let Some(pid) = payload.get("project_id").and_then(|v| v.as_str()) {
                    metrics.last_project_id = Some(pid.to_string());
                }
            }
            _ => {}
        }
        save_metrics(&metrics)
    }

    fn render_surface(
        surface_kind: &str,
        _surface_id: &str,
        _context_json: &str,
    ) -> Result<DeclarativeUiTree, String> {
        let m = load_metrics().unwrap_or_default();
        let active_ctx = sessions::active_context().ok();
        let recent_sessions = sessions::list(
            active_ctx.as_ref().and_then(|c| c.project_id.as_deref()),
        )
        .unwrap_or_default();

        let summary = UiNode::Card {
            title: Some("Execution Metrics".to_string()),
            subtitle: None,
            children: vec![
                UiNode::HStack {
                    gap: 8,
                    padding: 0,
                    align: UiAlign::Center,
                    wrap: true,
                    children: vec![
                        UiNode::Badge {
                            text: format!("Started: {}", m.sessions_started),
                            tone: UiTone::Accent,
                        },
                        UiNode::Badge {
                            text: format!("Completed: {}", m.sessions_completed),
                            tone: UiTone::Success,
                        },
                        UiNode::Badge {
                            text: format!("Failed: {}", m.sessions_failed),
                            tone: if m.sessions_failed > 0 {
                                UiTone::Danger
                            } else {
                                UiTone::Muted
                            },
                        },
                        UiNode::Badge {
                            text: format!("Tools: {}", m.tools_completed),
                            tone: UiTone::Default,
                        },
                    ],
                },
                UiNode::KeyValue {
                    key: "Project switches / Last tool".to_string(),
                    value: format!(
                        "{} · {}",
                        m.project_switches,
                        m.last_tool_name.as_deref().unwrap_or("-"),
                    ),
                    tone: UiTone::Muted,
                },
            ],
        };

        let mut children = vec![
            UiNode::HStack {
                gap: 8,
                padding: 0,
                align: UiAlign::Center,
                wrap: false,
                children: vec![
                    UiNode::Text {
                        text: "Session Insights".to_string(),
                        size: if surface_kind == "panel" {
                            UiTextSize::Base
                        } else {
                            UiTextSize::Lg
                        },
                        tone: UiTone::Default,
                        bold: true,
                    },
                    UiNode::Button {
                        id: "reset-btn".to_string(),
                        label: "Reset".to_string(),
                        variant: UiButtonVariant::Outline,
                        action_id: "reset".to_string(),
                        disabled: false,
                    },
                ],
            },
            summary,
        ];

        if !recent_sessions.is_empty() {
            let items = recent_sessions
                .into_iter()
                .take(10)
                .map(|s| UiListItem {
                    id: s.id.clone(),
                    title: if s.title.is_empty() { s.id } else { s.title },
                    subtitle: Some(format!("{} · {}", s.provider_id, s.updated_at)),
                    badge: Some(s.status),
                    selected: false,
                    tone: UiTone::Default,
                    action_id: None,
                })
                .collect();
            children.push(UiNode::Card {
                title: Some("Project Sessions (Metadata)".to_string()),
                subtitle: None,
                children: vec![UiNode::List {
                    id: "sessions-meta".to_string(),
                    items,
                }],
            });
        }

        Ok(DeclarativeUiTree::new(UiNode::VStack {
            gap: 10,
            padding: 0,
            children,
        }))
    }

    fn on_ui_action(
        surface_kind: &str,
        surface_id: &str,
        action_id: &str,
        _payload_json: &str,
    ) -> Result<UiActionResponse, String> {
        let mut notify = None;
        if action_id == "reset" {
            save_metrics(&Metrics::default())?;
            notify = Some("Metrics reset".to_string());
        }
        let tree = Self::render_surface(surface_kind, surface_id, "{}")?;
        Ok(UiActionResponse {
            tree: Some(tree),
            notify,
            open_view: None,
            ..UiActionResponse::default()
        })
    }

    fn on_command(command_id: &str) -> Result<(), String> {
        match command_id {
            "open" => navigation::open_view("dashboard"),
            "reset" => {
                save_metrics(&Metrics::default())?;
                let _ = notifications::notify(
                    NotifyLevel::Info,
                    "Session Insights",
                    "Counters reset",
                );
                Ok(())
            }
            other => Err(format!("unknown command: {other}")),
        }
    }
}

export_extension!(SessionInsightsExt);
