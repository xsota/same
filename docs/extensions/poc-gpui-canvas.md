# GPUI Canvas PoC: WASM Batched Draw Commands, Input, Epoch Deadlines & UI Surface Assessment

- **Date**: 2026-12-08
- **Quest**: SAME Extension System (Phase 0 Technical Verification / Task `t3`)
- **Base Branch**: `quest/ext-t2-wasm-poc` (`dea193d`)
- **Environment**: Linux (`x86_64-unknown-linux-gnu`, WSL2 Ubuntu 20.04, WSLg `wayland-0`), `rustc 1.100.0`, `cargo 1.100.0`
- **Pinned Versions**: `gpui-pre =0.3.14`, `gpui-pre-platform =0.3.14` (exact match to root `Cargo.lock`), `wasmtime 51.0.1` (trimmed Component Model + WIT profile from `t2`)
- **PoC Code**: `spikes/gpui-canvas/` (standalone Cargo package with its own `[workspace]`, excluded from root `Cargo.toml`)
  - `spikes/gpui-canvas/wit/canvas.wit` — WIT contract reusing `same:canvas/host@0.1.0` (`log`, `read-kv`, `notify`) + canvas input/tick/stall exports
  - `spikes/gpui-canvas/src/wasm_host.rs` — `wasmtime` Component Model host, pausable 1 ms epoch ticker, fuel + memory caps, self-contained WAT game component
  - `spikes/gpui-canvas/src/draw_cmd.rs` — bounds-checked binary draw-command decoder & GPUI `canvas` painter (`Rect`, `Circle`, `Line`, `Text`)
  - `spikes/gpui-canvas/src/main.rs` — GPUI window, keyboard/mouse forwarding, visibility/activation/panel-hidden throttling, headless verification & CPU benchmark harness

---

## 1. Executive Summary & Recommendation

**Recommendation: Adopt a two-tier native GPUI rendering model for future Sandboxed (WASM) Extensions — Declarative UI Tree (`WASM → gpui-component`) for standard tool/panel UI, plus Batched GPUI `canvas` Draw Commands for 2D graphics/games. Do NOT adopt embedded WebView.**

| Finding | Result |
|---|---|
| **GPUI `canvas` + WASM feasibility** | **PROVEN** — Batched `Rect`/`Circle`/`Line`/`Text` commands produced by a `wasmtime` Component Model guest render smoothly at 60 FPS inside GPUI `canvas(...)` with full keyboard/mouse forwarding. |
| **WASM per-frame overhead** | **`2.64 µs/frame`** headless (1,000-frame batch) and **`15.8 µs/frame`** inside the live 60 FPS GPUI loop (~`0.10%` of CPU, `< 0.1%` of a 16.67 ms frame budget). |
| **Epoch-based per-frame deadline** | **WORKS CLEANLY WITH GPUI** — A pausable 1 ms `EpochTicker` thread + `store.set_epoch_deadline(8)` interrupted a deliberate infinite loop (`stall-frame`) in **`8.49 ms`** (`Trap::Interrupt`) without freezing the GPUI thread, and recovered cleanly via re-instantiation. |
| **Hidden / inactive CPU throttling** | **PROVEN** — Stopping `request_animation_frame()` and parking the epoch ticker dropped process CPU from **`110.80%`** (Active, 60.5 FPS on WSLg software renderer) → **`5.20%`** (Unfocused/Throttled, 2.0 FPS, **-95.3%**) → **`0.00%`** (Hidden, 0.0 FPS, **-100%**). |
| **UI Surface Strategy** | Use **Declarative UI (`WASM → gpui-component`)** as the default for settings/lists/dashboards/forms (native theme, `t(lang, ja, en)`, WCAG AA), and **GPUI `canvas`** for custom 2D drawing/games. Reject **WebView** due to 3-OS runtime bloat, sandboxing risk, and visual/a11y mismatch. |

---

## 2. Architecture & Draw-Command Protocol

### WIT Interface (`spikes/gpui-canvas/wit/canvas.wit`)
The guest component imports the same capability-gated `host` interface from `t2` (`log`, `read-kv`, `notify`) and exports:
- `on-key(key-code: u32, pressed: bool)` — `WASD`/Arrows move the player square; `Space` resets and calls `host.log("player reset")`.
- `on-pointer(kind: u32, x: f32, y: f32)` — Mouse move updates an aiming line from the square to the cursor; click warps the square and drops a target marker.
- `tick(dt-ms: f32, width: f32, height: f32) -> list<u8>` — Advances simulation (player movement + autonomous bouncing orb) and returns a packed binary draw-command buffer.
- `stall-frame()` — Deliberate infinite loop `(loop (br 0))` for live epoch-deadline testing (`E` key or `--headless-verify`).

### Packed Binary Buffer (`list<u8>`) vs Typed WIT `list<draw-cmd>`
In this PoC, `tick` returns a packed little-endian `list<u8>` command stream (`1=Rect`, `2=Circle`, `3=Line`, `4=Text`) decoded with strict bounds checking, finite-float validation, and a `MAX_DRAW_COMMANDS = 4096` cap before painting:
- **Rect** → `window.paint_quad(fill(bounds, color))`
- **Circle** → `window.paint_quad` with `corner_radii = Corners::all(px(radius))` (GPU SDF circle, zero tessellation)
- **Line** → `PathBuilder::stroke(px(width))` + `window.paint_path(path, color)`
- **Text** → `window.text_system().shape_line(...)` + `ShapedLine::paint(...)`

**Design Note**: Returning a single packed `list<u8>` performs **one linear-memory copy per frame** and avoids per-command Canonical ABI variant/string allocations every 16 ms. For a future production Canvas SDK, exposing a typed Rust/TS guest helper library that serializes into a packed `list<u8>` gives developers ergonomic typed APIs while keeping host-boundary cost in the single-digit microseconds.

---

## 3. Functional & Epoch-Deadline Verification

### Headless Verification (`./target/release/poc-gpui-canvas --headless-verify`)
| Check | Measured Result | Status |
|---|---|---|
| Initial `tick()` draw batch | `8 cmds` (`Rect=3, Circle=1, Line=2, Text=2`) in `28 µs` | **PASS** |
| Keyboard input (`Right/D`, 50 ms) | `player_x: 160.0 → 173.0` (`+13.0 px` at `260 px/s`) | **PASS** |
| Pointer click `(500, 300)` | `player_x: 476.0` (centered `48×48`), `10 cmds` (added aiming `Line` + target `Circle`) | **PASS** |
| `Space` reset → capability-gated `host.log` | Captured `["player reset"]` in host log store | **PASS** |
| 1,000-frame `tick()` + decode throughput | `2.64 ms` total (**`2.64 µs/frame`**) | **PASS** |
| Epoch deadline stall (`FRAME_EPOCH_DEADLINE_MS = 8`) | Interrupted via `Trap::Interrupt` in **`8.49 ms`** | **PASS** |
| Post-interrupt recovery (clean re-instantiate) | `8 cmds` in `30 µs` | **PASS** |

### Epoch Interruption Alongside the GPUI Frame Loop
- **Mechanism**: `Config::epoch_interruption(true)` + a dedicated 1 ms `EpochTicker` background thread calling `engine.increment_epoch()`, paired with `store.set_epoch_deadline(8)` before each `tick()` / input call and `FRAME_FUEL_BUDGET = 2_000_000` as a secondary deterministic guard.
- **Verdict**: Works cleanly with GPUI's single-threaded UI loop. A stuck extension cannot freeze the SAME window for more than ~8–10 ms (less than one 60 Hz frame).
- **Critical Production Detail**: An unconditional 1 ms `thread::sleep` ticker would wake the CPU 1,000 times/sec even when all extensions are hidden. In `wasm_host.rs`, `EpochTicker` parks on a `Condvar` whenever the canvas enters `Hidden` mode, reducing idle ticker CPU to **`0.00%`**. In a multi-extension host, a single shared `EpochTicker` should run only while at least one sandboxed extension is actively executing or visible.

---

## 4. CPU Usage Measurements (Active vs Throttled vs Hidden)

### Methodology
- **Binary**: `spikes/gpui-canvas/target/release/poc-gpui-canvas` (release build).
- **Isolation**: Launched with fresh temp directories for `XDG_DATA_HOME` and `XDG_CONFIG_HOME` (`mktemp -d`), never touching production SAME data.
- **Sampling**: Real GPUI window opened under WSLg (`WAYLAND_DISPLAY=wayland-0`). After a `1.0 s` warmup (excluding window creation and shader compilation), the process sampled `/proc/self/stat` (`utime` + `stime` at 100 Hz kernel ticks) over a `10.00 s` steady-state window in each of three lifecycle modes:
  1. **Active**: `window.request_animation_frame()` every frame (~60 Hz vsync), epoch ticker active.
  2. **Throttled (Unfocused)**: No `request_animation_frame()`; `cx.background_executor().timer(500ms)` drives 2 FPS updates; `mouse_move` ignored while unfocused.
  3. **Hidden (Minimized / Panel Hidden)**: No animation frames, no timer, `EpochTicker` parked on `Condvar`, `0` WASM ticks.

### Results (10.00 s Steady-State Window)

| Lifecycle Mode | Renders | WASM Ticks | Effective FPS | Avg WASM `tick()` | User CPU (`ms`) | Sys CPU (`ms`) | Total Process CPU% | Delta vs Active |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| **Active (60fps vsync)** | `605` | `605` | `60.5` | `15.8 µs` | `8480` | `2600` | **`110.80%`** | baseline |
| **Throttled (unfocused, 2fps)** | `20` | `20` | `2.0` | `18.5 µs` | `380` | `140` | **`5.20%`** | **`-95.3%`** |
| **Hidden (paused, 0fps)** | `0` | `0` | `0.0` | `0.0 µs` | `0` | `0` | **`0.00%`** | **`-100.0%`** |

### Environment Caveats & Practical Lessons
1. **WSLg Software Rendering Caveat**: In this WSL2 environment, Mesa logged `MESA: error: ZINK: failed to choose pdev` and fell back to CPU software rendering (`llvmpipe`). That software rasterizer accounts for >99% of the `110.80%` Active CPU (multi-threaded rasterization across cores). By contrast, WASM execution itself consumed only `605 × 15.8 µs = 9.56 ms` over 10 seconds (**`0.10%` CPU**). On native GPU-accelerated Windows/macOS/Linux hardware, Active CPU will be much lower, while the drop to **`0.00%` when Hidden** holds identically.
2. **Unfocused Hover Pitfall**: An initial benchmark run revealed that calling `cx.notify()` inside `on_mouse_move` while in `Throttled` mode allowed cursor movement over an unfocused window to trigger 37.9 FPS redraws. Gating `on_mouse_move` to `LoopMode::Active` restored strict 2.0 FPS (`5.20%` CPU).
3. **GPUI Visibility Signals (`gpui-pre 0.3.14`)**: Verified in `gpui-pre` / `gpui-pre-linux` sources:
   - `cx.observe_window_visibility` tracks OS occlusion/suspension (Wayland `xdg_toplevel::State::Suspended`, X11 `is_mapped && !FULLY_OBSCURED`).
   - `cx.observe_window_activation` tracks window focus/unfocus.
   - Because OS visibility semantics vary by compositor (and a user may switch tabs inside SAME while the window stays visible), SAME's Extension Host should combine **all three signals**: `window_visible && !panel_hidden` (pause to 0 FPS when false) and `window_active` (throttle when false).

---

## 5. Cross-OS Buildability

| Target | Status | Notes |
|---|---|---|
| **Linux (`x86_64-unknown-linux-gnu`)** | **PASS** | Release build (`2.77 s` incremental), `--headless-verify`, and live WSLg GUI CPU benchmarks all succeeded. |
| **Windows (`x86_64-pc-windows-msvc`)** | **Partial (Cross-check blocked by host tool)** | Running `cargo check --target x86_64-pc-windows-msvc` from Linux failed only inside `gpui-pre v0.3.14/build.rs` (`NotAttempted("llvm-rc")` for `resources/windows/gpui.rc`). `wasmtime 51.0.1` already passed Windows cross-check in `t2`, and `gpui-pre 0.3.14` builds natively on Windows in SAME's 3-OS CI. |
| **macOS (`aarch64` / `x86_64-apple-darwin`)** | **Unverified locally** | Requires native macOS CI runner; GUI real-hardware verification is performed by the user. |

---

## 6. Feasibility Assessment: Declarative UI vs GPUI Canvas vs WebView

| Axis | Declarative UI (`WASM → gpui-component`) | GPUI `canvas` (Batched Draw Commands) | Embedded WebView (`wry` / WebView2 / WebKitGTK) |
|---|---|---|---|
| **Best Use Cases** | Dashboards, lists, forms, inspectors, settings, tool panels, Quest-like workflows | 2D games, charts, node graphs, custom visualizations, pixel/vector canvases | Rich legacy web apps, arbitrary HTML/CSS/JS ecosystems |
| **Theme / i18n / WCAG AA** | **Native** — inherits SAME's `gpui-component` theme, fonts, focus rings, keyboard nav, and contrast automatically | **Manual** — extension draws its own colors/text; host must pass theme palette tokens & DPI scale | **Fragmented** — separate CSS/DOM styling, focus traps between GPUI and WebView, inconsistent font rendering |
| **Security & Sandboxing** | **Strong** — pure data tree over WIT; host validates every node/prop and controls all actions (Human in Control) | **Strong** — pure command buffer over WIT; host validates bounds/caps; no ambient OS/network access | **Complex** — full browser engine surface (JS, DOM, CSP, local file/network isolation, IPC bridge hardening) |
| **Binary Size & 3-OS Deps** | **Zero new runtime deps** (reuses `gpui-component` + `wasmtime`) | **Zero new runtime deps** (reuses `gpui` + `wasmtime`) | **Heavy OS-specific deps** (WebKitGTK on Linux distros, WebView2 runtime on Windows, WKWebView on macOS) |
| **Performance & Idle Cost** | **Excellent** — event-driven (0 FPS when idle), native GPUI layout & GPU rendering | **Excellent** — `~16 µs/frame` WASM cost, `0.00%` CPU when hidden/paused | **Heavy** — separate browser process per/shared webview, higher RAM (50–150+ MB), harder to freeze cleanly |
| **Implementation Effort** | **Moderate** — define a compact versioned WIT UI-node schema (~15–20 primitives: stack, text, button, input, list, badge, card) + action IDs | **Low–Moderate** — compact binary command buffer (`Rect`/`Circle`/`Line`/`Text`, later `Image`/`Clip`) + input events | **High** — native window parenting/z-order bugs inside GPUI across Wayland/X11/Win32/AppKit |

### Concrete Recommendation for SAME
1. **Default UI Surface — Declarative UI Tree (`WASM → gpui-component`)**:
   - Most community extensions for an AI workspace (prompt libraries, metrics panels, git/issue helpers, custom views) need native-feeling controls, not raw pixels.
   - A small, versioned WIT declarative tree (layout containers, text, button, input, select, badge, list, markdown) rendered through `gpui-component` guarantees theme consistency, keyboard accessibility, and **0% idle CPU** (re-renders only on state/action events).
2. **Specialized 2D Surface — GPUI `canvas` (Batched Draw Commands)**:
   - Expose the batched draw-command canvas validated by this PoC for extensions that declare a `canvas` capability (games, graphs, diagrams).
   - Enforce: per-frame epoch deadline (`8 ms`), fuel cap, `MAX_DRAW_COMMANDS` cap, and mandatory lifecycle gating (60 FPS active → 2 FPS unfocused → 0 FPS hidden with parked epoch ticker).
3. **Reject Embedded WebView**:
   - Embedding WebView inside a GPUI desktop app introduces severe cross-OS window-embedding friction (especially Wayland/Linux WebKitGTK), expands the security surface, conflicts with SAME's local-first lightweight philosophy, and duplicates UI chrome.

---

## 7. How to Re-run the PoC

```bash
# 1. Headless WASM + draw-command + epoch-deadline verification (no GUI required)
cd spikes/gpui-canvas && cargo run --release -- --headless-verify

# 2. Interactive GUI demo (use isolated XDG dirs)
TMP_XDG=$(mktemp -d)
XDG_DATA_HOME="$TMP_XDG/data" XDG_CONFIG_HOME="$TMP_XDG/config" \
  cargo run --release
# Controls: WASD/Arrows = move square, Click = warp, Space = reset (host.log),
#           H = toggle panel hidden (0 FPS), E = trigger epoch stall test, Q/Esc = quit

# 3. Reproducible 10s CPU benchmarks (Active / Throttled / Hidden)
XDG_DATA_HOME="$TMP_XDG/data" XDG_CONFIG_HOME="$TMP_XDG/config" \
  ./target/release/poc-gpui-canvas --benchmark-mode active --duration 10
XDG_DATA_HOME="$TMP_XDG/data" XDG_CONFIG_HOME="$TMP_XDG/config" \
  ./target/release/poc-gpui-canvas --benchmark-mode throttled --duration 10
XDG_DATA_HOME="$TMP_XDG/data" XDG_CONFIG_HOME="$TMP_XDG/config" \
  ./target/release/poc-gpui-canvas --benchmark-mode hidden --duration 10
```
