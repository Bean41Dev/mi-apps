//! The picture: RGBA pixels with straight (not premultiplied) alpha.

use eframe::egui::{Color32, ColorImage};

pub type Rgba = [u8; 4];
pub const CLEAR: Rgba = [0, 0, 0, 0];
pub const WHITE: Rgba = [255, 255, 255, 255];

/// A rectangle of pixels: columns `x0..x1`, rows `y0..y1`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Area {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}

impl Area {
    pub fn new(x0: usize, y0: usize, x1: usize, y1: usize) -> Self {
        Self { x0, y0, x1, y1 }
    }

    pub fn w(&self) -> usize {
        self.x1.saturating_sub(self.x0)
    }

    pub fn h(&self) -> usize {
        self.y1.saturating_sub(self.y0)
    }

    pub fn is_empty(&self) -> bool {
        self.w() == 0 || self.h() == 0
    }

    pub fn contains(&self, x: usize, y: usize) -> bool {
        (self.x0..self.x1).contains(&x) && (self.y0..self.y1).contains(&y)
    }

    pub fn intersect(self, o: Area) -> Area {
        Area::new(
            self.x0.max(o.x0),
            self.y0.max(o.y0),
            self.x1.min(o.x1),
            self.y1.min(o.y1),
        )
    }

    pub fn union(self, o: Area) -> Area {
        match (self.is_empty(), o.is_empty()) {
            (true, _) => o,
            (_, true) => self,
            _ => Area::new(
                self.x0.min(o.x0),
                self.y0.min(o.y0),
                self.x1.max(o.x1),
                self.y1.max(o.y1),
            ),
        }
    }

    /// The pixels touched by the span `x0..x1` × `y0..y1` (picture coordinates, may lie
    /// outside), within `clip`.
    pub fn around(x0: f32, y0: f32, x1: f32, y1: f32, clip: Area) -> Area {
        let lo = |v: f32| v.floor().max(0.0) as usize;
        let hi = |v: f32| v.ceil().max(0.0) as usize;
        Area::new(lo(x0), lo(y0), hi(x1), hi(y1)).intersect(clip)
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Picture {
    pub w: usize,
    pub h: usize,
    pub px: Vec<Rgba>,
}

impl Picture {
    pub fn new(w: usize, h: usize, fill: Rgba) -> Self {
        Self {
            w,
            h,
            px: vec![fill; w * h],
        }
    }

    pub fn area(&self) -> Area {
        Area::new(0, 0, self.w, self.h)
    }

    pub fn get(&self, x: usize, y: usize) -> Rgba {
        self.px[y * self.w + x]
    }

    pub fn set(&mut self, x: usize, y: usize, c: Rgba) {
        self.px[y * self.w + x] = c;
    }

    /// The pixels of `a` (within the picture) as a picture of their own.
    pub fn copy(&self, a: Area) -> Picture {
        let a = a.intersect(self.area());
        let mut px = Vec::with_capacity(a.w() * a.h());
        for y in a.y0..a.y1 {
            px.extend_from_slice(&self.px[y * self.w + a.x0..y * self.w + a.x1]);
        }
        Picture {
            w: a.w(),
            h: a.h(),
            px,
        }
    }

    /// Puts `src` with its top left at (x, y), over what's there (its transparent parts let
    /// the picture show), within `clip`. The pixels changed.
    pub fn paste(&mut self, src: &Picture, x: isize, y: isize, clip: Area) -> Area {
        let at = |v: isize| v.max(0) as usize;
        let to = |v: isize, n: usize| (v + n as isize).max(0) as usize;
        let a = Area::new(at(x), at(y), to(x, src.w), to(y, src.h)).intersect(clip);
        for py in a.y0..a.y1 {
            for px in a.x0..a.x1 {
                let s = src.get((px as isize - x) as usize, (py as isize - y) as usize);
                let d = self.get(px, py);
                self.set(px, py, over(d, s, 1.0));
            }
        }
        a
    }

    #[cfg(test)]
    pub fn fill(&mut self, a: Area, c: Rgba) {
        let a = a.intersect(self.area());
        for y in a.y0..a.y1 {
            self.px[y * self.w + a.x0..y * self.w + a.x1].fill(c);
        }
    }

    /// For egui, which wants premultiplied alpha.
    pub fn color_image(&self, a: Area) -> ColorImage {
        let pixels = (a.y0..a.y1)
            .flat_map(|y| self.px[y * self.w + a.x0..y * self.w + a.x1].iter())
            .map(|&[r, g, b, a]| Color32::from_rgba_unmultiplied(r, g, b, a))
            .collect();
        ColorImage::new([a.w(), a.h()], pixels)
    }

    pub fn from_color_image(image: &ColorImage) -> Picture {
        Picture {
            w: image.width(),
            h: image.height(),
            px: image
                .pixels()
                .iter()
                .map(|c| c.to_srgba_unmultiplied())
                .collect(),
        }
    }

    pub fn from_rgba8(image: image::RgbaImage) -> Picture {
        let (w, h) = (image.width() as usize, image.height() as usize);
        let px = image.into_raw().as_chunks::<4>().0.to_vec();
        Picture { w, h, px }
    }

    pub fn to_rgba8(&self) -> image::RgbaImage {
        let bytes = self.px.iter().flatten().copied().collect();
        image::RgbaImage::from_raw(self.w as u32, self.h as u32, bytes).expect("w × h × 4 bytes")
    }

    /// Scaled to `w` × `h`. Resampled with premultiplied alpha, so transparent pixels don't
    /// bleed their (invisible) colour into the edges.
    pub fn resized(&self, w: usize, h: usize) -> Picture {
        let mut pre = self.clone();
        for p in &mut pre.px {
            *p = premultiply(*p);
        }
        let image = image::imageops::resize(
            &pre.to_rgba8(),
            w as u32,
            h as u32,
            image::imageops::FilterType::CatmullRom,
        );
        let mut out = Picture::from_rgba8(image);
        for p in &mut out.px {
            *p = unpremultiply(*p);
        }
        out
    }

    /// On a canvas of `w` × `h`, with this picture's top left at (x, y) and `fill` around it.
    pub fn on_canvas(&self, w: usize, h: usize, x: isize, y: isize, fill: Rgba) -> Picture {
        let mut out = Picture::new(w, h, fill);
        let area = out.area();
        let at = |v: isize| v.max(0) as usize;
        let a = Area::new(
            at(x),
            at(y),
            at(x + self.w as isize),
            at(y + self.h as isize),
        )
        .intersect(area);
        for py in a.y0..a.y1 {
            for px in a.x0..a.x1 {
                let p = self.get((px as isize - x) as usize, (py as isize - y) as usize);
                out.set(px, py, p);
            }
        }
        out
    }

    /// Turned `degrees` clockwise. Quarter turns move pixels exactly; other angles make the
    /// canvas fit the turned picture (corners transparent), sampled smoothly.
    pub fn rotated(&self, degrees: u32) -> Picture {
        let (w, h) = (self.w, self.h);
        let quarter = |nw: usize, nh: usize, src: &dyn Fn(usize, usize) -> (usize, usize)| {
            let mut out = Picture::new(nw, nh, CLEAR);
            for y in 0..nh {
                for x in 0..nw {
                    let (sx, sy) = src(x, y);
                    out.set(x, y, self.get(sx, sy));
                }
            }
            out
        };
        match degrees % 360 {
            0 => self.clone(),
            90 => quarter(h, w, &|x, y| (y, h - 1 - x)),
            180 => quarter(w, h, &|x, y| (w - 1 - x, h - 1 - y)),
            270 => quarter(h, w, &|x, y| (w - 1 - y, x)),
            d => {
                let (nw, nh) = rotated_size(w, h, d);
                let (sin, cos) = (d as f32).to_radians().sin_cos();
                let pre: Vec<[f32; 4]> = (self.px.iter())
                    .map(|&p| {
                        let a = p[3] as f32 / 255.0;
                        [
                            p[0] as f32 * a,
                            p[1] as f32 * a,
                            p[2] as f32 * a,
                            p[3] as f32,
                        ]
                    })
                    .collect();
                let at =
                    |x: isize, y: isize| match x >= 0 && y >= 0 && x < w as isize && y < h as isize
                    {
                        true => pre[y as usize * w + x as usize],
                        false => [0.0; 4],
                    };
                let (cx, cy, ncx, ncy) = (
                    w as f32 / 2.0,
                    h as f32 / 2.0,
                    nw as f32 / 2.0,
                    nh as f32 / 2.0,
                );
                let mut out = Picture::new(nw, nh, CLEAR);
                for y in 0..nh {
                    for x in 0..nw {
                        // Back from the output pixel's centre to the source (the inverse turn),
                        // then between the four nearest source pixels.
                        let (ox, oy) = (x as f32 + 0.5 - ncx, y as f32 + 0.5 - ncy);
                        let sx = ox * cos + oy * sin + cx - 0.5;
                        let sy = -ox * sin + oy * cos + cy - 0.5;
                        let (x0, y0) = (sx.floor(), sy.floor());
                        let (fx, fy) = (sx - x0, sy - y0);
                        let (x0, y0) = (x0 as isize, y0 as isize);
                        let mut c = [0.0f32; 4];
                        for (dx, dy, wt) in [
                            (0, 0, (1.0 - fx) * (1.0 - fy)),
                            (1, 0, fx * (1.0 - fy)),
                            (0, 1, (1.0 - fx) * fy),
                            (1, 1, fx * fy),
                        ] {
                            let p = at(x0 + dx, y0 + dy);
                            for i in 0..4 {
                                c[i] += p[i] * wt;
                            }
                        }
                        if c[3] >= 0.5 {
                            let a = c[3] / 255.0;
                            let ch = |v: f32| (v / a).round().clamp(0.0, 255.0) as u8;
                            out.set(x, y, [ch(c[0]), ch(c[1]), ch(c[2]), c[3].round() as u8]);
                        }
                    }
                }
                out
            }
        }
    }

    /// Mirrored left to right, or top to bottom.
    pub fn flipped(&self, horizontal: bool) -> Picture {
        let mut out = self.clone();
        if horizontal {
            out.px.chunks_exact_mut(self.w).for_each(<[Rgba]>::reverse);
        } else {
            for (row, src) in out
                .px
                .chunks_exact_mut(self.w)
                .zip(self.px.chunks_exact(self.w).rev())
            {
                row.copy_from_slice(src);
            }
        }
        out
    }

    /// Whether any pixel isn't fully opaque (saving as JPEG puts those on white).
    pub fn has_transparency(&self) -> bool {
        self.px.iter().any(|p| p[3] < 255)
    }
}

/// The canvas a `w` × `h` picture needs turned `degrees` clockwise.
pub fn rotated_size(w: usize, h: usize, degrees: u32) -> (usize, usize) {
    let (sin, cos) = (degrees as f32).to_radians().sin_cos();
    let (sin, cos) = (sin.abs(), cos.abs());
    // Without float noise making 10.0000001 into 11.
    let fit = |v: f32| ((v - 1e-3).ceil() as usize).max(1);
    (
        fit(w as f32 * cos + h as f32 * sin),
        fit(w as f32 * sin + h as f32 * cos),
    )
}

fn premultiply([r, g, b, a]: Rgba) -> Rgba {
    let m = |c: u8| ((c as u32 * a as u32 + 127) / 255) as u8;
    [m(r), m(g), m(b), a]
}

fn unpremultiply([r, g, b, a]: Rgba) -> Rgba {
    if a == 0 {
        return CLEAR;
    }
    let u = |c: u8| ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
    [u(r), u(g), u(b), a]
}

/// `color` laid over `dst`, `cover` (0..=1) of it.
pub fn over(dst: Rgba, color: Rgba, cover: f32) -> Rgba {
    let sa = color[3] as f32 / 255.0 * cover;
    if sa <= 0.0 {
        return dst;
    }
    let da = dst[3] as f32 / 255.0;
    let oa = sa + da * (1.0 - sa);
    let ch =
        |i: usize| ((color[i] as f32 * sa + dst[i] as f32 * da * (1.0 - sa)) / oa).round() as u8;
    [ch(0), ch(1), ch(2), (oa * 255.0).round() as u8]
}

/// `dst` with `cover` (0..=1) of it rubbed out to transparent.
pub fn erase(dst: Rgba, cover: f32) -> Rgba {
    let a = (dst[3] as f32 * (1.0 - cover)).round() as u8;
    match a {
        0 => CLEAR,
        a => [dst[0], dst[1], dst[2], a],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn over_blends_and_keeps_opaque_opaque() {
        let red = [255, 0, 0, 255];
        assert_eq!(over(WHITE, red, 1.0), red);
        assert_eq!(over(WHITE, red, 0.0), WHITE);
        assert_eq!(over(WHITE, red, 0.5), [255, 128, 128, 255]);
        // On transparent, the colour stays the colour and only the alpha is partial.
        assert_eq!(over(CLEAR, red, 0.5), [255, 0, 0, 128]);
        assert_eq!(erase(red, 1.0), CLEAR);
        assert_eq!(erase(red, 0.5), [255, 0, 0, 128]);
    }

    #[test]
    fn copy_paste_and_canvas_keep_pixels_in_place() {
        let mut p = Picture::new(4, 3, WHITE);
        p.set(1, 1, [1, 2, 3, 255]);
        let part = p.copy(Area::new(1, 1, 3, 3));
        assert_eq!((part.w, part.h, part.get(0, 0)), (2, 2, [1, 2, 3, 255]));
        let mut q = Picture::new(4, 3, CLEAR);
        // Partly outside: only what fits, at the right place (its second column at x = 0).
        let all = q.area();
        assert_eq!(q.paste(&part, -1, 1, all), Area::new(0, 1, 1, 3));
        assert_eq!((q.get(0, 1), q.get(1, 1)), (WHITE, CLEAR));
        q.paste(&part, 2, 0, all);
        assert_eq!(q.get(2, 0), [1, 2, 3, 255]);
        let bigger = p.on_canvas(6, 5, 1, 2, CLEAR);
        assert_eq!(
            (bigger.get(2, 3), bigger.get(0, 0)),
            ([1, 2, 3, 255], CLEAR)
        );
    }

    #[test]
    fn quarter_turns_move_pixels_exactly_and_others_fit_the_canvas() {
        // A 3 × 2 picture with its top left red: clockwise it goes to the top right.
        let red = [255, 0, 0, 255];
        let mut p = Picture::new(3, 2, WHITE);
        p.set(0, 0, red);
        let r90 = p.rotated(90);
        assert_eq!((r90.w, r90.h, r90.get(1, 0)), (2, 3, red));
        let r180 = p.rotated(180);
        assert_eq!((r180.w, r180.h, r180.get(2, 1)), (3, 2, red));
        let r270 = p.rotated(270);
        assert_eq!((r270.w, r270.h, r270.get(0, 2)), (2, 3, red));
        let around = p.rotated(90).rotated(90).rotated(90).rotated(90);
        assert_eq!(around, p);
        assert_eq!(p.rotated(360), p);

        assert_eq!(rotated_size(10, 10, 45), (15, 15));
        assert_eq!(rotated_size(10, 4, 90), (4, 10));
        let turned = Picture::new(10, 10, red).rotated(45);
        assert_eq!((turned.w, turned.h), (15, 15));
        let mirrored = p.flipped(true);
        assert_eq!((mirrored.get(2, 0), mirrored.get(0, 0)), (red, WHITE));
        assert_eq!(p.flipped(false).get(0, 1), red);
        assert_eq!(p.flipped(false).flipped(false), p);
        assert_eq!(turned.get(7, 7), red, "the middle stays");
        assert_eq!(turned.get(0, 0), CLEAR, "the new corners are transparent");
        // Along the edges: partly covered, never a dark fringe.
        assert!(
            turned
                .px
                .iter()
                .all(|c| c[3] == 0 || (c[0] == 255 && c[1] == 0))
        );
    }

    #[test]
    fn resizing_keeps_transparent_edges_clean() {
        // Red next to transparent black: the scaled edge must not turn dark.
        let mut p = Picture::new(4, 1, CLEAR);
        p.fill(Area::new(0, 0, 2, 1), [255, 0, 0, 255]);
        let big = p.resized(8, 1);
        assert!(
            big.px
                .iter()
                .filter(|c| c[3] > 0)
                .all(|c| c[0] >= 250 && c[1] == 0)
        );
    }
}
