# SAME Sandboxed Extension Developer Guide

SAME supports two kinds of extensions:

- **Native Extensions (`kind = "native"`)**: Official features compiled directly into SAME (`crates/same-ext-quest` / `same.quest`, `crates/same-ext-generative-ui` / `same.generative-ui`).
- **Sandboxed Extensions (`kind = "wasm"`)**: Community and third-party extensions compiled to WebAssembly Component Model (`.wasm`) binaries, executed in an isolated **Wasmtime** sandbox via the `same:extension@1.0.0` WIT contract (`wit/same-extension.wit`).

Third-party developers do **not** need to fork SAME or rebuild the SAME desktop binary. Users can install your `.wasm` package at runtime via **Settings → Extensions** or the `same-ext` CLI.

---

## 1. Security & Sandbox Guarantees

Sandboxed extensions operate on a **Fail-Closed Capability Model** and **zero-WASI** execution:

- **No WASI Imports**: Components must not import `wasi:*` interfaces. SAME enforces this both at install time and during runtime linking.
- **Explicit Capabilities**: Extensions declare requested permissions under `[capabilities]` in `extension.toml` (`ui`, `storage`, `events`, `mcp_tools`, `session_metadata`, `notifications`, `settings`). All requested capabilities start **denied (`granted = false`)** until explicitly approved by the user.
- **Always-Forbidden Capabilities**: `conversation_body`, `filesystem`, `network`, `process_exec`, `credentials`, and `approval_delegation` cannot be requested (`= true` rejects the package at install time).
- **Reserved Namespace**: `same.*` IDs are strictly reserved for official bundled extensions (`official = true`) and are rejected for third-party packages.
- **Resource & Fault Isolation**:
  - Dedicated background worker thread per enabled extension (never runs on the GPUI UI thread).
  - Fuel metering + pausable `EpochTicker` timeout cancellation (`runtime.timeout_ms`, capped at `2000 ms`; `runtime.fuel_limit`, capped at `20_000_000`).
  - Linear memory limit via Wasmtime `StoreLimits` (`runtime.memory_limit_mb`, capped at `128 MiB`).
  - Host response payload cap (`256 KiB`) and namespaced KV quota (`runtime.storage_quota_kb`, capped at `16_384 KiB`).
  - Traps, panics, or infinite loops mark only the offending extension as **Faulted** (`ExtensionRuntimeStatus::Faulted`), leaving the SAME Kernel and all other extensions running normally. Users can restart a Faulted extension manually in **Settings → Extensions**.

---

## 2. Quick Start

### Prerequisites

1. Rust toolchain (`rustup`) with the `wasm32-unknown-unknown` target:
   ```bash
   rustup target add wasm32-unknown-unknown
   ```
2. The `same-ext` CLI built from this repository (or installed on `PATH`):
   ```bash
   cargo build -p same-ext-cli --release
   ```

### Scaffold a New Extension

```bash
cargo run -p same-ext-cli -- init ./my-extension \
  --id com.example.my-extension \
  --name "My Extension" \
  --sdk-path /path/to/same/crates/same-ext-sdk
```

This creates:

```text
my-extension/
├── Cargo.toml
├── extension.toml
├── src/
│   └── lib.rs
├── assets/
├── README.md
└── LICENSE
```

### Build, Validate, and Package

```bash
# 1. Compile to wasm32-unknown-unknown and encode Component Model binary (extension.wasm)
cargo run -p same-ext-cli -- build ./my-extension --release

# 2. Validate manifest schema, WIT exports, and zero-WASI constraint
cargo run -p same-ext-cli -- validate ./my-extension

# 3. Create a distributable .tar.gz or .zip + .sha256 checksum
cargo run -p same-ext-cli -- pack ./my-extension -o ./my-extension-0.1.0.tar.gz
cargo run -p same-ext-cli -- pack ./my-extension -o ./my-extension-0.1.0.zip
```

---

## 3. Package & Manifest (`extension.toml`)

Minimum required fields in `extension.toml`:

```toml
id = "com.example.my-extension" # 2-4 lowercase dot-separated segments, cannot start with `same.`
version = "0.1.0"
kind = "wasm"
official = false
license = "MIT"

[name]
ja = "マイ拡張"
en = "My Extension"

[description]
ja = "日本語の説明"
en = "English description"

[author]
name = "Your Name"

[compatibility]
same_version = ">=0.20.0"
extension_api = "^1.0.0"

[runtime]
entrypoint = "extension.wasm"
memory_limit_mb = 32
timeout_ms = 500
fuel_limit = 5000000
storage_quota_kb = 4096

[capabilities]
ui = true
storage = true
events = ["session.started", "session.finished"]
mcp_tools = false
session_metadata = true
notifications = true
settings = true
```

---

## 4. Declarative UI Model

Because SAME does not embed a WebView, sandboxed extensions return a JSON-serialized `DeclarativeUiTree` (`same_ext_sdk::DeclarativeUiTree` / `same_ext_api::DeclarativeUiTree`) rendered natively by SAME using GPUI and the active theme, fonts, and language.

Supported surfaces (declared under `[contributions]` in `extension.toml`):

| Surface | TOML Table | `surface_kind` passed to guest |
|---|---|---|
| Main View | `[[contributions.views]]` | `"view"` |
| Left Sidebar Section | `[[contributions.sidebar]]` | `"sidebar"` |
| Right Panel Tab | `[[contributions.panels]]` | `"panel"` |
| Chat Inline Block | `[[contributions.chat_inline]]` | `"chat_inline"` |
| Settings Schema | `[[contributions.settings]]` | Host-rendered in Settings → Extensions |
| Command Palette | `[[contributions.commands]]` | Dispatched via `on_command(id)` |
| Global Inbox & Toasts | `notifications = true` capability | `notifications::notify` / `upsert_inbox_item` |

Available `UiNode` primitives: `VStack`, `HStack`, `Card`, `Scroll`, `Text`, `Badge`, `Markdown`, `KeyValue`, `EmptyState`, `Divider`, `Spacer`, `Button`, `TextInput`, `Toggle`, `Select`, `List`.

---

## 5. Distribution & Installation

### Local Installation
- **GUI**: Open **Settings → Extensions**, click **Choose Folder / Archive…**, or paste a local directory / archive path and click **Install**.
- **CLI**:
  ```bash
  cargo run -p same-ext-cli -- install ./my-extension-0.1.0.tar.gz --enable
  ```

### GitHub Releases & HTTPS Distribution
Users can install directly from an HTTPS release URL or GitHub Release shorthand:

- `https://github.com/<owner>/<repo>/releases/download/<tag>/<asset>.tar.gz` (or `.zip`)
- `github:<owner>/<repo>` (resolves latest GitHub Release `.tar.gz`/`.zip` asset)
- `github:<owner>/<repo>@<tag>` (resolves tagged GitHub Release asset)

When distributing via GitHub Releases, upload the `.tar.gz` / `.zip` generated by `same-ext pack` along with its `.sha256` file.

### Updates & Rollback
- Updating an extension stages and validates the new version, preserves existing namespaced KV data, backs up the previous package + KV snapshot, and calls `on_migrate(old_major, new_major)`.
- If package validation or `on_migrate` fails, SAME automatically restores the previous package directory, manifest version, and KV snapshot.
- If a new version requests additional capabilities, user re-approval is required before re-enabling.

---

## 6. Included Sample Extensions

- [Quick Notes](../../examples/quick-notes/README.md) (`community.quick-notes`): Persistent pinned notes with Main View, Sidebar section, Settings schema, Command Palette commands, and MCP tools (`quick_notes_list`, `quick_notes_add`).
- [Session Insights](../../examples/session-insights/README.md) (`community.session-insights`): Tracks session lifecycle & tool metrics via the Event Gateway, reads sanitized session metadata, renders a Right Panel tab & Dashboard Main View, and posts failure alerts to the Global Inbox.

## Testing chat inline extensions

For the built-in extension, start with a minimal assistant message.

````markdown
```same-ui
{"version":1,"view":{"kind":"text","text":"Hello"}}
```
````

Follow it with an oversized block and another valid block to check local error
handling. Try a simulator with a bound slider and a draft or submit button.
Verify that the updated value stays in the block, the draft appears in the
composer and the submit proposal opens host confirmation. Switch sessions and
disable and re-enable the extension from Settings. Disabled fences appear as
ordinary code.

Run the engine, app, and WASM sample regression tests with
`cargo test --workspace --offline`. The headless suite covers all nine
scenario definitions through engine output, state updates, and native GPUI
element construction. The headless renderer test uses the text input's
read-only fallback because editable input state is attached to a window.
Separate tests exercise SVG sanitization, diagram layout and chart geometry.

Run the cache benchmark in a dedicated Linux or WSL test process:

```sh
SAME_INLINE_RSS_CHECK=1 cargo test -p same-app --offline native_cache_releases_rendered_trees -- --nocapture
```

A WSL debug run measured 2.57 ms for 1,000 fenced messages with routing
disabled and 0.57 ms for 1,000 plain messages with routing enabled.
The inputs differ, so these timings cannot isolate toggle overhead.
Rendering and releasing 1, 100 and 1,000 blocks took 0.42, 4.39 and 48.51 ms.
Dispatching 1,000 slider changes and applying their trees took 49.99 ms.

The benchmark exercises the host's shared cache release path with changing
session keys and with a stable key across extension resets. Weak references
verify release on every iteration. Samples after reset 1, 26, 51, 76 and 101
were:

| Host reset workload | VmRSS samples (KiB) |
| --- | --- |
| Session keys changed | 20,700 → 21,084 → 21,084 → 21,084 → 21,084 |
| Extension toggles simulated | 21,328 → 21,328 → 21,328 → 21,328 → 21,328 |

Peak RSS (VmHWM) was 21,328 KiB. The isolated test checks that the spread
after the first sample stays within 512 KiB. Desktop scroll position, frame
time, raster memory and input latency still require windowed profiling.

`cargo test -p same-app --offline continuous_inline_updates -- --nocapture`
exercises recalculation and writes to a temporary SQLite database. In an
isolated WSL debug run, 1,000 slider writes took 111 µs p50 and 184 µs p95 per
update. Another 1,000 bound text writes took 108 µs p50 and 160 µs p95.
The test reopens the database to verify saved values and checks that exactly
16 KiB is accepted and 16 KiB plus one byte is rejected while preserving the
previous value. Timings exclude GUI event processing and drawing.
