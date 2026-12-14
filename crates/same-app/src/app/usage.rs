//! Usage dashboard: the plan limits of every enabled provider in one place,
//! with bars, the share used and left, and the time until each limit resets.
//!
//! The numbers come from the provider's own CLI (see `same_agent::quota`);
//! anything a provider cannot report is shown as unavailable, never guessed.

use super::{settings_card, settings_header, SameAppView, SettingsSection, UiAsyncMsg};
use crate::i18n::t;
use crate::theme::{status_amber, status_red};
use chrono::{DateTime, Local, Utc};
use gpui::{
    canvas, div, point, prelude::FluentBuilder as _, px, relative, AnyElement, Context, Div,
    FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement, PathBuilder, Pixels,
    Point, SharedString, StatefulInteractiveElement as _, Styled,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, Theme};
use same_agent::quota::reports_quota;
use same_core::{
    Language, ProviderConfig, QuotaReport, QuotaSnapshot, QuotaWindow, QuotaWindowKind,
};
use std::time::Duration;

/// While the dashboard is open, limits older than this are fetched again.
const QUOTA_REFRESH: Duration = Duration::from_secs(5 * 60);
/// Otherwise (for the title bar rings), limits older than this.
const QUOTA_REFRESH_BACKGROUND: Duration = Duration::from_secs(10 * 60);
/// Opening the dashboard, or a finished turn, refetches limits older than this.
pub(super) const QUOTA_REFRESH_SOON: Duration = Duration::from_secs(60);
/// How often limits are checked for age and countdowns re-rendered.
pub(super) const QUOTA_TICK: Duration = Duration::from_secs(60);

/// Share used from which a limit is shown as nearly used up.
const WARN_PERCENT: f64 = 80.0;
const DANGER_PERCENT: f64 = 95.0;
/// Windows up to this long form the top half of a title bar ring; longer
/// ones (a day or a week) form the bottom half.
const SHORT_WINDOW_MAX_MINUTES: u32 = 5 * 60;

/// The last quota fetch of one provider.
pub(super) struct QuotaEntry {
    /// Where SAME asked for it to run (the exec label of the project then),
    /// so a project in another environment (another login) refetches.
    pub context: String,
    /// Where it actually ran (e.g. "WSL: Ubuntu").
    pub target: String,
    /// The last answer the provider gave; kept when a later fetch fails.
    pub report: Option<QuotaReport>,
    /// Why the latest fetch failed, if it did.
    pub error: Option<String>,
    pub attempted_at: DateTime<Utc>,
}

/// Quota exhaustion summary for a provider in the current execution context.
pub(super) struct ProviderQuotaSummary {
    /// Whether any active quota window has reached 100% usage (0% remaining).
    pub exhausted: bool,
    /// Remaining percentage (0.0..=100.0) of the most constrained active window.
    pub remaining_percent: f64,
    /// Reset time of the most constrained active window, if reported.
    pub resets_at: Option<DateTime<Utc>>,
}

impl SameAppView {
    /// Returns the current account-wide quota summary for `provider_id` if a
    /// quota snapshot is available for the active execution context.
    pub(super) fn provider_quota_summary(&self, provider_id: &str) -> Option<ProviderQuotaSummary> {
        let context = self.exec_label();
        let entry = self
            .quotas
            .get(provider_id)
            .filter(|e| e.context == context && e.error.is_none())?;
        let QuotaReport::Available(snap) = entry.report.as_ref()? else {
            return None;
        };
        summarize_provider_quota(snap, Utc::now())
    }

    pub(super) fn provider_quota_summary_for_target(
        &self,
        provider_id: &str,
        target: Option<&str>,
    ) -> Option<ProviderQuotaSummary> {
        let entry = self
            .quotas
            .get(provider_id)
            .filter(|entry| Some(entry.target.as_str()) == target && entry.error.is_none())?;
        let QuotaReport::Available(snapshot) = entry.report.as_ref()? else {
            return None;
        };
        summarize_provider_quota(snapshot, Utc::now())
    }

    /// Formats a short suffix for a quota-exhausted provider in a picker, e.g.
    /// `(残量 0% · リセットまで 2時間)` / `(0% left · resets in 2h)`.
    pub(super) fn format_exhausted_quota_suffix(
        summary: &ProviderQuotaSummary,
        lang: Language,
    ) -> String {
        let rem = fmt_pct(summary.remaining_percent);
        let base = match lang {
            Language::Ja => format!("残量 {rem}%"),
            Language::En => format!("{rem}% left"),
        };
        if let Some(r) = summary.resets_at {
            let secs = (r - Utc::now()).num_seconds();
            if secs > 0 {
                let left = fmt_duration(secs, lang);
                return match lang {
                    Language::Ja => format!("({base} · リセットまで {left})"),
                    Language::En => format!("({base} · resets in {left})"),
                };
            }
        }
        format!("({base})")
    }

    pub(super) fn open_usage(&mut self) {
        self.open_settings(SettingsSection::Usage);
    }

    pub(super) fn refresh_usage_on_open(&mut self) {
        self.refresh_quotas(QUOTA_REFRESH_SOON, None);
        self.refresh_stats(QUOTA_REFRESH);
    }

    /// Periodic refresh: often while the dashboard or an extension view (Quest Board) is
    /// open, rarely otherwise.
    ///
    /// Returns whether the view needs re-rendering: a fetch started, a view showing live
    /// countdowns (dashboard / extension view) is open, or a known limit window reset
    /// since the last tick (the title bar ring refills).
    pub(super) fn tick_quotas(&mut self) -> bool {
        let now = Utc::now();
        let since = self.quota_tick_at.replace(now);
        let on_usage = self.is_viewing_section(SettingsSection::Usage);
        let on_board = self.active_extension_view().is_some();
        if on_usage || on_board {
            self.refresh_stats(QUOTA_REFRESH);
        }
        let max_age = if on_usage || on_board {
            QUOTA_REFRESH
        } else {
            QUOTA_REFRESH_BACKGROUND
        };
        let started = self.refresh_quotas(max_age, None);
        let reset_passed = since.is_none_or(|since| {
            self.quotas
                .values()
                .filter_map(|e| match e.report.as_ref()? {
                    QuotaReport::Available(snap) => Some(snap),
                    _ => None,
                })
                .any(|snap| any_window_reset_between(&snap.windows, since, now))
        });
        started || on_usage || on_board || reset_passed
    }

    /// A turn of `session_id` ended: its provider's usage just changed.
    pub(super) fn refresh_quota_after_turn(&mut self, session_id: &str) {
        let Some(provider_id) = self
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .map(|s| s.provider_id.clone())
        else {
            return;
        };
        self.refresh_quotas(QUOTA_REFRESH_SOON, Some(&provider_id));
    }

    /// Invalidates in-flight quota fetches for `only` (or all providers when
    /// `None`) so results started before a login or config change cannot
    /// overwrite or gate the updated provider, then triggers a fresh fetch.
    /// The last numbers stay shown until that fetch lands.
    pub(super) fn invalidate_and_refresh_quotas(&mut self, only: Option<&str>) {
        let ids: Vec<String> = match only {
            Some(id) => vec![id.to_string()],
            None => self.config.providers.iter().map(|p| p.id.clone()).collect(),
        };
        for id in ids {
            let gen = self.quota_generations.entry(id.clone()).or_insert(0);
            *gen = gen.wrapping_add(1);
            // Keep the last numbers on screen until the new fetch lands, so
            // the title bar ring does not blink out; only force the refetch.
            self.quotas_fetching.remove(&id);
        }
        self.refresh_quotas(Duration::ZERO, only);
    }

    /// Fetches the limits of every enabled provider (or only `only`) whose
    /// last fetch is older than `max_age` (or was for another environment).
    /// Returns whether any fetch started.
    pub(super) fn refresh_quotas(&mut self, max_age: Duration, only: Option<&str>) -> bool {
        let context = self.exec_label();
        let now = Utc::now();
        let stale: Vec<ProviderConfig> = self
            .workspace_providers()
            .into_iter()
            .filter(|p| self.is_provider_visible_in_workspace(p) && reports_quota(p))
            .filter(|p| only.is_none_or(|id| p.id == id))
            .filter(|p| !self.quotas_fetching.contains(&p.id))
            .filter(|p| match self.quotas.get(&p.id) {
                None => true,
                Some(e) => {
                    e.context != context
                        || (now - e.attempted_at).to_std().unwrap_or_default() >= max_age
                }
            })
            .collect();
        let started = !stale.is_empty();
        let pref = self.exec_pref();
        let cwd = self.exec_cwd();
        for provider in stale {
            let generation = self
                .quota_generations
                .get(&provider.id)
                .copied()
                .unwrap_or(0);
            self.quotas_fetching.insert(provider.id.clone());
            let manager = self.agent_manager.clone();
            let tx = self.ui_tx.clone();
            let cwd = cwd.clone();
            let context = context.clone();
            self.rt.spawn(async move {
                let (target, res) = manager.fetch_quota(&provider, pref, &cwd).await;
                let _ = tx.send(UiAsyncMsg::QuotaFetched {
                    provider_id: provider.id,
                    generation,
                    context,
                    target,
                    result: res.map_err(|e| format!("{e:#}")),
                });
            });
        }
        started
    }

    pub(super) fn on_quota_fetched(
        &mut self,
        provider_id: String,
        generation: u64,
        context: String,
        target: String,
        result: Result<QuotaReport, String>,
    ) {
        let expected = self
            .quota_generations
            .get(&provider_id)
            .copied()
            .unwrap_or(0);
        if generation != expected {
            return;
        }
        self.quotas_fetching.remove(&provider_id);
        if context != self.exec_label() {
            // The user switched execution context while this fetch was in
            // flight; discard the stale result and fetch for the current one.
            self.refresh_quotas(Duration::ZERO, Some(&provider_id));
            return;
        }
        let previous = self
            .quotas
            .remove(&provider_id)
            // Another environment's numbers are not this one's.
            .filter(|e| e.context == context);
        let (report, error) = match result {
            Ok(report) => (Some(report), None),
            Err(err) => {
                tracing::warn!("Quota fetch for {provider_id} failed: {err}");
                (previous.and_then(|e| e.report), Some(err))
            }
        };
        self.quotas.insert(
            provider_id,
            QuotaEntry {
                context,
                target,
                report,
                error,
                attempted_at: Utc::now(),
            },
        );
    }

    pub(super) fn render_usage_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let fetching = !self.quotas_fetching.is_empty();

        let refresh = Button::new("usage-refresh")
            .small()
            .outline()
            .icon(Icon::new(IconName::RefreshCw).small())
            .label(t(lang, "更新", "Refresh"))
            .loading(fetching)
            .on_click(cx.listener(|this, _, _, cx| {
                this.refresh_quotas(Duration::ZERO, None);
                this.refresh_stats(Duration::ZERO);
                cx.notify();
            }))
            .into_any_element();

        let providers: Vec<ProviderConfig> = self
            .workspace_providers()
            .into_iter()
            .filter(|p| p.enabled)
            .collect();

        let body = div()
            .v_flex()
            .gap_4()
            .child(settings_header(
                t(lang, "使用量", "Usage"),
                t(
                    lang,
                    "各プロバイダのプランの利用制限（プロバイダが報告した値のみ）",
                    "Plan limits of each provider (only what the provider reports)",
                ),
                &theme,
                Some(refresh),
            ))
            .when(providers.is_empty(), |el| {
                el.child(
                    settings_card(&theme).child(
                        div()
                            .px_4()
                            .py_4()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(t(
                                lang,
                                "有効なプロバイダがありません",
                                "No providers are enabled",
                            )),
                    ),
                )
            })
            .children(
                providers
                    .into_iter()
                    .map(|p| self.render_quota_card(&p, lang, &theme)),
            )
            .child(div().pt_4().child(self.render_token_stats(cx)));

        div()
            .id("usage-page-scroll")
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(theme.background)
            .overflow_y_scroll()
            .child(div().p(self.page_padding()).max_w(px(880.0)).child(body))
    }

    fn render_quota_card(&self, provider: &ProviderConfig, lang: Language, theme: &Theme) -> Div {
        let context = self.exec_label();
        let entry = self
            .quotas
            .get(&provider.id)
            .filter(|e| e.context == context);
        let fetching = self.quotas_fetching.contains(&provider.id);
        let snapshot = match entry.and_then(|e| e.report.as_ref()) {
            Some(QuotaReport::Available(s)) => Some(s),
            _ => None,
        };

        let mut subtitle = vec![provider.kind.label().to_string()];
        if let Some(e) = entry {
            subtitle.push(e.target.clone());
        }
        let plan = snapshot.and_then(|s| s.plan.as_deref()).map(plan_label);

        let status: String = if fetching {
            t(lang, "取得中…", "Fetching…").to_string()
        } else if let Some(s) = snapshot {
            match lang {
                Language::Ja => format!("最終取得 {}", local_time(s.fetched_at)),
                Language::En => format!("Updated {}", local_time(s.fetched_at)),
            }
        } else {
            String::new()
        };

        let header = div()
            .h_flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_4()
            .py_3()
            .child(
                div()
                    .v_flex()
                    .gap_0p5()
                    .min_w_0()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(provider.name.clone()),
                            )
                            .when_some(plan, |el, plan| {
                                el.child(
                                    div()
                                        .px_1p5()
                                        .rounded(px(4.0))
                                        .border_1()
                                        .border_color(theme.border)
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(plan),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(subtitle.join(" · ")),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(status),
            );

        let muted_line = |text: String| {
            div()
                .px_4()
                .py_3()
                .border_t_1()
                .border_color(theme.border)
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(text)
        };

        let mut card = settings_card(theme).child(header);
        if !reports_quota(provider) {
            card = card.child(muted_line(
                t(
                    lang,
                    "このプロバイダは利用制限を取得できません（ACP には取得方法がありません）",
                    "This provider cannot report its limits (ACP has no way to ask)",
                )
                .to_string(),
            ));
        } else {
            match entry.and_then(|e| e.report.as_ref()) {
                // Not asked yet, or the first fetch is still running.
                None => {}
                Some(QuotaReport::Unavailable(why)) => {
                    card = card.child(muted_line(match lang {
                        Language::Ja => format!("取得できません: {why}"),
                        Language::En => format!("Unavailable: {why}"),
                    }));
                }
                Some(QuotaReport::Available(snap)) => {
                    card = card.child(self.render_quota_windows(snap, lang, theme));
                }
            }
            if let Some(err) = entry.and_then(|e| e.error.as_ref()) {
                card = card.child(
                    div()
                        .px_4()
                        .py_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .text_xs()
                        .text_color(status_red())
                        .child(match lang {
                            Language::Ja => format!("更新に失敗しました: {err}"),
                            Language::En => format!("Refresh failed: {err}"),
                        }),
                );
            }
        }
        card
    }

    fn render_quota_windows(&self, snap: &QuotaSnapshot, lang: Language, theme: &Theme) -> Div {
        let list = div().v_flex().border_t_1().border_color(theme.border);
        if snap.windows.is_empty() {
            return list.child(
                div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(t(
                        lang,
                        "利用制限の情報はありません",
                        "The provider reported no limits",
                    )),
            );
        }
        let now = Utc::now();
        list.children(
            snap.windows
                .iter()
                .enumerate()
                .map(|(i, w)| quota_window_row(i, w, now, lang, theme)),
        )
    }
}

/// One line of a ring's hover card.
struct RingLine {
    label: String,
    detail: String,
    color: Hsla,
}

/// The worst active limit in one half of a title bar ring.
#[derive(Clone, Copy)]
struct HalfUsage {
    used: f64,
    color: Hsla,
}

/// Splits a snapshot's active windows into the short (5-hour) and long
/// (daily/weekly) spans, keeping the worst-used one of each. Per-model windows
/// share a span with the account-wide ones, so they fold into the same half.
fn ring_halves(
    snap: &QuotaSnapshot,
    model: Option<&str>,
    now: DateTime<Utc>,
    theme: &Theme,
) -> (Option<HalfUsage>, Option<HalfUsage>) {
    let windows = ring_windows(&snap.windows, model);
    let (short_used, long_used) = split_halves(&windows, now);
    let half = |used: Option<f64>| {
        used.map(|used| HalfUsage {
            used,
            color: usage_color(used, false, theme),
        })
    };
    (half(short_used), half(long_used))
}

/// The limits the toolbar ring reflects. When every limit belongs to a model
/// group (Antigravity: "Gemini Models", "Claude and GPT models"), only the
/// group of `model` counts, so a busy group the user does not run does not
/// colour the ring. Providers with account-wide limits, or a model matching
/// no group, keep every limit.
fn ring_windows(windows: &[QuotaWindow], model: Option<&str>) -> Vec<QuotaWindow> {
    let all_grouped = !windows.is_empty()
        && windows
            .iter()
            .all(|w| matches!(w.kind, QuotaWindowKind::Model { .. }));
    let family = model.and_then(model_family);
    let (true, Some(family)) = (all_grouped, family) else {
        return windows.to_vec();
    };
    let picked: Vec<QuotaWindow> = windows
        .iter()
        .filter(|w| match &w.kind {
            QuotaWindowKind::Model { model, .. } => model
                .to_lowercase()
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| word == family),
            QuotaWindowKind::Rolling { .. } => false,
        })
        .cloned()
        .collect();
    if picked.is_empty() {
        windows.to_vec()
    } else {
        picked
    }
}

/// The family word of a model id: "gemini-4-neon" -> "gemini",
/// "anthropic/claude-opus-5-5" -> "claude".
fn model_family(model: &str) -> Option<String> {
    let id = model.rsplit('/').next().unwrap_or(model).to_lowercase();
    id.split(|c: char| !c.is_ascii_alphabetic())
        .find(|word| !word.is_empty())
        .map(str::to_string)
}

/// Whether a window reset in `(since, now]`: what is drawn for it (refilled ring,
/// "Reset since") changed without any new data.
fn any_window_reset_between(
    windows: &[QuotaWindow],
    since: DateTime<Utc>,
    now: DateTime<Utc>,
) -> bool {
    windows
        .iter()
        .filter_map(|w| w.resets_at)
        .any(|r| since < r && r <= now)
}

/// The worst-used limit in each half. A window past its reset counts as
/// unused (it has refilled), not as its stale number. `None` means the
/// provider has no limit of that length.
fn split_halves(windows: &[QuotaWindow], now: DateTime<Utc>) -> (Option<f64>, Option<f64>) {
    let mut short_used: Option<f64> = None;
    let mut long_used: Option<f64> = None;
    for w in windows {
        let expired = w.resets_at.is_some_and(|r| r <= now);
        let minutes = match &w.kind {
            QuotaWindowKind::Rolling { minutes } => *minutes,
            QuotaWindowKind::Model { minutes, .. } => *minutes,
        };
        // A length of 0 means the provider did not say (e.g. a billing period
        // without bounds); that is no 5-hour window, so it goes to the long half.
        let slot = if minutes > 0 && minutes <= SHORT_WINDOW_MAX_MINUTES {
            &mut short_used
        } else {
            &mut long_used
        };
        let used = if expired {
            0.0
        } else {
            w.used_percent.clamp(0.0, 100.0)
        };
        *slot = Some(slot.map_or(used, |a| a.max(used)));
    }
    (short_used, long_used)
}

/// One stacked percentage inside a ring, "–" when that half has no limit.
fn half_percent(half: Option<HalfUsage>, muted: Hsla) -> impl IntoElement {
    div()
        .text_size(px(8.0))
        // Two lines must fit inside the ring's ~21 px interior; the default
        // line height (1.618 em) would push them onto the stroke.
        .line_height(px(9.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(half.map_or(muted, |h| h.color))
        .child(half.map_or_else(
            || "–".to_string(),
            |h| {
                // Round what is left down so "0" only shows once the arc is empty.
                fmt_pct_short((100.0 - h.used).floor())
            },
        ))
}

impl SameAppView {
    /// Title bar: a ring per provider whose limits are known, its top half
    /// showing what is left of the short limit and its bottom half what is
    /// left of the long one, draining like an HP bar. Hover for the details,
    /// click for the dashboard.
    pub(super) fn render_quota_rings(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let now = Utc::now();
        let context = self.exec_label();
        let providers: Vec<ProviderConfig> = self
            .workspace_providers()
            .into_iter()
            .filter(|p| self.is_provider_visible_in_workspace(p) && reports_quota(p))
            .collect();
        let on_usage = self.is_viewing_section(SettingsSection::Usage);
        // Only providers whose limits are known get a ring; one that is still
        // loading or cannot report shows nothing rather than an empty ring.
        let rings: Vec<AnyElement> = providers
            .into_iter()
            .filter_map(|provider| {
                let entry = self
                    .quotas
                    .get(&provider.id)
                    .filter(|e| e.context == context);
                let report = entry.and_then(|e| e.report.as_ref());
                let snap = match report {
                    Some(QuotaReport::Available(s)) if !s.windows.is_empty() => s,
                    _ => return None,
                };
                // The ring is split in two: the top half is the short (5-hour)
                // window and the bottom half the long (weekly) one. Per-model
                // windows sharing a span fold into the same half, worst first.
                // Follow the open session's model when it runs on this provider,
                // so the ring shows the group the user is actually spending.
                let session = self
                    .current_session()
                    .filter(|s| s.provider_id == provider.id);
                let ring_model = session
                    .and_then(|s| s.model.as_deref().filter(|m| !m.trim().is_empty()))
                    .or(provider.default_model.as_deref())
                    .or_else(|| {
                        self.discovered_default_model(
                            &provider.id,
                            entry.map(|entry| entry.target.as_str()),
                        )
                    })
                    .or_else(|| {
                        session
                            .and_then(|s| self.agent_current_model.get(&s.id).map(String::as_str))
                    });
                let (short_half, long_half) = ring_halves(snap, ring_model, now, &theme);

                let mut title = provider.name.clone();
                if let Some(plan) = snap.plan.as_deref() {
                    title = format!("{title} · {}", plan_label(plan));
                }
                let mut lines: Vec<RingLine> = Vec::new();
                for w in &snap.windows {
                    let used = w.used_percent.clamp(0.0, 100.0);
                    let expired = w.resets_at.is_some_and(|r| r <= now);
                    let mut detail = if expired {
                        t(lang, "リセット済み", "Reset since").to_string()
                    } else {
                        match lang {
                            Language::Ja => format!("残り {}%", fmt_pct(100.0 - used)),
                            Language::En => format!("{}% left", fmt_pct(100.0 - used)),
                        }
                    };
                    if let Some(r) = w.resets_at.filter(|_| !expired) {
                        let left = fmt_duration((r - now).num_seconds(), lang);
                        detail.push_str(&match lang {
                            Language::Ja => format!(" · リセットまで {left}"),
                            Language::En => format!(" · resets in {left}"),
                        });
                    }
                    lines.push(RingLine {
                        label: window_label(&w.kind, lang),
                        detail,
                        color: usage_color(used, expired, &theme),
                    });
                }
                let footer = match entry.and_then(|e| e.error.as_ref()) {
                    Some(err) => match lang {
                        Language::Ja => format!("更新に失敗しました: {err}"),
                        Language::En => format!("Refresh failed: {err}"),
                    },
                    None => match lang {
                        Language::Ja => format!("最終取得 {}", local_time(snap.fetched_at)),
                        Language::En => format!("Updated {}", local_time(snap.fetched_at)),
                    },
                };
                let hint = if on_usage {
                    t(lang, "クリックでワークスペースに戻る", "Click to go back")
                } else {
                    t(lang, "クリックで使用量を表示", "Click for usage details")
                };

                let track = theme.border;
                let no_limit = theme.muted_foreground.opacity(0.45);
                let muted = theme.muted_foreground;
                let fg = theme.foreground;
                // Two stacked percentages left: the short span on top, the long
                // one below, each in its half's colour.
                let center = div()
                    .v_flex()
                    .items_center()
                    .justify_center()
                    .child(half_percent(short_half, muted))
                    .child(half_percent(long_half, muted));

                Some(
                    div()
                        .id(SharedString::from(format!("tb-quota-{}", provider.id)))
                        .relative()
                        .size(px(32.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.list_hover))
                        // Keep the press for the ring, not a window drag.
                        .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, _, window, _| {
                                    let (center, size) = (bounds.center(), bounds.size.width);
                                    paint_half_ring(
                                        center,
                                        size,
                                        1.0,
                                        RingHalf::Top,
                                        track,
                                        window,
                                    );
                                    paint_half_ring(
                                        center,
                                        size,
                                        1.0,
                                        RingHalf::Bottom,
                                        track,
                                        window,
                                    );
                                    // Like an HP bar: full when unused, draining as
                                    // the limit is spent. A half without a limit of
                                    // its length stays full in the muted colour, so
                                    // it never reads as used up.
                                    for (half, side) in
                                        [(short_half, RingHalf::Top), (long_half, RingHalf::Bottom)]
                                    {
                                        let (left, color) = match half {
                                            Some(h) => ((100.0 - h.used) / 100.0, h.color),
                                            None => (1.0, no_limit),
                                        };
                                        if left > 0.0 {
                                            paint_half_ring(
                                                center,
                                                size,
                                                left as f32,
                                                side,
                                                color,
                                                window,
                                            );
                                        }
                                    }
                                },
                            )
                            .absolute()
                            .top(px(3.0))
                            .left(px(3.0))
                            .size(px(26.0)),
                        )
                        .child(center)
                        .tooltip(move |window, cx| {
                            let title = title.clone();
                            let lines: Vec<(String, String, Hsla)> = lines
                                .iter()
                                .map(|l| (l.label.clone(), l.detail.clone(), l.color))
                                .collect();
                            let footer = footer.clone();
                            Tooltip::element(move |_, _| {
                                div()
                                    .v_flex()
                                    .gap_1()
                                    .min_w(px(220.0))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(fg)
                                            .child(title.clone()),
                                    )
                                    .children(lines.iter().map(|(label, detail, color)| {
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_2()
                                            .text_xs()
                                            .child(div().size(px(6.0)).rounded_full().bg(*color))
                                            .child(
                                                div()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(fg)
                                                    .child(label.clone()),
                                            )
                                            .when(!detail.is_empty(), |el| {
                                                el.child(
                                                    div().text_color(muted).child(detail.clone()),
                                                )
                                            })
                                    }))
                                    .when(!footer.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .pt_1()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(footer.clone()),
                                        )
                                    })
                                    .child(div().text_xs().text_color(muted).child(hint))
                            })
                            .build(window, cx)
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.is_viewing_section(SettingsSection::Usage) {
                                this.close_settings(window, cx);
                            } else {
                                this.open_usage();
                            }
                            cx.notify();
                        }))
                        .into_any_element(),
                )
            })
            .collect();

        if rings.is_empty() {
            // No ring to click: keep a way into the usage dashboard.
            if self.stats_providers().is_empty() {
                return None;
            }
            return Some(
                div()
                    .h_flex()
                    .items_center()
                    .child(
                        Button::new("tb-usage-open")
                            .xsmall()
                            .map(|b| if on_usage { b.primary() } else { b.ghost() })
                            .label(t(lang, "使用量", "Usage"))
                            .tooltip(if on_usage {
                                t(lang, "クリックでワークスペースに戻る", "Click to go back")
                            } else {
                                t(lang, "クリックで使用量を表示", "Click for usage details")
                            })
                            .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.is_viewing_section(SettingsSection::Usage) {
                                    this.close_settings(window, cx);
                                } else {
                                    this.open_usage();
                                }
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }

        Some(
            div()
                .h_flex()
                .items_center()
                .gap_0p5()
                .children(rings)
                .into_any_element(),
        )
    }
}

/// Which semicircle of a ring to stroke.
#[derive(Clone, Copy)]
enum RingHalf {
    Top,
    Bottom,
}

/// Strokes the first `fraction` of one half of a circle filling a `size`-wide
/// square around `center`, from the left point across that half to the right,
/// leaving a small gap at 9 and 3 o'clock so the top and bottom halves read as
/// separate gauges.
fn paint_half_ring(
    center: Point<Pixels>,
    size: Pixels,
    fraction: f32,
    half: RingHalf,
    color: Hsla,
    window: &mut gpui::Window,
) {
    const STROKE: f32 = 2.5;
    const SEGMENTS: usize = 32;
    /// Inset from the horizontal midline at both ends (~3.3 px gap at 26 px).
    const END_INSET: f32 = 8.0 * std::f32::consts::PI / 180.0;
    let radius = f32::from(size) / 2.0 - STROKE / 2.0;
    let span = std::f32::consts::PI - 2.0 * END_INSET;
    let (start, sweep) = match half {
        // Left → over the top → right, and left → under the bottom → right.
        RingHalf::Top => (std::f32::consts::PI + END_INSET, span),
        RingHalf::Bottom => (std::f32::consts::PI - END_INSET, -span),
    };
    let fraction = fraction.clamp(0.0, 1.0);
    let steps = ((SEGMENTS as f32 * fraction).ceil() as usize).max(1);
    let at = |i: usize| {
        let angle = start + sweep * fraction * (i as f32 / steps as f32);
        point(
            center.x + px(radius * angle.cos()),
            center.y + px(radius * angle.sin()),
        )
    };
    let mut path = PathBuilder::stroke(px(STROKE));
    path.move_to(at(0));
    for i in 1..=steps {
        path.line_to(at(i));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// The colour for a limit `used` percent used up.
fn usage_color(used: f64, expired: bool, theme: &Theme) -> Hsla {
    if expired {
        theme.muted_foreground
    } else if used >= DANGER_PERCENT {
        status_red().into()
    } else if used >= WARN_PERCENT {
        status_amber().into()
    } else {
        theme.ring
    }
}

/// The percent inside a ring: whole numbers only, it is 26 px wide.
fn fmt_pct_short(value: f64) -> String {
    format!("{}", value.round() as i64)
}

fn quota_window_row(
    index: usize,
    w: &QuotaWindow,
    now: DateTime<Utc>,
    lang: Language,
    theme: &Theme,
) -> AnyElement {
    let used = w.used_percent.clamp(0.0, 100.0);
    // Past its reset, the old number no longer says anything.
    let expired = w.resets_at.is_some_and(|r| r <= now);
    let color = usage_color(used, expired, theme);

    let figures = if expired {
        t(
            lang,
            "リセット済み（更新すると最新の値を取得します）",
            "Reset since (refresh for the current value)",
        )
        .to_string()
    } else {
        match lang {
            Language::Ja => format!("{}% 使用 · 残り {}%", fmt_pct(used), fmt_pct(100.0 - used)),
            Language::En => format!("{}% used · {}% left", fmt_pct(used), fmt_pct(100.0 - used)),
        }
    };
    let reset = w.resets_at.filter(|_| !expired).map(|r| {
        let left = fmt_duration((r - now).num_seconds(), lang);
        match lang {
            Language::Ja => format!("リセットまで {left}（{}）", local_time(r)),
            Language::En => format!("Resets in {left} ({})", local_time(r)),
        }
    });

    div()
        .v_flex()
        .gap_1p5()
        .px_4()
        .py_3()
        .when(index > 0, |el| el.border_t_1().border_color(theme.border))
        .child(
            div()
                .h_flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .when(!expired && used >= WARN_PERCENT, |el| {
                            el.child(
                                Icon::new(IconName::TriangleAlert)
                                    .xsmall()
                                    .text_color(color),
                            )
                        })
                        .child(window_label(&w.kind, lang)),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(if expired {
                            theme.muted_foreground
                        } else {
                            theme.foreground
                        })
                        .child(figures),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(8.0))
                .rounded(px(4.0))
                .bg(theme.border)
                .child(
                    div()
                        .h_full()
                        .rounded(px(4.0))
                        .bg(color)
                        .w(relative(if expired { 0.0 } else { (used / 100.0) as f32 })),
                ),
        )
        .when_some(reset, |el, reset| {
            el.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(reset),
            )
        })
        .into_any_element()
}

/// "5時間" / "5-hour", "週間" / "Weekly", plus the model for a per-model limit.
fn window_label(kind: &QuotaWindowKind, lang: Language) -> String {
    let span = |minutes: u32| -> String {
        match (minutes, lang) {
            (0, _) => t(lang, "利用制限", "Limit").to_string(),
            (10080, _) => t(lang, "週間", "Weekly").to_string(),
            (m, Language::Ja) if m % 1440 == 0 => format!("{}日間", m / 1440),
            (m, Language::En) if m % 1440 == 0 => format!("{}-day", m / 1440),
            (m, Language::Ja) if m % 60 == 0 => format!("{}時間", m / 60),
            (m, Language::En) if m % 60 == 0 => format!("{}-hour", m / 60),
            (m, Language::Ja) => format!("{m}分間"),
            (m, Language::En) => format!("{m}-minute"),
        }
    };
    match kind {
        QuotaWindowKind::Rolling { minutes } => span(*minutes),
        QuotaWindowKind::Model { minutes, model } => format!("{} ({model})", span(*minutes)),
    }
}

/// "pro" → "Pro"; plan names are shown as the provider spells them otherwise.
fn plan_label(plan: &str) -> String {
    let mut chars = plan.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub(super) fn fmt_pct(value: f64) -> String {
    if (value - value.round()).abs() < 0.05 {
        format!("{}", value.round() as i64)
    } else {
        format!("{value:.1}")
    }
}

/// A coarse countdown: "2日3時間" / "2d 3h", "3時間12分" / "3h 12m".
pub(super) fn fmt_duration(secs: i64, lang: Language) -> String {
    let mins = secs.max(0) / 60;
    let (d, h, m) = (mins / 1440, (mins / 60) % 24, mins % 60);
    match lang {
        Language::Ja if d > 0 => format!("{d}日{h}時間"),
        Language::Ja if h > 0 => format!("{h}時間{m}分"),
        Language::Ja if m > 0 => format!("{m}分"),
        Language::Ja => "1分未満".to_string(),
        Language::En if d > 0 => format!("{d}d {h}h"),
        Language::En if h > 0 => format!("{h}h {m}m"),
        Language::En if m > 0 => format!("{m}m"),
        Language::En => "<1m".to_string(),
    }
}

pub(super) fn local_time(at: DateTime<Utc>) -> String {
    let local = at.with_timezone(&Local);
    if local.date_naive() == Local::now().date_naive() {
        local.format("%H:%M").to_string()
    } else {
        local.format("%m/%d %H:%M").to_string()
    }
}

/// Maximum age of a cached quota snapshot before it stops gating provider
/// selection (stale snapshots from failed refreshes are kept for display only).
const QUOTA_GATE_MAX_AGE_SECS: i64 = 30 * 60;

/// Summarizes account-wide (`Rolling`) quota windows for provider-level
/// availability. Model-specific windows are excluded because exhausting a
/// single model's limit does not prevent using other models on the provider.
fn summarize_provider_quota(
    snap: &QuotaSnapshot,
    now: DateTime<Utc>,
) -> Option<ProviderQuotaSummary> {
    if (now - snap.fetched_at).num_seconds() > QUOTA_GATE_MAX_AGE_SECS {
        return None;
    }
    let mut worst: Option<(f64, Option<DateTime<Utc>>)> = None;
    let mut any_exhausted = false;
    let mut latest_exhausted_reset: Option<DateTime<Utc>> = None;
    let mut exhausted_missing_reset = false;
    for w in &snap.windows {
        if !matches!(w.kind, QuotaWindowKind::Rolling { .. }) {
            continue;
        }
        if w.resets_at.is_some_and(|r| r <= now) {
            continue;
        }
        let used = w.used_percent.clamp(0.0, 100.0);
        if used >= 100.0 {
            any_exhausted = true;
            match w.resets_at {
                Some(r) => {
                    if latest_exhausted_reset.is_none_or(|cur| r > cur) {
                        latest_exhausted_reset = Some(r);
                    }
                }
                None => exhausted_missing_reset = true,
            }
        }
        if worst.is_none_or(|(u, _)| used > u) {
            worst = Some((used, w.resets_at));
        }
    }
    let (used, worst_reset) = worst?;
    let remaining_percent = (100.0 - used).max(0.0);
    let resets_at = if any_exhausted {
        if exhausted_missing_reset {
            None
        } else {
            latest_exhausted_reset
        }
    } else {
        worst_reset
    };
    Some(ProviderQuotaSummary {
        exhausted: any_exhausted,
        remaining_percent,
        resets_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_quota_summary_ignores_model_specific_exhaustion() {
        let now = DateTime::parse_from_rfc3339("2026-11-27T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let soon = DateTime::parse_from_rfc3339("2026-11-27T11:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let later = DateTime::parse_from_rfc3339("2026-12-02T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let snap = QuotaSnapshot {
            plan: Some("pro".into()),
            windows: vec![
                QuotaWindow {
                    kind: QuotaWindowKind::Rolling { minutes: 300 },
                    used_percent: 40.0,
                    resets_at: Some(soon),
                },
                QuotaWindow {
                    kind: QuotaWindowKind::Model {
                        minutes: 10080,
                        model: "Sonnet".into(),
                    },
                    used_percent: 100.0,
                    resets_at: Some(later),
                },
            ],
            fetched_at: now,
        };
        let summary = summarize_provider_quota(&snap, now).unwrap();
        assert!(!summary.exhausted);
        assert!((summary.remaining_percent - 60.0).abs() < 0.01);

        // When multiple rolling windows are exhausted, report the latest reset.
        let both_exhausted = QuotaSnapshot {
            plan: Some("pro".into()),
            windows: vec![
                QuotaWindow {
                    kind: QuotaWindowKind::Rolling { minutes: 300 },
                    used_percent: 100.0,
                    resets_at: Some(soon),
                },
                QuotaWindow {
                    kind: QuotaWindowKind::Rolling { minutes: 10080 },
                    used_percent: 100.0,
                    resets_at: Some(later),
                },
            ],
            fetched_at: now,
        };
        let exhausted = summarize_provider_quota(&both_exhausted, now).unwrap();
        assert!(exhausted.exhausted);
        assert_eq!(exhausted.resets_at, Some(later));

        // If any exhausted window has no known reset time, omit the countdown.
        let unknown_reset = QuotaSnapshot {
            plan: Some("pro".into()),
            windows: vec![
                QuotaWindow {
                    kind: QuotaWindowKind::Rolling { minutes: 300 },
                    used_percent: 100.0,
                    resets_at: Some(soon),
                },
                QuotaWindow {
                    kind: QuotaWindowKind::Rolling { minutes: 10080 },
                    used_percent: 100.0,
                    resets_at: None,
                },
            ],
            fetched_at: now,
        };
        let exhausted_unknown = summarize_provider_quota(&unknown_reset, now).unwrap();
        assert!(exhausted_unknown.exhausted);
        assert_eq!(exhausted_unknown.resets_at, None);

        // Fractional nonzero remaining quota (e.g. 99.96% used) is not exhausted.
        let almost_exhausted = QuotaSnapshot {
            plan: Some("pro".into()),
            windows: vec![QuotaWindow {
                kind: QuotaWindowKind::Rolling { minutes: 300 },
                used_percent: 99.96,
                resets_at: Some(soon),
            }],
            fetched_at: now,
        };
        let almost = summarize_provider_quota(&almost_exhausted, now).unwrap();
        assert!(!almost.exhausted);

        // Stale snapshots older than QUOTA_GATE_MAX_AGE_SECS do not gate selection.
        let stale = QuotaSnapshot {
            plan: Some("pro".into()),
            windows: vec![QuotaWindow {
                kind: QuotaWindowKind::Rolling { minutes: 300 },
                used_percent: 100.0,
                resets_at: None,
            }],
            fetched_at: DateTime::parse_from_rfc3339("2026-11-27T09:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        };
        assert!(summarize_provider_quota(&stale, now).is_none());
    }

    #[test]
    fn ring_windows_follow_the_model_group() {
        let now = DateTime::parse_from_rfc3339("2026-11-27T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let later = now + chrono::Duration::days(1);
        let group = |model: &str, minutes, used_percent| QuotaWindow {
            kind: QuotaWindowKind::Model {
                minutes,
                model: model.into(),
            },
            used_percent,
            resets_at: Some(later),
        };
        let antigravity = vec![
            group("Gemini Models", 10080, 0.0),
            group("Gemini Models", 300, 5.0),
            group("Claude and GPT models", 10080, 50.0),
            group("Claude and GPT models", 300, 0.0),
        ];
        let halves = |model| split_halves(&ring_windows(&antigravity, model), now);
        assert_eq!(halves(Some("gemini-4-neon")), (Some(5.0), Some(0.0)));
        assert_eq!(halves(Some("claude-opus-5-5")), (Some(0.0), Some(50.0)));
        assert_eq!(halves(Some("gpt-oss")), (Some(0.0), Some(50.0)));
        // Unknown or no model: every group, worst first, as before.
        assert_eq!(halves(Some("mystery")), (Some(5.0), Some(50.0)));
        assert_eq!(halves(None), (Some(5.0), Some(50.0)));

        // Account-wide limits (Claude, Codex) are never narrowed.
        let claude = vec![
            QuotaWindow {
                kind: QuotaWindowKind::Rolling { minutes: 300 },
                used_percent: 10.0,
                resets_at: Some(later),
            },
            group("Sonnet", 10080, 90.0),
        ];
        assert_eq!(ring_windows(&claude, Some("opus")).len(), 2);
    }

    #[test]
    fn window_reset_is_detected_only_inside_the_tick_interval() {
        let at = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc);
        let since = at("2026-11-27T10:00:00Z");
        let now = at("2026-11-27T10:01:00Z");
        let window = |resets_at| QuotaWindow {
            kind: QuotaWindowKind::Rolling { minutes: 300 },
            used_percent: 50.0,
            resets_at,
        };
        assert!(any_window_reset_between(
            &[window(Some(at("2026-11-27T10:00:30Z")))],
            since,
            now
        ));
        assert!(any_window_reset_between(&[window(Some(now))], since, now));
        // Already reset before the last tick, still in the future, or unknown: nothing to redraw.
        assert!(!any_window_reset_between(
            &[window(Some(since))],
            since,
            now
        ));
        assert!(!any_window_reset_between(
            &[window(Some(at("2026-11-27T11:00:00Z")))],
            since,
            now
        ));
        assert!(!any_window_reset_between(&[window(None)], since, now));
    }

    #[test]
    fn ring_halves_pair_short_and_long_windows() {
        let now = DateTime::parse_from_rfc3339("2026-11-27T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let later = DateTime::parse_from_rfc3339("2026-12-02T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let past = DateTime::parse_from_rfc3339("2026-11-27T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let window = |kind, used_percent, resets_at| QuotaWindow {
            kind,
            used_percent,
            resets_at: Some(resets_at),
        };
        let windows = vec![
            window(QuotaWindowKind::Rolling { minutes: 300 }, 40.0, later),
            window(QuotaWindowKind::Rolling { minutes: 10080 }, 70.0, later),
            window(
                QuotaWindowKind::Model {
                    minutes: 10080,
                    model: "Sonnet".into(),
                },
                100.0,
                later,
            ),
            // Past its reset: refilled, even though it was nearly used up.
            window(QuotaWindowKind::Rolling { minutes: 300 }, 99.0, past),
        ];
        assert_eq!(split_halves(&windows, now), (Some(40.0), Some(100.0)));

        // A lone window past its reset reads as full, not as missing.
        let windows = vec![window(
            QuotaWindowKind::Rolling { minutes: 300 },
            99.0,
            past,
        )];
        assert_eq!(split_halves(&windows, now), (Some(0.0), None));

        // A 90-minute window is short, a one-day window is long.
        let windows = vec![
            window(QuotaWindowKind::Rolling { minutes: 90 }, 10.0, later),
            window(QuotaWindowKind::Rolling { minutes: 1440 }, 20.0, later),
        ];
        assert_eq!(split_halves(&windows, now), (Some(10.0), Some(20.0)));

        // Only a weekly limit: the short half stays empty.
        let windows = vec![window(
            QuotaWindowKind::Rolling { minutes: 10080 },
            55.0,
            later,
        )];
        assert_eq!(split_halves(&windows, now), (None, Some(55.0)));

        // A window of unknown length (0 minutes) is not a 5-hour one.
        let windows = vec![window(QuotaWindowKind::Rolling { minutes: 0 }, 30.0, later)];
        assert_eq!(split_halves(&windows, now), (None, Some(30.0)));
    }

    #[test]
    fn window_labels() {
        let rolling = |minutes| QuotaWindowKind::Rolling { minutes };
        assert_eq!(window_label(&rolling(300), Language::Ja), "5時間");
        assert_eq!(window_label(&rolling(300), Language::En), "5-hour");
        assert_eq!(window_label(&rolling(10080), Language::Ja), "週間");
        assert_eq!(window_label(&rolling(1440), Language::En), "1-day");
        assert_eq!(window_label(&rolling(90), Language::En), "90-minute");
        assert_eq!(window_label(&rolling(0), Language::En), "Limit");
        let opus = QuotaWindowKind::Model {
            minutes: 10080,
            model: "Opus".into(),
        };
        assert_eq!(window_label(&opus, Language::En), "Weekly (Opus)");
    }

    #[test]
    fn countdowns_and_percent() {
        assert_eq!(
            fmt_duration(2 * 86400 + 3 * 3600 + 59, Language::Ja),
            "2日3時間"
        );
        assert_eq!(fmt_duration(3 * 3600 + 12 * 60, Language::En), "3h 12m");
        assert_eq!(fmt_duration(30, Language::En), "<1m");
        assert_eq!(fmt_duration(-5, Language::Ja), "1分未満");
        assert_eq!(fmt_pct(54.0), "54");
        assert_eq!(fmt_pct(54.25), "54.2");
        assert_eq!(plan_label("pro"), "Pro");
    }
}
