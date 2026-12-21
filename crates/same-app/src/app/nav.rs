//! Navigation chrome of the shell:
//!
//! * the Chat / extension-view segmented switch in the title bar (extension segments come
//!   from the registration table, enabled extensions only),
//! * the 56px icon rail used when a rail is collapsed (automatically in Compact windows).

use super::responsive::RAIL_COLLAPSED_WIDTH;
use super::*;

/// Short monogram of a title for the collapsed icon rail.
pub(super) fn monogram(title: &str) -> String {
    title
        .trim()
        .trim_start_matches(['↳', ' '])
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "?".to_string())
}

impl SameAppView {
    /// Title bar segmented switch: Chat plus one segment per view of each enabled extension.
    pub(super) fn render_view_segment(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.config.language;
        let compact = self.breakpoint().is_compact();
        let on_chat = self.active_view == MainView::Chat;
        let seg = |id: ElementId, active: bool, icon: IconName, label: &'static str| {
            div()
                .id(id)
                .h_flex()
                .items_center()
                .gap_1()
                .h(px(22.0))
                .px_2()
                .rounded(px(5.0))
                .text_xs()
                .cursor_pointer()
                .when(active, |d| {
                    d.bg(theme.background)
                        .text_color(theme.foreground)
                        .font_weight(FontWeight::SEMIBOLD)
                        .shadow_xs()
                })
                .when(!active, |d| {
                    d.text_color(theme.muted_foreground)
                        .hover(|s| s.text_color(theme.foreground))
                })
                .child(Icon::new(icon).xsmall())
                .when(!compact, |d| d.child(label))
                .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
        };
        let mut ext_segments: Vec<AnyElement> = self
            .enabled_ui_extensions()
            .into_iter()
            .flat_map(|ext| ext.view_segments().into_iter().map(move |s| (ext, s)))
            .map(|(ext, s)| {
                let view = s.view;
                let tooltip = t(lang, s.tooltip_ja, s.tooltip_en);
                seg(
                    SharedString::from(format!("tb-seg-{}-{}", view.extension_id, view.view))
                        .into(),
                    self.active_view == MainView::Extension(view),
                    s.icon,
                    t(lang, s.label_ja, s.label_en),
                )
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tooltip).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.active_view != MainView::Extension(view) {
                        ext.open_view(this, view);
                    }
                    cx.notify();
                }))
                .into_any_element()
            })
            .collect();
        for manifest in self.active_wasm_ui_manifests() {
            let ext_id = manifest.id.as_str().to_string();
            for view_def in &manifest.contributions.views {
                let eid = ext_id.clone();
                let vid = view_def.id.clone();
                let label = match lang {
                    Language::Ja => view_def.label.ja.clone(),
                    Language::En => view_def.label.en.clone(),
                };
                let is_active = self.active_view
                    == MainView::WasmExtension {
                        extension_id: eid.clone(),
                        view_id: vid.clone(),
                    };
                let el = div()
                    .id(SharedString::from(format!("tb-seg-wasm-{eid}-{vid}")))
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .h(px(22.0))
                    .px_2()
                    .rounded(px(5.0))
                    .text_xs()
                    .cursor_pointer()
                    .when(is_active, |d| {
                        d.bg(theme.background)
                            .text_color(theme.foreground)
                            .font_weight(FontWeight::SEMIBOLD)
                            .shadow_xs()
                    })
                    .when(!is_active, |d| {
                        d.text_color(theme.muted_foreground)
                            .hover(|s| s.text_color(theme.foreground))
                    })
                    .child(Icon::new(IconName::LayoutDashboard).xsmall())
                    .when(!compact, |d| d.child(label))
                    .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_wasm_view(&eid, &vid);
                        cx.notify();
                    }))
                    .into_any_element();
                ext_segments.push(el);
            }
        }
        div()
            .h_flex()
            .items_center()
            .flex_shrink_0()
            .p(px(2.0))
            .gap(px(2.0))
            .rounded(px(7.0))
            .bg(theme.muted)
            .child(
                seg(
                    "tb-seg-chat".into(),
                    on_chat,
                    IconName::Bot,
                    t(lang, "チャット", "Chat"),
                )
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(t(lang, "チャット", "Chat"))
                        .build(window, cx)
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    this.close_main_view(window, cx);
                    cx.notify();
                })),
            )
            .children(ext_segments)
            .into_any_element()
    }

    /// Rail collapse / expand toggle button.
    pub(super) fn rail_toggle_button(
        &self,
        id: &'static str,
        expanded: bool,
        board: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let lang = self.config.language;
        Button::new(id)
            .xsmall()
            .ghost()
            .icon(if expanded {
                IconName::PanelLeftClose
            } else {
                IconName::PanelLeftOpen
            })
            .tooltip(if expanded {
                t(lang, "サイドバーを折りたたむ", "Collapse sidebar")
            } else {
                t(lang, "サイドバーを開く", "Expand sidebar")
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if board {
                    this.board_rail_user_expanded = Some(!this.board_rail_expanded());
                } else {
                    this.sidebar_user_expanded = Some(!this.sidebar_expanded());
                }
                cx.notify();
            }))
    }

    /// The 56px chat sidebar icon rail.
    pub(super) fn render_sidebar_collapsed(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let mut rows: Vec<AnyElement> = self
            .enabled_ui_extensions()
            .into_iter()
            .flat_map(|ext| ext.sidebar_sections(self, true, cx))
            .collect();
        for manifest in self.active_wasm_ui_manifests() {
            if let Some(first_view) = manifest.contributions.views.first() {
                let eid = manifest.id.as_str().to_string();
                let vid = first_view.id.clone();
                let title = match lang {
                    Language::Ja => manifest.name.ja.clone(),
                    Language::En => manifest.name.en.clone(),
                };
                let mono = monogram(&title);
                rows.push(
                    Button::new(SharedString::from(format!("rail-wasm-{eid}")))
                        .xsmall()
                        .ghost()
                        .label(mono)
                        .tooltip(title)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_wasm_view(&eid, &vid);
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
        }
        div()
            .v_flex()
            .w(px(RAIL_COLLAPSED_WIDTH))
            .h_full()
            .flex_shrink_0()
            .items_center()
            .py_2()
            .gap_1()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
            .child(self.rail_toggle_button("sidebar-rail-toggle", false, false, cx))
            .child(
                Button::new("sidebar-rail-new-session")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Plus)
                    .tooltip(t(lang, "新しいセッション (Ctrl+N)", "New session (Ctrl+N)"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.create_new_session(window, cx);
                        cx.notify();
                    })),
            )
            .child(div().w(px(28.0)).h(px(1.0)).my_1().bg(theme.border))
            .child(
                div()
                    .id("sidebar-rail-quests")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_center()
                    .gap_1()
                    .overflow_y_scroll()
                    .children(rows),
            )
            .child(
                Button::new("sidebar-rail-settings")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Settings)
                    .tooltip(t(lang, "設定", "Settings"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let section = this.settings_section;
                        this.open_settings(section);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monogram_uses_first_visible_char() {
        assert_eq!(monogram("alpha"), "A");
        assert_eq!(monogram("↳ beta"), "B");
        assert_eq!(monogram("日本語"), "日");
        assert_eq!(monogram("  "), "?");
    }
}
