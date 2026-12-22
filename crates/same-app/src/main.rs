#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod assets;
mod brand;
mod i18n;
mod native_extensions;
mod theme;
mod updater;
mod workspace_fs;

use app::SameAppView;
use gpui::{px, size, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions};
use gpui_component::{Root, TitleBar};
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("mcp")
        && args.get(2).map(String::as_str) == Some("serve")
    {
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_env_filter(
                EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
            )
            .init();
        if let Err(err) = run_mcp_serve_cli(&args[3..]) {
            eprintln!("same mcp serve failed: {err:#}");
            std::process::exit(1);
        }
        return;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    // Older macOS versions pass a process serial number (`-psn_0_12345`)
    // to apps opened from Finder; it is not a project path.
    let first_arg = args.get(1).cloned().filter(|a| !a.starts_with("-psn_"));
    if matches!(first_arg.as_deref(), Some("--version" | "-V")) {
        println!("same {}", updater::display_version());
        return;
    }
    #[cfg(target_os = "macos")]
    prepare_gui_launch_environment();
    let initial_dir = first_arg.map(PathBuf::from);

    gpui_platform::application()
        .with_assets(assets::AppAssets)
        .run(move |cx| {
            gpui_component::init(cx);
            app::bind_keys(cx);

            let bounds = Bounds::centered(None, size(px(1360.0), px(860.0)), cx);
            // Hide the OS title bar and draw our own (see `render_title_bar`),
            // like Codex / Claude desktop. The title is still set for the
            // taskbar and Alt+Tab.
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(880.0), px(560.0))),
                icon: brand::window_icon(),
                titlebar: Some(TitlebarOptions {
                    title: Some("SAME — Shared Agentic Multi-provider Environment".into()),
                    ..TitleBar::title_bar_options()
                }),
                ..TitleBar::window_options()
            };

            cx.open_window(options, |window, cx| {
                let view = cx.new(|cx| {
                    SameAppView::new(initial_dir, window, cx).expect("Failed to initialize SAME")
                });
                cx.new(|cx| Root::new(view, window, cx))
            })
            .expect("Failed to open SAME window");
            // Closing the last window quits the app (and stops its agents).
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            cx.activate(true);
        });
}

/// Makes a launch from Finder, the Dock, Spotlight or Launchpad behave like
/// one from a terminal. launchd starts GUI apps with a minimal environment
/// (`PATH=/usr/bin:/bin:/usr/sbin:/sbin`) in `/`, so CLIs installed with
/// Homebrew, npm or version managers, and variables exported in shell
/// profiles, would be missing for agents and MCP servers.
///
/// Runs before any other thread exists, since it changes the process
/// environment. A failure only logs a warning; the app still starts.
#[cfg(target_os = "macos")]
fn prepare_gui_launch_environment() {
    use std::io::IsTerminal;

    // Launched from a terminal: the environment is already the user's.
    let from_terminal = std::io::stdin().is_terminal() || std::io::stdout().is_terminal();
    let opted_out = std::env::var_os("SAME_SKIP_LOGIN_SHELL_ENV").is_some();
    if !from_terminal && !opted_out {
        match same_agent::exec::import_login_shell_env(std::time::Duration::from_secs(10)) {
            // Names and counts only: values may hold secrets.
            Some(env) => tracing::info!(
                shell = %env.shell,
                path_updated = env.path_updated,
                vars_set = env.vars_set,
                "Imported login shell environment"
            ),
            None => tracing::warn!(
                "Could not read the login shell environment; agents may not find CLIs installed outside the system PATH"
            ),
        }
    }

    // Finder starts apps in `/`; fall back to the home folder for anything
    // that defaults to the working directory.
    let cwd_is_root = std::env::current_dir()
        .map(|d| d.parent().is_none())
        .unwrap_or(true);
    if cwd_is_root {
        if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            let _ = std::env::set_current_dir(home);
        }
    }
}

fn run_mcp_serve_cli(args: &[String]) -> anyhow::Result<()> {
    let mut profile_id: Option<String> = None;
    let mut db_path: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                i += 1;
                profile_id = args.get(i).cloned();
            }
            "--db" => {
                i += 1;
                db_path = args.get(i).map(PathBuf::from);
            }
            other => {
                anyhow::bail!("Unknown argument for `same mcp serve`: {other}");
            }
        }
        i += 1;
    }
    let profile_id =
        profile_id.ok_or_else(|| anyhow::anyhow!("Missing required --profile <profile-id>"))?;
    let db_path = match db_path {
        Some(p) => p,
        None => same_core::AppPaths::resolve()?.db_file,
    };
    let rt = tokio::runtime::Runtime::new()?;
    let storage = std::sync::Arc::new(same_core::Storage::open_with(
        &db_path,
        native_extensions::storage_extensions(),
    )?);
    let mut tools = native_extensions::native_tools();
    if let Ok(bridge) = same_ext_wasm::WasmMcpBridge::for_storage(std::sync::Arc::clone(&storage)) {
        tools.register_dynamic(bridge);
    }
    rt.block_on(same_mcp::serve_profile_stdio(&profile_id, storage, tools))
}
