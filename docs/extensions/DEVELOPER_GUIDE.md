# SAME Sandboxed Extension Developer Guide

SAME supports two kinds of extensions:

- **Native Extensions (`kind = "native"`)**: Official features compiled directly into SAME (`crates/same-ext-quest`, ID `same.quest`).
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

Run the engine and app regression tests with `cargo test --workspace`.
Run `cargo test -p same-app native_cache_releases_rendered_trees -- --nocapture`
to see timings for headless fence scans, cache churn and slider dispatch. That
test checks object lifetimes through weak references. GUI frame time, raster
memory, scroll position and process RSS require profiling an app session.

A single WSL debug test run measured 3.42 ms for 1,000 fenced messages with
routing disabled and 0.73 ms for 1,000 plain messages with routing enabled.
Rendering and releasing 1, 100 and 1,000 blocks took 0.48, 12.68 and 92.41 ms.
Dispatching 1,000 slider changes and applying their trees took 103.25 ms.
Peak RSS for the whole isolated test process was 18,668 KiB. The two scan
cases use different messages, so their timings cannot isolate toggle overhead.
This test omits window rendering and persistent state writes.

`cargo test -p same-app continuous_inline_updates -- --nocapture` exercises
recalculation and SQLite writes together using a temporary database file.
In one isolated WSL debug run, 1,000 slider writes took 110 µs p50 and
186 µs p95 per update, and 1,000 bound text writes took 119 µs p50 and
199 µs p95 per update. The test reopens the database to verify saved values
and checks that exactly 16 KiB is accepted and 16 KiB plus one byte is rejected
without replacing the previous value. Timing excludes GUI event processing and
drawing.
