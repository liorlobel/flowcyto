//! Plot data maths: bucketising, density histograms, scatter computation.

use super::*;


/// Tick label in data units with K/M suffixes (0, 30K, 262K, -10K, 0.5).
/// A vertical (rotated, reads bottom→top) clickable picker — used for a grid cell's
/// Y-axis channel and scale so they read like a conventional y-axis label. Draws the
/// selected option as rotated text; clicking opens a popup of `options`. Returns
/// `Some(new_index)` when a different option is chosen.
pub(super) fn vertical_picker(ui: &mut egui::Ui, id_src: &str, height: f32, selected: usize, options: &[String]) -> Option<usize> {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(22.0, height), egui::Sense::click());
    let vis = *ui.style().interact(&resp);               // combo-style hover/active visuals
    if resp.hovered() { ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand); }
    let col = vis.fg_stroke.color;
    // Dropdown-style box (fill + border), matching the horizontal ComboBoxes.
    ui.painter().rect(rect, vis.corner_radius, vis.weak_bg_fill, vis.bg_stroke, egui::StrokeKind::Middle);
    // ▾ caret (filled triangle) at the bottom, so it reads as a dropdown.
    let cx = rect.center().x;
    let cy = rect.max.y - 7.0;
    let t = 3.5;
    ui.painter().add(egui::Shape::convex_polygon(
        vec![egui::pos2(cx - t, cy - t * 0.7), egui::pos2(cx + t, cy - t * 0.7), egui::pos2(cx, cy + t * 0.7)],
        col, egui::Stroke::NONE));
    // Vertical (rotated) label, centered in the area above the caret.
    let area = egui::Rect::from_min_max(rect.min, egui::pos2(rect.max.x, rect.max.y - 14.0));
    let text = options.get(selected).cloned().unwrap_or_default();
    let galley = ui.painter().layout_no_wrap(text, egui::FontId::proportional(13.0), col);
    let sz = galley.size();
    // Center the galley in `area` after a -90° (counter-clockwise) rotation about `pos`.
    let pos = area.center() + egui::vec2(-sz.y / 2.0, sz.x / 2.0);
    ui.painter().add(egui::epaint::TextShape::new(pos, galley, col).with_angle(-std::f32::consts::FRAC_PI_2));
    let popup_id = ui.make_persistent_id(id_src);
    if resp.clicked() { egui::Popup::toggle_id(ui.ctx(), popup_id); }
    let mut chosen = None;
    egui::Popup::new(popup_id, ui.ctx().clone(), &resp, ui.layer_id())
        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
        .show(|ui| {
        ui.set_min_width(150.0);
        egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
            for (i, opt) in options.iter().enumerate() {
                if ui.selectable_label(i == selected, opt).clicked() { chosen = Some(i); }
            }
        });
    });
    chosen
}

pub(super) fn fmt_data_tick(v: f64) -> String {
    let a = v.abs();
    if a < 0.5 { return "0".into(); }
    let sign = if v < 0.0 { "-" } else { "" };
    if a >= 1e6 {
        format!("{}{:.1}M", sign, a / 1e6)
    } else if a >= 1e3 {
        format!("{}{:.0}K", sign, a / 1e3)
    } else if a >= 1.0 {
        format!("{}{:.0}", sign, a)
    } else {
        format!("{:.1}", v)
    }
}

pub(super) fn data_range(v: &[f64]) -> (f64, f64) {
    let mut lo = f64::INFINITY; let mut hi = f64::NEG_INFINITY;
    for &x in v {
        if x.is_finite() { lo = lo.min(x); hi = hi.max(x); }
    }
    if !lo.is_finite() || !hi.is_finite() { return (0.0, 1.0); }
    if lo >= hi { hi = lo + 1.0; }
    (lo, hi)
}

pub(super) fn scatter_display_range(buckets: &[Vec<[f64; 2]>]) -> ((f64, f64), (f64, f64)) {
    let mut xlo = f64::INFINITY; let mut xhi = f64::NEG_INFINITY;
    let mut ylo = f64::INFINITY; let mut yhi = f64::NEG_INFINITY;
    for b in buckets { for p in b {
        xlo = xlo.min(p[0]); xhi = xhi.max(p[0]);
        ylo = ylo.min(p[1]); yhi = yhi.max(p[1]);
    }}
    if !xlo.is_finite() { xlo = 0.0; xhi = 1.0; }
    if !ylo.is_finite() { ylo = 0.0; yhi = 1.0; }
    ((xlo, xhi), (ylo, yhi))
}

pub(super) fn bin_of(x: f64, lo: f64, hi: f64, n: usize) -> usize {
    if hi <= lo { return 0; }
    ((x - lo) / (hi - lo) * n as f64).clamp(0.0, (n - 1) as f64) as usize
}

/// Density-sample display-space points into N_BUCKETS color buckets (shared by
/// the single scatter and the grid cells). `cap` bounds the points drawn so dense
/// grids (up to 36 cells) stay responsive.
pub(super) fn bucketize(dx: &[f64], dy: &[f64], cap: usize) -> Vec<Vec<[f64; 2]>> {
    let mut buckets: Vec<Vec<[f64; 2]>> = vec![Vec::new(); N_BUCKETS];
    let nk = dx.len();
    if nk == 0 { return buckets; }
    let (xmin, xmax) = data_range(dx);
    let (ymin, ymax) = data_range(dy);
    let hist = density_hist(dx, dy, DENSITY_BINS, xmin, xmax, ymin, ymax);
    let max_d = hist.iter().flat_map(|r| r.iter()).copied().max().unwrap_or(1).max(1);
    let n_sample = cap.max(1).min(nk);
    let step = (nk / n_sample).max(1);
    for k in (0..nk).step_by(step) {
        let (x, y) = (dx[k], dy[k]);
        let bx = bin_of(x, xmin, xmax, DENSITY_BINS);
        let by = bin_of(y, ymin, ymax, DENSITY_BINS);
        let t = (hist[bx][by] as f64 / max_d as f64).sqrt();
        let b = ((t * (N_BUCKETS - 1) as f64) as usize).min(N_BUCKETS - 1);
        buckets[b].push([x, y]);
    }
    buckets
}

/// The heavy half of a scatter rebuild: transforms, density histogram, buckets,
/// contours and the heat grid. Pure over its input — runs on the scatter worker
/// thread, so it must never touch FlowCytoApp state. Mirrors the old synchronous
/// rebuild_scatter body exactly (same sampling steps, same contour levels).
pub(super) fn compute_scatter(inp: &ScatterInput) -> ScatterCache {
    let xt = inp.xt.compile();
    let yt = inp.yt.compile();

    // Display-space coords of the kept events (parallel map — order-preserving,
    // so dx/dy are bit-identical to the sequential version).
    use rayon::prelude::*;
    let dx: Vec<f64> = inp.kept.par_iter().map(|&e| xt.forward(inp.raw_x[e])).collect();
    let dy: Vec<f64> = inp.kept.par_iter().map(|&e| yt.forward(inp.raw_y[e])).collect();
    let nk = dx.len();

    let mut buckets: Vec<Vec<[f64; 2]>> = vec![Vec::new(); N_BUCKETS];
    let mut contours: Vec<[[f64; 2]; 2]> = Vec::new();
    let mut heat: Option<HeatGrid> = None;
    if nk > 0 {
        let (xmin, xmax) = data_range(&dx);
        let (ymin, ymax) = data_range(&dy);
        let hist = density_hist(&dx, &dy, DENSITY_BINS, xmin, xmax, ymin, ymax);
        let max_d = hist.iter().flat_map(|r| r.iter()).copied().max().unwrap_or(1).max(1);
        let n_sample = MAX_SCATTER.min(nk);
        let step = (nk / n_sample).max(1);
        for k in (0..nk).step_by(step) {
            let (x, y) = (dx[k], dy[k]);
            let bx = bin_of(x, xmin, xmax, DENSITY_BINS);
            let by = bin_of(y, ymin, ymax, DENSITY_BINS);
            let t = (hist[bx][by] as f64 / max_d as f64).sqrt();
            let b = ((t * (N_BUCKETS - 1) as f64) as usize).min(N_BUCKETS - 1);
            buckets[b].push([x, y]);
        }
        if inp.show_contours {
            let levels: Vec<f64> = [0.04, 0.10, 0.20, 0.35, 0.55, 0.80]
                .iter().map(|f| f * max_d as f64).collect();
            contours = contour_segments(&hist, DENSITY_BINS, xmin, xmax, ymin, ymax, &levels);
        }
        // Normalized density grid for the filled-heatmap mode.
        let mut t = vec![0.0f32; DENSITY_BINS * DENSITY_BINS];
        for bx in 0..DENSITY_BINS {
            for by in 0..DENSITY_BINS {
                let c = hist[bx][by];
                if c > 0 { t[by * DENSITY_BINS + bx] = ((c as f64 / max_d as f64).sqrt()) as f32; }
            }
        }
        heat = Some(HeatGrid { t, n: DENSITY_BINS, extent: [xmin, xmax, ymin, ymax] });
    }

    // Backgating: parent population's events (greyed) for context behind the child.
    let back_pts: Vec<[f64; 2]> = if inp.back_idx.is_empty() {
        Vec::new()
    } else {
        let step = (inp.back_idx.len() / REF_OVERLAY_MAX.min(inp.back_idx.len()).max(1)).max(1);
        inp.back_idx.iter().step_by(step)
            .map(|&e| [xt.forward(inp.raw_x[e]), yt.forward(inp.raw_y[e])])
            .collect()
    };

    ScatterCache {
        buckets, x_ch: inp.xi, y_ch: inp.yi,
        x_label: inp.xt.key(),
        y_label: inp.yt.key(),
        pop: inp.pop,
        back_pts,
        contours,
        heat,
    }
}

pub(super) fn density_hist(xs: &[f64], ys: &[f64], n: usize, xlo: f64, xhi: f64, ylo: f64, yhi: f64) -> Vec<Vec<u32>> {
    // Fold/reduce over per-thread histograms: integer counts sum exactly, so the
    // result is identical regardless of the thread split.
    use rayon::prelude::*;
    xs.par_iter().zip(ys.par_iter())
        .fold(
            || vec![vec![0u32; n]; n],
            |mut h, (&x, &y)| {
                let bx = bin_of(x, xlo, xhi, n);
                let by = bin_of(y, ylo, yhi, n);
                h[bx][by] = h[bx][by].saturating_add(1);
                h
            },
        )
        .reduce(
            || vec![vec![0u32; n]; n],
            |mut a, b| {
                for (ra, rb) in a.iter_mut().zip(b.iter()) {
                    for (ca, &cb) in ra.iter_mut().zip(rb.iter()) {
                        *ca = ca.saturating_add(cb);
                    }
                }
                a
            },
        )
}

/// Grid marks: decades for nonlinear axes (data 0, ±10^k mapped to display);
/// for linear axes, fall back to a simple uniform grid.
pub(super) fn nonlinear_grid(ct: &CompiledTransform, linear: bool, inp: egui_plot::GridInput) -> Vec<GridMark> {
    let (lo, hi) = inp.bounds;
    if linear {
        // default-ish: ~10 ticks
        let span = (hi - lo).abs().max(1e-9);
        let raw_step = span / 8.0;
        let mag = 10f64.powf(raw_step.log10().floor());
        let step = (raw_step / mag).round().max(1.0) * mag;
        let mut marks = Vec::new();
        let start = (lo / step).floor() as i64;
        let end = (hi / step).ceil() as i64;
        for k in start..=end {
            marks.push(GridMark { value: k as f64 * step, step_size: step });
        }
        return marks;
    }

    // nonlinear: place at 0 and ±10^k within data range
    let d_lo = ct.inverse(lo);
    let d_hi = ct.inverse(hi);
    let mut marks = Vec::new();
    // zero
    let z = ct.forward(0.0);
    if z >= lo && z <= hi { marks.push(GridMark { value: z, step_size: (hi - lo) / 5.0 }); }
    // Decade marks only (clean 10²/10³/10⁴ labels, the flow-cytometry convention).
    for sign in [1.0f64, -1.0] {
        for k in 0..7 {
            let data = sign * 10f64.powi(k);
            if data >= d_lo.min(d_hi) && data <= d_lo.max(d_hi) {
                let disp = ct.forward(data);
                if disp >= lo && disp <= hi {
                    marks.push(GridMark { value: disp, step_size: (hi - lo) / 5.0 });
                }
            }
        }
    }
    marks
}

