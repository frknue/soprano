// Adapted from herdr-app (Apache-2.0)
//! Box drawing, block and braille characters drawn as shapes that fit their cell
//! exactly, as Ghostty does. Font glyphs for these rarely span the whole
//! cell, so tables get gaps between rows and block art gets seams.

use gpui::{Bounds, Hsla, PathBuilder, Pixels, Window, fill, point, px, size};

/// Per direction (up, right, down, left): 0 none, 1 light, 2 heavy, 3 double.
fn lines(c: char) -> Option<[u8; 4]> {
    const LIGHT_HEAVY: [[u8; 4]; 80] = [
        [0, 1, 0, 1],
        [0, 2, 0, 2],
        [1, 0, 1, 0],
        [2, 0, 2, 0],
        [0, 1, 0, 1],
        [0, 2, 0, 2],
        [1, 0, 1, 0],
        [2, 0, 2, 0],
        [0, 1, 0, 1],
        [0, 2, 0, 2],
        [1, 0, 1, 0],
        [2, 0, 2, 0],
        [0, 1, 1, 0],
        [0, 2, 1, 0],
        [0, 1, 2, 0],
        [0, 2, 2, 0],
        [0, 0, 1, 1],
        [0, 0, 1, 2],
        [0, 0, 2, 1],
        [0, 0, 2, 2],
        [1, 1, 0, 0],
        [1, 2, 0, 0],
        [2, 1, 0, 0],
        [2, 2, 0, 0],
        [1, 0, 0, 1],
        [1, 0, 0, 2],
        [2, 0, 0, 1],
        [2, 0, 0, 2],
        [1, 1, 1, 0],
        [1, 2, 1, 0],
        [2, 1, 1, 0],
        [1, 1, 2, 0],
        [2, 1, 2, 0],
        [2, 2, 1, 0],
        [1, 2, 2, 0],
        [2, 2, 2, 0],
        [1, 0, 1, 1],
        [1, 0, 1, 2],
        [2, 0, 1, 1],
        [1, 0, 2, 1],
        [2, 0, 2, 1],
        [2, 0, 1, 2],
        [1, 0, 2, 2],
        [2, 0, 2, 2],
        [0, 1, 1, 1],
        [0, 1, 1, 2],
        [0, 2, 1, 1],
        [0, 2, 1, 2],
        [0, 1, 2, 1],
        [0, 1, 2, 2],
        [0, 2, 2, 1],
        [0, 2, 2, 2],
        [1, 1, 0, 1],
        [1, 1, 0, 2],
        [1, 2, 0, 1],
        [1, 2, 0, 2],
        [2, 1, 0, 1],
        [2, 1, 0, 2],
        [2, 2, 0, 1],
        [2, 2, 0, 2],
        [1, 1, 1, 1],
        [1, 1, 1, 2],
        [1, 2, 1, 1],
        [1, 2, 1, 2],
        [2, 1, 1, 1],
        [1, 1, 2, 1],
        [2, 1, 2, 1],
        [2, 1, 1, 2],
        [2, 2, 1, 1],
        [1, 1, 2, 2],
        [1, 2, 2, 1],
        [2, 2, 1, 2],
        [1, 2, 2, 2],
        [2, 1, 2, 2],
        [2, 2, 2, 1],
        [2, 2, 2, 2],
        [0, 1, 0, 1],
        [0, 2, 0, 2],
        [1, 0, 1, 0],
        [2, 0, 2, 0],
    ];
    const DOUBLE: [[u8; 4]; 33] = [
        [0, 3, 0, 3],
        [3, 0, 3, 0],
        [0, 3, 1, 0],
        [0, 1, 3, 0],
        [0, 3, 3, 0],
        [0, 0, 1, 3],
        [0, 0, 3, 1],
        [0, 0, 3, 3],
        [1, 3, 0, 0],
        [3, 1, 0, 0],
        [3, 3, 0, 0],
        [1, 0, 0, 3],
        [3, 0, 0, 1],
        [3, 0, 0, 3],
        [1, 3, 1, 0],
        [3, 1, 3, 0],
        [3, 3, 3, 0],
        [1, 0, 1, 3],
        [3, 0, 3, 1],
        [3, 0, 3, 3],
        [0, 3, 1, 3],
        [0, 1, 3, 1],
        [0, 3, 3, 3],
        [1, 3, 0, 3],
        [3, 1, 0, 1],
        [3, 3, 0, 3],
        [1, 3, 1, 3],
        [3, 1, 3, 1],
        [3, 3, 3, 3],
        [0, 1, 1, 0],
        [0, 0, 1, 1],
        [1, 0, 0, 1],
        [1, 1, 0, 0],
    ];
    const SINGLES: [[u8; 4]; 12] = [
        [0, 0, 0, 1],
        [1, 0, 0, 0],
        [0, 1, 0, 0],
        [0, 0, 1, 0],
        [0, 0, 0, 2],
        [2, 0, 0, 0],
        [0, 2, 0, 0],
        [0, 0, 2, 0],
        [0, 2, 0, 1],
        [1, 0, 2, 0],
        [0, 1, 0, 2],
        [2, 0, 1, 0],
    ];
    let code = c as u32;
    match code {
        0x2500..=0x254F => Some(LIGHT_HEAVY[(code - 0x2500) as usize]),
        0x2550..=0x2570 => Some(DOUBLE[(code - 0x2550) as usize]),
        0x2574..=0x257F => Some(SINGLES[(code - 0x2574) as usize]),
        _ => None,
    }
}

/// Rounded corners (╭╮╯╰): which way their two arms leave the center,
/// (right or left, down or up). Drawn as arcs, as Ghostty does.
fn arc(c: char) -> Option<(f32, f32)> {
    match c {
        '╭' => Some((1.0, 1.0)),
        '╮' => Some((-1.0, 1.0)),
        '╯' => Some((-1.0, -1.0)),
        '╰' => Some((1.0, -1.0)),
        _ => None,
    }
}

/// Dashed lines: (dashes per cell, heavy, horizontal), as Ghostty draws them.
fn dashes(c: char) -> Option<(u8, bool, bool)> {
    Some(match c {
        '┄' => (3, false, true),
        '┅' => (3, true, true),
        '┆' => (3, false, false),
        '┇' => (3, true, false),
        '┈' => (4, false, true),
        '┉' => (4, true, true),
        '┊' => (4, false, false),
        '┋' => (4, true, false),
        '╌' => (2, false, true),
        '╍' => (2, true, true),
        '╎' => (2, false, false),
        '╏' => (2, true, false),
        _ => return None,
    })
}

/// Rectangles in cell fractions (x0, y0, x1, y1), count, and an alpha, for block elements.
fn blocks(c: char) -> Option<([[f32; 4]; 4], usize, f32)> {
    let e = 1.0 / 8.0;
    let r = |x0: f32, y0: f32, x1: f32, y1: f32| [x0, y0, x1, y1];
    let one = |rect: [f32; 4], alpha: f32| ([rect, [0.0; 4], [0.0; 4], [0.0; 4]], 1, alpha);
    let quads = |ul: bool, ur: bool, ll: bool, lr: bool| {
        let mut rects = [[0.0f32; 4]; 4];
        let mut len = 0;
        if ul {
            rects[len] = r(0.0, 0.0, 0.5, 0.5);
            len += 1;
        }
        if ur {
            rects[len] = r(0.5, 0.0, 1.0, 0.5);
            len += 1;
        }
        if ll {
            rects[len] = r(0.0, 0.5, 0.5, 1.0);
            len += 1;
        }
        if lr {
            rects[len] = r(0.5, 0.5, 1.0, 1.0);
            len += 1;
        }
        (rects, len, 1.0)
    };
    Some(match c {
        '▀' => one(r(0.0, 0.0, 1.0, 0.5), 1.0),
        '▁'..='█' => {
            let n = (c as u32 - '▁' as u32 + 1) as f32;
            one(r(0.0, 1.0 - n * e, 1.0, 1.0), 1.0)
        }
        '▉'..='▏' => {
            let n = (8 - (c as u32 - '▉' as u32 + 1)) as f32;
            one(r(0.0, 0.0, n * e, 1.0), 1.0)
        }
        '▐' => one(r(0.5, 0.0, 1.0, 1.0), 1.0),
        '░' => one(r(0.0, 0.0, 1.0, 1.0), 0.25),
        '▒' => one(r(0.0, 0.0, 1.0, 1.0), 0.5),
        '▓' => one(r(0.0, 0.0, 1.0, 1.0), 0.75),
        '▔' => one(r(0.0, 0.0, 1.0, e), 1.0),
        '▕' => one(r(1.0 - e, 0.0, 1.0, 1.0), 1.0),
        '▖' => quads(false, false, true, false),
        '▗' => quads(false, false, false, true),
        '▘' => quads(true, false, false, false),
        '▙' => quads(true, false, true, true),
        '▚' => quads(true, false, false, true),
        '▛' => quads(true, true, true, false),
        '▜' => quads(true, true, false, true),
        '▝' => quads(false, true, false, false),
        '▞' => quads(false, true, true, false),
        '▟' => quads(false, true, true, true),
        _ => return None,
    })
}

/// Ghostty's dot sizing, with vertical spacing even across adjacent cells.
/// Bit order is 1,2,3,7 down the left, 4,5,6,8 down the right.
fn braille(c: char, width: i32, height: i32) -> Option<([[i32; 4]; 8], usize)> {
    if !('\u{2800}'..='\u{28FF}').contains(&c) {
        return None;
    }
    let mut dot = (width / 4).min(height / 8);
    let (mut xs, ys) = (width / 4, height / 8);
    let (mut xm, ym) = (xs / 2, ys / 2);
    let mut xr = width - 2 * xm - xs - 2 * dot;
    let mut yr = height - 2 * ym - 3 * ys - 4 * dot;
    if xr >= 2 && yr >= 4 && dot == 0 {
        dot += 1;
        xr -= 2;
        yr -= 4;
    }
    if xr >= 2 && xm == 0 {
        xm = 1;
        xr -= 2;
    }
    if yr >= 2 && ym == 0 {
        yr -= 2;
    }
    if xr >= 1 {
        xs += 1;
        xr -= 1;
    }
    if yr >= 3 {
        yr -= 3;
    }
    if xr >= 2 {
        xm += 1;
        xr -= 2;
    }
    if yr >= 2 {
        yr -= 2;
    }
    if xr >= 2 && yr >= 4 {
        dot += 1;
    }
    let mut rects = [[0i32; 4]; 8];
    let mut len = 0;
    for (bit, col, row) in
        [(0, 0, 0), (1, 0, 1), (2, 0, 2), (3, 1, 0), (4, 1, 1), (5, 1, 2), (6, 0, 3), (7, 1, 3)]
    {
        if (c as u32) & (1 << bit) != 0 {
            let x = xm + col * (dot + xs);
            let y = ((2 * row + 1) * height - 4 * dot + 4) / 8;
            rects[len] = [x, y, x + dot, y + dot];
            len += 1;
        }
    }
    Some((rects, len))
}

/// ⏺ (Claude Code marks every step with it): few terminal fonts have it, and
/// the fallback may draw nothing.
const RECORD: char = '\u{23FA}';

pub fn is_sprite_char(c: char) -> bool {
    matches!(
        c as u32,
        0x2500..=0x2570
            | 0x2574..=0x257F
            | 0x2580..=0x259F
            | 0x2800..=0x28FF
            | 0xE0B0..=0xE0BF
            | 0x23FA
    )
}

#[cfg(test)]
pub fn is_sprite(text: &str) -> bool {
    let mut chars = text.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if is_sprite_char(c))
}

/// Paints `c` (one sprite character) into `cell`, snapped to device pixels.
pub fn paint(c: char, cell: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let scale = window.scale_factor();
    let snap = |v: f32| (v * scale).round() / scale;
    let (x, y, w, h) = (
        f32::from(cell.origin.x),
        f32::from(cell.origin.y),
        f32::from(cell.size.width),
        f32::from(cell.size.height),
    );
    let mut rect = |x0: f32, y0: f32, x1: f32, y1: f32, color: Hsla| {
        let (x0, y0, x1, y1) = (snap(x0), snap(y0), snap(x1), snap(y1));
        if x1 > x0 && y1 > y0 {
            window
                .paint_quad(fill(Bounds::new(point(px(x0), px(y0)), size(px(x1 - x0), px(y1 - y0))), color));
        }
    };

    let (dx, dy) = ((x * scale).round(), (y * scale).round());
    let (dw, dh) = (((x + w) * scale).round() - dx, ((y + h) * scale).round() - dy);
    if let Some((dots, len)) = braille(c, dw as i32, dh as i32) {
        for &[x0, y0, x1, y1] in &dots[..len] {
            rect(
                (dx + x0 as f32) / scale,
                (dy + y0 as f32) / scale,
                (dx + x1 as f32) / scale,
                (dy + y1 as f32) / scale,
                color,
            );
        }
        return;
    }
    if c == RECORD {
        let d = snap((w * 0.62).min(h * 0.5));
        let (x0, y0) = (snap(x + (w - d) / 2.0), snap(y + (h - d) / 2.0));
        window.paint_quad(
            fill(Bounds::new(point(px(x0), px(y0)), size(px(d), px(d))), color).corner_radii(px(d / 2.0)),
        );
        return;
    }
    if ('\u{E0B0}'..='\u{E0BF}').contains(&c) {
        let line = (w / 8.0).round().max(1.0 / scale);
        powerline(c, (x, y, w, h), line, color, window);
        return;
    }
    if let Some((rects, len, alpha)) = blocks(c) {
        let mut color = color;
        color.a *= alpha;
        for &[x0, y0, x1, y1] in &rects[..len] {
            rect(x + x0 * w, y + y0 * h, x + x1 * w, y + y1 * h, color);
        }
        return;
    }
    let light = (w / 8.0).round().max(1.0 / scale);
    let (cx, cy) = (snap(x + w / 2.0), snap(y + h / 2.0));
    if let Some((sx, sy)) = arc(c) {
        // Like Ghostty, center the stroke between its pixel-aligned edges.
        // The solid arms snap both edges, not the path center.
        let (x0, x1) = (snap(cx - light / 2.0), snap(cx + light / 2.0));
        let (y0, y1) = (snap(cy - light / 2.0), snap(cy + light / 2.0));
        let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
        let ex = snap(if sx > 0.0 { x + w } else { x });
        let ey = snap(if sy > 0.0 { y + h } else { y });
        // Keep the turn inside the snapped cell, without doubling back.
        let (r, k) = ((ex - cx).abs().min((ey - cy).abs()), 0.25);
        let mut path = PathBuilder::stroke(px(x1 - x0));
        path.move_to(point(px(cx), px(ey)));
        path.line_to(point(px(cx), px(cy + sy * r)));
        path.cubic_bezier_to(
            point(px(cx + sx * r), px(cy)),
            point(px(cx), px(cy + sy * k * r)),
            point(px(cx + sx * k * r), px(cy)),
        );
        path.line_to(point(px(ex), px(cy)));
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
        return;
    }
    if let Some((n, heavy, horizontal)) = dashes(c) {
        // Gaps are at most half the cell. A horizontal line keeps half a gap
        // at each end and a vertical one its gap below, so neighbors tile evenly.
        let t = if heavy { light * 2.0 } else { light };
        let (len, from) = if horizontal { (w, x) } else { (h, y) };
        let gap = (len / (2.0 * n as f32)).min(light.max(4.0 / scale));
        let dash = (len - gap * n as f32) / n as f32;
        let mut at = from + if horizontal { gap / 2.0 } else { 0.0 };
        for _ in 0..n {
            if horizontal {
                rect(at, cy - t / 2.0, at + dash, cy + t / 2.0, color);
            } else {
                rect(cx - t / 2.0, at, cx + t / 2.0, at + dash, color);
            }
            at += dash + gap;
        }
        return;
    }
    let Some(dirs) = lines(c) else { return };
    let thick = |k: u8| if k == 2 { light * 2.0 } else { light };
    // Where a line along an arm starts, measured from the center toward the
    // arm: `before` and `after` are the crossing arms on this line's side and
    // the other side. Negative reaches past the center so joins close.
    let cover = |k: u8| if k == 3 { light * 1.5 } else { thick(k) / 2.0 };
    let start = |before: u8, after: u8, double: bool| -> f32 {
        match (before, after) {
            // A double line stops at a double crossing on its side (inner corner).
            (3, _) if double => light / 2.0,
            (0, 0) => 0.0,
            (0, k) | (k, _) => -cover(k),
        }
    };
    // Arms: (direction, sign along the axis, horizontal?).
    for (i, sign, horizontal) in [(0usize, -1.0f32, false), (1, 1.0, true), (2, 1.0, false), (3, -1.0, true)]
    {
        let k = dirs[i];
        if k == 0 {
            continue;
        }
        // The crossing arms on each side of this arm (up/down for a horizontal arm).
        let (side_a, side_b) = if horizontal { (dirs[0], dirs[2]) } else { (dirs[3], dirs[1]) };
        let (arms, arm_count) = if k == 3 {
            ([(-light, light, side_a, side_b), (light, light, side_b, side_a)], 2)
        } else {
            let (a, b) = if side_a >= side_b { (side_a, side_b) } else { (side_b, side_a) };
            ([(0.0, thick(k), a, b), (0.0, 0.0, 0, 0)], 1)
        };
        for &(off, t, before, after) in &arms[..arm_count] {
            let near = start(before, after, k == 3);
            let (c, edge) = if horizontal {
                (cx, if sign > 0.0 { x + w } else { x })
            } else {
                (cy, if sign > 0.0 { y + h } else { y })
            };
            let from = c + sign * near;
            let (a0, a1) = if sign > 0.0 { (from, edge) } else { (edge, from) };
            if horizontal {
                rect(a0, cy + off - t / 2.0, a1, cy + off + t / 2.0, color);
            } else {
                rect(cx + off - t / 2.0, a0, cx + off + t / 2.0, a1, color);
            }
        }
    }
}

/// Nerd Font powerline separators (U+E0B0..E0BF): arrows, half circles and
/// slants, drawn to fill the cell exactly as Ghostty does. Fonts that have
/// them rarely match the cell, and fonts that don't fall back to whatever
/// font has those codes (on Linux, sometimes digits).
fn powerline(c: char, (x, y, w, h): (f32, f32, f32, f32), line: f32, color: Hsla, window: &mut Window) {
    let solid = (c as u32).is_multiple_of(2);
    // A solid shape reaches a device pixel past its cell's sides, so its flat
    // edge meets the neighbor's color without an anti-aliased seam.
    let ext = if solid { 1.0 / window.scale_factor() } else { 0.0 };
    let p = |px_: f32, py_: f32| point(px(x + px_ * w + (px_ - 0.5) * 2.0 * ext), px(y + py_ * h));
    let mut path = if solid { PathBuilder::fill() } else { PathBuilder::stroke(px(line)) };
    // Half an ellipse filling the cell: four quarter arcs as cubics.
    const K: f32 = 0.552_284_8;
    match c {
        '\u{E0B0}' | '\u{E0B1}' => path.add_polygon(&[p(0.0, 0.0), p(1.0, 0.5), p(0.0, 1.0)], solid),
        '\u{E0B2}' | '\u{E0B3}' => path.add_polygon(&[p(1.0, 0.0), p(0.0, 0.5), p(1.0, 1.0)], solid),
        '\u{E0B4}' | '\u{E0B5}' => {
            path.move_to(p(0.0, 0.0));
            path.cubic_bezier_to(p(1.0, 0.5), p(K, 0.0), p(1.0, 0.5 - K / 2.0));
            path.cubic_bezier_to(p(0.0, 1.0), p(1.0, 0.5 + K / 2.0), p(K, 1.0));
            if solid {
                path.close();
            }
        }
        '\u{E0B6}' | '\u{E0B7}' => {
            path.move_to(p(1.0, 0.0));
            path.cubic_bezier_to(p(0.0, 0.5), p(1.0 - K, 0.0), p(0.0, 0.5 - K / 2.0));
            path.cubic_bezier_to(p(1.0, 1.0), p(0.0, 0.5 + K / 2.0), p(1.0 - K, 1.0));
            if solid {
                path.close();
            }
        }
        '\u{E0B8}' => path.add_polygon(&[p(0.0, 0.0), p(1.0, 1.0), p(0.0, 1.0)], true),
        '\u{E0BA}' => path.add_polygon(&[p(1.0, 0.0), p(1.0, 1.0), p(0.0, 1.0)], true),
        '\u{E0BC}' => path.add_polygon(&[p(0.0, 0.0), p(1.0, 0.0), p(0.0, 1.0)], true),
        '\u{E0BE}' => path.add_polygon(&[p(0.0, 0.0), p(1.0, 0.0), p(1.0, 1.0)], true),
        '\u{E0B9}' | '\u{E0BF}' => path.add_polygon(&[p(0.0, 0.0), p(1.0, 1.0)], false),
        _ => path.add_polygon(&[p(0.0, 1.0), p(1.0, 0.0)], false), // E0BB, E0BD
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn braille_patterns_use_all_eight_bits_and_stay_in_the_cell() {
        assert!(!is_sprite("\u{27FF}") && !is_sprite("\u{2900}"));
        assert!(!is_sprite("⠁⠂") && !is_sprite("⠁\u{FE0F}"));
        assert_eq!(braille('A', 8, 22), None);
        let positions = [(1, 2), (1, 7), (1, 13), (5, 2), (5, 7), (5, 13), (1, 18), (5, 18)];
        for pattern in 0u32..256 {
            let c = char::from_u32(0x2800 + pattern).unwrap();
            assert!(is_sprite(&c.to_string()));
            let expected: Vec<_> = positions
                .iter()
                .enumerate()
                .filter(|(bit, _)| pattern & (1 << bit) != 0)
                .map(|(_, &(x, y))| [x, y, x + 2, y + 2])
                .collect();
            let (dots, len) = braille(c, 8, 22).unwrap();
            assert_eq!(&dots[..len], expected.as_slice());
        }
        for w in 0..80 {
            for h in 0..160 {
                let (dots, len) = braille('⣿', w, h).unwrap();
                for &[x0, y0, x1, y1] in &dots[..len] {
                    assert!(0 <= x0 && x0 <= x1 && x1 <= w);
                    assert!(0 <= y0 && y0 <= y1 && y1 <= h);
                    assert_eq!(x1 - x0, y1 - y0);
                }
                let (dots, len) = braille('⡇', w, h).unwrap();
                assert_eq!(len, 4);
                let gaps = [
                    dots[1][1] - dots[0][1],
                    dots[2][1] - dots[1][1],
                    dots[3][1] - dots[2][1],
                    h + dots[0][1] - dots[3][1],
                ];
                assert!(gaps.iter().max().unwrap() - gaps.iter().min().unwrap() <= 1, "{w}x{h}: {gaps:?}");
            }
        }
    }

    #[test]
    fn is_sprite_char_matches_all_drawing_tables() {
        for cp in 0x2300u32..=0x2950 {
            if let Some(c) = char::from_u32(cp) {
                let expected = lines(c).is_some()
                    || blocks(c).is_some()
                    || ('\u{2800}'..='\u{28FF}').contains(&c)
                    || c == RECORD;
                assert_eq!(is_sprite_char(c), expected, "U+{cp:04X}");
            }
        }
        for cp in 0xE0A0u32..=0xE0CF {
            if let Some(c) = char::from_u32(cp) {
                assert_eq!(is_sprite_char(c), ('\u{E0B0}'..='\u{E0BF}').contains(&c), "U+{cp:04X}");
            }
        }
        assert!(!is_sprite_char('A'));
        assert!(!is_sprite_char('╱'));
    }

    #[test]
    fn tables_cover_their_ranges() {
        assert_eq!(lines('─'), Some([0, 1, 0, 1]));
        assert_eq!(lines('┼'), Some([1, 1, 1, 1]));
        assert_eq!(lines('╋'), Some([2, 2, 2, 2]));
        assert_eq!(lines('┌'), Some([0, 1, 1, 0]));
        assert_eq!(lines('┘'), Some([1, 0, 0, 1]));
        assert_eq!(lines('╏'), Some([2, 0, 2, 0]));
        assert_eq!(lines('╔'), Some([0, 3, 3, 0]));
        assert_eq!(lines('╬'), Some([3, 3, 3, 3]));
        assert_eq!(lines('╭'), Some([0, 1, 1, 0]));
        assert_eq!(lines('╰'), Some([1, 1, 0, 0]));
        assert_eq!(lines('╱'), None);
        assert_eq!(lines('╿'), Some([2, 0, 1, 0]));
        for c in ('\u{2500}'..='\u{2570}').chain('\u{2574}'..='\u{257F}') {
            assert!(lines(c).is_some(), "{c} has no entry");
        }
        for c in '\u{2580}'..='\u{259F}' {
            assert!(blocks(c).is_some(), "{c} has no entry");
        }
    }

    #[test]
    fn rounded_corners_and_dashes_have_their_own_shapes() {
        for c in ['╭', '╮', '╯', '╰'] {
            assert!(arc(c).is_some() && is_sprite(&c.to_string()), "{c}");
        }
        for c in ['┄', '┅', '┆', '┇', '┈', '┉', '┊', '┋', '╌', '╍', '╎', '╏'] {
            assert!(dashes(c).is_some() && is_sprite(&c.to_string()), "{c}");
        }
        assert_eq!(arc('┌'), None);
        assert_eq!(dashes('─'), None);
    }
}
