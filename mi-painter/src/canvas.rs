//! The canvas: the picture on screen at any zoom, in 1024-pixel textures of which only the
//! changed parts are uploaded; panned with the scroll bars, the wheel or the middle button,
//! zoomed with Ctrl+wheel around the pointer. Turns the pointer into presses, drags and
//! releases in picture pixels.

use eframe::egui::{
    self, Color32, CursorIcon, Modifiers, PointerButton, Pos2, Rect, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2, pos2, vec2,
};

use crate::picture::{Area, Picture};

const TEX: usize = 1024;
/// Space around the picture when it's bigger than the view.
const MARGIN: f32 = 24.0;
/// The zoom steps of Zoom In and Zoom Out.
const ZOOMS: [f32; 18] = [
    0.05, 0.1, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0, 24.0, 32.0, 48.0,
    64.0,
];
const PIXELS: TextureOptions = TextureOptions {
    magnification: egui::TextureFilter::Nearest,
    minification: egui::TextureFilter::Linear,
    wrap_mode: egui::TextureWrapMode::ClampToEdge,
    mipmap_mode: None,
};

/// What the pointer did on the canvas, in picture pixels.
pub enum Input {
    Press(Pos2, PointerButton, Modifiers),
    Drag(Pos2, Modifiers),
    Release(Pos2),
}

/// What's drawn over the picture.
pub struct Overlay<'a> {
    /// The selection's outline: its top left in picture pixels and its edges from there.
    pub selection: Option<(isize, isize, &'a [[Pos2; 2]])>,
    /// A rectangle being dragged to add to the selection or take away from it.
    pub dragged: Option<Area>,
    /// The selection's handle, in picture coordinates (`HANDLE` points across on screen).
    pub handle: Option<Pos2>,
    /// The brush's diameter in picture pixels, shown as a circle at the pointer.
    pub brush: Option<f32>,
    /// Text being typed: its box (top left, bottom right) and the caret.
    pub text: Option<((Pos2, Pos2), [Pos2; 2])>,
    pub grid: bool,
    /// Over the picture (another one over the selection with the select tool).
    pub cursor: CursorIcon,
}

/// The selection handle's radius on screen, in points.
pub const HANDLE: f32 = 6.0;

/// The pointer over the picture: a 1-point cross, centred on a screen pixel so the lines stay
/// sharp. A faint light halo keeps it visible on dark parts.
fn crosshair(painter: &egui::Painter, at: Pos2) {
    // 15 points across: an odd size, so the centre is one pixel.
    const R: f32 = 7.0;
    let c = pos2(
        painter.round_to_pixel_center(at.x),
        painter.round_to_pixel_center(at.y),
    );
    let halo = Stroke::new(3.0, Color32::from_white_alpha(110));
    for stroke in [halo, Stroke::new(1.0, Color32::BLACK)] {
        painter.line_segment([c - vec2(R, 0.0), c + vec2(R, 0.0)], stroke);
        painter.line_segment([c - vec2(0.0, R), c + vec2(0.0, R)], stroke);
    }
}

/// A zoom to apply on the next frame, around a point on screen (None: the view's centre).
struct ZoomTo(f32, Option<Pos2>);

pub struct Canvas {
    tiles: Vec<(Area, TextureHandle)>,
    size: (usize, usize),
    checker: Option<TextureHandle>,
    pub zoom: f32,
    zoom_to: Option<ZoomTo>,
    /// Fit the picture in the view on the next frame; true also makes small pictures bigger.
    fit: Option<bool>,
    scroll_to: Option<Vec2>,
    /// The view on screen, as of the last frame.
    view: Rect,
    /// Where the picture's top left is in the view's content (scrolled), last frame.
    origin: Vec2,
    offset: Vec2,
    /// The pointer over the canvas, in picture pixels.
    pub hover: Option<Pos2>,
    /// The button held since a press on the canvas; panning with the middle one.
    down: Option<PointerButton>,
    last: Pos2,
}

impl Canvas {
    pub fn new() -> Self {
        Self {
            tiles: Vec::new(),
            size: (0, 0),
            checker: None,
            zoom: 1.0,
            zoom_to: None,
            fit: Some(false),
            scroll_to: None,
            view: Rect::NOTHING,
            origin: Vec2::ZERO,
            offset: Vec2::ZERO,
            hover: None,
            down: None,
            last: Pos2::ZERO,
        }
    }

    /// A new picture: textures again, fitted to the view (not made bigger).
    pub fn reset(&mut self) {
        self.tiles.clear();
        self.fit = Some(false);
    }

    pub fn fit(&mut self) {
        self.fit = Some(true);
    }

    pub fn zoom_in(&mut self, zoom_in: bool) {
        let next = match zoom_in {
            true => ZOOMS.iter().find(|&&z| z > self.zoom * 1.01),
            false => ZOOMS.iter().rev().find(|&&z| z < self.zoom / 1.01),
        };
        if let Some(&z) = next {
            self.zoom_to = Some(ZoomTo(z, None));
        }
    }

    pub fn actual_size(&mut self) {
        self.zoom_to = Some(ZoomTo(1.0, None));
    }

    /// The top left of what's on screen, in picture pixels (where a paste goes).
    pub fn visible_origin(&self) -> (isize, isize) {
        let p = (self.offset - self.origin) / self.zoom;
        (p.x.max(0.0) as isize, p.y.max(0.0) as isize)
    }

    /// Where picture point `p` is on screen, as of the last frame.
    #[cfg(test)]
    pub fn screen_of(&self, p: Pos2) -> Pos2 {
        self.view.min - self.offset + self.origin + p.to_vec2() * self.zoom
    }

    /// Uploads the pixels of `changed` (all of them after a size change).
    fn sync(&mut self, ctx: &egui::Context, pic: &Picture, changed: Area) {
        if self.size != (pic.w, pic.h) || self.tiles.is_empty() {
            self.size = (pic.w, pic.h);
            self.tiles.clear();
            for y in (0..pic.h).step_by(TEX) {
                for x in (0..pic.w).step_by(TEX) {
                    let a = Area::new(x, y, x + TEX, y + TEX).intersect(pic.area());
                    let tex = ctx.load_texture("picture", pic.color_image(a), PIXELS);
                    self.tiles.push((a, tex));
                }
            }
            return;
        }
        for (a, tex) in &mut self.tiles {
            let part = changed.intersect(*a);
            if !part.is_empty() {
                tex.set_partial(
                    [part.x0 - a.x0, part.y0 - a.y0],
                    pic.color_image(part),
                    PIXELS,
                );
            }
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        pic: &Picture,
        changed: Area,
        overlay: &Overlay,
    ) -> Vec<Input> {
        self.sync(ui.ctx(), pic, changed);
        let checker = self.checker.get_or_insert_with(|| {
            let (light, dark) = (Color32::from_gray(204), Color32::from_gray(153));
            let image = egui::ColorImage::new([2, 2], vec![light, dark, dark, light]);
            let options = TextureOptions {
                wrap_mode: egui::TextureWrapMode::Repeat,
                ..TextureOptions::NEAREST
            };
            ui.ctx().load_texture("checker", image, options)
        });
        let checker = checker.id();
        let img = vec2(pic.w as f32, pic.h as f32);

        // Zooming: picks the scroll offset that keeps the point under the pointer (or the
        // view's centre) in place. On a picture smaller than the view it's centred instead.
        let pointer = ui.input(|i| i.pointer.latest_pos());
        let over_view = pointer.is_some_and(|p| self.view.contains(p));
        let wheel = ui.input(|i| i.zoom_delta());
        if wheel != 1.0 && over_view {
            self.zoom_to = Some(ZoomTo(self.zoom * wheel, pointer));
        }
        if let Some(upscale) = self.fit.take()
            && self.view.is_positive()
        {
            let room = self.view.size() - Vec2::splat(2.0 * MARGIN);
            let z = (room.x / img.x).min(room.y / img.y);
            self.zoom = if upscale { z } else { z.min(1.0) }.clamp(ZOOMS[0], 64.0);
            self.scroll_to = Some(Vec2::ZERO);
        }
        if let Some(ZoomTo(z, at)) = self.zoom_to.take() {
            let z = z.clamp(ZOOMS[0], 64.0);
            let at = at.unwrap_or(self.view.center());
            let p = (at - self.view.min + self.offset - self.origin) / self.zoom;
            self.zoom = z;
            let origin = vec2(MARGIN, MARGIN).max((self.view.size() - img * z) / 2.0);
            self.scroll_to = Some((origin + p * z - (at - self.view.min)).max(Vec2::ZERO));
        }

        let mut area = egui::ScrollArea::both()
            .id_salt("canvas")
            .auto_shrink(false)
            .animated(false)
            // The wheel scrolls (Ctrl+wheel zooms, above); dragging paints.
            .scroll_source(egui::scroll_area::ScrollSource {
                drag: egui::scroll_area::DragScroll::Never,
                ..Default::default()
            });
        if let Some(offset) = self.scroll_to.take() {
            area = area.scroll_offset(offset);
        }
        let mut inputs = Vec::new();
        let out = area.show_viewport(ui, |ui, viewport| {
            let size = (img * self.zoom + Vec2::splat(2.0 * MARGIN)).max(viewport.size());
            let rect = Rect::from_min_size(ui.max_rect().min, size);
            let response = ui.allocate_rect(rect, Sense::click_and_drag());
            self.origin = (size - img * self.zoom) / 2.0;
            let origin = rect.min + self.origin;
            let image = Rect::from_min_size(origin, img * self.zoom);
            let painter = ui.painter();
            let clip = ui.clip_rect();
            painter.rect_filled(clip, 0.0, ui.visuals().extreme_bg_color);

            // Transparency as a checkerboard of 8-point squares, fixed on screen.
            let shown = image.intersect(clip);
            if shown.is_positive() {
                let uv = Rect::from_min_size(
                    ((shown.min - image.min) / 16.0).to_pos2(),
                    shown.size() / 16.0,
                );
                painter.image(checker, shown, uv, Color32::WHITE);
            }
            for (a, tex) in &self.tiles {
                let r = Rect::from_min_max(
                    origin + vec2(a.x0 as f32, a.y0 as f32) * self.zoom,
                    origin + vec2(a.x1 as f32, a.y1 as f32) * self.zoom,
                );
                if r.intersects(clip) {
                    let full = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
                    painter.image(tex.id(), r, full, Color32::WHITE);
                }
            }
            let to_screen = |x: f32, y: f32| origin + vec2(x, y) * self.zoom;

            // The pixel grid, from 8× up.
            if overlay.grid && self.zoom >= 8.0 {
                let line = Stroke::new(1.0, Color32::from_rgba_unmultiplied(128, 128, 128, 90));
                let first = ((shown.min - origin) / self.zoom).floor();
                let last = ((shown.max - origin) / self.zoom).ceil();
                for x in first.x as usize..=last.x as usize {
                    let sx = to_screen(x as f32, 0.0).x;
                    painter.vline(sx, shown.y_range(), line);
                }
                for y in first.y as usize..=last.y as usize {
                    let sy = to_screen(0.0, y as f32).y;
                    painter.hline(shown.x_range(), sy, line);
                }
            }

            // Dashed black on white, along each edge between selected and other pixels.
            let edges = |lo: Pos2, hi: Pos2| {
                let corners = [lo, pos2(hi.x, lo.y), hi, pos2(lo.x, hi.y)];
                [0, 1, 2, 3].map(|i| [corners[i], corners[(i + 1) % 4]])
            };
            let dragged = overlay.dragged.map(|d| {
                edges(
                    pos2(d.x0 as f32, d.y0 as f32),
                    pos2(d.x1 as f32, d.y1 as f32),
                )
            });
            // A pixel of room around the letters.
            let text = overlay
                .text
                .filter(|((lo, hi), _)| hi.x > lo.x)
                .map(|((lo, hi), _)| edges(lo - vec2(1.0, 1.0), hi + vec2(1.0, 1.0)));
            let selected = overlay
                .selection
                .map(|(x, y, edges)| (x as f32, y as f32, edges));
            let dragged = dragged.as_ref().map(|e| (0.0, 0.0, &e[..]));
            let text_edges = text.as_ref().map(|e| (0.0, 0.0, &e[..]));
            for (x, y, edges) in selected.into_iter().chain(dragged).chain(text_edges) {
                for [a, b] in edges {
                    let a = to_screen(x + a.x, y + a.y);
                    let b = to_screen(x + b.x, y + b.y);
                    if !Rect::from_two_pos(a, b).expand(1.0).intersects(clip) {
                        continue;
                    }
                    painter.line_segment([a, b], Stroke::new(1.0, Color32::WHITE));
                    let dashes = egui::Shape::dashed_line(&[a, b], (1.0, Color32::BLACK), 4.0, 4.0);
                    painter.extend(dashes);
                }
            }

            if let Some((_, [a, b])) = overlay.text {
                let (a, b) = (to_screen(a.x, a.y), to_screen(b.x, b.y));
                let x = painter.round_to_pixel_center(a.x);
                let line = [pos2(x, a.y), pos2(x, b.y)];
                painter.line_segment(line, Stroke::new(3.0, Color32::from_white_alpha(160)));
                painter.line_segment(line, Stroke::new(1.0, Color32::BLACK));
            }

            if let Some(h) = overlay.handle {
                let c = to_screen(h.x, h.y);
                painter.circle(c, HANDLE, Color32::WHITE, Stroke::new(1.0, Color32::BLACK));
                painter.circle_filled(c, 1.5, Color32::BLACK);
            }

            // The pointer.
            let to_pic = |s: Pos2| ((s - origin) / self.zoom).to_pos2();
            let (pressed, down, modifiers) = ui.input(|i| {
                let b = [
                    PointerButton::Primary,
                    PointerButton::Secondary,
                    PointerButton::Middle,
                ];
                (
                    b.map(|b| i.pointer.button_pressed(b)),
                    b.map(|b| i.pointer.button_down(b)),
                    i.modifiers,
                )
            });
            if let Some(p) = pointer {
                self.last = p;
            }
            let hovered = response.hovered() && pointer.is_some_and(|p| clip.contains(p));
            self.hover = hovered.then(|| to_pic(self.last));
            if self.down.is_none() && hovered {
                let b = [
                    PointerButton::Primary,
                    PointerButton::Secondary,
                    PointerButton::Middle,
                ];
                if let Some(i) = (0..3).find(|&i| pressed[i]) {
                    self.down = Some(b[i]);
                    if i < 2 {
                        inputs.push(Input::Press(to_pic(self.last), b[i], modifiers));
                    }
                }
            }
            match self.down {
                Some(PointerButton::Middle) if down[2] => {
                    let delta = ui.input(|i| i.pointer.delta());
                    self.scroll_to = Some(viewport.min.to_vec2() - delta);
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                }
                Some(PointerButton::Middle) => self.down = None,
                Some(b) => {
                    let i = if b == PointerButton::Primary { 0 } else { 1 };
                    if down[i] {
                        if ui.input(|i| i.pointer.delta() != Vec2::ZERO) {
                            inputs.push(Input::Drag(to_pic(self.last), modifiers));
                        }
                    } else {
                        inputs.push(Input::Release(to_pic(self.last)));
                        self.down = None;
                    }
                }
                None => {}
            }
            if hovered && self.down != Some(PointerButton::Middle) {
                if let Some(d) = overlay.brush {
                    let r = d / 2.0 * self.zoom;
                    if r >= 3.0 {
                        let at = self.last;
                        painter.circle_stroke(at, r, Stroke::new(1.0, Color32::BLACK));
                        painter.circle_stroke(at, r + 1.0, Stroke::new(1.0, Color32::WHITE));
                    }
                }
                match overlay.cursor {
                    CursorIcon::Crosshair => {
                        ui.ctx().set_cursor_icon(CursorIcon::None);
                        crosshair(painter, self.last);
                    }
                    cursor => ui.ctx().set_cursor_icon(cursor),
                }
            }
        });
        self.view = out.inner_rect;
        self.offset = out.state.clamped_offset();
        inputs
    }
}
