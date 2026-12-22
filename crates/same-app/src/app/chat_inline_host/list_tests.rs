//! Draws inline blocks through the real window, `gpui::list` and `ListState`,
//! which renders its items while its own state is mutably borrowed.

use super::super::{LiveDraft, SameAppView};
use chrono::Utc;
use gpui::{AppContext as _, TestAppContext, VisualTestContext};
use gpui_component::Root;
use same_core::{AppPaths, Message, MessageRole};

const BLOCK: &str = r#"```same-ui
{"state":{"n":1},"view":[{"kind":"slider","bind":"n","min":0,"max":100},{"kind":"text","text":"{{ n * n }}"}]}
```"#;

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

#[gpui::test]
fn inline_blocks_survive_list_layout_while_streaming(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let dir = std::env::temp_dir().join(format!("same-list-test-{}", uuid::Uuid::new_v4()));
    let paths = AppPaths {
        config_dir: dir.join("config"),
        data_dir: dir.join("data"),
        config_file: dir.join("config/config.toml"),
        db_file: dir.join("data/same.db"),
    };
    std::fs::create_dir_all(&paths.config_dir).unwrap();
    std::fs::create_dir_all(&paths.data_dir).unwrap();

    cx.update(gpui_component::init);
    let mut app = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| SameAppView::new_with_paths(paths, None, window, cx).unwrap());
        app = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = app.unwrap();

    let session_id = app.update_in(cx, |this, window, cx| {
        let project = this.selected_project_id.clone().unwrap();
        let session = this
            .storage
            .create_session(&project, None, "inline", "codex", None)
            .unwrap();
        this.storage
            .append_message(&Message {
                id: "stored".into(),
                session_id: session.id.clone(),
                role: MessageRole::Assistant,
                content: format!("Before\n\n{BLOCK}\n\nAfter"),
                thinking: None,
                tool_calls: Vec::new(),
                provider_id: None,
                model: None,
                created_at: Utc::now(),
            })
            .unwrap();
        let id = session.id.clone();
        this.sessions.push(session);
        this.select_session(id.clone(), window, cx);
        cx.notify();
        id
    });
    draw(cx);
    draw(cx);

    // The stored block was resolved by a list item, at the measured width.
    app.read_with(cx, |this, _| {
        assert!(this.feed.viewport_bounds().size.width > gpui::px(0.0));
        let mut blocks = this.chat_inline.blocks.borrow_mut();
        assert!(blocks
            .iter_mut()
            .any(|(key, e)| key.message_id == "stored" && matches!(e.outcome, Some(Ok(_)))));
    });

    // A reply whose Markdown changes between frames, around a closed block and
    // a still open one.
    app.update(cx, |this, cx| {
        let mut draft = LiveDraft::new();
        draft.push_content(&format!("Intro\n\n{BLOCK}\n\nTrailing"));
        this.live_drafts.insert(session_id.clone(), draft);
        this.mark_feed_tail_dirty();
        cx.notify();
    });
    draw(cx);
    let open = format!(
        "\n\n```same-ui\n{{\"view\":[{{\"kind\":\"text\",\"text\":\"{}\"}},",
        "streaming ".repeat(40)
    );
    for delta in [" words", " and **more** words", open.as_str(), "{\"kind\":"] {
        app.update(cx, |this, cx| {
            this.live_drafts
                .get_mut(&session_id)
                .unwrap()
                .push_content(delta);
            this.mark_feed_tail_dirty();
            cx.notify();
        });
        draw(cx);
    }
    // The streaming reply's closed block was drawn by the list, too.
    app.read_with(cx, |this, _| {
        let draft = &this.live_drafts[&session_id].id;
        let mut blocks = this.chat_inline.blocks.borrow_mut();
        assert!(blocks
            .iter_mut()
            .any(|(key, e)| &key.message_id == draft && matches!(e.outcome, Some(Ok(_)))));
    });

    let _ = std::fs::remove_dir_all(&dir);
}
