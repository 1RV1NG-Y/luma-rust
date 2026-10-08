mod input;
mod ui;

use anyhow::{Context, Result, bail};
use gpui::{
    App, Application, Bounds, SharedString, TitlebarOptions, WindowBounds, WindowDecorations,
    WindowOptions, prelude::*, px, size,
};
use luma_rust::{
    catalog::Catalog,
    imaging,
    service::{Command, Service},
};
use std::path::PathBuf;

fn main() -> Result<()> {
    env_logger::init();
    let (mut data, mut cache) = imaging::default_paths()?;
    let mut folders = Vec::new();
    let mut import = None;
    let mut headless = false;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--data-dir") => {
                data = PathBuf::from(args.next().context("--data-dir requires a path")?);
                cache = data.join("thumbnails");
            }
            Some("--import") => {
                import = Some(PathBuf::from(
                    args.next()
                        .context("--import requires a SQLite catalog path")?,
                ))
            }
            Some("--scan-only") => headless = true,
            Some("--help" | "-h") => {
                println!(
                    "Luma · Rust + GPUI prototype\n\nUsage: luma-rust [--data-dir DIR] [--import PYTHON.sqlite3] [--scan-only] [FOLDER…]\n\n--import copies a Python catalog into an empty, separate Rust catalog.\n--scan-only scans folders and prints the catalog summary without opening a window.\n\nKeys: Ctrl+O add folder · Ctrl+F search · arrows navigate viewer · Esc close\n      F favorite · +/− zoom · 0 fit · drag to pan"
                );
                return Ok(());
            }
            Some(s) if s.starts_with('-') => bail!("Unknown option: {s}"),
            _ => folders.push(PathBuf::from(arg)),
        }
    }
    let database = data.join("library.sqlite3");
    if headless {
        let mut catalog = Catalog::open(&database)?;
        if let Some(path) = import {
            catalog.import_snapshot(&path)?;
        }
        for root in folders {
            let (found, skipped) = catalog.scan(&root, |_| {})?;
            println!("{}: {found} indexed, {skipped} skipped", root.display());
        }
        let summary = catalog.overview()?;
        println!(
            "{} photos · {} favorites · {} folders · {} albums",
            summary.total,
            summary.favorites,
            summary.libraries.len(),
            summary.albums.len()
        );
        return Ok(());
    }
    let service = Service::start(database, cache);
    if let Some(path) = import {
        service.commands.send(Command::Import(path))?;
    }
    for root in folders {
        service.commands.send(Command::Scan(root))?;
    }
    Application::new().run(move |cx: &mut App| {
        input::TextInput::bind(cx);
        ui::bind(cx);
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(1280.), px(840.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(SharedString::from("Luma Rust")),
                    ..Default::default()
                }),
                app_id: Some("luma-rust".into()),
                window_decorations: Some(WindowDecorations::Client),
                window_min_size: Some(size(px(800.), px(540.))),
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| ui::Gallery::new(service, window, cx)),
        )
        .expect("open Luma window");
        cx.activate(true);
    });
    Ok(())
}
