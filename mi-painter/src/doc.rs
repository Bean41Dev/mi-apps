//! The open picture, its history and selection, and what the tools do with the pointer.

use std::path::PathBuf;

use eframe::egui::Pos2;

use crate::draw::{self, ShapeFill, ShapeStyle, Stroke};
use crate::history::{Edit, History, Patch};
use crate::picture::{Area, CLEAR, Picture, Rgba};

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

/// Pixels lifted off the picture (a moved selection, or pasted) and laid on it at (x, y),
/// until they're put down: one undo step for all the moving.
struct Float {
    pixels: Picture,
    x: isize,
    y: isize,
    /// Where they were lifted from (left transparent), unless copied with Ctrl.
    cleared: Option<Area>,
    edit: Edit,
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
    Selecting(Pos2),
    /// Dragging the floating pixels; where the pointer and they were at the press.
    Moving(Pos2, (isize, isize)),
}

pub struct Doc {
    pub pic: Picture,
    pub path: Option<PathBuf>,
    pub history: History,
    selection: Option<Area>,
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
            float: None,
            gesture: Gesture::None,
            clip: Area::default(),
            changed,
        }
    }

    /// Unsaved changes, floating pixels included.
    pub fn is_dirty(&self) -> bool {
        self.history.is_dirty() || self.float.as_ref().is_some_and(|f| !f.edit.is_empty())
    }

    /// The pixels changed since the last call.
    pub fn take_changed(&mut self) -> Area {
        std::mem::take(&mut self.changed)
    }

    /// The selection as shown: where the floating pixels are (which may reach past the
    /// edges) or the selected area. (x, y, w, h).
    pub fn selection(&self) -> Option<(isize, isize, usize, usize)> {
        match (&self.float, self.selection) {
            (Some(f), _) => Some((f.x, f.y, f.pixels.w, f.pixels.h)),
            (None, Some(a)) => Some((a.x0 as isize, a.y0 as isize, a.w(), a.h())),
            (None, None) => None,
        }
    }

    fn selected_area(&self) -> Option<Area> {
        let (x, y, w, h) = self.selection()?;
        let at = |v: isize| v.max(0) as usize;
        let a = Area::new(at(x), at(y), at(x + w as isize), at(y + h as isize));
        Some(a.intersect(self.pic.area())).filter(|a| !a.is_empty())
    }

    /// Whether `p` is in the selection (where dragging moves it).
    pub fn in_selection(&self, p: Pos2) -> bool {
        self.selection().is_some_and(|(x, y, w, h)| {
            (x as f32..(x + w as isize) as f32).contains(&p.x)
                && (y as f32..(y + h as isize) as f32).contains(&p.y)
        })
    }

    /// Puts floating pixels down: one undo step.
    pub fn commit(&mut self) {
        if let Some(f) = self.float.take() {
            if !f.edit.is_empty() {
                self.history.push(Patch::from(f.edit));
            }
            self.selection = self.selected_after(f.x, f.y, f.pixels.w, f.pixels.h);
        }
    }

    fn selected_after(&self, x: isize, y: isize, w: usize, h: usize) -> Option<Area> {
        let at = |v: isize| v.max(0) as usize;
        let a = Area::new(at(x), at(y), at(x + w as isize), at(y + h as isize));
        Some(a.intersect(self.pic.area())).filter(|a| !a.is_empty())
    }

    /// Lays the floating pixels at (x, y), from the original picture.
    fn place(&mut self, x: isize, y: isize) {
        let Some(f) = &mut self.float else { return };
        let pic = &mut self.pic;
        let mut changed = f.edit.restore(pic);
        if let Some(c) = f.cleared {
            f.edit.keep(pic, c);
            pic.fill(c, CLEAR);
            changed = changed.union(c);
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
    /// other one. The picker returns the colour under the pointer instead.
    pub fn press(
        &mut self,
        tool: Tool,
        opts: Options,
        p: Pos2,
        colors: [Rgba; 2],
        ctrl: bool,
    ) -> Option<Rgba> {
        if tool == Tool::Select && self.in_selection(p) {
            if self.float.is_none() {
                let a = self.selected_area()?;
                self.float = Some(Float {
                    pixels: self.pic.copy(a),
                    x: a.x0 as isize,
                    y: a.y0 as isize,
                    cleared: (!ctrl).then_some(a),
                    edit: Edit::default(),
                });
                self.place(a.x0 as isize, a.y0 as isize);
            }
            let f = self.float.as_ref()?;
            self.gesture = Gesture::Moving(p, (f.x, f.y));
            return None;
        }
        self.commit();
        let pic_area = self.pic.area();
        self.clip = self.selection.unwrap_or(pic_area);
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
            Tool::Select => {
                self.selection = None;
                Gesture::Selecting(p)
            }
            Tool::Picker => {
                return (inside(p) && pic_area.contains(x, y)).then(|| self.pic.get(x, y));
            }
            Tool::Fill => {
                if inside(p) {
                    let mut edit = Edit::default();
                    let clip = self.clip;
                    let changed = draw::flood(
                        &mut self.pic,
                        &mut edit,
                        clip,
                        (x, y),
                        colors[0],
                        opts.tolerance,
                    );
                    self.finish(edit, changed);
                }
                Gesture::None
            }
            Tool::Pencil => {
                let mut edit = Edit::default();
                let changed =
                    draw::pencil(&mut self.pic, &mut edit, self.clip, cell, cell, colors[0]);
                self.changed = self.changed.union(changed);
                Gesture::Pencil(cell, colors[0], edit)
            }
            Tool::Brush | Tool::Eraser => {
                let erase = tool == Tool::Eraser;
                let mut stroke =
                    Stroke::new(&self.pic, colors[0], erase, opts.size, opts.smooth, p);
                let mut edit = Edit::default();
                let changed = stroke.to(&mut self.pic, &mut edit, self.clip, p);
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
                self.changed = self.changed.union(changed);
            }
            Gesture::Pencil(last, color, edit) => {
                let cell = (p.x.floor() as i64, p.y.floor() as i64);
                let changed = draw::pencil(&mut self.pic, edit, self.clip, *last, cell, *color);
                self.changed = self.changed.union(changed);
                *last = cell;
            }
            Gesture::Shape { .. } => self.draw_shape(&mut gesture, p, shift),
            Gesture::Selecting(from) => {
                let (lo, hi) = draw::cells(*from, p);
                let at = |v: f32| v.max(0.0) as usize;
                let a = Area::new(at(lo.x), at(lo.y), at(hi.x), at(hi.y));
                self.selection = Some(a.intersect(self.pic.area())).filter(|a| !a.is_empty());
            }
            Gesture::Moving(from, (x, y)) => {
                let d = p - *from;
                self.place(*x + d.x.round() as isize, *y + d.y.round() as isize);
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
        changed = changed.union(match tool {
            Tool::Line => draw::line(pic, edit, clip, *from, to, *style),
            Tool::Rectangle => draw::rectangle(pic, edit, clip, *from, to, *style),
            _ => draw::ellipse(pic, edit, clip, *from, to, *style),
        });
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
            // A click without dragging takes the selection away.
            Gesture::Selecting(from) if draw::cells(from, p) == draw::cells(from, from) => {
                self.selection = None;
            }
            _ => {}
        }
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
        if self
            .selection
            .is_some_and(|s| s.intersect(self.pic.area()) != s)
        {
            self.selection = None;
        }
    }

    pub fn select_all(&mut self) {
        self.commit();
        self.selection = Some(self.pic.area());
    }

    pub fn deselect(&mut self) {
        self.commit();
        self.selection = None;
    }

    /// The selected pixels, or the whole picture.
    pub fn copy(&self) -> Picture {
        match self.selection() {
            Some(_) if self.float.is_some() => self.float.as_ref().unwrap().pixels.clone(),
            Some(_) => self.pic.copy(self.selected_area().unwrap_or_default()),
            None => self.pic.clone(),
        }
    }

    /// Makes the selected pixels transparent.
    pub fn delete(&mut self) {
        self.commit();
        if let Some(a) = self.selected_area() {
            let mut edit = Edit::default();
            edit.keep(&self.pic, a);
            self.pic.fill(a, CLEAR);
            self.finish(edit, a);
        }
    }

    /// `pixels` floating at (x, y), selected, ready to be dragged into place.
    pub fn paste(&mut self, pixels: Picture, x: isize, y: isize) {
        self.commit();
        self.float = Some(Float {
            pixels,
            x,
            y,
            cleared: None,
            edit: Edit::default(),
        });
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

    pub fn crop_to_selection(&mut self) {
        self.commit();
        if let Some(a) = self.selected_area() {
            let cropped = self.pic.copy(a);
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
        d.press(Tool::Brush, opts, pos2(2.0, 5.0), [RED, WHITE], false);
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
        d.press(Tool::Rectangle, opts, pos2(1.5, 1.5), [RED, WHITE], false);
        d.drag(pos2(15.5, 8.5), false);
        d.drag(pos2(5.5, 4.5), false);
        d.release(pos2(5.5, 4.5));
        assert_eq!(d.pic.get(15, 8), WHITE, "the bigger rectangle is gone");
        assert_eq!((d.pic.get(5, 4), d.pic.get(1, 1)), (RED, RED));
    }

    #[test]
    fn moving_a_selection_leaves_transparency_and_undoes_in_one_step() {
        let mut d = doc();
        d.pic.fill(Area::new(2, 2, 4, 4), RED);
        let opts = Options::default();
        d.press(Tool::Select, opts, pos2(2.2, 2.2), [RED, WHITE], false);
        d.drag(pos2(3.8, 3.8), false);
        d.release(pos2(3.8, 3.8));
        assert_eq!(d.selection(), Some((2, 2, 2, 2)));
        // Two drags: still one step.
        d.press(Tool::Select, opts, pos2(3.0, 3.0), [RED, WHITE], false);
        d.drag(pos2(8.0, 3.0), false);
        d.release(pos2(8.0, 3.0));
        d.press(Tool::Select, opts, pos2(8.0, 3.0), [RED, WHITE], false);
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
        d.press(Tool::Select, opts, pos2(0.0, 0.0), [RED, WHITE], false);
        d.drag(pos2(4.5, 9.5), false);
        d.release(pos2(4.5, 9.5));
        d.press(Tool::Fill, opts, pos2(1.0, 1.0), [RED, WHITE], false);
        d.release(pos2(1.0, 1.0));
        assert_eq!((d.pic.get(4, 9), d.pic.get(5, 0)), (RED, WHITE));
        d.press(Tool::Select, opts, pos2(10.0, 5.0), [RED, WHITE], false);
        d.release(pos2(10.2, 5.2));
        assert_eq!(d.selection(), None);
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
            false,
        );
        d.drag(pos2(4.5, 2.5), false);
        d.release(pos2(4.5, 2.5));
        d.crop_to_selection();
        assert_eq!((d.pic.w, d.pic.h), (5, 3));
        d.undo();
        assert_eq!((d.pic.w, d.pic.h), (20, 10));
    }
}
