//! The scatter view: single plot, grid of plots, density overlay, PNG export.

use super::*;

impl FlowCytoApp {

    // ── Adjustable grid of plots (up to 6×6) ──────────────────────────

    pub(super) fn grid_view(&mut self, ui: &mut egui::Ui) {
        // Clear any stuck gesture owner when not actively drawing (Esc/Cancel/tool-
        // switch don't go through a normal drag-stop, which would otherwise leave
        // `active_grid_cell` set and lock out new gestures in every cell).
        if self.draw_mode == DrawMode::Navigate { self.active_grid_cell = None; }
        ui.label(RichText::new("Each cell has its own X/Y. Pick a draw tool (left), then draw/edit gates in any cell; “gate from here” drills all cells.")
            .small().color(Color32::GRAY));

        let cols = self.grid_cols.clamp(1, 6);
        let rows = self.grid_rows.clamp(1, 6);
        let n = cols * rows;
        let n_params = self.fcs.as_ref().map(|f| f.n_params()).unwrap_or(1).max(1);
        // Grow per-cell state to fit the grid; new cells get varied default pairs.
        while self.grid_channels.len() < n {
            let k = self.grid_channels.len();
            self.grid_channels.push((0, (k + 1).min(n_params - 1)));
        }
        while self.grid_cache.len() < n { self.grid_cache.push(None); }

        // Point budget per cell: keep the whole grid's drawn points bounded so
        // large grids stay smooth (cells are small, so fewer points still read well).
        let cap = (30_000 / n).clamp(800, MAX_SCATTER);

        let avail = ui.available_size();
        let gap = 8.0;
        let cw = (avail.x / cols as f32 - gap).max(110.0);
        // Reserve room for the X-axis controls row (channel + scale) under each plot;
        // the Y-axis controls sit to the LEFT of the plot, consuming width not height.
        const FOOTER: f32 = 30.0;
        let ch = (avail.y / rows as f32 - FOOTER).max(70.0);

        // Compute the shared kept-event list at most once per frame, only if a cell
        // actually rebuilds (avoids per-frame mask recompute when everything's cached).
        let mut kept: Option<Vec<usize>> = None;
        for row in 0..rows {
            ui.horizontal(|ui| {
                for col in 0..cols {
                    let idx = row * cols + col;
                    ui.allocate_ui(egui::vec2(cw, ch + FOOTER), |ui| {
                        ui.vertical(|ui| { self.grid_cell(ui, idx, cw, ch, cap, &mut kept); });
                    });
                }
            });
        }
    }

    pub(super) fn grid_cell(&mut self, ui: &mut egui::Ui, idx: usize, cw: f32, ch: f32, cap: usize, kept: &mut Option<Vec<usize>>) {
        let n_params = self.fcs.as_ref().map(|f| f.n_params()).unwrap_or(1).max(1);
        if idx >= self.grid_channels.len() { return; }
        let (mut xi, mut yi) = self.grid_channels[idx];
        xi = xi.min(n_params - 1);
        yi = yi.min(n_params - 1);

        // channel names for the cell pickers
        let names: Vec<String> = self.fcs.as_ref().map(|f|
            (0..f.n_params()).map(|i| param_full_label(f, i)).collect()).unwrap_or_default();

        // Axis pickers now live AT the axes — Y (channel + scale) to the LEFT of the plot,
        // X (channel + scale) BELOW it — see the layout block further down. Selections land
        // in `new_*` and are written to grid_channels at the end (applied next frame).
        let mut new_xi = xi;
        let mut new_yi = yi;

        // (re)build this cell's buckets if channels/transforms/data changed
        let cur_xt = self.cur_tf(xi);
        let cur_yt = self.cur_tf(yi);
        let stale = self.grid_cache[idx].as_ref().map(|c| {
            c.xi != xi || c.yi != yi || c.gen != self.data_gen || c.pop != self.active_pop
                || c.x_label != cur_xt.key() || c.y_label != cur_yt.key()
        }).unwrap_or(true);
        if stale {
            let k = kept.get_or_insert_with(|| self.grid_kept());
            let buckets = self.compute_cell_buckets(xi, yi, k, cap);
            self.grid_cache[idx] = Some(GridCell {
                xi, yi, x_label: cur_xt.key(),
                y_label: cur_yt.key(),
                pop: self.active_pop, gen: self.data_gen, buckets,
            });
        }

        let dark = self.dark_mode;
        let cmap = self.colormap;
        let xt = cur_xt.compile();
        let yt = cur_yt.compile();
        let buckets = self.grid_cache[idx].as_ref().map(|c| c.buckets.clone()).unwrap_or_default();
        let (x_name, y_name) = (names.get(xi).cloned().unwrap_or_default(), names.get(yi).cloned().unwrap_or_default());

        // gates on this channel pair (outline + label), remapped to current transforms
        let gate_draws: Vec<(u32, String, GateShape, CompiledTransform, CompiledTransform)> =
            self.gates.iter().filter_map(|g| {
                if !self.scatter_hidden.contains(&g.id)
                    && g.x_channel.eq_ignore_ascii_case(&x_name_base(&x_name))
                    && g.y_channel.eq_ignore_ascii_case(&x_name_base(&y_name))
                {
                    Some((g.id, g.name.clone(), g.shape.clone(), g.x_transform.compile(), g.y_transform.compile()))
                } else { None }
            }).collect();
        let gate_clamp = {
            let (cxr, cyr) = scatter_display_range(&buckets);
            let mx = (cxr.1 - cxr.0).abs().max(1e-9) * 0.05;
            let my = (cyr.1 - cyr.0).abs().max(1e-9) * 0.05;
            (cxr.0 - mx, cxr.1 + mx, cyr.0 - my, cyr.1 + my)
        };

        let xt_fmt = xt.clone(); let yt_fmt = yt.clone();
        let xt_grid = xt.clone(); let yt_grid = yt.clone();
        let lin_x = matches!(cur_xt, AxisTransform::Linear);
        let lin_y = matches!(cur_yt, AxisTransform::Linear);

        // ── interaction setup (mirrors the single plot, scoped to this cell) ──
        let drawing = self.draw_mode != DrawMode::Navigate;
        let mode = self.draw_mode;
        let is_active = self.active_grid_cell == Some(idx);
        let can_start = self.active_grid_cell.is_none();
        let edit_gate: Option<(usize, GateShape, CompiledTransform, CompiledTransform)> =
            if mode == DrawMode::Edit {
                self.selected_gate.and_then(|sid| self.gates.iter().position(|g| g.id == sid))
                    .and_then(|gi| {
                        let g = &self.gates[gi];
                        if g.x_channel.eq_ignore_ascii_case(&x_name_base(&x_name))
                            && g.y_channel.eq_ignore_ascii_case(&x_name_base(&y_name)) {
                            Some((gi, g.shape.clone(), g.x_transform.compile(), g.y_transform.compile()))
                        } else { None }
                    })
            } else { None };

        let cur_ds = self.drag_start;
        let cur_dc = self.drag_current;
        let cur_poly = self.poly_vertices.clone();
        let cur_grab = self.grab_handle;
        let cur_move_last = self.gate_move_last;
        let mut next_ds = cur_ds;
        let mut next_dc = cur_dc;
        let mut next_grab = cur_grab;
        let mut next_move_last = cur_move_last;
        let mut next_active = self.active_grid_cell;
        let mut new_shape: Option<GateShape> = None;
        let mut new_quadrant: Option<[f64; 2]> = None;
        let mut poly_add: Option<[f64; 2]> = None;
        let mut poly_finish = false;
        let mut exit_draw = false;
        let mut begin_edit = false;
        let mut handle_update: Option<(usize, usize, f64, f64)> = None;
        let mut gate_translate: Option<(usize, f64, f64)> = None;
        let mut hover_disp: Option<[f64; 2]> = None;
        let mut dbl_drill: Option<[f64; 2]> = None;
        // Locked view: freeze bounds to the data extent so the cell can't auto-fit/drift.
        let lock_view = self.lock_view;
        let view_bounds = if lock_view {
            let (dxr, dyr) = scatter_display_range(&buckets);
            let mx = (dxr.1 - dxr.0).abs().max(1e-9) * 0.05;
            let my = (dyr.1 - dyr.0).abs().max(1e-9) * 0.05;
            Some(PlotBounds::from_min_max([dxr.0 - mx, dyr.0 - my], [dxr.1 + mx, dyr.1 + my]))
        } else { None };

        let gap = 8.0;
        let wy = 52.0;                               // two vertical (rotated) Y-axis dropdowns
        let plot_w = (cw - wy - gap).max(60.0);
        let scale_opts: Vec<String> = ["Linear", "Log", "Asinh", "Logicle"].iter().map(|s| s.to_string()).collect();
        let cur_y_scale = scale_opts.iter().position(|s| s.as_str() == cur_yt.short_label()).unwrap_or(0);
        let resp = ui.horizontal(|ui| {
            // Y-axis channel + scale as vertical (rotated) text along the y-axis.
            if let Some(i) = vertical_picker(ui, &format!("gyc{}", idx), ch, yi, &names) { new_yi = i; }
            if let Some(s) = vertical_picker(ui, &format!("gys{}", idx), ch, cur_y_scale, &scale_opts) {
                if yi < self.channel_tf.len() {
                    self.channel_tf[yi] = match s {
                        1 => AxisTransform::default_log(),
                        2 => AxisTransform::Asinh { cofactor: 150.0 },
                        3 => AxisTransform::default_logicle(),
                        _ => AxisTransform::Linear,
                    };
                }
            }
            Plot::new(format!("grid_{}_{}_{}_{}_{}_{}", idx, xi, yi, cur_xt.short_label(), cur_yt.short_label(), lock_view))
            .width(plot_w).height(ch).allow_scroll(false)
            .allow_drag(!drawing && !lock_view).allow_zoom(!drawing && !lock_view)
            .allow_double_click_reset(false) // double-click = drill into a gate
            .x_axis_formatter(move |gm: GridMark, _r| fmt_data_tick(xt_fmt.inverse(gm.value)))
            .y_axis_formatter(move |gm: GridMark, _r| fmt_data_tick(yt_fmt.inverse(gm.value)))
            .x_grid_spacer(move |inp| nonlinear_grid(&xt_grid, lin_x, inp))
            .y_grid_spacer(move |inp| nonlinear_grid(&yt_grid, lin_y, inp))
            .show(ui, |pu| {
                if let Some(b) = view_bounds {
                    pu.set_plot_bounds(b);
                    pu.set_auto_bounds(egui::Vec2b::new(false, false));
                }
                for (k, pts) in buckets.iter().enumerate() {
                    if pts.is_empty() { continue; }
                    pu.points(Points::new("cell", PlotPoints::new(pts.clone()))
                        .radius(1.2_f32).color(density_color(k, N_BUCKETS, dark, cmap)));
                }
                for (gid, name, shape, gxt, gyt) in &gate_draws {
                    let (outline, fill) = gate_color(*gid);
                    let pts: Vec<[f64; 2]> = shape.outline().iter().map(|p| [
                        xt.forward(gxt.inverse(p[0])).clamp(gate_clamp.0, gate_clamp.1),
                        yt.forward(gyt.inverse(p[1])).clamp(gate_clamp.2, gate_clamp.3),
                    ]).collect();
                    if pts.len() >= 2 {
                        pu.polygon(PlotPolygon::new("cell_fill", PlotPoints::new(pts))
                            .stroke(Stroke::new(1.4_f32, outline)).fill_color(fill));
                        let a = shape.label_anchor();
                        let ax = xt.forward(gxt.inverse(a[0])).clamp(gate_clamp.0, gate_clamp.1);
                        let ay = yt.forward(gyt.inverse(a[1])).clamp(gate_clamp.2, gate_clamp.3);
                        pu.text(PlotText::new("cell_lbl", PlotPoint::new(ax, ay), RichText::new(name).color(outline).size(11.0)));
                    }
                }

                hover_disp = pu.pointer_coordinate().map(|p| [p.x, p.y]);
                if !drawing && pu.response().double_clicked() {
                    dbl_drill = pu.pointer_coordinate().map(|p| [p.x, p.y]);
                }
                if drawing {
                    let ptr = pu.pointer_coordinate();
                    let bounds = pu.plot_bounds();
                    let (r_started, r_dragged, r_stopped, r_clicked, r_dbl) = {
                        let r = pu.response();
                        (r.drag_started(), r.dragged(), r.drag_stopped(), r.clicked(), r.double_clicked())
                    };
                    match mode {
                        DrawMode::Rect | DrawMode::Ellipse => {
                            if is_active {
                                if let (Some(s), Some(c)) = (cur_ds, cur_dc) {
                                    pu.line(Line::new("rubber", PlotPoints::new(rubber_band(mode, s, c)))
                                        .color(Color32::from_rgb(240, 190, 40)).width(1.5_f32));
                                }
                            }
                            if r_started && can_start { next_active = Some(idx); next_ds = ptr.map(|p| [p.x, p.y]); next_dc = next_ds; }
                            if r_dragged && is_active { if let Some(p) = ptr { next_dc = Some([p.x, p.y]); } }
                            if r_stopped && is_active {
                                let end = ptr.map(|p| [p.x, p.y]).or(next_dc);
                                if let (Some(s), Some(c)) = (next_ds, end) {
                                    let (w, h) = (bounds.width().max(1e-9), bounds.height().max(1e-9));
                                    if ((c[0]-s[0])/w).powi(2) + ((c[1]-s[1])/h).powi(2) > MIN_DRAG_SQ {
                                        new_shape = Some(shape_from_drag(mode, s, c)); exit_draw = true;
                                    }
                                }
                                next_ds = None; next_dc = None; next_active = None;
                            }
                        }
                        DrawMode::Polygon => {
                            let (w, h) = (bounds.width().max(1e-9), bounds.height().max(1e-9));
                            let near_first = |p: PlotPoint| cur_poly.first()
                                .map(|f| ((p.x - f[0])/w).powi(2) + ((p.y - f[1])/h).powi(2) < POLY_CLOSE_SQ)
                                .unwrap_or(false);
                            if is_active && !cur_poly.is_empty() {
                                let mut line = cur_poly.clone();
                                if let Some(p) = ptr { line.push([p.x, p.y]); }
                                pu.line(Line::new("cross_v", PlotPoints::new(line)).color(Color32::from_rgb(240, 190, 40)).width(1.5_f32));
                                pu.points(Points::new("poly_pts", PlotPoints::new(cur_poly.clone())).radius(3.0_f32).color(Color32::from_rgb(240, 190, 40)));
                                // Highlight the first vertex as a close target (green when the cursor is in range).
                                if cur_poly.len() >= 3 {
                                    let hot = ptr.map(near_first).unwrap_or(false);
                                    let col = if hot { Color32::from_rgb(80, 220, 120) } else { Color32::from_rgb(240, 190, 40) };
                                    pu.points(Points::new("poly_close", PlotPoints::new(vec![cur_poly[0]])).radius(if hot {7.0_f32} else {5.0_f32}).color(col));
                                }
                            }
                            // Place a vertex on click OR release (forgiving if the mouse moves while clicking).
                            if (r_clicked || r_stopped) && (is_active || (can_start && cur_poly.is_empty())) {
                                if let Some(p) = ptr {
                                    if cur_poly.len() >= 3 && near_first(p) { poly_finish = true; }
                                    else { if cur_poly.is_empty() { next_active = Some(idx); } poly_add = Some([p.x, p.y]); }
                                }
                            }
                            if r_dbl && is_active && cur_poly.len() >= 3 { poly_finish = true; }
                        }
                        DrawMode::Quadrant => {
                            if let Some(p) = ptr {
                                let (x0, x1, y0, y1) = (bounds.min()[0], bounds.max()[0], bounds.min()[1], bounds.max()[1]);
                                pu.line(Line::new("cross_v2", PlotPoints::new(vec![[p.x, y0], [p.x, y1]])).color(Color32::from_rgb(240, 190, 40)).width(1.2_f32));
                                pu.line(Line::new("cross_h2", PlotPoints::new(vec![[x0, p.y], [x1, p.y]])).color(Color32::from_rgb(240, 190, 40)).width(1.2_f32));
                            }
                            if r_clicked { if let Some(p) = ptr { new_quadrant = Some([p.x, p.y]); } }
                        }
                        DrawMode::Edit => {
                            if let Some((gi, shape, gxt, gyt)) = &edit_gate {
                                let handles: Vec<[f64; 2]> = gate_handles(shape).iter()
                                    .map(|p| [xt.forward(gxt.inverse(p[0])).clamp(gate_clamp.0, gate_clamp.1),
                                              yt.forward(gyt.inverse(p[1])).clamp(gate_clamp.2, gate_clamp.3)]).collect();
                                pu.points(Points::new("handles", PlotPoints::new(handles.clone())).radius(5.0_f32).color(Color32::from_rgb(240, 190, 40)));
                                let w = bounds.width().max(1e-9); let h = bounds.height().max(1e-9);
                                let to_gate = |p: PlotPoint| [gxt.forward(xt.inverse(p.x)), gyt.forward(yt.inverse(p.y))];
                                if r_started && can_start {
                                    if let Some(p) = ptr {
                                        let mut best: Option<(usize, f64)> = None;
                                        for (i, hp) in handles.iter().enumerate() {
                                            let d = ((p.x - hp[0]) / w).powi(2) + ((p.y - hp[1]) / h).powi(2);
                                            if d < 0.0025 && best.map(|(_, bd)| d < bd).unwrap_or(true) { best = Some((i, d)); }
                                        }
                                        next_grab = best.map(|(i, _)| i);
                                        if next_grab.is_none() {
                                            let g = to_gate(p);
                                            next_move_last = if shape.contains(g[0], g[1]) { Some(g) } else { None };
                                        } else { next_move_last = None; }
                                        if next_grab.is_some() || next_move_last.is_some() { begin_edit = true; next_active = Some(idx); }
                                    }
                                }
                                if r_dragged && is_active {
                                    if let (Some(p), Some(hg)) = (ptr, next_grab) {
                                        let g = to_gate(p); handle_update = Some((*gi, hg, g[0], g[1]));
                                    } else if let (Some(p), Some(last)) = (ptr, next_move_last) {
                                        let g = to_gate(p); gate_translate = Some((*gi, g[0] - last[0], g[1] - last[1])); next_move_last = Some(g);
                                    }
                                }
                                if r_stopped && is_active { next_grab = None; next_move_last = None; next_active = None; }
                            }
                        }
                        DrawMode::Navigate => {}
                    }
                }
            })
        }).inner;
        // X-axis pickers (channel + scale), in a row directly under the plot, by the x-axis.
        ui.horizontal(|ui| {
            ui.add_space(wy + gap);
            egui::ComboBox::from_id_salt(format!("gx{}", idx))
                .selected_text(names.get(xi).cloned().unwrap_or_default()).width((plot_w * 0.55).clamp(80.0, 200.0))
                .show_ui(ui, |ui| { for (i, nm) in names.iter().enumerate() {
                    ui.selectable_value(&mut new_xi, i, nm); } });
            self.grid_axis_scale(ui, &format!("gxt{}", idx), xi, 74.0);
        });
        self.grid_channels[idx] = (new_xi, new_yi);

        // ── apply interaction (only the active cell yields commits) ──
        self.drag_start = next_ds;
        self.drag_current = next_dc;
        self.active_grid_cell = next_active;
        if begin_edit { self.push_undo(); }
        self.grab_handle = next_grab;
        self.gate_move_last = next_move_last;
        if let Some(v) = poly_add { self.poly_vertices.push(v); }
        if poly_finish { self.finish_polygon(); }
        if let Some(shape) = new_shape { self.commit_gate_on(xi, yi, shape); self.draw_mode = DrawMode::Navigate; }
        if let Some(c) = new_quadrant { self.commit_quadrant_on(xi, yi, c[0], c[1]); self.draw_mode = DrawMode::Navigate; }
        if exit_draw { self.draw_mode = DrawMode::Navigate; }
        if let Some((gi, hh, gx, gy)) = handle_update {
            if gi < self.gates.len() { apply_gate_handle(&mut self.gates[gi].shape, hh, gx, gy); self.needs_regate = true; }
        }
        if let Some((gi, dx, dy)) = gate_translate {
            if gi < self.gates.len() { translate_shape(&mut self.gates[gi].shape, dx, dy); self.needs_regate = true; }
        }
        if let Some(p) = dbl_drill { self.drill_at(&x_name, &y_name, &xt, &yt, p); }
        if resp.response.hovered() {
            if let Some(d) = hover_disp {
                self.cursor_label = Some(format!("{} {} · {} {}",
                    short_chan(&x_name_base(&x_name)), fmt_data_tick(xt.inverse(d[0])),
                    short_chan(&x_name_base(&y_name)), fmt_data_tick(yt.inverse(d[1]))));
            }
        }
    }

    /// Inline spillover adjuster for the current X↔Y pair, with live plot update.
    /// Targets the classic "this channel under-corrects into that one" problem
    /// (e.g. MHCII → CD11b) without leaving the Plot tab.
    pub(super) fn ui_comp_preview(&mut self, ui: &mut egui::Ui, x_name: &str, y_name: &str) {
        let xb = x_name_base(x_name);
        let yb = x_name_base(y_name);
        egui::CollapsingHeader::new(format!("{} Compensation (current X↔Y)", icon::SCALES)).id_salt("comp_preview").show(ui, |ui| {
            let mat = self.active_matrix();
            let channels = match &mat { Some((c, _)) => c.clone(), None => {
                ui.label(RichText::new("No spillover matrix for this file — create one on the Spillover tab.")
                    .small().color(Color32::GRAY));
                return;
            }};
            if !self.do_compensate {
                ui.label(RichText::new("Tip: turn on “Compensate” in the toolbar to see the effect live.")
                    .small().color(Color32::from_rgb(220, 170, 60)));
            }
            let xi = channels.iter().position(|c| c.eq_ignore_ascii_case(&xb));
            let yi = channels.iter().position(|c| c.eq_ignore_ascii_case(&yb));
            let (xi, yi) = match (xi, yi) {
                (Some(a), Some(b)) if a != b => (a, b),
                _ => {
                    ui.label(RichText::new("Put two different fluorescence channels on X and Y to adjust their spillover.")
                        .small().color(Color32::GRAY));
                    return;
                }
            };
            let rows = mat.as_ref().map(|(_, r)| r.clone()).unwrap_or_default();
            let (mut sxy, mut syx) = (rows[xi][yi], rows[yi][xi]);
            let mut changed = false;
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{} → {}", short_chan(&xb), short_chan(&yb))).small());
                if ui.add(egui::DragValue::new(&mut sxy).speed(0.001).fixed_decimals(4).range(-2.0..=2.0)).changed() { changed = true; }
                ui.label(RichText::new(format!("   {} → {}", short_chan(&yb), short_chan(&xb))).small());
                if ui.add(egui::DragValue::new(&mut syx).speed(0.001).fixed_decimals(4).range(-2.0..=2.0)).changed() { changed = true; }
            });
            if changed {
                if self.spill_override.is_none() { self.start_override(); }
                if let Some(ov) = &mut self.spill_override {
                    let a = ov.channels.iter().position(|c| c.eq_ignore_ascii_case(&xb));
                    let b = ov.channels.iter().position(|c| c.eq_ignore_ascii_case(&yb));
                    if let (Some(a), Some(b)) = (a, b) { ov.rows[a][b] = sxy; ov.rows[b][a] = syx; }
                }
                if !self.do_compensate { self.do_compensate = true; }
                self.needs_reprocess = true;
            }
            if self.spill_override.is_some() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("● override active").small().color(Color32::from_rgb(230, 140, 40)));
                    if ui.small_button(format!("{} reset to embedded", icon::ARROW_COUNTER_CLOCKWISE)).clicked() {
                        self.spill_override = None; self.needs_reprocess = true;
                    }
                });
            }
        });
    }

    // ── Scatter plot ──────────────────────────────────────────────────

    /// Centered empty-state shown in the plot area before any file is loaded.
    pub(super) fn empty_state(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.30).max(20.0));
            ui.label(RichText::new(icon::CHART_SCATTER).size(58.0).color(Color32::from_rgb(38, 162, 156)));
            ui.add_space(10.0);
            ui.label(RichText::new("No data loaded").heading());
            ui.add_space(2.0);
            ui.label(RichText::new("Open an FCS file to plot and gate your samples.").color(Color32::GRAY));
            ui.add_space(16.0);
            if ui.button(RichText::new(format!("{}  Open FCS…", icon::FILE_PLUS)).size(15.0)).clicked() {
                if let Some(paths) = rfd::FileDialog::new()
                    .add_filter("FCS files", &["fcs", "FCS"]).pick_files()
                {
                    self.open_files(paths);
                }
            }
            ui.add_space(6.0);
            ui.label(RichText::new("…or drag a .fcs file onto the window").small().weak());
        });
    }

    /// Single / Grid / UMAP / Zebra layout pickers — shared by the scatter and
    /// the two embedding panels so they all offer the same four-way switch.
    /// The backing bools are kept mutually exclusive here.
    pub(super) fn layout_selector(&mut self, ui: &mut egui::Ui) {
        ui.label("Layout:");
        let single = !self.grid_mode && !self.umap_mode && !self.zebra_mode;
        if ui.selectable_label(single, "Single").clicked() {
            self.grid_mode = false; self.umap_mode = false; self.zebra_mode = false;
        }
        if ui.selectable_label(self.grid_mode, "Grid").clicked() {
            self.grid_mode = true; self.umap_mode = false; self.zebra_mode = false;
        }
        if ui.selectable_label(self.umap_mode, "UMAP").clicked() {
            self.grid_mode = false; self.umap_mode = true; self.zebra_mode = false;
            // gating gestures are meaningless in embedding space — drop any armed mode
            self.draw_mode = DrawMode::Navigate;
        }
        if ui.selectable_label(self.zebra_mode, "Zebra").clicked() {
            self.grid_mode = false; self.umap_mode = false; self.zebra_mode = true;
            // same reasoning as UMAP: no gate drawing in this view
            self.draw_mode = DrawMode::Navigate;
            // first entry: prefill the first few channels so something draws
            if self.zebra_markers.is_empty() {
                if let Some(npar) = self.fcs.as_ref().map(|f| f.n_params()) {
                    self.zebra_markers = (0..npar.min(6)).collect();
                }
            }
        }
    }

    pub(super) fn scatter_plot(&mut self, ui: &mut egui::Ui) {
        if self.fcs.is_none() {
            self.empty_state(ui);
            return;
        }
        // UMAP layout: the embedding panel owns the whole tab from here on.
        if self.umap_mode { self.umap_view(ui); return; }
        // Zebra layout: the sorted-band panel owns the whole tab.
        if self.zebra_mode { self.zebra_view(ui); return; }

        // plot controls
        ui.horizontal(|ui| {
            self.layout_selector(ui);
            if self.umap_mode { return; } // just switched → UMAP panel takes over next frame
            if self.zebra_mode { return; } // just switched → Zebra panel takes over next frame
            let was_grid = self.grid_mode;
            if self.grid_mode {
                let (c0, r0) = (self.grid_cols, self.grid_rows);
                ui.add(egui::DragValue::new(&mut self.grid_cols).range(1..=6).speed(0.05).prefix("cols "));
                ui.label("×");
                ui.add(egui::DragValue::new(&mut self.grid_rows).range(1..=6).speed(0.05).prefix("rows "));
                // Cell point-budgets change with grid size → rebuild all cells.
                if was_grid != self.grid_mode || self.grid_cols != c0 || self.grid_rows != r0 {
                    self.grid_cache.iter_mut().for_each(|c| *c = None);
                }
            }
            ui.separator();
            if !self.grid_mode {
                if ui.checkbox(&mut self.show_contours, "Contours").changed() { self.scatter = None; }
                ui.checkbox(&mut self.density_fill, "Fill")
                    .on_hover_text("Filled density heatmap instead of dots");
                ui.separator();
            }
            ui.checkbox(&mut self.lock_view, format!("{} Lock view", icon::LOCK_SIMPLE))
                .on_hover_text("Freeze pan/zoom so the plot holds still while gating (uncheck to drag-pan / pinch-zoom)");
            if !self.grid_mode && !self.lock_view
                && ui.button(format!("{} Fit", icon::ARROWS_OUT)).on_hover_text("Reset zoom to fit all data").clicked()
            {
                self.x_manual = false; self.y_manual = false; self.fit_view = true; self.scatter = None;
            }
            ui.separator();
            ui.label("Colormap:");
            egui::ComboBox::from_id_salt("cmap").selected_text(self.colormap.label()).show_ui(ui, |ui| {
                for cm in ColorMap::ALL {
                    ui.selectable_value(&mut self.colormap, cm, cm.label());
                }
            });
            // PNG export captures one plot; not meaningful for the grid overview.
            if !self.grid_mode {
                ui.separator();
                if ui.button(format!("{} Save plot…", icon::CAMERA)).clicked() { self.request_plot_png(ui.ctx()); }
            }
        });

        if self.grid_mode { self.grid_view(ui); return; }

        // Gate legend chips: every visible gate, colored, with its population size.
        // Click a chip to select the gate (numeric inspector). Labels live here
        // because egui_plot has no text backgrounds.
        if !self.gates.is_empty() {
            let order = crate::gating::gate_tree_order(&self.gates);
            let chips: Vec<(u32, String, Color32, String)> = order.iter()
                .filter(|(gid, _)| !self.scatter_hidden.contains(gid))
                .filter_map(|(gid, _)| {
                    let g = self.gates.iter().find(|g| g.id == *gid)?;
                    let (color, _) = gate_color(*gid);
                    let n = self.gate_counts.get(gid).map(|(n_in, _)| *n_in).unwrap_or(0);
                    Some((*gid, g.name.clone(), color, n.to_string()))
                })
                .collect();
            if !chips.is_empty() {
                egui::Frame::group(ui.style()).inner_margin(egui::Margin::symmetric(6, 2)).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (gid, name, color, count) in &chips {
                            let selected = self.selected_gate == Some(*gid);
                            let resp = ui.add(egui::Button::new(
                                RichText::new(format!("■ {} {}", name, count)).color(*color).small(),
                            ).selected(selected));
                            if resp.clicked() {
                                self.selected_gate = if selected { None } else { Some(*gid) };
                            }
                        }
                    });
                });
            }
        }

        let n_params = self.fcs.as_ref().map(|f| f.n_params()).unwrap_or(1).max(1);
        let xi = self.x_ch.min(n_params - 1);
        let yi = self.y_ch.min(n_params - 1);
        let cur_xt = self.cur_tf(xi);
        let cur_yt = self.cur_tf(yi);
        let xt = cur_xt.compile();
        let yt = cur_yt.compile();
        let dark = self.dark_mode;
        let cmap = self.colormap;

        let (x_name, y_name) = {
            let f = self.fcs.as_ref().unwrap();
            (param_full_label(f, xi), param_full_label(f, yi))
        };

        self.ui_comp_preview(ui, &x_name, &y_name);

        // Stale-scatter guard: rebuild if channel/transform changed without a flag.
        let stale = self.scatter.as_ref().map(|s| {
            s.x_ch != xi || s.y_ch != yi
                || s.x_label != cur_xt.key()
                || s.y_label != cur_yt.key()
                || s.pop != self.active_pop
        }).unwrap_or(true);
        // (re)build on demand — but only when no worker is already running, or
        // every frame would spawn another job while the last one is in flight.
        if stale && self.scatter_job.is_none() { self.rebuild_scatter(); }

        // Reference-overlay: rebuild if the chosen sample / channels / transforms changed.
        if self.ref_sample.is_some() {
            let ref_stale = self.ref_scatter.as_ref().map(|r| {
                Some(r.ref_idx) != self.ref_sample || r.x_ch != xi || r.y_ch != yi
                    || r.x_label != cur_xt.key() || r.y_label != cur_yt.key()
            }).unwrap_or(true);
            if ref_stale { self.rebuild_ref_scatter(); }
        } else if self.ref_scatter.is_some() {
            self.ref_scatter = None;
        }
        let ref_pts: Vec<[f64; 2]> = self.ref_scatter.as_ref().map(|r| r.points.clone()).unwrap_or_default();
        let ref_name: String = self.ref_sample.and_then(|i| self.samples.get(i)).map(|s| s.name.clone()).unwrap_or_default();

        let buckets: Vec<Vec<[f64; 2]>> = self.scatter.as_ref().map(|s| s.buckets.clone()).unwrap_or_default();
        let back_pts: Vec<[f64; 2]> = self.scatter.as_ref().map(|s| s.back_pts.clone()).unwrap_or_default();
        let contours: Vec<[[f64; 2]; 2]> = self.scatter.as_ref().map(|s| s.contours.clone()).unwrap_or_default();

        // Filled-density heatmap: build a texture from the cached density grid.
        let heat_image: Option<(egui::TextureHandle, PlotPoint, egui::Vec2)> = if self.density_fill {
            self.scatter.as_ref().and_then(|s| s.heat.as_ref()).map(|h| {
                let n = h.n;
                let mut px = vec![Color32::TRANSPARENT; n * n];
                for r in 0..n {            // image row 0 = top = highest-y bin
                    let by = n - 1 - r;
                    for c in 0..n {
                        let t = h.t[by * n + c];
                        if t > 0.0 { px[r * n + c] = density_color_t(t, dark, cmap); }
                    }
                }
                let img = egui::ColorImage::new([n, n], px);
                let tex = ui.ctx().load_texture("density_heat", img, egui::TextureOptions::LINEAR);
                let [x0, x1, y0, y1] = h.extent;
                let center = PlotPoint::new((x0 + x1) / 2.0, (y0 + y1) / 2.0);
                let size = egui::vec2((x1 - x0) as f32, (y1 - y0) as f32);
                (tex, center, size)
            })
        } else { None };

        // Gate render data for the CURRENT channel pair (any transform — remap below).
        let gate_draws: Vec<(u32, String, GateShape, CompiledTransform, CompiledTransform)> =
            self.gates.iter().filter_map(|g| {
                if !self.scatter_hidden.contains(&g.id)
                    && g.x_channel.eq_ignore_ascii_case(&x_name_base(&x_name))
                    && g.y_channel.eq_ignore_ascii_case(&x_name_base(&y_name))
                {
                    // label = name + "%parent (count)" from the gate-count cache
                    let label = match self.gate_counts.get(&g.id) {
                        Some((n_in, n_par)) => {
                            let pct = if *n_par > 0 { 100.0 * *n_in as f64 / *n_par as f64 } else { 0.0 };
                            format!("{}\n{:.1}% ({})", g.name, pct, n_in)
                        }
                        None => g.name.clone(),
                    };
                    Some((g.id, label, g.shape.clone(),
                          g.x_transform.compile(), g.y_transform.compile()))
                } else { None }
            }).collect();

        // Manual bounds in display coords.
        let manual_bounds: Option<PlotBounds> = {
            if self.x_manual || self.y_manual {
                // need both axes; fall back to auto on the unset axis via current scatter range
                let (dxr, dyr) = scatter_display_range(&buckets);
                let xlo = if self.x_manual { xt.forward(self.x_lo) } else { dxr.0 };
                let xhi = if self.x_manual { xt.forward(self.x_hi) } else { dxr.1 };
                let ylo = if self.y_manual { yt.forward(self.y_lo) } else { dyr.0 };
                let yhi = if self.y_manual { yt.forward(self.y_hi) } else { dyr.1 };
                Some(PlotBounds::from_min_max([xlo, ylo], [xhi, yhi]))
            } else { None }
        };
        // "Fit" reframes once to the data extent (one-shot); locked view freezes
        // bounds to the data extent (+margin) so the plot can't auto-fit/drift as the
        // rubber-band, gates, or cursor preview change.
        let data_extent = || {
            let (dxr, dyr) = scatter_display_range(&buckets);
            let mx = (dxr.1 - dxr.0).abs().max(1e-9) * 0.05;
            let my = (dyr.1 - dyr.0).abs().max(1e-9) * 0.05;
            PlotBounds::from_min_max([dxr.0 - mx, dyr.0 - my], [dxr.1 + mx, dyr.1 + my])
        };
        let view_bounds = if self.fit_view {
            self.fit_view = false; // consume the one-shot
            Some(data_extent())
        } else {
            manual_bounds.or_else(|| if self.lock_view { Some(data_extent()) } else { None })
        };

        // Clamp box for gate outlines so open/±∞ bounds (e.g. quadrant gates) don't
        // blow up the plot's auto-fit. Gate *membership* still uses the real bounds.
        let gate_clamp = {
            let (cxr, cyr) = scatter_display_range(&buckets);
            let mx = (cxr.1 - cxr.0).abs().max(1e-9) * 0.05;
            let my = (cyr.1 - cyr.0).abs().max(1e-9) * 0.05;
            (cxr.0 - mx, cxr.1 + mx, cyr.0 - my, cyr.1 + my)
        };

        let drawing = self.draw_mode != DrawMode::Navigate;
        let lock_view = self.lock_view;
        let mode = self.draw_mode;

        // Edit mode: the selected gate (if it's on the current axes), for handle dragging.
        let edit_gate: Option<(usize, GateShape, CompiledTransform, CompiledTransform)> =
            if mode == DrawMode::Edit {
                self.selected_gate.and_then(|sid| self.gates.iter().position(|g| g.id == sid))
                    .and_then(|idx| {
                        let g = &self.gates[idx];
                        if g.x_channel.eq_ignore_ascii_case(&x_name_base(&x_name))
                            && g.y_channel.eq_ignore_ascii_case(&x_name_base(&y_name)) {
                            Some((idx, g.shape.clone(), g.x_transform.compile(), g.y_transform.compile()))
                        } else { None }
                    })
            } else { None };

        // Interaction scratch
        let cur_ds = self.drag_start;
        let cur_dc = self.drag_current;
        let cur_poly = self.poly_vertices.clone();
        let mut next_ds = cur_ds;
        let mut next_dc = cur_dc;
        let mut new_shape: Option<GateShape> = None;
        let mut poly_add: Option<[f64; 2]> = None;
        let mut poly_finish = false;
        let mut exit_draw = false;
        let mut new_quadrant: Option<[f64; 2]> = None;
        let cur_grab = self.grab_handle;
        let mut next_grab = cur_grab;
        let mut handle_update: Option<(usize, usize, f64, f64)> = None; // (gate_idx, handle, gx, gy)
        let mut hover_disp: Option<[f64; 2]> = None; // cursor position in display coords
        let cur_move_last = self.gate_move_last;
        let mut next_move_last = cur_move_last;
        let mut gate_translate: Option<(usize, f64, f64)> = None; // (gate_idx, dx, dy) in gate-display coords
        let mut begin_edit = false; // an Edit gesture (resize/move/rotate) started this frame → snapshot undo

        // Axis formatters (data units) — clone compiled transforms into closures.
        let xt_fmt = xt.clone();
        let yt_fmt = yt.clone();
        let xt_grid = xt.clone();
        let yt_grid = yt.clone();
        let lin_x = matches!(cur_xt, AxisTransform::Linear);
        let lin_y = matches!(cur_yt, AxisTransform::Linear);

        // Manual-limit flags are part of the plot id: toggling them OFF spawns a
        // fresh plot whose auto_bounds defaults back to true (re-fits to data),
        // instead of staying frozen at the bounds we locked with set_auto_bounds(false).
        let plot = Plot::new(format!(
            "scatter_{}_{}_{}_{}_{}_{}_{}",
            xi, yi, cur_xt.short_label(), cur_yt.short_label(), self.x_manual, self.y_manual, lock_view
        ))
            .legend(Legend::default())
            .allow_drag(!drawing && !lock_view)
            .allow_zoom(!drawing && !lock_view)
            .allow_scroll(false)
            .allow_double_click_reset(false) // double-click = drill into a gate
            .x_axis_formatter(move |gm: GridMark, _r| fmt_data_tick(xt_fmt.inverse(gm.value)))
            .y_axis_formatter(move |gm: GridMark, _r| fmt_data_tick(yt_fmt.inverse(gm.value)))
            .x_grid_spacer(move |inp| nonlinear_grid(&xt_grid, lin_x, inp))
            .y_grid_spacer(move |inp| nonlinear_grid(&yt_grid, lin_y, inp));

        let mut dbl_drill: Option<[f64; 2]> = None;
        let plot_response = plot.show(ui, |pu| {
            if let Some(b) = view_bounds {
                pu.set_plot_bounds(b);
                pu.set_auto_bounds(egui::Vec2b::new(false, false));
            }
            hover_disp = pu.pointer_coordinate().map(|p| [p.x, p.y]);
            if !drawing && pu.response().double_clicked() {
                dbl_drill = pu.pointer_coordinate().map(|p| [p.x, p.y]);
            }

            // backgate: parent population events (faint blue-grey, for context)
            if !back_pts.is_empty() {
                let c = if dark { Color32::from_rgba_unmultiplied(120, 140, 175, 55) }
                        else { Color32::from_rgba_unmultiplied(90, 110, 150, 55) };
                pu.points(Points::new("backgate", PlotPoints::new(back_pts.clone())).radius(1.1_f32).color(c)
                    .name("parent (backgate)"));
            }

            // reference overlay (faded grey, behind the active sample)
            if !ref_pts.is_empty() {
                let grey = if dark { Color32::from_rgba_unmultiplied(170, 170, 170, 70) }
                           else { Color32::from_rgba_unmultiplied(110, 110, 110, 70) };
                pu.points(Points::new("reference", PlotPoints::new(ref_pts.clone())).radius(1.2_f32).color(grey)
                    .name(format!("ref: {}", ref_name)));
            }

            // density: filled heatmap, or sampled dots
            if let Some((tex, center, size)) = &heat_image {
                pu.image(PlotImage::new("overlay", tex.id(), *center, *size));
            } else {
                for (k, pts) in buckets.iter().enumerate() {
                    if pts.is_empty() { continue; }
                    pu.points(Points::new("events", PlotPoints::new(pts.clone()))
                        .radius(1.4_f32).color(density_color(k, N_BUCKETS, dark, cmap)));
                }
            }

            // iso-density contour lines (on top of the dots)
            if !contours.is_empty() {
                let cc = if dark { Color32::from_rgba_unmultiplied(235, 235, 235, 130) }
                         else { Color32::from_rgba_unmultiplied(40, 40, 40, 130) };
                for (ci, seg) in contours.iter().enumerate() {
                    pu.line(Line::new(format!("contour_{ci}"), PlotPoints::new(vec![seg[0], seg[1]])).color(cc).width(0.8_f32));
                }
            }

            // gate overlays (remap stored→data→current display)
            for (gid, name, shape, gxt, gyt) in &gate_draws {
                let (outline, fill) = gate_color(*gid);
                let pts: Vec<[f64; 2]> = shape.outline().iter()
                    .map(|p| [
                        xt.forward(gxt.inverse(p[0])).clamp(gate_clamp.0, gate_clamp.1),
                        yt.forward(gyt.inverse(p[1])).clamp(gate_clamp.2, gate_clamp.3),
                    ])
                    .collect();
                if pts.len() >= 2 {
                    pu.polygon(PlotPolygon::new(format!("gate_{gid}"), PlotPoints::new(pts.clone()))
                        .stroke(Stroke::new(1.6_f32, outline)).fill_color(fill));
                    let anchor = shape.label_anchor();
                    let ax = xt.forward(gxt.inverse(anchor[0])).clamp(gate_clamp.0, gate_clamp.1);
                    let ay = yt.forward(gyt.inverse(anchor[1])).clamp(gate_clamp.2, gate_clamp.3);
                    pu.text(PlotText::new(format!("gate_lbl_{gid}"), PlotPoint::new(ax, ay), RichText::new(name).color(outline).size(12.0)));
                }
            }

            // in-progress drawing — capture response state as owned values up
            // front so no borrow of `pu` is held across the draw (pu.line/points) calls.
            if drawing {
                let ptr = pu.pointer_coordinate();
                let bounds = pu.plot_bounds();
                let (r_started, r_dragged, r_stopped, r_clicked, r_dbl) = {
                    let resp = pu.response();
                    (resp.drag_started(), resp.dragged(), resp.drag_stopped(),
                     resp.clicked(), resp.double_clicked())
                };

                match mode {
                    DrawMode::Rect | DrawMode::Ellipse => {
                        if let (Some(s), Some(c)) = (cur_ds, cur_dc) {
                            let band = rubber_band(mode, s, c);
                            pu.line(Line::new("quad_band", PlotPoints::new(band))
                                .color(Color32::from_rgb(240, 190, 40)).width(1.5_f32));
                        }
                        if r_started { next_ds = ptr.map(|p| [p.x, p.y]); next_dc = next_ds; }
                        if r_dragged { if let Some(p) = ptr { next_dc = Some([p.x, p.y]); } }
                        if r_stopped {
                            let end = ptr.map(|p| [p.x, p.y]).or(next_dc);
                            if let (Some(s), Some(c)) = (next_ds, end) {
                                let (w, h) = (bounds.width().max(1e-9), bounds.height().max(1e-9));
                                if ((c[0]-s[0])/w).powi(2) + ((c[1]-s[1])/h).powi(2) > MIN_DRAG_SQ {
                                    new_shape = Some(shape_from_drag(mode, s, c));
                                    exit_draw = true;
                                }
                            }
                            next_ds = None; next_dc = None;
                        }
                    }
                    DrawMode::Polygon => {
                        let (w, h) = (bounds.width().max(1e-9), bounds.height().max(1e-9));
                        let near_first = |p: PlotPoint| cur_poly.first()
                            .map(|f| ((p.x - f[0])/w).powi(2) + ((p.y - f[1])/h).powi(2) < POLY_CLOSE_SQ)
                            .unwrap_or(false);
                        if !cur_poly.is_empty() {
                            let mut line: Vec<[f64; 2]> = cur_poly.clone();
                            if let Some(p) = ptr { line.push([p.x, p.y]); }
                            pu.line(Line::new("draw_line", PlotPoints::new(line))
                                .color(Color32::from_rgb(240, 190, 40)).width(1.5_f32));
                            pu.points(Points::new("draw_poly", PlotPoints::new(cur_poly.clone()))
                                .radius(3.0_f32).color(Color32::from_rgb(240, 190, 40)));
                            // Highlight the first vertex as a close target (green when the cursor is in range).
                            if cur_poly.len() >= 3 {
                                let hot = ptr.map(near_first).unwrap_or(false);
                                let col = if hot { Color32::from_rgb(80, 220, 120) } else { Color32::from_rgb(240, 190, 40) };
                                pu.points(Points::new("draw_close", PlotPoints::new(vec![cur_poly[0]]))
                                    .radius(if hot { 7.0_f32 } else { 5.0_f32 }).color(col));
                            }
                        }
                        // Place a vertex on click OR release (forgiving if the mouse moves while clicking).
                        if r_clicked || r_stopped {
                            if let Some(p) = ptr {
                                if cur_poly.len() >= 3 && near_first(p) { poly_finish = true; }
                                else { poly_add = Some([p.x, p.y]); }
                            }
                        }
                        if r_dbl && cur_poly.len() >= 3 { poly_finish = true; }
                    }
                    DrawMode::Edit => {
                        if let Some((gidx, shape, gxt, gyt)) = &edit_gate {
                            let handles: Vec<[f64; 2]> = gate_handles(shape).iter()
                                .map(|p| [xt.forward(gxt.inverse(p[0])).clamp(gate_clamp.0, gate_clamp.1),
                                          yt.forward(gyt.inverse(p[1])).clamp(gate_clamp.2, gate_clamp.3)])
                                .collect();
                            pu.points(Points::new("draw_handles", PlotPoints::new(handles.clone()))
                                .radius(5.0_f32).color(Color32::from_rgb(240, 190, 40)));
                            let w = bounds.width().max(1e-9);
                            let h = bounds.height().max(1e-9);
                            // gate-display coords of the cursor (this gate's own transforms)
                            let to_gate = |p: PlotPoint| [gxt.forward(xt.inverse(p.x)), gyt.forward(yt.inverse(p.y))];
                            if r_started {
                                if let Some(p) = ptr {
                                    let mut best: Option<(usize, f64)> = None;
                                    for (i, hp) in handles.iter().enumerate() {
                                        let d = ((p.x - hp[0]) / w).powi(2) + ((p.y - hp[1]) / h).powi(2);
                                        if d < 0.0025 && best.map(|(_, bd)| d < bd).unwrap_or(true) { best = Some((i, d)); }
                                    }
                                    next_grab = best.map(|(i, _)| i);
                                    // No handle grabbed but cursor is inside the gate → drag the whole body.
                                    if next_grab.is_none() {
                                        let g = to_gate(p);
                                        next_move_last = if shape.contains(g[0], g[1]) { Some(g) } else { None };
                                    } else {
                                        next_move_last = None;
                                    }
                                    if next_grab.is_some() || next_move_last.is_some() { begin_edit = true; }
                                }
                            }
                            if r_dragged {
                                if let (Some(p), Some(hg)) = (ptr, next_grab) {
                                    let g = to_gate(p);
                                    handle_update = Some((*gidx, hg, g[0], g[1]));
                                } else if let (Some(p), Some(last)) = (ptr, next_move_last) {
                                    let g = to_gate(p);
                                    gate_translate = Some((*gidx, g[0] - last[0], g[1] - last[1]));
                                    next_move_last = Some(g);
                                }
                            }
                            if r_stopped { next_grab = None; next_move_last = None; }
                        }
                    }
                    DrawMode::Quadrant => {
                        // crosshair preview at cursor; click sets the split point
                        if let Some(p) = ptr {
                            let (x0, x1, y0, y1) = (bounds.min()[0], bounds.max()[0], bounds.min()[1], bounds.max()[1]);
                            pu.line(Line::new("draw_cross_v", PlotPoints::new(vec![[p.x, y0], [p.x, y1]]))
                                .color(Color32::from_rgb(240, 190, 40)).width(1.2_f32));
                            pu.line(Line::new("draw_cross_h", PlotPoints::new(vec![[x0, p.y], [x1, p.y]]))
                                .color(Color32::from_rgb(240, 190, 40)).width(1.2_f32));
                        }
                        if r_clicked {
                            if let Some(p) = ptr { new_quadrant = Some([p.x, p.y]); }
                        }
                    }
                    DrawMode::Navigate => {}
                }
            }
        });

        // commit interaction
        self.drag_start = next_ds;
        self.drag_current = next_dc;
        if let Some(v) = poly_add { self.poly_vertices.push(v); }
        if poly_finish { self.finish_polygon(); }
        if let Some(shape) = new_shape { self.commit_gate(shape); }
        if let Some(c) = new_quadrant { self.commit_quadrant(c[0], c[1]); self.draw_mode = DrawMode::Navigate; }
        if exit_draw { self.draw_mode = DrawMode::Navigate; }
        if begin_edit { self.push_undo(); }
        self.grab_handle = next_grab;
        self.gate_move_last = next_move_last;
        if let Some((gidx, h, gx, gy)) = handle_update {
            if gidx < self.gates.len() {
                apply_gate_handle(&mut self.gates[gidx].shape, h, gx, gy);
                self.needs_regate = true;
                if self.active_pop.is_some() { self.scatter = None; }
            }
        }
        if let Some((gidx, dx, dy)) = gate_translate {
            if gidx < self.gates.len() {
                translate_shape(&mut self.gates[gidx].shape, dx, dy);
                self.needs_regate = true;
                if self.active_pop.is_some() { self.scatter = None; }
            }
        }
        if let Some(p) = dbl_drill { self.drill_at(&x_name, &y_name, &xt, &yt, p); }

        // Live cursor readout (display → data units), shown in the status bar.
        self.cursor_label = hover_disp.map(|d| {
            let (xb, yb) = (x_name_base(&x_name), x_name_base(&y_name));
            format!("{} {} · {} {}",
                short_chan(&xb), fmt_data_tick(xt.inverse(d[0])),
                short_chan(&yb), fmt_data_tick(yt.inverse(d[1])))
        });

        // Remember the plot's screen rect so a screenshot can be cropped to it.
        self.last_plot_rect = Some(plot_response.response.rect);
    }
}

impl FlowCytoApp {

    // ── Plot PNG export ───────────────────────────────────────────────

    /// Ask the viewport for a screenshot; once the captured frame arrives it is
    /// cropped to the last plot's rect and handed to `poll_screenshot` via
    /// `screenshot_slot` for the save dialog (see `crop_plot_png`).
    pub(super) fn request_plot_png(&mut self, ctx: &egui::Context) {
        let rect = match self.last_plot_rect {
            Some(r) => r,
            None => {
                self.status = "Open the Plot or Histogram tab first.".into();
                return;
            }
        };
        let ppp = ctx.pixels_per_point();
        let slot = self.screenshot_slot.clone();
        // The callback runs on egui's capture thread and must be `Send + 'static`,
        // so it only touches the pre-computed rect/ppp and the shared slot.
        ctx.request_screenshot(move |img: Arc<egui::ColorImage>| {
            let cropped = crop_plot_png(&img, rect, ppp);
            if let Ok(mut g) = slot.lock() { *g = cropped; }
        });
        ctx.request_repaint();
    }

    /// Pick up the cropped frame (if the capture thread finished) and save it
    /// as a PNG via the save dialog.
    pub(super) fn poll_screenshot(&mut self, ctx: &egui::Context) {
        let Some(img) = self.screenshot_slot.lock().ok().and_then(|mut g| g.take()) else { return; };
        ctx.request_repaint(); // status may change (dialog cancelled / saved / error)
        let default = self.file_path.as_ref().and_then(|p| p.file_stem())
            .map(|s| format!("{}_plot.png", s.to_string_lossy()))
            .unwrap_or_else(|| "plot.png".into());
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("PNG", &["png"]).set_file_name(default).save_file()
        {
            self.status = img.save(&path)
                .map(|_| format!("Saved plot → {}", path.display()))
                .map_err(|e| format!("PNG save error: {}", e))
                .unwrap_or_else(|e| e);
        }
    }
}

/// Crop a captured viewport image to the plot rect. The rect is in points;
/// the captured image is in physical pixels. Returns None if the crop is empty.
fn crop_plot_png(image: &egui::ColorImage, rect: egui::Rect, ppp: f32) -> Option<image::RgbaImage> {
    let [iw, ih] = image.resolution();
    let x0 = ((rect.min.x * ppp).floor() as usize).min(iw);
    let y0 = ((rect.min.y * ppp).floor() as usize).min(ih);
    let x1 = ((rect.max.x * ppp).ceil() as usize).min(iw);
    let y1 = ((rect.max.y * ppp).ceil() as usize).min(ih);
    let (cw, ch) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    if cw == 0 || ch == 0 { return None; }
    let mut buf: Vec<u8> = Vec::with_capacity(cw * ch * 4);
    for y in y0..y1 {
        for x in x0..x1 {
            let p = image.pixels()[y * iw + x];
            buf.extend_from_slice(&[p.r(), p.g(), p.b(), p.a()]);
        }
    }
    image::RgbaImage::from_raw(cw as u32, ch as u32, buf)
}

