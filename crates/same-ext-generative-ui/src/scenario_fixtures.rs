[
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
]
