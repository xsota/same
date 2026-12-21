//! ⌘K / Ctrl+K command palette: a root-level overlay (works from Chat, extension views and
//! Settings) over a pure, filterable command list.
//!
//! Extension commands come from the registration table (`ext::NativeUiExtension::
//! palette_entries`) of enabled extensions only, as `PaletteCommand::Extension`. They can
//! navigate or control runs but never approve a gate (see `ext` module docs).

use super::ext::ExtCommandId;
use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PaletteCommand {
    OpenInbox,
    NewSession,
    ToggleSidebar,
    ToggleRightPane,
    OpenSettings(SettingsSection),
    Extension(ExtCommandId),
    WasmCommand {
        extension_id: String,
        command_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PaletteEntry {
    pub command: PaletteCommand,
    pub label: String,
    pub hint: String,
    pub enabled: bool,
}

/// What the shell's palette entries need to know about the app (plain data, testable).
#[derive(Debug, Clone, Default)]
pub(super) struct PaletteContext {
    pub inbox_count: usize,
}

/// Every command available in `ctx`, in display order: "Open inbox", the enabled
/// extensions' `ext_entries`, then the shell's commands.
pub(super) fn palette_entries(
    ctx: &PaletteContext,
    ext_entries: Vec<PaletteEntry>,
    lang: Language,
) -> Vec<PaletteEntry> {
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
    out.extend(ext_entries);
    let mut push = |command, label: String, hint: String, enabled: bool| {
        out.push(PaletteEntry {
            command,
            label,
            hint,
            enabled,
        })
    };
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
    fn palette_visible_entries(&self, cx: &App) -> Vec<PaletteEntry> {
        let lang = self.config.language;
        let ctx = PaletteContext {
            inbox_count: global_inbox::actionable_count(&self.inbox_items_peek()),
        };
        let mut ext_entries: Vec<PaletteEntry> = self
            .enabled_ui_extensions()
            .into_iter()
            .flat_map(|e| e.palette_entries(self, lang))
            .collect();
        for manifest in self.active_wasm_ui_manifests() {
            let ext_id = manifest.id.as_str().to_string();
            for cmd in &manifest.contributions.commands {
                ext_entries.push(PaletteEntry {
                    command: PaletteCommand::WasmCommand {
                        extension_id: ext_id.clone(),
                        command_id: cmd.id.clone(),
                    },
                    label: match lang {
                        Language::Ja => cmd.label.ja.clone(),
                        Language::En => cmd.label.en.clone(),
                    },
                    hint: cmd.hint.clone(),
                    enabled: true,
                });
            }
        }
        let query = self.command_palette.input.read(cx).value().to_string();
        filter_palette(palette_entries(&ctx, ext_entries, lang), &query)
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
            let command = entry.command.clone();
            self.run_palette_command(command, window, cx);
        }
    }

    pub(super) fn run_palette_command(
        &mut self,
        command: PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_command_palette(window, cx);
        match command {
            PaletteCommand::OpenInbox => self.toggle_global_inbox(window, cx),
            PaletteCommand::Extension(id) => {
                // Gate: a stale entry of a now-disabled extension does nothing.
                if let Some(ext) = self.enabled_ui_extension(id.extension_id) {
                    ext.run_palette_command(self, id, window, cx);
                }
            }
            PaletteCommand::WasmCommand {
                extension_id,
                command_id,
            } => {
                if self
                    .wasm_ui
                    .is_active_ui_extension(&extension_id, &self.extensions_ui.enabled)
                {
                    let manager = self.wasm_ui.manager.clone();
                    let tx = self.ui_tx.clone();
                    let eid = extension_id.clone();
                    self.rt.spawn_blocking(move || {
                        if let Err(err) = manager.invoke_command(&eid, &command_id) {
                            tracing::warn!(extension_id = %eid, "command failed: {err:#}");
                        } else {
                            let _ = tx.send(UiAsyncMsg::WasmHost(
                                same_ext_wasm::WasmHostEvent::UiDirty { extension_id: eid },
                            ));
                        }
                    });
                }
            }
            PaletteCommand::NewSession => {
                self.close_main_view(window, cx);
                self.create_new_session(window, cx);
            }
            PaletteCommand::ToggleSidebar => match self.active_extension_view() {
                Some((ext, view)) => ext.toggle_view_rail(self, view),
                None => self.sidebar_user_expanded = Some(!self.sidebar_expanded()),
            },
            PaletteCommand::ToggleRightPane => self.toggle_right_pane(),
            PaletteCommand::OpenSettings(section) => self.open_settings(section),
        }
    }

    /// Ctrl+B / palette "Toggle right pane": the extension view's own right pane while one
    /// is shown, the chat right panel everywhere else.
    pub(super) fn toggle_right_pane(&mut self) {
        match self.active_extension_view() {
            Some((ext, view)) => ext.toggle_view_right_pane(self, view),
            None => self.show_right_panel = !self.show_right_panel,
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
                            this.run_palette_command(command.clone(), window, cx);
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
    fn shell_palette_has_no_extension_commands_without_enabled_extensions() {
        // Disabled extensions contribute no entries (the shell only asks enabled ones).
        let entries = palette_entries(&PaletteContext { inbox_count: 1 }, Vec::new(), Language::En);
        assert!(!entries
            .iter()
            .any(|e| matches!(e.command, PaletteCommand::Extension(_))));
        let has = |c: PaletteCommand| entries.iter().any(|e| e.command == c);
        assert!(has(PaletteCommand::OpenInbox));
        assert!(has(PaletteCommand::NewSession));
        assert!(has(PaletteCommand::OpenSettings(
            SettingsSection::Extensions
        )));
    }
}
