#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod config;
mod credentials;
mod file_text;
mod local;
mod platform;
mod rdp;
mod shortcuts;
mod ssh;
mod telnet;
mod terminal;
mod updates;
mod vnc;
mod workbench;

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx| {
            cx.set_app_identity("io.github.yulianjie.capterm", "CapTerm");
            gpui_kit::init(cx);
            terminal::init(cx);
            workbench::open(cx);
        });
}
