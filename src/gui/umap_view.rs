//! UMAP view: a 2-D embedding of all channels, drawn with the same density
//! colour language as the scatter (dots in `N_BUCKETS` density buckets, or the
//! filled heatmap under "Fill"). Exploration only — gates live in channel
//! space, so no gate overlays or gating gestures are offered here.

use super::*;

impl FlowCytoApp {

    pub(super) fn umap_view(&mut self, ui: &mut egui::Ui) {
        let (n_events, n_params) = match &self.fcs {
            Some(f) => (f.n_events, f.n_params()),
            None => { self.empty_state(ui); return; }
        };
        self.cursor_label = None; // no channel-space readout in embedding space

        // ── controls ─────────────────────────────────────────────────────
        ui.horizontal(|ui| {
            self.layout_selector(ui);
            ui.separator();
            ui.label("Points:");
            for (n, label) in [(2_000usize, "2k"), (5_000, "5k"), (10_000, "10k")] {
                if ui.selectable_label(self.umap_max_points == n, label)
                    .on_hover_text("Events fed to the embedding (evenly sampled)").clicked()
                { self.umap_max_points = n; }
            }
            ui.separator();
            ui.label("Neighbors:");
            egui::ComboBox::from_id_salt("umap_k")
                .selected_text(self.umap_neighbors.to_string())
                .show_ui(ui, |ui| {
                    for k in [5usize, 10, 15, 30] {
                        ui.selectable_value(&mut self.umap_neighbors, k, k.to_string());
                    }
                });
            ui.separator();
            if ui.button(format!("{} Recompute", icon::ARROW_CLOCKWISE))
                .on_hover_text("Rebuild the embedding from the current data").clicked()
            { self.umap = None; }
            ui.separator();
            ui.checkbox(&mut self.density_fill, "Fill")
                .on_hover_text("Filled density heatmap instead of dots");
            ui.checkbox(&mut self.lock_view, format!("{} Lock view", icon::LOCK_SIMPLE))
                .on_hover_text("Freeze pan/zoom so the view holds still");
            if !self.lock_view
                && ui.button(format!("{} Fit", icon::ARROWS_OUT))
                    .on_hover_text("Reset zoom to fit all points").clicked()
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
        // Rebuild when the data generation moved (new file / re-compensate) or
        // any embedding setting changed. One job at a time; the previous
        // embedding stays on screen while a recompute is in flight.
        let stale = self.umap.as_ref().map(|u| {
            u.gen != self.data_gen || u.max_points != self.umap_max_points
                || u.neighbors != self.umap_neighbors || u.n_params != n_params
        }).unwrap_or(true);
        if stale && self.umap_job.is_none() { self.rebuild_umap(); }

        if self.umap.is_none() {
            // first compute in flight — nothing to draw yet
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(format!(
                    "Computing UMAP embedding of {} events ({} parameters)…",
                    fmt_count(self.umap_max_points.min(n_events)), n_params)).small().weak());
            });
            return;
        }

        // ── info line ────────────────────────────────────────────────────
        let (n_pts, n_ev, n_par, ms, recomputing) = {
            let c = self.umap.as_ref().unwrap();
            (c.points.len(), c.n_events, c.n_params, c.ms, self.umap_job.is_some())
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!(
                "UMAP · {} of {} events · {} parameters · {:.1}s",
                fmt_count(n_pts), fmt_count(n_ev), n_par, ms as f64 / 1000.0)).small().weak());
            if recomputing {
                ui.spinner();
                ui.label(RichText::new("recomputing…").small().weak());
            } else {
                ui.label(RichText::new(
                    "Exploration view — gates live in channel space, so they are not drawn here.")
                    .small().weak());
            }
        });

        // ── drawing data (cloned out: the plot closure must not borrow self) ──
        let pts: Vec<[f64; 2]> = self.umap.as_ref().map(|c| c.points.clone()).unwrap_or_default();
        if pts.len() < 2 { return; }
        let (ex, ey): (Vec<f64>, Vec<f64>) = pts.iter().map(|p| (p[0], p[1])).unzip();
        let (xmin, xmax) = data_range(&ex);
        let (ymin, ymax) = data_range(&ey);
        let dark = self.dark_mode;
        let cmap = self.colormap;

        let buckets: Vec<Vec<[f64; 2]>> =
            if self.density_fill { Vec::new() } else { bucketize(&ex, &ey, MAX_SCATTER) };

        // Filled heatmap: same sqrt-scaled density grid → texture recipe as the scatter.
        let heat_image = if self.density_fill {
            let hist = density_hist(&ex, &ey, DENSITY_BINS, xmin, xmax, ymin, ymax);
            let max_d = hist.iter().flat_map(|r| r.iter()).copied().max().unwrap_or(1).max(1);
            let n = DENSITY_BINS;
            let mut px = vec![Color32::TRANSPARENT; n * n];
            for r in 0..n {            // image row 0 = top = highest-y bin
                let by = n - 1 - r;
                for c in 0..n {
                    let cnt = hist[by][c];
                    if cnt > 0 {
                        let t = ((cnt as f64 / max_d as f64).sqrt()) as f32;
                        px[r * n + c] = density_color_t(t, dark, cmap);
                    }
                }
            }
            let img = egui::ColorImage::new([n, n], px);
            let tex = ui.ctx().load_texture("umap_heat", img, egui::TextureOptions::LINEAR);
            Some((tex, PlotPoint::new((xmin + xmax) / 2.0, (ymin + ymax) / 2.0),
                  egui::vec2((xmax - xmin) as f32, (ymax - ymin) as f32)))
        } else { None };

        // Bounds: "Fit" reframes once; a locked view freezes to the data extent.
        let data_extent = || {
            let mx = (xmax - xmin).abs().max(1e-9) * 0.05;
            let my = (ymax - ymin).abs().max(1e-9) * 0.05;
            PlotBounds::from_min_max([xmin - mx, ymin - my], [xmax + mx, ymax + my])
        };
        let view_bounds = if self.fit_view {
            self.fit_view = false; // consume the one-shot
            Some(data_extent())
        } else if self.lock_view {
            Some(data_extent())
        } else { None };

        let lock = self.lock_view;
        let plot = Plot::new(format!(
            "umap_{}_{}_{}_{}", self.umap_max_points, self.umap_neighbors, n_par, lock
        ))
            .legend(Legend::default())
            .allow_drag(!lock)
            .allow_zoom(!lock)
            .allow_scroll(false)
            .x_axis_label("UMAP 1")
            .y_axis_label("UMAP 2")
            .x_axis_formatter(|gm: GridMark, _| format!("{:.2}", gm.value))
            .y_axis_formatter(|gm: GridMark, _| format!("{:.2}", gm.value));

        let plot_response = plot.show(ui, |pu| {
            if let Some(b) = view_bounds {
                pu.set_plot_bounds(b);
                pu.set_auto_bounds(egui::Vec2b::new(false, false));
            }
            if let Some((tex, center, size)) = &heat_image {
                pu.image(PlotImage::new("overlay", tex.id(), *center, *size));
            } else {
                for (k, p) in buckets.iter().enumerate() {
                    if p.is_empty() { continue; }
                    pu.points(Points::new("events", PlotPoints::new(p.clone()))
                        .radius(1.4_f32).color(density_color(k, N_BUCKETS, dark, cmap)));
                }
            }
        });
        // Remember the plot's screen rect so "Save plot…" can crop to it.
        self.last_plot_rect = Some(plot_response.response.rect);
    }
}