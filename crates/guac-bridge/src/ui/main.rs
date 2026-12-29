#![cfg_attr(windows, windows_subsystem = "windows")]

mod controls;
mod field;
mod form;
mod manager;
#[cfg(unix)]
mod tray;

use anyhow::{Context as _, Result};
use gpui::{
    App, Bounds, DevicePixels, QuitMode, RenderImage, SvgSize, WindowBounds, WindowOptions,
    prelude::*, px, size,
};
use guac_bridge::desktop;
use manager::Manager;
use std::sync::Arc;

fn main() -> Result<()> {
    let arg = std::env::args().nth(1);
    if matches!(arg.as_deref(), Some("--version" | "-V")) {
        println!("guac-bridge-ui {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    #[cfg(windows)]
    let _lock = {
        use std::{fs::OpenOptions, os::windows::process::CommandExt, process::Command};
        // Direct launches also go through the native host so it owns the UI's
        // process handle and can close it reliably during updates.
        if arg.as_deref() != Some("--tray-hosted") {
            Command::new(std::env::current_exe()?.with_file_name("guac-bridge.exe"))
                .arg("ui")
                .creation_flags(0x08000000)
                .spawn()?;
            return Ok(());
        }
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(desktop::data_directory()?.join("manager.lock"))?;
        lock.try_lock()
            .context("The bridge manager is already open")?;
        lock
    };

    #[cfg(unix)]
    let background = arg.as_deref() == Some("--background");
    #[cfg(unix)]
    let Some(host) = desktop::ManagerHost::claim(background)? else {
        return Ok(());
    };

    gpui_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            let renderer = cx.svg_renderer();
            let svg = renderer
                .parse_svg(include_bytes!("../../assets/frog.svg"))
                .expect("bundled frog SVG");
            let logo = renderer
                .render_parsed(
                    &svg,
                    SvgSize::Size(size(DevicePixels(64), DevicePixels(64))),
                )
                .expect("bundled frog icon");
            #[cfg(unix)]
            tray::run(host, background, logo, cx);
            #[cfg(windows)]
            show(logo, false, cx);
        });
    Ok(())
}

fn show(logo: Arc<RenderImage>, confirm_all: bool, cx: &mut App) {
    if let Some(window) = cx.windows().iter().find_map(|w| w.downcast::<Manager>()) {
        let _ = window.update(cx, |view, window, cx| {
            window.activate_window();
            if confirm_all {
                view.ask_all(window, cx);
            }
        });
        cx.activate(true);
        return;
    }
    let bounds = Bounds::centered(None, size(px(992.), px(680.)), cx);
    let opening = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(750.), px(500.))),
            app_id: Some("guac-bridge".into()),
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title(&desktop::title());
            cx.new(|cx| Manager::new(logo, confirm_all, window, cx))
        },
    );
    cx.spawn(
        async move |cx| match opening.await.context("Cannot open the bridge manager") {
            Ok(_) => cx.update(|cx| cx.activate(true)),
            Err(error) => {
                eprintln!("{error:#}");
                cx.update(|cx| cx.quit());
            }
        },
    )
    .detach();
}
