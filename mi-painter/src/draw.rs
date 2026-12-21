//! Drawing onto the picture: brush and eraser strokes, pencil lines, shapes and flood fill.
//! Everything goes through an `Edit`, which keeps the pixels as they were for undo.
//! Positions are in picture pixels, a pixel's centre at +0.5.

use eframe::egui::{Pos2, Vec2, pos2, vec2};

use crate::history::Edit;
use crate::picture::{Area, Picture, Rgba, erase, over};

/// How much of a pixel an edge covers: smooth (anti-aliased), or all or nothing.
pub fn edge(cover: f32, smooth: bool) -> f32 {
    match smooth {
        true => cover.clamp(0.0, 1.0),
        false if cover >= 0.5 => 1.0,
        false => 0.0,
    }
}

fn centre(x: usize, y: usize) -> Pos2 {
    pos2(x as f32 + 0.5, y as f32 + 0.5)
}

fn segment_distance(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let t = match ab.length_sq() {
        0.0 => 0.0,
        len => ((p - a).dot(ab) / len).clamp(0.0, 1.0),
    };
    (p - (a + ab * t)).length()
}

/// A brush or eraser stroke. Each pixel gets the most any part of the stroke covered it, so
/// overlaps and slow drags don't build up darker (or more transparent).
pub struct Stroke {
    color: Rgba,
    erase: bool,
    radius: f32,
    smooth: bool,
    last: Pos2,
    /// How much of each pixel the stroke covers so far (0..=255).
    cover: Vec<u8>,
}

impl Stroke {
    /// `width`: the brush's diameter in pixels. Call `to(at)` for the first dab.
    pub fn new(
        pic: &Picture,
        color: Rgba,
        erase: bool,
        width: f32,
        smooth: bool,
        at: Pos2,
    ) -> Self {
        Self {
            color,
            erase,
            radius: width / 2.0,
            smooth,
            last: at,
            cover: vec![0; pic.w * pic.h],
        }
    }

    /// Continues the stroke from where it was to `to`; the pixels changed.
    pub fn to(&mut self, pic: &mut Picture, edit: &mut Edit, clip: Area, to: Pos2) -> Area {
        let (a, b, r) = (self.last, to, self.radius);
        self.last = to;
        let area = Area::around(
            a.x.min(b.x) - r - 1.0,
            a.y.min(b.y) - r - 1.0,
            a.x.max(b.x) + r + 1.0,
            a.y.max(b.y) + r + 1.0,
            clip,
        );
        edit.keep(pic, area);
        for y in area.y0..area.y1 {
            for x in area.x0..area.x1 {
                let c = edge(r + 0.5 - segment_distance(centre(x, y), a, b), self.smooth);
                let c = (c * 255.0).round() as u8;
                let i = y * pic.w + x;
                if c > self.cover[i] {
                    self.cover[i] = c;
                    let (was, c) = (edit.before(pic, x, y), c as f32 / 255.0);
                    let now = match self.erase {
                        true => erase(was, c),
                        false => over(was, self.color, c),
                    };
                    pic.set(x, y, now);
                }
            }
        }
        area
    }
}

/// A one-pixel line from pixel `a` to pixel `b` (both drawn) in exactly `color`, replacing
/// what's there; the pixels changed.
pub fn pencil(
    pic: &mut Picture,
    edit: &mut Edit,
    clip: Area,
    a: (i64, i64),
    b: (i64, i64),
    color: Rgba,
) -> Area {
    let (lo, hi) = (|v: i64| v.max(0) as usize, |v: i64| (v + 1).max(0) as usize);
    let area = Area::new(
        lo(a.0.min(b.0)),
        lo(a.1.min(b.1)),
        hi(a.0.max(b.0)),
        hi(a.1.max(b.1)),
    )
    .intersect(clip);
    edit.keep(pic, area);
    // Bresenham.
    let (dx, dy) = ((b.0 - a.0).abs(), -(b.1 - a.1).abs());
    let (sx, sy) = ((b.0 - a.0).signum(), (b.1 - a.1).signum());
    let (mut x, mut y, mut err) = (a.0, a.1, dx + dy);
    loop {
        if x >= 0 && y >= 0 && area.contains(x as usize, y as usize) {
            pic.set(x as usize, y as usize, color);
        }
        if (x, y) == b {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
    area
}

/// How a rectangle or ellipse is drawn.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShapeFill {
    Outline,
    Filled,
    /// The outline in one colour, the inside in the other.
    Both,
}

#[derive(Clone, Copy)]
pub struct ShapeStyle {
    pub width: f32,
    pub smooth: bool,
    pub fill: ShapeFill,
    /// The outline's colour (and the inside's, for `ShapeFill::Filled`).
    pub color: Rgba,
    /// The inside's colour for `ShapeFill::Both`.
    pub inside: Rgba,
}

/// Lays `color` over the pixels of `area`, as much as `cover` says for each centre.
fn paint(
    pic: &mut Picture,
    edit: &mut Edit,
    area: Area,
    color: Rgba,
    cover: impl Fn(Pos2) -> f32,
) -> Area {
    edit.keep(pic, area);
    for y in area.y0..area.y1 {
        for x in area.x0..area.x1 {
            let c = cover(centre(x, y));
            if c > 0.0 {
                pic.set(x, y, over(pic.get(x, y), color, c));
            }
        }
    }
    area
}

/// The pixel cells from the one under `a` to the one under `b`, as a span of pixel edges.
pub fn cells(a: Pos2, b: Pos2) -> (Pos2, Pos2) {
    let lo = pos2(a.x.min(b.x).floor(), a.y.min(b.y).floor());
    let hi = pos2(a.x.max(b.x).floor() + 1.0, a.y.max(b.y).floor() + 1.0);
    (lo, hi)
}

/// A straight line with round ends, `style.width` wide in `style.color`, between the centres
/// of the pixels under `a` and `b`.
pub fn line(
    pic: &mut Picture,
    edit: &mut Edit,
    clip: Area,
    a: Pos2,
    b: Pos2,
    style: ShapeStyle,
) -> Area {
    let snap = |p: Pos2| pos2(p.x.floor() + 0.5, p.y.floor() + 0.5);
    let (a, b, r, smooth) = (snap(a), snap(b), style.width / 2.0, style.smooth);
    let area = Area::around(
        a.x.min(b.x) - r - 1.0,
        a.y.min(b.y) - r - 1.0,
        a.x.max(b.x) + r + 1.0,
        a.y.max(b.y) + r + 1.0,
        clip,
    );
    paint(pic, edit, area, style.color, |p| {
        edge(r + 0.5 - segment_distance(p, a, b), smooth)
    })
}

/// How much of the pixel centred at `p` lies in the box `lo..hi` (exact for a box).
fn box_cover(p: Pos2, lo: Pos2, hi: Pos2) -> f32 {
    let along = |c: f32, lo: f32, hi: f32| ((c + 0.5).min(hi) - (c - 0.5).max(lo)).clamp(0.0, 1.0);
    along(p.x, lo.x, hi.x) * along(p.y, lo.y, hi.y)
}

/// A rectangle over the pixels from the one under `a` to the one under `b`.
pub fn rectangle(
    pic: &mut Picture,
    edit: &mut Edit,
    clip: Area,
    a: Pos2,
    b: Pos2,
    style: ShapeStyle,
) -> Area {
    let (lo, hi) = cells(a, b);
    let w = style.width;
    let (ilo, ihi) = (lo + vec2(w, w), hi - vec2(w, w));
    let inner = move |p: Pos2| match ilo.x < ihi.x && ilo.y < ihi.y {
        true => box_cover(p, ilo, ihi),
        false => 0.0,
    };
    let outer = move |p: Pos2| box_cover(p, lo, hi);
    shape(pic, edit, clip, lo, hi, style, outer, inner)
}

/// Roughly how far `p` (from the centre) is outside the ellipse with radii `r` (negative
/// inside); good near the edge, which is all the coverage needs.
fn ellipse_distance(p: Vec2, r: Vec2) -> f32 {
    if r.x <= 0.0 || r.y <= 0.0 {
        return f32::MAX;
    }
    let k1 = vec2(p.x / r.x, p.y / r.y).length();
    let k2 = vec2(p.x / (r.x * r.x), p.y / (r.y * r.y)).length();
    match k2 {
        0.0 => -r.x.min(r.y),
        k2 => k1 * (k1 - 1.0) / k2,
    }
}

/// An ellipse in the box over the pixels from the one under `a` to the one under `b`.
pub fn ellipse(
    pic: &mut Picture,
    edit: &mut Edit,
    clip: Area,
    a: Pos2,
    b: Pos2,
    style: ShapeStyle,
) -> Area {
    let (lo, hi) = cells(a, b);
    let (c, r) = (lo + (hi - lo) / 2.0, (hi - lo) / 2.0);
    let w = style.width;
    let outer = move |p: Pos2| (0.5 - ellipse_distance(p - c, r)).clamp(0.0, 1.0);
    let inner = move |p: Pos2| (0.5 - ellipse_distance(p - c, r - vec2(w, w))).clamp(0.0, 1.0);
    shape(pic, edit, clip, lo, hi, style, outer, inner)
}

/// A shape within `lo..hi`: its outline is what `outer` covers and `inner` doesn't, its
/// inside what `inner` covers.
#[allow(clippy::too_many_arguments)]
fn shape(
    pic: &mut Picture,
    edit: &mut Edit,
    clip: Area,
    lo: Pos2,
    hi: Pos2,
    style: ShapeStyle,
    outer: impl Fn(Pos2) -> f32,
    inner: impl Fn(Pos2) -> f32,
) -> Area {
    let area = Area::around(lo.x, lo.y, hi.x, hi.y, clip);
    let smooth = style.smooth;
    match style.fill {
        ShapeFill::Filled => paint(pic, edit, area, style.color, |p| edge(outer(p), smooth)),
        ShapeFill::Outline => paint(pic, edit, area, style.color, |p| {
            edge((outer(p) - inner(p)).max(0.0), smooth)
        }),
        ShapeFill::Both => {
            paint(pic, edit, area, style.inside, |p| edge(inner(p), smooth));
            paint(pic, edit, area, style.color, |p| {
                edge((outer(p) - inner(p)).max(0.0), smooth)
            })
        }
    }
}

/// Fills the pixels of similar colour connected to (x, y) with exactly `color`, among the
/// `selected` ones in `clip`. `tolerance` (0..=100 %) is how different a pixel may be from the
/// one clicked. The pixels changed.
pub fn flood(
    pic: &mut Picture,
    edit: &mut Edit,
    clip: Area,
    (x, y): (usize, usize),
    color: Rgba,
    tolerance: u8,
    selected: impl Fn(usize, usize) -> bool,
) -> Area {
    if !clip.contains(x, y) || !selected(x, y) {
        return Area::default();
    }
    // Compared premultiplied, so every fully transparent pixel counts as the same colour.
    let pre = |[r, g, b, a]: Rgba| {
        let m = |c: u8| (c as u32 * a as u32 / 255) as u8;
        [m(r), m(g), m(b), a]
    };
    let (seed, limit) = (pre(pic.get(x, y)), tolerance as u32 * 255 / 100);
    let similar = |p: Rgba| {
        let p = pre(p);
        (0..4).all(|i| p[i].abs_diff(seed[i]) as u32 <= limit)
    };
    let like = |x: usize, y: usize| selected(x, y) && similar(pic.get(x, y));
    let index = |x: usize, y: usize| (y - clip.y0) * clip.w() + x - clip.x0;
    let mut seen = vec![false; clip.w() * clip.h()];
    let (mut spans, mut stack) = (Vec::new(), vec![(x, y)]);
    while let Some((x, y)) = stack.pop() {
        if seen[index(x, y)] {
            continue;
        }
        let (mut l, mut r) = (x, x);
        while l > clip.x0 && !seen[index(l - 1, y)] && like(l - 1, y) {
            l -= 1;
        }
        while r + 1 < clip.x1 && !seen[index(r + 1, y)] && like(r + 1, y) {
            r += 1;
        }
        for i in l..=r {
            seen[index(i, y)] = true;
        }
        spans.push((y, l, r));
        for ny in [y.checked_sub(1), Some(y + 1)].into_iter().flatten() {
            if !(clip.y0..clip.y1).contains(&ny) {
                continue;
            }
            let mut i = l;
            while i <= r {
                if !seen[index(i, ny)] && like(i, ny) {
                    stack.push((i, ny));
                    // One seed per run of similar pixels.
                    while i <= r && like(i, ny) {
                        i += 1;
                    }
                }
                i += 1;
            }
        }
    }
    let mut changed = Area::default();
    for (y, l, r) in spans {
        let row = Area::new(l, y, r + 1, y + 1);
        if (l..=r).any(|x| pic.get(x, y) != color) {
            edit.keep(pic, row);
            for x in l..=r {
                pic.set(x, y, color);
            }
            changed = changed.union(row);
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture::{CLEAR, WHITE};

    const RED: Rgba = [255, 0, 0, 255];
    const BLUE: Rgba = [0, 0, 255, 255];

    fn style(fill: ShapeFill, width: f32) -> ShapeStyle {
        ShapeStyle {
            width,
            smooth: false,
            fill,
            color: RED,
            inside: BLUE,
        }
    }

    /// The picture as rows of characters: `.` white, `r` red, `b` blue, `?` anything else.
    fn rows(pic: &Picture) -> Vec<String> {
        (0..pic.h)
            .map(|y| {
                (0..pic.w)
                    .map(|x| match pic.get(x, y) {
                        WHITE => '.',
                        RED => 'r',
                        BLUE => 'b',
                        _ => '?',
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn a_stroke_crossing_itself_doesnt_get_darker() {
        let mut pic = Picture::new(20, 20, WHITE);
        let half_red = [255, 0, 0, 128];
        let mut edit = Edit::default();
        let mut s = Stroke::new(&pic, half_red, false, 4.0, true, pos2(2.0, 10.0));
        let clip = pic.area();
        s.to(&mut pic, &mut edit, clip, pos2(18.0, 10.0));
        let once = pic.get(10, 10);
        s.to(&mut pic, &mut edit, clip, pos2(2.0, 10.0));
        s.to(&mut pic, &mut edit, clip, pos2(18.0, 10.0));
        assert_eq!(pic.get(10, 10), once);
        assert_eq!(once, [255, 127, 127, 255]);
    }

    #[test]
    fn the_eraser_makes_pixels_transparent_and_respects_the_clip() {
        let mut pic = Picture::new(10, 10, WHITE);
        let mut edit = Edit::default();
        let mut s = Stroke::new(&pic, CLEAR, true, 4.0, false, pos2(1.0, 5.0));
        let clip = Area::new(0, 0, 5, 10);
        s.to(&mut pic, &mut edit, clip, pos2(9.0, 5.0));
        assert_eq!(pic.get(3, 5), CLEAR);
        assert_eq!(pic.get(7, 5), WHITE, "outside the selection");
    }

    #[test]
    fn pencil_draws_every_pixel_of_the_line() {
        let mut pic = Picture::new(5, 3, WHITE);
        {
            let all = pic.area();
            pencil(&mut pic, &mut Edit::default(), all, (0, 0), (4, 2), RED)
        };
        assert_eq!(rows(&pic), ["r....", ".rr..", "...rr"]);
    }

    #[test]
    fn shapes_cover_the_cells_dragged_over() {
        let mut pic = Picture::new(6, 5, WHITE);
        let (a, b) = (pos2(1.2, 0.5), pos2(4.9, 3.1));
        {
            let all = pic.area();
            rectangle(
                &mut pic,
                &mut Edit::default(),
                all,
                a,
                b,
                style(ShapeFill::Outline, 1.0),
            )
        };
        assert_eq!(
            rows(&pic),
            [".rrrr.", ".r..r.", ".r..r.", ".rrrr.", "......"]
        );
        let mut pic = Picture::new(6, 5, WHITE);
        {
            let all = pic.area();
            rectangle(
                &mut pic,
                &mut Edit::default(),
                all,
                a,
                b,
                style(ShapeFill::Both, 1.0),
            )
        };
        assert_eq!(
            rows(&pic),
            [".rrrr.", ".rbbr.", ".rbbr.", ".rrrr.", "......"]
        );
        let mut pic = Picture::new(7, 7, WHITE);
        let (a, b) = (pos2(0.0, 0.0), pos2(6.5, 6.5));
        {
            let all = pic.area();
            ellipse(
                &mut pic,
                &mut Edit::default(),
                all,
                a,
                b,
                style(ShapeFill::Filled, 1.0),
            )
        };
        assert_eq!(
            rows(&pic),
            [
                "..rrr..", ".rrrrr.", "rrrrrrr", "rrrrrrr", "rrrrrrr", ".rrrrr.", "..rrr.."
            ]
        );
    }

    #[test]
    fn flood_fills_the_connected_similar_area_only() {
        let mut pic = Picture::new(5, 3, WHITE);
        // A red wall in column 2 with a gap at the bottom; a near-white pixel left of it.
        for y in 0..2 {
            pic.set(2, y, RED);
        }
        pic.set(0, 0, [250, 250, 250, 255]);
        let mut edit = Edit::default();
        flood(
            &mut pic,
            &mut edit,
            Area::new(0, 0, 5, 2),
            (4, 0),
            BLUE,
            0,
            |_, _| true,
        );
        assert_eq!(
            rows(&pic),
            ["?.rbb", "..rbb", "....."],
            "stops at the wall and clip"
        );
        let mut pic = Picture::new(5, 3, WHITE);
        pic.set(0, 0, [250, 250, 250, 255]);
        for y in 0..2 {
            pic.set(2, y, RED);
        }
        {
            let all = pic.area();
            flood(
                &mut pic,
                &mut Edit::default(),
                all,
                (4, 0),
                BLUE,
                5,
                |_, _| true,
            )
        };
        assert_eq!(
            rows(&pic),
            ["bbrbb", "bbrbb", "bbbbb"],
            "round the wall, 5 % tolerance"
        );
    }
}
