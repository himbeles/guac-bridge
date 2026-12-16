//! GPUI owns the main event loop. KSNI runs over D-Bus without a GTK event
//! loop on Linux. macOS status items must stay on the main thread.
use anyhow::{Context as _, Result};
use gpui::{App, QuitMode, RenderImage};
use guac_bridge::desktop::{ManagerHost, ManagerRequest};
use std::{sync::Arc, time::Duration};
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

fn create(logo: &RenderImage) -> Result<TrayIcon> {
    let mut rgba = logo.as_bytes(0).context("No tray image")?.to_owned();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    } // GPUI stores BGRA.
    let size = logo.size(0);
    let icon = Icon::from_rgba(rgba, size.width.0 as u32, size.height.0 as u32)?;
    let menu = Menu::new();
    menu.append_items(&[
        &MenuItem::with_id("open", "Open bridge manager", true, None),
        &MenuItem::with_id("stop", "Stop All…", true, None),
        &PredefinedMenuItem::separator(),
        &MenuItem::with_id("quit", "Exit tray (keep bridges running)", true, None),
    ])?;
    Ok(TrayIconBuilder::new()
        .with_tooltip("Guac Bridge")
        .with_icon(icon)
        .with_menu(Box::new(menu))
        .build()?)
}

pub fn run(host: ManagerHost, background: bool, logo: Arc<RenderImage>, cx: &mut App) {
    let tray = match create(&logo) {
        Ok(tray) => {
            cx.set_quit_mode(QuitMode::Explicit);
            Some(tray)
        }
        Err(error) => {
            eprintln!("Tray unavailable: {error:#}");
            if background {
                cx.quit();
                return;
            }
            None
        }
    };
    if !background {
        super::show(logo.clone(), false, cx);
    }
    cx.spawn(async move |cx| {
        let _tray = tray;
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let mut raise = false;
            let mut stop = false;
            let mut quit = false;
            while let Ok(Some(message)) = host.next_request() {
                match message {
                    ManagerRequest::Show => raise = true,
                    ManagerRequest::Quit => quit = true,
                }
            }
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                match event.id.as_ref() {
                    "open" => raise = true,
                    "stop" => stop = true,
                    "quit" => quit = true,
                    _ => {}
                }
            }
            while let Ok(event) = TrayIconEvent::receiver().try_recv() {
                if matches!(
                    event,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    }
                ) {
                    raise = true;
                }
            }
            if quit {
                cx.update(|cx| cx.quit());
                break;
            }
            if raise || stop {
                cx.update(|cx| super::show(logo.clone(), stop, cx));
            }
        }
    })
    .detach();
}
