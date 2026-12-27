#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
extern crate gpui_kit as gpui;

mod app;
mod brand;
mod database;
mod keys;
mod live;
mod remote_desktop;
mod terminal;
mod transfer;

use gpui_kit::component::TitleBar;

use gpui_kit::*;

fn main() {
    gpui_kit::application()
        .with_assets(brand::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            let bounds = Bounds::centered(None, size(px(1200.), px(760.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Pudu".into()),
                    ..TitleBar::title_bar_options()
                }),
                window_min_size: Some(size(px(900.), px(560.))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| app::Pudu::new(window, cx))
            })
            .detach_and_log_err(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
        });
}
