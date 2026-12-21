//! Text: the desktop's sans-serif font (asked from fontconfig), laid out from a top left
//! corner and drawn onto the picture.

use std::sync::LazyLock;

use ab_glyph::{Font as _, FontVec, Glyph, PxScale, ScaleFont as _, point};
use eframe::egui::{Pos2, pos2, vec2};

use crate::draw::edge;
use crate::history::Edit;
use crate::picture::{Area, Picture, Rgba, over};

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct TextStyle {
    /// The line height in pixels.
    pub size: f32,
    pub smooth: bool,
    pub color: Rgba,
}

/// The desktop's sans-serif font, or egui's own when fontconfig can't say.
// shortcut: one font, no fallback for letters it lacks (emoji, CJK) and no bold or italic;
// add a font choice and fallbacks when asked.
static FONT: LazyLock<FontVec> = LazyLock::new(|| {
    system_font().unwrap_or_else(|| {
        let defs = eframe::egui::FontDefinitions::default();
        let name = &defs.families[&eframe::egui::FontFamily::Proportional][0];
        let data = &defs.font_data[name];
        FontVec::try_from_vec_and_index((*data.font).as_ref().to_vec(), data.index)
            .expect("egui's own font")
    })
});

fn system_font() -> Option<FontVec> {
    let out = std::process::Command::new("fc-match")
        .args(["-f", "%{file}\n%{index}", "sans-serif"])
        .output()
        .ok()?;
    let out = String::from_utf8(out.stdout).ok()?;
    let (file, index) = out.split_once('\n')?;
    FontVec::try_from_vec_and_index(std::fs::read(file).ok()?, index.trim().parse().ok()?).ok()
}

/// Text laid out: its letters, the caret after the last one and the box around it all.
pub struct Laid {
    glyphs: Vec<Glyph>,
    pub caret: [Pos2; 2],
    pub bounds: (Pos2, Pos2),
}

/// Lays `text` out with its top left at `at`; each `\n` starts a line. Baselines fall on whole
/// pixels so the letters stay crisp.
pub fn lay_out(text: &str, at: Pos2, size: f32) -> Laid {
    let font = FONT.as_scaled(PxScale::from(size));
    let line = (font.height() + font.line_gap()).round();
    let mut glyphs = Vec::new();
    let (mut right, mut caret, mut bottom) = (at.x, at, at.y);
    for (i, row) in text.split('\n').enumerate() {
        let top = at.y + i as f32 * line;
        let baseline = (top + font.ascent()).round();
        let mut x = at.x;
        let mut last = None;
        for c in row.chars() {
            let id = font.glyph_id(c);
            if let Some(last) = last {
                x += font.kern(last, id);
            }
            glyphs.push(id.with_scale_and_position(size, point(x, baseline)));
            x += font.h_advance(id);
            last = Some(id);
        }
        right = right.max(x);
        caret = pos2(x, top);
        bottom = top + font.height();
    }
    Laid {
        glyphs,
        caret: [caret, caret + vec2(0.0, font.height())],
        bounds: (at, pos2(right, bottom)),
    }
}

/// Draws laid-out text in `clip`. Each pixel gets the most any letter covers it, so letters
/// touching don't build up darker. The pixels changed.
pub fn draw(pic: &mut Picture, edit: &mut Edit, clip: Area, laid: &Laid, style: TextStyle) -> Area {
    let font = &*FONT;
    let outlines: Vec<_> = laid
        .glyphs
        .iter()
        .filter_map(|g| font.outline_glyph(g.clone()))
        .collect();
    let area = outlines
        .iter()
        .map(|o| {
            let b = o.px_bounds();
            Area::around(b.min.x, b.min.y, b.max.x, b.max.y, clip)
        })
        .fold(Area::default(), Area::union);
    if area.is_empty() {
        return area;
    }
    let mut cover = vec![0.0_f32; area.w() * area.h()];
    for o in &outlines {
        let b = o.px_bounds();
        o.draw(|x, y, c| {
            let (x, y) = (b.min.x as i64 + i64::from(x), b.min.y as i64 + i64::from(y));
            let inside = x >= area.x0 as i64
                && y >= area.y0 as i64
                && x < area.x1 as i64
                && y < area.y1 as i64;
            if inside {
                let i = (y as usize - area.y0) * area.w() + (x as usize - area.x0);
                cover[i] = cover[i].max(c);
            }
        });
    }
    edit.keep(pic, area);
    for y in area.y0..area.y1 {
        for x in area.x0..area.x1 {
            let c = edge(
                cover[(y - area.y0) * area.w() + (x - area.x0)],
                style.smooth,
            );
            if c > 0.0 {
                pic.set(x, y, over(pic.get(x, y), style.color, c));
            }
        }
    }
    area
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLACK: Rgba = [0, 0, 0, 255];
    const WHITE: Rgba = [255, 255, 255, 255];

    fn style(smooth: bool) -> TextStyle {
        TextStyle {
            size: 20.0,
            smooth,
            color: BLACK,
        }
    }

    #[test]
    fn the_caret_follows_the_text_and_lines_go_down() {
        let at = pos2(10.0, 5.0);
        let empty = lay_out("", at, 20.0);
        assert_eq!(empty.caret[0], at);
        assert!(empty.caret[1].y > at.y + 15.0, "a line high");
        let one = lay_out("Hello", at, 20.0);
        assert!(one.caret[0].x > at.x + 30.0 && one.caret[0].y == at.y);
        let two = lay_out("Hello\nWorld", at, 20.0);
        assert!(two.caret[0].y >= at.y + 20.0, "the second line is lower");
        assert!(two.bounds.1.y >= two.caret[1].y);
    }

    #[test]
    fn letters_draw_inside_their_box_and_the_clip_only() {
        let mut pic = Picture::new(80, 40, WHITE);
        let laid = lay_out("Hi", pos2(4.0, 4.0), 20.0);
        let mut edit = Edit::default();
        let all = pic.area();
        let changed = draw(&mut pic, &mut edit, all, &laid, style(false));
        assert!(!changed.is_empty());
        let (lo, hi) = laid.bounds;
        let mut inked = 0;
        for y in 0..pic.h {
            for x in 0..pic.w {
                let px = pic.get(x, y);
                assert!(px == WHITE || px == BLACK, "hard edges: no greys");
                if px == BLACK {
                    inked += 1;
                    let c = pos2(x as f32 + 0.5, y as f32 + 0.5);
                    assert!(c.x > lo.x - 2.0 && c.x < hi.x + 2.0 && c.y > lo.y && c.y < hi.y);
                }
            }
        }
        assert!(inked > 20, "the letters are there");

        edit.restore(&mut pic);
        let left = Area::new(0, 0, 8, 40);
        let changed = draw(&mut pic, &mut Edit::default(), left, &laid, style(true));
        assert!(changed.x1 <= 8);
        assert!((8..80).all(|x| (0..40).all(|y| pic.get(x, y) == WHITE)));
    }
}
