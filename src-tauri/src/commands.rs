//! IPC commands exposed to the web UI.
//!
//! DEADLOCK RULE: every command that touches `AppState` locks must be `async`.
//! Sync commands run on the UI thread; `OpenService::open*` holds the service
//! lock while creating a window, which needs the UI thread. A sync command
//! waiting for that lock would block the UI thread forever.

use pinit_core::image_ref::ImageRef;
use pinit_core::ports::Display;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use crate::adapters::store::Settings;
use crate::adapters::tauri_host::{id_from_label, ViewJson, ViewerInit};
use crate::adapters::store::{decode_layout, encode_layout};
use crate::app::{open_in_background, open_saved_in_background, AppState, Msg};
use crate::b64;

type Res<T> = Result<T, String>;

// ------------------------------------------------------------------ viewer

#[tauri::command]
pub async fn viewer_init(window: WebviewWindow, state: State<'_, AppState>) -> Res<ViewerInit> {
    state
        .registry
        .lock()
        .unwrap()
        .get(window.label())
        .cloned()
        .ok_or_else(|| "unknown viewer window".to_string())
}

#[tauri::command]
pub async fn viewer_set_view(window: WebviewWindow, view: ViewJson, state: State<'_, AppState>) -> Res<()> {
    let id = id_from_label(window.label()).ok_or("not a viewer window")?;
    state.service.lock().unwrap().set_view(id, view.into());
    state.send(Msg::Dirty);
    Ok(())
}

/// Physical Space / Ctrl state. Key events only reach the focused window, so a
/// key held while another window had focus is invisible to the page; this asks the OS.
#[derive(Serialize)]
pub struct HeldKeys {
    space: bool,
    ctrl: bool,
}

#[tauri::command]
pub fn held_keys() -> HeldKeys {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_SPACE};
        // High bit set = currently down.
        let down = |vk: u16| unsafe { GetAsyncKeyState(vk as i32) } < 0;
        HeldKeys { space: down(VK_SPACE), ctrl: down(VK_CONTROL) }
    }
    #[cfg(not(windows))]
    {
        HeldKeys { space: false, ctrl: false }
    }
}

/// Viewer-side diagnostics, printed in the `npm run dev:app` terminal (see `anchor::tracing`).
#[tauri::command]
pub fn viewer_log(window: WebviewWindow, msg: String) {
    if crate::anchor::tracing() {
        eprintln!("[js {}] {msg}", window.label());
    }
}

/// The view is zoomed/rotated (pinned) or untouched: see `anchor.rs`.
#[tauri::command]
pub fn viewer_pin(window: WebviewWindow, pinned: bool) {
    crate::anchor::set_pinned(&window, pinned);
}

/// The viewer loaded a video and knows its real size: refit the window to that aspect.
#[tauri::command]
pub async fn viewer_video_size(window: WebviewWindow, width: u32, height: u32, state: State<'_, AppState>) -> Res<()> {
    let id = id_from_label(window.label()).ok_or("not a viewer window")?;
    state.service.lock().unwrap().set_natural_size(id, width, height);
    state.send(Msg::Dirty);
    Ok(())
}

#[tauri::command]
pub async fn viewer_fit(window: WebviewWindow, state: State<'_, AppState>) -> Res<()> {
    let id = id_from_label(window.label()).ok_or("not a viewer window")?;
    state.service.lock().unwrap().fit_to_aspect(id);
    Ok(())
}

#[tauri::command]
pub fn viewer_close(window: WebviewWindow) {
    let _ = window.close();
}

#[tauri::command]
pub async fn viewer_open_source(window: WebviewWindow, app: AppHandle, state: State<'_, AppState>) -> Res<()> {
    let init = state.registry.lock().unwrap().get(window.label()).cloned().ok_or("unknown window")?;
    match init.source_url {
        Some(url) if url.starts_with("http://") || url.starts_with("https://") => {
            app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
        }
        _ => app.opener().reveal_item_in_dir(init.path).map_err(|e| e.to_string()),
    }
}

#[tauri::command]
pub async fn viewer_save_as(window: WebviewWindow, app: AppHandle, state: State<'_, AppState>) -> Res<bool> {
    let init = state.registry.lock().unwrap().get(window.label()).cloned().ok_or("unknown window")?;
    let name = init.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let target = app
        .dialog()
        .file()
        .set_file_name(name)
        .add_filter("Image", &["png", "jpg", "jpeg", "gif", "webp", "bmp"])
        .blocking_save_file();
    match target.and_then(|p| p.into_path().ok()) {
        Some(path) => std::fs::copy(&init.path, path).map(|_| true).map_err(|e| e.to_string()),
        None => Ok(false),
    }
}

/// `dir/name`, or `dir/stem (n).ext` when that already exists.
fn unique_target(dir: &std::path::Path, name: &std::ffi::OsStr) -> std::path::PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let p = std::path::Path::new(name);
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|c| !c.exists())
        .expect("unbounded range")
}

/// Asks for a folder and copies every open window's image into it.
/// Returns the number saved and the folder, or None if the user cancelled.
/// Blocks on a dialog: call from an async command or a worker thread, never the UI thread.
pub fn save_all_open(app: &AppHandle) -> Res<Option<(usize, String)>> {
    let state = app.state::<AppState>();
    let mut sources: Vec<std::path::PathBuf> =
        state.registry.lock().unwrap().values().map(|i| i.path.clone()).collect();
    if sources.is_empty() {
        return Err("열려 있는 이미지가 없습니다".into());
    }
    sources.sort();
    sources.dedup();
    let Some(dir) = app.dialog().file().blocking_pick_folder().and_then(|p| p.into_path().ok()) else {
        return Ok(None);
    };
    let mut saved = 0;
    for src in &sources {
        let Some(name) = src.file_name() else { continue };
        if std::fs::copy(src, unique_target(&dir, name)).is_ok() {
            saved += 1;
        }
    }
    if saved == 0 {
        return Err("이미지를 저장하지 못했습니다".into());
    }
    Ok(Some((saved, dir.to_string_lossy().into_owned())))
}

#[tauri::command]
pub async fn save_all(app: AppHandle) -> Res<Option<usize>> {
    save_all_open(&app).map(|r| r.map(|(n, _)| n))
}

// ---------------------------------------------------------------- settings

#[tauri::command]
pub async fn get_settings(state: State<'_, AppState>) -> Res<Settings> {
    Ok(state.settings.lock().unwrap().clone())
}

#[tauri::command]
pub async fn set_settings(settings: Settings, app: AppHandle, state: State<'_, AppState>) -> Res<Settings> {
    let mut settings = settings.sanitized();
    // owned by the app: a stale UI copy must not reset it
    settings.bridge_connected = state.settings.lock().unwrap().bridge_connected;
    state.settings_file.save(&settings).map_err(|e| e.to_string())?;
    state.service.lock().unwrap().set_config(settings.layout_config());
    *state.settings.lock().unwrap() = settings.clone();
    let _ = app.emit("settings-changed", &settings); // open viewers re-apply the backdrop live
    Ok(settings)
}

#[derive(Serialize)]
pub struct DisplayInfo {
    id: u64,
    width: i32,
    height: i32,
    scale: f64,
    primary: bool,
}

#[tauri::command]
pub async fn list_displays(app: AppHandle) -> Vec<DisplayInfo> {
    use pinit_core::ports::DisplayProvider;
    crate::adapters::displays::TauriDisplays(app)
        .displays()
        .into_iter()
        .map(|d: Display| DisplayInfo {
            id: d.id,
            width: d.bounds.w,
            height: d.bounds.h,
            scale: d.scale,
            primary: d.is_primary,
        })
        .collect()
}

// ----------------------------------------------------------------- actions

#[tauri::command]
pub async fn open_count(state: State<'_, AppState>) -> Res<usize> {
    Ok(state.service.lock().unwrap().open_count())
}

#[tauri::command]
pub async fn relayout(state: State<'_, AppState>) -> Res<()> {
    let keep = state.settings.lock().unwrap().relayout_keep_sizes;
    state.service.lock().unwrap().relayout_all(keep);
    state.send(Msg::Dirty);
    Ok(())
}

#[tauri::command]
pub async fn close_all(app: AppHandle) {
    for (label, w) in app.webview_windows() {
        if id_from_label(&label).is_some() {
            let _ = w.close();
        }
    }
}

/// Brings every image window back to the top of the always-on-top band.
#[tauri::command]
pub async fn raise_all(app: AppHandle) -> usize {
    crate::topmost::raise_all(&app)
}

#[tauri::command]
pub async fn open_url_text(text: String, app: AppHandle) -> Res<()> {
    let t = text.trim().to_string();
    if !(t.starts_with("http://") || t.starts_with("https://")) {
        return Err("http(s) 이미지 주소를 입력하세요".into());
    }
    open_in_background(&app, vec![ImageRef::Url { url: t, referer: None }]);
    Ok(())
}

/// Image bytes dropped onto the settings window (Explorer files or images dragged from a browser).
#[tauri::command]
pub async fn open_dropped(data_b64: String, mime: String, app: AppHandle) -> Res<()> {
    let data = b64::decode(&data_b64).ok_or("이미지를 읽지 못했습니다")?;
    open_in_background(&app, vec![ImageRef::Bytes { data: data.into(), mime }]);
    Ok(())
}

#[tauri::command]
pub async fn quit(app: AppHandle) {
    crate::app::set_quitting(&app);
    app.exit(0);
}

/// Shows the bundled browser extension folder so the user can "Load unpacked".
#[tauri::command]
pub async fn reveal_extension(app: AppHandle) -> Res<()> {
    let dev_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("extension-dev");
    let manifest = if cfg!(debug_assertions) && dev_dir.join("manifest.json").is_file() {
        dev_dir.join("manifest.json") // generated by `npm run dev:app`
    } else {
        let dest = crate::paths::Paths::detect().data.join("extension");
        crate::extension_bundle::extract(&dest).map_err(|e| e.to_string())?
    };
    app.opener().reveal_item_in_dir(manifest).map_err(|e| e.to_string())
}

// ------------------------------------------------------------------ update

/// Asks GitHub for the latest published release. Errors (offline, rate limit) are for the caller to ignore.
#[tauri::command]
pub async fn check_update() -> Res<crate::update::UpdateInfo> {
    tauri::async_runtime::spawn_blocking(crate::update::check_latest).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn open_release_page(app: AppHandle, url: String) -> Res<()> {
    if !crate::update::is_release_url(&url) {
        return Err("not a PinIt release url".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

// ------------------------------------------------------------ .pinit layouts

/// Saves the currently open windows (positions, sizes, views) to a `.pinit` file.
/// Returns the saved path, or None if the user cancelled.
#[tauri::command]
pub async fn export_layout(app: AppHandle, state: State<'_, AppState>) -> Res<Option<String>> {
    let snapshot = state.service.lock().unwrap().snapshot();
    if snapshot.is_empty() {
        return Err("열려 있는 이미지가 없습니다".into());
    }
    let name = format!("pinit-layout-{}.pinit", crate::date::today_iso());
    let target = app
        .dialog()
        .file()
        .set_file_name(name)
        .add_filter("PinIt 레이아웃", &["pinit"])
        .add_filter("JSON", &["json"])
        .blocking_save_file();
    let Some(path) = target.and_then(|p| p.into_path().ok()) else { return Ok(None) };
    std::fs::write(&path, encode_layout(&snapshot)).map_err(|e| e.to_string())?;
    Ok(Some(path.to_string_lossy().into_owned()))
}

/// Opens every window from a `.pinit` file (added to the ones already open).
/// Returns how many windows the file contained, or None if the user cancelled.
#[tauri::command]
pub async fn import_layout(app: AppHandle) -> Res<Option<usize>> {
    let picked = app
        .dialog()
        .file()
        .add_filter("PinIt 레이아웃", &["pinit", "json"])
        .blocking_pick_file();
    let Some(path) = picked.and_then(|p| p.into_path().ok()) else { return Ok(None) };
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    let saved = decode_layout(&bytes).ok_or("올바른 PinIt 레이아웃 파일이 아닙니다")?;
    let n = saved.len();
    open_saved_in_background(&app, saved);
    Ok(Some(n))
}
