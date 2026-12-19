//! Batch run over the workspace: streaming results, charts, exports.

use super::*;

impl FlowCytoApp {

    // ── Batch ─────────────────────────────────────────────────────────

    /// Start a background batch over every workspace sample. Each file is loaded,
    /// summarized, and dropped on a worker thread (memory stays flat), with results
    /// streamed back so the UI never freezes. Re-runs cancel any in-flight batch.
    pub(super) fn run_batch(&mut self) {
        if self.samples.is_empty() {
            self.status = "No samples in the workspace.".into();
            return;
        }
        self.cancel_batch();

        let samples: Vec<(PathBuf, String, String)> = self.samples.iter()
            .map(|s| (s.path.clone(), s.name.clone(), s.group.clone())).collect();
        let total = samples.len();
        let gates = self.gates.clone();
        let do_comp = self.do_compensate;
        let ov = self.spill_override.clone();

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = cancel.clone();
        let (tx, rx) = std::sync::mpsc::channel::<BatchMsg>();

        std::thread::spawn(move || {
            for (i, (path, name, group)) in samples.into_iter().enumerate() {
                if cancel_worker.load(Ordering::Relaxed) { break; }
                let _ = tx.send(BatchMsg::Progress { done: i, total, name: name.clone() });
                let fcs = match FcsFile::open(&path) {
                    Ok(f) => f,
                    Err(e) => { let _ = tx.send(BatchMsg::Skip(name, e.to_string())); continue; }
                };
                let missing = missing_gate_channels(&gates, &fcs);
                if !missing.is_empty() {
                    let _ = tx.send(BatchMsg::Skip(name, format!("missing channels: {}", missing.join(", "))));
                    continue;
                }
                let events = match compensate_for(&fcs, do_comp, ov.as_ref()) {
                    Ok(e) => e,
                    Err(e) => { let _ = tx.send(BatchMsg::Skip(name, format!("compensation failed: {}", e))); continue; }
                };
                let stat_channels: Vec<usize> = fcs.parameters.iter().enumerate()
                    .filter(|(_, p)| !p.name.eq_ignore_ascii_case("Time"))
                    .map(|(i, _)| i).collect();
                let table = population_stats(&events, &fcs.parameters, fcs.n_events, &gates, &stat_channels);
                let _ = tx.send(BatchMsg::Table(group, name, table));
                // `fcs` and `events` drop here → flat memory
            }
            let _ = tx.send(BatchMsg::Done);
        });

        self.batch = Some(BatchResult { tables: Vec::new(), skipped: Vec::new() });
        self.batch_rx = Some(rx);
        self.batch_cancel = Some(cancel);
        self.batch_progress = Some((0, total));
        self.status = format!("Batch started: 0/{}", total);
    }

    /// Signal the worker to stop and detach from it.
    pub(super) fn cancel_batch(&mut self) {
        if let Some(c) = &self.batch_cancel { c.store(true, Ordering::Relaxed); }
        self.batch_rx = None;
        self.batch_cancel = None;
        self.batch_progress = None;
    }

    /// Drain streamed batch results into `self.batch`; called every frame while running.
    pub(super) fn poll_batch(&mut self, ctx: &egui::Context) {
        if self.batch_rx.is_none() { return; }
        let mut msgs: Vec<BatchMsg> = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.batch_rx {
            loop {
                match rx.try_recv() {
                    Ok(m) => msgs.push(m),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => { disconnected = true; break; }
                }
            }
        }
        let mut got_done = false;
        for m in msgs {
            match m {
                BatchMsg::Progress { done, total, name } => {
                    self.batch_progress = Some((done, total));
                    self.status = format!("Batch {}/{}: {}", done, total, name);
                }
                BatchMsg::Table(g, s, t) => { if let Some(b) = &mut self.batch { b.tables.push((g, s, t)); } }
                BatchMsg::Skip(s, r) => { if let Some(b) = &mut self.batch { b.skipped.push((s, r)); } }
                BatchMsg::Done => { got_done = true; }
            }
        }
        // The worker sends Done on the normal path; a disconnect *without* a prior Done
        // means it panicked mid-batch — surface that instead of reporting clean success.
        if got_done || disconnected {
            let n = self.batch.as_ref().map(|b| b.tables.len()).unwrap_or(0);
            let ns = self.batch.as_ref().map(|b| b.skipped.len()).unwrap_or(0);
            self.batch_rx = None;
            self.batch_cancel = None;
            self.batch_progress = None;
            self.status = if got_done {
                format!("Batch done: {} processed, {} skipped", n, ns)
            } else {
                format!("{} Batch ended early ({} processed, {} skipped) — a sample may have failed", icon::WARNING, n, ns)
            };
        } else {
            ctx.request_repaint(); // keep ticking while the worker runs
        }
    }

    pub(super) fn export_batch_csv(&mut self) {
        let batch = match &self.batch { Some(b) => b, None => return };
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("CSV", &["csv"]).set_file_name("batch_popstats.csv").save_file()
        {
            let mut s = String::new();
            s.push_str(LONG_CSV_HEADER_GROUPED);
            s.push('\n');
            for (group, sample, table) in &batch.tables {
                append_long_csv_grouped(&mut s, group, sample, table);
            }
            self.status = match std::fs::write(&path, s) {
                Ok(_) => format!("Exported batch ({} samples) → {}", batch.tables.len(), path.display()),
                Err(e) => format!("Export error: {}", e),
            };
        }
    }

    /// Export the tidy popstats CSV **plus** a companion starter `.R` script wired to
    /// the group/condition tags — so the analysis bridges straight into R.
    pub(super) fn export_r_bundle(&mut self) {
        let (csv, groups, pops) = match &self.batch {
            Some(b) if !b.tables.is_empty() => {
                let mut csv = String::new();
                csv.push_str(LONG_CSV_HEADER_GROUPED);
                csv.push('\n');
                let mut groups: Vec<String> = Vec::new();
                for (g, s, t) in &b.tables {
                    append_long_csv_grouped(&mut csv, g, s, t);
                    if !g.is_empty() && !groups.contains(g) { groups.push(g.clone()); }
                }
                let pops: Vec<String> = b.tables.first()
                    .map(|(_, _, t)| t.rows.iter().map(|r| r.name.clone()).collect())
                    .unwrap_or_default();
                (csv, groups, pops)
            }
            _ => { self.status = "Run a batch first, then export the R bundle.".into(); return; }
        };
        let Some(path) = rfd::FileDialog::new().add_filter("CSV", &["csv"])
            .set_file_name("flowcyto_popstats.csv").save_file() else { return; };
        let csv_name = path.file_name().map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "popstats.csv".into());
        let r_path = path.with_extension("R");
        let r = crate::r_bridge::r_script(&csv_name, &groups, &pops, env!("CARGO_PKG_VERSION"));
        self.status = match std::fs::write(&path, csv).and_then(|_| std::fs::write(&r_path, r)) {
            Ok(_) => format!("Wrote {} + {}", csv_name,
                r_path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()),
            Err(e) => format!("R bundle export error: {}", e),
        };
    }

    /// Gather the current analysis into a provenance bundle for the HTML report.
    pub(super) fn build_report_data(&self) -> Option<crate::report::ReportData> {
        use crate::report::{ChannelRow, GateRow, ReportData};
        let fcs = self.fcs.as_ref()?;
        let np = fcs.n_params();
        let kwv = |k: &str| fcs.keywords.get(k).filter(|v| !v.is_empty()).cloned();
        let file_name = self.samples.get(self.active_sample)
            .map(|s| s.path.file_name().map(|x| x.to_string_lossy().to_string())
                .unwrap_or_else(|| format!("{}.fcs", s.name)))
            .unwrap_or_else(|| "sample.fcs".into());
        let cytometer = kwv("$CYT").or_else(|| kwv("$CYTOMETER")).unwrap_or_else(|| "—".into());
        let acq_date = kwv("$DATE").unwrap_or_else(|| "—".into());

        let channels: Vec<ChannelRow> = fcs.parameters.iter().enumerate().map(|(i, p)| ChannelRow {
            name: p.name.clone(),
            stain: p.label.clone().filter(|l| !l.is_empty()).unwrap_or_else(|| "—".into()),
            transform: describe_tf(&self.cur_tf(i)),
        }).collect();

        let (mut spill_channels, mut spill_rows, mut spill_source) = (Vec::new(), Vec::new(), String::new());
        if self.do_compensate {
            if let Some(ov) = &self.spill_override {
                spill_channels = ov.channels.clone();
                spill_rows = ov.rows.clone();
                spill_source = "manual override".into();
            } else if let Some(kw) = fcs.spillover_keyword() {
                if let Ok((ch, rows)) = crate::compensation::parse_spillover(kw) {
                    spill_channels = ch;
                    spill_rows = rows;
                    let creator = ["CREATOR", "$CREATOR", "APPLICATION"].iter().find_map(|&k| kwv(k));
                    let mut prov: Vec<String> = creator.into_iter().collect();
                    if let Some(c) = kwv("$CYT").or_else(|| kwv("$CYTOMETER")) { prov.push(c); }
                    if let Some(d) = kwv("$DATE") { prov.push(d); }
                    spill_source = if prov.is_empty() { "embedded $SPILLOVER".into() }
                        else { format!("embedded $SPILLOVER ({})", prov.join(" · ")) };
                }
            }
        }

        let mut gates = Vec::new();
        for (gid, depth) in crate::gating::gate_tree_order(&self.gates) {
            if let Some(g) = self.gates.iter().find(|x| x.id == gid) {
                let parent = g.parent.and_then(|p| self.gates.iter().find(|x| x.id == p))
                    .map(|x| x.name.clone()).unwrap_or_else(|| "All events".into());
                let channels = match &g.shape {
                    GateShape::Boolean { .. } => "—".into(),
                    GateShape::Range { .. } => format!("{} ({})", g.x_channel, g.x_transform.short_label()),
                    _ => format!("{} ({}) × {} ({})", g.x_channel, g.x_transform.short_label(),
                                 g.y_channel, g.y_transform.short_label()),
                };
                gates.push(GateRow { depth, name: g.name.clone(), parent, channels, shape: shape_desc(&g.shape) });
            }
        }

        let stats = if self.compensated.len() >= fcs.n_events * np {
            let stat_channels: Vec<usize> = fcs.parameters.iter().enumerate()
                .filter(|(_, p)| !p.name.eq_ignore_ascii_case("Time")).map(|(i, _)| i).collect();
            Some(population_stats(&self.compensated, &fcs.parameters, fcs.n_events, &self.gates, &stat_channels))
        } else { None };

        Some(ReportData {
            version: env!("CARGO_PKG_VERSION").into(),
            generated: crate::report::now_utc(),
            file_name, n_events: fcs.n_events, cytometer, acq_date,
            channels, compensated: self.do_compensate, spill_channels, spill_rows, spill_source,
            gates, stats,
            gates_json: serde_json::to_string_pretty(&self.gates).unwrap_or_default(),
        })
    }

    /// Write a self-contained HTML reproducibility report and open it in the browser.
    pub(super) fn export_report(&mut self) {
        let data = match self.build_report_data() {
            Some(d) => d,
            None => { self.status = "Open a file first.".into(); return; }
        };
        let html = crate::report::html(&data);
        let Some(path) = rfd::FileDialog::new().add_filter("HTML", &["html"])
            .set_file_name("flowcyto_report.html").save_file() else { return; };
        self.status = match std::fs::write(&path, html) {
            Ok(_) => { let _ = open::that(&path); format!("Wrote report → {} (opened in browser)", path.display()) }
            Err(e) => format!("Report export error: {}", e),
        };
    }

    pub(super) fn batch_view(&mut self, ui: &mut egui::Ui) {
        let mut do_run = false;
        let mut do_export = false;
        let mut do_xlsx = false;
        let mut do_copy = false;
        let mut do_cancel = false;
        let mut do_r = false;
        let running = self.batch_rx.is_some();
        ui.horizontal(|ui| {
            ui.heading("Batch");
            if ui.add_enabled(!running, egui::Button::new("▶ Run over all samples")).clicked() { do_run = true; }
            if running && ui.button(format!("{} Cancel", icon::X)).clicked() { do_cancel = true; }
            if self.batch.is_some() && !running && ui.button(format!("{} Export combined CSV", icon::EXPORT)).clicked() { do_export = true; }
            if self.batch.is_some() && !running && ui.button(format!("{} Export XLSX", icon::EXPORT)).clicked() { do_xlsx = true; }
            if self.batch.is_some() && !running && ui.button(format!("{} Copy (TSV)", icon::COPY)).on_hover_text("Copy the visible table as tab-separated text").clicked() { do_copy = true; }
            if self.batch.is_some() && !running && ui.button(format!("{} R bundle", icon::EXPORT)).on_hover_text("Export the tidy CSV + a starter .R analysis script wired to your group tags").clicked() { do_r = true; }
        });
        ui.label(RichText::new(format!(
            "{} samples · {} gates · streamed on a worker thread (UI stays responsive)", self.samples.len(), self.gates.len()
        )).small().color(Color32::GRAY));
        if let Some((done, total)) = self.batch_progress {
            let frac = if total > 0 { done as f32 / total as f32 } else { 0.0 };
            ui.add(egui::ProgressBar::new(frac).show_percentage()
                .text(format!("{}/{}", done, total)));
        }
        ui.separator();

        if do_run { self.run_batch(); }
        if do_cancel { self.cancel_batch(); self.status = "Batch cancelled.".into(); }
        if do_export { self.export_batch_csv(); }
        if do_xlsx { self.export_batch_xlsx(); }
        if do_r { self.export_r_bundle(); }

        // Clone display data out of the batch borrow. Each row carries its OWN
        // table's channel list so the MFI is looked up by NAME (panels may differ
        // in channel order across tubes), not by a shared positional index.
        #[allow(clippy::type_complexity)]
        let (channels, rows, skipped): (Vec<String>, Vec<(String, String, String, usize, usize, f64, f64, Vec<f64>, Vec<String>)>, Vec<(String, String)>) =
            match &self.batch {
                None => {
                    ui.label(RichText::new("Click “Run over all samples” to compute population stats across the workspace.")
                        .color(Color32::GRAY));
                    return;
                }
                Some(b) => {
                    // Union of channel names across all tables (first table's order, then extras).
                    let mut channels: Vec<String> = Vec::new();
                    for (_, _, t) in &b.tables {
                        for c in &t.channels {
                            if !channels.iter().any(|x| x.eq_ignore_ascii_case(c)) { channels.push(c.clone()); }
                        }
                    }
                    let mut rows = Vec::new();
                    for (group, sample, table) in &b.tables {
                        for r in &table.rows {
                            rows.push((group.clone(), sample.clone(), r.name.clone(), r.depth, r.count, r.pct_parent, r.pct_total, r.medians.clone(), table.channels.clone()));
                        }
                    }
                    (channels, rows, b.skipped.clone())
                }
            };

        if channels.is_empty() {
            ui.label(RichText::new("No samples produced stats (all skipped?).").color(Color32::from_rgb(220, 150, 50)));
        } else {
            let ci = self.batch_channel.min(channels.len() - 1);
            let sel_name = channels[ci].clone();
            if do_copy {
                let mut s = format!("Group\tSample\tPopulation\tCount\t%Parent\t%Total\tMFI {}\n", sel_name);
                for (group, sample, name, depth, count, pp, pt, medians, ch_names) in &rows {
                    let mfi = ch_names.iter().position(|c| c.eq_ignore_ascii_case(&sel_name))
                        .and_then(|k| medians.get(k).copied()).unwrap_or(f64::NAN);
                    s.push_str(&format!("{}\t{}\t{}{}\t{}\t{:.2}\t{:.2}\t{}\n",
                        group, sample, "  ".repeat(*depth), name, count, pp, pt, fmt(mfi)));
                }
                ui.output_mut(|o| o.copied_text = s);
                self.status = "Copied batch table to clipboard (TSV).".into();
            }
            ui.horizontal(|ui| {
                ui.label("MFI channel:");
                egui::ComboBox::from_id_salt("batchch").selected_text(&channels[ci]).show_ui(ui, |ui| {
                    for (i, c) in channels.iter().enumerate() {
                        ui.selectable_value(&mut self.batch_channel, i, c);
                    }
                });
            });
            let num = |ui: &mut egui::Ui, s: String| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.monospace(s));
            };
            TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::auto().at_least(80.0))                 // Group
                .column(Column::auto().at_least(120.0).clip(true))     // Sample
                .column(Column::auto().at_least(140.0).clip(true))     // Population
                .column(Column::auto().at_least(60.0))                 // Count
                .column(Column::auto().at_least(64.0))                 // %Parent
                .column(Column::auto().at_least(64.0))                 // %Total
                .column(Column::remainder().at_least(80.0))            // MFI
                .header(22.0, |mut h| {
                    for t in ["Group", "Sample", "Population", "Count", "%Parent", "%Total"] {
                        h.col(|ui| { ui.strong(t); });
                    }
                    h.col(|ui| { ui.strong(format!("MFI {}", sel_name)); });
                })
                .body(|body| {
                    body.rows(20.0, rows.len(), |mut row| {
                        let (group, sample, name, depth, count, pp, pt, medians, ch_names) = &rows[row.index()];
                        row.col(|ui| { ui.label(RichText::new(group).color(Color32::GRAY)); });
                        row.col(|ui| { ui.label(sample); });
                        row.col(|ui| { ui.label(format!("{}{}", "  ".repeat(*depth), name)); });
                        row.col(|ui| { num(ui, count.to_string()); });
                        row.col(|ui| { num(ui, format!("{:.2}%", pp)); });
                        row.col(|ui| { num(ui, format!("{:.2}%", pt)); });
                        row.col(|ui| {
                            let mfi = ch_names.iter().position(|c| c.eq_ignore_ascii_case(&sel_name))
                                .and_then(|k| medians.get(k).copied()).unwrap_or(f64::NAN);
                            num(ui, fmt(mfi));
                        });
                    });
                });
        }

        // ── Quick chart: one population's metric across samples, grouped by tag ──
        if !rows.is_empty() {
            ui.separator();
            egui::CollapsingHeader::new(format!("{} Chart across samples", icon::CHART_BAR)).id_salt("batch_chart_hdr").show(ui, |ui| {
                let cur_name = match self.batch_plot_pop {
                    None => "All events".to_string(),
                    Some(id) => self.gates.iter().find(|g| g.id == id).map(|g| g.name.clone()).unwrap_or_else(|| "All events".into()),
                };
                let gate_opts: Vec<(Option<u32>, String)> = std::iter::once((None, "All events".to_string()))
                    .chain(self.gates.iter().map(|g| (Some(g.id), g.name.clone()))).collect();
                let mfi_name = channels.get(self.batch_channel.min(channels.len().saturating_sub(1))).cloned().unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.label("Population:");
                    egui::ComboBox::from_id_salt("batchplotpop").selected_text(&cur_name).show_ui(ui, |ui| {
                        for (id, name) in &gate_opts { ui.selectable_value(&mut self.batch_plot_pop, *id, name); }
                    });
                    ui.separator();
                    ui.label("Y:");
                    ui.selectable_value(&mut self.batch_plot_metric, BatchMetric::PctParent, "% parent");
                    ui.selectable_value(&mut self.batch_plot_metric, BatchMetric::PctTotal, "% total");
                    ui.selectable_value(&mut self.batch_plot_metric, BatchMetric::Mfi, "MFI");
                    if self.batch_plot_metric == BatchMetric::Mfi {
                        ui.label(RichText::new(format!("({})", mfi_name)).small().color(Color32::GRAY));
                    }
                });

                let metric = self.batch_plot_metric;
                let sel = cur_name.clone();
                let mut groups: Vec<String> = Vec::new();
                for (g, _s, name, _d, _c, _pp, _pt, _m, _cn) in &rows {
                    if name == &sel && !groups.contains(g) { groups.push(g.clone()); }
                }
                let mut series: Vec<Vec<[f64; 2]>> = vec![Vec::new(); groups.len()];
                for (g, _s, name, _d, _c, pp, pt, medians, ch_names) in &rows {
                    if name != &sel { continue; }
                    let val = match metric {
                        BatchMetric::PctParent => *pp,
                        BatchMetric::PctTotal => *pt,
                        BatchMetric::Mfi => ch_names.iter().position(|c| c.eq_ignore_ascii_case(&mfi_name))
                            .and_then(|k| medians.get(k).copied()).unwrap_or(f64::NAN),
                    };
                    if !val.is_finite() { continue; }
                    if let Some(gi) = groups.iter().position(|x| x == g) {
                        let k = series[gi].len();
                        let jitter = (k as f64 % 5.0) * 0.06 - 0.12; // spread points within a group
                        series[gi].push([gi as f64 + jitter, val]);
                    }
                }
                let ylab = metric.label();
                let gnames = groups.clone();
                if groups.is_empty() {
                    ui.label(RichText::new("Tag samples with a group (Samples panel) and pick a population.").small().color(Color32::GRAY));
                } else {
                    Plot::new("batch_chart").height(260.0).allow_scroll(false)
                        .legend(Legend::default())
                        .y_axis_label(ylab)
                        .x_axis_formatter(move |gm: GridMark, _r| {
                            let i = gm.value.round() as isize;
                            if i >= 0 && (i as usize) < gnames.len() && (gm.value - i as f64).abs() < 0.01 {
                                gnames[i as usize].clone()
                            } else { String::new() }
                        })
                        .show(ui, |pu| {
                            for (gi, pts) in series.iter().enumerate() {
                                pu.points(Points::new(PlotPoints::new(pts.clone()))
                                    .radius(4.0_f32).color(sample_color(gi)).name(&groups[gi]));
                            }
                        });
                }
            });
        }

        if !skipped.is_empty() {
            ui.separator();
            ui.label(RichText::new("Skipped:").strong().color(Color32::from_rgb(220, 150, 50)));
            for (s, reason) in &skipped {
                ui.label(RichText::new(format!("  {} — {}", s, reason)).small());
            }
        }
    }
}

impl FlowCytoApp {

    pub(super) fn export_batch_xlsx(&mut self) {
        let batch = match &self.batch { Some(b) => b, None => return };
        if let Some(path) = rfd::FileDialog::new().add_filter("Excel", &["xlsx"]).set_file_name("batch_popstats.xlsx").save_file() {
            use crate::xlsx::Cell;
            let headers = ["group", "sample", "population", "parent", "depth", "count", "pct_parent", "pct_total", "channel", "median", "mean", "cv", "rsd"];
            let mut cells: Vec<Vec<Cell>> = Vec::new();
            for (group, sample, table) in &batch.tables {
                for r in &table.rows {
                    for (k, ch) in table.channels.iter().enumerate() {
                        cells.push(vec![
                            Cell::Text(group.clone()), Cell::Text(sample.clone()), Cell::Text(r.name.clone()), Cell::Text(r.parent_name.clone()),
                            Cell::Num(r.depth as f64), Cell::Num(r.count as f64), Cell::Num(r.pct_parent), Cell::Num(r.pct_total),
                            Cell::Text(ch.clone()), Cell::Num(r.medians[k]), Cell::Num(r.means[k]), Cell::Num(r.cvs[k]), Cell::Num(r.rsds[k]),
                        ]);
                    }
                }
            }
            let n = batch.tables.len();
            self.status = match crate::xlsx::sheet_bytes("Batch", &headers, &cells).and_then(|b| std::fs::write(&path, b).map_err(|e| e.to_string())) {
                Ok(_) => format!("Exported batch ({} samples) → {}", n, path.display()),
                Err(e) => format!("XLSX export error: {}", e),
            };
        }
    }
}

