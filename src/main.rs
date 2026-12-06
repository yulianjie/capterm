#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod bot;
mod config;
mod credentials;
mod file_text;
mod folder_picker;
mod local;
#[cfg(feature = "memstat")]
mod memstat;
mod platform;
mod rdp;
mod shortcuts;
mod ssh;
mod telnet;
mod terminal;
mod updates;
mod vnc;
mod workbench;

#[cfg(feature = "memstat")]
#[global_allocator]
static ALLOCATOR: memstat::CountingAllocator = memstat::CountingAllocator;

fn main() {
    #[cfg(feature = "memstat")]
    memstat::start_reporter();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx| {
            cx.set_app_identity("io.github.yulianjie.capterm", "CapTerm");
            gpui_kit::init(cx);
            terminal::init(cx);
            workbench::open(cx);
        });
}
