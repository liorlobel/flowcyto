//! Gate geometry: bounding boxes, handles, dragging, contour tracing.

use super::*;


/// Iso-density contour line segments via marching squares over the density grid.
/// `hist[i][j]` is the count in bin (i,j); returns line segments in display coords.
pub(super) fn contour_segments(hist: &[Vec<u32>], n: usize, xmin: f64, xmax: f64, ymin: f64, ymax: f64, levels: &[f64]) -> Vec<[[f64; 2]; 2]> {
    let mut segs = Vec::new();
    if n < 2 || hist.len() < n { return segs; }
    let cx = |i: usize| xmin + (i as f64 + 0.5) * (xmax - xmin) / n as f64;
    let cy = |j: usize| ymin + (j as f64 + 0.5) * (ymax - ymin) / n as f64;
    let lerp = |t0: f64, t1: f64, p0: [f64; 2], p1: [f64; 2], lev: f64| -> [f64; 2] {
        let d = t1 - t0;
        let f = if d.abs() < 1e-12 { 0.5 } else { ((lev - t0) / d).clamp(0.0, 1.0) };
        [p0[0] + f * (p1[0] - p0[0]), p0[1] + f * (p1[1] - p0[1])]
    };
    for &lev in levels {
        for i in 0..n - 1 {
            for j in 0..n - 1 {
                let (va, vb, vc, vd) = (hist[i][j] as f64, hist[i + 1][j] as f64,
                                        hist[i + 1][j + 1] as f64, hist[i][j + 1] as f64);
                let mut case = 0u8;
                if va > lev { case |= 1; }
                if vb > lev { case |= 2; }
                if vc > lev { case |= 4; }
                if vd > lev { case |= 8; }
                if case == 0 || case == 15 { continue; }
                let (pa, pb, pc, pd) = ([cx(i), cy(j)], [cx(i + 1), cy(j)],
                                        [cx(i + 1), cy(j + 1)], [cx(i), cy(j + 1)]);
                let eb = lerp(va, vb, pa, pb, lev); // bottom edge
                let er = lerp(vb, vc, pb, pc, lev); // right
                let et = lerp(vc, vd, pc, pd, lev); // top
                let el = lerp(vd, va, pd, pa, lev); // left
                match case {
                    1 | 14 => segs.push([el, eb]),
                    2 | 13 => segs.push([eb, er]),
                    3 | 12 => segs.push([el, er]),
                    4 | 11 => segs.push([er, et]),
                    6 | 9  => segs.push([eb, et]),
                    7 | 8  => segs.push([el, et]),
                    5      => { segs.push([el, eb]); segs.push([er, et]); }
                    10     => { segs.push([eb, er]); segs.push([et, el]); }
                    _ => {}
                }
            }
        }
    }
    segs
}

/// Draggable handle points of a gate, in the gate's display coords.
pub(super) fn gate_handles(shape: &GateShape) -> Vec<[f64; 2]> {
    match shape {
        GateShape::Rect { x_min, x_max, y_min, y_max } =>
            vec![[*x_min, *y_min], [*x_max, *y_min], [*x_max, *y_max], [*x_min, *y_max]],
        GateShape::Ellipse { cx, cy, rx, ry, angle } => {
            // Handles live on the ellipse's own (rotated) axes:
            //   0 = +major, 1 = +minor, 2 = −major, 3 = −minor, 4 = rotation.
            let (s, c) = angle.sin_cos();
            let major = |k: f64| [cx + k * rx * c, cy + k * rx * s];
            let minor = |k: f64| [cx - k * ry * s, cy + k * ry * c];
            vec![major(1.0), minor(1.0), major(-1.0), minor(-1.0), major(1.35)]
        }
        GateShape::Polygon { vertices } => vertices.clone(),
        GateShape::Range { x_min, x_max } => vec![[*x_min, 0.0], [*x_max, 0.0]],
        GateShape::Boolean { .. } => Vec::new(),
    }
}

/// Move handle `h` of `shape` to gate-display coords (gx, gy).
pub(super) fn apply_gate_handle(shape: &mut GateShape, h: usize, gx: f64, gy: f64) {
    match shape {
        GateShape::Rect { x_min, x_max, y_min, y_max } => {
            match h { 0 => { *x_min = gx; *y_min = gy; } 1 => { *x_max = gx; *y_min = gy; }
                      2 => { *x_max = gx; *y_max = gy; } 3 => { *x_min = gx; *y_max = gy; } _ => {} }
            if x_min > x_max { std::mem::swap(x_min, x_max); }
            if y_min > y_max { std::mem::swap(y_min, y_max); }
        }
        GateShape::Ellipse { cx, cy, rx, ry, angle } => {
            // Center stays fixed; project the dragged point onto the ellipse's axes.
            let (dx, dy) = (gx - *cx, gy - *cy);
            let (s, c) = angle.sin_cos();
            match h {
                0 | 2 => { *rx = (dx * c + dy * s).abs().max(1e-9); }       // major axis
                1 | 3 => { *ry = (-dx * s + dy * c).abs().max(1e-9); }      // minor axis
                4 => { *angle = dy.atan2(dx); }                            // rotation handle
                _ => {}
            }
        }
        GateShape::Polygon { vertices } => { if h < vertices.len() { vertices[h] = [gx, gy]; } }
        GateShape::Range { x_min, x_max } => { if h == 0 { *x_min = gx; } else { *x_max = gx; } }
        GateShape::Boolean { .. } => {}
    }
}

/// Translate an entire gate by (dx, dy) in its display coordinates.
pub(super) fn translate_shape(shape: &mut GateShape, dx: f64, dy: f64) {
    match shape {
        GateShape::Rect { x_min, x_max, y_min, y_max } => {
            *x_min += dx; *x_max += dx; *y_min += dy; *y_max += dy;
        }
        GateShape::Ellipse { cx, cy, .. } => { *cx += dx; *cy += dy; }
        GateShape::Polygon { vertices } => { for v in vertices { v[0] += dx; v[1] += dy; } }
        GateShape::Range { x_min, x_max } => { *x_min += dx; *x_max += dx; }
        GateShape::Boolean { .. } => {}
    }
}

pub(super) fn rubber_band(mode: DrawMode, s: [f64; 2], c: [f64; 2]) -> Vec<[f64; 2]> {
    match mode {
        DrawMode::Ellipse => {
            let cx = (s[0] + c[0]) / 2.0; let cy = (s[1] + c[1]) / 2.0;
            let rx = (c[0] - s[0]).abs() / 2.0; let ry = (c[1] - s[1]).abs() / 2.0;
            (0..=48).map(|i| {
                let th = std::f64::consts::TAU * i as f64 / 48.0;
                [cx + rx * th.cos(), cy + ry * th.sin()]
            }).collect()
        }
        _ => vec![[s[0], s[1]], [c[0], s[1]], [c[0], c[1]], [s[0], c[1]], [s[0], s[1]]],
    }
}

pub(super) fn shape_from_drag(mode: DrawMode, s: [f64; 2], c: [f64; 2]) -> GateShape {
    match mode {
        DrawMode::Ellipse => GateShape::Ellipse {
            cx: (s[0] + c[0]) / 2.0, cy: (s[1] + c[1]) / 2.0,
            rx: (c[0] - s[0]).abs() / 2.0, ry: (c[1] - s[1]).abs() / 2.0, angle: 0.0,
        },
        _ => GateShape::Rect {
            x_min: s[0].min(c[0]), x_max: s[0].max(c[0]),
            y_min: s[1].min(c[1]), y_max: s[1].max(c[1]),
        },
    }
}

pub(super) fn fmt(v: f64) -> String {
    if !v.is_finite() { return "—".into(); }
    if v.abs() >= 1000.0 { format!("{:.0}", v) } else { format!("{:.2}", v) }
}

