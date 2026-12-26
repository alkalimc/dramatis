//! The desktop adapter for the transport-independent command and event contracts.

use std::sync::{Arc, RwLock};

use api::Api;

pub use events::emit;

/// The implementation the app manages as Tauri state; every command forwards to it. It
/// can be replaced while the app runs (a different corpus was opened); commands already
/// in flight finish against the one they started with.
#[derive(Clone)]
pub struct Handle(Arc<RwLock<Arc<dyn Api>>>);

impl Handle {
    pub fn new(api: impl Api) -> Self {
        Self(Arc::new(RwLock::new(Arc::new(api))))
    }

    pub fn replace(&self, api: Arc<dyn Api>) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = api;
    }

    pub fn current(&self) -> Arc<dyn Api> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Command and event registration for the app, and the source of the TypeScript export.
pub fn builder() -> tauri_specta::Builder<tauri::Wry> {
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
        specta_typescript::Typescript::default().header(
            "// Generated from engine/crates/api by `cargo test -p dramatis`. Do not edit.\n",
        ),
        path,
    )
}

mod commands {
    use super::Handle;
    use api::{ApiResult, endpoints::*, types::*, views::*};

    macro_rules! handlers {
        ($($(#[$doc:meta])* fn $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
            $(
                $(#[$doc])*
                #[tauri::command]
                async fn $name(api: tauri::State<'_, Handle>, $($arg: $ty),*) -> ApiResult<$ret> {
                    api.current().$name($($arg),*).await
                }
            )*

            pub(super) fn collect() -> tauri_specta::Commands<tauri::Wry> {
                tauri_specta::collect_commands![$($name),*]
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
                    eprintln!("dramatis: could not deliver an event: {e}");
                }
            }
        };
    }

    api::visit_events!(bindings);
}
