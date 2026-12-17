//! The scan viewer used while reviewing a certificate: zoom, pan, rotate, and
//! PDFs drawn by the OCR engine's own renderer. Images load on a background
//! thread so the window never freezes on a large scan.

use crate::core::Engine;
use eframe::egui::{self, Color32, ColorImage, CursorIcon, Pos2, Rect, Sense, TextureHandle, TextureOptions, Vec2};
use image::RgbaImage;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};

/// Longest side kept in memory. Plenty for reading a certificate at 300 dpi,
/// and within what every graphics card accepts as one texture.
const MAX_SIDE: u32 = 4096;
/// Resolution PDFs are drawn at for viewing.
const PDF_DPI: u32 = 200;
const MIN_ZOOM: f32 = 0.5;
const MAX_ZOOM: f32 = 12.0;

/// Where the scan sits. `zoom` is relative to "whole page fits"; `cx`/`cy` is the
/// point of the page (0–1) shown in the middle. Kept from one certificate to the
/// next, so a zoomed-in subject table stays zoomed in.
#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct View {
    pub zoom: f32,
    pub cx: f32,
    pub cy: f32,
}

impl Default for View {
    fn default() -> Self {
        View { zoom: 1.0, cx: 0.5, cy: 0.5 }
    }
}

type Loaded = Result<Vec<RgbaImage>, String>;

pub struct Scan {
    pub file: String,
    pages: Vec<RgbaImage>,
    page: usize,
    /// Quarter turns clockwise (for phone photos taken sideways). Per certificate.
    turns: u8,
    tex: Option<TextureHandle>,
    loading: Option<Receiver<Loaded>>,
    error: Option<String>,
    want_fit_width: bool,
    /// Screen pixels per image pixel last frame, for the zoom read-out.
    last_scale: f32,
}

/// What the toolbar asked the app to do.
#[derive(Default)]
pub struct Asked {
    pub pop: bool,
    pub open_outside: bool,
}

impl Scan {
    pub fn load(file: &str, engine: &Engine) -> Self {
        let (tx, rx) = channel();
        let path = PathBuf::from(file);
        let engine = engine.clone();
        std::thread::spawn(move || {
            let _ = tx.send(read_pages(&path, &engine));
        });
        Scan {
            file: file.to_string(),
            pages: Vec::new(),
            page: 0,
            turns: 0,
            tex: None,
            loading: Some(rx),
            error: None,
            want_fit_width: false,
            last_scale: 0.0,
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.loading {
            match rx.try_recv() {
                Ok(Ok(pages)) => {
                    self.pages = pages;
                    self.loading = None;
                }
                Ok(Err(e)) => {
                    self.error = Some(e);
                    self.loading = None;
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(60)),
                Err(TryRecvError::Disconnected) => {
                    self.error = Some("the preview stopped unexpectedly".into());
                    self.loading = None;
                }
            }
        }
        if self.tex.is_none() {
            if let Some(img) = self.pages.get(self.page) {
                let img = match self.turns % 4 {
                    1 => image::imageops::rotate90(img),
                    2 => image::imageops::rotate180(img),
                    3 => image::imageops::rotate270(img),
                    _ => img.clone(),
                };
                let ci = ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
                let opts = TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..TextureOptions::LINEAR };
                self.tex = Some(ctx.load_texture(format!("scan:{}", self.file), ci, opts));
            }
        }
    }

    /// Toolbar plus the zoomable page, filling the space given.
    /// `popped` says whether the viewer is in its own window (for the pop button's label).
    pub fn show(&mut self, ui: &mut egui::Ui, view: &mut View, popped: bool) -> Asked {
        self.poll(ui.ctx());
        let mut asked = Asked::default();

        ui.horizontal_wrapped(|ui| {
            let ready = self.tex.is_some();
            ui.add_enabled_ui(ready, |ui| {
                if ui.button("Fit page").on_hover_text("Whole page (double-click the scan)").clicked() {
                    *view = View::default();
                }
                if ui.button("Fit width").clicked() {
                    self.want_fit_width = true;
                }
                if ui.button("−").on_hover_text("Zoom out (scroll down)").clicked() {
                    view.zoom = (view.zoom / 1.25).clamp(MIN_ZOOM, MAX_ZOOM);
                }
                ui.label(if ready { format!("{:.0}%", self.last_scale * 100.0) } else { "—".into() })
                    .on_hover_text("100% = one scan pixel per screen pixel");
                if ui.button("+").on_hover_text("Zoom in (scroll up)").clicked() {
                    view.zoom = (view.zoom * 1.25).clamp(MIN_ZOOM, MAX_ZOOM);
                }
                if ui.button("⟳ Rotate").on_hover_text("Turn a quarter clockwise").clicked() {
                    self.turns = (self.turns + 1) % 4;
                    self.tex = None;
                }
            });
            if self.pages.len() > 1 {
                ui.separator();
                if ui.add_enabled(self.page > 0, egui::Button::new("◀")).clicked() {
                    self.page -= 1;
                    self.tex = None;
                }
                ui.label(format!("Page {} of {}", self.page + 1, self.pages.len()));
                if ui.add_enabled(self.page + 1 < self.pages.len(), egui::Button::new("▶")).clicked() {
                    self.page += 1;
                    self.tex = None;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Open in Windows").on_hover_text("Open with the usual photo or PDF program").clicked() {
                    asked.open_outside = true;
                }
                let (label, tip) = if popped {
                    ("⧉ Put back", "Show the scan beside the fields again")
                } else {
                    ("⧉ Pop out", "Show the scan in its own window, e.g. on a second monitor")
                };
                if ui.button(label).on_hover_text(tip).clicked() {
                    asked.pop = true;
                }
            });
        });
        ui.add_space(2.0);
        // The texture may only exist after this frame's poll (e.g. after rotating)
        self.poll(ui.ctx());
        self.canvas(ui, view);
        asked
    }

    fn canvas(&mut self, ui: &mut egui::Ui, view: &mut View) {
        let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);

        let Some(tex) = &self.tex else {
            let msg = match &self.error {
                Some(e) => format!("Couldn't show this scan: {e}\nUse Open in Windows instead."),
                None => "Loading the scan…".to_string(),
            };
            painter.text(rect.center(), egui::Align2::CENTER_CENTER, msg, egui::FontId::proportional(15.0), ui.visuals().weak_text_color());
            return;
        };

        let img = tex.resolution_vec2();
        let fit = (rect.width() / img.x).min(rect.height() / img.y);
        let scale_of = |v: &View| fit * v.zoom;

        if std::mem::take(&mut self.want_fit_width) {
            view.zoom = ((rect.width() / img.x) / fit).clamp(MIN_ZOOM, MAX_ZOOM);
            view.cx = 0.5;
            // Start at the top of the page
            view.cy = (rect.height() / 2.0) / (img.y * scale_of(view));
        }

        // Zoom with the wheel (or Ctrl+wheel / pinch) around the pointer
        if let Some(p) = resp.hover_pos() {
            let (scroll, pinch) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let f = pinch * (scroll * 0.0015).exp();
            if (f - 1.0).abs() > 1e-4 {
                zoom_at(view, rect, img, fit, p, f);
            }
        }
        if resp.double_clicked() {
            if view.zoom < 1.8 {
                if let Some(p) = resp.interact_pointer_pos() {
                    zoom_at(view, rect, img, fit, p, 3.0 / view.zoom);
                }
            } else {
                *view = View::default();
            }
        }
        if resp.dragged() {
            let d = resp.drag_delta();
            let s = scale_of(view);
            view.cx -= d.x / (img.x * s);
            view.cy -= d.y / (img.y * s);
        }
        view.cx = view.cx.clamp(0.0, 1.0);
        view.cy = view.cy.clamp(0.0, 1.0);

        let s = scale_of(view);
        self.last_scale = s;
        let size = img * s;
        let top_left = rect.center() - Vec2::new(view.cx * size.x, view.cy * size.y);
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        painter.image(tex.id(), Rect::from_min_size(top_left, size), uv, Color32::WHITE);

        if resp.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        } else if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }
    }
}

/// Change the zoom by `f` keeping the page point under `p` where it is.
fn zoom_at(view: &mut View, rect: Rect, img: Vec2, fit: f32, p: Pos2, f: f32) {
    let c = rect.center();
    let old = fit * view.zoom;
    let ux = view.cx + (p.x - c.x) / (img.x * old);
    let uy = view.cy + (p.y - c.y) / (img.y * old);
    view.zoom = (view.zoom * f).clamp(MIN_ZOOM, MAX_ZOOM);
    let new = fit * view.zoom;
    view.cx = ux - (p.x - c.x) / (img.x * new);
    view.cy = uy - (p.y - c.y) / (img.y * new);
}

fn read_pages(path: &Path, engine: &Engine) -> Loaded {
    let ext = path.extension().and_then(|x| x.to_str()).unwrap_or("").to_lowercase();
    if ext == "pdf" {
        let dir = std::env::temp_dir().join("certificate-scanner-preview").join(format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let result = engine
            .render_pages(path, &dir, PDF_DPI)
            .map_err(|e| format!("{e:#}"))
            .and_then(|files| files.iter().map(|f| open_image(f)).collect());
        let _ = std::fs::remove_dir_all(&dir);
        result
    } else {
        open_image(path).map(|i| vec![i])
    }
}

fn open_image(path: &Path) -> Result<RgbaImage, String> {
    let img = image::open(path).map_err(|e| e.to_string())?;
    let img = if img.width().max(img.height()) > MAX_SIDE {
        img.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    Ok(img.to_rgba8())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_keeps_the_point_under_the_pointer() {
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 1000.0));
        let img = Vec2::new(2000.0, 2800.0);
        let fit = (800.0f32 / 2000.0).min(1000.0 / 2800.0);
        let mut v = View::default();
        let p = Pos2::new(600.0, 300.0);
        let before = |v: &View| {
            let s = fit * v.zoom;
            (v.cx + (p.x - 400.0) / (img.x * s), v.cy + (p.y - 500.0) / (img.y * s))
        };
        let a = before(&v);
        zoom_at(&mut v, rect, img, fit, p, 2.5);
        let b = before(&v);
        assert!((a.0 - b.0).abs() < 1e-5 && (a.1 - b.1).abs() < 1e-5);
        assert!((v.zoom - 2.5).abs() < 1e-6);
    }
}
