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

pub fn run() -> anyhow::Result<()> {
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
    let bindings = builder();
    let builder = tauri::Builder::default();
    // The menu bar is macOS's; elsewhere it would sit inside the window.
    #[cfg(target_os = "macos")]
    let builder = builder.menu(shell::app_menu);
    builder
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(bindings.invoke_handler())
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

/// Command and event registration for the app, and the source of the TypeScript export.
fn builder() -> tauri_specta::Builder<tauri::Wry> {
    tauri_specta::Builder::<tauri::Wry>::new()
        .commands(commands::collect())
        // The UI and mock both consume tagged success and failure values.
        .error_handling(tauri_specta::ErrorHandlingMode::Result)
        .events(events::collect())
        // Types here serialize and deserialize alike; one TS name per type, not three.
        .disable_serde_phases()
}

/// Write the TypeScript bindings. Deterministic: same types, same bytes.
pub fn export_bindings(path: &std::path::Path) -> Result<(), specta_typescript::Error> {
    builder().export(
        specta_typescript::Typescript::default()
            .header("// Generated from the engine and desktop commands by `cargo test -p sermo`. Do not edit.\n"),
        path,
    )
}

mod commands {
    use api::Api;
    use api::{ApiResult, endpoints::*, types::*, views::*};

    macro_rules! handlers {
        ($($(#[$doc:meta])* fn $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
            $(
                $(#[$doc])*
                #[tauri::command]
                async fn $name(app: tauri::AppHandle, $($arg: $ty),*) -> ApiResult<$ret> {
                    crate::shell::current(&app)?.engine.$name($($arg),*).await
                }
            )*

            pub(super) fn collect() -> tauri_specta::Commands<tauri::Wry> {
                tauri_specta::collect_commands![
                    $($name,)*
                    crate::shell::set_native_locale,
                    crate::picker::pick_image,
                ]
            }
        };
    }

    api::visit_commands!(handlers);
}

mod events {
    use api::port::Event;
    use tauri_specta::Event as _;

    macro_rules! bindings {
        ($($name:ident),*) => {
            $(
                // The adapter owns the Tauri trait implementation. Keep serialization
                // and the exported payload definition identical to the engine's type.
                #[derive(Clone, serde::Serialize, tauri_specta::Event)]
                #[serde(transparent)]
                struct $name(api::events::$name);

                impl specta::Type for $name {
                    fn definition(types: &mut specta::Types) -> specta::datatype::DataType {
                        <api::events::$name as specta::Type>::definition(types)
                    }
                }
            )*

            pub(super) fn collect() -> tauri_specta::Events {
                tauri_specta::collect_events![$($name),*]
            }

            /// Deliver one engine event to the window as its typed Tauri event.
            pub fn emit<H: tauri::Emitter<tauri::Wry> + tauri::Manager<tauri::Wry>>(
                app: &H,
                event: Event,
            ) {
                let sent = match event {
                    $(Event::$name(value) => $name(value).emit(app),)*
                };
                if let Err(e) = sent {
                    eprintln!("sermo: could not deliver an event: {e}");
                }
            }
        };
    }

    api::visit_events!(bindings);
}
