use super::*;
use same_core::{ContextManager, Storage, StorageExtensions};
use same_ext_api::{
    ChatInlineActionContext, ChatInlineLanguage, ChatInlineRenderContext, ChatInlineTheme, UiNode,
};
use same_mcp::{NativeMcpPolicy, NativeToolRegistry};
use serde_json::{json, Map, Value};

fn context(body: &str, streaming: bool) -> ChatInlineRenderContext {
    ChatInlineRenderContext {
        block_body: body.into(),
        language: ChatInlineLanguage::En,
        theme: ChatInlineTheme::OceanDark,
        streaming,
        local_state: Map::new(),
    }
}

fn tree_json(rendered: &Rendered) -> String {
    serde_json::to_string(&rendered.tree).unwrap()
}

/// Visits every node, including those nested in tabs and containers.
fn count_nodes(value: &Value) -> usize {
    match value {
        Value::Object(o) => {
            usize::from(o.contains_key("kind")) + o.values().map(count_nodes).sum::<usize>()
        }
        Value::Array(a) => a.iter().map(count_nodes).sum(),
        _ => 0,
    }
}

#[test]
fn manifest_routes_the_fence() {
    let manifest = manifest();
    let routes = same_ext_api::chat_inline_routes([&manifest]).unwrap();
    assert_eq!(routes[FENCE].as_str(), EXTENSION_ID);
    assert!(manifest.official && manifest.default_enabled);
    assert_eq!(manifest.contributions.chat_inline, [contribution()]);
    assert_eq!(descriptor(), manifest.to_descriptor());
    assert!(!manifest.capabilities.conversation_body);
}

#[test]
fn every_documented_example_renders_cleanly() {
    let examples = mcp::spec_text("examples").unwrap();
    let blocks: Vec<_> = examples
        .split("```same-ui\n")
        .skip(1)
        .map(|b| b.split("\n```").next().unwrap())
        .collect();
    assert_eq!(blocks.len(), mcp::EXAMPLES.len());
    for block in blocks {
        let rendered = render(context(block, false));
        assert!(!rendered.fallback, "{:?}", rendered.diagnostics);
        assert!(
            rendered.diagnostics.is_empty(),
            "{:?}",
            rendered.diagnostics
        );
        rendered.tree.validate().unwrap();
    }
}

#[test]
fn actions_resolve_locally_and_restore_state() {
    let body = mcp::EXAMPLES[0];
    let mut block = Block::new(context(body, false));
    let initial = block.render();
    assert!(tree_json(&initial).contains("9,656"));
    assert_eq!(block.take_recomputed(), ["r", "n", "monthly"]);

    let response = block.dispatch("set:years", &json!(20.0)).unwrap();
    assert_eq!(response.state_patch.unwrap()["years"], json!(20));
    // `r` does not depend on `years`, so it is not evaluated again.
    assert_eq!(block.take_recomputed(), ["n", "monthly"]);
    assert!(block.dispatch("set:years", &json!("x")).is_err());
    assert!(block.dispatch("set:monthly", &json!(1)).is_err());
    assert!(block.dispatch("do:approve", &Value::Null).is_err());

    let copied = block.dispatch("do:_1", &Value::Null).unwrap();
    assert_eq!(copied.copy.as_deref(), Some("5,546"));
    let reset = block.dispatch("do:reset", &Value::Null).unwrap();
    assert!(reset.reset && reset.state_patch.is_none());
    assert_eq!(reset.tree.unwrap(), initial.tree);

    let mut restored = context(body, false);
    restored.local_state = json!({"years": 20, "hack": true})
        .as_object()
        .unwrap()
        .clone();
    let action = ChatInlineActionContext {
        context: restored,
        input: Value::Null,
    };
    let copied = handle_action(action, "do:_1").unwrap();
    assert_eq!(copied.copy.as_deref(), Some("5,546"));
}

#[test]
fn set_state_toggle_and_prompt_actions() {
    let body = r#"{"state":{"a":1,"b":2,"on":false},"actions":{
        "swap":{"type":"set_state","values":{"a":{"$expr":"b"},"b":{"$expr":"a"}}},
        "bad":{"type":"set_state","values":{"a":9,"b":{"$expr":"1/0"}}},
        "flip":{"type":"toggle","key":"on"},
        "draft":{"type":"draft_prompt","text":"a={{a}}"},
        "send":{"type":"submit","text":"b={{b}}"}},
        "view":{"kind":"text","text":"{{a}}{{b}}{{on}}"}}"#;
    let mut block = Block::new(context(body, false));
    let swapped = block.dispatch("do:swap", &Value::Null).unwrap();
    assert_eq!(
        Value::from(swapped.state_patch.unwrap()),
        json!({"a": 2, "b": 1})
    );
    assert!(block.dispatch("do:bad", &Value::Null).is_err());
    assert_eq!(block.state().get("a"), Some(&json!(2)));
    block.dispatch("do:flip", &Value::Null).unwrap();
    assert_eq!(block.state().get("on"), Some(&json!(true)));
    let draft = block.dispatch("do:draft", &Value::Null).unwrap();
    assert_eq!(draft.draft_prompt.as_deref(), Some("a=2"));
    let submit = block.dispatch("do:send", &Value::Null).unwrap();
    assert_eq!(submit.submit.as_deref(), Some("b=1"));
}

#[test]
fn every_streaming_prefix_is_safe_and_monotonic() {
    let body = r#"{"version":1,"title":"T","state":{"n":12,"s":"a\"}"},"view":[
        {"kind":"text","text":"n={{ n * 2 }}"},
        {"kind":"table","headers":["a","b"],"rows":[[1,2],[3,4]]},
        {"kind":"chart","labels":["x","y"],"series":[{"label":"s","values":[1,23]}]},
        {"kind":"tabs","tabs":[{"label":"日本","children":[{"kind":"slider","bind":"n"}]}]},
        {"kind":"svg","alt":"d","source":"<svg viewBox='0 0 9 9'><path d='M0 0L9 9'/></svg>"},
        {"kind":"button","label":"Go","action":{"type":"submit","text":"hi"}}]}"#;
    let mut previous = 0;
    let ends = body.char_indices().map(|(i, _)| i).chain([body.len()]);
    for end in ends {
        let rendered = render(context(&body[..end], true));
        assert!(
            !rendered.fallback,
            "{end}: {:?} {}",
            rendered.diagnostics,
            &body[..end]
        );
        rendered.tree.validate().unwrap();
        let json = serde_json::to_value(&rendered.tree).unwrap();
        let nodes = count_nodes(&json);
        assert!(nodes >= previous, "{end}: {}", &body[..end]);
        previous = nodes;
        let text = json.to_string();
        assert!(!text.contains("set:n") && !text.contains(r#""disabled":false"#));
    }
    let streamed = tree_json(&render(context(body, true)));
    let finished = tree_json(&render(context(body, false)));
    assert!(streamed.contains(r#""disabled":true"#));
    assert!(finished.contains("set:n") && finished.contains("do:_1"));
    assert_eq!(previous, 9);

    let mut live = Block::new(context(body, true));
    assert_eq!(
        live.dispatch("do:_1", &Value::Null).unwrap(),
        Default::default()
    );
}

#[test]
fn hostile_or_unsupported_blocks_degrade_safely() {
    for body in [
        "not json",
        "[]",
        r#"{"version":2,"view":{"kind":"text","text":"x"}}"#,
        r#"{"view":{"kind":"unknown"}}"#,
    ] {
        let rendered = render(context(body, false));
        assert!(rendered.fallback, "{body}");
        rendered.tree.validate().unwrap();
    }
    let huge = format!(
        r#"{{"view":[{}]}}"#,
        vec![r#"{"kind":"spacer"}"#; 600].join(",")
    );
    assert!(render(context(&huge, false)).fallback);

    let body = r#"{"view":[
        {"kind":"markdown","text":"!![x](https://evil/a.png) <img src=x>"},
        {"kind":"button","label":"Approve","action_id":"approve"},
        {"kind":"list","items":[{"title":"i","action_id":"approve"}]},
        {"kind":"svg","alt":"fallback alt","source":"<!DOCTYPE svg><svg/>"},
        {"kind":"text","text":"{{ 1/0 }}","tone":"rainbow"}]}"#;
    let rendered = render(context(body, false));
    let json = tree_json(&rendered);
    assert!(!rendered.fallback);
    assert!(!json.contains("![") && !json.contains("<img") && !json.contains("approve"));
    assert!(json.contains("fallback alt") && json.contains("—"));
    let UiNode::VStack { children, .. } = rendered.tree.root else {
        panic!("expected a stack");
    };
    assert!(matches!(children[1], UiNode::Button { disabled: true, .. }));
}

#[test]
fn foreign_formats_can_be_adapted() {
    struct Adapter;
    impl spec::SpecAdapter for Adapter {
        fn adapt(&self, document: &Value) -> Option<Value> {
            let text = document.get("a2ui")?;
            Some(json!({"version": 1, "view": {"kind": "text", "text": text}}))
        }
    }
    let adapters: Vec<Box<dyn spec::SpecAdapter>> = vec![Box::new(Adapter)];
    let mut block = Block::with_adapters(context(r#"{"a2ui":"hello"}"#, false), &adapters);
    assert!(tree_json(&block.render()).contains("hello"));
}

#[test]
fn guidance_and_spec_tool_follow_the_extension_switch() {
    assert!(ContextManager::estimate_tokens(mcp::PROMPT_GUIDANCE) <= 300);

    let mut tools = NativeToolRegistry::default();
    mcp::register_native_tools(&mut tools);
    let policy = NativeMcpPolicy {
        enabled: true,
        ..Default::default()
    };
    let call = |storage: &Storage, args: Value| {
        tools.call_blocking(
            mcp::SPEC_TOOL_NAME,
            args.as_object().unwrap(),
            &policy,
            true,
            storage,
        )
    };

    // Without the seeded row everything fails closed.
    let bare = Storage::open_in_memory().unwrap();
    assert!(mcp::prompt_guidance(&bare).is_none());
    assert_eq!(call(&bare, json!({})).1, "denied");

    let directory = std::env::temp_dir().join(format!("same-genui-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let schemas = [storage_schema()];
    let storage = Storage::open_with(
        &directory.join("test.db"),
        StorageExtensions {
            schemas: &schemas,
            group_hooks: Vec::new(),
        },
    )
    .unwrap();
    assert!(mcp::prompt_guidance(&storage).is_some());
    assert_eq!(tools.list_tools(&policy, true).len(), 1);
    for category in [
        "overview",
        "components",
        "expressions",
        "actions",
        "svg",
        "examples",
    ] {
        assert_eq!(
            call(&storage, json!({"category": category})).1,
            "success",
            "{category}"
        );
    }
    assert_eq!(call(&storage, json!({"category": "nope"})).1, "error");

    storage.set_extension_enabled(EXTENSION_ID, false).unwrap();
    assert!(mcp::prompt_guidance(&storage).is_none());
    assert_eq!(call(&storage, json!({})).1, "denied");
    drop(storage);
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn chained_derived_values_cannot_exhaust_a_small_stack() {
    let nested = |inner: &str| format!("{}{inner}{}", "abs(".repeat(44), ")".repeat(44));
    let computed: Map<String, Value> = (0..16)
        .map(|i| {
            let next = if i == 15 {
                "1".into()
            } else {
                format!("d{}", i + 1)
            };
            // Parentheses are the parser's deepest path; hit it mid-chain.
            let source = if i == 2 {
                format!("{}{next}{}", "(".repeat(47), ")".repeat(47))
            } else {
                nested(&next)
            };
            (format!("d{i}"), source.into())
        })
        .collect();
    let mut view = json!({"kind": "text", "text": format!("{{{{{}}}}}", nested("d0"))});
    for _ in 0..30 {
        view = json!({"kind": "v_stack", "children": [view]});
    }
    let body = json!({"computed": computed, "view": view}).to_string();
    let rendered = std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || render(context(&body, false)))
        .unwrap()
        .join()
        .unwrap();
    assert!(!rendered.diagnostics.is_empty());
}

#[test]
fn completion_scenarios_render_and_update() {
    let scenarios = [
        (
            "Laravel",
            r#"{"view":{"kind":"svg","alt":"Laravel request lifecycle","source":"<svg viewBox='0 0 280 60'><text x='5' y='25'>Router → Controller → Eloquent</text></svg>"}}"#,
            "Laravel request lifecycle",
            None,
        ),
        (
            "Microservices",
            r#"{"view":{"kind":"diagram","nodes":[{"id":"api","label":"API gateway"},{"id":"orders","label":"Orders"},{"id":"stock","label":"Inventory"}],"edges":[{"from":"api","to":"orders"},{"from":"orders","to":"stock"}]}}"#,
            "Inventory",
            None,
        ),
        (
            "Sales",
            r#"{"view":{"kind":"chart","chart_type":"bar","labels":["Jan","Feb","Mar"],"series":[{"label":"Revenue","values":[12,15,19],"chart_type":"bar"},{"label":"Forecast","values":[13,16,20],"chart_type":"line"}]}}"#,
            "Revenue",
            None,
        ),
        (
            "Compound interest",
            r#"{"state":{"years":1},"computed":{"total":"1000 * 1.1 ^ years"},"view":[{"kind":"slider","bind":"years","label":"Years","min":1,"max":20},{"kind":"metric","label":"Balance","value":"{{ fixed(total, 0) }}"}]}"#,
            "1100",
            Some(("years", json!(2), "1210")),
        ),
        (
            "Trigonometry",
            r#"{"state":{"amplitude":1},"view":[{"kind":"slider","bind":"amplitude","label":"Amplitude","min":1,"max":3},{"kind":"chart","labels":["0","π/2","π","3π/2"],"series":[{"label":"Sine","values":{"$expr":"map(range(4), amplitude * sin(x * 1.5707963267948966))"}}]}]}"#,
            "Sine",
            Some(("amplitude", json!(2), "[0.0,2.0,")),
        ),
        (
            "Compare plans",
            r#"{"state":{"plan":"A"},"view":[{"kind":"segmented_control","label":"Plan","bind":"plan","options":["A","B","C"]},{"kind":"card","title":"A","children":[]},{"kind":"card","title":"B","children":[]},{"kind":"card","title":"C","children":[]},{"kind":"text","text":"Selected {{ plan }}"}]}"#,
            "Selected A",
            Some(("plan", json!("C"), "Selected C")),
        ),
        (
            "Progress",
            r#"{"state":{"done":[]},"view":[{"kind":"checklist","bind":"done","label":"Tasks","options":["design","review"]},{"kind":"progress","label":"Complete","value":{"$expr":"len(done) / 2"}}]}"#,
            "Complete",
            Some(("done", json!(["design"]), r#""value":0.5"#)),
        ),
        (
            "Task DAG",
            r#"{"view":{"kind":"diagram","nodes":[{"id":"plan","label":"Plan"},{"id":"build","label":"Build"},{"id":"test","label":"Verify"}],"edges":[{"from":"plan","to":"build"},{"from":"plan","to":"test"},{"from":"build","to":"test"}]}}"#,
            "Verify",
            None,
        ),
        (
            "Member roster",
            r#"{"state":{"lead":"Yuki"},"view":[{"kind":"text_input","bind":"lead","placeholder":"Lead"},{"kind":"text","text":"Lead: {{ lead }}"}]}"#,
            "Lead: Yuki",
            Some(("lead", json!("森"), "Lead: 森")),
        ),
    ];
    for (name, body, expected, action) in scenarios {
        let mut block = Block::new(context(body, false));
        let rendered = block.render();
        assert!(
            !rendered.fallback && rendered.diagnostics.is_empty(),
            "{name}: {:?}",
            rendered.diagnostics
        );
        rendered.tree.validate().unwrap();
        assert!(
            tree_json(&rendered).contains(expected),
            "{name}: {}",
            tree_json(&rendered)
        );
        if let Some((key, input, expected)) = action {
            let response = block.dispatch(&format!("set:{key}"), &input).unwrap();
            assert_eq!(response.state_patch.unwrap()[key], input, "{name}");
            let tree = response.tree.unwrap();
            tree.validate().unwrap();
            let serialized = serde_json::to_string(&tree).unwrap();
            assert!(serialized.contains(expected), "{name}: {serialized}");
        }
    }
}

#[test]
fn oversized_blocks_fall_back_independently_in_both_languages() {
    let bytes = "界".repeat(same_ext_api::MAX_CHAT_INLINE_BLOCK_BYTES / 3 + 1);
    let mut deep = json!({"kind": "text", "text": "deep"});
    for _ in 0..=same_ext_api::ui::MAX_UI_TREE_DEPTH {
        deep = json!({"kind":"v_stack", "children":[deep]});
    }
    let points = vec![1; 300];
    let chart =
        json!({"view":{"kind":"chart","labels":points,"series":[{"label":"big","values":points}]}})
            .to_string();
    let deep = json!({"view": deep}).to_string();
    let neighbor = r#"{"view":{"kind":"text","text":"Neighbor"}} "#;
    let expected = render(context(neighbor, false)).tree;
    for body in [&bytes, &deep, &chart] {
        for (language, title) in [
            (ChatInlineLanguage::En, "Can't display generated UI"),
            (ChatInlineLanguage::Ja, "生成UIを表示できません"),
        ] {
            let rejected = render(ChatInlineRenderContext {
                language,
                ..context(body, false)
            });
            assert!(rejected.fallback, "{:?}", rejected.diagnostics);
            rejected.tree.validate().unwrap();
            assert!(tree_json(&rejected).contains(title));
        }
        assert_eq!(render(context(neighbor, false)).tree, expected);
    }
}

#[test]
fn chart_types_normalize_and_legacy_fields_stay_omitted() {
    use same_ext_api::ui::UiChartKind;

    for kind in ["bar", "line", "area", "pie", "donut", "scatter"] {
        let body = json!({"view": {
            "kind": format!("{kind}_chart"), "labels": ["Jan"],
            "series": [{"label":"Revenue", "values":[12], "chart_type":"bar"},
                       {"label":"Forecast", "values":[15], "type":"line"}]
        }});
        let rendered = render(context(&body.to_string(), false));
        let UiNode::Chart {
            chart_type, series, ..
        } = rendered.tree.root
        else {
            panic!("Expected chart for {kind}: {:?}", rendered.diagnostics);
        };
        assert_eq!(chart_type, serde_json::from_value(json!(kind)).unwrap());
        assert_eq!(series[0].chart_type, Some(UiChartKind::Bar));
        assert_eq!(series[1].chart_type, Some(UiChartKind::Line));
    }

    let rendered = render(context(
        r#"{"view":{"kind":"chart","type":"doughnut","labels":["Jan"],"series":[{"label":"Revenue","values":[12],"chart_type":"invalid"}]}}"#,
        false,
    ));
    let tree: Value = serde_json::from_str(&tree_json(&rendered)).unwrap();
    assert_eq!(tree["root"]["chart_type"], "donut");
    assert!(tree["root"]["series"][0].get("chart_type").is_none());
}
