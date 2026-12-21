//! The open picture, its history and selection, and what the tools do with the pointer.

use std::path::PathBuf;

use eframe::egui::{Modifiers, Pos2};

use crate::draw::{self, ShapeFill, ShapeStyle, Stroke};
use crate::history::{Edit, History, Patch};
use crate::picture::{Area, CLEAR, Picture, Rgba};
use crate::selection::Selection;
use crate::text::{self, Laid, TextStyle};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Select,
    Pencil,
    Brush,
    Eraser,
    Line,
    Rectangle,
    Ellipse,
    Fill,
    Picker,
    Text,
}

/// The tool settings in the toolbar.
#[derive(Clone, Copy)]
pub struct Options {
    /// Brush, eraser and line width, and the outline of shapes.
    pub size: f32,
    /// Anti-aliased edges for the brush, eraser, line and shapes.
    pub smooth: bool,
    pub fill: ShapeFill,
    /// For the fill bucket, 0..=100 %.
    pub tolerance: u8,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            size: 4.0,
            smooth: true,
            fill: ShapeFill::Outline,
            tolerance: 10,
        }
    }
}

/// Pixels lifted off the picture (a moved selection, or pasted) and laid on it with their top
/// left at (x, y), until they're put down: one undo step for all the moving, resizing and
/// turning.
struct Float {
    /// The selected pixels as lifted (the others transparent), the size of `sel.bounds`.
    lifted: Picture,
    /// Where they were lifted from (or the pasted rectangle).
    sel: Selection,
    /// `lifted` resized to `size` and turned `angle`° clockwise: what's laid on the picture.
    /// Always made from `lifted`, so resizing and turning again doesn't blur it more.
    pixels: Picture,
    /// Which of `pixels` are selected, in their coordinates.
    shape: Selection,
    size: (usize, usize),
    angle: u32,
    x: isize,
    y: isize,
    /// The lifted pixels are left transparent (not when copied with Ctrl, nor for a paste).
    clear: bool,
    edit: Edit,
}

impl Float {
    fn new(lifted: Picture, sel: Selection, x: isize, y: isize, clear: bool) -> Self {
        let b = sel.bounds;
        let shape = sel
            .moved(-(b.x0 as isize), -(b.y0 as isize), lifted.area())
            .unwrap_or_else(|| Selection::rect(lifted.area()).unwrap());
        Self {
            pixels: lifted.clone(),
            size: (lifted.w, lifted.h),
            lifted,
            sel,
            shape,
            angle: 0,
            x,
            y,
            clear,
            edit: Edit::default(),
        }
    }

    /// `pixels` and `shape` again for `size` and `angle`.
    // shortcut: resampled on the UI thread at every pointer move, smooth up to about a
    // megapixel selection; work on a smaller copy while dragging if bigger ones lag.
    fn transform(&mut self, size: (usize, usize), angle: u32) {
        if (size, angle) == (self.size, self.angle) {
            return;
        }
        (self.size, self.angle) = (size, angle);
        let fit = |pic: &Picture| match (pic.w, pic.h) == size {
            true => pic.rotated(angle),
            false => pic.resized(size.0, size.1).rotated(angle),
        };
        self.pixels = fit(&self.lifted);
        let all = self.pixels.area();
        self.shape = match self.sel.is_rect() && angle.is_multiple_of(90) {
            true => Selection::rect(all),
            false => Selection::from_alpha(&fit(&self.sel.as_alpha())),
        }
        // A sliver resized to nearly nothing: all of it.
        .unwrap_or_else(|| Selection::rect(all).unwrap());
    }

    fn center(&self) -> Pos2 {
        let (w, h) = (self.pixels.w as f32, self.pixels.h as f32);
        Pos2::new(self.x as f32 + w / 2.0, self.y as f32 + h / 2.0)
    }
}

/// What a press started.
enum Gesture {
    None,
    Stroke(Stroke, Edit),
    Pencil((i64, i64), Rgba, Edit),
    /// A line, rectangle or ellipse from `from`, drawn again from the original pixels as the
    /// pointer moves.
    Shape {
        tool: Tool,
        from: Pos2,
        style: ShapeStyle,
        edit: Edit,
    },
    /// From `from`; with `add` Some, the dragged rectangle is added (true) or taken away
    /// (false) on release, rather than becoming the selection.
    Selecting {
        from: Pos2,
        add: Option<bool>,
    },
    /// Dragging the floating pixels; where the pointer and they were at the press.
    Moving(Pos2, (isize, isize)),
    /// Dragging the text being typed by its handle; where the pointer and its top left were.
    MovingText(Pos2, Pos2),
    /// Shift+drag on the handle: the size at the press grows by twice the drag, around
    /// `center`, so the edges follow the pointer.
    Resizing {
        from: Pos2,
        size: (usize, usize),
        center: Pos2,
    },
    /// Alt+drag on the handle: the angle at the press plus `per_px` degrees for each picture
    /// pixel to the right.
    Rotating {
        from: Pos2,
        angle: u32,
        center: Pos2,
        per_px: f32,
    },
}

/// Text being typed: drawn again from the original pixels at each change, one undo step
/// when done.
struct TextBox {
    at: Pos2,
    text: String,
    style: TextStyle,
    laid: Laid,
    edit: Edit,
}

pub struct Doc {
    pub pic: Picture,
    pub path: Option<PathBuf>,
    pub history: History,
    selection: Option<Selection>,
    text: Option<TextBox>,
    /// See `dragged`.
    dragged: Option<Area>,
    float: Option<Float>,
    gesture: Gesture,
    /// Within this while painting (the selection when there is one).
    clip: Area,
    /// Pixels changed since the view last took them.
    changed: Area,
}

impl Doc {
    pub fn new(pic: Picture, path: Option<PathBuf>) -> Self {
        let changed = pic.area();
        Self {
            pic,
            path,
            history: History::new_saved(),
            selection: None,
            text: None,
            dragged: None,
            float: None,
            gesture: Gesture::None,
            clip: Area::default(),
            changed,
        }
    }

    /// Unsaved changes, floating pixels included.
    pub fn is_dirty(&self) -> bool {
        self.history.is_dirty()
            || self.float.as_ref().is_some_and(|f| !f.edit.is_empty())
            || self.text.as_ref().is_some_and(|t| !t.text.is_empty())
    }

    /// The pixels changed since the last call.
    pub fn take_changed(&mut self) -> Area {
        std::mem::take(&mut self.changed)
    }

    /// Around the selection as shown (the floating pixels where they are, which may reach
    /// past the edges): (x, y, w, h).
    pub fn selection(&self) -> Option<(isize, isize, usize, usize)> {
        match (&self.float, &self.selection) {
            (Some(f), _) => {
                let b = f.shape.bounds;
                Some((f.x + b.x0 as isize, f.y + b.y0 as isize, b.w(), b.h()))
            }
            (None, Some(s)) => {
                let b = s.bounds;
                Some((b.x0 as isize, b.y0 as isize, b.w(), b.h()))
            }
            (None, None) => None,
        }
    }

    /// The selection's outline to draw: its top left and its edges from there.
    pub fn outline(&self) -> Option<(isize, isize, &[[Pos2; 2]])> {
        match (&self.float, &self.selection) {
            (Some(f), _) => {
                let b = f.shape.bounds;
                Some((f.x + b.x0 as isize, f.y + b.y0 as isize, &f.shape.outline))
            }
            (None, Some(s)) => Some((s.bounds.x0 as isize, s.bounds.y0 as isize, &s.outline)),
            (None, None) => None,
        }
    }

    /// Whether `p` is on a selected pixel (where dragging moves the selection).
    pub fn in_selection(&self, p: Pos2) -> bool {
        let (x, y) = (p.x.floor() as isize, p.y.floor() as isize);
        let (sel, dx, dy) = match (&self.float, &self.selection) {
            (Some(f), _) => (&f.shape, f.x, f.y),
            (None, Some(s)) => (s, 0, 0),
            (None, None) => return false,
        };
        let (x, y) = (x - dx, y - dy);
        x >= 0 && y >= 0 && sel.contains(x as usize, y as usize)
    }

    /// Puts floating pixels and typed text down: one undo step each.
    pub fn commit(&mut self) {
        if let Some(t) = self.text.take()
            && !t.text.is_empty()
        {
            self.history.push(Patch::from(t.edit));
        }
        if let Some(f) = self.float.take() {
            if !f.edit.is_empty() {
                self.history.push(Patch::from(f.edit));
            }
            self.selection = f.shape.moved(f.x, f.y, self.pic.area());
        }
    }

    /// The handle in the middle of the selection, in picture coordinates.
    pub fn handle(&self) -> Option<Pos2> {
        match (&self.float, &self.selection) {
            (Some(f), _) => Some(f.center()),
            (None, Some(s)) => {
                let b = s.bounds;
                Some(Pos2::new(
                    (b.x0 + b.x1) as f32 / 2.0,
                    (b.y0 + b.y1) as f32 / 2.0,
                ))
            }
            (None, None) => None,
        }
    }

    /// Lifts the selected pixels to float, if they don't yet; `clear` leaves transparency.
    fn lift(&mut self, clear: bool) {
        if self.float.is_some() {
            return;
        }
        let Some(sel) = self.selection.take() else {
            return;
        };
        let (x, y) = (sel.bounds.x0 as isize, sel.bounds.y0 as isize);
        self.float = Some(Float::new(sel.cut_out(&self.pic), sel, x, y, clear));
        self.place(x, y);
    }

    /// A press on the handle at `p`: no modifier moves the selection, Shift resizes it, Alt
    /// turns it (by `zoom` / 2 degrees per picture pixel, so half a degree per screen point),
    /// and Ctrl does it to a copy.
    pub fn press_handle(&mut self, p: Pos2, mods: Modifiers, zoom: f32) {
        self.lift(!mods.command);
        let Some(f) = &self.float else { return };
        let center = f.center();
        self.gesture = if mods.shift {
            Gesture::Resizing {
                from: p,
                size: f.size,
                center,
            }
        } else if mods.alt {
            Gesture::Rotating {
                from: p,
                angle: f.angle,
                center,
                per_px: zoom / 2.0,
            }
        } else {
            Gesture::Moving(p, (f.x, f.y))
        };
    }

    /// The floating pixels at `size` and `angle`, their middle at `center`.
    fn adjust(&mut self, size: (usize, usize), angle: u32, center: Pos2) {
        let Some(f) = &mut self.float else { return };
        f.transform(size, angle);
        let (w, h) = (f.pixels.w as f32, f.pixels.h as f32);
        let (x, y) = ((center.x - w / 2.0).round(), (center.y - h / 2.0).round());
        self.place(x as isize, y as isize);
    }

    /// What a drag on the handle is doing, for the toolbar: the size or the angle.
    pub fn adjusting(&self) -> Option<String> {
        let f = self.float.as_ref()?;
        match self.gesture {
            Gesture::Resizing { .. } => Some(format!("Size: {} × {}", f.size.0, f.size.1)),
            Gesture::Rotating { .. } => Some(format!("Angle: {}°", f.angle)),
            _ => None,
        }
    }

    /// Puts back the pixels outside the selection that `edit` changed in `changed`, so
    /// painting stays in it.
    fn keep_selected(&mut self, edit: &Edit, changed: Area) {
        let Some(sel) = self.selection.as_ref().filter(|s| !s.is_rect()) else {
            return;
        };
        for y in changed.y0..changed.y1 {
            for x in changed.x0..changed.x1 {
                if !sel.contains(x, y) {
                    let was = edit.before(&self.pic, x, y);
                    self.pic.set(x, y, was);
                }
            }
        }
    }

    /// Lays the floating pixels at (x, y), from the original picture.
    fn place(&mut self, x: isize, y: isize) {
        let Some(f) = &mut self.float else { return };
        let pic = &mut self.pic;
        let mut changed = f.edit.restore(pic);
        if f.clear {
            let b = f.sel.bounds.intersect(pic.area());
            f.edit.keep(pic, b);
            for py in b.y0..b.y1 {
                for px in b.x0..b.x1 {
                    if f.sel.contains(px, py) {
                        pic.set(px, py, CLEAR);
                    }
                }
            }
            changed = changed.union(b);
        }
        let at = |v: isize| v.max(0) as usize;
        let to = Area::new(
            at(x),
            at(y),
            at(x + f.pixels.w as isize),
            at(y + f.pixels.h as isize),
        )
        .intersect(pic.area());
        f.edit.keep(pic, to);
        let area = pic.area();
        changed = changed.union(pic.paste(&f.pixels, x, y, area));
        (f.x, f.y) = (x, y);
        self.changed = self.changed.union(changed);
    }

    /// A press on the picture at `p` with the colour of the button (`colors[0]`) and the
    /// other one. The picker returns the colour under the pointer instead. With the Select
    /// tool, Shift adds to the selection and Alt takes away from it; Ctrl moves a copy.
    pub fn press(
        &mut self,
        tool: Tool,
        opts: Options,
        p: Pos2,
        colors: [Rgba; 2],
        mods: Modifiers,
    ) -> Option<Rgba> {
        let combine = (mods.shift || mods.alt).then_some(mods.shift);
        if tool == Tool::Select && combine.is_none() && self.in_selection(p) {
            self.lift(!mods.command);
            let f = self.float.as_ref()?;
            self.gesture = Gesture::Moving(p, (f.x, f.y));
            return None;
        }
        self.commit();
        let pic_area = self.pic.area();
        self.clip = self.selection.as_ref().map_or(pic_area, |s| s.bounds);
        let inside = |p: Pos2| p.x >= 0.0 && p.y >= 0.0;
        let cell = (p.x.floor() as i64, p.y.floor() as i64);
        let (x, y) = (cell.0.max(0) as usize, cell.1.max(0) as usize);
        let style = ShapeStyle {
            width: opts.size,
            smooth: opts.smooth,
            fill: opts.fill,
            color: colors[0],
            inside: colors[1],
        };
        self.gesture = match tool {
            Tool::Text => {
                let at = p.floor();
                let style = TextStyle {
                    size: opts.size,
                    smooth: opts.smooth,
                    color: colors[0],
                };
                self.text = Some(TextBox {
                    at,
                    text: String::new(),
                    style,
                    laid: text::lay_out("", at, style.size),
                    edit: Edit::default(),
                });
                Gesture::None
            }
            Tool::Select => {
                if combine.is_none() {
                    self.selection = None;
                }
                Gesture::Selecting {
                    from: p,
                    add: combine,
                }
            }
            Tool::Picker => {
                return (inside(p) && pic_area.contains(x, y)).then(|| self.pic.get(x, y));
            }
            Tool::Fill => {
                if inside(p) {
                    let mut edit = Edit::default();
                    let (clip, selection) = (self.clip, &self.selection);
                    let selected = |x, y| selection.as_ref().is_none_or(|s| s.contains(x, y));
                    let changed = draw::flood(
                        &mut self.pic,
                        &mut edit,
                        clip,
                        (x, y),
                        colors[0],
                        opts.tolerance,
                        selected,
                    );
                    self.finish(edit, changed);
                }
                Gesture::None
            }
            Tool::Pencil => {
                let mut edit = Edit::default();
                let changed =
                    draw::pencil(&mut self.pic, &mut edit, self.clip, cell, cell, colors[0]);
                self.keep_selected(&edit, changed);
                self.changed = self.changed.union(changed);
                Gesture::Pencil(cell, colors[0], edit)
            }
            Tool::Brush | Tool::Eraser => {
                let erase = tool == Tool::Eraser;
                let mut stroke =
                    Stroke::new(&self.pic, colors[0], erase, opts.size, opts.smooth, p);
                let mut edit = Edit::default();
                let changed = stroke.to(&mut self.pic, &mut edit, self.clip, p);
                self.keep_selected(&edit, changed);
                self.changed = self.changed.union(changed);
                Gesture::Stroke(stroke, edit)
            }
            Tool::Line | Tool::Rectangle | Tool::Ellipse => {
                let mut gesture = Gesture::Shape {
                    tool,
                    from: p,
                    style,
                    edit: Edit::default(),
                };
                self.draw_shape(&mut gesture, p, false);
                gesture
            }
        };
        None
    }

    /// The pointer moved to `p` with the button held. `shift` keeps lines at 15° steps and
    /// rectangles and ellipses square and round.
    pub fn drag(&mut self, p: Pos2, shift: bool) {
        let mut gesture = std::mem::replace(&mut self.gesture, Gesture::None);
        match &mut gesture {
            Gesture::None => {}
            Gesture::Stroke(stroke, edit) => {
                let changed = stroke.to(&mut self.pic, edit, self.clip, p);
                self.keep_selected(edit, changed);
                self.changed = self.changed.union(changed);
            }
            Gesture::Pencil(last, color, edit) => {
                let cell = (p.x.floor() as i64, p.y.floor() as i64);
                let changed = draw::pencil(&mut self.pic, edit, self.clip, *last, cell, *color);
                self.keep_selected(edit, changed);
                self.changed = self.changed.union(changed);
                *last = cell;
            }
            Gesture::Shape { .. } => self.draw_shape(&mut gesture, p, shift),
            Gesture::Selecting { from, add } => {
                let a = self.cells(*from, p);
                match add {
                    None => self.selection = Selection::rect(a),
                    Some(_) => self.dragged = Some(a).filter(|a| !a.is_empty()),
                }
            }
            Gesture::Moving(from, (x, y)) => {
                let d = p - *from;
                self.place(*x + d.x.round() as isize, *y + d.y.round() as isize);
            }
            Gesture::MovingText(from, at) => {
                let to = *at + (p - *from).round();
                if let Some(t) = self.text.as_mut().filter(|t| t.at != to) {
                    t.at = to;
                    self.redraw_text();
                }
            }
            Gesture::Resizing { from, size, center } => {
                let d = p - *from;
                let grown = |v: usize, by: f32| (v as f32 + 2.0 * by).round().max(1.0) as usize;
                let size = (grown(size.0, d.x), grown(size.1, d.y));
                let angle = self.float.as_ref().map_or(0, |f| f.angle);
                self.adjust(size, angle, *center);
            }
            Gesture::Rotating {
                from,
                angle,
                center,
                per_px,
            } => {
                let turned = *angle as f32 + (p.x - from.x) * *per_px;
                let angle = turned.round().rem_euclid(360.0) as u32;
                let size = self.float.as_ref().map_or((1, 1), |f| f.size);
                self.adjust(size, angle, *center);
            }
        }
        self.gesture = gesture;
    }

    fn draw_shape(&mut self, gesture: &mut Gesture, p: Pos2, shift: bool) {
        let Gesture::Shape {
            tool,
            from,
            style,
            edit,
        } = gesture
        else {
            return;
        };
        let to = match (*tool, shift) {
            (_, false) => p,
            (Tool::Line, true) => {
                // The nearest 15° step, at the same length.
                let d = p - *from;
                let step = std::f32::consts::PI / 12.0;
                let angle = (d.y.atan2(d.x) / step).round() * step;
                *from + eframe::egui::vec2(angle.cos(), angle.sin()) * d.length()
            }
            (_, true) => {
                let d = p - *from;
                let side = d.x.abs().max(d.y.abs());
                *from + eframe::egui::vec2(side.copysign(d.x), side.copysign(d.y))
            }
        };
        let mut changed = edit.restore(&mut self.pic);
        let (pic, clip) = (&mut self.pic, self.clip);
        let drawn = match tool {
            Tool::Line => draw::line(pic, edit, clip, *from, to, *style),
            Tool::Rectangle => draw::rectangle(pic, edit, clip, *from, to, *style),
            _ => draw::ellipse(pic, edit, clip, *from, to, *style),
        };
        self.keep_selected(edit, drawn);
        changed = changed.union(drawn);
        self.changed = self.changed.union(changed);
    }

    /// The button was let go.
    pub fn release(&mut self, p: Pos2) {
        match std::mem::replace(&mut self.gesture, Gesture::None) {
            Gesture::Stroke(_, edit)
            | Gesture::Pencil(_, _, edit)
            | Gesture::Shape { edit, .. } => {
                self.finish(edit, Area::default());
            }
            // A click without dragging takes the selection away (with Shift or Alt it stays).
            Gesture::Selecting { from, add } => {
                let clicked = draw::cells(from, p) == draw::cells(from, from);
                let rect = self.cells(from, p);
                match (add, clicked) {
                    (None, true) => self.selection = None,
                    (None, false) => {}
                    (Some(add), _) if !clicked => {
                        self.selection = match &self.selection {
                            Some(s) => s.combined(rect, add),
                            None if add => Selection::rect(rect),
                            None => None,
                        };
                    }
                    (Some(_), _) => {}
                }
                self.dragged = None;
            }
            _ => {}
        }
    }

    /// Whether text is being typed.
    pub fn typing(&self) -> bool {
        self.text.is_some()
    }

    /// Types into the text box: letters, `\n` for a new line, `\u{8}` to delete the last
    /// letter; and gives it `style`. Drawn again only when something changed.
    pub fn type_text(&mut self, typed: &str, style: TextStyle) {
        let Some(t) = &mut self.text else { return };
        if typed.is_empty() && style == t.style {
            return;
        }
        for c in typed.chars() {
            match c {
                '\u{8}' => _ = t.text.pop(),
                c => t.text.push(c),
            }
        }
        t.style = style;
        self.redraw_text();
    }

    /// Lays the text out again and draws it from the original pixels.
    fn redraw_text(&mut self) {
        let Some(t) = &mut self.text else { return };
        t.laid = text::lay_out(&t.text, t.at, t.style.size);
        let restored = t.edit.restore(&mut self.pic);
        let drawn = text::draw(&mut self.pic, &mut t.edit, self.clip, &t.laid, t.style);
        let edit = std::mem::take(&mut t.edit);
        self.keep_selected(&edit, drawn);
        if let Some(t) = &mut self.text {
            t.edit = edit;
        }
        self.changed = self.changed.union(restored).union(drawn);
    }

    /// The text box (top left, bottom right) and the caret, in picture coordinates.
    pub fn text_box(&self) -> Option<((Pos2, Pos2), [Pos2; 2])> {
        self.text.as_ref().map(|t| (t.laid.bounds, t.laid.caret))
    }

    /// The bottom right corner of the box drawn around the text (a pixel off the letters).
    pub fn text_corner(&self) -> Option<Pos2> {
        self.text
            .as_ref()
            .map(|t| t.laid.bounds.1 + eframe::egui::vec2(1.0, 1.0))
    }

    /// A press on the text's handle: dragging moves the text.
    pub fn press_text_handle(&mut self, p: Pos2) {
        if let Some(t) = &self.text {
            self.gesture = Gesture::MovingText(p, t.at);
        }
    }

    /// The pixels from the one under `a` to the one under `b`, on the picture.
    fn cells(&self, a: Pos2, b: Pos2) -> Area {
        let (lo, hi) = draw::cells(a, b);
        let at = |v: f32| v.max(0.0) as usize;
        Area::new(at(lo.x), at(lo.y), at(hi.x), at(hi.y)).intersect(self.pic.area())
    }

    /// The rectangle being dragged with Shift or Alt, to add or take away on release.
    pub fn dragged(&self) -> Option<Area> {
        self.dragged
    }

    fn finish(&mut self, edit: Edit, changed: Area) {
        self.changed = self.changed.union(changed);
        if !edit.is_empty() {
            self.history.push(Patch::from(edit));
        }
    }

    pub fn undo(&mut self) {
        self.commit();
        if let Some(a) = self.history.undo(&mut self.pic) {
            self.after_history(a);
        }
    }

    pub fn redo(&mut self) {
        self.commit();
        if let Some(a) = self.history.redo(&mut self.pic) {
            self.after_history(a);
        }
    }

    fn after_history(&mut self, changed: Area) {
        self.changed = self.changed.union(changed);
        // A size change (crop, resize) makes the selection meaningless.
        let all = self.pic.area();
        if self
            .selection
            .as_ref()
            .is_some_and(|s| s.bounds.intersect(all) != s.bounds)
        {
            self.selection = None;
        }
    }

    pub fn select_all(&mut self) {
        self.commit();
        self.selection = Selection::rect(self.pic.area());
    }

    pub fn deselect(&mut self) {
        self.commit();
        self.selection = None;
    }

    /// Selects what isn't selected (nothing, when all of it was).
    pub fn invert_selection(&mut self) {
        self.commit();
        let all = self.pic.area();
        self.selection = self.selection.as_ref().and_then(|s| s.inverted(all));
    }

    /// The selected pixels (the others in their bounds transparent), or the whole picture.
    pub fn copy(&self) -> Picture {
        match (&self.float, &self.selection) {
            (Some(f), _) => f.pixels.clone(),
            (None, Some(s)) => s.cut_out(&self.pic),
            (None, None) => self.pic.clone(),
        }
    }

    /// Makes the selected pixels transparent.
    pub fn delete(&mut self) {
        self.commit();
        let Some(sel) = &self.selection else { return };
        let b = sel.bounds;
        let mut edit = Edit::default();
        edit.keep(&self.pic, b);
        for y in b.y0..b.y1 {
            for x in b.x0..b.x1 {
                if sel.contains(x, y) {
                    self.pic.set(x, y, CLEAR);
                }
            }
        }
        self.finish(edit, b);
    }

    /// `pixels` floating at (x, y), selected, ready to be dragged into place.
    pub fn paste(&mut self, pixels: Picture, x: isize, y: isize) {
        self.commit();
        let at = |v: isize| v.max(0) as usize;
        let rect = Area::new(at(x), at(y), at(x) + pixels.w, at(y) + pixels.h);
        let Some(sel) = Selection::rect(rect) else {
            return;
        };
        self.float = Some(Float::new(pixels, sel, x, y, false));
        self.place(x, y);
    }

    /// Replaces the whole picture (new size): one undo step.
    pub fn replace(&mut self, pic: Picture) {
        self.commit();
        let old = std::mem::replace(&mut self.pic, pic);
        self.history.push(Patch::Whole(old));
        self.selection = None;
        self.changed = self.pic.area();
    }

    /// To the selection's bounds; unselected pixels in them become transparent.
    pub fn crop_to_selection(&mut self) {
        self.commit();
        if let Some(sel) = &self.selection {
            let cropped = sel.cut_out(&self.pic);
            self.replace(cropped);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture::WHITE;
    use eframe::egui::pos2;

    const RED: Rgba = [255, 0, 0, 255];

    fn doc() -> Doc {
        Doc::new(Picture::new(20, 10, WHITE), None)
    }

    #[test]
    fn a_stroke_is_one_undo_step() {
        let mut d = doc();
        let opts = Options::default();
        d.press(
            Tool::Brush,
            opts,
            pos2(2.0, 5.0),
            [RED, WHITE],
            Modifiers::NONE,
        );
        d.drag(pos2(10.0, 5.0), false);
        d.drag(pos2(18.0, 5.0), false);
        d.release(pos2(18.0, 5.0));
        assert_eq!(d.pic.get(10, 5), RED);
        assert!(d.is_dirty());
        d.undo();
        assert_eq!(d.pic, Picture::new(20, 10, WHITE));
        assert!(!d.is_dirty());
    }

    #[test]
    fn a_shape_follows_the_pointer_without_leaving_traces() {
        let mut d = doc();
        let opts = Options {
            size: 1.0,
            smooth: false,
            ..Options::default()
        };
        d.press(
            Tool::Rectangle,
            opts,
            pos2(1.5, 1.5),
            [RED, WHITE],
            Modifiers::NONE,
        );
        d.drag(pos2(15.5, 8.5), false);
        d.drag(pos2(5.5, 4.5), false);
        d.release(pos2(5.5, 4.5));
        assert_eq!(d.pic.get(15, 8), WHITE, "the bigger rectangle is gone");
        assert_eq!((d.pic.get(5, 4), d.pic.get(1, 1)), (RED, RED));
    }

    #[test]
    fn typed_text_follows_its_style_and_is_one_undo_step() {
        let mut d = Doc::new(Picture::new(80, 60, WHITE), None);
        let count = |d: &Doc, c: Rgba| {
            let (w, h) = (d.pic.w, d.pic.h);
            (0..h)
                .flat_map(|y| (0..w).map(move |x| (x, y)))
                .filter(|&(x, y)| d.pic.get(x, y) == c)
                .count()
        };
        let black = TextStyle {
            size: 20.0,
            smooth: false,
            color: [0, 0, 0, 255],
        };
        let opts = Options {
            size: 20.0,
            smooth: false,
            ..Options::default()
        };
        let press = |d: &mut Doc| {
            d.press(
                Tool::Text,
                opts,
                pos2(2.5, 2.5),
                [black.color, WHITE],
                Modifiers::NONE,
            )
        };
        press(&mut d);
        d.commit();
        assert!(!d.is_dirty(), "nothing typed: no undo step");
        press(&mut d);
        d.type_text("Hi\nyo", black);
        let two_lines = count(&d, black.color);
        assert!(two_lines > 0 && d.is_dirty());
        assert!(
            d.text_box().unwrap().1[0].y > 20.0,
            "the caret on the second line"
        );
        d.type_text("\u{8}\u{8}\u{8}", black);
        let hi = count(&d, black.color);
        assert!(hi > 0 && hi < two_lines, "back to one line");
        d.type_text(
            "",
            TextStyle {
                color: RED,
                ..black
            },
        );
        assert_eq!(
            (count(&d, black.color), count(&d, RED)),
            (0, hi),
            "a new colour"
        );
        let inked = |d: &Doc| {
            let (w, h) = (d.pic.w, d.pic.h);
            (0..h)
                .flat_map(|y| (0..w).map(move |x| (x, y)))
                .filter(|&(x, y)| d.pic.get(x, y) == RED)
                .fold((usize::MAX, usize::MAX), |(x0, y0), (x, y)| {
                    (x0.min(x), y0.min(y))
                })
        };
        let before = inked(&d);
        let corner = d.text_corner().unwrap();
        d.press_text_handle(corner);
        d.drag(corner + eframe::egui::vec2(10.3, 4.8), false);
        d.release(corner + eframe::egui::vec2(10.3, 4.8));
        assert!(d.typing(), "still typing after the move");
        assert_eq!(
            inked(&d),
            (before.0 + 10, before.1 + 5),
            "moved by whole pixels"
        );
        assert_eq!(count(&d, RED), hi, "nothing left behind");
        d.commit();
        assert!(!d.typing());
        d.undo();
        assert_eq!(count(&d, WHITE), 80 * 60, "one step takes it all away");
    }

    #[test]
    fn the_handle_resizes_and_turns_around_the_middle_from_the_lifted_pixels() {
        const BLUE: Rgba = [0, 0, 255, 255];
        let mut d = Doc::new(Picture::new(40, 40, WHITE), None);
        d.pic.fill(Area::new(10, 16, 30, 24), RED);
        d.pic.fill(Area::new(10, 16, 20, 24), BLUE);
        let before = d.pic.clone();
        let opts = Options::default();
        d.press(
            Tool::Select,
            opts,
            pos2(10.2, 16.2),
            [RED, WHITE],
            Modifiers::NONE,
        );
        d.drag(pos2(29.8, 23.8), false);
        d.release(pos2(29.8, 23.8));
        assert_eq!(d.handle(), Some(pos2(20.0, 20.0)));

        // Shift: 20 × 8 → 10 × 12, around the middle, the old place left transparent.
        d.press_handle(pos2(20.0, 20.0), Modifiers::SHIFT, 1.0);
        d.drag(pos2(15.0, 22.0), false);
        assert_eq!(d.adjusting().as_deref(), Some("Size: 10 × 12"));
        d.release(pos2(15.0, 22.0));
        assert_eq!(d.selection(), Some((15, 14, 10, 12)));
        assert_eq!((d.pic.get(11, 17), d.pic.get(16, 20)), (CLEAR, BLUE));

        // Alt: half a degree per point sideways; 180 points at 100 % is a quarter turn.
        let resized = d.copy();
        d.press_handle(pos2(20.0, 20.0), Modifiers::ALT, 1.0);
        d.drag(pos2(200.0, 20.0), false);
        assert_eq!(d.selection(), Some((14, 15, 12, 10)));
        assert_eq!(d.handle(), Some(pos2(20.0, 20.0)));
        d.drag(pos2(110.0, 20.0), false);
        assert_eq!(d.adjusting().as_deref(), Some("Angle: 45°"));
        assert!(d.in_selection(pos2(20.5, 20.5)));
        let (x, y, _, _) = d.selection().unwrap();
        assert!(
            !d.in_selection(pos2(x as f32 + 0.5, y as f32 + 0.5)),
            "a corner isn't"
        );
        // Back to 0°: the same pixels as before turning, not blurred by it.
        d.drag(pos2(20.0, 20.0), false);
        d.release(pos2(20.0, 20.0));
        assert_eq!(d.copy(), resized);

        d.commit();
        d.undo();
        assert_eq!(d.pic, before, "all of it one step");
    }

    #[test]
    fn moving_a_selection_leaves_transparency_and_undoes_in_one_step() {
        let mut d = doc();
        d.pic.fill(Area::new(2, 2, 4, 4), RED);
        let opts = Options::default();
        d.press(
            Tool::Select,
            opts,
            pos2(2.2, 2.2),
            [RED, WHITE],
            Modifiers::NONE,
        );
        d.drag(pos2(3.8, 3.8), false);
        d.release(pos2(3.8, 3.8));
        assert_eq!(d.selection(), Some((2, 2, 2, 2)));
        // Two drags: still one step.
        d.press(
            Tool::Select,
            opts,
            pos2(3.0, 3.0),
            [RED, WHITE],
            Modifiers::NONE,
        );
        d.drag(pos2(8.0, 3.0), false);
        d.release(pos2(8.0, 3.0));
        d.press(
            Tool::Select,
            opts,
            pos2(8.0, 3.0),
            [RED, WHITE],
            Modifiers::NONE,
        );
        d.drag(pos2(13.0, 3.0), false);
        d.release(pos2(13.0, 3.0));
        assert_eq!(d.selection(), Some((12, 2, 2, 2)));
        assert_eq!((d.pic.get(2, 2), d.pic.get(12, 2)), (CLEAR, RED));
        d.undo();
        assert_eq!(d.pic.get(2, 2), RED);
        assert_eq!(d.pic.get(12, 2), WHITE);
        assert!(!d.is_dirty());
    }

    #[test]
    fn painting_stays_in_the_selection_and_a_click_deselects() {
        let mut d = doc();
        let opts = Options::default();
        d.press(
            Tool::Select,
            opts,
            pos2(0.0, 0.0),
            [RED, WHITE],
            Modifiers::NONE,
        );
        d.drag(pos2(4.5, 9.5), false);
        d.release(pos2(4.5, 9.5));
        d.press(
            Tool::Fill,
            opts,
            pos2(1.0, 1.0),
            [RED, WHITE],
            Modifiers::NONE,
        );
        d.release(pos2(1.0, 1.0));
        assert_eq!((d.pic.get(4, 9), d.pic.get(5, 0)), (RED, WHITE));
        d.press(
            Tool::Select,
            opts,
            pos2(10.0, 5.0),
            [RED, WHITE],
            Modifiers::NONE,
        );
        d.release(pos2(10.2, 5.2));
        assert_eq!(d.selection(), None);
    }

    /// A 20 × 10 picture with everything but (5..10, 3..7) selected.
    fn inverted() -> Doc {
        let mut d = doc();
        let opts = Options::default();
        d.press(
            Tool::Select,
            opts,
            pos2(5.0, 3.0),
            [RED, WHITE],
            Modifiers::NONE,
        );
        d.drag(pos2(9.5, 6.5), false);
        d.release(pos2(9.5, 6.5));
        d.invert_selection();
        d
    }

    #[test]
    fn an_inverted_selection_keeps_painting_and_filling_out_of_the_hole() {
        let mut d = inverted();
        assert_eq!(d.selection(), Some((0, 0, 20, 10)));
        assert!(d.in_selection(pos2(1.0, 1.0)) && !d.in_selection(pos2(7.0, 5.0)));
        let opts = Options::default();
        d.press(
            Tool::Brush,
            opts,
            pos2(1.0, 5.0),
            [RED, WHITE],
            Modifiers::NONE,
        );
        d.drag(pos2(19.0, 5.0), false);
        d.release(pos2(19.0, 5.0));
        assert_eq!(
            (d.pic.get(2, 5), d.pic.get(7, 5), d.pic.get(15, 5)),
            (RED, WHITE, RED)
        );
        d.undo();
        d.press(
            Tool::Fill,
            opts,
            pos2(0.5, 0.5),
            [RED, WHITE],
            Modifiers::NONE,
        );
        d.release(pos2(0.5, 0.5));
        assert_eq!((d.pic.get(19, 9), d.pic.get(7, 5)), (RED, WHITE));
    }

    #[test]
    fn delete_copy_and_move_take_only_the_selected_pixels() {
        let mut d = inverted();
        d.delete();
        assert_eq!((d.pic.get(0, 0), d.pic.get(7, 5)), (CLEAR, WHITE));
        d.undo();
        let copy = d.copy();
        assert_eq!(
            (copy.w, copy.h, copy.get(0, 0), copy.get(7, 5)),
            (20, 10, WHITE, CLEAR)
        );
        // Ctrl+drag a copy of the frame 1 pixel right: the hole's left edge gets covered.
        d.press(
            Tool::Select,
            Options::default(),
            pos2(1.0, 1.0),
            [RED, WHITE],
            Modifiers::COMMAND,
        );
        d.drag(pos2(2.0, 1.0), false);
        d.release(pos2(2.0, 1.0));
        d.commit();
        assert_eq!(d.selection(), Some((1, 0, 19, 10)));
        assert!(!d.in_selection(pos2(7.0, 5.0)) && d.in_selection(pos2(5.0, 5.0)));
    }

    #[test]
    fn shift_adds_and_alt_takes_away_even_from_inside() {
        let mut d = doc();
        let select = |d: &mut Doc, a: Pos2, b: Pos2, mods| {
            d.press(Tool::Select, Options::default(), a, [RED, WHITE], mods);
            d.drag(b, false);
            assert!(d.dragged().is_some() || mods == Modifiers::NONE);
            d.release(b);
        };
        select(&mut d, pos2(0.0, 0.0), pos2(3.5, 3.5), Modifiers::NONE);
        select(&mut d, pos2(6.0, 0.0), pos2(7.5, 7.5), Modifiers::SHIFT);
        assert_eq!(d.selection(), Some((0, 0, 8, 8)));
        assert!(d.in_selection(pos2(1.0, 1.0)) && d.in_selection(pos2(7.0, 7.0)));
        assert!(!d.in_selection(pos2(5.0, 1.0)));
        // Starting inside the selection: takes away rather than moving it.
        select(&mut d, pos2(1.0, 1.0), pos2(2.5, 2.5), Modifiers::ALT);
        assert!(!d.in_selection(pos2(2.0, 2.0)) && d.in_selection(pos2(0.0, 0.0)));
        assert_eq!(d.pic, Picture::new(20, 10, WHITE), "nothing moved");
        assert_eq!(d.dragged(), None);
        // A Shift-click without dragging changes nothing.
        let before = d.selection();
        d.press(
            Tool::Select,
            Options::default(),
            pos2(15.0, 5.0),
            [RED, WHITE],
            Modifiers::SHIFT,
        );
        d.release(pos2(15.0, 5.0));
        assert_eq!(d.selection(), before);
    }

    #[test]
    fn crop_and_undo_bring_back_the_size() {
        let mut d = doc();
        d.select_all();
        d.press(
            Tool::Select,
            Options::default(),
            pos2(-5.0, -5.0),
            [RED, WHITE],
            Modifiers::NONE,
        );
        d.drag(pos2(4.5, 2.5), false);
        d.release(pos2(4.5, 2.5));
        d.crop_to_selection();
        assert_eq!((d.pic.w, d.pic.h), (5, 3));
        d.undo();
        assert_eq!((d.pic.w, d.pic.h), (20, 10));
    }
}
