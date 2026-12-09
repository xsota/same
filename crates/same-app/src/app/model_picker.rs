//! Shared provider and model pickers for the composer and Quest plan review.
//! New model selection surfaces should use `SameAppView::render_model_picker`.

use super::{agent_exec, ModelExecution, NoteKind, SameAppView, SettingsSection};
use crate::i18n::t;
use crate::theme::{status_amber, status_green, status_red};
use gpui::{
    div, px, App, AppContext as _, Context, Focusable as _, Hsla, InteractiveElement, IntoElement,
    ParentElement, RenderOnce, SharedString, Styled, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::command::{Command, CommandItem, CommandState};
use gpui_component::popover::Popover;
use gpui_component::{Disableable as _, Sizable as _, StyledExt as _};
use same_agent::ProviderCheckResult;
use same_core::ProviderEnvScope;
use std::rc::Rc;

pub(super) struct ModelPicker<'a> {
    pub id: SharedString,
    pub execution: ModelExecution,
    pub provider_id: Option<&'a str>,
    pub model: Option<&'a str>,
    pub session_model: Option<&'a str>,
    pub inherit_provider: bool,
    pub provider_disabled: bool,
    pub disabled: bool,
}

#[derive(Clone)]
pub(super) enum ModelPickerChange {
    Provider(Option<String>),
    Model {
        provider_id: String,
        model: Option<String>,
    },
}

#[derive(Clone)]
enum PickerAction {
    Change(ModelPickerChange),
    Refresh,
    ManageProviders,
}

#[derive(IntoElement)]
struct PickerMenu {
    id: SharedString,
    button: Button,
    disabled: bool,
    placeholder: &'static str,
    rows: Vec<(CommandItem, PickerAction)>,
    on_select: Rc<dyn Fn(PickerAction, &mut App)>,
}

impl RenderOnce for PickerMenu {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        if self.disabled {
            return self.button.disabled(true).into_any_element();
        }
        let state = window
            .use_keyed_state(self.id.clone(), cx, |window, cx| {
                cx.new(|cx| CommandState::new(window, cx))
            })
            .read(cx)
            .clone();
        let focus = state.read(cx).focus_handle(cx);
        let (items, actions): (Vec<_>, Vec<_>) = self.rows.into_iter().unzip();
        let actions = Rc::new(actions);
        let placeholder = self.placeholder;
        let on_select = self.on_select;
        let query = state.clone();

        Popover::new(self.id)
            .p_1()
            .trigger(self.button)
            .track_focus(&focus)
            .on_open_change(move |open, window, cx| {
                if *open {
                    query.update(cx, |state, cx| state.set_query("", window, cx));
                }
            })
            .content(move |_, window, cx| {
                let popover = cx.entity().downgrade();
                let on_select = on_select.clone();
                let actions = actions.clone();
                Command::new(&state)
                    .bordered(false)
                    .w(px(340.0))
                    .max_h((window.viewport_size().height * 0.5).min(px(340.0)))
                    .placeholder(placeholder)
                    .highlight_matches(true)
                    .items(items.iter().cloned())
                    .on_confirm(move |index, window, cx| {
                        if let Some(action) = actions.get(index.row).cloned() {
                            let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
                            on_select(action, cx);
                        }
                    })
            })
            .into_any_element()
    }
}

impl SameAppView {
    fn picker_provider_check(
        &self,
        provider_id: &str,
        scope: ProviderEnvScope,
        target: Option<&str>,
    ) -> Option<&ProviderCheckResult> {
        let target = target?;
        self.provider_checks
            .get(&(scope, provider_id.to_string()))
            .filter(|check| check.target == target)
            .or_else(|| {
                // A WSL check can have run on the host. The Providers settings
                // keep it under the requested scope, while the picker uses its actual target.
                self.provider_checks
                    .values()
                    .find(|check| check.provider_id == provider_id && check.target == target)
            })
    }

    pub(super) fn provider_status_dot(
        &self,
        provider_id: &str,
        scope: ProviderEnvScope,
        target: Option<&str>,
    ) -> Hsla {
        match self.picker_provider_check(provider_id, scope, target) {
            Some(c) if !c.available || !c.auth_status.is_usable() => status_red().into(),
            Some(_)
                if self
                    .provider_quota_summary_for_target(provider_id, target)
                    .is_some_and(|q| q.exhausted) =>
            {
                status_amber().into()
            }
            Some(_) => status_green().into(),
            None => gpui::rgb(0x888888).into(),
        }
    }

    pub(super) fn render_model_picker(
        &self,
        picker: ModelPicker<'_>,
        on_change: impl Fn(&mut Self, ModelPickerChange, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let lang = self.config.language;
        let execution = picker.execution;
        let target = self.model_target(&execution).map(|target| target.label());
        let scope = self.model_scope(&execution);
        let inherited_provider = picker
            .inherit_provider
            .then(|| self.default_member_provider(scope))
            .flatten();
        let provider = match picker.provider_id {
            Some(id) => self.config.provider_for_scope(id, scope),
            None => inherited_provider.clone(),
        };
        let provider_id = provider
            .as_ref()
            .map(|p| p.id.as_str())
            .or(picker.provider_id);
        let default_provider_label = inherited_provider.as_ref().map_or_else(
            || t(lang, "既定のプロバイダ", "Default provider").to_string(),
            |p| format!("{} ({})", t(lang, "既定", "Default"), p.name),
        );
        let provider_label = picker.provider_id.map_or_else(
            || default_provider_label.clone(),
            |id| {
                provider
                    .as_ref()
                    .map_or_else(|| id.to_string(), |p| p.name.clone())
            },
        );
        let dot = provider_id
            .map(|id| self.provider_status_dot(id, scope, target.as_deref()))
            .unwrap_or_else(|| gpui::rgb(0x888888).into());
        let mut provider_rows = Vec::new();
        if picker.inherit_provider {
            provider_rows.push((
                CommandItem::new()
                    .label(default_provider_label)
                    .checked(picker.provider_id.is_none()),
                PickerAction::Change(ModelPickerChange::Provider(None)),
            ));
        }
        for p in self.config.providers_for_scope(scope) {
            if !p.enabled
                || (!picker.inherit_provider
                    && self
                        .picker_provider_check(&p.id, scope, target.as_deref())
                        .is_some_and(|check| !check.available || !check.auth_status.is_usable()))
            {
                continue;
            }
            let exhausted = self
                .provider_quota_summary_for_target(&p.id, target.as_deref())
                .filter(|q| q.exhausted);
            let label = exhausted.as_ref().map_or(p.name.clone(), |q| {
                format!(
                    "{}  {}",
                    p.name,
                    Self::format_exhausted_quota_suffix(q, lang)
                )
            });
            provider_rows.push((
                CommandItem::new()
                    .label(label)
                    .keywords([p.id.clone()])
                    .checked(picker.provider_id == Some(p.id.as_str()))
                    .disabled(!picker.inherit_provider && exhausted.is_some()),
                PickerAction::Change(ModelPickerChange::Provider(Some(p.id))),
            ));
        }
        if provider_rows.is_empty() {
            provider_rows.push((
                CommandItem::new()
                    .label(t(
                        lang,
                        "利用可能なプロバイダがありません",
                        "No available providers",
                    ))
                    .disabled(true),
                PickerAction::ManageProviders,
            ));
        }
        provider_rows.push((
            CommandItem::new().label(t(lang, "プロバイダを管理…", "Manage providers…")),
            PickerAction::ManageProviders,
        ));

        let mut model_rows = Vec::new();
        let mut model_label = picker.model.map(str::to_owned);
        if let Some(provider) = provider.as_ref() {
            let choices = self.model_choices(provider, target.as_deref());
            let name = |id: &str| {
                choices
                    .iter()
                    .find(|m| m.id == id)
                    .map_or_else(|| id.to_string(), |m| m.name.clone())
            };
            let default_model = provider
                .default_model
                .as_deref()
                .filter(|_| !picker.inherit_provider)
                .or_else(|| self.discovered_default_model(&provider.id, target.as_deref()))
                .or(picker.session_model)
                .map(name);
            model_label = picker.model.map(name).or_else(|| default_model.clone());
            let default_label = default_model.map_or_else(
                || t(lang, "既定 (エージェント任せ)", "Default (agent decides)").to_string(),
                |m| format!("{} ({m})", t(lang, "既定", "Default")),
            );
            let select_model = |model| {
                PickerAction::Change(ModelPickerChange::Model {
                    provider_id: provider.id.clone(),
                    model,
                })
            };
            model_rows.push((
                CommandItem::new()
                    .label(default_label)
                    .checked(picker.model.is_none()),
                select_model(None),
            ));
            let discovering = self
                .models_discovering
                .contains(&(execution.clone(), provider.id.clone()));
            model_rows.push((
                CommandItem::new()
                    .label(if discovering {
                        t(lang, "モデル一覧を取得中…", "Fetching models…")
                    } else {
                        t(lang, "モデル一覧を更新", "Refresh model list")
                    })
                    .disabled(discovering),
                PickerAction::Refresh,
            ));
            if let Some(id) = picker
                .model
                .filter(|id| !choices.iter().any(|m| m.id == *id))
            {
                model_rows.push((
                    CommandItem::new().label(id.to_string()).checked(true),
                    select_model(Some(id.to_string())),
                ));
            }
            for m in choices {
                let label = if m.name == m.id {
                    m.name
                } else {
                    format!("{}  ({})", m.name, m.id)
                };
                model_rows.push((
                    CommandItem::new()
                        .label(label)
                        .checked(picker.model == Some(m.id.as_str())),
                    select_model(Some(m.id)),
                ));
            }
        } else if let Some(provider_id) = provider_id {
            model_rows.push((
                CommandItem::new()
                    .label(t(
                        lang,
                        "既定 (エージェント任せ)",
                        "Default (agent decides)",
                    ))
                    .checked(picker.model.is_none()),
                PickerAction::Change(ModelPickerChange::Model {
                    provider_id: provider_id.to_string(),
                    model: None,
                }),
            ));
        }
        let model_label =
            model_label.unwrap_or_else(|| t(lang, "既定モデル", "Default model").to_string());

        let view = cx.entity().downgrade();
        let on_change = Rc::new(on_change);
        let on_select: Rc<dyn Fn(PickerAction, &mut App)> = Rc::new(move |action, cx| {
            let _ = view.update(cx, |this, cx| {
                match action {
                    PickerAction::Change(change) => {
                        let needs_target_check =
                            matches!(&change, ModelPickerChange::Model { model: Some(_), .. })
                                && agent_exec::predicted_target(execution.0, &execution.1)
                                    .is_none();
                        if needs_target_check {
                            let resolved_execution = execution.clone();
                            let check = this.rt.spawn(async move {
                                agent_exec::resolve_target(
                                    resolved_execution.0,
                                    &resolved_execution.1,
                                )
                                .await
                            });
                            let known_target = target.clone();
                            let on_change = on_change.clone();
                            let execution = execution.clone();
                            cx.spawn(async move |view, cx| {
                                let result = check.await;
                                let _ =
                                    view.update(cx, |this, cx| {
                                        if let Ok(resolved) = result {
                                            this.remember_model_target(&execution, &resolved);
                                            if known_target.as_deref()
                                                == Some(resolved.label().as_str())
                                            {
                                                on_change(this, change, cx);
                                                cx.notify();
                                                return;
                                            }
                                        }
                                        this.note(
                                            NoteKind::Warning,
                                            t(
                                                lang,
                                                "モデルの実行先を確認できませんでした。モデル一覧を更新して選び直してください。",
                                                "The model's execution target could not be confirmed. Refresh the model list and select again.",
                                            ),
                                        );
                                        cx.notify();
                                    });
                            })
                            .detach();
                        } else {
                            on_change(this, change, cx);
                        }
                    }
                    PickerAction::Refresh => {
                        if let Some(provider) = provider.as_ref() {
                            this.start_model_discovery_at(&provider.id, execution.clone(), true);
                        }
                    }
                    PickerAction::ManageProviders => {
                        this.open_settings(SettingsSection::Providers);
                        this.switch_providers_settings_scope(scope);
                    }
                }
                cx.notify();
            });
        });

        let provider_button = Button::new("provider-trigger")
            .xsmall()
            .ghost()
            .max_w(px(200.0))
            .tooltip(t(lang, "プロバイダを選択", "Select provider"))
            .child(div().flex_shrink_0().size(px(6.0)).rounded_full().bg(dot))
            .label(provider_label)
            .dropdown_caret(true);
        let model_button = Button::new("model-trigger")
            .xsmall()
            .ghost()
            .max_w(px(220.0))
            .tooltip(t(lang, "モデルを選択", "Select model"))
            .label(model_label)
            .dropdown_caret(true);
        div()
            .id(picker.id)
            .h_flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .min_w_0()
            .child(PickerMenu {
                id: "provider".into(),
                button: provider_button,
                disabled: picker.disabled || picker.provider_disabled,
                placeholder: t(lang, "プロバイダを検索…", "Search providers…"),
                rows: provider_rows,
                on_select: on_select.clone(),
            })
            .child(PickerMenu {
                id: "model".into(),
                button: model_button,
                disabled: picker.disabled || model_rows.is_empty(),
                placeholder: t(lang, "モデルを検索…", "Search models…"),
                rows: model_rows,
                on_select,
            })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use gpui::{point, size, Bounds, Keystroke, Render, WindowBounds, WindowOptions};
    use std::cell::Cell;

    struct PickerHarness {
        selected: Rc<Cell<bool>>,
    }

    impl Render for PickerHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let selected = self.selected.clone();
            PickerMenu {
                id: "test-picker".into(),
                button: Button::new("trigger").label("Models"),
                disabled: false,
                placeholder: "Search models",
                rows: vec![
                    (CommandItem::new().label("Alpha"), PickerAction::Refresh),
                    (
                        CommandItem::new().label("Beta"),
                        PickerAction::ManageProviders,
                    ),
                ],
                on_select: Rc::new(move |action, _| {
                    selected.set(matches!(action, PickerAction::ManageProviders));
                }),
            }
        }
    }

    #[test]
    fn model_picker_can_be_searched_and_selected_with_the_keyboard() {
        let selected = Rc::new(Cell::new(false));
        let result = selected.clone();
        gpui_platform::headless()
            .with_assets(crate::assets::AppAssets)
            .run(move |cx| {
                gpui_component::init(cx);
                let window = cx
                    .open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                                point(px(0.0), px(0.0)),
                                size(px(700.0), px(560.0)),
                            ))),
                            ..WindowOptions::default()
                        },
                        |window, cx| {
                            let harness = cx.new(|_| PickerHarness { selected });
                            cx.new(|cx| gpui_component::Root::new(harness, window, cx))
                        },
                    )
                    .unwrap();
                cx.spawn(async move |cx| {
                    let window = gpui::AnyWindowHandle::from(window);
                    window
                        .update(cx, |_, window, cx| {
                            window.draw(cx).clear(cx);
                            window.focus_next(cx);
                        })
                        .unwrap();
                    for key in ["enter", "b", "enter"] {
                        window
                            .update(cx, |_, window, cx| {
                                window.draw(cx).clear(cx);
                                window.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx);
                            })
                            .unwrap();
                    }
                    let _ = cx.update(|cx| cx.quit());
                })
                .detach();
            });
        assert!(result.get(), "the filtered Beta row was not selected");
    }
}
