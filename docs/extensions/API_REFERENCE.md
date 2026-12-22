# SAME Extension API Reference (`v1.0.0`)

This reference documents the WIT contract, host capabilities, Event Gateway topics, Declarative UI nodes, `same-ext-sdk` Rust API, and `same-ext` CLI.

---

## 1. WIT Interface (`same:extension@1.0.0`)

Defined in [wit/same-extension.wit](../../wit/same-extension.wit).

### Imported Host Interfaces

| Interface | Functions | Required Capability |
|---|---|---|
| `logging` | `log(level, message)` | Always allowed (secrets redacted by host; stored per extension, max 200 entries) |
| `storage` | `get(key)`, `set(key, value)`, `delete(key)`, `list-keys(prefix)`, `usage-bytes()` | `storage = true` |
| `settings` | `get-json(key)`, `set-json(key, value-json)` | `settings = true` |
| `sessions` | `list-sessions(project-id)`, `get-active-context()` | `session_metadata = true` (names/metadata only; no message content) |
| `notifications` | `notify(level, title, body)`, `upsert-inbox-item(item)`, `remove-inbox-item(id)` | `notifications = true` |
| `navigation` | `open-view(view-id)`, `open-settings()` | `ui = true` |

### Exported Guest Functions

- `on-init() -> result<_, string>`
- `on-migrate(from-version: u32, to-version: u32) -> result<_, string>`
- `on-enable() -> result<_, string>`
- `on-disable() -> result<_, string>`
- `on-unload() -> result<_, string>`
- `on-event(topic: string, payload-json: string) -> result<_, string>`
- `render-surface(surface-kind: string, surface-id: string, context-json: string) -> result<string, string>`
- `on-ui-action(surface-kind: string, surface-id: string, action-id: string, payload-json: string) -> result<string, string>`
- `on-command(command-id: string) -> result<_, string>`
- `call-mcp-tool(tool-name: string, args-json: string) -> result<string, string>`

---

## 2. Capability Matrix (`[capabilities]`)

| Key | Type | Initial State | Controls |
|---|---|---|---|
| `ui` | `bool` | Denied until user grants | Views, sidebar, panels, commands, `navigation` |
| `storage` | `bool` | Denied until user grants | Namespaced `extension_kv` read/write/list/usage |
| `events` | `string[]` | Denied until user grants per topic | Subscriptions to Event Gateway topics |
| `mcp_tools` | `bool` | Denied until user grants | Registering & executing `[[contributions.mcp_tools]]` |
| `session_metadata` | `bool` | Denied until user grants | `sessions::list` / `sessions::active_context` |
| `notifications` | `bool` | Denied until user grants | Host toasts & Global Inbox items |
| `settings` | `bool` | Denied until user grants | Reading/writing `extension_settings` |
| `conversation_body` | `bool` | **Forbidden** | Rejected at install/manifest validation |
| `filesystem` | `bool` | **Forbidden** | Rejected at install/manifest validation |
| `network` | `bool` | **Forbidden** | Rejected at install/manifest validation |
| `process_exec` | `bool` | **Forbidden** | Rejected at install/manifest validation |
| `credentials` | `bool` | **Forbidden** | Rejected at install/manifest validation |
| `approval_delegation` | `bool` | **Forbidden** | Rejected at install/manifest validation |

Unknown keys in `[capabilities]` are rejected as validation errors.

---

## 3. Event Gateway Topics (`PublicExtensionEvent`)

Kernel internal events (`MessageDelta`, raw `ToolCallCompleted` inputs/outputs, approvals, auth details) are filtered or sanitized before delivery.

| Topic | JSON Payload Fields (`"type"` + fields) | Notes |
|---|---|---|
| `session.started` | `session_id`, `project_id`, `provider_id`, `timestamp` | |
| `session.finished` | `session_id`, `outcome` (`completed` \| `cancelled` \| `failed`), `stop_reason`, `timestamp` | `stop_reason` secret-redacted |
| `agent.state_changed` | `session_id`, `status`, `timestamp` | |
| `tool.completed` | `session_id`, `tool_name`, `status`, `timestamp` | Raw arguments and tool output are stripped |
| `project.switched` | `project_id`, `timestamp` | Emitted on workspace switch |
| `extension.state_changed` | `extension_id`, `enabled`, `timestamp` | |

Event delivery enforces per-extension token-bucket rate limiting (`capacity = 32`, `refill = 16/sec`).

---

## 4. Declarative UI Schema (`same_ext_api::ui`)

`render-surface` returns JSON serialized `DeclarativeUiTree { version: 1, root: UiNode }`:

- Containers:
  - `vstack { gap, padding, children }`
  - `hstack { gap, padding, align: "start" | "center" | "end" | "between", wrap, children }`
  - `card { title?, subtitle?, children }`
  - `scroll { max_height?, children }`
- Display:
  - `text { text, size: "xs" | "sm" | "base" | "lg", tone, bold }`
  - `badge { text, tone: "default" | "muted" | "accent" | "success" | "warning" | "danger" }`
  - `markdown { text }`
  - `key_value { key, value, tone }`
  - `empty_state { title, description? }`
  - `divider`, `spacer`
- Interactive controls:
  - `button { id, label, action_id, variant: "outline" | "primary" | "ghost" | "danger", disabled }`
  - `text_input { id, state_key, value, placeholder?, submit_action_id? }`
  - `toggle { id, state_key, label, checked, action_id? }`
  - `select { id, state_key, options: [{ label, value }], selected?, action_id? }`
  - `list { id, items: [{ id, title, subtitle?, badge?, tone, action_id?, selected }] }`

`on-ui-action` receives a JSON object mapping every `state_key` for that extension to its current value, and returns `UiActionResponse { tree?, notify?, open_view?, close_view }`.

---

## 5. Rust Guest SDK (`same-ext-sdk`)

Implement [`same_ext_sdk::ExtensionGuest`] and export with `export_extension!(MyExt)`:

- Modules: `same_ext_sdk::{log, storage, settings, sessions, notifications, navigation}`
- Re-exported UI types: `DeclarativeUiTree`, `UiNode`, `UiActionResponse`, `UiButtonVariant`, `UiListItem`, `UiSelectOption`, `UiAlign`, `UiTextSize`, `UiTone`
- Re-exported WIT types: `ActiveContext`, `HostError`, `InboxItemInput`, `LogLevel`, `NotifyLevel`, `SessionMeta`

---

## 6. CLI (`same-ext`)

- `same-ext init <dir> [--id <ext-id>] [--name <title>] [--sdk-path <path>]`
- `same-ext validate <dir-or-archive>`
- `same-ext build [<dir>] [--release]`
- `same-ext pack [<dir>] [-o <output.tar.gz|.zip>]`
- `same-ext install <source> [--data-dir <dir>] [--enable]`

## Chat Inline Extension API

Declare fence routes in `contributions.chat_inline`. Each route supplies an exact
fence language. The host resolves route
conflicts and passes only the matching fence body in `ChatInlineRenderContext`,
along with theme, language, streaming status and block-local state.
`capabilities.conversation_body` stays disabled for inline rendering.

Inline rendering uses the existing `DeclarativeUiTree` v1 and the
`chat_inline` surface. The host sends a UI action with its block context and
typed input. The response can update the block tree or state and request a copy,
draft or host-confirmed submit. Streaming blocks cannot dispatch actions.

The built-in `same.generative-ui` route accepts `same-ui` JSON v1. A block
may contain up to 64 KiB. Declarative trees limit combined nodes and items to
512 and nesting to 32 levels. The extension also bounds expression evaluation
and SVG complexity. SVG input uses a local allowlist and excludes external
resources. Use `generative_ui_spec` for supported node, expression and action
syntax when the built-in extension is enabled.

Chart nodes accept `chart_type` values `bar`, `line`, `area`, `pie`,
`donut`, and `scatter`. Without a type, the renderer uses bars for up to 16 labels
and a line for longer series. Use
`chart_type: "bar"` and `chart_type: "line"` on individual series to draw
them together on a shared Y axis. Explicitly changing the plot type in the
renderer switches the visible series to that plot type. The block-local
state limit is 16 KiB.

SVG corrects low-contrast stroke and gradient-stop paints and fills on
unbordered shapes against the theme background. The `$bg` and `$surface`
fill tokens retain their role as backdrops. For text inside bordered
boxes, pair `$fg` with `$bg` or `$surface`. The `$on-accent` token retains
its contrast against `$accent` in text and strokes. SVG opacity attributes
still affect the composited result.
