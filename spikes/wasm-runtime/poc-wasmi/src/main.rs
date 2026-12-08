use std::collections::HashMap;
use std::time::Instant;

use anyhow::{bail, Result};
use wasmi::{Caller, Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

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
        }
    }
}

/// Core WASM guest module (no Component Model / WIT; manual linear-memory pointer+len ABI).
const GUEST_WAT: &str = r#"
(module
  (import "env" "log" (func $log (param i32 i32) (result i32)))
  (import "env" "read_kv" (func $read_kv (param i32 i32 i32 i32) (result i32)))
  (import "env" "notify" (func $notify (param i32 i32) (result i32)))

  (memory (export "memory") 1)

  ;; Static strings:
  ;; 0..16: "hello from wasmi" (len 16)
  (data (i32.const 0) "hello from wasmi")
  ;; 32..37: "theme" (len 5)
  (data (i32.const 32) "theme")
  ;; 64..75: "alert-title" (len 11)
  (data (i32.const 64) "alert-title")

  ;; Returns:
  ;;  >= 0: length of value written to offset 256
  ;;  -1: log denied
  ;;  -2: read_kv denied / error
  ;;  -3: notify denied
  (func (export "run_demo") (result i32)
    (local $len i32)
    ;; 1) log("hello from wasmi")
    (if (i32.lt_s (call $log (i32.const 0) (i32.const 16)) (i32.const 0))
      (then (return (i32.const -1)))
    )
    ;; 2) read_kv("theme", out=256, cap=64)
    (local.set $len (call $read_kv (i32.const 32) (i32.const 5) (i32.const 256) (i32.const 64)))
    (if (i32.lt_s (local.get $len) (i32.const 0))
      (then (return (i32.const -2)))
    )
    ;; 3) notify("alert-title")
    (if (i32.lt_s (call $notify (i32.const 64) (i32.const 11)) (i32.const 0))
      (then (return (i32.const -3)))
    )
    (local.get $len)
  )

  (func (export "infinite_loop")
    (loop $l
      (br $l)
    )
  )

  (func (export "oom_grow") (param $pages i32) (result i32)
    (memory.grow (local.get $pages))
  )

  (func (export "trap_unreachable")
    (unreachable)
  )

  (func (export "div_zero") (result i32)
    (i32.div_s (i32.const 42) (i32.const 0))
  )

  (func (export "oob_load") (result i32)
    (i32.load (i32.const 1048576))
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

fn read_guest_str(caller: &Caller<'_, HostState>, ptr: i32, len: i32) -> Option<String> {
    let mem = caller.get_export("memory")?.into_memory()?;
    let start = usize::try_from(ptr).ok()?;
    let length = usize::try_from(len).ok()?;
    let mut buf = vec![0u8; length];
    mem.read(caller, start, &mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn make_linker(engine: &Engine) -> Result<Linker<HostState>> {
    let mut linker = Linker::new(engine);

    linker.func_wrap(
        "env",
        "log",
        |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| -> i32 {
            if !caller.data().caps.allow_log {
                return -1;
            }
            let Some(msg) = read_guest_str(&caller, ptr, len) else {
                return -2;
            };
            caller.data_mut().logs.push(msg);
            0
        },
    )?;

    linker.func_wrap(
        "env",
        "read_kv",
        |mut caller: Caller<'_, HostState>,
         kptr: i32,
         klen: i32,
         out_ptr: i32,
         out_cap: i32|
         -> i32 {
            if !caller.data().caps.allow_read_kv {
                return -1;
            }
            let Some(key) = read_guest_str(&caller, kptr, klen) else {
                return -2;
            };
            let Some(val) = caller.data().kv.get(&key).cloned() else {
                return -3;
            };
            let bytes = val.as_bytes();
            let Ok(cap) = usize::try_from(out_cap) else {
                return -4;
            };
            if bytes.len() > cap {
                return -4;
            }
            let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
                return -5;
            };
            let Ok(dst) = usize::try_from(out_ptr) else {
                return -5;
            };
            if mem.write(&mut caller, dst, bytes).is_err() {
                return -5;
            }
            bytes.len() as i32
        },
    )?;

    linker.func_wrap(
        "env",
        "notify",
        |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| -> i32 {
            if !caller.data().caps.allow_notify {
                return -1;
            }
            let Some(title) = read_guest_str(&caller, ptr, len) else {
                return -2;
            };
            caller.data_mut().notifications.push(title);
            0
        },
    )?;

    Ok(linker)
}

fn main() -> Result<()> {
    println!("=== wasmi 2.0.5 (Core WASM Interpreter) PoC ===");

    let mut config = Config::default();
    config.consume_fuel(true);
    let engine = Engine::new(&config);

    let t0 = Instant::now();
    let module = Module::new(&engine, GUEST_WAT)?;
    let compile_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("[INFO] Module compile/translate time: {compile_ms:.3} ms");

    let linker = make_linker(&engine)?;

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
        let instance = linker.instantiate_and_start(&mut store, &module)?;
        let run_demo = instance.get_typed_func::<(), i32>(&store, "run_demo")?;
        let len = run_demo.call(&mut store, ())?;
        assert_eq!(len, 4); // "dark"
        let mem = instance.get_memory(&store, "memory").unwrap();
        let mut out = vec![0u8; len as usize];
        mem.read(&store, 256, &mut out)?;
        assert_eq!(String::from_utf8(out)?, "dark");
        assert_eq!(store.data().logs, vec!["hello from wasmi"]);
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
        let instance = linker.instantiate_and_start(&mut store, &module)?;
        let run_demo = instance.get_typed_func::<(), i32>(&store, "run_demo")?;
        assert_eq!(run_demo.call(&mut store, ())?, -3);
        assert_eq!(store.data().logs, vec!["hello from wasmi"]);
        assert!(store.data().notifications.is_empty());

        // Case C: all denied
        let mut store = Store::new(
            &engine,
            HostState::new(Capabilities::default(), 1024 * 1024),
        );
        store.limiter(|s| &mut s.limits);
        store.set_fuel(100_000)?;
        let instance = linker.instantiate_and_start(&mut store, &module)?;
        let run_demo = instance.get_typed_func::<(), i32>(&store, "run_demo")?;
        assert_eq!(run_demo.call(&mut store, ())?, -1);
        assert!(store.data().logs.is_empty());
        assert!(store.data().notifications.is_empty());
        println!("[PASS] 1. Capability-gated host functions (Core WASM linear-mem ABI: allowed vs denied)");
    }

    // 2. Fuel-based infinite-loop stopping
    {
        let mut store = Store::new(
            &engine,
            HostState::new(Capabilities::default(), 1024 * 1024),
        );
        store.limiter(|s| &mut s.limits);
        store.set_fuel(10_000)?;
        let instance = linker.instantiate_and_start(&mut store, &module)?;
        let infinite = instance.get_typed_func::<(), ()>(&store, "infinite_loop")?;
        let t0 = Instant::now();
        let err = infinite
            .call(&mut store, ())
            .expect_err("infinite loop must stop on OutOfFuel");
        println!(
            "[PASS] 2. Fuel-based infinite-loop stop: {} in {:.3} ms (note: wasmi has no epoch interruption)",
            err,
            t0.elapsed().as_secs_f64() * 1000.0
        );
    }

    // 3. Memory cap (dynamic memory.grow AND static initial memory)
    {
        let cap_bytes = 2 * 65536; // 128 KiB
        let mut store = Store::new(&engine, HostState::new(Capabilities::default(), cap_bytes));
        store.limiter(|s| &mut s.limits);
        store.set_fuel(100_000)?;
        let instance = linker.instantiate_and_start(&mut store, &module)?;
        let oom_grow = instance.get_typed_func::<i32, i32>(&store, "oom_grow")?;

        assert_eq!(oom_grow.call(&mut store, 1)?, 1);
        assert_eq!(oom_grow.call(&mut store, 1)?, -1);
        assert_eq!(oom_grow.call(&mut store, 100)?, -1);

        let big_mod = Module::new(&engine, BIG_STATIC_MEM_WAT)?;
        let empty_linker: Linker<HostState> = Linker::new(&engine);
        let mut store2 = Store::new(&engine, HostState::new(Capabilities::default(), cap_bytes));
        store2.limiter(|s| &mut s.limits);
        let inst_err = empty_linker
            .instantiate_and_start(&mut store2, &big_mod)
            .expect_err("static memory > cap must fail instantiation");
        println!(
            "[PASS] 3. Memory cap enforced (dynamic grow -> -1; static 1 MiB > 128 KiB rejected: {})",
            inst_err
        );
    }

    // 4. Host protection on traps (unreachable, div-by-zero, OOB) + host survives
    {
        let mut store = Store::new(
            &engine,
            HostState::new(Capabilities::default(), 1024 * 1024),
        );
        store.limiter(|s| &mut s.limits);
        store.set_fuel(100_000)?;
        let instance = linker.instantiate_and_start(&mut store, &module)?;
        let trap_unreach = instance.get_typed_func::<(), ()>(&store, "trap_unreachable")?;
        let div_zero = instance.get_typed_func::<(), i32>(&store, "div_zero")?;
        let oob_load = instance.get_typed_func::<(), i32>(&store, "oob_load")?;

        let e1 = trap_unreach.call(&mut store, ()).expect_err("unreachable must trap");
        let e2 = div_zero.call(&mut store, ()).expect_err("div0 must trap");
        let e3 = oob_load.call(&mut store, ()).expect_err("oob must trap");

        // Verify host survives and can instantiate + run again
        let mut store2 = Store::new(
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
        store2.set_fuel(100_000)?;
        let inst2 = linker.instantiate_and_start(&mut store2, &module)?;
        let run_demo = inst2.get_typed_func::<(), i32>(&store2, "run_demo")?;
        assert_eq!(run_demo.call(&mut store2, ())?, 4);
        println!(
            "[PASS] 4. Host protection on trap ({}; {}; {}; host survives)",
            e1, e2, e3
        );
    }

    // 5. No WASI host access by default
    {
        let wasi_mod = Module::new(&engine, WASI_CORE_WAT)?;
        let empty_linker: Linker<HostState> = Linker::new(&engine);
        let mut store = Store::new(
            &engine,
            HostState::new(Capabilities::default(), 1024 * 1024),
        );
        if empty_linker.instantiate_and_start(&mut store, &wasi_mod).is_ok() {
            bail!("WASI module must not instantiate without explicit WASI linker");
        }
        println!("[PASS] 5. No WASI host access by default (wasi_snapshot_preview1 rejected)");
    }

    // 6. Quick micro-benchmark: instantiation + 1,000 calls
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
        let instance = linker.instantiate_and_start(&mut store, &module)?;
        let inst_ms = t_inst.elapsed().as_secs_f64() * 1000.0;

        let run_demo = instance.get_typed_func::<(), i32>(&store, "run_demo")?;
        let t_calls = Instant::now();
        for _ in 0..1000 {
            let _ = run_demo.call(&mut store, ())?;
        }
        let calls_ms = t_calls.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[BENCH] Instantiate: {inst_ms:.3} ms | 1,000 Core calls (3 host calls each): {calls_ms:.3} ms ({:.2} us/call)",
            calls_ms * 1000.0 / 1000.0
        );
    }

    println!("=== ALL wasmi PoC CHECKS PASSED ===");
    Ok(())
}
