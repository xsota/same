#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod brand;
mod i18n;
mod theme;
mod updater;
mod workspace_fs;

use app::SameAppView;
use gpui::{px, size, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions};
use gpui_component::{Root, TitleBar};
use gpui_kit_assets::Assets;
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

    let first_arg = args.get(1).cloned();
    if matches!(first_arg.as_deref(), Some("--version" | "-V")) {
        println!("same {}", updater::display_version());
        return;
    }
    let initial_dir = first_arg.map(PathBuf::from);

    gpui_platform::application()
        .with_assets(Assets)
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
    rt.block_on(same_mcp::serve_profile_stdio(&profile_id, &db_path))
}
