//! Routes inline chat fences and mediates block-scoped state and user actions.
//!
//! An extension only ever receives the body and local state of one block. Every
//! cache here is a capped LRU, nothing runs on a timer or a thread of its own,
//! and all of it is dropped on session switch and extension changes. WASM calls
//! go to the runtime's blocking pool and come back through `UiAsyncMsg`.

#[cfg(test)]
mod list_tests;
mod lru;
mod split;
mod view;

use super::inline_ui_renderer::svg_view::SvgImageCache;
use super::inline_ui_renderer::{InlineUiEvent, InlineUiStore};
use super::markdown_cache::MarkdownViewCache;
use super::skills::extract_dollar_skill_names;
use super::{MainView, NoteKind, SameAppView, UiAsyncMsg};
use crate::i18n::t;
use gpui::{AppContext as _, ClipboardItem, Context, Entity, Pixels, Subscription, Window};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::text::TextViewState;
use lru::Lru;
use same_core::{ColorTheme, Language, ThemeMode};
use same_ext_api::{
    ChatInlineActionContext, ChatInlineLanguage, ChatInlineRenderContext, ChatInlineTheme,
    DeclarativeUiTree, UiActionResponse, UiNode, CHAT_INLINE_SURFACE_KIND,
    MAX_CHAT_INLINE_BLOCK_BYTES, MAX_CHAT_INLINE_STATE_BYTES,
};
use same_ext_generative_ui as generative_ui;
use serde_json::{Map, Value};
use split::{Block, Segment};
use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

const MAX_CACHED_TREES: usize = 64;
const MAX_CACHED_STATES: usize = 64;
const MAX_CACHED_VIEW_STATES: usize = 256;
const MAX_CACHED_MARKDOWN_SEGMENTS: usize = 128;
/// SVG images are cached per block, so that dropping a block frees them. The
/// cache holds as many as the tree has, up to this ceiling.
const MAX_SVG_IMAGES_PER_BLOCK: usize = 16;
/// A streaming snapshot is re-parsed only after the body grew by this much.
const SNAPSHOT_STEP_BYTES: usize = 256;

type Tree = Rc<DeclarativeUiTree>;
type Outcome = Result<Tree, String>;

/// Official native contributions to the chat inline surface.
const NATIVE_INLINE: &[(&str, &str)] = &[(generative_ui::EXTENSION_ID, generative_ui::FENCE)];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Route {
    fence: String,
    extension_id: String,
    native: bool,
    /// Other active extensions that claim the same fence and were not chosen.
    conflicts: Vec<String>,
}

/// One owner per fence: official native extensions win, then the smallest id.
fn route_table(native: &[(&str, &str)], wasm: &[(&str, &str)]) -> Vec<Route> {
    let mut wasm = wasm.to_vec();
    wasm.sort_unstable();
    let claims = native
        .iter()
        .map(|claim| (claim, true))
        .chain(wasm.iter().map(|claim| (claim, false)));
    let mut routes: Vec<Route> = Vec::new();
    for (&(extension_id, fence), native) in claims {
        match routes.iter_mut().find(|r| r.fence == fence) {
            Some(route) => route.conflicts.push(extension_id.to_string()),
            None => routes.push(Route {
                fence: fence.to_string(),
                extension_id: extension_id.to_string(),
                native,
                conflicts: Vec::new(),
            }),
        }
    }
    routes
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct BlockKey {
    session_id: String,
    message_id: String,
    block: u32,
}

impl BlockKey {
    fn element_id(&self) -> String {
        format!("inline-{}-{}", self.message_id, self.block)
    }
}

/// Where a block was last painted, for remeasuring after late changes.
#[derive(Debug, Clone, Copy)]
struct Row {
    ix: usize,
    compact: bool,
}

struct BlockEntry {
    /// Inputs that produced (or are producing) `outcome`; 0 = none yet.
    stamp: u64,
    outcome: Option<Outcome>,
    pending: bool,
    acting: bool,
    extension_id: String,
    fence: String,
    body: String,
    streaming: bool,
    live: bool,
    snapshot_len: usize,
    row: Row,
    /// The live native block, so derived values are only re-evaluated on change.
    native: Option<Box<generative_ui::Block>>,
    /// Control values and view state (tabs, chart toggles, SVG images).
    store: Rc<RefCell<InlineUiStore>>,
    /// Text fields, keyed as the renderer expects: (scope, state key).
    inputs: HashMap<(String, String), Entity<InputState>>,
    /// The value each text field and the tree last agreed on.
    seeded: HashMap<String, String>,
    /// Change listeners of the text fields, dropped with them.
    subscriptions: Vec<Subscription>,
    svg_capacity: usize,
    /// The render pass that last painted this block.
    seen: u64,
}

impl BlockEntry {
    fn new(row: Row) -> Self {
        Self {
            stamp: 0,
            outcome: None,
            pending: false,
            acting: false,
            extension_id: String::new(),
            fence: String::new(),
            body: String::new(),
            streaming: false,
            live: false,
            snapshot_len: 0,
            row,
            native: None,
            store: Rc::default(),
            inputs: HashMap::new(),
            seeded: HashMap::new(),
            subscriptions: Vec::new(),
            svg_capacity: 0,
            seen: 0,
        }
    }

    fn is_native(&self) -> bool {
        NATIVE_INLINE.iter().any(|(id, _)| *id == self.extension_id)
    }

    /// Shows `tree`, whose control values now are the source of truth.
    /// `engine` is true only for trees the native engine itself just built: it
    /// is what lets their SVG skip the host's filter for untrusted markup.
    fn show(&mut self, scope: &str, tree: DeclarativeUiTree, engine: bool) {
        let mut store = self.store.borrow_mut();
        store.numbers.clear();
        store.booleans.clear();
        store.choices.clear();
        store.multi_choices.clear();
        store.collect_defaults(scope, &tree.root);
        let mut svgs = 0;
        visit(&tree.root, &mut |n| {
            svgs += usize::from(matches!(n, UiNode::Svg { .. }));
        });
        let capacity = svgs.clamp(1, MAX_SVG_IMAGES_PER_BLOCK);
        if capacity != self.svg_capacity {
            self.svg_capacity = capacity;
            store.svg_cache = SvgImageCache::new(capacity);
        }
        store.svg_cache.engine_output = engine;
        drop(store);
        self.outcome = Some(Ok(Rc::new(tree)));
    }

    /// Frees what a native block can rebuild synchronously when it scrolls back:
    /// the tree, the engine block, images and untouched text fields. View state
    /// (tabs, chart toggles) stays.
    fn release_offscreen(&mut self) {
        self.stamp = 0;
        self.snapshot_len = 0;
        self.native = None;
        self.outcome = None;
        self.svg_capacity = 0;
        self.store.borrow_mut().svg_cache = SvgImageCache::new(1);
        self.subscriptions.clear();
        self.inputs.clear();
        self.seeded.clear();
    }

    fn release_if_offscreen(
        &mut self,
        pass: u64,
        is_modal: bool,
        holds_typed_text: impl FnOnce(&Self) -> bool,
    ) {
        if self.is_native() && self.seen != pass && !is_modal && !holds_typed_text(self) {
            self.release_offscreen();
        }
    }

    fn holds_typed_text(&self, cx: &gpui::App) -> bool {
        self.inputs.iter().any(|((_, state_key), input)| {
            self.seeded.get(state_key).map(String::as_str) != Some(input.read(cx).value().as_ref())
        })
    }
}

/// Calls `f` for `node` and everything below it.
fn visit<'a>(node: &'a UiNode, f: &mut impl FnMut(&'a UiNode)) {
    f(node);
    match node {
        UiNode::VStack { children, .. }
        | UiNode::HStack { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Grid { children, .. } => children.iter().for_each(|c| visit(c, f)),
        UiNode::Accordion { sections } | UiNode::Tabs { tabs: sections } => sections
            .iter()
            .flat_map(|s| &s.children)
            .for_each(|c| visit(c, f)),
        _ => {}
    }
}

struct TextField<'a> {
    state_key: &'a str,
    value: &'a str,
    placeholder: Option<&'a str>,
    /// Bound to a declared state key, so edits drive the block.
    bound: bool,
}

fn text_fields<'a>(root: &'a UiNode, out: &mut Vec<TextField<'a>>) {
    visit(root, &mut |node| {
        if let UiNode::TextInput {
            state_key,
            value,
            placeholder,
            submit_action_id,
            ..
        } = node
        {
            out.push(TextField {
                state_key,
                value,
                placeholder: placeholder.as_deref(),
                bound: submit_action_id.is_some(),
            });
        }
    });
}

fn is_blank(tree: &DeclarativeUiTree) -> bool {
    matches!(&tree.root, UiNode::VStack { children, .. } if children.is_empty())
}

#[derive(Default, Clone)]
struct BlockUi {
    show_source: bool,
    collapsed: bool,
    /// A prompt proposed by the block, waiting for the user's confirmation.
    confirm_submit: Option<String>,
    /// Last painted height, reserved while the content is still changing.
    height: Rc<Cell<Pixels>>,
}

pub(super) struct ChatInlineHost {
    blocks: RefCell<Lru<BlockKey, BlockEntry>>,
    ui: RefCell<Lru<BlockKey, BlockUi>>,
    states: RefCell<Lru<BlockKey, Map<String, Value>>>,
    markdown: MarkdownViewCache,
    /// Rows whose Markdown changed. Observers can fire while a feed list is
    /// laying out, so the next root render remeasures them.
    remeasure: RefCell<Vec<(BlockKey, Row)>>,
    /// Main feed width as of the last root render. List items read this: their
    /// `ListState` is mutably borrowed while they render.
    feed_width: Cell<f32>,
    modal: Option<BlockKey>,
    /// Counts root renders, to tell which blocks the last layout painted.
    pass: u64,
}

impl ChatInlineHost {
    pub(super) fn new() -> Self {
        Self {
            blocks: RefCell::new(Lru::new(MAX_CACHED_TREES)),
            ui: RefCell::new(Lru::new(MAX_CACHED_VIEW_STATES)),
            states: RefCell::new(Lru::new(MAX_CACHED_STATES)),
            markdown: MarkdownViewCache::new(MAX_CACHED_MARKDOWN_SEGMENTS),
            remeasure: RefCell::default(),
            feed_width: Cell::new(0.0),
            modal: None,
            pass: 0,
        }
    }

    /// Frees everything. Saved block state stays in storage.
    pub(super) fn release(&mut self) {
        self.blocks.get_mut().clear();
        self.ui.get_mut().clear();
        self.states.get_mut().clear();
        self.markdown.clear();
        self.remeasure.get_mut().clear();
        self.modal = None;
    }

    pub(super) fn close_modal(&mut self) -> bool {
        self.modal.take().is_some()
    }

    pub(super) fn has_modal(&self) -> bool {
        self.modal.is_some()
    }

    fn view_state(&self, key: &BlockKey) -> BlockUi {
        self.ui
            .borrow_mut()
            .get_or_insert_with(key, BlockUi::default)
            .clone()
    }

    fn update_view_state(&self, key: &BlockKey, update: impl FnOnce(&mut BlockUi)) {
        update(
            self.ui
                .borrow_mut()
                .get_or_insert_with(key, BlockUi::default),
        );
    }
}

fn hash_of(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    // 0 means "nothing computed yet".
    hasher.finish().max(1)
}

fn inline_theme(color: ColorTheme, mode: ThemeMode) -> ChatInlineTheme {
    use ChatInlineTheme as T;
    match (color, mode) {
        (ColorTheme::Ocean, ThemeMode::Dark) => T::OceanDark,
        (ColorTheme::Ocean, ThemeMode::Light) => T::OceanLight,
        (ColorTheme::Classic, ThemeMode::Dark) => T::ClassicDark,
        (ColorTheme::Classic, ThemeMode::Light) => T::ClassicLight,
        (ColorTheme::Twilight, ThemeMode::Dark) => T::TwilightDark,
        (ColorTheme::Twilight, ThemeMode::Light) => T::TwilightLight,
        (ColorTheme::Sakura, ThemeMode::Dark) => T::SakuraDark,
        (ColorTheme::Sakura, ThemeMode::Light) => T::SakuraLight,
    }
}

impl SameAppView {
    fn chat_inline_routes(&self) -> Vec<Route> {
        let native: Vec<(&str, &str)> = NATIVE_INLINE
            .iter()
            .copied()
            .filter(|(id, _)| self.extensions_ui.is_enabled(id))
            .collect();
        let wasm: Vec<(&str, &str)> = self
            .active_wasm_ui_manifests()
            .into_iter()
            .flat_map(|m| {
                m.contributions
                    .chat_inline
                    .iter()
                    .map(|c| (m.id.as_str(), c.fence.as_str()))
            })
            .collect();
        route_table(&native, &wasm)
    }

    /// The segments of an assistant body that holds at least one routed block;
    /// `None` leaves the message to the ordinary Markdown path.
    fn chat_inline_segments(
        &self,
        body: &str,
        streaming: bool,
    ) -> Option<(Vec<Segment>, Vec<Route>)> {
        if !body.contains("```") && !body.contains("~~~") {
            return None;
        }
        let routes = self.chat_inline_routes();
        let segments = split::split(body, |f| routes.iter().any(|r| r.fence == f), streaming);
        segments
            .iter()
            .any(|s| matches!(s, Segment::Block(_)))
            .then_some((segments, routes))
    }

    pub(super) fn has_chat_inline_blocks(&self, body: &str, streaming: bool) -> bool {
        self.chat_inline_segments(body, streaming).is_some()
    }

    fn chat_inline_language(&self) -> ChatInlineLanguage {
        match self.config.language {
            Language::Ja => ChatInlineLanguage::Ja,
            Language::En => ChatInlineLanguage::En,
        }
    }

    fn chat_inline_context(
        &self,
        body: &str,
        streaming: bool,
        local_state: Map<String, Value>,
    ) -> ChatInlineRenderContext {
        ChatInlineRenderContext {
            block_body: body.to_string(),
            language: self.chat_inline_language(),
            theme: inline_theme(self.config.color_theme, self.config.theme),
            streaming,
            local_state,
        }
    }

    fn chat_inline_state(&self, key: &BlockKey, stored: bool) -> Map<String, Value> {
        let mut states = self.chat_inline.states.borrow_mut();
        if let Some(state) = states.get(key) {
            return state.clone();
        }
        // A live reply has no message row yet, hence no saved state.
        if !stored {
            return Map::new();
        }
        let state = self
            .storage
            .load_chat_inline_state(&key.session_id, &key.message_id, key.block)
            .ok()
            .flatten()
            .unwrap_or_default();
        states.insert(key.clone(), state.clone());
        state
    }

    /// Returns the outcome to show for a block, computing or requesting it when
    /// its inputs changed. `None` means "show the placeholder".
    fn resolve_chat_inline_block(
        &self,
        key: &BlockKey,
        block: &Block,
        route: &Route,
        live: bool,
        row: Row,
    ) -> (Option<Outcome>, bool) {
        let state = self.chat_inline_state(key, !live);
        let mut blocks = self.chat_inline.blocks.borrow_mut();
        // One render per extension at a time, so a long reply cannot overflow
        // the worker queue. The reply to it repaints and requests the next.
        let worker_busy = blocks
            .iter_mut()
            .any(|(_, e)| e.pending && e.extension_id == route.extension_id);
        let entry = blocks.get_or_insert_with(key, || BlockEntry::new(row));
        entry.row = row;
        if entry.extension_id != route.extension_id {
            *entry = BlockEntry::new(row);
            entry.extension_id = route.extension_id.clone();
        }
        entry.fence = block.fence.clone();
        entry.streaming = !block.closed;
        entry.live = live;
        entry.seen = self.chat_inline.pass;
        if entry.body != block.body {
            entry.body = block.body.clone();
        }
        if block.body.len() > MAX_CHAT_INLINE_BLOCK_BYTES {
            let error = t(
                self.config.language,
                "ブロックがサイズ上限を超えています",
                "The block exceeds the size limit",
            );
            entry.stamp = 0;
            entry.pending = false;
            entry.outcome = Some(Err(error.to_string()));
            return (entry.outcome.clone(), false);
        }

        if !block.closed {
            // WASM extensions are not called per delta; only the native engine
            // draws snapshots while the body grows.
            let grown = block.body.len() >= entry.snapshot_len + SNAPSHOT_STEP_BYTES;
            if route.native && grown {
                entry.snapshot_len = block.body.len();
                let context = self.chat_inline_context(&block.body, true, state);
                let rendered = generative_ui::render(context);
                if !rendered.fallback && !is_blank(&rendered.tree) {
                    entry.show(&key.element_id(), rendered.tree, true);
                }
            }
            return (entry.outcome.clone(), true);
        }

        let stamp = self.chat_inline_stamp(&block.body, &state);
        if entry.stamp != stamp && !entry.pending && !route.native && worker_busy {
            return (entry.outcome.clone(), true);
        }
        if entry.stamp != stamp && !entry.pending {
            entry.stamp = stamp;
            let context = self.chat_inline_context(&block.body, false, state);
            if route.native {
                let mut native = generative_ui::Block::new(context);
                let rendered = native.render();
                if rendered.fallback {
                    let reason = rendered.diagnostics.into_iter().next();
                    entry.native = None;
                    entry.outcome = Some(Err(reason.unwrap_or_default()));
                } else {
                    entry.native = Some(Box::new(native));
                    entry.show(&key.element_id(), rendered.tree, true);
                }
            } else {
                entry.pending = true;
                self.request_chat_inline_render(key.clone(), stamp, route, context);
            }
        }
        (entry.outcome.clone(), entry.pending)
    }

    fn chat_inline_stamp(&self, body: &str, state: &Map<String, Value>) -> u64 {
        hash_of((
            body,
            self.config.language == Language::Ja,
            format!("{:?}{:?}", self.config.color_theme, self.config.theme),
            serde_json::to_string(state).unwrap_or_default(),
        ))
    }

    fn request_chat_inline_render(
        &self,
        key: BlockKey,
        stamp: u64,
        route: &Route,
        context: ChatInlineRenderContext,
    ) {
        let manager = self.wasm_ui.manager.clone();
        let tx = self.ui_tx.clone();
        let extension_id = route.extension_id.clone();
        let fence = route.fence.clone();
        self.rt.spawn_blocking(move || {
            let result = serde_json::to_string(&context)
                .map_err(anyhow::Error::from)
                .and_then(|json| {
                    manager.render_surface(&extension_id, CHAT_INLINE_SURFACE_KIND, &fence, &json)
                })
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(UiAsyncMsg::ChatInlineRendered { key, stamp, result });
        });
    }

    /// Applies a WASM render; results for released or newer blocks are dropped.
    pub(super) fn apply_chat_inline_rendered(
        &mut self,
        key: BlockKey,
        stamp: u64,
        result: Result<DeclarativeUiTree, String>,
    ) -> bool {
        let row = {
            let mut blocks = self.chat_inline.blocks.borrow_mut();
            let Some(entry) = blocks.get(&key) else {
                return false;
            };
            entry.pending = false;
            if entry.stamp != stamp {
                return true;
            }
            match result {
                Ok(tree) => entry.show(&key.element_id(), tree, false),
                Err(error) => entry.outcome = Some(Err(error)),
            }
            entry.row
        };
        self.remeasure_chat_inline(&key, row);
        true
    }

    fn remeasure_chat_inline(&self, key: &BlockKey, row: Row) {
        if row.compact {
            self.remeasure_leader_feed_item(row.ix);
        } else if self.is_selected_session(&key.session_id) {
            match self.messages.get(row.ix) {
                Some(m) if m.id == key.message_id => self.remeasure_feed_item(row.ix),
                _ => self.mark_feed_tail_dirty(),
            }
        }
    }

    /// Markdown state of one part of a message. A large source is parsed in the
    /// background, so the row is remeasured after the result lands.
    /// Safe to call from a list item.
    fn chat_inline_markdown(
        &self,
        cache_key: &str,
        text: &str,
        key: &BlockKey,
        row: Row,
        cx: &mut Context<Self>,
    ) -> Entity<TextViewState> {
        let key = key.clone();
        self.chat_inline
            .markdown
            .state_for_tracked(cache_key, text, cx, move |this| {
                this.chat_inline
                    .remeasure
                    .borrow_mut()
                    .push((key.clone(), row))
            })
    }

    fn chat_inline_changed(&mut self, key: &BlockKey, cx: &mut Context<Self>) {
        let row = self.chat_inline.blocks.borrow_mut().get(key).map(|e| e.row);
        if let Some(row) = row {
            self.remeasure_chat_inline(key, row);
        }
        cx.notify();
    }

    /// Creates and updates the text fields of rendered blocks and does the other
    /// work feed items cannot: it needs the window, and it may touch the feed
    /// lists, so it runs from the root render before they are laid out.
    pub(super) fn ensure_chat_inline_inputs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chat_inline
            .feed_width
            .set(f32::from(self.feed.viewport_bounds().size.width));
        for (key, row) in self.chat_inline.remeasure.take() {
            self.remeasure_chat_inline(&key, row);
        }
        // Runs before this pass lays out the feed, so blocks not marked with
        // the previous pass are off screen.
        let pass = self.chat_inline.pass;
        self.chat_inline.pass += 1;
        let modal = self.chat_inline.modal.clone();
        for (key, entry) in self.chat_inline.blocks.get_mut().iter_mut() {
            entry.release_if_offscreen(pass, Some(key) == modal.as_ref(), |entry| {
                entry.holds_typed_text(cx)
            });
            let Some(Ok(tree)) = entry.outcome.clone() else {
                continue;
            };
            let mut fields = Vec::new();
            text_fields(&tree.root, &mut fields);
            for field in fields {
                let input = entry
                    .inputs
                    .entry((key.element_id(), field.state_key.to_string()))
                    .or_insert_with(|| {
                        let placeholder = field.placeholder.unwrap_or_default().to_string();
                        let input =
                            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
                        let key = key.clone();
                        let state_key = field.state_key.to_string();
                        entry.subscriptions.push(cx.subscribe_in(
                            &input,
                            window,
                            move |this, input, event: &InputEvent, window, cx| {
                                if matches!(event, InputEvent::Change) {
                                    let value = input.read(cx).value().to_string();
                                    this.chat_inline_typed(
                                        key.clone(),
                                        &state_key,
                                        value,
                                        window,
                                        cx,
                                    );
                                }
                            },
                        ));
                        input
                    });
                // Only a changed tree value replaces what the user typed.
                if entry.seeded.get(field.state_key).map(String::as_str) != Some(field.value) {
                    let value = field.value.to_string();
                    // Recorded first, so a change event sees it as the tree's.
                    entry
                        .seeded
                        .insert(field.state_key.to_string(), value.clone());
                    input.update(cx, |input, cx| input.set_value(value, window, cx));
                }
            }
        }
    }

    /// Typing into a bound field of a native block updates it locally right away.
    /// WASM blocks only receive the text when the user submits the field.
    fn chat_inline_typed(
        &mut self,
        key: BlockKey,
        state_key: &str,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        {
            let mut blocks = self.chat_inline.blocks.borrow_mut();
            let Some(entry) = blocks.get(&key) else {
                return;
            };
            // `seeded` also matches when the change came from the tree itself.
            if entry.native.is_none()
                || entry.streaming
                || entry.live
                || entry.seeded.get(state_key) == Some(&value)
            {
                return;
            }
            let Some(Ok(tree)) = &entry.outcome else {
                return;
            };
            let mut fields = Vec::new();
            text_fields(&tree.root, &mut fields);
            if !fields.iter().any(|f| f.bound && f.state_key == state_key) {
                return;
            }
            entry.seeded.insert(state_key.to_string(), value.clone());
        }
        self.chat_inline_action(key, format!("set:{state_key}"), value.into(), window, cx);
    }

    /// A widget of a rendered block was used: view changes stay in the block's
    /// store, everything else becomes an action of the owning extension.
    fn chat_inline_event(
        &mut self,
        key: BlockKey,
        event: InlineUiEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((store, inputs)) = self
            .chat_inline
            .blocks
            .borrow_mut()
            .get(&key)
            .map(|e| (Rc::clone(&e.store), e.inputs.clone()))
        else {
            return;
        };
        let scope = key.element_id();
        let action = {
            let mut store = store.borrow_mut();
            match event {
                InlineUiEvent::Action { action_id } => {
                    let mut values = Map::new();
                    store.export_scope_values(&scope, &mut values);
                    for ((_, state_key), input) in &inputs {
                        let text = input.read(cx).value().to_string();
                        values.insert(state_key.clone(), text.into());
                    }
                    // Submitting one field sends just its text.
                    let submitted = action_id
                        .strip_prefix("set:")
                        .filter(|k| inputs.contains_key(&(scope.clone(), k.to_string())))
                        .and_then(|k| values.get(k).cloned());
                    let input = submitted.unwrap_or(Value::Object(values));
                    Some((action_id, input))
                }
                InlineUiEvent::SetNumber {
                    state_key,
                    value,
                    action_id,
                } => {
                    store.numbers.insert((scope, state_key), value);
                    action_id.map(|id| (id, value.into()))
                }
                InlineUiEvent::SetBool {
                    state_key,
                    value,
                    action_id,
                } => {
                    store.booleans.insert((scope, state_key), value);
                    action_id.map(|id| (id, value.into()))
                }
                InlineUiEvent::SetChoice {
                    state_key,
                    value,
                    action_id,
                } => {
                    store.choices.insert((scope, state_key), value.clone());
                    action_id.map(|id| (id, value.into()))
                }
                InlineUiEvent::ToggleMultiChoice {
                    state_key,
                    value,
                    action_id,
                } => {
                    store.toggle_checklist_item(&scope, &state_key, &value);
                    let selected = store.multi_choices.get(&(scope, state_key)).cloned();
                    action_id.map(|id| (id, selected.unwrap_or_default().into()))
                }
                InlineUiEvent::SelectTab { node_key, index } => {
                    store.active_tabs.insert(node_key, index);
                    None
                }
                InlineUiEvent::ToggleAccordion { node_key, index } => {
                    store.toggle_accordion_section(&node_key, index);
                    None
                }
                InlineUiEvent::SetChartKind { node_key, kind } => {
                    store.chart_kinds.insert(node_key, kind);
                    None
                }
                InlineUiEvent::ToggleChartSeries {
                    node_key,
                    series_idx,
                } => {
                    store.toggle_chart_series(&node_key, series_idx);
                    None
                }
                InlineUiEvent::SelectDiagramNode { node_key, node_id } => {
                    match node_id {
                        Some(id) => store.active_diagram_nodes.insert(node_key, id),
                        None => store.active_diagram_nodes.remove(&node_key),
                    };
                    None
                }
            }
        };
        match action {
            Some((action_id, input)) => self.chat_inline_action(key, action_id, input, window, cx),
            None => self.chat_inline_changed(&key, cx),
        }
    }

    fn chat_inline_action(
        &mut self,
        key: BlockKey,
        action_id: String,
        input: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.chat_inline_state(&key, true);
        let (extension_id, fence, body, native_result) = {
            let mut blocks = self.chat_inline.blocks.borrow_mut();
            let Some(entry) = blocks.get(&key) else {
                return;
            };
            // Only finished blocks act, one action at a time.
            if entry.live || entry.streaming || entry.pending || entry.acting {
                return;
            }
            let native_result = entry.native.as_mut().map(|native| {
                native
                    .dispatch(&action_id, &input)
                    .map_err(|e| format!("{e:#}"))
            });
            (
                entry.extension_id.clone(),
                entry.fence.clone(),
                entry.body.clone(),
                native_result,
            )
        };
        // The extension may have been disabled since the block was drawn.
        let routes = self.chat_inline_routes();
        let Some(route) = routes
            .iter()
            .find(|r| r.fence == fence && r.extension_id == extension_id)
        else {
            return;
        };
        if route.native {
            if let Some(result) = native_result {
                self.finish_chat_inline_action(key, result, true, window, cx);
            }
            return;
        }
        let action = ChatInlineActionContext {
            context: self.chat_inline_context(&body, false, state),
            input,
        };
        if let Some(entry) = self.chat_inline.blocks.borrow_mut().get(&key) {
            entry.acting = true;
        }
        let manager = self.wasm_ui.manager.clone();
        let tx = self.ui_tx.clone();
        let handle = window.window_handle();
        self.rt.spawn_blocking(move || {
            let result = serde_json::to_string(&action)
                .map_err(anyhow::Error::from)
                .and_then(|json| {
                    manager.invoke_ui_action(
                        &extension_id,
                        CHAT_INLINE_SURFACE_KIND,
                        &fence,
                        &action_id,
                        &json,
                    )
                })
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(UiAsyncMsg::ChatInlineActed {
                key,
                window: handle,
                result,
            });
        });
    }

    pub(super) fn apply_chat_inline_acted(
        &mut self,
        key: BlockKey,
        window: gpui::AnyWindowHandle,
        result: Result<UiActionResponse, String>,
        cx: &mut Context<Self>,
    ) {
        match self.chat_inline.blocks.borrow_mut().get(&key) {
            Some(entry) if entry.acting => entry.acting = false,
            // Released meanwhile (session switch, extension disabled).
            _ => return,
        }
        // Setting the composer text needs the window, which this pump lacks.
        let view = cx.entity();
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                view.update(cx, |this, cx| {
                    this.finish_chat_inline_action(key, result, false, window, cx)
                });
            });
        });
    }

    fn finish_chat_inline_action(
        &mut self,
        key: BlockKey,
        result: Result<UiActionResponse, String>,
        engine: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let response = match result {
            Ok(response) => response,
            Err(err) => {
                self.note(NoteKind::Error, err);
                cx.notify();
                return;
            }
        };
        let lang = self.config.language;
        if response.reset || response.state_patch.is_some() {
            let mut state = if response.reset {
                Map::new()
            } else {
                self.chat_inline_state(&key, true)
            };
            for (name, value) in response.state_patch.into_iter().flatten() {
                if value.is_null() {
                    state.remove(&name);
                } else {
                    state.insert(name, value);
                }
            }
            self.save_chat_inline_state(&key, state);
        }
        if let Some(tree) = response.tree {
            let state = self.chat_inline_state(&key, true);
            let body = self
                .chat_inline
                .blocks
                .borrow_mut()
                .get(&key)
                .map(|e| e.body.clone());
            if let Some(body) = body {
                // The tree already reflects the new state: no second render.
                let stamp = self.chat_inline_stamp(&body, &state);
                if let Some(entry) = self.chat_inline.blocks.borrow_mut().get(&key) {
                    entry.stamp = stamp;
                    entry.show(&key.element_id(), tree, engine);
                }
            }
        }
        // Clipboard and composer effects only reach the chat the user is on.
        let on_screen =
            self.active_view == MainView::Chat && self.is_selected_session(&key.session_id);
        if on_screen {
            if let Some(text) = response.copy {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.note(NoteKind::Info, t(lang, "コピーしました", "Copied"));
            }
            if let Some(draft) = response.draft_prompt {
                if draft.trim_start().starts_with('/') || self.mentions_skill(&draft) {
                    self.note(
                        NoteKind::Info,
                        t(
                            lang,
                            "生成 UI からコマンドやスキル呼び出しは挿入できません",
                            "Generated UI cannot insert commands or skill calls",
                        ),
                    );
                } else if self.prompt_input.read(cx).value().trim().is_empty() {
                    self.prompt_input
                        .update(cx, |input, cx| input.set_value(draft, window, cx));
                } else {
                    self.note(
                        NoteKind::Info,
                        t(
                            lang,
                            "入力欄が空でないため下書きを挿入しませんでした",
                            "The draft was not inserted because the composer is not empty",
                        ),
                    );
                }
            }
            if let Some(prompt) = response.submit {
                self.chat_inline
                    .update_view_state(&key, |ui| ui.confirm_submit = Some(prompt));
            }
        }
        self.chat_inline_changed(&key, cx);
    }

    /// Whether sending `text` would invoke one of the user's `$skill`s.
    fn mentions_skill(&self, text: &str) -> bool {
        let names = extract_dollar_skill_names(text);
        !names.is_empty()
            && self
                .available_prompt_skills()
                .iter()
                .any(|s| names.iter().any(|n| s.name.eq_ignore_ascii_case(n)))
    }

    fn save_chat_inline_state(&mut self, key: &BlockKey, state: Map<String, Value>) {
        let result = if state.is_empty() {
            self.storage
                .delete_chat_inline_state(&key.session_id, &key.message_id, key.block)
                .map(|_| ())
        } else if serde_json::to_vec(&state).map_or(0, |v| v.len()) > MAX_CHAT_INLINE_STATE_BYTES {
            Err(anyhow::anyhow!("chat inline state exceeds byte limit"))
        } else {
            self.storage
                .save_chat_inline_state(&key.session_id, &key.message_id, key.block, &state)
        };
        match result {
            Ok(()) => self
                .chat_inline
                .states
                .borrow_mut()
                .insert(key.clone(), state),
            Err(err) => self.note(NoteKind::Error, format!("{err:#}")),
        }
    }

    fn reset_chat_inline_block(&mut self, key: &BlockKey, cx: &mut Context<Self>) {
        self.save_chat_inline_state(key, Map::new());
        self.chat_inline
            .update_view_state(key, |ui| ui.confirm_submit = None);
        if let Some(entry) = self.chat_inline.blocks.borrow_mut().get(key) {
            entry.stamp = 0;
        }
        self.chat_inline_changed(key, cx);
    }

    /// The user confirmed a prompt proposed by a block. It goes through the
    /// ordinary composer path, so it can never answer an approval.
    fn confirm_chat_inline_submit(
        &mut self,
        key: &BlockKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let Some(prompt) = self.chat_inline.view_state(key).confirm_submit else {
            return;
        };
        let busy = self.is_session_running(&key.session_id)
            || !self.prompt_input.read(cx).value().trim().is_empty()
            || !self.attachments.is_empty()
            || !self.selected_prompt_skills.is_empty();
        let refusal =
            if self.active_view != MainView::Chat || !self.is_selected_session(&key.session_id) {
                return;
            } else if busy {
                Some(t(
                    lang,
                    "応答の完了を待ち、入力欄と添付を空にしてから送信してください",
                    "Wait for the reply to finish and empty the composer and attachments first",
                ))
            } else if prompt.trim_start().starts_with('/') || self.mentions_skill(&prompt) {
                Some(t(
                    lang,
                    "生成 UI からコマンドやスキル呼び出しは送信できません",
                    "Generated UI cannot send commands or invoke skills",
                ))
            } else {
                None
            };
        if let Some(message) = refusal {
            self.note(NoteKind::Info, message);
            cx.notify();
            return;
        }
        self.chat_inline
            .update_view_state(key, |ui| ui.confirm_submit = None);
        self.prompt_input
            .update(cx, |input, cx| input.set_value(prompt, window, cx));
        self.send_current_prompt(window, cx);
        self.chat_inline_changed(key, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_wins_and_conflicts_are_reported() {
        let routes = route_table(
            &[("same.generative-ui", "same-ui")],
            &[("dev.b", "chart"), ("dev.z", "same-ui"), ("dev.a", "chart")],
        );
        assert_eq!(routes.len(), 2);
        assert_eq!(routes[0].extension_id, "same.generative-ui");
        assert!(routes[0].native);
        assert_eq!(routes[0].conflicts, vec!["dev.z"]);
        assert_eq!(routes[1].extension_id, "dev.a");
        assert_eq!(routes[1].conflicts, vec!["dev.b"]);
    }

    #[test]
    fn native_cache_releases_rendered_trees_during_history_churn() {
        use std::time::Instant;

        let body = r#"{"state":{"n":1},"view":[{"kind":"slider","bind":"n","min":0,"max":100},{"kind":"text","text":"{{ n * n }}"}]}"#;
        let source = format!("```same-ui\n{body}\n```");
        let mut host = ChatInlineHost::new();
        for (label, routed, message) in [
            ("disabled", false, source.as_str()),
            ("enabled unused", true, "Plain text"),
        ] {
            let started = Instant::now();
            for _ in 0..1_000 {
                assert!(
                    split::split(message, |fence| routed && fence == "same-ui", false)
                        .iter()
                        .all(|segment| !matches!(segment, Segment::Block(_)))
                );
            }
            assert_eq!(host.blocks.borrow_mut().iter_mut().count(), 0);
            eprintln!("{label}, 1000 messages: {:?}", started.elapsed());
        }

        for count in [1, 100, 1_000] {
            let started = Instant::now();
            for row in 0..count {
                let key = BlockKey {
                    session_id: count.to_string(),
                    message_id: row.to_string(),
                    block: 0,
                };
                let mut entry = BlockEntry::new(Row {
                    ix: row,
                    compact: false,
                });
                entry.extension_id = generative_ui::EXTENSION_ID.into();
                let mut native = Box::new(generative_ui::Block::new(ChatInlineRenderContext {
                    block_body: body.into(),
                    language: ChatInlineLanguage::En,
                    theme: ChatInlineTheme::OceanDark,
                    streaming: false,
                    local_state: Map::new(),
                }));
                let tree = native.render().tree;
                entry.show(&key.element_id(), tree, true);
                entry.native = Some(native);
                let weak = Rc::downgrade(entry.outcome.as_ref().unwrap().as_ref().unwrap());
                let mut cache = host.blocks.borrow_mut();
                cache.insert(key.clone(), entry);
                let entry = cache.get(&key).unwrap();
                entry.release_if_offscreen(0, false, |_| false);
                assert!(weak.upgrade().is_some());
                entry.release_if_offscreen(1, false, |_| false);
                assert!(weak.upgrade().is_none());
                assert!(entry.native.is_none());
            }
            assert_eq!(
                host.blocks.borrow_mut().iter_mut().count(),
                count.min(MAX_CACHED_TREES)
            );
            host.release();
            assert_eq!(host.blocks.borrow_mut().iter_mut().count(), 0);
            eprintln!(
                "{count} rendered and released blocks: {:?}",
                started.elapsed()
            );
        }

        let mut block = generative_ui::Block::new(ChatInlineRenderContext {
            block_body: body.into(),
            language: ChatInlineLanguage::En,
            theme: ChatInlineTheme::OceanDark,
            streaming: false,
            local_state: Map::new(),
        });
        let key = BlockKey {
            session_id: "slider".into(),
            message_id: "0".into(),
            block: 0,
        };
        let started = Instant::now();
        for step in 0..1_000 {
            let response = block.dispatch("set:n", &Value::from(step % 101)).unwrap();
            let mut cache = host.blocks.borrow_mut();
            let entry = cache.get_or_insert_with(&key, || {
                BlockEntry::new(Row {
                    ix: 0,
                    compact: false,
                })
            });
            entry.show(&key.element_id(), response.tree.unwrap(), true);
        }
        eprintln!("1000 slider updates: {:?}", started.elapsed());
        // Run the process-wide RSS assertion in a dedicated test invocation.
        #[cfg(target_os = "linux")]
        let rss_check = std::env::var_os("SAME_INLINE_RSS_CHECK").is_some();
        #[cfg(not(target_os = "linux"))]
        let rss_check = false;
        let rss = |field: &str| -> usize {
            std::fs::read_to_string("/proc/self/status")
                .unwrap()
                .lines()
                .find_map(|line| line.strip_prefix(field))
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .parse()
                .unwrap()
        };
        host.release();
        for phase in ["session switch", "extension toggle"] {
            let mut samples = Vec::new();
            for round in 0..=100 {
                let mut key = key.clone();
                if phase == "session switch" {
                    key.session_id = round.to_string();
                }
                let mut entry = BlockEntry::new(Row {
                    ix: 0,
                    compact: false,
                });
                let mut native = Box::new(generative_ui::Block::new(ChatInlineRenderContext {
                    block_body: body.into(),
                    language: ChatInlineLanguage::En,
                    theme: ChatInlineTheme::OceanDark,
                    streaming: false,
                    local_state: Map::new(),
                }));
                entry.show(&key.element_id(), native.render().tree, true);
                entry.native = Some(native);
                let store = Rc::downgrade(&entry.store);
                let outcome = Rc::downgrade(entry.outcome.as_ref().unwrap().as_ref().unwrap());
                host.blocks.borrow_mut().insert(key, entry);
                host.release();
                assert!(store.upgrade().is_none());
                assert!(outcome.upgrade().is_none());
                assert_eq!(host.blocks.borrow_mut().iter_mut().count(), 0);
                if rss_check && round % 25 == 0 {
                    samples.push(rss("VmRSS:"));
                }
            }
            if rss_check {
                eprintln!("{phase} VmRSS (KiB): {samples:?}");
                let warmed = &samples[1..];
                let spread = warmed.iter().max().unwrap() - warmed.iter().min().unwrap();
                assert!(spread <= 512, "{phase} RSS spread: {spread} KiB");
            }
        }
        if rss_check {
            eprintln!("Peak RSS: {} KiB", rss("VmHWM:"));
        }
    }

    #[test]
    fn continuous_inline_updates_persist_to_sqlite() -> anyhow::Result<()> {
        use same_core::{Message, MessageRole, Storage};
        use std::time::Instant;

        let directory = std::env::temp_dir().join(format!("same-inline-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory)?;
        let result = (|| -> anyhow::Result<()> {
            let db = Storage::open(&directory.join("state.db"))?;
            let workspace = db.create_workspace("workspace")?;
            let project = db.create_project(&workspace.id, "project", "/tmp", "")?;
            let session = db.create_session(&project.id, None, "chat", "test", None)?;
            let body = r#"{"state":{"n":0,"name":""},"computed":{"score":"n * n + len(name)"},"view":[{"kind":"slider","label":"Score","bind":"n","min":0,"max":1000},{"kind":"text_input","bind":"name"},{"kind":"text","text":"Score {{ score }}"}]}"#;
            let message = Message {
                id: "inline".into(),
                session_id: session.id.clone(),
                role: MessageRole::Assistant,
                content: format!("```same-ui\n{body}\n```"),
                thinking: None,
                tool_calls: Vec::new(),
                provider_id: None,
                model: None,
                created_at: chrono::Utc::now(),
            };
            db.append_message(&message)?;
            let mut block = generative_ui::Block::new(ChatInlineRenderContext {
                block_body: body.into(),
                language: ChatInlineLanguage::En,
                theme: ChatInlineTheme::OceanDark,
                streaming: false,
                local_state: Map::new(),
            });
            assert!(!block.render().fallback);
            let mut state = Map::new();
            for field in ["n", "name"] {
                let mut samples = Vec::with_capacity(1_000);
                for step in 1..=1_000 {
                    let value = if field == "n" {
                        Value::from(step)
                    } else {
                        Value::from(format!("担当 {step}"))
                    };
                    let started = Instant::now();
                    let update = block.dispatch(&format!("set:{field}"), &value)?;
                    let tree = update.tree.unwrap();
                    state.extend(update.state_patch.unwrap());
                    db.save_chat_inline_state(&session.id, &message.id, 0, &state)?;
                    samples.push(started.elapsed());
                    assert_eq!(state[field], value);
                    if step == 1_000 {
                        let expected = if field == "n" {
                            "Score 1000000"
                        } else {
                            "Score 1000007"
                        };
                        assert!(serde_json::to_string(&tree)?.contains(expected));
                    }
                }
                samples.sort_unstable();
                eprintln!(
                    "{field}: 1000 recalculations and SQLite writes, p50 {:?}, p95 {:?}",
                    samples[499], samples[949]
                );
            }
            let exact = Map::from_iter([(
                "x".into(),
                Value::from("a".repeat(MAX_CHAT_INLINE_STATE_BYTES - 8)),
            )]);
            assert_eq!(
                serde_json::to_vec(&exact)?.len(),
                MAX_CHAT_INLINE_STATE_BYTES
            );
            db.save_chat_inline_state(&session.id, &message.id, 1, &exact)?;
            let oversized = Map::from_iter([(
                "x".into(),
                Value::from("a".repeat(MAX_CHAT_INLINE_STATE_BYTES - 7)),
            )]);
            assert!(db
                .save_chat_inline_state(&session.id, &message.id, 1, &oversized)
                .is_err());
            drop(db);
            let reopened = Storage::open(&directory.join("state.db"))?;
            assert_eq!(
                reopened.load_chat_inline_state(&session.id, &message.id, 0)?,
                Some(state)
            );
            assert_eq!(
                reopened.load_chat_inline_state(&session.id, &message.id, 1)?,
                Some(exact)
            );
            Ok(())
        })();
        let cleanup = std::fs::remove_dir_all(directory);
        result?;
        cleanup?;
        Ok(())
    }

    #[test]
    fn every_theme_maps_to_its_own_inline_theme() {
        let mut seen = Vec::new();
        for color in ColorTheme::ALL {
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                let theme = inline_theme(color, mode);
                assert!(!seen.contains(&theme));
                seen.push(theme);
            }
        }
    }
}
