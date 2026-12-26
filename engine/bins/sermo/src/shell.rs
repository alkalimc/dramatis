//! What the app wires around the engine: the tray, notifications, the corpus picker and
//! the delivery of events to the window. The engine and its ports come from `runtime`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use api::Api;
use api::error::ApiResult;
use api::port;
use application::Engine;
use application::home::Home;
use runtime::{Options, Runtime};
#[cfg(target_os = "macos")]
use tauri::menu::{AboutMetadataBuilder, MenuItemKind, PredefinedMenuItem};
use tauri::menu::{CheckMenuItem, Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::DialogExt;

use crate::banner::{self, Banner};
#[cfg(any(target_os = "macos", windows))]
use crate::grid;
use crate::native::{Labels, Language};
use crate::presence;

/// How often idle conversations are wrapped up and due seeds looked at.
const TICK: Duration = Duration::from_secs(60);

// ---- the menu bar ----

/// The default menu bar with an About item that carries the credit: the name, version and
/// copyright, the author and the project page (the native panel shows only the credits
/// text).
#[cfg(target_os = "macos")]
pub fn app_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let info = api::views::AppInfo::current();
    let about = PredefinedMenuItem::about(
        app,
        None,
        Some(
            AboutMetadataBuilder::new()
                .name(Some("Sermo"))
                .version(Some(info.version.clone()))
                .copyright(app.config().bundle.copyright.clone())
                .authors(Some(vec![info.author.clone()]))
                .credits(Some(format!(
                    "by {} \u{b7} {}",
                    info.author, info.repository
                )))
                .website(Some(info.repository.clone()))
                .website_label(Some("github.com/alkalimc/sermo-chat"))
                .build(),
        ),
    )?;
    let menu = Menu::default(app)?;
    // The About item is the first of the app menu.
    if let Some(MenuItemKind::Submenu(sub)) = menu.items()?.into_iter().next() {
        sub.remove_at(0)?;
        sub.insert(&about, 0)?;
    }
    Ok(menu)
}

// ---- events and notifications ----

/// Everything the engine and the agent push goes to the window. A message from the host
/// or a person (an opening, a reply, a due item, a group line) also becomes one system
/// notification while the window is hidden or not in front.
struct AppSink {
    app: AppHandle,
    engine: Mutex<Weak<Engine>>,
}

/// State that outlives a reopened corpus: the ids already notified, and how many arrivals
/// nobody has looked at yet (the tray's number).
#[derive(Default)]
struct Arrivals {
    recent: Mutex<presence::Recent>,
    unseen: AtomicU32,
}

impl AppSink {
    fn deliver(&self, event: port::Event) {
        // The `Notification` event the agent sends for an opening is not used: the same
        // line arrives as a message, which covers every kind of arrival once.
        if let port::Event::MessageAdded(added) = &event {
            self.notify(&added.message);
        }
        if let port::Event::AwayChanged(changed) = &event {
            show_away(&self.app, changed.away);
        }
        crate::events::emit(&self.app, event);
    }

    fn notify(&self, m: &api::views::Message) {
        if matches!(m.author, api::types::Author::User) {
            return;
        }
        let window = self.app.get_webview_window("main");
        let flag = |f: Option<bool>| f.unwrap_or(false);
        let (visible, focused) = (
            flag(window.as_ref().and_then(|w| w.is_visible().ok())),
            flag(window.as_ref().and_then(|w| w.is_focused().ok())),
        );
        if !presence::unattended(visible, focused) {
            return;
        }
        let engine = self
            .engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upgrade();
        let Some(engine) = engine else { return };
        // The switch and the quiet hours are the user's: honoured here, at the one place
        // a notification leaves the app.
        if !engine.may_notify().unwrap_or(false) {
            return;
        }
        let corpus = engine.corpus_handle();
        let (host_name, scene) = corpus.as_ref().map_or_else(
            || (String::from("host"), ("*".to_owned(), "*".to_owned())),
            |c| (c.host_name().to_owned(), c.scene_marker().clone()),
        );
        let style = presence::Style {
            host_name: &host_name,
            scene: (&scene.0, &scene.1),
        };
        let arrivals = self.app.state::<Arrivals>();
        let found = presence::arrival(
            &m.author,
            &m.id.0,
            &m.text,
            &style,
            |id| {
                corpus
                    .as_ref()
                    .map_or_else(|| id.to_owned(), |c| c.display(id))
            },
            &mut arrivals.recent.lock().unwrap_or_else(|e| e.into_inner()),
        );
        let Some(found) = found else { return };
        let unseen = arrivals.unseen.fetch_add(1, Ordering::Relaxed) + 1;
        set_badge(&self.app, unseen);
        // Cached pictures only: a notification never waits for a fetch. Choosing and
        // drawing the picture reads files, so where a picture shows (macOS, Windows) it
        // runs off this thread together with the send.
        let author = m.author.clone();
        let channel = m.channel.clone();
        let logs = engine.home().logs();
        let (title, body, app) = (found.title, found.body, self.app.clone());
        let send = move || {
            #[cfg(any(target_os = "macos", windows))]
            let group = engine
                .group_faces(&channel)
                .map(|faces| || grid::group_image(&engine, faces));
            #[cfg(not(any(target_os = "macos", windows)))]
            let group = {
                let _ = &channel;
                None::<fn() -> Option<std::path::PathBuf>>
            };
            let image = presence::notice_image(
                &author,
                group,
                |id| engine.cached_person_avatar(id),
                || engine.cached_host_avatar(),
            );
            banner::show(&app, Banner { title, body, image }, move |e| {
                // An app started from the Finder has no terminal: the log is where this shows.
                let ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as i64);
                runtime::diag::record(&logs, ms, &[("what", "notification failed")], &e);
                eprintln!("sermo: notification failed: {e}");
            });
        };
        #[cfg(any(target_os = "macos", windows))]
        tauri::async_runtime::spawn_blocking(send);
        #[cfg(not(any(target_os = "macos", windows)))]
        send();
    }
}

const TRAY: &str = "main";

/// Owned by the application for its full lifetime, including while the window
/// is hidden and while the engine is being replaced.
struct Tray {
    icon: TrayIcon,
    show: MenuItem<tauri::Wry>,
    away: CheckMenuItem<tauri::Wry>,
    open: MenuItem<tauri::Wry>,
    quit: MenuItem<tauri::Wry>,
    language: Mutex<Language>,
}

impl Tray {
    fn language(&self) -> Language {
        *self.language.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn labels(&self) -> Labels {
        self.language().labels()
    }

    fn ensure_visible(&self) -> tauri::Result<bool> {
        self.icon.set_visible(true)?;
        #[cfg(target_os = "macos")]
        {
            // A status item can exist while AppKit has restored it hidden.
            self.icon.with_inner_tray_icon(|icon| {
                icon.ns_status_item().is_some_and(|item| {
                    if !item.isVisible() {
                        item.setVisible(true);
                    }
                    // AppKit may keep isVisible true for an item that did
                    // not fit. Its window is then parked off the menu bar.
                    let Some(button) = item.button(objc2::MainThreadMarker::new().unwrap()) else {
                        return false;
                    };
                    let Some(window) = button.window() else {
                        return false;
                    };
                    let Some(screen) = window.screen() else {
                        return false;
                    };
                    let frame = window.frame();
                    let bounds = screen.frame();
                    let on_bar = presence::on_menu_bar(
                        (
                            frame.origin.x,
                            frame.origin.y,
                            frame.size.width,
                            frame.size.height,
                        ),
                        (
                            bounds.origin.x,
                            bounds.origin.y,
                            bounds.size.width,
                            bounds.size.height,
                        ),
                    );
                    item.isVisible() && on_bar && button.image().is_some()
                })
            })
        }
        #[cfg(not(target_os = "macos"))]
        Ok(true)
    }
}

#[tauri::command]
pub fn set_native_locale(app: AppHandle, locale: String) -> Result<(), String> {
    let tray = app.state::<Tray>();
    let language = Language::from_locale(&locale);
    let labels = language.labels();
    tray.show.set_text(labels.show).map_err(|e| e.to_string())?;
    tray.away.set_text(labels.away).map_err(|e| e.to_string())?;
    tray.open.set_text(labels.open).map_err(|e| e.to_string())?;
    tray.quit.set_text(labels.quit).map_err(|e| e.to_string())?;
    *tray.language.lock().unwrap_or_else(|e| e.into_inner()) = language;
    #[cfg(debug_assertions)]
    if std::env::var_os("SERMO_TRAY_TEST").is_some() {
        eprintln!(
            "sermo: tray {:?}, {:?}, {:?}, {:?}, {:?}",
            tray.icon.rect(),
            tray.show.text(),
            tray.away.text(),
            tray.open.text(),
            tray.quit.text()
        );
    }
    set_badge(&app, app.state::<Arrivals>().unseen.load(Ordering::Relaxed));
    Ok(())
}

fn show_away(app: &AppHandle, away: bool) {
    let _ = app.state::<Tray>().away.set_checked(away);
}

/// The tray item was clicked: flip the engine's state (its event moves the check mark).
fn toggle_away(app: &AppHandle) {
    let Some(runtime) = app.state::<Current>().get() else {
        return show_away(app, false);
    };
    let engine = runtime.engine.clone();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let on = engine.away().await.unwrap_or(false);
        if let Err(e) = engine.set_away(!on).await {
            eprintln!("sermo: could not switch away mode: {e:?}");
            show_away(&app, on);
        }
    });
}

/// The number beside the tray icon and in its tooltip.
fn set_badge(app: &AppHandle, unseen: u32) {
    let tray = app.state::<Tray>();
    #[cfg(target_os = "macos")]
    {
        let _ = tray.icon.set_title(presence::badge(unseen));
        let _ = tray.icon.with_inner_tray_icon(move |icon| {
            if let Some(item) = icon.ns_status_item() {
                item.setLength(if unseen == 0 {
                    objc2_app_kit::NSSquareStatusItemLength
                } else {
                    objc2_app_kit::NSVariableStatusItemLength
                });
            }
        });
    }
    let _ = tray.icon.set_tooltip(Some(tray.language().tooltip(unseen)));
}

/// The window came to the front: what arrived is seen.
pub fn seen(app: &AppHandle) {
    if app.state::<Arrivals>().unseen.swap(0, Ordering::Relaxed) > 0 {
        set_badge(app, 0);
    }
}

/// Hide the Dock icon only when the menu bar provides a way to reopen the window.
pub fn sync_dock(app: &AppHandle) {
    let reachable = app.state::<Tray>().ensure_visible().unwrap_or_else(|e| {
        eprintln!("sermo: could not show the tray icon: {e}");
        false
    });
    #[cfg(target_os = "macos")]
    {
        let visible = app
            .get_webview_window("main")
            .is_some_and(|w| w.is_visible().unwrap_or(false));
        #[cfg(debug_assertions)]
        if std::env::var_os("SERMO_TRAY_TEST").is_some() {
            eprintln!(
                "sermo: tray visible={reachable}, window visible={visible}, {:?}",
                app.state::<Tray>().icon.rect()
            );
        }
        let policy = match presence::dock_for(visible, reachable) {
            presence::Dock::Shown => tauri::ActivationPolicy::Regular,
            presence::Dock::Hidden => tauri::ActivationPolicy::Accessory,
        };
        if let Err(e) = app.set_activation_policy(policy) {
            eprintln!("sermo: could not change the Dock icon: {e}");
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = reachable;
}

/// Keep the application running when the window closes.
pub fn hide(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.hide();
    }
    sync_dock(app);
}

impl port::Sink for AppSink {
    fn emit(&self, event: port::Event) {
        self.deliver(event);
    }
}

// ---- opening ----

/// Window commands, the tray and the background task must agree on the
/// runtime, including when it has no corpus and therefore no bridge.
struct Current {
    home: Home,
    active: Mutex<Option<Arc<Runtime>>>,
    opening: Mutex<()>,
}

impl Current {
    fn new(home: Home) -> Self {
        Self {
            home,
            active: Mutex::default(),
            opening: Mutex::default(),
        }
    }

    fn get(&self) -> Option<Arc<Runtime>> {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    // An unsuccessful start can be retried by the next app_status call. A
    // failed reopen keeps the old runtime alive, including all of its tasks.
    fn load(
        &self,
        reopen: bool,
        build: impl FnOnce(Option<&Runtime>, Option<PathBuf>) -> ApiResult<Runtime>,
    ) -> ApiResult<Arc<Runtime>> {
        if !reopen && let Some(active) = self.get() {
            return Ok(active);
        }
        let _opening = self.opening.lock().unwrap_or_else(|e| e.into_inner());
        let previous = self.get();
        if !reopen && let Some(active) = previous {
            return Ok(active);
        }
        // SERMO_FOLIO sets the startup choice. Once running, an explicit
        // selection in either the window or the tray takes effect at once.
        let folio = if reopen {
            Some(self.home.chosen_corpus().ok_or(api::ApiError::NotFound)?)
        } else {
            self.home.resolve_folio()
        };
        let runtime = Arc::new(build(previous.as_deref(), folio)?);
        if let Some(bridge) = previous.as_ref().and_then(|r| r.bridge.as_ref()) {
            bridge.cancel();
        }
        *self.active.lock().unwrap_or_else(|e| e.into_inner()) = Some(runtime.clone());
        Ok(runtime)
    }
}

pub(super) fn current(app: &AppHandle) -> ApiResult<Arc<Runtime>> {
    open(app, false)
}

fn open(app: &AppHandle, reopen: bool) -> ApiResult<Arc<Runtime>> {
    let state = app.state::<Current>();
    state.load(reopen, |previous, folio| {
        build(app, state.home.clone(), previous, folio)
    })
}

fn build(
    app: &AppHandle,
    home: Home,
    previous: Option<&Runtime>,
    folio: Option<PathBuf>,
) -> ApiResult<Runtime> {
    let sink = Arc::new(AppSink {
        app: app.clone(),
        engine: Mutex::new(Weak::new()),
    });
    // A reopen on the same home (a new corpus) keeps the save unlocked: the password the
    // user entered travels in memory from the old engine to the new one.
    let password = previous.and_then(|runtime| runtime.engine.open_password());
    // Choosing a corpus in the window reopens the home on it, after the command returns.
    let again = {
        let (app, home) = (app.clone(), home.clone());
        Arc::new(move || {
            let (app, home) = (app.clone(), home.clone());
            tauri::async_runtime::spawn(async move {
                // The user moved the home: a new process starts from the pointer, so the
                // webview's file scope, the tray and the watchers all follow it.
                if Home::from_env().root() != home.root() {
                    app.restart();
                }
                match open(&app, true) {
                    Ok(_) => reload(&app),
                    Err(e) => show_error(&app, e),
                }
            });
        })
    };
    let dialog = {
        let app = app.clone();
        Arc::new(move || {
            app.dialog()
                .file()
                .set_title(app.state::<Tray>().labels().open)
                .add_filter(app.state::<Tray>().labels().corpus, &["folio"])
                .blocking_pick_file()
                .and_then(|p| p.into_path().ok())
                .map(|p| p.display().to_string())
        })
    };
    let folder = {
        let app = app.clone();
        Arc::new(move || {
            app.dialog()
                .file()
                .set_title(app.state::<Tray>().labels().folder)
                .blocking_pick_folder()
                .and_then(|p| p.into_path().ok())
                .map(|p| p.display().to_string())
        })
    };
    let options = Options {
        password,
        restart: Some(again),
        choose_file: Some(dialog),
        choose_folder: Some(folder),
        open_url: Some(Arc::new(open_in_browser)),
        ..Options::default()
    };
    let Runtime { engine, bridge } = Runtime::open(home, folio, sink.clone(), options)?;
    *sink.engine.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&engine);
    // Off the first screen's path: the retrieval index, and the network answer the form needs.
    let warm = engine.clone();
    tauri::async_runtime::spawn(async move {
        let index = warm.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || index.warm()).await;
    });
    let probe = engine.clone();
    tauri::async_runtime::spawn(async move {
        probe.probe_network().await;
    });
    // The terminal client shares the world database; notice what it writes.
    tauri::async_runtime::spawn(application::Engine::watch_external(Arc::downgrade(&engine)));
    let away = engine.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        show_away(&handle, away.away().await.unwrap_or(false));
    });
    Ok(Runtime { engine, bridge })
}

fn show_error(app: &AppHandle, error: api::ApiError) {
    app.dialog()
        .message(error.to_string())
        .kind(tauri_plugin_dialog::MessageDialogKind::Error)
        .show(|_| {});
}

/// Let the engine validate and remember the file before it asks for a reopen.
/// Cancelling the picker leaves both the current and the remembered file alone.
async fn choose_corpus(engine: &dyn Api) -> ApiResult<()> {
    if let Some(path) = engine.choose_corpus().await? {
        engine.set_corpus(path).await?;
    }
    Ok(())
}

fn pick_corpus(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = async {
            let runtime = current(&app)?;
            choose_corpus(runtime.engine.as_ref()).await
        }
        .await;
        if let Err(e) = result {
            show_error(&app, e);
        }
    });
}

fn reload(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.eval("location.reload()");
    }
}

pub fn show(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        // The Dock icon must be back before the window is asked to take the focus.
        sync_dock(app);
        let _ = w.set_focus();
    }
    seen(app);
}

fn install_tray(app: &tauri::App) -> tauri::Result<()> {
    let labels = Language::default().labels();
    let show_item = MenuItem::with_id(app, "show", labels.show, true, None::<&str>)?;
    let away_item = CheckMenuItem::with_id(app, "away", labels.away, true, false, None::<&str>)?;
    let open_item = MenuItem::with_id(app, "open", labels.open, true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", labels.quit, true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show_item, &away_item, &open_item, &quit_item])?;
    let mut tray = TrayIconBuilder::with_id(TRAY)
        .tooltip("Sermo")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id.as_ref() {
            "show" => show(app),
            "away" => toggle_away(app),
            "open" => pick_corpus(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show(tray.app_handle());
            }
        });
    // On macOS the menu bar takes a black silhouette and tints it for light and dark bars;
    // elsewhere the tray shows the app icon itself.
    #[cfg(target_os = "macos")]
    {
        tray = tray
            .autosave_name("io.github.alkalimc.sermo.tray")
            .icon_templated(tauri::include_image!("icons/tray.png"));
    }
    #[cfg(not(target_os = "macos"))]
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    let icon = tray.build(app)?;
    #[cfg(target_os = "macos")]
    icon.with_inner_tray_icon(|tray| {
        if let Some(item) = tray.ns_status_item() {
            let button = item.button(objc2::MainThreadMarker::new().unwrap());
            if let Some(image) = button.and_then(|button| button.image()) {
                let mut size = image.size();
                size.width = 18.0;
                size.height = 18.0;
                image.setSize(size);
            }
            item.setLength(objc2_app_kit::NSSquareStatusItemLength);
        }
    })?;
    app.manage(Tray {
        icon,
        show: show_item,
        away: away_item,
        open: open_item,
        quit: quit_item,
        language: Mutex::default(),
    });
    Ok(())
}

/// Window, tray and background steps. Called once from `setup`.
pub fn start(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();
    app.manage(Arrivals::default());
    let home = Home::from_env();
    app.manage(Current::new(home.clone()));
    install_tray(app)?;
    // The webview may read the cached media and the pictures the user chose, and nothing
    // else; the home can be moved (`SERMO_HOME`, or the folder chosen in the app), so
    // the scope is not static.
    let scope = app.asset_protocol_scope();
    for dir in [home.media(), home.uploads()] {
        // The scope canonicalizes its paths, so they must exist (a fresh home has none of them yet).
        let _ = std::fs::create_dir_all(&dir);
        let _ = scope.allow_directory(dir, true);
    }
    // With no corpus the window asks for one itself (a file dialog or a typed path).
    #[cfg(all(debug_assertions, target_os = "macos"))]
    banner::preview(&handle, &home.avatars());
    if let Err(e) = current(&handle) {
        // The webview will retry and receive the actual error via app_status.
        eprintln!("sermo: could not start the engine: {e}");
    }

    // The window starts shown, so the Dock icon starts shown.
    sync_dock(&handle);

    // The app keeps running with the window closed: conversations that went idle are
    // wrapped up, due commitments and the day's seeds may open, without anyone looking.
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(TICK).await;
            if let Some(runtime) = handle.state::<Current>().get()
                && let Some(bridge) = runtime.bridge.as_ref()
            {
                let engine = &runtime.engine;
                engine.probe_network().await;
                if engine.chat_configured() {
                    let shown = handle
                        .get_webview_window("main")
                        .is_some_and(|w| w.is_visible().unwrap_or(false));
                    // In the tray the user is still reachable through a notification, so
                    // persons may come with the window closed; the quota bands, the daily
                    // limits and the quiet hours apply as they do with it open.
                    let notifiable = engine.may_notify().unwrap_or(false);
                    bridge.tick(presence::reachable(shown, notifiable)).await;
                }
            }
        }
    });
    Ok(())
}

/// Hand an http(s) address to the system's default browser; the engine has already checked
/// the address, and it goes as one argument, never through a shell.
fn open_in_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut command = std::process::Command::new("xdg-open");
    if let Err(e) = command.arg(url).spawn() {
        eprintln!("sermo: could not open the browser: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use api::ApiError;
    use application::Ports;

    #[test]
    fn startup_retries_and_a_bridgeless_runtime_survives_a_failed_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let state = Current::new(Home::new(dir.path()));
        assert!(matches!(
            state.load(false, |_, _| Err(ApiError::Busy)),
            Err(ApiError::Busy)
        ));
        assert!(state.get().is_none());
        let runtime = state
            .load(false, |previous, _| {
                assert!(previous.is_none());
                let engine = Engine::open(state.home.clone(), None, Ports::default())?;
                Ok(Runtime {
                    engine: Arc::new(engine),
                    bridge: None,
                })
            })
            .unwrap();
        let repeated = state
            .load(false, |_, _| panic!("a live runtime was reopened"))
            .unwrap();
        assert!(Arc::ptr_eq(&runtime, &repeated));

        let path = dir.path().join("picked.folio");
        std::fs::write(&path, []).unwrap();
        state.home.set_chosen_corpus(&path).unwrap();
        let reopened = state.load(true, |previous, chosen| {
            assert!(Arc::ptr_eq(&previous.unwrap().engine, &runtime.engine));
            assert_eq!(chosen.as_deref(), Some(path.as_path()));
            Err(ApiError::Busy)
        });
        assert!(matches!(reopened, Err(ApiError::Busy)));
        assert!(Arc::ptr_eq(&runtime, &state.get().unwrap()));
    }

    #[test]
    fn tray_cancellation_and_invalid_corpora_leave_the_choice_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path());
        let old = dir.path().join("original.folio");
        let invalid = dir.path().join("invalid.folio");
        std::fs::write(&old, []).unwrap();
        std::fs::write(&invalid, b"unreadable").unwrap();
        home.set_chosen_corpus(&old).unwrap();
        for (selection, expected) in [
            (None, Ok(())),
            (
                Some(dir.path().join("missing.folio")),
                Err(ApiError::NotFound),
            ),
            (
                Some(invalid),
                Err(ApiError::Invalid {
                    field: "corpus".into(),
                }),
            ),
        ] {
            let engine = Engine::open(
                home.clone(),
                None,
                Ports {
                    choose_file: Some(Arc::new(move || {
                        selection.as_ref().map(|p| p.display().to_string())
                    })),
                    restart: Arc::new(|| panic!("unexpected restart")),
                    ..Ports::default()
                },
            )
            .unwrap();
            assert_eq!(
                tauri::async_runtime::block_on(choose_corpus(&engine)),
                expected
            );
            assert_eq!(home.chosen_corpus().as_ref(), Some(&old));
        }
    }
}
