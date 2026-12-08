use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::Result;
use wasmtime::component::{Component, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder, Trap};

use crate::draw_cmd::{decode_commands, DrawCmd};

wasmtime::component::bindgen!({
    path: "wit/canvas.wit",
    world: "canvas-extension",
});

/// Per-frame wall-clock deadline in epoch ticks (1 tick = 1 ms).
pub const FRAME_EPOCH_DEADLINE_MS: u64 = 8;
/// Per-frame instruction fuel budget (secondary defense alongside epoch).
pub const FRAME_FUEL_BUDGET: u64 = 2_000_000;
/// Maximum linear memory granted to the canvas extension (1 MiB).
pub const MEMORY_LIMIT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Default, Clone)]
pub struct Capabilities {
    pub allow_log: bool,
    pub allow_read_kv: bool,
    pub allow_notify: bool,
}

struct HostState {
    caps: Capabilities,
    logs: Vec<String>,
    kv: HashMap<String, String>,
    limits: StoreLimits,
    _table: ResourceTable,
}

impl HostState {
    fn new(caps: Capabilities) -> Self {
        let mut kv = HashMap::new();
        kv.insert("theme".to_string(), "dark".to_string());
        Self {
            caps,
            logs: Vec::new(),
            kv,
            limits: StoreLimitsBuilder::new()
                .memory_size(MEMORY_LIMIT_BYTES)
                .instances(8)
                .tables(8)
                .build(),
            _table: ResourceTable::new(),
        }
    }
}

impl same::canvas::host::Host for HostState {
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

    fn notify(&mut self, _title: String) -> std::result::Result<(), String> {
        if !self.caps.allow_notify {
            return Err("capability denied: host.notify".to_string());
        }
        Ok(())
    }
}

/// Pausable 1 ms epoch ticker so hidden/paused extensions incur 0% ticker CPU.
struct EpochTicker {
    state: Arc<(Mutex<TickerState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

struct TickerState {
    running: bool,
    stop: bool,
}

impl EpochTicker {
    fn start(engine: Engine) -> Self {
        let state = Arc::new((
            Mutex::new(TickerState {
                running: true,
                stop: false,
            }),
            Condvar::new(),
        ));
        let state_bg = Arc::clone(&state);
        let handle = thread::Builder::new()
            .name("wasm-epoch-ticker".to_string())
            .spawn(move || {
                let (lock, cvar) = &*state_bg;
                loop {
                    {
                        let mut guard = lock.lock().unwrap();
                        while !guard.running && !guard.stop {
                            guard = cvar.wait(guard).unwrap();
                        }
                        if guard.stop {
                            break;
                        }
                    }
                    thread::sleep(Duration::from_millis(1));
                    engine.increment_epoch();
                }
            })
            .expect("failed to spawn wasm epoch ticker");
        Self {
            state,
            handle: Some(handle),
        }
    }

    fn set_running(&self, running: bool) {
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock().unwrap();
        if guard.running != running {
            guard.running = running;
            cvar.notify_one();
        }
    }
}

impl Drop for EpochTicker {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.state;
            let mut guard = lock.lock().unwrap();
            guard.stop = true;
            cvar.notify_one();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub struct WasmCanvasHost {
    engine: Engine,
    component: Component,
    linker: Linker<HostState>,
    store: Store<HostState>,
    bindings: CanvasExtension,
    ticker: EpochTicker,
    pub last_tick_us: u64,
    pub epoch_interrupts: u64,
    pub total_ticks: u64,
}

impl WasmCanvasHost {
    pub fn new() -> Result<Self> {
        let mut config = Config::new();
        config.wasm_component_model(true);
        config.consume_fuel(true);
        config.epoch_interruption(true);

        let engine = Engine::new(&config)?;
        let component = Component::new(&engine, CANVAS_COMPONENT_WAT)?;

        let mut linker = Linker::<HostState>::new(&engine);
        CanvasExtension::add_to_linker::<_, wasmtime::component::HasSelf<_>>(
            &mut linker,
            |state| state,
        )?;

        let (store, bindings) = Self::instantiate(&engine, &component, &linker)?;
        let ticker = EpochTicker::start(engine.clone());

        Ok(Self {
            engine,
            component,
            linker,
            store,
            bindings,
            ticker,
            last_tick_us: 0,
            epoch_interrupts: 0,
            total_ticks: 0,
        })
    }

    fn instantiate(
        engine: &Engine,
        component: &Component,
        linker: &Linker<HostState>,
    ) -> Result<(Store<HostState>, CanvasExtension)> {
        let mut store = Store::new(
            engine,
            HostState::new(Capabilities {
                allow_log: true,
                allow_read_kv: true,
                allow_notify: false,
            }),
        );
        store.limiter(|s| &mut s.limits);
        store.set_fuel(FRAME_FUEL_BUDGET)?;
        store.set_epoch_deadline(FRAME_EPOCH_DEADLINE_MS);
        let bindings = CanvasExtension::instantiate(&mut store, component, linker)?;
        Ok((store, bindings))
    }

    pub fn set_ticker_active(&self, active: bool) {
        self.ticker.set_running(active);
    }

    pub fn host_logs(&self) -> &[String] {
        &self.store.data().logs
    }

    pub fn on_key(&mut self, key_code: u32, pressed: bool) -> Result<()> {
        self.prepare_budget()?;
        self.bindings.call_on_key(&mut self.store, key_code, pressed)?;
        Ok(())
    }

    pub fn on_pointer(&mut self, kind: u32, x: f32, y: f32) -> Result<()> {
        self.prepare_budget()?;
        self.bindings.call_on_pointer(&mut self.store, kind, x, y)?;
        Ok(())
    }

    pub fn tick(&mut self, dt_ms: f32, width: f32, height: f32) -> Result<Vec<DrawCmd>> {
        self.prepare_budget()?;
        let t0 = Instant::now();
        let bytes = self
            .bindings
            .call_tick(&mut self.store, dt_ms, width, height)?;
        self.last_tick_us = t0.elapsed().as_micros() as u64;
        self.total_ticks += 1;
        decode_commands(&bytes)
    }

    /// Invoke the deliberate infinite loop with only epoch interruption active (high fuel)
    /// to verify that a rogue frame is interrupted within ~FRAME_EPOCH_DEADLINE_MS without
    /// freezing the GPUI thread, then cleanly re-instantiate the component.
    pub fn trigger_stall_and_recover(&mut self) -> (Duration, bool) {
        self.ticker.set_running(true);
        let _ = self.store.set_fuel(u64::MAX / 2);
        self.store.set_epoch_deadline(FRAME_EPOCH_DEADLINE_MS);

        let t0 = Instant::now();
        let res = self.bindings.call_stall_frame(&mut self.store);
        let elapsed = t0.elapsed();

        let was_epoch_interrupt = match res {
            Err(err) => err
                .downcast_ref::<Trap>()
                .is_some_and(|t| *t == Trap::Interrupt),
            Ok(()) => false,
        };

        if was_epoch_interrupt {
            self.epoch_interrupts += 1;
        }

        // Re-instantiate cleanly after a trap so the extension remains isolated and usable.
        if let Ok((store, bindings)) =
            Self::instantiate(&self.engine, &self.component, &self.linker)
        {
            self.store = store;
            self.bindings = bindings;
        }

        (elapsed, was_epoch_interrupt)
    }

    fn prepare_budget(&mut self) -> Result<()> {
        self.store.set_fuel(FRAME_FUEL_BUDGET)?;
        self.store.set_epoch_deadline(FRAME_EPOCH_DEADLINE_MS);
        Ok(())
    }
}

/// Self-contained WebAssembly Component (WAT) implementing `same:canvas@0.1.0/canvas-extension`.
///
/// Interactive mini-game state:
/// - Controllable cyan square (WASD / Arrow keys, Space to reset, Click to warp)
/// - Autonomous bouncing amber orb (Circle primitive)
/// - Background & playfield panels (Rect primitives)
/// - Grid & player-to-cursor aiming line (Line primitives)
/// - On-canvas HUD strings (Text primitives)
const CANVAS_COMPONENT_WAT: &str = r#"
(component
  (import "same:canvas/host@0.1.0"
    (instance $host
      (export "log" (func (param "msg" string) (result (result (error string)))))
      (export "read-kv" (func (param "key" string) (result (result string (error string)))))
      (export "notify" (func (param "title" string) (result (result (error string)))))
    )
  )

  (core module $mem_mod
    (memory (export "mem") 2)
    (global $bump (mut i32) (i32.const 65536))

    ;; Static strings in linear memory
    ;; 0..12: "player reset" (len 12)
    (data (i32.const 0) "player reset")
    ;; 64..132: header text (len 67)
    (data (i32.const 64) "WASM Canvas PoC  |  WASD/Arrows: Move  Click: Warp  H: Hide  E: Stall")
    ;; 160..223: subheader text (len 63)
    (data (i32.const 160) "Primitives: Rect + Circle + Line + Text via batched WIT list<u8>")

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
  (core func $core_log (canon lower (func $host_log) (memory $mem) (realloc $realloc)))

  (core module $game
    (import "env" "mem" (memory 2))
    (import "env" "log" (func $log (param i32 i32 i32)))

    ;; Game state
    (global $px (mut f32) (f32.const 160.0))
    (global $py (mut f32) (f32.const 180.0))
    (global $key_left (mut i32) (i32.const 0))
    (global $key_right (mut i32) (i32.const 0))
    (global $key_up (mut i32) (i32.const 0))
    (global $key_down (mut i32) (i32.const 0))

    ;; Bouncing orb
    (global $ox (mut f32) (f32.const 420.0))
    (global $oy (mut f32) (f32.const 220.0))
    (global $ovx (mut f32) (f32.const 185.0))
    (global $ovy (mut f32) (f32.const 135.0))

    ;; Pointer state
    (global $mx (mut f32) (f32.const 320.0))
    (global $my (mut f32) (f32.const 200.0))
    (global $has_mouse (mut i32) (i32.const 0))
    (global $tx (mut f32) (f32.const 0.0))
    (global $ty (mut f32) (f32.const 0.0))
    (global $has_target (mut i32) (i32.const 0))

    ;; Draw command write cursor (buffer starts at 4096)
    (global $out (mut i32) (i32.const 4096))

    (func $emit_u8 (param $v i32)
      (i32.store8 (global.get $out) (local.get $v))
      (global.set $out (i32.add (global.get $out) (i32.const 1)))
    )

    (func $emit_u16 (param $v i32)
      (i32.store16 (global.get $out) (local.get $v))
      (global.set $out (i32.add (global.get $out) (i32.const 2)))
    )

    (func $emit_f32 (param $v f32)
      (f32.store align=1 (global.get $out) (local.get $v))
      (global.set $out (i32.add (global.get $out) (i32.const 4)))
    )

    (func $emit_rgba (param $r i32) (param $g i32) (param $b i32) (param $a i32)
      (call $emit_u8 (local.get $r))
      (call $emit_u8 (local.get $g))
      (call $emit_u8 (local.get $b))
      (call $emit_u8 (local.get $a))
    )

    (func $emit_rect
      (param $x f32) (param $y f32) (param $w f32) (param $h f32)
      (param $r i32) (param $g i32) (param $b i32) (param $a i32)
      (call $emit_u8 (i32.const 1))
      (call $emit_f32 (local.get $x))
      (call $emit_f32 (local.get $y))
      (call $emit_f32 (local.get $w))
      (call $emit_f32 (local.get $h))
      (call $emit_rgba (local.get $r) (local.get $g) (local.get $b) (local.get $a))
    )

    (func $emit_circle
      (param $cx f32) (param $cy f32) (param $rad f32)
      (param $r i32) (param $g i32) (param $b i32) (param $a i32)
      (call $emit_u8 (i32.const 2))
      (call $emit_f32 (local.get $cx))
      (call $emit_f32 (local.get $cy))
      (call $emit_f32 (local.get $rad))
      (call $emit_rgba (local.get $r) (local.get $g) (local.get $b) (local.get $a))
    )

    (func $emit_line
      (param $x1 f32) (param $y1 f32) (param $x2 f32) (param $y2 f32) (param $w f32)
      (param $r i32) (param $g i32) (param $b i32) (param $a i32)
      (call $emit_u8 (i32.const 3))
      (call $emit_f32 (local.get $x1))
      (call $emit_f32 (local.get $y1))
      (call $emit_f32 (local.get $x2))
      (call $emit_f32 (local.get $y2))
      (call $emit_f32 (local.get $w))
      (call $emit_rgba (local.get $r) (local.get $g) (local.get $b) (local.get $a))
    )

    (func $emit_text
      (param $x f32) (param $y f32) (param $sz f32)
      (param $r i32) (param $g i32) (param $b i32) (param $a i32)
      (param $str_ptr i32) (param $str_len i32)
      (local $i i32)
      (call $emit_u8 (i32.const 4))
      (call $emit_f32 (local.get $x))
      (call $emit_f32 (local.get $y))
      (call $emit_f32 (local.get $sz))
      (call $emit_rgba (local.get $r) (local.get $g) (local.get $b) (local.get $a))
      (call $emit_u16 (local.get $str_len))
      (local.set $i (i32.const 0))
      (block $done
        (loop $copy
          (br_if $done (i32.ge_u (local.get $i) (local.get $str_len)))
          (call $emit_u8 (i32.load8_u (i32.add (local.get $str_ptr) (local.get $i))))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $copy)
        )
      )
    )

    (func (export "on-key") (param $code i32) (param $pressed i32)
      (if (i32.eq (local.get $code) (i32.const 1))
        (then (global.set $key_left (local.get $pressed)))
      )
      (if (i32.eq (local.get $code) (i32.const 2))
        (then (global.set $key_right (local.get $pressed)))
      )
      (if (i32.eq (local.get $code) (i32.const 3))
        (then (global.set $key_up (local.get $pressed)))
      )
      (if (i32.eq (local.get $code) (i32.const 4))
        (then (global.set $key_down (local.get $pressed)))
      )
      (if (i32.and (i32.eq (local.get $code) (i32.const 5)) (i32.ne (local.get $pressed) (i32.const 0)))
        (then
          (global.set $px (f32.const 160.0))
          (global.set $py (f32.const 180.0))
          (global.set $has_target (i32.const 0))
          ;; Exercise capability-gated host.log("player reset")
          (call $log (i32.const 0) (i32.const 12) (i32.const 512))
        )
      )
    )

    (func (export "on-pointer") (param $kind i32) (param $x f32) (param $y f32)
      (global.set $mx (local.get $x))
      (global.set $my (local.get $y))
      (global.set $has_mouse (i32.const 1))
      (if (i32.eq (local.get $kind) (i32.const 2))
        (then
          (global.set $px (f32.sub (local.get $x) (f32.const 24.0)))
          (global.set $py (f32.sub (local.get $y) (f32.const 24.0)))
          (global.set $tx (local.get $x))
          (global.set $ty (local.get $y))
          (global.set $has_target (i32.const 1))
        )
      )
    )

    ;; Returns pointer to 8-byte ret area at offset 1024: [ptr: i32, len: i32]
    (func (export "tick") (param $dt_ms f32) (param $w f32) (param $h f32) (result i32)
      (local $dt f32)
      (local $speed f32)
      (local $max_x f32)
      (local $max_y f32)

      ;; Clamp dt to 50ms max so pauses don't teleport objects
      (local.set $dt (f32.min (f32.max (local.get $dt_ms) (f32.const 0.0)) (f32.const 50.0)))
      (local.set $dt (f32.div (local.get $dt) (f32.const 1000.0)))
      (local.set $speed (f32.const 260.0))

      ;; Update player position from held keys
      (if (global.get $key_left)
        (then (global.set $px (f32.sub (global.get $px) (f32.mul (local.get $speed) (local.get $dt)))))
      )
      (if (global.get $key_right)
        (then (global.set $px (f32.add (global.get $px) (f32.mul (local.get $speed) (local.get $dt)))))
      )
      (if (global.get $key_up)
        (then (global.set $py (f32.sub (global.get $py) (f32.mul (local.get $speed) (local.get $dt)))))
      )
      (if (global.get $key_down)
        (then (global.set $py (f32.add (global.get $py) (f32.mul (local.get $speed) (local.get $dt)))))
      )

      ;; Clamp player to playfield
      (local.set $max_x (f32.max (f32.const 64.0) (f32.sub (local.get $w) (f32.const 64.0))))
      (local.set $max_y (f32.max (f32.const 120.0) (f32.sub (local.get $h) (f32.const 64.0))))
      (global.set $px (f32.min (f32.max (global.get $px) (f32.const 16.0)) (local.get $max_x)))
      (global.set $py (f32.min (f32.max (global.get $py) (f32.const 76.0)) (local.get $max_y)))

      ;; Update bouncing orb
      (global.set $ox (f32.add (global.get $ox) (f32.mul (global.get $ovx) (local.get $dt))))
      (global.set $oy (f32.add (global.get $oy) (f32.mul (global.get $ovy) (local.get $dt))))

      (if (f32.lt (global.get $ox) (f32.const 36.0))
        (then
          (global.set $ox (f32.const 36.0))
          (global.set $ovx (f32.abs (global.get $ovx)))
        )
      )
      (if (f32.gt (global.get $ox) (f32.sub (local.get $w) (f32.const 36.0)))
        (then
          (global.set $ox (f32.max (f32.const 36.0) (f32.sub (local.get $w) (f32.const 36.0))))
          (global.set $ovx (f32.neg (f32.abs (global.get $ovx))))
        )
      )
      (if (f32.lt (global.get $oy) (f32.const 96.0))
        (then
          (global.set $oy (f32.const 96.0))
          (global.set $ovy (f32.abs (global.get $ovy)))
        )
      )
      (if (f32.gt (global.get $oy) (f32.sub (local.get $h) (f32.const 36.0)))
        (then
          (global.set $oy (f32.max (f32.const 96.0) (f32.sub (local.get $h) (f32.const 36.0))))
          (global.set $ovy (f32.neg (f32.abs (global.get $ovy))))
        )
      )

      ;; Reset draw buffer write cursor to 4096
      (global.set $out (i32.const 4096))

      ;; 1. Canvas background Rect
      (call $emit_rect
        (f32.const 0.0) (f32.const 0.0) (local.get $w) (local.get $h)
        (i32.const 18) (i32.const 22) (i32.const 32) (i32.const 255))

      ;; 2. Playfield inner panel Rect
      (call $emit_rect
        (f32.const 16.0) (f32.const 72.0)
        (f32.max (f32.const 10.0) (f32.sub (local.get $w) (f32.const 32.0)))
        (f32.max (f32.const 10.0) (f32.sub (local.get $h) (f32.const 88.0)))
        (i32.const 27) (i32.const 34) (i32.const 48) (i32.const 255))

      ;; 3. Grid Lines (horizontal + vertical centerlines)
      (call $emit_line
        (f32.const 16.0) (f32.mul (local.get $h) (f32.const 0.5))
        (f32.sub (local.get $w) (f32.const 16.0)) (f32.mul (local.get $h) (f32.const 0.5))
        (f32.const 1.0)
        (i32.const 51) (i32.const 65) (i32.const 85) (i32.const 180))
      (call $emit_line
        (f32.mul (local.get $w) (f32.const 0.5)) (f32.const 72.0)
        (f32.mul (local.get $w) (f32.const 0.5)) (f32.sub (local.get $h) (f32.const 16.0))
        (f32.const 1.0)
        (i32.const 51) (i32.const 65) (i32.const 85) (i32.const 180))

      ;; 4. Aiming Line from player center to mouse cursor (when pointer entered)
      (if (global.get $has_mouse)
        (then
          (call $emit_line
            (f32.add (global.get $px) (f32.const 24.0))
            (f32.add (global.get $py) (f32.const 24.0))
            (global.get $mx)
            (global.get $my)
            (f32.const 2.0)
            (i32.const 148) (i32.const 163) (i32.const 184) (i32.const 160))
        )
      )

      ;; 5. Optional click marker Circle
      (if (global.get $has_target)
        (then
          (call $emit_circle
            (global.get $tx) (global.get $ty) (f32.const 8.0)
            (i32.const 52) (i32.const 211) (i32.const 153) (i32.const 220))
        )
      )

      ;; 6. Bouncing amber orb Circle
      (call $emit_circle
        (global.get $ox) (global.get $oy) (f32.const 18.0)
        (i32.const 245) (i32.const 158) (i32.const 11) (i32.const 255))

      ;; 7. Controllable player square Rect (48x48 cyan)
      (call $emit_rect
        (global.get $px) (global.get $py) (f32.const 48.0) (f32.const 48.0)
        (i32.const 56) (i32.const 189) (i32.const 248) (i32.const 255))

      ;; 8. Header & subheader Text
      (call $emit_text
        (f32.const 20.0) (f32.const 14.0) (f32.const 15.0)
        (i32.const 241) (i32.const 245) (i32.const 249) (i32.const 255)
        (i32.const 64) (i32.const 69))
      (call $emit_text
        (f32.const 20.0) (f32.const 38.0) (f32.const 12.0)
        (i32.const 148) (i32.const 163) (i32.const 184) (i32.const 255)
        (i32.const 160) (i32.const 64))

      ;; Write (ptr, len) to ret area at 1024
      (i32.store (i32.const 1024) (i32.const 4096))
      (i32.store (i32.const 1028) (i32.sub (global.get $out) (i32.const 4096)))
      (i32.const 1024)
    )

    (func (export "stall-frame")
      (loop $inf
        (br $inf)
      )
    )
  )

  (core instance $game_inst
    (instantiate $game
      (with "env" (instance
        (export "mem" (memory $mem))
        (export "log" (func $core_log))
      ))
    )
  )

  (func (export "on-key") (param "key-code" u32) (param "pressed" bool)
    (canon lift (core func $game_inst "on-key"))
  )
  (func (export "on-pointer") (param "kind" u32) (param "x" f32) (param "y" f32)
    (canon lift (core func $game_inst "on-pointer"))
  )
  (func (export "tick") (param "dt-ms" f32) (param "width" f32) (param "height" f32) (result (list u8))
    (canon lift (core func $game_inst "tick") (memory $mem) (realloc $realloc))
  )
  (func (export "stall-frame")
    (canon lift (core func $game_inst "stall-frame"))
  )
)
"#;
