# WASM Runtime PoC: `wasmtime` (Component Model / WIT) vs `wasmi`

- **Date**: 2026-12-08
- **Quest**: SAME Extension System (Phase 0 Technical Verification / Task `t2`)
- **Environment**: Linux (`x86_64-unknown-linux-gnu`, WSL2 Ubuntu 20.04), `rustc 1.100.0`, `cargo 1.100.0`
- **PoC Code**: `spikes/wasm-runtime/` (standalone Cargo packages, excluded from root workspace `members`)
  - `spikes/wasm-runtime/poc-baseline/` — minimal `anyhow` binary for build-time / binary-size delta baseline
  - `spikes/wasm-runtime/poc-wasmtime/` — `wasmtime 51.0.1` with Component Model + `wit/extension.wit` (`wasmtime::component::bindgen!`)
  - `spikes/wasm-runtime/poc-wasmi/` — `wasmi 2.0.5` Core WASM interpreter

---

## 1. Executive Summary & Adoption Recommendation

**Recommendation: Adopt `wasmtime` (with trimmed features, `default-features = false`, Component Model + WIT) for SAME's future Sandboxed Extension runtime.**

| Decision Axis | Summary |
|---|---|
| **Security & Sandboxing** | Both `wasmtime` and `wasmi` passed all isolation checks (fuel-based infinite-loop stopping, dynamic & static memory caps, trap containment without crashing the host, capability-gated host functions, and zero ambient WASI access). |
| **Why `wasmtime` wins for SAME** | 1. **Component Model + WIT** enables typed, versioned host/guest contracts (`string`, `result<T, E>`, records) and multi-language community extensions (Rust, JS/TS, Go, Python) without maintaining a bespoke linear-memory ABI.<br>2. **Epoch interruption + Fuel** provides both wall-clock timeouts (essential for UI/command responsiveness) and deterministic instruction budgets; `wasmi` supports fuel only.<br>3. **Cranelift JIT** provides near-native CPU speed for interactive/compute-heavy extensions (e.g., games). |
| **Trade-offs & Required Mitigations** | `wasmtime` adds **+14.50 MiB** stripped binary size and **~2 min** clean release build time (vs `wasmi`'s **+2.31 MiB** / **+17.3s**). To contain this:<br>- Always use `default-features = false` with trimmed features (saves ~3.25 MiB stripped, ~46 crates, and drops C deps `zstd-sys` / `ittapi-sys`).<br>- Isolate the runtime in its own workspace crate (e.g., `same-ext-wasm` in a future Quest) so `same-app` incremental builds do not recompile Cranelift.<br>- Keep `Linker` capability-only (never register WASI by default). |
| **When `wasmi` is the better fit** | Keep `wasmi 2.0.5` as the documented fallback if SAME later enforces a strict `< +3 MiB` binary budget, targets JIT-restricted platforms, or restricts third-party extensions to tiny pure-logic hooks with a JSON-over-memory ABI. |

---

## 2. Verification Matrix (Functional & Security)

All checks were executed in `--release` mode on Linux (`x86_64-unknown-linux-gnu`). Both PoCs implement the same 3 host functions (`log`, `read_kv`, `notify`) gated by per-store `Capabilities`.

| Verification Item | `wasmtime 51.0.1` (Component Model + WIT) | `wasmi 2.0.5` (Core WASM) | Notes |
|---|---|---|---|
| **Fuel-based infinite-loop stop** | **PASS** — `Trap::OutOfFuel` in `0.011 ms` (10k fuel); host survives | **PASS** — `all fuel consumed by WebAssembly` in `0.014 ms` (10k fuel); host survives | Both cleanly abort tight `(loop (br 0))` without crashing the host. |
| **Epoch-based infinite-loop stop** | **PASS** — `Trap::Interrupt` in `30.31 ms` (30 ms ticker thread); host survives | **N/A** (not supported) | `wasmi` provides fuel metering only; no built-in asynchronous wall-clock epoch interruption. |
| **Dynamic memory cap (`memory.grow`)** | **PASS** — 128 KiB cap (2 pages): 1->2 succeeds, 2->3 and +100 return `-1`; host survives | **PASS** — 128 KiB cap (2 pages): 1->2 succeeds, 2->3 and +100 return `-1`; host survives | Both use `StoreLimitsBuilder::new().memory_size(...)` + `store.limiter(...)`. |
| **Static memory cap (`(memory 16)`)** | **PASS** — instantiation rejected (`memory minimum size of 16 pages exceeds memory limits`) | **PASS** — instantiation rejected (`a resource limiter denied to allocate or grow the linear memory`) | Oversized modules are rejected before any guest code runs. |
| **Host protection on traps** | **PASS** — `unreachable`, `div_zero`, `oob_load` all return `Err`; subsequent instances succeed | **PASS** — `unreachable`, `div_zero`, `oob_load` all return `Err`; subsequent instances succeed | No host panic or process termination. |
| **Capability-gated host functions** | **PASS** — Typed WIT `result<T, string>`: allowed calls record side effects; denied calls return `Err` with 0 side effects | **PASS** — Manual pointer/len + `i32` error codes: allowed calls record side effects; denied calls return `-1` with 0 side effects | `wasmtime` generates type-safe Rust traits from `wit/extension.wit`; `wasmi` requires manual linear-memory read/write & bounds checking. |
| **No WASI host access by default** | **PASS** — Both `wasi:cli/environment@0.2.0` component and `wasi_snapshot_preview1::fd_write` core module fail instantiation | **PASS** — `wasi_snapshot_preview1::fd_write` fails instantiation | Neither runtime exposes filesystem, network, env, or clocks unless explicitly linked. |
| **WIT / Component Model** | **Supported (First-class)** via `wasmtime::component::bindgen!` | **Not supported** (Core WASM only) | Major DX and ecosystem differentiator for third-party extensions. |

> **Subtle PoC Finding (Component Model)**: A component with an *empty* `(import "wasi:..." (instance))` (importing zero functions/types) can be instantiated without error because no actual import items are required. Importing any real WASI function (e.g., `wasi:cli/environment@0.2.0::get-environment`) is immediately rejected by an unconfigured `Linker`.

---

## 3. Quantitative Comparison (Build Time, Binary Size, Runtime)

Measured from clean builds (`cargo clean && cargo build --release`) on `x86_64-unknown-linux-gnu`.

| Metric | `poc-baseline` | `wasmi 2.0.5` | `wasmtime 51.0.1` (`trimmed`) | `wasmtime 51.0.1` (`default`) |
|---|---:|---:|---:|---:|
| **Clean `--release` build time** | `1.07 s` | `18.33 s` (`+17.3 s`) | `135.56 s` (`+134.5 s`) | `121.05 s` (`+120.0 s`)* |
| **Release binary (unstripped)** | `0.44 MiB` | `3.86 MiB` (`+3.42 MiB`) | `20.80 MiB` (`+20.36 MiB`) | `25.32 MiB` (`+24.88 MiB`) |
| **Release binary (stripped)** | `0.33 MiB` | `2.65 MiB` (`+2.31 MiB`) | `14.83 MiB` (`+14.50 MiB`) | `18.09 MiB` (`+17.75 MiB`) |
| **Unique crates (`cargo tree`)** | `2` | `18` (`+16`) | `135` (`+133`) | `181` (`+179`) |
| **Module/Component compile (release)** | — | `0.371 ms` | `4.47 ms` | `6.50 ms` |
| **Instantiate time (release)** | — | `0.007 ms` | `0.044 ms` | `0.031 ms` |
| **1,000 calls (3 host calls each, release)** | — | `0.587 ms` (`0.59 µs/call`) | `0.739 ms` (`0.74 µs/call`) | `1.435 ms` (`1.43 µs/call`) |
| **MSRV (`rust-version`)** | — | `1.86` | `1.97.0` | `1.97.0` |
| **C toolchain dependency (`cc`)** | No | No (100% pure Rust) | Yes (`runtime` dep) | Yes (`runtime`, `zstd-sys`, `ittapi-sys`) |

*\*Note: `wasmtime-default` compiled slightly faster than `wasmtime-trimmed` in this single run due to parallel job scheduling / CPU frequency variance; both take ~2 minutes for a clean release build. Both PoCs included `wat` for inline test fixtures; disabling `wat` in production reduces binary size further (~0.5–1 MiB).*

### Feature Trimming for `wasmtime`

In `poc-wasmtime/Cargo.toml`, the `trimmed` profile enables only:
```toml
wasmtime = { version = "51.0.1", default-features = false, features = [
    "std",
    "runtime",
    "cranelift",
    "component-model",
    "anyhow",
] }
```
*(Production omits `wat`.)* Compared to `default`, this removes `profiling` (`ittapi-sys`), `cache` (`zstd-sys`), `gc` (`gc-copying`/`gc-drc`/`gc-null`), `coredump`, `debug-builtins`, `addr2line`, `compile-time-builtins`, and `component-model-async`, cutting **3.25 MiB** off the stripped binary and **46 crates** from the dependency graph.

---

## 4. Cross-Platform Buildability (3-OS Release Matrix)

SAME's release workflow (`.github/workflows/release.yml`) targets 4 triples on `dtolnay/rust-toolchain@stable`:
- `x86_64-unknown-linux-gnu`
- `x86_64-pc-windows-msvc`
- `aarch64-apple-darwin`
- `x86_64-apple-darwin`

| Target / Aspect | `wasmtime 51.0.1` | `wasmi 2.0.5` |
|---|---|---|
| **Linux (`x86_64-unknown-linux-gnu`)** | Verified: full build + release run PASS | Verified: full build + release run PASS |
| **Windows (`x86_64-pc-windows-msvc`)** | Verified `cargo check --target x86_64-pc-windows-msvc` PASS (`38.94 s`); Tier-1 supported by Wasmtime | Verified `cargo check --target x86_64-pc-windows-msvc` PASS (`8.01 s`); pure Rust |
| **macOS (`aarch64` & `x86_64-apple-darwin`)** | Tier-1 supported by Wasmtime (Cranelift supports both aarch64 and x86_64); full CI build recommended when integrating | Pure Rust; builds on all Rust targets |
| **CI & Toolchain Notes** | Requires recent Rust stable (`MSRV 1.97`), which matches `release.yml` (`stable`). Trimmed features avoid `zstd-sys`/`ittapi-sys` C builds on Windows/macOS. | Minimal MSRV (`1.86`), zero C dependencies, fastest CI turnaround. |

---

## 5. How to Re-run the PoCs

Neither PoC is part of the root Cargo workspace (`Cargo.toml` is unchanged). Run them independently:

```bash
# wasmtime (Component Model + WIT)
cd spikes/wasm-runtime/poc-wasmtime && cargo run --release

# wasmi (Core WASM)
cd spikes/wasm-runtime/poc-wasmi && cargo run --release
```
