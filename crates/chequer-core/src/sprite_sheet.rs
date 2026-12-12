use std::io::{Cursor, Write};
use std::path::Path;

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::document::{Document, MAX_SIDE, Resample};
use crate::geom::{IPoint, IRect};
use crate::io::{IoError, PngColor, PngCompression, SaveOptions, encode, encode_gif_frames};
use crate::ora::invalid;
use crate::raster::{Raster, Rgba, over};

pub const SPEED_MIN: u32 = 10;
pub const SPEED_MAX: u32 = 1000;
pub const SCALE_MAX: u32 = 16;
pub const SPACING_MAX: u32 = 256;
pub const LOOPS_MAX: u32 = 1000;
pub const FORMATS: [&str; 5] = ["png", "webp", "bmp", "tga", "tif"];

const MIN_DELAY_MS: u64 = 10;
const PERCENT: u64 = 100;
const EXTRUDE_SPACING: u32 = 2;
const EXTRUDE_MARGIN: u32 = 1;
const SHELF_SLACK: f64 = 1.1;
const DEFAULT_NAME: &str = "animation";
const DEFAULT_PREFIX: &str = "frame";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportMode {
    Sheet,
    Gif,
    Frames,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameOrder {
    Forward,
    Reverse,
    PingPong,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metadata {
    None,
    Json,
    Xml,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExportSettings {
    pub mode: ExportMode,
    pub format: SaveOptions,
    pub columns: u32,
    pub column_major: bool,
    pub spacing: u32,
    pub margin: u32,
    pub extrude: bool,
    pub optimize: bool,
    pub background: Option<Rgba>,
    pub meta: Metadata,
    pub prefix: String,
    pub zip: bool,
    pub scale_on: bool,
    pub scale: u32,
    pub order: FrameOrder,
    pub from: u32,
    pub to: u32,
    pub speed: u32,
    pub loops: u32,
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            mode: ExportMode::Sheet,
            format: SaveOptions::Png { color: PngColor::Auto, compression: PngCompression::Default },
            columns: 4,
            column_major: false,
            spacing: 0,
            margin: 0,
            extrude: false,
            optimize: false,
            background: None,
            meta: Metadata::None,
            prefix: String::new(),
            zip: false,
            scale_on: false,
            scale: 2,
            order: FrameOrder::Forward,
            from: 1,
            to: u32::MAX,
            speed: PERCENT as u32,
            loops: 0,
        }
    }
}

impl ExportSettings {
    pub fn scale_factor(&self) -> u32 {
        if self.scale_on { self.scale.clamp(1, SCALE_MAX) } else { 1 }
    }

    /// Only what changes the rendered preview; speed, loops, scale and file options are applied later.
    pub fn preview_key(&self) -> ExportSettings {
        ExportSettings {
            format: ExportSettings::default().format,
            meta: Metadata::None,
            prefix: String::new(),
            zip: false,
            scale_on: false,
            speed: PERCENT as u32,
            loops: 0,
            ..self.clone()
        }
    }
}

#[derive(Clone, Debug)]
pub struct Cell {
    pub frame: usize,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub offset_x: u32,
    pub offset_y: u32,
    pub duration_ms: u32,
}

pub struct Sheet {
    pub raster: Raster,
    pub cells: Vec<Cell>,
    pub source: (u32, u32),
}

pub struct Preview {
    pub frames: Vec<(Raster, u32)>,
    pub size: (u32, u32),
    pub count: usize,
}

pub fn frame_sequence(count: usize, from: u32, to: u32, order: FrameOrder) -> Vec<usize> {
    if count == 0 {
        return Vec::new();
    }
    let last = count - 1;
    let from = (from.max(1) as usize - 1).min(last);
    let to = (to.max(1) as usize - 1).clamp(from, last);
    let forward: Vec<usize> = (from..=to).collect();
    match order {
        FrameOrder::Forward => forward,
        FrameOrder::Reverse => forward.into_iter().rev().collect(),
        FrameOrder::PingPong => {
            let mut sequence = forward;
            sequence.extend((from + 1..to).rev());
            sequence
        }
    }
}

pub fn grid_dims(count: u32, columns: u32, column_major: bool) -> (u32, u32) {
    let count = count.max(1);
    let columns = columns.clamp(1, count);
    let rows = count.div_ceil(columns);
    if column_major { (count.div_ceil(rows), rows) } else { (columns, rows) }
}

fn gaps(settings: &ExportSettings) -> (u32, u32) {
    if settings.extrude {
        (settings.spacing.max(EXTRUDE_SPACING), settings.margin.max(EXTRUDE_MARGIN))
    } else {
        (settings.spacing, settings.margin)
    }
}

fn visible_rect(raster: &Raster) -> IRect {
    let bounds = raster.content_bounds();
    if bounds.is_empty() { IRect::new(0, 0, 1, 1) } else { bounds }
}

fn grid_positions(count: usize, cell: (u32, u32), settings: &ExportSettings, spacing: u32, margin: u32) -> (Vec<(u32, u32)>, u32, u32) {
    let (columns, rows) = grid_dims(count as u32, settings.columns, settings.column_major);
    let positions = (0..count as u32)
        .map(|k| {
            let (column, row) = if settings.column_major { (k / rows, k % rows) } else { (k % columns, k / columns) };
            (margin + column * (cell.0 + spacing), margin + row * (cell.1 + spacing))
        })
        .collect();
    (positions, 2 * margin + columns * cell.0 + (columns - 1) * spacing, 2 * margin + rows * cell.1 + (rows - 1) * spacing)
}

fn shelf_positions(pieces: &[Raster], spacing: u32, margin: u32) -> (Vec<(u32, u32)>, u32, u32) {
    let area: f64 = pieces.iter().map(|p| (p.width() + spacing) as f64 * (p.height() + spacing) as f64).sum();
    let widest = pieces.iter().map(Raster::width).max().unwrap_or(1);
    let target = ((area * SHELF_SLACK).sqrt().ceil() as u32).max(widest);
    let mut order: Vec<usize> = (0..pieces.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(pieces[i].height()));
    let mut positions = vec![(0, 0); pieces.len()];
    let (mut x, mut y, mut row_height, mut right) = (0u32, 0u32, 0u32, 0u32);
    for i in order {
        let (w, h) = (pieces[i].width(), pieces[i].height());
        if x > 0 && x + w > target {
            x = 0;
            y += row_height + spacing;
            row_height = 0;
        }
        positions[i] = (margin + x, margin + y);
        right = right.max(x + w);
        x += w + spacing;
        row_height = row_height.max(h);
    }
    (positions, right + 2 * margin, y + row_height + 2 * margin)
}

fn extrude_edges(sheet: &mut Raster, piece: &Raster, x: u32, y: u32) {
    let (w, h) = (piece.width(), piece.height());
    for i in 0..w {
        sheet.set(x + i, y - 1, piece.get(i, 0));
        sheet.set(x + i, y + h, piece.get(i, h - 1));
    }
    for i in 0..h {
        sheet.set(x - 1, y + i, piece.get(0, i));
        sheet.set(x + w, y + i, piece.get(w - 1, i));
    }
    sheet.set(x - 1, y - 1, piece.get(0, 0));
    sheet.set(x + w, y - 1, piece.get(w - 1, 0));
    sheet.set(x - 1, y + h, piece.get(0, h - 1));
    sheet.set(x + w, y + h, piece.get(w - 1, h - 1));
}

fn fill_under(raster: &mut Raster, background: Rgba) {
    for y in 0..raster.height() {
        for x in 0..raster.width() {
            raster.set(x, y, over(background, raster.get(x, y)));
        }
    }
}

fn scaled(raster: Raster, factor: u32) -> Raster {
    if factor <= 1 { raster } else { raster.resized(raster.width() * factor, raster.height() * factor, Resample::Nearest) }
}

pub fn build(document: &Document, settings: &ExportSettings) -> Sheet {
    let sequence = frame_sequence(document.frame_count(), settings.from, settings.to, settings.order);
    let (spacing, margin) = gaps(settings);
    let source = (document.width(), document.height());
    let frames: Vec<Raster> = sequence.iter().map(|&index| document.flattened_frame(index, document.bounds())).collect();
    let rects: Vec<IRect> = frames.iter().map(|f| if settings.optimize { visible_rect(f) } else { f.bounds() }).collect();
    let pieces: Vec<Raster> = frames.iter().zip(&rects).map(|(frame, rect)| frame.crop(*rect)).collect();
    let (positions, width, height) = if settings.optimize {
        shelf_positions(&pieces, spacing, margin)
    } else {
        grid_positions(pieces.len(), source, settings, spacing, margin)
    };
    let mut raster = Raster::transparent(width.max(1), height.max(1));
    for (piece, &(x, y)) in pieces.iter().zip(&positions) {
        raster.blit(piece, IPoint::new(x as i32, y as i32));
        if settings.extrude {
            extrude_edges(&mut raster, piece, x, y);
        }
    }
    if let Some(background) = settings.background {
        fill_under(&mut raster, background);
    }
    let cells = sequence
        .iter()
        .zip(rects.iter().zip(&positions))
        .map(|(&frame, (rect, &(x, y)))| Cell {
            frame,
            x,
            y,
            w: rect.width() as u32,
            h: rect.height() as u32,
            offset_x: rect.x0 as u32,
            offset_y: rect.y0 as u32,
            duration_ms: document.frames()[frame].duration_ms,
        })
        .collect();
    Sheet { raster, cells, source }
}

pub fn animation_frames(document: &Document, settings: &ExportSettings, scale: u32, speed: u32) -> Vec<(Raster, u32)> {
    frame_sequence(document.frame_count(), settings.from, settings.to, settings.order)
        .into_iter()
        .map(|index| {
            let mut raster = document.flattened_frame(index, document.bounds());
            if let Some(background) = settings.background {
                fill_under(&mut raster, background);
            }
            let duration = (document.frames()[index].duration_ms as u64 * PERCENT / speed.max(1) as u64).max(MIN_DELAY_MS);
            (scaled(raster, scale), duration as u32)
        })
        .collect()
}

pub fn preview(document: &Document, settings: &ExportSettings) -> Preview {
    match settings.mode {
        ExportMode::Sheet => {
            let sheet = build(document, settings);
            let size = (sheet.raster.width(), sheet.raster.height());
            Preview { count: sheet.cells.len(), frames: vec![(sheet.raster, 0)], size }
        }
        ExportMode::Gif | ExportMode::Frames => {
            let frames = animation_frames(document, settings, 1, PERCENT as u32);
            let size = frames.first().map_or((1, 1), |(raster, _)| (raster.width(), raster.height()));
            Preview { count: frames.len(), frames, size }
        }
    }
}

fn escape_attribute(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn is_trimmed(cell: &Cell, source: (u32, u32)) -> bool {
    cell.offset_x != 0 || cell.offset_y != 0 || cell.w != source.0 || cell.h != source.1
}

fn json_text(sheet: &Sheet, size: (u32, u32), scale: u32, image: &str, stem: &str) -> String {
    let frames: Vec<serde_json::Value> = sheet
        .cells
        .iter()
        .enumerate()
        .map(|(index, c)| {
            serde_json::json!({
                "filename": format!("{stem} {index}"),
                "frame": { "x": c.x * scale, "y": c.y * scale, "w": c.w * scale, "h": c.h * scale },
                "rotated": false,
                "trimmed": is_trimmed(c, sheet.source),
                "spriteSourceSize": { "x": c.offset_x * scale, "y": c.offset_y * scale, "w": c.w * scale, "h": c.h * scale },
                "sourceSize": { "w": sheet.source.0 * scale, "h": sheet.source.1 * scale },
                "duration": c.duration_ms,
            })
        })
        .collect();
    let document = serde_json::json!({
        "frames": frames,
        "meta": {
            "app": "Chequer",
            "image": image,
            "format": "RGBA8888",
            "size": { "w": size.0, "h": size.1 },
            "scale": "1",
        },
    });
    serde_json::to_string_pretty(&document).unwrap_or_default()
}

fn xml_text(sheet: &Sheet, scale: u32, image: &str, prefix: &str) -> String {
    let prefix = if prefix.trim().is_empty() { DEFAULT_PREFIX } else { prefix };
    let mut out = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<TextureAtlas imagePath=\"{}\">\n", escape_attribute(image));
    for (index, c) in sheet.cells.iter().enumerate() {
        out.push_str(&format!(
            "\t<SubTexture name=\"{}{index:04}\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"",
            escape_attribute(prefix),
            c.x * scale,
            c.y * scale,
            c.w * scale,
            c.h * scale
        ));
        if is_trimmed(c, sheet.source) {
            out.push_str(&format!(
                " frameX=\"-{}\" frameY=\"-{}\" frameWidth=\"{}\" frameHeight=\"{}\"",
                c.offset_x * scale,
                c.offset_y * scale,
                sheet.source.0 * scale,
                sheet.source.1 * scale
            ));
        }
        out.push_str("/>\n");
    }
    out.push_str("</TextureAtlas>\n");
    out
}

fn write_zip(path: &Path, entries: &[(String, Vec<u8>)]) -> Result<(), IoError> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, bytes) in entries {
        writer.start_file(name.as_str(), options).map_err(invalid)?;
        writer.write_all(bytes)?;
    }
    std::fs::write(path, writer.finish().map_err(invalid)?.into_inner())?;
    Ok(())
}

fn write_entries(path: &Path, zip: bool, entries: Vec<(String, Vec<u8>)>) -> Result<(), IoError> {
    if zip {
        return write_zip(&path.with_extension("zip"), &entries);
    }
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    for (name, bytes) in entries {
        std::fs::write(folder.join(name), bytes)?;
    }
    Ok(())
}

fn check_size(width: u32, height: u32) -> Result<(), IoError> {
    if width > MAX_SIDE || height > MAX_SIDE { Err(IoError::TooLarge { width, height }) } else { Ok(()) }
}

pub fn export(document: &Document, settings: &ExportSettings, path: &Path) -> Result<(), IoError> {
    let stem = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| DEFAULT_NAME.to_owned());
    let scale = settings.scale_factor();
    match settings.mode {
        ExportMode::Gif => {
            check_size(document.width() * scale, document.height() * scale)?;
            let frames = animation_frames(document, settings, scale, settings.speed);
            std::fs::write(path.with_extension("gif"), encode_gif_frames(&frames, settings.loops)?)?;
        }
        ExportMode::Frames => {
            check_size(document.width() * scale, document.height() * scale)?;
            let extension = settings.format.extension();
            let mut entries = Vec::new();
            for (index, (raster, _)) in animation_frames(document, settings, scale, PERCENT as u32).iter().enumerate() {
                entries.push((format!("{stem}_{index:04}.{extension}"), encode(raster, &settings.format)?));
            }
            write_entries(path, settings.zip, entries)?;
        }
        ExportMode::Sheet => {
            let sheet = build(document, settings);
            let size = (sheet.raster.width() * scale, sheet.raster.height() * scale);
            check_size(size.0, size.1)?;
            let extension = settings.format.extension();
            let image = format!("{stem}.{extension}");
            let mut entries = vec![(image.clone(), encode(&scaled(sheet.raster.clone(), scale), &settings.format)?)];
            match settings.meta {
                Metadata::None => {}
                Metadata::Json => entries.push((format!("{stem}.json"), json_text(&sheet, size, scale, &image, &stem).into_bytes())),
                Metadata::Xml => entries.push((format!("{stem}.xml"), xml_text(&sheet, scale, &image, &settings.prefix).into_bytes())),
            }
            write_entries(path, settings.zip, entries)?;
        }
    }
    Ok(())
}
