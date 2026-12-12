#![cfg_attr(windows, windows_subsystem = "windows")]

mod filepicker;
mod ants;
mod anim;
mod app;
mod brush_dialog;
mod brush_editor;
mod brush_library;
mod brush_list;
mod brush_presets;
mod brush_preview;
mod brush_settings;
mod texture_editor;
mod layer_editor;
mod tip_generator_editor;
mod brush_texts;
mod scroll_fx;
mod canvas;
mod clipboard;
mod color;
mod color_popup;
mod curve_editor;
mod config;
pub mod command_registry;
mod dialogs;
mod effect_texts;
mod export_dialog;
mod update;
mod input_clock;
mod metrics;
#[cfg(target_os = "android")]
mod bridge;
mod device;
mod modal;
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod pen_feed;
mod new_document;
mod effects_ui;
mod font_picker;
mod fonts;
mod formula;
mod handles;
mod i18n;
mod icons;
#[cfg(not(target_os = "android"))]
mod instance;
mod live;
mod menus;
mod palette;
mod panels;
mod pen;
mod recovery;
mod selection_ui;
mod skin;
mod sound;
mod stylus;
mod text_tool;
mod themes;
mod touch;
mod plugin_tools;
mod tools;
mod timeline;
pub mod tool_registry;
mod trackpad;
mod view;
mod welcome;
mod widgets;

use std::path::PathBuf;

use eframe::egui;

static GPU_SIDE_LIMIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(chequer_core::document::LARGE_SIDE);

pub(crate) fn side_limit() -> u32 {
    GPU_SIDE_LIMIT.load(std::sync::atomic::Ordering::Relaxed).min(chequer_core::document::MAX_SIDE)
}

fn wgpu_configuration() -> eframe::egui_wgpu::WgpuConfiguration {
    let mut configuration = eframe::egui_wgpu::WgpuConfiguration { surface: eframe::egui_wgpu::SurfaceConfig::LOW_LATENCY, ..Default::default() };
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut configuration.wgpu_setup {
        let base = setup.device_descriptor.clone();
        setup.device_descriptor = std::sync::Arc::new(move |adapter| {
            let mut descriptor = base(adapter);
            let wanted = adapter.limits().max_texture_dimension_2d.min(chequer_core::document::MAX_SIDE);
            descriptor.required_limits.max_texture_dimension_2d = descriptor.required_limits.max_texture_dimension_2d.max(wanted);
            descriptor
        });
    }
    configuration
}

const WINDOW_TITLE: &str = "Chequer";
#[cfg(not(target_os = "android"))]
const PANIC_DIALOG_TITLE: &str = "Chequer crashed";
const INITIAL_WINDOW_SIZE: [f32; 2] = [1280.0, 760.0];
const MIN_WINDOW_SIZE: [f32; 2] = [800.0, 500.0];
const WINDOW_ICON_PNG: &[u8] = include_bytes!("../assets/icon/chequer-256.png");

fn window_icon() -> egui::IconData {
    let decoded = image::load_from_memory_with_format(WINDOW_ICON_PNG, image::ImageFormat::Png).expect("встроенная иконка - корректный PNG").into_rgba8();
    egui::IconData { width: decoded.width(), height: decoded.height(), rgba: decoded.into_raw() }
}

fn run(files: Vec<PathBuf>, extra: impl FnOnce(&mut eframe::NativeOptions)) -> eframe::Result {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(WINDOW_TITLE)
        .with_app_id("chequer")
        .with_icon(window_icon())
        .with_inner_size(INITIAL_WINDOW_SIZE)
        .with_min_inner_size(MIN_WINDOW_SIZE);
    if !cfg!(target_os = "android") {
        if let Some(saved) = config::load_window() {
            viewport = viewport
                .with_inner_size([saved.size[0].max(MIN_WINDOW_SIZE[0]), saved.size[1].max(MIN_WINDOW_SIZE[1])])
                .with_maximized(saved.maximized);
        }
    }
    let mut options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: wgpu_configuration(),
        ..Default::default()
    };
    extra(&mut options);
    eframe::run_native(WINDOW_TITLE, options, Box::new(|cc| Ok(Box::new(app::App::new(cc, files)))))
}

pub fn run_desktop() -> eframe::Result {
    let files: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    #[cfg(not(target_os = "android"))]
    if instance::forward_or_claim(&files) {
        return Ok(());
    }
    run(files, |_| {})
}

#[cfg(not(target_os = "android"))]
pub fn show_startup_error(error: &eframe::Error) {
    i18n::set_lang(config::load_lang());
    rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title(i18n::t(i18n::Text::StartupFailed)).set_description(error.to_string()).show();
}

#[cfg(not(target_os = "android"))]
pub fn show_panics_in_dialog() {
    std::panic::set_hook(Box::new(|info| {
        rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title(PANIC_DIALOG_TITLE).set_description(info.to_string()).show();
    }));
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    if let Some(dir) = app.internal_data_path() {
        bridge::set_dir(dir.clone());
        config::set_android_data_dir(dir);
    }
    let _ = run(Vec::new(), |options| options.android_app = Some(app));
}
