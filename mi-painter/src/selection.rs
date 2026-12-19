//! What's selected: a set of pixels (a rectangle, or any shape after inverting), with its
//! outline for drawing.

use eframe::egui::{Pos2, pos2};

use crate::picture::{Area, CLEAR, Picture};

#[derive(Clone, Debug, PartialEq)]
pub struct Selection {
    /// Around the selected pixels, in picture coordinates.
    pub bounds: Area,
    /// Which pixels of `bounds` are selected, row by row; None: all of them (a rectangle).
    mask: Option<Vec<bool>>,
    /// The edges between selected and other pixels, from `bounds`' top left. Worked out once,
    /// not every frame.
    pub outline: Vec<[Pos2; 2]>,
}

impl Selection {
    pub fn rect(a: Area) -> Option<Self> {
        (!a.is_empty()).then(|| Self {
            bounds: a,
            mask: None,
            outline: outline(a.w(), a.h(), |_, _| true),
        })
    }

    /// The pixels of `bounds` for which `selected` (in picture coordinates) is true; None
    /// when there are none.
    fn from_fn(bounds: Area, selected: impl Fn(usize, usize) -> bool) -> Option<Self> {
        let mask: Vec<bool> = (bounds.y0..bounds.y1)
            .flat_map(|y| (bounds.x0..bounds.x1).map(move |x| (x, y)))
            .map(|(x, y)| selected(x, y))
            .collect();
        if mask.iter().all(|&m| m) {
            return Self::rect(bounds);
        }
        if !mask.contains(&true) {
            return None;
        }
        let (w, h) = (bounds.w(), bounds.h());
        let outline = outline(w, h, |x, y| mask[y * w + x]);
        Some(Self {
            bounds,
            mask: Some(mask),
            outline,
        })
    }

    /// A rectangle: painting needn't check each pixel.
    pub fn is_rect(&self) -> bool {
        self.mask.is_none()
    }

    pub fn contains(&self, x: usize, y: usize) -> bool {
        let b = self.bounds;
        b.contains(x, y)
            && self
                .mask
                .as_ref()
                .is_none_or(|m| m[(y - b.y0) * b.w() + x - b.x0])
    }

    /// Everything in `all` that this doesn't select; None when that's nothing.
    pub fn inverted(&self, all: Area) -> Option<Self> {
        Self::from_fn(all, |x, y| !self.contains(x, y))
    }

    /// Moved by (dx, dy), as much as lands in `all`.
    pub fn moved(&self, dx: isize, dy: isize, all: Area) -> Option<Self> {
        let at = |v: usize, d: isize| (v as isize + d).max(0) as usize;
        let b = self.bounds;
        let to = Area::new(at(b.x0, dx), at(b.y0, dy), at(b.x1, dx), at(b.y1, dy)).intersect(all);
        if to.is_empty() {
            return None;
        }
        Self::from_fn(to, |x, y| {
            self.contains((x as isize - dx) as usize, (y as isize - dy) as usize)
        })
    }

    /// The selected pixels of `pic`, the others transparent, the size of `bounds`.
    pub fn cut_out(&self, pic: &Picture) -> Picture {
        let mut out = pic.copy(self.bounds);
        if self.mask.is_some() {
            for y in 0..out.h {
                for x in 0..out.w {
                    if !self.contains(self.bounds.x0 + x, self.bounds.y0 + y) {
                        out.set(x, y, CLEAR);
                    }
                }
            }
        }
        out
    }
}

/// The edges of the `selected` cells in a `w` × `h` grid, each run along a row or column
/// as one segment.
fn outline(w: usize, h: usize, selected: impl Fn(usize, usize) -> bool) -> Vec<[Pos2; 2]> {
    let at = |x: isize, y: isize| {
        x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h && selected(x as usize, y as usize)
    };
    let mut segments = Vec::new();
    // Between row y - 1 and row y, then between column x - 1 and column x.
    for y in 0..=h as isize {
        let mut start = None;
        for x in 0..=w as isize {
            let edge = x < w as isize && at(x, y - 1) != at(x, y);
            match (edge, start) {
                (true, None) => start = Some(x),
                (false, Some(s)) => {
                    segments.push([pos2(s as f32, y as f32), pos2(x as f32, y as f32)]);
                    start = None;
                }
                _ => {}
            }
        }
    }
    for x in 0..=w as isize {
        let mut start = None;
        for y in 0..=h as isize {
            let edge = y < h as isize && at(x - 1, y) != at(x, y);
            match (edge, start) {
                (true, None) => start = Some(y),
                (false, Some(s)) => {
                    segments.push([pos2(x as f32, s as f32), pos2(x as f32, y as f32)]);
                    start = None;
                }
                _ => {}
            }
        }
    }
    segments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rectangle_inverted_selects_the_frame_around_it() {
        let all = Area::new(0, 0, 10, 8);
        let rect = Selection::rect(Area::new(2, 2, 5, 4)).unwrap();
        assert!(rect.is_rect());
        assert_eq!(rect.outline.len(), 4);
        let inv = rect.inverted(all).unwrap();
        assert_eq!(inv.bounds, all);
        assert!(inv.contains(0, 0) && inv.contains(9, 7) && inv.contains(5, 3));
        assert!(!inv.contains(2, 2) && !inv.contains(4, 3));
        // The picture's edge and the hole's edge.
        assert_eq!(inv.outline.len(), 8);
        // Twice is the rectangle again (in a rectangle's bounds); all of it inverted: nothing.
        let back = inv.inverted(all).unwrap();
        assert_eq!(
            (back.bounds, back.is_rect()),
            (Area::new(0, 0, 10, 8), false)
        );
        assert!(back.contains(3, 3) && !back.contains(0, 0));
        assert_eq!(Selection::rect(all).unwrap().inverted(all), None);
    }

    #[test]
    fn moving_keeps_the_shape_and_cuts_at_the_edge() {
        let all = Area::new(0, 0, 10, 8);
        let inv = Selection::rect(Area::new(2, 2, 5, 4))
            .unwrap()
            .inverted(all)
            .unwrap();
        let moved = inv.moved(3, 0, all).unwrap();
        assert_eq!(moved.bounds, Area::new(3, 0, 10, 8));
        assert!(!moved.contains(5, 2) && moved.contains(8, 3) && !moved.contains(1, 1));
        assert_eq!(inv.moved(20, 0, all), None);
    }

    #[test]
    fn cut_out_leaves_the_unselected_pixels_transparent() {
        let pic = Picture::new(4, 4, [9, 9, 9, 255]);
        let inv = Selection::rect(Area::new(1, 1, 3, 3))
            .unwrap()
            .inverted(pic.area())
            .unwrap();
        let out = inv.cut_out(&pic);
        assert_eq!((out.get(0, 0), out.get(1, 1)), ([9, 9, 9, 255], CLEAR));
    }
}
