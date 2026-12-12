use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use chequer_core::document::{Document, Resample};
use chequer_core::io::SaveOptions;
use chequer_core::raster::Raster;
use chequer_core::sprite_sheet::{self, ExportMode, ExportSettings, FORMATS, FrameOrder, LOOPS_MAX, Metadata, Preview, SCALE_MAX, SPACING_MAX, SPEED_MAX, SPEED_MIN};
use eframe::egui::{self, Color32, Context, Rect, Sense, TextureHandle, TextureOptions, Ui, Vec2, vec2};

use crate::app::App;
use crate::dialogs::{extension_label, form_row, format_options};
use crate::i18n::{Text, t};
use crate::modal::{ok_cancel, title_bar};
use crate::skin;
use crate::widgets::{DragSpec, SLIDER_ROW_HEIGHT, choice_combo, drag_value, labeled};

const SETTINGS_WIDTH: f32 = 340.0;
const PREVIEW_SIZE: Vec2 = vec2(380.0, 300.0);
const SHEET_PREVIEW_SIDE: u32 = 760;
const FRAME_PREVIEW_SIDE: u32 = 400;
const COMBO_WIDTH: f32 = 170.0;
const FIELD_WIDTH: f32 = 64.0;
const PREFIX_WIDTH: f32 = 150.0;
const PERCENT: u64 = 100;
const MIN_DELAY_MS: u64 = 10;
const WHITE: [u8; 4] = [255, 255, 255, 255];

pub struct ExportDialog {
    tab: usize,
    settings: ExportSettings,
    count: u32,
    path: Option<PathBuf>,
    document: Arc<Document>,
    requested: Option<ExportSettings>,
    busy: bool,
    tx: Sender<Preview>,
    rx: Receiver<Preview>,
    textures: Vec<TextureHandle>,
    durations: Vec<u32>,
    base_size: (u32, u32),
    shown_count: usize,
}

fn shrunk(raster: Raster, side: u32) -> Raster {
    let longest = raster.width().max(raster.height());
    if longest <= side {
        return raster;
    }
    let factor = side as f32 / longest as f32;
    let (width, height) = (((raster.width() as f32 * factor).round() as u32).max(1), ((raster.height() as f32 * factor).round() as u32).max(1));
    raster.resized(width, height, Resample::Anisotropic)
}

fn spec(suffix: &'static str) -> DragSpec {
    DragSpec { suffix, max_decimals: Some(0), ..DragSpec::default() }
}

impl ExportDialog {
    pub fn new(tab: usize, settings: ExportSettings, path: Option<PathBuf>, count: u32, document: Document) -> Self {
        let (tx, rx) = channel();
        Self {
            tab,
            settings,
            count,
            path,
            document: Arc::new(document),
            requested: None,
            busy: false,
            tx,
            rx,
            textures: Vec::new(),
            durations: Vec::new(),
            base_size: (1, 1),
            shown_count: 0,
        }
    }

    fn refresh(&mut self, ctx: &Context) {
        while let Ok(preview) = self.rx.try_recv() {
            self.busy = false;
            let side = if preview.frames.len() == 1 { SHEET_PREVIEW_SIDE } else { FRAME_PREVIEW_SIDE };
            self.durations.clear();
            self.textures.clear();
            for (index, (raster, duration)) in preview.frames.into_iter().enumerate() {
                let raster = shrunk(raster, side);
                let image = egui::ColorImage::from_rgba_unmultiplied([raster.width() as usize, raster.height() as usize], raster.as_bytes());
                self.textures.push(ctx.load_texture(format!("export-preview-{index}"), image, TextureOptions::NEAREST));
                self.durations.push(duration);
            }
            self.base_size = preview.size;
            self.shown_count = preview.count;
        }
        let key = self.settings.preview_key();
        if !self.busy && self.requested.as_ref() != Some(&key) {
            self.requested = Some(key.clone());
            self.busy = true;
            let (document, tx, ctx) = (self.document.clone(), self.tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                let _ = tx.send(sprite_sheet::preview(&document, &key));
                ctx.request_repaint();
            });
        }
    }

    fn current_frame(&self, ctx: &Context) -> usize {
        if self.textures.len() <= 1 {
            return 0;
        }
        let speed = if self.settings.mode == ExportMode::Gif { self.settings.speed.max(1) as u64 } else { PERCENT };
        let delays: Vec<u64> = self.durations.iter().map(|&d| (d as u64 * PERCENT / speed).max(MIN_DELAY_MS)).collect();
        let total: u64 = delays.iter().sum();
        let now = (ctx.input(|i| i.time) * 1000.0) as u64 % total.max(1);
        let mut elapsed = 0;
        for (index, delay) in delays.iter().enumerate() {
            if now < elapsed + delay {
                ctx.request_repaint_after(Duration::from_millis(elapsed + delay - now));
                return index;
            }
            elapsed += delay;
        }
        0
    }
}

fn settings_ui(ui: &mut Ui, skin: &skin::Skin, d: &mut ExportDialog) {
    let count = d.count.max(1);
    let s = &mut d.settings;
    let size = [FIELD_WIDTH, SLIDER_ROW_HEIGHT];
    form_row(ui, t(Text::ExportMode), |ui| {
        let modes = [(ExportMode::Sheet, t(Text::ExportModeSheet)), (ExportMode::Gif, t(Text::ExportModeGif)), (ExportMode::Frames, t(Text::ExportModeFrames))];
        choice_combo(ui, skin, "export-mode", COMBO_WIDTH, &mut s.mode, &modes);
    });
    if s.mode != ExportMode::Gif {
        form_row(ui, t(Text::FileFormat), |ui| {
            let mut extension = s.format.extension();
            if choice_combo(ui, skin, "export-format", COMBO_WIDTH, &mut extension, &labeled(FORMATS, extension_label)) {
                if let Some(format) = SaveOptions::for_extension(extension) {
                    s.format = format;
                }
            }
        });
        format_options(ui, skin, &mut s.format);
    }
    ui.separator();
    form_row(ui, t(Text::ExportOrder), |ui| {
        let orders = [(FrameOrder::Forward, t(Text::ExportOrderForward)), (FrameOrder::Reverse, t(Text::ExportOrderReverse)), (FrameOrder::PingPong, t(Text::ExportOrderPingPong))];
        choice_combo(ui, skin, "export-order", COMBO_WIDTH, &mut s.order, &orders);
    });
    form_row(ui, t(Text::ExportRange), |ui| {
        let mut to = s.to.min(count);
        let mut from = s.from.clamp(1, to);
        drag_value(ui, skin, &mut from, 1..=to, size, &spec(""));
        drag_value(ui, skin, &mut to, from..=count, size, &spec(""));
        s.from = from;
        s.to = to;
    });
    if s.mode == ExportMode::Sheet {
        sheet_ui(ui, skin, s, count);
    }
    ui.separator();
    ui.horizontal(|ui| {
        let mut on = s.background.is_some();
        if ui.checkbox(&mut on, t(Text::ExportBackground)).changed() {
            let current = s.background.unwrap_or(WHITE);
            s.background = on.then_some(current);
        }
        if let Some(color) = &mut s.background {
            crate::color_popup::color_button(ui, skin, color, false);
        }
    });
    if s.mode == ExportMode::Gif {
        form_row(ui, t(Text::ExportSpeed), |ui| {
            drag_value(ui, skin, &mut s.speed, SPEED_MIN..=SPEED_MAX, size, &spec(" %"));
        });
        form_row(ui, t(Text::ExportLoops), |ui| {
            drag_value(ui, skin, &mut s.loops, 0..=LOOPS_MAX, size, &spec(""));
        });
    } else {
        ui.checkbox(&mut s.zip, t(Text::ExportZip));
        if s.mode == ExportMode::Frames && !s.zip {
            ui.label(egui::RichText::new(t(Text::ExportFramesHint)).color(skin::theme().ink_dim).small());
        }
    }
    ui.separator();
    ui.horizontal(|ui| {
        ui.checkbox(&mut s.scale_on, t(Text::ExportScale));
        let enabled = s.scale_on;
        ui.add_enabled_ui(enabled, |ui| {
            drag_value(ui, skin, &mut s.scale, 1..=SCALE_MAX, size, &spec(" ×"));
        });
    });
}

fn sheet_ui(ui: &mut Ui, skin: &skin::Skin, s: &mut ExportSettings, count: u32) {
    let size = [FIELD_WIDTH, SLIDER_ROW_HEIGHT];
    ui.separator();
    if ui.checkbox(&mut s.optimize, t(Text::ExportOptimize)).changed() && s.optimize && s.meta == Metadata::None {
        s.meta = Metadata::Json;
    }
    if s.optimize {
        ui.label(egui::RichText::new(t(Text::ExportOptimizeHint)).color(skin::theme().ink_dim).small());
    }
    let frames = sprite_sheet::frame_sequence(count as usize, s.from, s.to, s.order).len().max(1) as u32;
    let enabled = !s.optimize;
    ui.add_enabled_ui(enabled, |ui| {
        let (mut columns, mut rows) = sprite_sheet::grid_dims(frames, s.columns, s.column_major);
        let (columns_before, rows_before) = (columns, rows);
        form_row(ui, t(Text::ExportColumns), |ui| {
            drag_value(ui, skin, &mut columns, 1..=frames, size, &spec(""));
        });
        form_row(ui, t(Text::ExportRows), |ui| {
            drag_value(ui, skin, &mut rows, 1..=frames, size, &spec(""));
        });
        if columns != columns_before {
            s.columns = columns;
        } else if rows != rows_before {
            s.columns = frames.div_ceil(rows);
        }
        form_row(ui, t(Text::ExportFill), |ui| {
            let fills = [(false, t(Text::ExportByRows)), (true, t(Text::ExportByColumns))];
            choice_combo(ui, skin, "export-fill", COMBO_WIDTH, &mut s.column_major, &fills);
        });
    });
    form_row(ui, t(Text::ExportSpacing), |ui| {
        drag_value(ui, skin, &mut s.spacing, 0..=SPACING_MAX, size, &spec(" px"));
    });
    form_row(ui, t(Text::ExportMargin), |ui| {
        drag_value(ui, skin, &mut s.margin, 0..=SPACING_MAX, size, &spec(" px"));
    });
    ui.checkbox(&mut s.extrude, t(Text::ExportExtrude));
    form_row(ui, t(Text::ExportMeta), |ui| {
        let metas = [(Metadata::None, t(Text::ExportMetaNone)), (Metadata::Json, "JSON (Aseprite)"), (Metadata::Xml, "XML (Sparrow)")];
        choice_combo(ui, skin, "export-meta", COMBO_WIDTH, &mut s.meta, &metas);
    });
    if s.meta == Metadata::Xml {
        form_row(ui, t(Text::ExportPrefix), |ui| {
            ui.add(egui::TextEdit::singleline(&mut s.prefix).desired_width(PREFIX_WIDTH));
        });
    }
}

fn preview_ui(ui: &mut Ui, ctx: &Context, skin: &skin::Skin, d: &ExportDialog, size: Vec2) {
    let (frame, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter_at(frame);
    painter.rect_filled(frame, 0.0, skin::theme().field);
    if let Some(texture) = d.textures.get(d.current_frame(ctx)) {
        let image = texture.size_vec2();
        let fit = (frame.width() / image.x).min(frame.height() / image.y);
        let shown = Rect::from_center_size(frame.center(), image * fit);
        skin.paint_checker(&painter, shown, shown.min);
        painter.image(texture.id(), shown, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
    }
}

impl App {
    pub(crate) fn export_dialog(&mut self, ui: &mut Ui, ctx: &Context, skin: &skin::Skin, d: &mut ExportDialog) -> bool {
        title_bar(ui, t(Text::ExportTitle));
        d.refresh(ctx);
        let side_by_side = ui.available_width() >= SETTINGS_WIDTH + PREVIEW_SIZE.x + ui.spacing().item_spacing.x;
        let factor = d.settings.scale_factor();
        let info = format!("{}: {}×{}    {}: {}", t(Text::ExportSize), d.base_size.0 * factor, d.base_size.1 * factor, t(Text::ExportFrameCount), d.shown_count);
        if side_by_side {
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(SETTINGS_WIDTH);
                    settings_ui(ui, skin, d);
                });
                ui.vertical(|ui| {
                    preview_ui(ui, ctx, skin, d, PREVIEW_SIZE);
                    ui.label(&info);
                });
            });
        } else {
            settings_ui(ui, skin, d);
            let width = ui.available_width();
            preview_ui(ui, ctx, skin, d, vec2(width, width * PREVIEW_SIZE.y / PREVIEW_SIZE.x));
            ui.label(&info);
        }
        let (ok, cancel) = ok_cancel(ui, skin, true);
        if ok {
            let settings = d.settings.clone();
            match d.path.take() {
                Some(path) => self.write_export(d.tab, path, settings),
                None => self.pick_export_path(ctx, d.tab, settings),
            }
        }
        !(ok || cancel)
    }
}
