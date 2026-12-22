use same_ext_sdk::{
    export_extension, log, navigation, notifications, serde::{Deserialize, Serialize}, settings,
    storage, DeclarativeUiTree, ExtensionGuest, NotifyLevel, UiActionResponse, UiButtonVariant,
    UiListItem, UiNode, UiTextSize, UiTone,
};

const NOTES_KEY: &str = "notes_v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NoteItem {
    id: u64,
    text: String,
    tag: String,
    pinned: bool,
}

fn load_notes() -> Result<Vec<NoteItem>, String> {
    Ok(storage::get_json::<Vec<NoteItem>>(NOTES_KEY)?.unwrap_or_default())
}

fn save_notes(notes: &[NoteItem]) -> Result<(), String> {
    storage::set_json(NOTES_KEY, &notes)
}

fn default_tag() -> String {
    settings::get_json::<String>("default_tag")
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "general".to_string())
}

fn add_note_record(text: &str, pinned: bool) -> Result<NoteItem, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("note text cannot be empty".to_string());
    }
    let mut notes = load_notes()?;
    let next_id = notes.iter().map(|n| n.id).max().unwrap_or(0) + 1;
    let item = NoteItem {
        id: next_id,
        text: trimmed.to_string(),
        tag: default_tag(),
        pinned,
    };
    notes.push(item.clone());
    save_notes(&notes)?;
    Ok(item)
}

struct QuickNotesExt;

impl ExtensionGuest for QuickNotesExt {
    fn on_init() -> Result<(), String> {
        let _ = log::info("Quick Notes initialized");
        Ok(())
    }

    fn on_migrate(from_version: u32, to_version: u32) -> Result<(), String> {
        let _ = log::info(&format!("Quick Notes migrating {from_version} -> {to_version}"));
        Ok(())
    }

    fn render_surface(
        surface_kind: &str,
        _surface_id: &str,
        _context_json: &str,
    ) -> Result<DeclarativeUiTree, String> {
        let notes = load_notes().unwrap_or_default();
        if surface_kind == "sidebar" {
            let pinned: Vec<UiListItem> = notes
                .iter()
                .filter(|n| n.pinned)
                .map(|n| UiListItem {
                    id: n.id.to_string(),
                    title: n.text.clone(),
                    subtitle: Some(format!("#{}", n.tag)),
                    badge: Some("PIN".to_string()),
                    selected: true,
                    tone: UiTone::Accent,
                    action_id: Some("open_main".to_string()),
                })
                .collect();
            let mut children = Vec::new();
            if pinned.is_empty() {
                children.push(UiNode::Text {
                    text: "No pinned notes yet.".to_string(),
                    size: UiTextSize::Xs,
                    tone: UiTone::Muted,
                    bold: false,
                });
            } else {
                children.push(UiNode::List {
                    id: "sidebar-pinned".to_string(),
                    items: pinned,
                });
            }
            children.push(UiNode::Button {
                id: "open-notes-btn".to_string(),
                label: "Open Notes".to_string(),
                variant: UiButtonVariant::Outline,
                action_id: "open_main".to_string(),
                disabled: false,
            });
            return Ok(DeclarativeUiTree::new(UiNode::VStack {
                gap: 8,
                padding: 0,
                children,
            }));
        }

        let list_items: Vec<UiListItem> = notes
            .iter()
            .rev()
            .map(|n| UiListItem {
                id: n.id.to_string(),
                title: n.text.clone(),
                subtitle: Some(format!("#{} (click to toggle pin)", n.tag)),
                badge: if n.pinned {
                    Some("Pinned".to_string())
                } else {
                    None
                },
                selected: n.pinned,
                tone: if n.pinned {
                    UiTone::Accent
                } else {
                    UiTone::Default
                },
                action_id: Some(format!("toggle_pin:{}", n.id)),
            })
            .collect();

        Ok(DeclarativeUiTree::new(UiNode::VStack {
            gap: 12,
            padding: 0,
            children: vec![
                UiNode::HStack {
                    gap: 8,
                    padding: 0,
                    align: same_ext_sdk::UiAlign::Center,
                    wrap: true,
                    children: vec![
                        UiNode::Text {
                            text: "Quick Notes".to_string(),
                            size: UiTextSize::Lg,
                            tone: UiTone::Default,
                            bold: true,
                        },
                        UiNode::Badge {
                            text: format!("{} notes", notes.len()),
                            tone: UiTone::Accent,
                        },
                    ],
                },
                UiNode::HStack {
                    gap: 8,
                    padding: 0,
                    align: same_ext_sdk::UiAlign::Center,
                    wrap: true,
                    children: vec![
                        UiNode::TextInput {
                            id: "note-input".to_string(),
                            state_key: "new_note".to_string(),
                            value: String::new(),
                            placeholder: Some("Write a quick note...".to_string()),
                            submit_action_id: Some("add_note".to_string()),
                        },
                        UiNode::Button {
                            id: "add-note-btn".to_string(),
                            label: "Add".to_string(),
                            variant: UiButtonVariant::Primary,
                            action_id: "add_note".to_string(),
                            disabled: false,
                        },
                        UiNode::Button {
                            id: "clear-notes-btn".to_string(),
                            label: "Clear".to_string(),
                            variant: UiButtonVariant::Ghost,
                            action_id: "clear_all".to_string(),
                            disabled: false,
                        },
                    ],
                },
                if list_items.is_empty() {
                    UiNode::EmptyState {
                        title: "No notes saved yet".to_string(),
                        description: Some(
                            "Add one above or via MCP tool quick_notes_add.".to_string(),
                        ),
                    }
                } else {
                    UiNode::List {
                        id: "notes-list".to_string(),
                        items: list_items,
                    }
                },
            ],
        }))
    }

    fn on_ui_action(
        surface_kind: &str,
        surface_id: &str,
        action_id: &str,
        payload_json: &str,
    ) -> Result<UiActionResponse, String> {
        let mut notify = None;
        let mut open_view = None;
        if action_id == "open_main" {
            open_view = Some("notes".to_string());
        } else if action_id == "add_note" {
            let parsed: serde_json::Value =
                serde_json::from_str(payload_json).unwrap_or(serde_json::Value::Null);
            let text = parsed
                .get("new_note")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !text.trim().is_empty() {
                add_note_record(text, false)?;
                notify = Some("Saved note".to_string());
            }
        } else if let Some(id_str) = action_id.strip_prefix("toggle_pin:") {
            if let Ok(target_id) = id_str.parse::<u64>() {
                let mut notes = load_notes()?;
                for n in &mut notes {
                    if n.id == target_id {
                        n.pinned = !n.pinned;
                    }
                }
                save_notes(&notes)?;
            }
        } else if action_id == "clear_all" {
            save_notes(&[])?;
            notify = Some("Cleared notes".to_string());
        }

        let tree = Self::render_surface(surface_kind, surface_id, "{}")?;
        Ok(UiActionResponse {
            tree: Some(tree),
            notify,
            open_view,
            ..UiActionResponse::default()
        })
    }

    fn on_command(command_id: &str) -> Result<(), String> {
        match command_id {
            "open" => navigation::open_view("notes"),
            "add-sample" => {
                add_note_record("Sample note from command palette", true)?;
                let _ = notifications::notify(
                    NotifyLevel::Success,
                    "Quick Notes",
                    "Added pinned sample note",
                );
                Ok(())
            }
            other => Err(format!("unknown command: {other}")),
        }
    }

    fn call_mcp_tool(tool_name: &str, args_json: &str) -> Result<String, String> {
        match tool_name {
            "quick_notes_list" => {
                let notes = load_notes()?;
                Ok(serde_json::json!({ "notes": notes }).to_string())
            }
            "quick_notes_add" => {
                let args: serde_json::Value =
                    serde_json::from_str(args_json).map_err(|e| e.to_string())?;
                let text = args
                    .get("text")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing string field `text`".to_string())?;
                let pinned = args
                    .get("pinned")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let item = add_note_record(text, pinned)?;
                let _ = notifications::notify(
                    NotifyLevel::Info,
                    "Quick Notes",
                    &format!("AI saved note #{}", item.id),
                );
                Ok(serde_json::json!({ "saved": item }).to_string())
            }
            other => Err(format!("unknown tool: {other}")),
        }
    }
}

export_extension!(QuickNotesExt);
