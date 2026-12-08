use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use wasmtime::component::{Component, Linker as ComponentLinker, ResourceTable};
use wasmtime::{
    Config, Engine, Linker as CoreLinker, Module, Store, StoreLimits, StoreLimitsBuilder, Trap,
};

wasmtime::component::bindgen!({
    path: "wit/extension.wit",
    world: "extension",
});

#[derive(Debug, Default, Clone)]
struct Capabilities {
    allow_log: bool,
    allow_read_kv: bool,
    allow_notify: bool,
}

struct HostState {
    caps: Capabilities,
    logs: Vec<String>,
    notifications: Vec<String>,
    kv: HashMap<String, String>,
    limits: StoreLimits,
    _table: ResourceTable,
}

impl HostState {
    fn new(caps: Capabilities, memory_limit_bytes: usize) -> Self {
        let mut kv = HashMap::new();
        kv.insert("theme".to_string(), "dark".to_string());
        Self {
            caps,
            logs: Vec::new(),
            notifications: Vec::new(),
            kv,
            limits: StoreLimitsBuilder::new()
                .memory_size(memory_limit_bytes)
                .instances(10)
                .tables(10)
                .build(),
            _table: ResourceTable::new(),
        }
    }
}

impl same::extension::host::Host for HostState {
    fn log(&mut self, msg: String) -> std::result::Result<(), String> {
        if !self.caps.allow_log {
            return Err("capability denied: host.log".to_string());
        }
        self.logs.push(msg);
        Ok(())
    }

    fn read_kv(&mut self, key: String) -> std::result::Result<String, String> {
        if !self.caps.allow_read_kv {
            return Err("capability denied: host.read-kv".to_string());
        }
        self.kv
            .get(&key)
            .cloned()
            .ok_or_else(|| format!("key not found: {key}"))
    }

    fn notify(&mut self, title: String) -> std::result::Result<(), String> {
        if !self.caps.allow_notify {
            return Err("capability denied: host.notify".to_string());
        }
        self.notifications.push(title);
        Ok(())
    }
}

/// A self-contained WebAssembly Component (WAT component syntax) implementing `same:extension@0.1.0/extension`.
const COMPONENT_WAT: &str = r#"
(component
  (import "same:extension/host@0.1.0"
    (instance $host
      (export "log" (func (param "msg" string) (result (result (error string)))))
      (export "read-kv" (func (param "key" string) (result (result string (error string)))))
      (export "notify" (func (param "title" string) (result (result (error string)))))
    )
  )

  (core module $mem_mod
    (memory (export "mem") 1)
    (global $bump (mut i32) (i32.const 2048))

    ;; Static strings in linear memory:
    ;; 0..20: "hello from component" (len 20)
    (data (i32.const 0) "hello from component")
    ;; 32..37: "theme" (len 5)
    (data (i32.const 32) "theme")
    ;; 64..75: "alert-title" (len 11)
    (data (i32.const 64) "alert-title")
    ;; 96..106: "log-denied" (len 10)
    (data (i32.const 96) "log-denied")
    ;; 128..141: "notify-denied" (len 13)
    (data (i32.const 128) "notify-denied")
    ;; 160..171: "demo-success" (len 12)
    (data (i32.const 160) "demo-success")

    (func (export "realloc") (param i32 i32 i32 i32) (result i32)
      (local $ptr i32)
      (local.set $ptr (global.get $bump))
      (global.set $bump (i32.add (local.get $ptr) (local.get 3)))
      (local.get $ptr)
    )
  )
  (core instance $mem_inst (instantiate $mem_mod))
  (alias core export $mem_inst "mem" (core memory $mem))
  (alias core export $mem_inst "realloc" (core func $realloc))

  (alias export $host "log" (func $host_log))
  (alias export $host "read-kv" (func $host_read_kv))
  (alias export $host "notify" (func $host_notify))

  (core func $core_log (canon lower (func $host_log) (memory $mem) (realloc $realloc)))
  (core func $core_read_kv (canon lower (func $host_read_kv) (memory $mem) (realloc $realloc)))
  (core func $core_notify (canon lower (func $host_notify) (memory $mem) (realloc $realloc)))

  (core module $guest
    (import "env" "mem" (memory 1))
    (import "env" "log" (func $log (param i32 i32 i32)))
    (import "env" "read_kv" (func $read_kv (param i32 i32 i32)))
    (import "env" "notify" (func $notify (param i32 i32 i32)))

    ;; run-demo returns result<string, string> via retptr at 512
    ;; Ret area layout for result<string, string>: [tag: i32 (0=ok, 1=err), ptr: i32, len: i32]
    (func (export "run-demo") (result i32)
      ;; 1) Call host::log("hello from component"), retptr = 256
      (call $log (i32.const 0) (i32.const 20) (i32.const 256))
      ;; If log returned Err (tag == 1), return Err("log-denied")
      (if (i32.eq (i32.load (i32.const 256)) (i32.const 1))
        (then
          (i32.store (i32.const 512) (i32.const 1))
          (i32.store (i32.const 516) (i32.const 96))
          (i32.store (i32.const 520) (i32.const 10))
          (return (i32.const 512))
        )
      )

      ;; 2) Call host::read-kv("theme"), retptr = 300
      (call $read_kv (i32.const 32) (i32.const 5) (i32.const 300))
      ;; If read-kv returned Err, propagate its error string
      (if (i32.eq (i32.load (i32.const 300)) (i32.const 1))
        (then
          (return (i32.const 300))
        )
      )

      ;; 3) Call host::notify("alert-title"), retptr = 340
      (call $notify (i32.const 64) (i32.const 11) (i32.const 340))
      ;; If notify returned Err, return Err("notify-denied")
      (if (i32.eq (i32.load (i32.const 340)) (i32.const 1))
        (then
          (i32.store (i32.const 512) (i32.const 1))
          (i32.store (i32.const 516) (i32.const 128))
          (i32.store (i32.const 520) (i32.const 13))
          (return (i32.const 512))
        )
      )

      ;; Otherwise return Ok(kv_value) from 300
      (i32.const 300)
    )

    (func (export "infinite-loop")
      (loop $l
        (br $l)
      )
    )

    (func (export "oom-grow") (param $pages i32) (result i32)
      (memory.grow (local.get $pages))
    )

    (func (export "trap-unreachable")
      (unreachable)
    )
  )

  (core instance $guest_inst
    (instantiate $guest
      (with "env" (instance
        (export "mem" (memory $mem))
        (export "log" (func $core_log))
        (export "read_kv" (func $core_read_kv))
        (export "notify" (func $core_notify))
      ))
    )
  )

  (func (export "run-demo") (result (result string (error string)))
    (canon lift (core func $guest_inst "run-demo") (memory $mem) (realloc $realloc))
  )
  (func (export "infinite-loop")
    (canon lift (core func $guest_inst "infinite-loop"))
  )
  (func (export "oom-grow") (param "pages" u32) (result s32)
    (canon lift (core func $guest_inst "oom-grow"))
  )
  (func (export "trap-unreachable")
    (canon lift (core func $guest_inst "trap-unreachable"))
  )
)
"#;

const WASI_COMPONENT_WAT: &str = r#"
(component
  (import "wasi:cli/environment@0.2.0"
    (instance
      (export "get-environment" (func (result (list (tuple string string)))))
    )
  )
)
"#;

const WASI_CORE_WAT: &str = r#"
(module
  (import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
)
"#;

const BIG_STATIC_MEM_WAT: &str = r#"
(module
  (memory (export "memory") 16)
)
"#;

const CORE_TRAP_WAT: &str = r#"
(module
  (memory (export "memory") 1)
  (func (export "div_zero") (result i32)
    (i32.div_s (i32.const 42) (i32.const 0))
  )
  (func (export "oob_load") (result i32)
    (i32.load (i32.const 1048576))
  )
)
"#;

fn make_engine(fuel: bool, epoch: bool) -> Result<Engine> {
    let mut config = Config::new();
    config.wasm_component_model(true);
    config.consume_fuel(fuel);
    config.epoch_interruption(epoch);
    Ok(Engine::new(&config)?)
}

fn make_component_linker(engine: &Engine) -> Result<ComponentLinker<HostState>> {
    let mut linker = ComponentLinker::new(engine);
    Extension::add_to_linker::<_, wasmtime::component::HasSelf<_>>(&mut linker, |s| s)?;
    Ok(linker)
}

fn main() -> Result<()> {
    println!("=== wasmtime 51.0.1 (Component Model + WIT) PoC ===");

    // Compile component once and measure compile time
    let engine = make_engine(true, false)?;
    let t0 = Instant::now();
    let wasm_bytes = wat::parse_str(COMPONENT_WAT)?;
    let component = Component::from_binary(&engine, &wasm_bytes)?;
    let compile_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("[INFO] Component compile time: {compile_ms:.2} ms (wat->wasm->cranelift)");

    let linker = make_component_linker(&engine)?;

    // 1. Capability-gated host functions (allowed vs denied)
    {
        // Case A: all allowed
        let mut store = Store::new(
            &engine,
            HostState::new(
                Capabilities {
                    allow_log: true,
                    allow_read_kv: true,
                    allow_notify: true,
                },
                1024 * 1024,
            ),
        );
        store.limiter(|s| &mut s.limits);
        store.set_fuel(100_000)?;
        let ext = Extension::instantiate(&mut store, &component, &linker)?;
        let res = ext.call_run_demo(&mut store)?;
        assert_eq!(res, Ok("dark".to_string()));
        assert_eq!(store.data().logs, vec!["hello from component"]);
        assert_eq!(store.data().notifications, vec!["alert-title"]);

        // Case B: log + read_kv allowed, notify denied
        let mut store = Store::new(
            &engine,
            HostState::new(
                Capabilities {
                    allow_log: true,
                    allow_read_kv: true,
                    allow_notify: false,
                },
                1024 * 1024,
            ),
        );
        store.limiter(|s| &mut s.limits);
        store.set_fuel(100_000)?;
        let ext = Extension::instantiate(&mut store, &component, &linker)?;
        let res = ext.call_run_demo(&mut store)?;
        assert_eq!(res, Err("notify-denied".to_string()));
        assert_eq!(store.data().logs, vec!["hello from component"]);
        assert!(store.data().notifications.is_empty());

        // Case C: all denied
        let mut store = Store::new(
            &engine,
            HostState::new(Capabilities::default(), 1024 * 1024),
        );
        store.limiter(|s| &mut s.limits);
        store.set_fuel(100_000)?;
        let ext = Extension::instantiate(&mut store, &component, &linker)?;
        let res = ext.call_run_demo(&mut store)?;
        assert_eq!(res, Err("log-denied".to_string()));
        assert!(store.data().logs.is_empty());
        assert!(store.data().notifications.is_empty());
        println!("[PASS] 1. Capability-gated host functions (WIT Component Model: allowed vs denied)");
    }

    // 2. Fuel-based infinite-loop stopping
    {
        let mut store = Store::new(
            &engine,
            HostState::new(Capabilities::default(), 1024 * 1024),
        );
        store.limiter(|s| &mut s.limits);
        store.set_fuel(10_000)?;
        let ext = Extension::instantiate(&mut store, &component, &linker)?;
        let t0 = Instant::now();
        let err = ext
            .call_infinite_loop(&mut store)
            .expect_err("infinite loop must stop on OutOfFuel");
        let trap = err.downcast_ref::<Trap>();
        assert_eq!(trap, Some(&Trap::OutOfFuel));
        println!(
            "[PASS] 2. Fuel-based infinite-loop stop: {:?} in {:.3} ms",
            trap,
            t0.elapsed().as_secs_f64() * 1000.0
        );
    }

    // 3. Epoch-based infinite-loop stopping
    {
        let epoch_engine = Arc::new(make_engine(false, true)?);
        let epoch_component = Component::from_binary(&epoch_engine, &wasm_bytes)?;
        let epoch_linker = make_component_linker(&epoch_engine)?;

        let mut store = Store::new(
            &epoch_engine,
            HostState::new(Capabilities::default(), 1024 * 1024),
        );
        store.limiter(|s| &mut s.limits);
        store.set_epoch_deadline(1);
        let ext = Extension::instantiate(&mut store, &epoch_component, &epoch_linker)?;

        let engine_ticker = Arc::clone(&epoch_engine);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            engine_ticker.increment_epoch();
        });

        let t0 = Instant::now();
        let err = ext
            .call_infinite_loop(&mut store)
            .expect_err("infinite loop must stop on epoch interrupt");
        handle.join().unwrap();
        let trap = err.downcast_ref::<Trap>();
        assert_eq!(trap, Some(&Trap::Interrupt));
        println!(
            "[PASS] 3. Epoch-based infinite-loop stop: {:?} in {:.2} ms",
            trap,
            t0.elapsed().as_secs_f64() * 1000.0
        );
    }

    // 4. Memory cap (dynamic memory.grow AND static initial memory)
    {
        let cap_bytes = 2 * 65536; // 128 KiB (2 WASM pages)
        let mut store = Store::new(&engine, HostState::new(Capabilities::default(), cap_bytes));
        store.limiter(|s| &mut s.limits);
        store.set_fuel(100_000)?;
        let ext = Extension::instantiate(&mut store, &component, &linker)?;

        // Initial memory is 1 page (64 KiB). Growing by 1 page -> succeeds (returns old size 1)
        let prev = ext.call_oom_grow(&mut store, 1)?;
        assert_eq!(prev, 1);

        // Growing by 1 more page -> exceeds 128 KiB cap, must return -1
        let failed = ext.call_oom_grow(&mut store, 1)?;
        assert_eq!(failed, -1);

        // Growing by 100 pages -> must return -1
        let failed_big = ext.call_oom_grow(&mut store, 100)?;
        assert_eq!(failed_big, -1);

        // Static initial memory > cap must fail instantiation
        let big_mod = Module::new(&engine, BIG_STATIC_MEM_WAT)?;
        let core_linker: CoreLinker<HostState> = CoreLinker::new(&engine);
        let mut store2 = Store::new(&engine, HostState::new(Capabilities::default(), cap_bytes));
        store2.limiter(|s| &mut s.limits);
        let inst_err = core_linker
            .instantiate(&mut store2, &big_mod)
            .expect_err("static memory > cap must fail instantiation");
        println!(
            "[PASS] 4. Memory cap enforced (dynamic grow -> -1; static 1 MiB > 128 KiB rejected: {})",
            inst_err
        );
    }

    // 5. Host protection on traps (unreachable, div-by-zero, OOB) + host survives
    {
        let mut store = Store::new(
            &engine,
            HostState::new(Capabilities::default(), 1024 * 1024),
        );
        store.limiter(|s| &mut s.limits);
        store.set_fuel(100_000)?;
        let ext = Extension::instantiate(&mut store, &component, &linker)?;
        let err = ext
            .call_trap_unreachable(&mut store)
            .expect_err("unreachable must trap");
        assert_eq!(err.downcast_ref::<Trap>(), Some(&Trap::UnreachableCodeReached));

        let trap_mod = Module::new(&engine, CORE_TRAP_WAT)?;
        let core_linker: CoreLinker<HostState> = CoreLinker::new(&engine);
        let mut store2 = Store::new(
            &engine,
            HostState::new(Capabilities::default(), 1024 * 1024),
        );
        store2.set_fuel(100_000)?;
        let inst = core_linker.instantiate(&mut store2, &trap_mod)?;
        let div_zero = inst.get_typed_func::<(), i32>(&mut store2, "div_zero")?;
        let oob_load = inst.get_typed_func::<(), i32>(&mut store2, "oob_load")?;

        let err_div = div_zero.call(&mut store2, ()).expect_err("div0 must trap");
        assert_eq!(
            err_div.downcast_ref::<Trap>(),
            Some(&Trap::IntegerDivisionByZero)
        );
        let err_oob = oob_load.call(&mut store2, ()).expect_err("oob must trap");
        assert_eq!(
            err_oob.downcast_ref::<Trap>(),
            Some(&Trap::MemoryOutOfBounds)
        );

        // Verify host is still completely healthy after traps
        let mut store3 = Store::new(
            &engine,
            HostState::new(
                Capabilities {
                    allow_log: true,
                    allow_read_kv: true,
                    allow_notify: true,
                },
                1024 * 1024,
            ),
        );
        store3.set_fuel(100_000)?;
        let ext3 = Extension::instantiate(&mut store3, &component, &linker)?;
        assert_eq!(ext3.call_run_demo(&mut store3)?, Ok("dark".to_string()));
        println!("[PASS] 5. Host protection on trap (unreachable, div-by-zero, OOB caught; host survives)");
    }

    // 6. No WASI host access by default
    {
        // Component importing wasi:filesystem/types
        let wasi_comp_bytes = wat::parse_str(WASI_COMPONENT_WAT)?;
        let wasi_comp = Component::from_binary(&engine, &wasi_comp_bytes)?;
        let mut store = Store::new(
            &engine,
            HostState::new(Capabilities::default(), 1024 * 1024),
        );
        if linker.instantiate(&mut store, &wasi_comp).is_ok() {
            bail!("WASI component must not instantiate without explicit WASI linker");
        }

        // Core module importing wasi_snapshot_preview1::fd_write
        let wasi_core = Module::new(&engine, WASI_CORE_WAT)?;
        let core_linker: CoreLinker<HostState> = CoreLinker::new(&engine);
        if core_linker.instantiate(&mut store, &wasi_core).is_ok() {
            bail!("WASI core module must not instantiate without explicit WASI linker");
        }
        println!("[PASS] 6. No WASI host access by default (both component WASI & preview1 rejected)");
    }

    // 7. Quick micro-benchmark: instantiation + 1,000 calls
    {
        let t_inst = Instant::now();
        let mut store = Store::new(
            &engine,
            HostState::new(
                Capabilities {
                    allow_log: true,
                    allow_read_kv: true,
                    allow_notify: true,
                },
                1024 * 1024,
            ),
        );
        store.limiter(|s| &mut s.limits);
        store.set_fuel(10_000_000)?;
        let ext = Extension::instantiate(&mut store, &component, &linker)?;
        let inst_us = t_inst.elapsed().as_secs_f64() * 1000.0;

        let t_calls = Instant::now();
        for _ in 0..1000 {
            let _ = ext.call_run_demo(&mut store)?;
        }
        let calls_ms = t_calls.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[BENCH] Instantiate: {inst_us:.3} ms | 1,000 WIT calls (3 host calls each): {calls_ms:.3} ms ({:.2} us/call)",
            calls_ms * 1000.0 / 1000.0
        );
    }

    println!("=== ALL wasmtime PoC CHECKS PASSED ===");
    Ok(())
}
