//! Startup check for a newer release on GitHub and the in-window download of it. Silent on any check failure.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::{self, Align, Context, Layout, Ui};

use crate::app::{APP_VERSION, App, FileEvent};
use crate::i18n::{Text, t};
use crate::modal::{BUTTON_ROW_LEAD, dialog_keys, pinned_footer, title_bar};
use crate::skin;
use crate::widgets::text_button;

pub const RELEASES_URL: &str = "https://github.com/huecoder/chequer/releases/latest";
const DOWNLOAD_PREFIX: &str = "https://github.com/huecoder/chequer/releases/download/";
#[cfg(not(target_os = "android"))]
const LATEST_API: &str = "https://api.github.com/repos/huecoder/chequer/releases/latest";
const REPAINT_EVERY: Duration = Duration::from_millis(100);
const MEGABYTE: f32 = 1024.0 * 1024.0;

#[derive(Clone, Debug)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct Update {
    pub version: String,
    /// The release file for this system; `None` means "just open the release page".
    pub asset: Option<Asset>,
}

#[derive(Clone)]
enum Progress {
    Running { done: u64, total: u64 },
    Done(PathBuf),
    Failed(String),
}

struct Download {
    state: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
}

pub struct UpdateDialog {
    update: Update,
    download: Option<Download>,
}

impl UpdateDialog {
    pub fn new(update: Update) -> Self {
        Self { update, download: None }
    }
}

fn parse(version: &str) -> Option<Vec<u32>> {
    version.trim_start_matches('v').split('.').map(|part| part.parse().ok()).collect()
}

fn is_newer(latest: &str, current: &str) -> bool {
    matches!((parse(latest), parse(current)), (Some(latest), Some(current)) if latest > current)
}

/// The release file that suits this system: the Windows zip, or an AppImage (else rpm) on Linux.
fn pick_asset(assets: &[serde_json::Value]) -> Option<Asset> {
    let wanted: &[(&str, &str)] = if cfg!(windows) { &[("windows", ".zip")] } else { &[("", ".appimage"), ("", ".rpm")] };
    wanted.iter().find_map(|(part, extension)| {
        assets.iter().find_map(|asset| {
            let name = asset["name"].as_str()?;
            let url = asset["browser_download_url"].as_str()?;
            let lower = name.to_lowercase();
            let safe = !name.starts_with('.') && !name.contains(['/', '\\']) && url.starts_with(DOWNLOAD_PREFIX);
            (safe && lower.contains(part) && lower.ends_with(extension)).then(|| Asset { name: name.to_owned(), url: url.to_owned(), size: asset["size"].as_u64().unwrap_or(0) })
        })
    })
}

#[cfg(not(target_os = "android"))]
fn latest_update() -> Option<Update> {
    let reply: serde_json::Value = ureq::get(LATEST_API)
        .set("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(8))
        .call()
        .ok()?
        .into_json()
        .ok()?;
    let tag = reply["tag_name"].as_str()?;
    if !is_newer(tag, APP_VERSION) {
        return None;
    }
    let asset = reply["assets"].as_array().and_then(|assets| pick_asset(assets));
    Some(Update { version: tag.trim_start_matches('v').to_owned(), asset })
}

#[cfg(not(target_os = "android"))]
pub fn check_in_background(tx: Sender<FileEvent>, ctx: Context) {
    std::thread::spawn(move || {
        if let Some(update) = latest_update() {
            let _ = tx.send(FileEvent::UpdateFound(update));
            ctx.request_repaint();
        }
    });
}

#[cfg(target_os = "android")]
pub fn check_in_background(_tx: Sender<FileEvent>, _ctx: Context) {}

fn downloads_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
    home.map(|home| home.join("Downloads")).filter(|dir| dir.is_dir()).unwrap_or_else(std::env::temp_dir)
}

#[cfg(not(target_os = "android"))]
fn fetch_file(asset: &Asset, state: &Mutex<Progress>, cancel: &AtomicBool, ctx: &Context) -> Result<PathBuf, String> {
    use std::io::{Read, Write};
    let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(8)).timeout_read(Duration::from_secs(30)).build();
    let response = agent.get(&asset.url).call().map_err(|e| e.to_string())?;
    let total = response.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(asset.size);
    if let Progress::Running { total: shown, .. } = &mut *state.lock().map_err(|e| e.to_string())? {
        *shown = total;
    }
    let dir = downloads_dir();
    let (target, part) = (dir.join(&asset.name), dir.join(format!("{}.part", asset.name)));
    let mut file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    let mut reader = response.into_reader();
    let (mut buffer, mut done) = (vec![0u8; 64 * 1024], 0u64);
    let result = loop {
        if cancel.load(Ordering::Relaxed) {
            break Err(String::new());
        }
        match reader.read(&mut buffer) {
            Ok(0) => break Ok(()),
            Ok(count) => {
                if let Err(e) = file.write_all(&buffer[..count]) {
                    break Err(e.to_string());
                }
                done += count as u64;
                if let Ok(mut shown) = state.lock() {
                    *shown = Progress::Running { done, total };
                }
                ctx.request_repaint();
            }
            Err(e) => break Err(e.to_string()),
        }
    };
    drop(file);
    let result = result.and_then(|()| if total > 0 && done != total { Err(format!("{done} / {total}")) } else { Ok(()) });
    if let Err(e) = result {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, &target).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    if asset.name.to_lowercase().ends_with(".appimage") {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755));
    }
    Ok(target)
}

#[cfg(target_os = "android")]
fn fetch_file(_asset: &Asset, _state: &Mutex<Progress>, _cancel: &AtomicBool, _ctx: &Context) -> Result<PathBuf, String> {
    Err(String::new())
}

fn start_download(ctx: &Context, asset: Asset) -> Download {
    let state = Arc::new(Mutex::new(Progress::Running { done: 0, total: asset.size }));
    let cancel = Arc::new(AtomicBool::new(false));
    let (thread_state, thread_cancel, ctx) = (state.clone(), cancel.clone(), ctx.clone());
    std::thread::spawn(move || {
        let outcome = match fetch_file(&asset, &thread_state, &thread_cancel, &ctx) {
            Ok(path) => Progress::Done(path),
            Err(message) => Progress::Failed(message),
        };
        if let Ok(mut shown) = thread_state.lock() {
            *shown = outcome;
        }
        ctx.request_repaint();
    });
    Download { state, cancel }
}

fn reveal(path: &Path) {
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(not(any(windows, target_os = "macos")))]
    if let Some(dir) = path.parent() {
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
}

impl App {
    pub(crate) fn update_dialog(&mut self, ui: &mut Ui, ctx: &Context, skin: &skin::Skin, d: &mut UpdateDialog) -> bool {
        title_bar(ui, t(Text::UpdateTitle));
        ui.label(t(Text::UpdateBody));
        ui.label(egui::RichText::new(format!("{APP_VERSION}  ->  {}", d.update.version)).strong());
        let progress = d.download.as_ref().and_then(|download| download.state.lock().ok().map(|state| state.clone()));
        match &progress {
            Some(Progress::Running { done, total }) => {
                let fraction = if *total > 0 { *done as f32 / *total as f32 } else { 0.0 };
                ui.add(egui::ProgressBar::new(fraction).text(format!("{:.1} / {:.1} MB", *done as f32 / MEGABYTE, *total as f32 / MEGABYTE)));
                ctx.request_repaint_after(REPAINT_EVERY);
            }
            Some(Progress::Done(path)) => {
                ui.label(format!("{} {}", t(Text::UpdateSaved), path.display()));
            }
            Some(Progress::Failed(message)) => {
                ui.label(format!("{} {message}", t(Text::UpdateFailed)));
            }
            None => {}
        }
        let keys = dialog_keys(ui);
        let (mut keep_open, mut start, mut skip, mut open_page, mut show) = (true, false, false, false, None);
        ui.add_space(BUTTON_ROW_LEAD);
        pinned_footer(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| match &progress {
                None => {
                    start = text_button(ui, skin, t(Text::UpdateDownload)).clicked() || keys.accept;
                    if text_button(ui, skin, t(Text::UpdateLater)).clicked() || keys.cancel {
                        keep_open = false;
                    }
                    skip = text_button(ui, skin, t(Text::UpdateSkip)).clicked();
                }
                Some(Progress::Running { .. }) => {
                    if text_button(ui, skin, t(Text::Cancel)).clicked() || keys.cancel {
                        if let Some(download) = &d.download {
                            download.cancel.store(true, Ordering::Relaxed);
                        }
                        keep_open = false;
                    }
                }
                Some(Progress::Done(path)) => {
                    if text_button(ui, skin, t(Text::Close)).clicked() || keys.cancel || keys.accept {
                        keep_open = false;
                    }
                    if text_button(ui, skin, t(Text::UpdateShowFolder)).clicked() {
                        show = Some(path.clone());
                    }
                }
                Some(Progress::Failed(_)) => {
                    if text_button(ui, skin, t(Text::Close)).clicked() || keys.cancel {
                        keep_open = false;
                    }
                    open_page = text_button(ui, skin, t(Text::UpdateOpenPage)).clicked();
                }
            });
        });
        if start {
            match d.update.asset.clone() {
                Some(asset) => d.download = Some(start_download(ctx, asset)),
                None => open_page = true,
            }
        }
        if open_page {
            ctx.open_url(egui::OpenUrl::new_tab(RELEASES_URL));
            keep_open = d.download.is_some() && keep_open;
        }
        if let Some(path) = show {
            reveal(&path);
        }
        if skip {
            self.settings.skipped_update = d.update.version.clone();
            crate::config::save(&self.settings);
            keep_open = false;
        }
        keep_open
    }
}

#[cfg(test)]
mod tests {
    use super::is_newer;

    #[test]
    fn compares_versions() {
        assert!(is_newer("v0.6.0", "0.5.0"));
        assert!(is_newer("0.5.1", "0.5.0"));
        assert!(!is_newer("v0.5.0", "0.5.0"));
        assert!(!is_newer("0.4.9", "0.5.0"));
        assert!(!is_newer("0.6.0-beta", "0.5.0"));
    }
}
