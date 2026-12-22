//! Rendering of a message body that contains inline blocks, and the block chrome
//! (source toggle, copy, reset, collapse, enlarge) shared by every extension.

use super::super::inline_ui_renderer::{render_inline_ui_node, InlineRenderCtx};
use super::super::{status_amber, status_red, SameAppView};
use super::split::{fenced_source, Block, Segment};
use super::{text_fields, BlockKey, Outcome, Route, Row};
use crate::i18n::t;
use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, ClipboardItem, Context, InteractiveElement,
    IntoElement, ParentElement, SharedString, StatefulInteractiveElement as _, Styled,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::text::TextView;
use gpui_component::{ActiveTheme as _, ElementExt as _, Sizable as _, StyledExt as _};
use same_core::Message;

const PLACEHOLDER_HEIGHT: f32 = 120.0;
const COMPACT_WIDTH: f32 = 320.0;
const MAX_FEED_WIDTH: f32 = 920.0;
const MODAL_WIDTH: f32 = 1100.0;

impl SameAppView {
    /// The body of an assistant message as Markdown runs and inline blocks, or
    /// `None` when it has no routed block.
    pub(in crate::app) fn render_chat_inline_body(
        &self,
        ix: usize,
        msg: &Message,
        body: &str,
        live: bool,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (segments, routes) = self.chat_inline_segments(body, live)?;
        let row = Row { ix, compact };
        let children: Vec<AnyElement> = segments
            .iter()
            .enumerate()
            .filter_map(|(n, segment)| match segment {
                Segment::Markdown(range) => {
                    let cache_key = format!("{}:{}:{n}", msg.session_id, msg.id);
                    let owner = BlockKey {
                        session_id: msg.session_id.clone(),
                        message_id: msg.id.clone(),
                        block: 0,
                    };
                    let text = &body[range.clone()];
                    let state = self.chat_inline_markdown(&cache_key, text, &owner, row, cx);
                    Some(TextView::new(&state).selectable(true).into_any_element())
                }
                Segment::Block(block) => {
                    let route = routes.iter().find(|r| r.fence == block.fence)?;
                    Some(self.render_chat_inline_block(msg, block, route, live, row, cx))
                }
            })
            .collect();
        Some(
            div()
                .v_flex()
                .w_full()
                .gap_2()
                .children(children)
                .into_any_element(),
        )
    }

    fn render_chat_inline_block(
        &self,
        msg: &Message,
        block: &Block,
        route: &Route,
        live: bool,
        row: Row,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = BlockKey {
            session_id: msg.session_id.clone(),
            message_id: msg.id.clone(),
            block: block.index,
        };
        let (outcome, changing) = self.resolve_chat_inline_block(&key, block, route, live, row);
        let ui = self.chat_inline.view_state(&key);
        let has_state = !self.chat_inline_state(&key, !live).is_empty();
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let id = key.element_id();
        let button = |suffix: &str, label: &'static str| {
            Button::new(SharedString::from(format!("{id}-{suffix}")))
                .xsmall()
                .ghost()
                .label(label)
        };

        let has_tree = matches!(outcome, Some(Ok(_)));
        let failed = matches!(outcome, Some(Err(_)));
        let source = block.body.clone();
        let header = div()
            .h_flex()
            .flex_wrap()
            .gap_1()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(block.fence.clone()),
            )
            .when(has_tree, |el| {
                let key = key.clone();
                let label = if ui.show_source {
                    t(lang, "表示", "View")
                } else {
                    t(lang, "ソース", "Source")
                };
                el.child(
                    button("source", label).on_click(cx.listener(move |this, _, _, cx| {
                        this.chat_inline
                            .update_view_state(&key, |ui| ui.show_source = !ui.show_source);
                        this.chat_inline_changed(&key, cx);
                    })),
                )
            })
            .child(
                button("copy", t(lang, "コピー", "Copy")).on_click(cx.listener(
                    move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(source.clone()));
                        this.note(
                            super::NoteKind::Info,
                            t(this.config.language, "コピーしました", "Copied"),
                        );
                        cx.notify();
                    },
                )),
            )
            .when(!live && (has_state || failed), |el| {
                let key = key.clone();
                el.child(button("reset", t(lang, "リセット", "Reset")).on_click(
                    cx.listener(move |this, _, _, cx| this.reset_chat_inline_block(&key, cx)),
                ))
            })
            .when(has_tree && block.closed, |el| {
                let key = key.clone();
                el.child(
                    button("expand", t(lang, "拡大", "Expand")).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.chat_inline.modal = Some(key.clone());
                            cx.notify();
                        },
                    )),
                )
            })
            .child({
                let key = key.clone();
                let label = if ui.collapsed {
                    t(lang, "開く", "Show")
                } else {
                    t(lang, "折りたたむ", "Collapse")
                };
                button("collapse", label).on_click(cx.listener(move |this, _, _, cx| {
                    this.chat_inline
                        .update_view_state(&key, |ui| ui.collapsed = !ui.collapsed);
                    this.chat_inline_changed(&key, cx);
                }))
            });

        let content = (!ui.collapsed).then(|| {
            if ui.show_source {
                self.render_chat_inline_source(&key, &block.body, row, cx)
            } else {
                let rendered =
                    self.render_chat_inline_outcome(&key, &block.body, outcome, false, row, cx);
                // Never shrink while the content is still changing, so the feed
                // does not jump under the reader.
                let height = ui.height.clone();
                div()
                    .w_full()
                    .when(changing, |el| el.min_h(height.get()))
                    .child(rendered)
                    .on_prepaint(move |bounds, _, _| height.set(bounds.size.height))
                    .into_any_element()
            }
        });

        div()
            .v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .p_2()
            .rounded(px(8.0))
            .border_1()
            .border_color(theme.border)
            .child(header)
            .when(!route.conflicts.is_empty(), |el| {
                el.child(div().text_xs().text_color(status_amber()).child(format!(
                    "{}: {} ({} {})",
                    t(lang, "識別子が競合しています", "Fence identifier conflict"),
                    route.conflicts.join(", "),
                    t(lang, "使用中", "using"),
                    route.extension_id,
                )))
            })
            .when_some(content, |el, content| el.child(content))
            .when_some(ui.confirm_submit.clone(), |el, prompt| {
                el.child(self.render_chat_inline_confirm(&key, prompt, row, cx))
            })
            .into_any_element()
    }

    fn render_chat_inline_source(
        &self,
        key: &BlockKey,
        source: &str,
        row: Row,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cache_key = format!("{}:{}:src{}", key.session_id, key.message_id, key.block);
        let state = self.chat_inline_markdown(&cache_key, &fenced_source(source), key, row, cx);
        TextView::new(&state).selectable(true).into_any_element()
    }

    fn render_chat_inline_outcome(
        &self,
        key: &BlockKey,
        source: &str,
        outcome: Option<Outcome>,
        modal: bool,
        row: Row,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        match outcome {
            Some(Ok(tree)) => {
                // Gating of actions happens in the host, not in the widgets.
                let store = self
                    .chat_inline
                    .blocks
                    .borrow_mut()
                    .get(key)
                    .map(|e| (std::rc::Rc::clone(&e.store), e.inputs.clone()));
                let Some((store, text_inputs)) = store else {
                    return div().into_any_element();
                };
                let store = store.borrow();
                let view = cx.entity().downgrade();
                let scope = key.element_id();
                let key = key.clone();
                let mut fields = Vec::new();
                text_fields(&tree.root, &mut fields);
                if fields
                    .iter()
                    .any(|f| !text_inputs.contains_key(&(scope.clone(), f.state_key.to_string())))
                {
                    // The root render creates the fields on the next pass.
                    let id = cx.entity_id();
                    cx.defer(move |cx| cx.notify(id));
                }
                let (surface, width) = if modal {
                    (format!("{scope}-modal"), MODAL_WIDTH)
                } else {
                    (compact_id(&scope, row), self.chat_inline_width(row))
                };
                let context = InlineRenderCtx {
                    scope_id: &scope,
                    surface_key: &surface,
                    available_width: width,
                    lang,
                    theme: &theme,
                    store: &store,
                    text_inputs: &text_inputs,
                };
                render_inline_ui_node(&context, &tree.root, 0, move |event, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.chat_inline_event(key.clone(), event, window, cx)
                    });
                })
            }
            Some(Err(error)) => div()
                .v_flex()
                .gap_1()
                .child(div().text_xs().text_color(status_red()).child(format!(
                    "{}: {error}",
                    t(
                        lang,
                        "このブロックは表示できません",
                        "This block cannot be shown"
                    )
                )))
                .child(self.render_chat_inline_source(key, source, row, cx))
                .into_any_element(),
            None => div()
                .h(px(PLACEHOLDER_HEIGHT))
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .bg(theme.secondary)
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(t(lang, "UI を生成しています…", "Generating UI…"))
                .into_any_element(),
        }
    }

    fn render_chat_inline_confirm(
        &self,
        key: &BlockKey,
        prompt: String,
        row: Row,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let id = compact_id(&key.element_id(), row);
        let send = key.clone();
        let cancel = key.clone();
        div()
            .v_flex()
            .gap_2()
            .p_2()
            .rounded(px(6.0))
            .bg(theme.secondary)
            .text_xs()
            .child(t(
                lang,
                "生成 UI が次のメッセージの送信を提案しています",
                "The generated UI proposes sending this message",
            ))
            .child(
                div()
                    .id(SharedString::from(format!("{id}-prompt")))
                    .max_h(px(160.0))
                    .overflow_y_scroll()
                    .font_family(theme.mono_font_family.clone())
                    .child(prompt),
            )
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(
                        Button::new(SharedString::from(format!("{id}-send")))
                            .xsmall()
                            .primary()
                            .label(t(lang, "送信", "Send"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.confirm_chat_inline_submit(&send, window, cx)
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("{id}-cancel")))
                            .xsmall()
                            .ghost()
                            .label(t(lang, "キャンセル", "Cancel"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.chat_inline
                                    .update_view_state(&cancel, |ui| ui.confirm_submit = None);
                                this.chat_inline_changed(&cancel, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    /// The enlarged view of one block.
    pub(in crate::app) fn render_chat_inline_modal(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let key = self.chat_inline.modal.clone()?;
        let (outcome, source) = {
            let mut blocks = self.chat_inline.blocks.borrow_mut();
            let entry = blocks.get(&key)?;
            (entry.outcome.clone(), entry.body.clone())
        };
        let confirm = self.chat_inline.view_state(&key).confirm_submit;
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let row = Row {
            ix: 0,
            compact: false,
        };
        let body = self.render_chat_inline_outcome(&key, &source, outcome, true, row, cx);
        Some(
            div()
                .id("chat-inline-overlay")
                .absolute()
                .inset_0()
                .occlude()
                .bg(gpui::hsla(0.0, 0.0, 0.0, 0.5))
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .child(
                    div()
                        .v_flex()
                        .w_full()
                        .max_w(px(1200.0))
                        .max_h_full()
                        .p_4()
                        .gap_3()
                        .rounded(px(10.0))
                        .bg(theme.background)
                        .border_1()
                        .border_color(theme.border)
                        .shadow_lg()
                        .child(
                            div().h_flex().justify_end().child(
                                Button::new("chat-inline-modal-close")
                                    .xsmall()
                                    .ghost()
                                    .label(t(lang, "閉じる", "Close"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.chat_inline.close_modal();
                                        cx.notify();
                                    })),
                            ),
                        )
                        .child(
                            div()
                                .id("chat-inline-modal-body")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .child(body),
                        )
                        .when_some(confirm, |el, prompt| {
                            el.child(self.render_chat_inline_confirm(&key, prompt, row, cx))
                        }),
                )
                .into_any_element(),
        )
    }
}

impl SameAppView {
    /// Approximate width available to a block, for responsive widgets.
    fn chat_inline_width(&self, row: Row) -> f32 {
        if row.compact {
            return COMPACT_WIDTH;
        }
        // Not `self.feed`: this runs inside its item callback.
        let viewport = self.chat_inline.feed_width.get();
        if viewport <= 0.0 {
            MAX_FEED_WIDTH
        } else {
            (viewport.min(MAX_FEED_WIDTH) - 56.0).max(COMPACT_WIDTH)
        }
    }
}

/// Element ids must differ between the main feed and the side chat.
fn compact_id(id: &str, row: Row) -> String {
    if row.compact {
        format!("side-{id}")
    } else {
        id.to_string()
    }
}
