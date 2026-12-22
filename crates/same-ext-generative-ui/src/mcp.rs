//! Hybrid model instructions: a tiny always-on hint plus a read-only Native MCP
//! tool that serves the detailed specification on demand.

use crate::EXTENSION_ID;
use rmcp::model::{CallToolResult, ContentBlock, Tool};
use same_core::Storage;
use same_mcp::{NativeMcpPolicy, NativeToolOutcome, NativeToolProvider, NativeToolRegistry};
use serde_json::{json, Map, Value};

pub const SPEC_TOOL_NAME: &str = "generative_ui_spec";

pub const PROMPT_GUIDANCE: &str = "[SAME Generative UI] When a diagram, chart, comparison or \
interactive calculator explains better than prose, you may emit a ```same-ui fenced block \
containing one JSON object: {\"version\":1,\"title\":\"..\",\"state\":{},\"view\":{\"kind\":..}}. \
Kinds include text, markdown, card, grid, table, chart, diagram, svg, metric, slider, select, \
button. Strings may embed {{ expr }} over state. Plain data only: no HTML, scripts or URLs. \
Before using anything beyond simple text/table/chart, call the generative_ui_spec tool. \
Keep a short prose explanation too.";

/// The hint to prepend to agent context, or `None` while the extension is
/// disabled (or its state cannot be read).
pub fn prompt_guidance(storage: &Storage) -> Option<&'static str> {
    storage
        .is_extension_enabled(EXTENSION_ID)
        .unwrap_or(false)
        .then_some(PROMPT_GUIDANCE)
}

const CATEGORIES: [&str; 6] = [
    "overview",
    "components",
    "expressions",
    "actions",
    "svg",
    "examples",
];

const OVERVIEW: &str = r#"A ```same-ui block is one JSON object:
{"version":1,"title":"optional","state":{"key":initial},"computed":{"name":"expr"},
 "actions":{"name":{"type":..}},"view":NODE or [NODE,...]}
- version must be 1.
- state: up to 64 keys holding numbers, strings, booleans or arrays of them.
- Any node property may be {"$expr":"..."}; any string may embed {{ expr }}.
- Any node may set "visible_if":"expr".
- Limits: 64 KiB per block, 512 nodes/items, depth 32. No external resources.
- Put "state" and "computed" before "view" so the block renders well while streaming.
Other categories: components, expressions, actions, svg, examples."#;

const COMPONENTS: &str = r#"Every node is {"kind":..}. Tones: default|muted|accent|success|warning|danger.
Layout: v_stack{children,gap}, h_stack{children,wrap,align}, grid{columns,children},
 card{title,subtitle,children}, scroll{max_height,children}, divider, spacer,
 tabs{tabs:[{label,children}]}, accordion{sections:[{label,children}]}
Display: text{text,size:xs|sm|base|lg,tone,bold}, markdown{text}, badge{text,tone},
 key_value{key,value,tone}, metric{label,value}, progress{label,value:0..1},
 gauge{label,value,min,max}, empty_state{title,description}, icon{name,label}
Data: chart{chart_type?,labels,series:[{label,values,chart_type?}]} (one value per label).
Chart types: bar|line|area|pie|donut (alias doughnut)|scatter; type is an alias for chart_type.
Short kinds: bar_chart|line_chart|area_chart|pie_chart|donut_chart|scatter_chart.
Set chart_type to bar and line on individual series to overlay them on a shared Y axis.
Other data:
 table{headers,rows:[[..]]}, timeline{items:[{title,subtitle,badge,tone}]},
 list{items:[{title,subtitle,badge,tone,action}]},
 diagram{nodes:[{id,label}],edges:[{from,to}]}, svg{source,alt},
 canvas{width,height,primitives:[{kind:line,x1,y1,x2,y2}|{kind:rect,x,y,width,height}|{kind:circle,x,y,radius}, tone]}
Controls ("bind" names a state key of the matching type):
 slider|number_input{bind,label,min,max,step}, toggle|checkbox{bind,label} (boolean),
 select|radio|segmented_control{bind,label,options:["a",{"value":"b","label":"B"}]} (string),
 checklist{bind,label,options} (array), text_input{bind,placeholder} (string)
Buttons: button{label,action,variant:outline|primary|ghost|danger}"#;

const EXPRESSIONS: &str = r#"Operators: + - * / % ^, == != < <= > >=, && || !, c ? a : b, a[i], [a,b].
"+" concatenates when either side is a string. Names refer to state or computed values.
Functions: if(c,a,b), min, max, sum, avg (arguments or one array), clamp(x,lo,hi),
floor, ceil, round(x,d), sqrt, abs, sin, cos, tan, log(x[,base]), exp,
len, count, range(end) / range(start,end[,step]), map(array, body), filter(array, cond)
(inside the body x is the element and i its index), join(array,sep), str(x),
fixed(x,d), comma(x,d), percent(ratio,d).
Limits: 1024 bytes per expression, arrays up to 1000 items, bounded steps.
Division by zero and non-finite results are errors. There are no loops or custom functions."#;

const ACTIONS: &str = r#"A button or list item sets "action" to a name in "actions", or to an inline object.
"reset" is built in.
 {"type":"reset"}
 {"type":"set_state","values":{"key":literal or {"$expr":".."}}}
 {"type":"toggle","key":"booleanKey"}
 {"type":"copy","text":"Total: {{ total }}"}
 {"type":"draft_prompt","text":".."}   puts text in the composer for the user to edit
 {"type":"submit","text":".."}         proposes a message; the user must confirm sending
Actions run locally without contacting the model. They cannot approve permissions,
run commands, or read files or the conversation."#;

const SVG: &str = r#"svg{source,alt}: a self-contained <svg viewBox="..">, at most 32 KiB and 256 elements.
Allowed: svg g path rect circle ellipse line polyline polygon text tspan defs
linearGradient radialGradient stop marker clipPath.
Removed: script, style elements, foreignObject, image, use, a, animation, filters,
event handlers, and any href or external url(). Only url(#localId) is kept.
DTDs are rejected. Size is capped at 2048x2048.
Colors: use theme tokens so the drawing works in light and dark themes:
$fg $bg $surface $muted $border $accent $on-accent $success $warning $danger.
Text may only use $fg $muted $accent $on-accent $success $warning $danger.
{{ expr }} works inside source. Always provide alt text."#;

pub(crate) const EXAMPLES: [&str; 3] = [
    r#"{"version":1,"title":"Loan calculator",
"state":{"amount":1000000,"rate":3,"years":10},
"computed":{"r":"rate / 100 / 12","n":"years * 12","monthly":"amount * r / (1 - (1 + r) ^ -n)"},
"view":[
 {"kind":"slider","bind":"rate","label":"Rate %","min":1,"max":10,"step":0.5},
 {"kind":"slider","bind":"years","label":"Years","min":1,"max":35},
 {"kind":"metric","label":"Monthly","value":"{{ comma(monthly) }}"},
 {"kind":"button","label":"Copy","action":{"type":"copy","text":"{{ comma(monthly) }}"}},
 {"kind":"button","label":"Reset","action":"reset"}]}"#,
    r#"{"version":1,"state":{"plan":"a"},"view":[
 {"kind":"segmented_control","bind":"plan","label":"Plan","options":["a","b"]},
 {"kind":"grid","columns":2,"children":[
  {"kind":"card","title":"A","children":[{"kind":"badge","text":"cheap","tone":"success"}]},
  {"kind":"card","title":"B","children":[{"kind":"badge","text":"fast","tone":"accent"}]}]},
 {"kind":"text","visible_if":"plan == 'b'","text":"B needs more memory."},
 {"kind":"button","label":"Ask about this plan",
  "action":{"type":"draft_prompt","text":"Tell me more about plan {{ plan }}"}}]}"#,
    r#"{"version":1,"view":{"kind":"svg","alt":"Client calls server","source":
"<svg viewBox='0 0 240 60'><rect x='4' y='10' width='80' height='40' rx='6' fill='$surface' stroke='$border'/><text x='44' y='35' text-anchor='middle'>Client</text><line x1='88' y1='30' x2='150' y2='30' stroke='$accent' stroke-width='2'/><rect x='154' y='10' width='80' height='40' rx='6' fill='$surface' stroke='$border'/><text x='194' y='35' text-anchor='middle'>Server</text></svg>"}}"#,
];

/// Specification text for one category; `None` for an unknown category.
pub fn spec_text(category: &str) -> Option<String> {
    Some(match category {
        "overview" => OVERVIEW.into(),
        "components" => COMPONENTS.into(),
        "expressions" => EXPRESSIONS.into(),
        "actions" => ACTIONS.into(),
        "svg" => SVG.into(),
        "examples" => EXAMPLES
            .map(|e| format!("```same-ui\n{e}\n```"))
            .join("\n\n"),
        _ => return None,
    })
}

struct GenerativeUiToolProvider;

impl NativeToolProvider for GenerativeUiToolProvider {
    fn extension_id(&self) -> &'static str {
        EXTENSION_ID
    }

    fn tool_names(&self) -> &'static [&'static str] {
        &[SPEC_TOOL_NAME]
    }

    fn has_tools(&self, _: &NativeMcpPolicy) -> bool {
        true
    }

    // Live enablement is enforced by the registry and gateway, not here.
    fn list_tools(&self, _: &NativeMcpPolicy, _read_only: bool) -> Vec<Tool> {
        let tool = serde_json::from_value(json!({
            "name": SPEC_TOOL_NAME,
            "description": "[SAME Native] Read the same-ui block specification (read-only).",
            "inputSchema": {
                "type": "object",
                "properties": {"category": {"type": "string", "enum": CATEGORIES}},
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false},
        }));
        vec![tool.expect("valid static MCP Tool schema")]
    }

    fn call_tool_blocking(
        &self,
        _name: &str,
        args: &Map<String, Value>,
        _: &NativeMcpPolicy,
        _read_only: bool,
        _: &Storage,
    ) -> NativeToolOutcome {
        let category = args
            .get("category")
            .and_then(Value::as_str)
            .unwrap_or("overview");
        match spec_text(category) {
            Some(text) => (
                CallToolResult::success(vec![ContentBlock::text(text)]),
                "success",
                None,
            ),
            None => {
                let message = format!("Unknown category; use one of {}", CATEGORIES.join(", "));
                (
                    CallToolResult::error(vec![ContentBlock::text(message.clone())]),
                    "error",
                    Some(message),
                )
            }
        }
    }
}

pub fn register_native_tools(registry: &mut NativeToolRegistry) {
    registry.register(GenerativeUiToolProvider);
}
