//! Desktop image selection. Only the file chosen in the system panel can be
//! read. The webview gets its basename and contents, never a filesystem grant.
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::native::Language;

const EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];

#[derive(serde::Serialize)]
pub struct Image {
    name: String,
    size: usize,
    mime: &'static str,
    data_base64: String,
}

fn read(path: &Path) -> Result<Image, &'static str> {
    let file = std::fs::File::open(path).map_err(|_| "read")?;
    let metadata = file.metadata().map_err(|_| "read")?;
    if !metadata.is_file() {
        return Err("read");
    }
    if metadata.len() > media::UPLOAD_MAX as u64 {
        return Err("large");
    }
    let mut bytes = Vec::new();
    file.take(media::UPLOAD_MAX as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "read")?;
    if bytes.is_empty() {
        return Err("empty");
    }
    if bytes.len() > media::UPLOAD_MAX {
        return Err("large");
    }
    let extension = media::image_ext(&bytes).ok_or("invalid")?;
    Ok(Image {
        name: path
            .file_name()
            .ok_or("read")?
            .to_string_lossy()
            .into_owned(),
        size: bytes.len(),
        mime: media::image_mime(extension),
        data_base64: media::base64_encode(&bytes),
    })
}

// AppKit resolves the language once per process. Give only the panel its own
// language argument, so switching languages needs no restart or defaults write.
#[cfg(target_os = "macos")]
const PICK: &str = "--sermo-pick-image";

#[cfg(target_os = "macos")]
pub fn run_panel() -> std::io::Result<bool> {
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(PICK)) {
        return Ok(false);
    }
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    let app = NSApplication::sharedApplication(objc2::MainThreadMarker::new().unwrap());
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.finishLaunching();
    if objc2::available!(macos = 14.0) {
        app.activate();
    } else {
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    }
    let title = args
        .next()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    #[cfg(debug_assertions)]
    if std::env::var_os("SERMO_TRAY_TEST").is_some() {
        eprintln!("sermo: picker language {:?}", panel_language());
    }
    if let Some(path) = rfd::FileDialog::new()
        .set_title(&title)
        .add_filter(&title, EXTENSIONS)
        .pick_file()
    {
        std::io::stdout().write_all(path.as_os_str().as_bytes())?;
    }
    Ok(true)
}

#[cfg(target_os = "macos")]
fn panel_language() -> Option<Language> {
    objc2_foundation::NSBundle::mainBundle()
        .preferredLocalizations()
        .firstObject()
        .map(|name| Language::from_locale(&name.to_string()))
}

#[cfg(target_os = "macos")]
fn localized_panel(language: Language) -> std::io::Result<Option<PathBuf>> {
    use std::os::unix::ffi::OsStringExt;
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            PICK,
            language.labels().picture,
            "-AppleLanguages",
            language.apple_languages(),
        ])
        .output()?;
    if !output.status.success() {
        return Err(std::io::Error::other("could not open the image panel"));
    }
    Ok((!output.stdout.is_empty()).then(|| std::ffi::OsString::from_vec(output.stdout).into()))
}

fn choose(window: &tauri::WebviewWindow, language: Language) -> std::io::Result<Option<PathBuf>> {
    use tauri_plugin_dialog::DialogExt;
    // Keep the ordinary window-modal sheet whenever AppKit already speaks
    // the interface language.
    #[cfg(target_os = "macos")]
    if panel_language() != Some(language) {
        return localized_panel(language);
    }
    let title = language.labels().picture;
    Ok(window
        .dialog()
        .file()
        .set_parent(window)
        .set_title(title)
        .add_filter(title, EXTENSIONS)
        .blocking_pick_file()
        .and_then(|path| path.into_path().ok()))
}

#[tauri::command]
pub async fn pick_image(
    window: tauri::WebviewWindow,
    locale: String,
) -> Result<Option<Image>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = choose(&window, Language::from_locale(&locale)).map_err(|_| "read")?;
        path.as_deref().map(read).transpose()
    })
    .await
    .map_err(|_| "read")?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_empty_fake_and_oversized_images_and_keep_only_the_basename() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("样例.png");
        std::fs::write(&file, []).unwrap();
        assert_eq!(read(&file).err(), Some("empty"));
        std::fs::write(&file, b"html").unwrap();
        assert_eq!(read(&file).err(), Some("invalid"));
        std::fs::write(&file, include_bytes!("../icons/tray.png")).unwrap();
        let image = read(&file).unwrap();
        assert_eq!(image.name, "样例.png");
        assert_eq!(image.size, include_bytes!("../icons/tray.png").len());
        assert_eq!(image.mime, "image/png");
        std::fs::File::create(&file)
            .unwrap()
            .set_len(media::UPLOAD_MAX as u64 + 1)
            .unwrap();
        assert_eq!(read(&file).err(), Some("large"));
    }
}
