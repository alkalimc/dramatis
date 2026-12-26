//! Sermo launches a terminal session or the desktop app on the main thread.
//! The window, the tray and the engine behind the `api` seam run in one
//! process that opens no port. Closing the window keeps the tray running. On macOS
//! the Dock remains available if the system has hidden the menu bar item.
//!
//! Startup opens the corpus from `$SERMO_FOLIO`, else the one chosen in the
//! window, else the newest `.folio` in `$SERMO_HOME` (default `~/.sermo`), else the window asks for a file and the home
//! remembers the choice. Debug builds load the UI from the Vite dev server (`devUrl`); builds
//! with the `custom-protocol` feature (what `tauri build` enables) embed `frontend/ui/dist`, which
//! must be built first. See the README's "Desktop app" section. A debug build also sends a
//! sample notification at startup when `$SERMO_NOTIFY_TEST` is set (see `banner::preview`).

mod banner;
#[cfg(any(target_os = "macos", windows, test))]
mod grid;
mod launch;
mod native;
mod picker;
mod presence;
mod shell;

#[cfg(target_os = "macos")]
use tauri::RunEvent;
use tauri::{Manager, WindowEvent};

fn main() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    if picker::run_panel()? {
        return Ok(());
    }
    if let Some(terminal) = launch::terminal() {
        return terminal.run(env!("CARGO_PKG_NAME"));
    }
    desktop();
    Ok(())
}

fn desktop() {
    let bindings = sermo::builder();
    let commands = bindings.invoke_handler();
    let desktop_commands: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool =
        tauri::generate_handler![shell::set_native_locale, picker::pick_image];
    let builder = tauri::Builder::default();
    // The menu bar is macOS's; elsewhere it would sit inside the window.
    #[cfg(target_os = "macos")]
    let builder = builder.menu(shell::app_menu);
    builder
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        // The placeholder until `shell::start` opens the real engine.
        .manage(sermo::Handle::new(api::Stub))
        .invoke_handler(move |invoke| match invoke.message.command() {
            "set_native_locale" | "pick_image" => desktop_commands(invoke),
            _ => commands(invoke),
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                shell::hide(window.app_handle());
            }
            WindowEvent::Focused(true) => shell::seen(window.app_handle()),
            _ => {}
        })
        .setup(move |app| {
            bindings.mount_events(app)?;
            shell::start(app)
        })
        .build(tauri::generate_context!())
        .expect("the app failed to start")
        .run(|app, event| {
            // Clicking the Dock icon brings the hidden window back.
            #[cfg(target_os = "macos")]
            if let RunEvent::Reopen { .. } = event {
                shell::show(app);
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app, event);
        });
}
