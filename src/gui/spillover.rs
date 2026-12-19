//! Spillover/compensation tab: matrix editing, cross-check, overrides.

use super::*;

impl FlowCytoApp {

    // ── Spillover matrix viewer ───────────────────────────────────────

    pub(super) fn spillover_view(&mut self, ui: &mut egui::Ui) {
        if self.fcs.is_none() {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("Load a file to view its spillover matrix.").color(Color32::GRAY));
            });
            return;
        }
        let dark = self.dark_mode;

        // ── Owned extraction (drop the fcs borrow before mutating self) ──
        let (stain_map, prov_line, has_embedded) = {
            let fcs = self.fcs.as_ref().unwrap();
            let stain_map: std::collections::HashMap<String, String> = fcs.parameters.iter()
                .filter_map(|p| p.label.as_ref().filter(|l| !l.is_empty())
                    .map(|l| (p.name.to_uppercase(), format!(" ({})", l))))
                .collect();
            let get = |k: &str| fcs.keywords.get(k).map(String::as_str);
            let prov: Vec<String> = [
                get("CREATOR").or(get("$CREATOR")).or(get("APPLICATION")),
                get("$CYT").or(get("$CYTOMETER")),
                get("$DATE"),
            ].into_iter().flatten().map(String::from).collect();
            let prov_line = if prov.is_empty() { None } else { Some(prov.join(" · ")) };
            (stain_map, prov_line, fcs.spillover_keyword().is_some())
        };
        let stain = |name: &str| stain_map.get(&name.to_uppercase()).cloned().unwrap_or_default();

        let override_active = self.spill_override.is_some();
        let active = self.active_matrix(); // Option<(channels, rows)>

        ui.heading("Spillover (compensation) matrix");

        // Status line
        if override_active {
            ui.label(RichText::new("● OVERRIDE ACTIVE — using your custom matrix (not the embedded one)")
                .color(Color32::from_rgb(230, 140, 40)).strong());
            if !self.do_compensate {
                ui.label(RichText::new("Enable “Compensate” in the toolbar to apply it to the plot/stats.")
                    .small().color(Color32::from_rgb(220, 170, 60)));
            }
        } else if has_embedded {
            if let Some(p) = &prov_line {
                ui.label(RichText::new(format!("Embedded matrix · created at acquisition by: {}", p))
                    .small().color(Color32::GRAY));
            } else {
                ui.label(RichText::new("Embedded matrix from the file.").small().color(Color32::GRAY));
            }
        } else {
            ui.label(RichText::new("No embedded matrix in this file (uncompensated).")
                .color(Color32::from_rgb(210, 150, 60)));
        }

        // ── Toolbar ──────────────────────────────────────────────────
        let (mut act_edit, mut act_reset, mut act_load, mut act_save, mut act_write, mut act_compute) =
            (false, false, false, false, false, false);
        ui.horizontal(|ui| {
            if override_active {
                if ui.button(format!("{} Reset to embedded", icon::ARROW_COUNTER_CLOCKWISE)).clicked() { act_reset = true; }
            } else {
                let lbl = if has_embedded { format!("{} Edit / Override", icon::PENCIL_SIMPLE) } else { format!("{} Create override (identity)", icon::PENCIL_SIMPLE) };
                if ui.button(lbl).clicked() { act_edit = true; }
            }
            if ui.button(format!("{} Compute from controls…", icon::FLASK)).clicked() { act_compute = true; }
            if ui.button(format!("{} Load matrix…", icon::FOLDER_OPEN)).clicked() { act_load = true; }
            if active.is_some() && ui.button(format!("{} Save matrix…", icon::FLOPPY_DISK)).clicked() { act_save = true; }
            if active.is_some() && ui.button(format!("{} Write new .fcs…", icon::FILE_PLUS)).clicked() { act_write = true; }
        });
        if override_active {
            ui.label(RichText::new("Drag any cell to edit. Diagonal is normally 1.0.").small().color(Color32::GRAY));
        }
        ui.separator();

        // ── Matrix display / edit ────────────────────────────────────
        let mut edited_rows: Option<Vec<Vec<f64>>> = None;
        if let Some((channels, rows)) = &active {
            let n = channels.len();
            let mx = max_off_diagonal(rows);
            if mx < 1e-9 {
                ui.label(RichText::new(format!("{} Identity matrix — NO real compensation encoded.", icon::WARNING))
                    .color(Color32::from_rgb(220, 150, 50)).strong());
            } else {
                ui.label(RichText::new(format!(
                    "Max off-diagonal spillover: {:.4} ({:.1}%)", mx, mx * 100.0
                )).color(Color32::from_rgb(80, 180, 80)));
            }
            ui.add_space(4.0);

            let mut local = rows.clone();
            let mut changed = false;
            egui::ScrollArea::both().show(ui, |ui| {
                egui::Grid::new("spill_grid").striped(false).spacing([4.0, 3.0]).show(ui, |ui| {
                    ui.label("");
                    for c in channels {
                        ui.label(RichText::new(c).strong().monospace());
                    }
                    ui.end_row();
                    for i in 0..n {
                        ui.label(RichText::new(format!("{}{}", channels[i], stain(&channels[i])))
                            .strong().monospace());
                        for j in 0..n {
                            if override_active {
                                let mut v = local[i][j];
                                if ui.add(egui::DragValue::new(&mut v).speed(0.001)
                                    .range(-5.0..=5.0).fixed_decimals(4)).changed()
                                {
                                    local[i][j] = v;
                                    changed = true;
                                }
                            } else {
                                let v = local[i][j];
                                let is_diag = i == j;
                                let txt = if is_diag { format!("{:>6}", "1.000") } else { format!("{:>6.3}", v) };
                                ui.label(RichText::new(txt).monospace()
                                    .background_color(spill_cell_color(v, is_diag, dark)));
                            }
                        }
                        ui.end_row();
                    }
                });
            });
            if changed { edited_rows = Some(local); }
        }

        ui.add_space(10.0);
        ui.label(RichText::new(
            "flowcyto applies the inverse of the active matrix to the fluorescence channels \
             (compensated = raw × M⁻¹). “Write new .fcs” saves a fresh file with the original raw \
             events + this matrix — your original file is never modified."
        ).small().color(Color32::GRAY));

        // ── Apply actions (self mutations after rendering) ───────────
        if let Some(er) = edited_rows {
            if let Some(ov) = &mut self.spill_override { ov.rows = er; }
            self.needs_reprocess = true;
        }
        if act_edit { self.start_override(); self.needs_reprocess = true; }
        if act_reset { self.spill_override = None; self.needs_reprocess = true; }
        if act_load { self.load_override(); }
        if act_compute { self.compute_from_controls(); }
        if act_save || act_write {
            if let Some((ch, rows)) = self.active_matrix() {
                if act_save { self.save_active_matrix(&ch, &rows); }
                if act_write { self.write_fcs_override(&ch, &rows); }
            }
        }

        // Compensation cross-check (N×N) — an all-pairs view of the compensated data with a
        // per-pair residual flag. Computed only while the section is expanded (the closure
        // runs only when open), cached across frames.
        ui.separator();
        egui::CollapsingHeader::new(format!("{} Compensation cross-check (N×N)", icon::GRID_NINE))
            .id_salt("comp_check")
            .show(ui, |ui| { self.comp_check_matrix(ui); });
    }

    /// Build the N×N compensation cross-check cache over the spillover channels.
    pub(super) fn build_comp_check(&self, chans: &[(usize, String)], tkey: String) -> CompCheck {
        let n = chans.len();
        let np = self.fcs.as_ref().map(|f| f.n_params()).unwrap_or(1).max(1);
        let n_events = self.fcs.as_ref().map(|f| f.n_events).unwrap_or(0);
        let kept = self.grid_kept();
        // `compensated` should always be full length here (reprocess keeps it so), but a
        // short buffer would OOB-index the `e*np + ..` accesses below — return empty cells.
        if self.compensated.len() < n_events * np {
            return CompCheck {
                gen: self.data_gen, pop: self.active_pop, comp: self.do_compensate, tkey,
                chans: chans.to_vec(),
                cells: (0..n * n).map(|_| CompCell { buckets: Vec::new(), residual: None }).collect(),
            };
        }
        let cap = (24_000 / (n * n).max(1)).clamp(500, 4000);
        // Split each source (column) channel at its density valley ONCE, reused down the
        // column; None when not cleanly bimodal → the residual reads n/a.
        let col_masks: Vec<Option<(Vec<bool>, Vec<bool>, Vec<f64>)>> = chans.iter().map(|(ci, _)| {
            let x_lin: Vec<f64> = kept.iter().map(|&e| self.compensated[e * np + ci]).collect();
            let xt = self.cur_tf(*ci).compile();
            let dx_disp: Vec<f64> = x_lin.iter().map(|&v| xt.forward(v)).collect();
            match crate::autogate::valley_threshold(&dx_disp, DENSITY_BINS) {
                Some((thr, depth)) if depth >= 0.05 => Some((
                    dx_disp.iter().map(|&v| v > thr).collect(),
                    dx_disp.iter().map(|&v| v <= thr).collect(),
                    x_lin,
                )),
                _ => None,
            }
        }).collect();

        let mut cells = Vec::with_capacity(n * n);
        for r in 0..n {
            // Detector (row) channel in LINEAR (compensated) space — the residual is linear.
            let y_lin: Vec<f64> = kept.iter().map(|&e| self.compensated[e * np + chans[r].0]).collect();
            for c in 0..n {
                if r == c {
                    cells.push(CompCell { buckets: Vec::new(), residual: None });
                    continue;
                }
                let buckets = self.compute_cell_buckets(chans[c].0, chans[r].0, &kept, cap);
                let residual = col_masks[c].as_ref()
                    .and_then(|(pos, neg, x_lin)| crate::compensation::comp_residual(x_lin, &y_lin, pos, neg));
                cells.push(CompCell { buckets, residual });
            }
        }
        CompCheck { gen: self.data_gen, pop: self.active_pop, comp: self.do_compensate, tkey, chans: chans.to_vec(), cells }
    }

    /// Transform signature of the cross-check channels — invalidates the cache on a scale change.
    pub(super) fn comp_check_tkey(&self, chans: &[(usize, String)]) -> String {
        chans.iter().map(|(i, _)| self.cur_tf(*i).key()).collect::<Vec<_>>().join(",")
    }

    /// The N×N compensation cross-check grid (each off-diagonal cell: column channel x vs
    /// row channel y, compensated, with a residual flag; diagonal = channel name).
    pub(super) fn comp_check_matrix(&mut self, ui: &mut egui::Ui) {
        let chans: Vec<(usize, String)> = match self.active_matrix() {
            Some((names, _)) => names.iter()
                .filter_map(|nm| self.fcs.as_ref().and_then(|f| f.param_index(nm)).map(|i| (i, nm.clone())))
                .collect(),
            None => { ui.label(RichText::new("No spillover matrix for this file.").small().color(Color32::GRAY)); return; }
        };
        let n = chans.len();
        if n < 2 {
            ui.label(RichText::new("Needs at least two fluorescence channels.").small().color(Color32::GRAY));
            return;
        }
        if n > 10 {
            ui.label(RichText::new(format!("{} channels → {} cells; first render may take a moment.", n, n * n))
                .small().color(Color32::from_rgb(220, 170, 60)));
        }
        ui.label(RichText::new("Each cell: column channel (x) vs row channel (y), compensated — a flat (horizontal) population is well compensated. Flag ≈ residual spillover coefficient (matrix units; 0.05 = 5% leftover): + under-, − over-compensated; n/a = no clear positive. The number is reliable on SINGLE-STAIN compensation controls (negative truly negative); on a fully-stained/mixed sample trust the plot shape, not the flag — population structure (co-expression) confounds it.")
            .small().color(Color32::GRAY));

        let tkey = self.comp_check_tkey(&chans);
        let stale = self.comp_check_cache.as_ref().map(|c|
            c.gen != self.data_gen || c.pop != self.active_pop || c.comp != self.do_compensate || c.tkey != tkey || c.chans != chans
        ).unwrap_or(true);
        if stale {
            let built = self.build_comp_check(&chans, tkey);
            self.comp_check_cache = Some(built);
        }
        let cache = match &self.comp_check_cache { Some(c) => c, None => return };
        let dark = self.dark_mode;
        let cmap = self.colormap;
        let cell = 92.0_f32;

        egui::ScrollArea::both().max_height(560.0).show(ui, |ui| {
            egui::Grid::new("comp_check_grid").spacing([3.0, 3.0]).show(ui, |ui| {
                for r in 0..n {
                    for c in 0..n {
                        let cc = &cache.cells[r * n + c];
                        ui.allocate_ui(egui::vec2(cell, cell + 14.0), |ui| {
                            ui.vertical(|ui| {
                                if r == c {
                                    ui.add_space(cell * 0.4);
                                    ui.centered_and_justified(|ui| { ui.strong(short_chan(&x_name_base(&chans[r].1))); });
                                    return;
                                }
                                match cc.residual {
                                    Some(s) => {
                                        let col = if s.abs() < 0.02 { Color32::from_rgb(80, 200, 120) }
                                            else if s.abs() < 0.05 { Color32::from_rgb(230, 180, 60) }
                                            else { Color32::from_rgb(230, 90, 80) };
                                        ui.label(RichText::new(format!("{:+.2}", s)).small().strong().color(col))
                                            .on_hover_text(if s > 0.0 { "residual spillover (under-compensated): source still bleeds into detector" } else { "over-compensated (over-subtracted)" });
                                    }
                                    None => { ui.label(RichText::new("n/a").small().color(Color32::GRAY))
                                        .on_hover_text("no clear positive population in the source channel to assess"); }
                                }
                                let buckets = cc.buckets.clone();
                                Plot::new(format!("cc_{}_{}", r, c))
                                    .width(cell).height(cell - 4.0)
                                    .show_axes(egui::Vec2b::new(false, false))
                                    .show_grid(egui::Vec2b::new(false, false))
                                    .allow_drag(false).allow_zoom(false).allow_scroll(false)
                                    .show(ui, |pu| {
                                        for (k, pts) in buckets.iter().enumerate() {
                                            if pts.is_empty() { continue; }
                                            pu.points(Points::new("values", PlotPoints::new(pts.clone()))
                                                .radius(1.0_f32).color(density_color(k, N_BUCKETS, dark, cmap)));
                                        }
                                    });
                            });
                        });
                    }
                    ui.end_row();
                }
            });
        });
    }

    /// The matrix currently in effect: the override if set, else the embedded one.
    pub(super) fn active_matrix(&self) -> Option<(Vec<String>, Vec<Vec<f64>>)> {
        if let Some(ov) = &self.spill_override {
            return Some((ov.channels.clone(), ov.rows.clone()));
        }
        let fcs = self.fcs.as_ref()?;
        let kw = fcs.spillover_keyword()?;
        parse_spillover(kw).ok()
    }

    /// Begin an override: copy the embedded matrix if present, else an identity
    /// matrix over the fluorescence channels.
    pub(super) fn start_override(&mut self) {
        if let Some((ch, rows)) = self.active_matrix() {
            self.spill_override = Some(SpillOverride { channels: ch, rows });
            return;
        }
        if let Some(fcs) = &self.fcs {
            let idx = crate::transform::fluorescence_indices(&fcs.parameters);
            let ch: Vec<String> = idx.iter().map(|&i| fcs.parameters[i].name.clone()).collect();
            let n = ch.len();
            let rows: Vec<Vec<f64>> = (0..n)
                .map(|i| (0..n).map(|j| if i == j { 1.0 } else { 0.0 }).collect())
                .collect();
            self.spill_override = Some(SpillOverride { channels: ch, rows });
        }
    }

    pub(super) fn load_override(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("matrix", &["csv", "json", "CSV", "JSON"]).pick_file()
        {
            match load_matrix_file(&path) {
                Ok((ch, rows)) => {
                    let missing: Vec<String> = match &self.fcs {
                        Some(fcs) => ch.iter().filter(|c| fcs.param_index(c).is_none()).cloned().collect(),
                        None => vec![],
                    };
                    if !missing.is_empty() {
                        self.status = format!("Matrix channel(s) not in this file: {}", missing.join(", "));
                        return;
                    }
                    self.spill_override = Some(SpillOverride { channels: ch, rows });
                    self.needs_reprocess = true;
                    self.status = format!("Loaded override matrix from {}", path.display());
                }
                Err(e) => self.status = format!("Load error: {}", e),
            }
        }
    }

    /// Compute a fresh spillover matrix from single-stain controls (+ unstained)
    /// and install it as the override.
    pub(super) fn compute_from_controls(&mut self) {
        // Fluorescence channels from the currently loaded data file.
        let fluor: Vec<String> = match &self.fcs {
            Some(fcs) => crate::transform::fluorescence_indices(&fcs.parameters)
                .iter().map(|&i| fcs.parameters[i].name.clone()).collect(),
            None => return,
        };
        if fluor.is_empty() {
            self.status = "No fluorescence channels detected in the loaded file.".into();
            return;
        }

        let unstained = match rfd::FileDialog::new()
            .set_title("Select the UNSTAINED control")
            .add_filter("FCS", &["fcs", "FCS"]).pick_file()
        { Some(p) => p, None => return };

        let ctrls = match rfd::FileDialog::new()
            .set_title(format!("Select the {} single-stain controls (one per fluorophore)", fluor.len()))
            .add_filter("FCS", &["fcs", "FCS"]).pick_files()
        { Some(v) => v, None => return };

        if ctrls.len() != fluor.len() {
            self.status = format!(
                "Need {} single-stain controls (one per fluorescence channel: {}), got {}",
                fluor.len(), fluor.join(", "), ctrls.len()
            );
            return;
        }

        let unst = match FcsFile::open(&unstained) {
            Ok(f) => f,
            Err(e) => { self.status = format!("Unstained control: {}", e); return; }
        };
        let mut ctrl_files: Vec<(PathBuf, FcsFile)> = Vec::new();
        for p in &ctrls {
            match FcsFile::open(p) {
                Ok(f) => ctrl_files.push((p.clone(), f)),
                Err(e) => { self.status = format!("{}: {}", p.display(), e); return; }
            }
        }
        let refs: Vec<&FcsFile> = ctrl_files.iter().map(|(_, f)| f).collect();

        match compute_spillover(&fluor, &unst, &refs) {
            Ok(comp) => {
                // Filename correctness guard.
                let mut mism: Vec<String> = Vec::new();
                for (ci, &p) in comp.assigned.iter().enumerate() {
                    let fname = ctrl_files[ci].0.file_name()
                        .map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    if fluor_token_in_filename(&fluor, &fname) != Some(p) {
                        mism.push(format!("{} → {}", fname, fluor[p]));
                    }
                }
                self.spill_override = Some(SpillOverride { channels: comp.channels, rows: comp.rows });
                self.needs_reprocess = true;
                if !self.do_compensate { self.do_compensate = true; }
                self.status = if mism.is_empty() {
                    format!("Computed spillover from controls {} (all stains matched filenames). Override active.", icon::CHECK)
                } else {
                    format!("Computed spillover — {} {} stain(s) disagree with filename: {}", icon::WARNING,
                        mism.len(), mism.join("; "))
                };
            }
            Err(e) => self.status = format!("Compute failed: {}", e),
        }
    }

    pub(super) fn save_active_matrix(&mut self, channels: &[String], rows: &[Vec<f64>]) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("CSV/JSON", &["csv", "json"]).set_file_name("spillover.csv").save_file()
        {
            match save_matrix_file(&path, channels, rows) {
                Ok(_) => self.status = format!("Saved matrix → {}", path.display()),
                Err(e) => self.status = format!("Save error: {}", e),
            }
        }
    }

    pub(super) fn write_fcs_override(&mut self, channels: &[String], rows: &[Vec<f64>]) {
        if let Err(e) = SpilloverMatrix::from_parts(channels.to_vec(), rows) {
            self.status = format!("Matrix not invertible — fix before writing: {}", e);
            return;
        }
        let spill = format_spillover(channels, rows);
        let default_name = self.file_path.as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| format!("{}_recomp.fcs", s.to_string_lossy()))
            .unwrap_or_else(|| "out.fcs".into());
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("FCS", &["fcs"]).set_file_name(default_name).save_file()
        {
            let result = match &self.fcs {
                Some(fcs) => fcs_write::write_fcs(fcs, Some(&spill), &path),
                None => return,
            };
            self.status = match result {
                Ok(_) => format!("Wrote new FCS with this matrix → {}", path.display()),
                Err(e) => format!("Write error: {}", e),
            };
        }
    }
}

