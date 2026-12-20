//! Zebra view: events sorted along one channel, each selected marker drawn as
//! a horizontal colour band — co-expression "stripes" become visible along the
//! sort gradient. Exploration view like UMAP: no gate overlays (gates live in
//! channel space), and entering it disarms any draw mode.

use super::*;

impl FlowCytoApp {

    pub(super) fn zebra_view(&mut self, ui: &mut egui::Ui) {
        let (n_events, n_params) = match &self.fcs {
            Some(f) => (f.n_events, f.n_params()),
            None => { self.empty_state(ui); return; }
        };
        self.cursor_label = None; // no channel-space readout in this view

        // ── controls ─────────────────────────────────────────────────────
        let sort_col = self.zebra_sort.min(n_params - 1);
        // collect labels up front — the control closures below borrow self mutably
        let (sort_label, names, full_labels) = {
            let f = self.fcs.as_ref().unwrap();
            (
                param_full_label(f, sort_col),
                (0..n_params).map(|p| short_chan(&f.parameters[p].name)).collect::<Vec<_>>(),
                (0..n_params).map(|p| param_full_label(f, p)).collect::<Vec<_>>(),
            )
        };

        ui.horizontal(|ui| {
            self.layout_selector(ui);
            if !self.zebra_mode { return; } // just switched away → scatter panel takes over
            ui.separator();
            ui.label("Sort by:");
            egui::ComboBox::from_id_salt("zebra_sort")
                .selected_text(sort_label.clone())
                .show_ui(ui, |ui| {
                    for p in 0..n_params {
                        ui.selectable_value(&mut self.zebra_sort, p, full_labels[p].clone());
                    }
                });
            ui.separator();
            ui.label("Markers:");
        });
        ui.horizontal_wrapped(|ui| {
            for p in 0..n_params {
                let mut on = self.zebra_markers.contains(&p);
                let resp = ui.checkbox(&mut on, names[p].clone())
                    .on_hover_text(&full_labels[p]);
                if resp.changed() {
                    if on {
                        if !self.zebra_markers.contains(&p) {
                            self.zebra_markers.push(p);
                            self.zebra_markers.sort();
                        }
                    } else {
                        self.zebra_markers.retain(|&q| q != p);
                    }
                }
            }
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.lock_view, format!("{} Lock view", icon::LOCK_SIMPLE))
                .on_hover_text("Freeze pan/zoom so the view holds still");
            if !self.lock_view
                && ui.button(format!("{} Fit", icon::ARROWS_OUT))
                    .on_hover_text("Reset zoom to fit all rows").clicked()
            { self.fit_view = true; }
            ui.separator();
            ui.label("Colormap:");
            egui::ComboBox::from_id_salt("cmap").selected_text(self.colormap.label()).show_ui(ui, |ui| {
                for cm in ColorMap::ALL {
                    ui.selectable_value(&mut self.colormap, cm, cm.label());
                }
            });
            ui.separator();
            if ui.button(format!("{} Save plot…", icon::CAMERA)).clicked() { self.request_plot_png(ui.ctx()); }
        });

        // ── staleness + background rebuild ───────────────────────────────
        // Rebuild when the data generation moved (new file / re-compensate),
        // the marker set or sort channel changed, or any transform parameter
        // was edited (M1 discipline: key on `AxisTransform::key()`, not the
        // param-free short label). One job at a time; the previous build stays
        // on screen while a rebuild is in flight.
        let tf_keys = {
            let mut k = self.cur_tf(sort_col).key();
            for &m in &self.zebra_markers {
                k.push('|');
                k.push_str(&self.cur_tf(m.min(n_params - 1)).key());
            }
            k
        };
        let stale = match self.zebra.as_ref() {
            None => true,
            Some(c) => c.gen != self.data_gen || c.markers != self.zebra_markers
                || c.sort_col != sort_col || c.tf_keys != tf_keys,
        };
        if stale && self.zebra_job.is_none() && !self.zebra_markers.is_empty() {
            self.rebuild_zebra();
        }

        if self.zebra_markers.is_empty() {
            ui.label(RichText::new("Pick markers above to build the zebra plot.").small().weak());
            return;
        }
        if self.zebra.is_none() {
            // first build in flight — nothing to draw yet
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(format!(
                    "Building zebra plot · {} markers × {} events…",
                    self.zebra_markers.len(), fmt_count(n_events))).small().weak());
            });
            return;
        }

        // ── drawing data (owned copies: the plot closure must not borrow self) ──
        let (rows, extents, sort_vals, n_events_z, sort_col_z, markers_z) = {
            let c = self.zebra.as_ref().unwrap();
            (c.rows.clone(), c.extents.clone(), c.sort_vals.clone(),
             c.n_events, c.sort_col, c.markers.clone())
        };
        let n_markers = rows.len();
        let n_cols = rows.first().map_or(0, |r| r.len());
        if n_markers == 0 || n_cols == 0 { return; }

        // info line
        let (smin, smax) = sort_vals.iter().fold(
            (f64::INFINITY, f64::NEG_INFINITY), |(a, b), &v| (a.min(v), b.max(v)));
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!(
                "Zebra · {} markers × {} of {} events · sorted by {} ({} → {})",
                n_markers, fmt_count(n_cols), fmt_count(n_events_z),
                names[sort_col_z], fmt_data_tick(smin), fmt_data_tick(smax))).small().weak());
            if self.zebra_job.is_some() {
                ui.spinner();
                ui.label(RichText::new("rebuilding…").small().weak());
            } else {
                ui.label(RichText::new(
                    "Exploration view — gates live in channel space, so they are not drawn here.")
                    .small().weak());
            }
        });

        // ── texture: one ROW_PX-tall band per marker, coloured by that row's
        //    [0,1]-normalised intensity (same colour language as the scatter) ──
        let dark = self.dark_mode;
        let cmap = self.colormap;
        const ROW_PX: usize = 6;
        let mut px = vec![Color32::TRANSPARENT; n_cols * n_markers * ROW_PX];
        for (m, row) in rows.iter().enumerate() {
            let (lo, hi) = extents[m];
            let span = (hi - lo).abs().max(1e-12);
            for c in 0..n_cols {
                let v = row[c];
                let t = if v.is_finite() {
                    (((v - lo) / span).clamp(0.0, 1.0)) as f32
                } else {
                    0.0 // non-finite cell → darkest end, never a NaN colour
                };
                let col = density_color_t(t, dark, cmap);
                for r in 0..ROW_PX {
                    px[(m * ROW_PX + r) * n_cols + c] = col;
                }
            }
        }
        let img = egui::ColorImage::new([n_cols, n_markers * ROW_PX], px);
        let tex = ui.ctx().load_texture("zebra_heat", img, egui::TextureOptions::LINEAR);

        // Bounds: "Fit" reframes once; a locked view freezes to the full extent.
        let view_bounds = if self.fit_view {
            self.fit_view = false; // consume the one-shot
            Some(PlotBounds::from_min_max(
                [-0.5, -0.5], [n_cols as f64 - 0.5, n_markers as f64 - 0.5]))
        } else if self.lock_view {
            Some(PlotBounds::from_min_max(
                [-0.5, -0.5], [n_cols as f64 - 0.5, n_markers as f64 - 0.5]))
        } else { None };

        // Marker rows are drawn top-down (y = n_markers-1-m), so the axis
        // formatter reverses the index to find each row's name.
        let row_names: Vec<String> = markers_z.iter().map(|&m| names[m].clone()).collect();
        let lock = self.lock_view;
        let plot = Plot::new(format!("zebra_{}_{}_{}", n_cols, n_markers, lock))
            .legend(Legend::default())
            .allow_drag(!lock)
            .allow_zoom(!lock)
            .allow_scroll(false)
            .x_axis_label(format!("events sorted by {}", names[sort_col_z]))
            .y_grid_spacer(move |_| {
                (0..n_markers).map(|i| GridMark { value: i as f64, step_size: 1.0 }).collect::<Vec<_>>()
            })
            .y_axis_formatter(move |gm: GridMark, _| {
                let vi = gm.value.round() as i64;
                if (gm.value - vi as f64).abs() < 1e-6 && vi >= 0 && (vi as usize) < n_markers {
                    row_names[n_markers - 1 - vi as usize].clone()
                } else {
                    String::new()
                }
            });

        let plot_response = plot.show(ui, |pu| {
            if let Some(b) = view_bounds {
                pu.set_plot_bounds(b);
                pu.set_auto_bounds(egui::Vec2b::new(false, false));
            }
            pu.image(PlotImage::new("zebra", tex.id(),
                PlotPoint::new((n_cols as f64 - 1.0) / 2.0, (n_markers as f64 - 1.0) / 2.0),
                egui::Vec2::new(n_cols as f32, n_markers as f32)));
        });
        // Remember the plot's screen rect so "Save plot…" can crop to it.
        self.last_plot_rect = Some(plot_response.response.rect);
    }
}