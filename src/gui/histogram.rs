//! Histogram tab: single channel and overlay views.

use super::*;

impl FlowCytoApp {

    // ── Histogram ─────────────────────────────────────────────────────

    pub(super) fn histogram_view(&mut self, ui: &mut egui::Ui) {
        if self.fcs.is_none() {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("Load a file to display histograms.").color(Color32::GRAY));
            });
            return;
        }
        let n_params = self.fcs.as_ref().map(|f| f.n_params()).unwrap_or(1).max(1);
        if self.hist_ch >= n_params { self.hist_ch = self.x_ch.min(n_params - 1); }
        let xi = self.hist_ch.min(n_params - 1);
        let cur_xt = self.cur_tf(xi);
        let x_name = self.fcs.as_ref().map(|f| param_full_label(f, xi)).unwrap_or_default();

        let stale = self.hist_cache.as_ref().map(|h| {
            h.x_ch != xi || h.x_label != cur_xt.key() || h.norm != self.hist_norm
                || h.mode != self.hist_mode || h.sample_pop != self.hist_sample_pop
        }).unwrap_or(true);
        if stale { self.rebuild_histogram(); }

        // channel names for the picker
        let ch_names: Vec<String> = self.fcs.as_ref().map(|f|
            (0..f.n_params()).map(|i| param_full_label(f, i)).collect()).unwrap_or_default();

        // controls
        ui.horizontal(|ui| {
            ui.label("Channel:");
            egui::ComboBox::from_id_salt("histch").selected_text(&x_name).width(180.0).show_ui(ui, |ui| {
                for (i, nm) in ch_names.iter().enumerate() {
                    if ui.selectable_label(self.hist_ch == i, nm).clicked() {
                        self.hist_ch = i; self.hist_cache = None;
                    }
                }
            });
            ui.separator();
            ui.label("Y:");
            if ui.selectable_value(&mut self.hist_norm, HistNorm::Modal, "Modal %").clicked() { self.hist_cache = None; }
            if ui.selectable_value(&mut self.hist_norm, HistNorm::Count, "Count").clicked() { self.hist_cache = None; }
            ui.separator();
            let drawing = self.hist_draw_interval;
            let lbl = if drawing {
                RichText::new(format!("{} Interval — drag on plot", icon::PENCIL_SIMPLE)).color(Color32::from_rgb(220, 170, 0))
            } else {
                RichText::new("+ Interval gate")
            };
            if ui.selectable_label(drawing, lbl).clicked() {
                self.hist_draw_interval = !drawing;
                self.drag_start = None; self.drag_current = None;
            }
            ui.separator();
            if ui.button(format!("{} Save plot…", icon::CAMERA)).clicked() { self.request_plot_png(ui.ctx()); }
        });

        // overlay mode: populations (1 sample) vs samples (workspace)
        ui.horizontal(|ui| {
            ui.label("Overlay:");
            if ui.selectable_value(&mut self.hist_mode, HistMode::Populations, "Populations").clicked() { self.hist_cache = None; }
            let samples_enabled = self.samples.len() > 1;
            if samples_enabled &&
                ui.selectable_label(self.hist_mode == HistMode::Samples, "Samples").clicked()
            {
                self.hist_mode = HistMode::Samples; self.hist_cache = None;
            }
            if !samples_enabled {
                ui.label(RichText::new("(open >1 sample for sample overlay)").small().color(Color32::GRAY));
            }
        });

        if self.hist_mode == HistMode::Samples && self.samples.len() > 1 {
            // pick which population to histogram across samples
            let pop_name = match self.hist_sample_pop {
                None => "All events".to_string(),
                Some(gid) => self.gates.iter().find(|g| g.id == gid).map(|g| g.name.clone()).unwrap_or_else(|| "All events".into()),
            };
            let gate_opts: Vec<(u32, String)> = self.gates.iter().map(|g| (g.id, g.name.clone())).collect();
            ui.horizontal(|ui| {
                ui.label("Population:");
                egui::ComboBox::from_id_salt("histpop").selected_text(pop_name).show_ui(ui, |ui| {
                    if ui.selectable_label(self.hist_sample_pop.is_none(), "All events").clicked() {
                        self.hist_sample_pop = None; self.hist_cache = None;
                    }
                    for (id, name) in &gate_opts {
                        if ui.selectable_label(self.hist_sample_pop == Some(*id), name).clicked() {
                            self.hist_sample_pop = Some(*id); self.hist_cache = None;
                        }
                    }
                });
            });
        } else {
            // population visibility toggles (populations mode)
            let gate_list: Vec<(u32, String, Color32)> = self.gates.iter()
                .map(|g| (g.id, g.name.clone(), gate_color(g.id).0)).collect();
            ui.horizontal_wrapped(|ui| {
                ui.label("Show:");
                let mut all_vis = !self.hist_all_hidden;
                if ui.checkbox(&mut all_vis, "All events").changed() {
                    self.hist_all_hidden = !all_vis; self.hist_cache = None;
                }
                for (id, name, color) in &gate_list {
                    let mut vis = !self.hist_hidden.contains(id);
                    if ui.checkbox(&mut vis, RichText::new(name).color(*color)).changed() {
                        if vis { self.hist_hidden.remove(id); } else { self.hist_hidden.insert(*id); }
                        self.hist_cache = None;
                    }
                }
            });
        }
        ui.separator();

        if self.hist_cache.is_none() { self.rebuild_histogram(); }
        let data = match &self.hist_cache { Some(d) => d, None => return };

        // clone render data out before the plot closure
        let series: Vec<(String, Color32, Vec<[f64; 2]>)> = data.series.iter().map(|s| {
            let pts: Vec<[f64; 2]> = data.centers.iter().zip(s.values.iter())
                .map(|(&x, &y)| [x, y]).collect();
            (s.name.clone(), s.color, pts)
        }).collect();

        let xt = cur_xt.compile();
        let x_base = x_name_base(&x_name);
        let range_gates: Vec<(String, Color32, f64, f64)> = self.gates.iter()
            .filter_map(|g| {
                if let GateShape::Range { x_min, x_max } = &g.shape {
                    if g.x_channel.eq_ignore_ascii_case(&x_base) {
                        let gxt = g.x_transform.compile();
                        return Some((g.name.clone(), gate_color(g.id).0,
                                     xt.forward(gxt.inverse(*x_min)), xt.forward(gxt.inverse(*x_max))));
                    }
                }
                None
            }).collect();

        let drawing = self.hist_draw_interval;
        let lock_view = self.lock_view;
        let view_bounds: Option<PlotBounds> = if lock_view {
            let x0 = data.centers.first().copied().unwrap_or(0.0);
            let x1 = data.centers.last().copied().unwrap_or(1.0);
            let mx = (x1 - x0).abs().max(1e-9) * 0.02;
            let ymax_d = match data.norm {
                HistNorm::Modal => 1.0,
                HistNorm::Count => data.series.iter().flat_map(|s| s.values.iter())
                    .cloned().fold(0.0_f64, f64::max).max(1.0),
            };
            Some(PlotBounds::from_min_max([x0 - mx, -0.02], [x1 + mx, ymax_d * 1.08]))
        } else { None };
        let cur_ds = self.drag_start;
        let cur_dc = self.drag_current;
        let mut next_ds = cur_ds;
        let mut next_dc = cur_dc;
        let mut new_interval: Option<(f64, f64)> = None;

        let xt_fmt = xt.clone();
        let xt_grid = xt.clone();
        let lin_x = matches!(cur_xt, AxisTransform::Linear);
        let norm_tag = match self.hist_norm { HistNorm::Modal => "m", HistNorm::Count => "c" };
        let y_label = match self.hist_norm { HistNorm::Modal => "Modal (peak = 1)", HistNorm::Count => "Count" };

        let plot = Plot::new(format!("hist_{}_{}_{}", xi, cur_xt.short_label(), norm_tag))
            .legend(Legend::default())
            .y_axis_label(y_label)
            .allow_drag(!drawing && !lock_view).allow_zoom(!drawing && !lock_view).allow_scroll(false)
            .x_axis_formatter(move |gm: GridMark, _r| fmt_data_tick(xt_fmt.inverse(gm.value)))
            .x_grid_spacer(move |inp| nonlinear_grid(&xt_grid, lin_x, inp));

        let hist_response = plot.show(ui, |pu| {
            if let Some(b) = view_bounds {
                pu.set_plot_bounds(b);
                pu.set_auto_bounds(egui::Vec2b::new(false, false));
            }
            let bounds = pu.plot_bounds();
            let (ymin, ymax) = (bounds.min()[1], bounds.max()[1]);

            for (name, color, pts) in &series {
                pu.line(Line::new(format!("series_{name}"), PlotPoints::new(pts.clone())).color(*color).width(1.6_f32).name(name.as_str()));
            }
            for (name, color, a, b) in &range_gates {
                pu.line(Line::new(format!("range_lo_{name}"), PlotPoints::new(vec![[*a, ymin], [*a, ymax]])).color(*color).width(1.2_f32));
                pu.line(Line::new(format!("range_hi_{name}"), PlotPoints::new(vec![[*b, ymin], [*b, ymax]])).color(*color).width(1.2_f32));
                pu.text(PlotText::new(format!("range_lbl_{name}"), PlotPoint::new((a + b) / 2.0, ymax), RichText::new(name).color(*color).size(11.0)));
            }

            if drawing {
                let ptr = pu.pointer_coordinate();
                let (started, dragged, stopped) = {
                    let r = pu.response();
                    (r.drag_started(), r.dragged(), r.drag_stopped())
                };
                if let (Some(s), Some(c)) = (cur_ds, cur_dc) {
                    let (lo, hi) = (s[0].min(c[0]), s[0].max(c[0]));
                    pu.polygon(PlotPolygon::new("draw_rect", PlotPoints::new(vec![[lo, ymin], [hi, ymin], [hi, ymax], [lo, ymax]]))
                        .stroke(Stroke::new(1.2_f32, Color32::from_rgb(240, 190, 40)))
                        .fill_color(Color32::from_rgba_unmultiplied(240, 190, 40, 30)));
                }
                if started { next_ds = ptr.map(|p| [p.x, 0.0]); next_dc = next_ds; }
                if dragged { if let Some(p) = ptr { next_dc = Some([p.x, 0.0]); } }
                if stopped {
                    let end = ptr.map(|p| [p.x, 0.0]).or(next_dc);
                    if let (Some(s), Some(e)) = (next_ds, end) {
                        if (e[0] - s[0]).abs() > 1e-9 { new_interval = Some((s[0], e[0])); }
                    }
                    next_ds = None; next_dc = None;
                }
            }
        });

        self.drag_start = next_ds;
        self.drag_current = next_dc;
        self.last_plot_rect = Some(hist_response.response.rect);
        if let Some((a, b)) = new_interval {
            self.commit_range_gate(a, b);
            self.hist_draw_interval = false;
        }
    }
}

