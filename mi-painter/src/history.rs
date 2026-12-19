//! Undo and redo. A change in progress (`Edit`) keeps the pixels it touches as they were, by
//! 64×64 tile, so a stroke on a big photo stores only what it painted over, and a shape being
//! dragged can be drawn again from the original pixels every frame.

use std::collections::HashMap;

use crate::picture::{Area, Picture, Rgba};

const TILE: usize = 64;
/// Older steps are dropped beyond this much stored pixel data.
// shortcut: a fixed budget; make it a setting if someone edits huge pictures all day.
const BUDGET: usize = 512 << 20;

/// The pixels a change in progress touched, as they were before it.
#[derive(Default)]
pub struct Edit {
    tiles: HashMap<(usize, usize), Vec<Rgba>>,
}

impl Edit {
    fn tile_area(pic: &Picture, (tx, ty): (usize, usize)) -> Area {
        Area::new(tx * TILE, ty * TILE, tx * TILE + TILE, ty * TILE + TILE).intersect(pic.area())
    }

    /// Keeps the pixels of `a` as they are now, unless kept already. Call before changing them.
    pub fn keep(&mut self, pic: &Picture, a: Area) {
        if a.is_empty() {
            return;
        }
        for ty in a.y0 / TILE..a.y1.div_ceil(TILE) {
            for tx in a.x0 / TILE..a.x1.div_ceil(TILE) {
                self.tiles
                    .entry((tx, ty))
                    .or_insert_with(|| pic.copy(Self::tile_area(pic, (tx, ty))).px);
            }
        }
    }

    /// The pixel as it was before the change.
    pub fn before(&self, pic: &Picture, x: usize, y: usize) -> Rgba {
        match self.tiles.get(&(x / TILE, y / TILE)) {
            Some(tile) => {
                let a = Self::tile_area(pic, (x / TILE, y / TILE));
                tile[(y - a.y0) * a.w() + x - a.x0]
            }
            None => pic.get(x, y),
        }
    }

    /// Puts back all the pixels kept; the area changed.
    pub fn restore(&self, pic: &mut Picture) -> Area {
        let mut changed = Area::default();
        for (&tile, px) in &self.tiles {
            let a = Self::tile_area(pic, tile);
            for y in a.y0..a.y1 {
                let row = &px[(y - a.y0) * a.w()..(y - a.y0 + 1) * a.w()];
                pic.px[y * pic.w + a.x0..y * pic.w + a.x1].copy_from_slice(row);
            }
            changed = changed.union(a);
        }
        changed
    }

    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }
}

/// One step of the history: what to swap with the picture to undo (or, once undone, redo) it.
pub enum Patch {
    Tiles(HashMap<(usize, usize), Vec<Rgba>>),
    /// A new size (resize, crop, canvas size): the whole picture.
    Whole(Picture),
}

impl Patch {
    /// Swaps its pixels with the picture's; the area changed (all of it for `Whole`).
    fn swap(&mut self, pic: &mut Picture) -> Area {
        match self {
            Patch::Tiles(tiles) => {
                let mut changed = Area::default();
                for (&tile, px) in tiles.iter_mut() {
                    let a = Edit::tile_area(pic, tile);
                    for y in a.y0..a.y1 {
                        let row = &mut px[(y - a.y0) * a.w()..(y - a.y0 + 1) * a.w()];
                        row.swap_with_slice(&mut pic.px[y * pic.w + a.x0..y * pic.w + a.x1]);
                    }
                    changed = changed.union(a);
                }
                changed
            }
            Patch::Whole(other) => {
                std::mem::swap(pic, other);
                pic.area()
            }
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Patch::Tiles(tiles) => tiles.values().map(|t| t.len() * 4).sum(),
            Patch::Whole(p) => p.px.len() * 4,
        }
    }
}

impl From<Edit> for Patch {
    fn from(edit: Edit) -> Self {
        Patch::Tiles(edit.tiles)
    }
}

#[derive(Default)]
pub struct History {
    undo: Vec<Patch>,
    redo: Vec<Patch>,
    /// How many steps there were to undo when last saved (or opened); None when that state
    /// can't come back.
    saved: Option<usize>,
    bytes: usize,
}

impl History {
    /// A history whose start is the picture as opened or saved.
    pub fn new_saved() -> Self {
        Self {
            saved: Some(0),
            ..Self::default()
        }
    }

    pub fn push(&mut self, patch: Patch) {
        self.bytes -= self.redo.iter().map(Patch::bytes).sum::<usize>();
        self.redo.clear();
        if self.saved.is_some_and(|s| s > self.undo.len()) {
            self.saved = None;
        }
        self.bytes += patch.bytes();
        self.undo.push(patch);
        while self.bytes > BUDGET && self.undo.len() > 1 {
            self.bytes -= self.undo.remove(0).bytes();
            self.saved = self.saved.and_then(|s| s.checked_sub(1));
        }
    }

    /// Undoes the last step; the area changed.
    pub fn undo(&mut self, pic: &mut Picture) -> Option<Area> {
        let mut patch = self.undo.pop()?;
        let changed = self.swap(&mut patch, pic);
        self.redo.push(patch);
        Some(changed)
    }

    pub fn redo(&mut self, pic: &mut Picture) -> Option<Area> {
        let mut patch = self.redo.pop()?;
        let changed = self.swap(&mut patch, pic);
        self.undo.push(patch);
        Some(changed)
    }

    /// A whole-picture step holds the other size after swapping: count it again.
    fn swap(&mut self, patch: &mut Patch, pic: &mut Picture) -> Area {
        let before = patch.bytes();
        let changed = patch.swap(pic);
        self.bytes = self.bytes + patch.bytes() - before;
        changed
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn is_dirty(&self) -> bool {
        self.saved != Some(self.undo.len())
    }

    /// How many steps there are to undo: what a save started now saves.
    pub fn steps(&self) -> usize {
        self.undo.len()
    }

    /// A save started at `steps` finished (later steps stay unsaved).
    pub fn mark_saved_at(&mut self, steps: usize) {
        self.saved = Some(steps);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture::{CLEAR, WHITE};

    #[test]
    fn undo_and_redo_swap_only_the_tiles_touched() {
        let mut pic = Picture::new(200, 150, WHITE);
        let mut history = History::new_saved();
        let mut edit = Edit::default();
        let a = Area::new(60, 60, 70, 70);
        edit.keep(&pic, a);
        pic.fill(a, CLEAR);
        assert_eq!(edit.before(&pic, 65, 65), WHITE);
        let patch = Patch::from(edit);
        // Four tiles around (64, 64), not the whole picture.
        assert_eq!(patch.bytes(), 4 * TILE * TILE * 4);
        history.push(patch);
        assert!(history.is_dirty());

        let changed = history.undo(&mut pic).unwrap();
        assert_eq!(changed, Area::new(0, 0, 128, 128));
        assert_eq!(pic, Picture::new(200, 150, WHITE));
        assert!(!history.is_dirty(), "back to the saved state");
        history.redo(&mut pic);
        assert_eq!(pic.get(65, 65), CLEAR);
        assert!(history.is_dirty());
    }

    #[test]
    fn a_new_step_after_undo_makes_the_saved_state_unreachable() {
        let mut pic = Picture::new(10, 10, WHITE);
        let mut history = History::new_saved();
        let whole = |pic: &mut Picture, history: &mut History, w| {
            let old = std::mem::replace(pic, Picture::new(w, 10, CLEAR));
            history.push(Patch::Whole(old));
        };
        whole(&mut pic, &mut history, 20);
        history.mark_saved_at(history.steps());
        history.undo(&mut pic);
        assert_eq!(pic.w, 10);
        whole(&mut pic, &mut history, 30);
        assert!(history.is_dirty() && !history.can_redo());
        history.undo(&mut pic);
        assert!(history.is_dirty(), "the saved 20-wide picture is gone");
    }

    #[test]
    fn restore_puts_back_the_original_pixels() {
        let mut pic = Picture::new(100, 100, WHITE);
        let mut edit = Edit::default();
        let a = Area::new(10, 10, 90, 90);
        edit.keep(&pic, a);
        pic.fill(a, CLEAR);
        edit.restore(&mut pic);
        assert_eq!(pic, Picture::new(100, 100, WHITE));
    }
}
