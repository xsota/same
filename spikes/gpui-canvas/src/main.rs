mod draw_cmd;
mod wasm_host;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use draw_cmd::{paint_commands, DrawCmd};
use gpui::{
    canvas, div, px, rgb, size, App, AppContext, Bounds, Context, FocusHandle, InteractiveElement,
    IntoElement, KeyDownEvent, KeyUpEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, Render, Styled, Subscription, Task, TitlebarOptions, Window,
    WindowBounds, WindowOptions, WindowVisibility,
};
use wasm_host::WasmCanvasHost;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoopMode {
    /// Window visible & active, panel shown -> full display frame rate via request_animation_frame()
    Active,
    /// Window visible but unfocused -> throttled 2 FPS timer
    Throttled,
    /// Window hidden/minimized or panel hidden -> 0 FPS, epoch ticker parked
    Hidden,
}

impl LoopMode {
    fn label(self) -> &'static str {
        match self {
            LoopMode::Active => "ACTIVE (60fps vsync)",
            LoopMode::Throttled => "THROTTLED (unfocused, 2fps)",
            LoopMode::Hidden => "HIDDEN (paused, 0fps)",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct CliConfig {
    headless_verify: bool,
    forced_mode: Option<LoopMode>,
    duration_secs: Option<u64>,
}

impl CliConfig {
    fn parse() -> Self {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mut cfg = Self {
            headless_verify: false,
            forced_mode: None,
            duration_secs: None,
        };
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--headless-verify" => cfg.headless_verify = true,
                "--benchmark-mode" => {
                    i += 1;
                    if let Some(m) = args.get(i) {
                        cfg.forced_mode = match m.as_str() {
                            "active" => Some(LoopMode::Active),
                            "throttled" => Some(LoopMode::Throttled),
                            "hidden" => Some(LoopMode::Hidden),
                            other => {
                                eprintln!("Unknown --benchmark-mode '{other}' (expected active|throttled|hidden)");
                                std::process::exit(2);
                            }
                        };
                    }
                }
                "--duration" => {
                    i += 1;
                    if let Some(s) = args.get(i) {
                        cfg.duration_secs = s.parse().ok();
                    }
                }
                other => {
                    eprintln!("Unknown argument: {other}");
                    eprintln!("Usage: poc-gpui-canvas [--headless-verify] [--benchmark-mode active|throttled|hidden] [--duration SECS]");
                    std::process::exit(2);
                }
            }
            i += 1;
        }
        cfg
    }
}

fn map_key_code(key: &str) -> Option<u32> {
    match key {
        "left" | "a" | "A" => Some(1),
        "right" | "d" | "D" => Some(2),
        "up" | "w" | "W" => Some(3),
        "down" | "s" | "S" => Some(4),
        "space" | " " => Some(5),
        _ => None,
    }
}

struct SharedMetrics {
    renders: u64,
    wasm_ticks: u64,
    throttle_wakeups: u64,
    total_wasm_us: u64,
    last_cmd_count: usize,
    epoch_interrupts: u64,
}

struct CanvasPoCView {
    host: WasmCanvasHost,
    focus_handle: FocusHandle,
    canvas_bounds: Rc<RefCell<Bounds<gpui::Pixels>>>,
    last_cmds: Vec<DrawCmd>,
    last_tick_at: Instant,
    window_visible: bool,
    window_active: bool,
    panel_hidden: bool,
    forced_mode: Option<LoopMode>,
    last_status: String,
    throttle_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    metrics: Rc<RefCell<SharedMetrics>>,
}

impl CanvasPoCView {
    fn new(
        forced_mode: Option<LoopMode>,
        metrics: Rc<RefCell<SharedMetrics>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let host = WasmCanvasHost::new().expect("failed to initialize WasmCanvasHost");
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        let window_visible = window.is_visible();
        let window_active = window.is_window_active();

        let sub_act = cx.observe_window_activation(window, |this, window, cx| {
            this.window_active = window.is_window_active();
            this.sync_loop_state(cx);
            cx.notify();
        });

        let sub_vis = cx.observe_window_visibility(window, |this, vis, _window, cx| {
            this.window_visible = matches!(vis, WindowVisibility::Visible);
            this.sync_loop_state(cx);
            cx.notify();
        });

        let mut view = Self {
            host,
            focus_handle,
            canvas_bounds: Rc::new(RefCell::new(Bounds::default())),
            last_cmds: Vec::new(),
            last_tick_at: Instant::now(),
            window_visible,
            window_active,
            panel_hidden: false,
            forced_mode,
            last_status: "Ready".to_string(),
            throttle_task: None,
            _subscriptions: vec![sub_act, sub_vis],
            metrics,
        };
        view.sync_loop_state(cx);
        view
    }

    fn effective_mode(&self) -> LoopMode {
        if let Some(m) = self.forced_mode {
            return m;
        }
        if !self.window_visible || self.panel_hidden {
            LoopMode::Hidden
        } else if !self.window_active {
            LoopMode::Throttled
        } else {
            LoopMode::Active
        }
    }

    fn sync_loop_state(&mut self, cx: &mut Context<Self>) {
        let mode = self.effective_mode();
        match mode {
            LoopMode::Active => {
                self.throttle_task = None;
                self.host.set_ticker_active(true);
                self.last_tick_at = Instant::now();
            }
            LoopMode::Throttled => {
                // Keep epoch ticker active only during ticks or low-duty; here active during throttled ticks.
                self.host.set_ticker_active(true);
                if self.throttle_task.is_none() {
                    self.throttle_task = Some(cx.spawn(async move |this, cx| loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                        let keep_going = this
                            .update(cx, |view, cx| {
                                if view.effective_mode() == LoopMode::Throttled {
                                    view.metrics.borrow_mut().throttle_wakeups += 1;
                                    cx.notify();
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }));
                }
            }
            LoopMode::Hidden => {
                self.throttle_task = None;
                // Park the epoch ticker thread so hidden extensions use ~0% CPU.
                self.host.set_ticker_active(false);
            }
        }
    }

    fn canvas_local(&self, window_pos: gpui::Point<gpui::Pixels>) -> (f32, f32) {
        let b = *self.canvas_bounds.borrow();
        let x: f32 = (window_pos.x - b.origin.x).into();
        let y: f32 = (window_pos.y - b.origin.y).into();
        (x, y)
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if key.eq_ignore_ascii_case("q") || key == "escape" {
            cx.quit();
            return;
        }
        if key.eq_ignore_ascii_case("h") {
            self.panel_hidden = !self.panel_hidden;
            self.last_status = if self.panel_hidden {
                "Panel hidden (0 FPS, epoch ticker parked)".to_string()
            } else {
                "Panel restored".to_string()
            };
            self.sync_loop_state(cx);
            cx.notify();
            return;
        }
        if key.eq_ignore_ascii_case("e") {
            let (elapsed, interrupted) = self.host.trigger_stall_and_recover();
            self.metrics.borrow_mut().epoch_interrupts = self.host.epoch_interrupts;
            self.last_status = format!(
                "Epoch stall test: {} in {:.2} ms (total interrupts: {})",
                if interrupted {
                    "INTERRUPTED (Trap::Interrupt)"
                } else {
                    "NOT INTERRUPTED"
                },
                elapsed.as_secs_f64() * 1000.0,
                self.host.epoch_interrupts
            );
            cx.notify();
            return;
        }
        if let Some(code) = map_key_code(key) {
            if let Err(err) = self.host.on_key(code, true) {
                self.last_status = format!("WASM on_key error: {err:#}");
            } else if code == 5 {
                self.last_status = format!(
                    "Reset square (host.log calls: {})",
                    self.host.host_logs().len()
                );
            }
            cx.notify();
        }
    }

    fn handle_key_up(&mut self, event: &KeyUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(code) = map_key_code(event.keystroke.key.as_str()) {
            let _ = self.host.on_key(code, false);
            cx.notify();
        }
    }

    fn handle_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if self.effective_mode() != LoopMode::Active {
            return;
        }
        let (x, y) = self.canvas_local(event.position);
        let _ = self.host.on_pointer(1, x, y);
    }

    fn handle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        if self.effective_mode() == LoopMode::Hidden {
            return;
        }
        let (x, y) = self.canvas_local(event.position);
        let _ = self.host.on_pointer(2, x, y);
        self.last_status = format!("Warped square to ({x:.0}, {y:.0})");
        cx.notify();
    }

    fn handle_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if self.effective_mode() == LoopMode::Hidden {
            return;
        }
        let (x, y) = self.canvas_local(event.position);
        let _ = self.host.on_pointer(3, x, y);
    }
}

impl Render for CanvasPoCView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.effective_mode();
        let now = Instant::now();
        let dt_ms = (now - self.last_tick_at).as_secs_f32() * 1000.0;
        self.last_tick_at = now;

        let bounds_snapshot = *self.canvas_bounds.borrow();
        let mut cw: f32 = bounds_snapshot.size.width.into();
        let mut ch: f32 = bounds_snapshot.size.height.into();
        if cw < 100.0 || ch < 100.0 {
            cw = 860.0;
            ch = 540.0;
        }

        if mode != LoopMode::Hidden {
            match self.host.tick(dt_ms, cw, ch) {
                Ok(cmds) => {
                    let mut m = self.metrics.borrow_mut();
                    m.wasm_ticks += 1;
                    m.total_wasm_us += self.host.last_tick_us;
                    m.last_cmd_count = cmds.len();
                    self.last_cmds = cmds;
                }
                Err(err) => {
                    self.last_status = format!("WASM tick error: {err:#}");
                }
            }
        }
        self.metrics.borrow_mut().renders += 1;

        if mode == LoopMode::Active {
            window.request_animation_frame();
        }

        let cmds_for_paint = self.last_cmds.clone();
        let bounds_cell = Rc::clone(&self.canvas_bounds);

        let status_line = format!(
            "Mode: {}  |  WASM tick: {} µs  |  Cmds: {}  |  Ticks: {}  |  {}",
            mode.label(),
            self.host.last_tick_us,
            self.last_cmds.len(),
            self.host.total_ticks,
            self.last_status
        );

        let body = if mode == LoopMode::Hidden {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(0x0f172a))
                .text_color(rgb(0x94a3b8))
                .child("Canvas paused (Hidden / 0 FPS, WASM epoch ticker parked). Press H to resume.")
                .into_any_element()
        } else {
            canvas(
                move |bounds, _window, _cx| {
                    *bounds_cell.borrow_mut() = bounds;
                },
                move |bounds, (), window, cx| {
                    paint_commands(bounds, &cmds_for_paint, window, cx);
                },
            )
            .size_full()
            .into_any_element()
        };

        div()
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x0b1120))
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_key_up(cx.listener(Self::handle_key_up))
            .child(
                div()
                    .h(px(34.0))
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .bg(rgb(0x1e293b))
                    .text_color(rgb(0xe2e8f0))
                    .text_size(px(12.0))
                    .child(status_line),
            )
            .child(
                div()
                    .flex_1()
                    .size_full()
                    .on_mouse_move(cx.listener(Self::handle_mouse_move))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
                    .child(body),
            )
    }
}

/// Read process CPU time (user + sys) in milliseconds from /proc/self/stat on Linux.
#[cfg(target_os = "linux")]
fn read_proc_cpu_ms() -> Option<(f64, f64)> {
    let content = std::fs::read_to_string("/proc/self/stat").ok()?;
    let rparen = content.rfind(')')?;
    let fields: Vec<&str> = content[rparen + 2..].split_whitespace().collect();
    // After ')': field 11 = utime, field 12 = stime (in clock ticks, typically 100 Hz on Linux)
    let utime: f64 = fields.get(11)?.parse().ok()?;
    let stime: f64 = fields.get(12)?.parse().ok()?;
    let ticks_per_sec = 100.0;
    Some((utime / ticks_per_sec * 1000.0, stime / ticks_per_sec * 1000.0))
}

#[cfg(not(target_os = "linux"))]
fn read_proc_cpu_ms() -> Option<(f64, f64)> {
    None
}

fn run_headless_verify() -> anyhow::Result<()> {
    println!("=== poc-gpui-canvas: Headless WASM + Epoch Verification ===");
    let mut host = WasmCanvasHost::new()?;

    // 1. Initial tick -> verify all 4 primitive types
    let cmds0 = host.tick(16.6, 860.0, 540.0)?;
    let (mut rects, mut circles, mut lines, mut texts) = (0, 0, 0, 0);
    for c in &cmds0 {
        match c {
            DrawCmd::Rect { .. } => rects += 1,
            DrawCmd::Circle { .. } => circles += 1,
            DrawCmd::Line { .. } => lines += 1,
            DrawCmd::Text { .. } => texts += 1,
        }
    }
    println!(
        "[1] Initial tick: {} cmds (Rect={rects}, Circle={circles}, Line={lines}, Text={texts}) in {} µs",
        cmds0.len(),
        host.last_tick_us
    );
    assert!(rects >= 3 && circles >= 1 && lines >= 2 && texts >= 2);

    // 2. Keyboard input moves player square
    let initial_player_x = cmds0
        .iter()
        .rev()
        .find_map(|c| match c {
            DrawCmd::Rect { x, w, .. } if (*w - 48.0).abs() < 0.1 => Some(*x),
            _ => None,
        })
        .expect("player rect not found");

    host.on_key(2, true)?; // Right / D
    let cmds1 = host.tick(50.0, 860.0, 540.0)?;
    host.on_key(2, false)?;
    let moved_player_x = cmds1
        .iter()
        .rev()
        .find_map(|c| match c {
            DrawCmd::Rect { x, w, .. } if (*w - 48.0).abs() < 0.1 => Some(*x),
            _ => None,
        })
        .expect("player rect not found");
    println!(
        "[2] Keyboard input (Right/D, 50ms): player_x {:.1} -> {:.1}",
        initial_player_x, moved_player_x
    );
    assert!(moved_player_x > initial_player_x + 5.0);

    // 3. Mouse click warps player & adds target circle + aiming line
    host.on_pointer(2, 500.0, 300.0)?;
    let cmds2 = host.tick(16.6, 860.0, 540.0)?;
    let warped_x = cmds2
        .iter()
        .rev()
        .find_map(|c| match c {
            DrawCmd::Rect { x, w, .. } if (*w - 48.0).abs() < 0.1 => Some(*x),
            _ => None,
        })
        .expect("player rect not found");
    println!(
        "[3] Pointer click (500, 300): player_x={:.1} (expected ~476.0), total cmds={}",
        warped_x,
        cmds2.len()
    );
    assert!((warped_x - 476.0).abs() < 1.0);

    // 4. Space reset invokes capability-gated host.log
    host.on_key(5, true)?;
    println!(
        "[4] Space reset -> host.log captured: {:?}",
        host.host_logs()
    );
    assert_eq!(host.host_logs(), &["player reset".to_string()]);

    // 5. 1,000-frame tick throughput benchmark
    let t0 = Instant::now();
    for _ in 0..1000 {
        let _ = host.tick(16.6, 860.0, 540.0)?;
    }
    let elapsed_1k = t0.elapsed();
    println!(
        "[5] 1,000 WASM tick() + decode calls: {:.2} ms ({:.2} µs/frame)",
        elapsed_1k.as_secs_f64() * 1000.0,
        elapsed_1k.as_secs_f64() * 1_000_000.0 / 1000.0
    );

    // 6. Epoch-based per-frame deadline interruption test
    let (stall_elapsed, interrupted) = host.trigger_stall_and_recover();
    println!(
        "[6] Epoch deadline stall test (budget={}ms): interrupted={} in {:.2} ms",
        wasm_host::FRAME_EPOCH_DEADLINE_MS,
        interrupted,
        stall_elapsed.as_secs_f64() * 1000.0
    );
    assert!(interrupted);

    // Verify recovery after trap
    let cmds_after = host.tick(16.6, 860.0, 540.0)?;
    println!(
        "[7] Post-interrupt recovery tick: {} cmds in {} µs -> PASS",
        cmds_after.len(),
        host.last_tick_us
    );
    assert!(cmds_after.len() >= 8);

    Ok(())
}

fn main() {
    let cli = CliConfig::parse();
    if cli.headless_verify {
        if let Err(err) = run_headless_verify() {
            eprintln!("Headless verification failed: {err:#}");
            std::process::exit(1);
        }
        return;
    }

    let metrics = Rc::new(RefCell::new(SharedMetrics {
        renders: 0,
        wasm_ticks: 0,
        throttle_wakeups: 0,
        total_wasm_us: 0,
        last_cmd_count: 0,
        epoch_interrupts: 0,
    }));
    let metrics_for_window = Rc::clone(&metrics);
    let forced_mode = cli.forced_mode;
    let duration_secs = cli.duration_secs;

    gpui_platform::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(900.0), px(620.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("SAME GPUI Canvas PoC (WASM Draw Commands)".into()),
                ..Default::default()
            }),
            ..Default::default()
        };

        let metrics_clone = Rc::clone(&metrics_for_window);
        cx.open_window(options, move |window, cx| {
            cx.new(|cx| CanvasPoCView::new(forced_mode, metrics_clone, window, cx))
        })
        .expect("failed to open GPUI canvas window");

        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        if let Some(secs) = duration_secs {
            let metrics_report = Rc::clone(&metrics_for_window);
            let mode_label = forced_mode
                .map(|m| format!("{m:?}"))
                .unwrap_or_else(|| "Auto".to_string());
            cx.spawn(async move |cx| {
                // Warmup 1s so window creation & shader compile don't skew steady-state CPU
                cx.background_executor()
                    .timer(Duration::from_secs(1))
                    .await;
                let cpu_start = read_proc_cpu_ms();
                let wall_start = Instant::now();
                let ticks_start = metrics_report.borrow().wasm_ticks;
                let renders_start = metrics_report.borrow().renders;

                cx.background_executor()
                    .timer(Duration::from_secs(secs))
                    .await;

                let wall_ms = wall_start.elapsed().as_secs_f64() * 1000.0;
                let cpu_end = read_proc_cpu_ms();
                let m = metrics_report.borrow();
                let delta_ticks = m.wasm_ticks - ticks_start;
                let delta_renders = m.renders - renders_start;
                let avg_wasm_us = if m.wasm_ticks > 0 {
                    m.total_wasm_us as f64 / m.wasm_ticks as f64
                } else {
                    0.0
                };
                if let (Some((u0, s0)), Some((u1, s1))) = (cpu_start, cpu_end) {
                    let du = u1 - u0;
                    let ds = s1 - s0;
                    let total_cpu_ms = du + ds;
                    let cpu_pct = (total_cpu_ms / wall_ms) * 100.0;
                    println!(
                        "BENCHMARK mode={mode_label} wall_s={:.2} renders={delta_renders} wasm_ticks={delta_ticks} throttle_wakeups={} fps={:.1} avg_wasm_us={:.1} user_ms={du:.0} sys_ms={ds:.0} cpu_pct={cpu_pct:.2}%",
                        wall_ms / 1000.0,
                        m.throttle_wakeups,
                        delta_renders as f64 / (wall_ms / 1000.0),
                        avg_wasm_us,
                    );
                } else {
                    println!(
                        "BENCHMARK mode={mode_label} wall_s={:.2} renders={delta_renders} wasm_ticks={delta_ticks} fps={:.1} avg_wasm_us={:.1}",
                        wall_ms / 1000.0,
                        delta_renders as f64 / (wall_ms / 1000.0),
                        avg_wasm_us,
                    );
                }
                let _ = cx.update(|cx| cx.quit());
            })
            .detach();
        }

        cx.activate(true);
    });
}
