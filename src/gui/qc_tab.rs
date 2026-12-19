//! Per-tube acquisition-quality suite: worker, streaming table, CSV export.

use super::*;

impl FlowCytoApp {

    // ── QC suite ──────────────────────────────────────────────────────

    /// Stream an acquisition-QC pass over every workspace sample (open → metrics →
    /// drop, on a worker thread, same pattern as the batch). Per tube: event count,
    /// %viable (the designated live gate's % of parent, via the validated gating
    /// engine), flow-rate stability (clog detection on the Time channel), and
    /// margin/saturation events.
    pub(super) fn run_qc(&mut self) {
        if self.samples.is_empty() {
            self.status = "No samples to QC.".into();
            return;
        }
        self.cancel_qc();
        let samples: Vec<(PathBuf, String, String)> = self.samples.iter()
            .map(|s| (s.path.clone(), s.name.clone(), s.group.clone())).collect();
        let total = samples.len();
        let gates = self.gates.clone();
        let do_comp = self.do_compensate;
        let ov = self.spill_override.clone();
        let live = self.qc_live_gate;
        let cancel = Arc::new(AtomicBool::new(false));
        let cw = cancel.clone();
        let (tx, rx) = std::sync::mpsc::channel::<QcMsg>();
        std::thread::spawn(move || {
            for (i, (path, name, group)) in samples.into_iter().enumerate() {
                if cw.load(Ordering::Relaxed) { break; }
                let _ = tx.send(QcMsg::Progress { done: i, total, name: name.clone() });
                let fcs = match FcsFile::open(&path) {
                    Ok(f) => f,
                    Err(e) => { let _ = tx.send(QcMsg::Skip(name, e.to_string())); continue; }
                };
                // Margin/saturation on RAW data (the acquisition range).
                let worst_margin = qc::worst_margin(&qc::margin_events(&fcs.events, &fcs.parameters, fcs.n_events));
                // Flow-rate on the Time channel (None if absent/constant).
                let flow = fcs.param_index("Time")
                    .map(|ti| fcs.channel_values(ti))
                    .and_then(|t| qc::flow_rate(&t, QC_FLOW_BINS, QC_FLOW_DEV));
                // %viable: the designated gate's effective count / its parent's.
                let viable = live.and_then(|gid| {
                    let events = compensate_for(&fcs, do_comp, ov.as_ref()).ok()?;
                    let own = compute_own_masks(&gates, &events, &fcs.parameters, fcs.n_events);
                    let by_id: HashMap<u32, &Gate> = gates.iter().map(|g| (g.id, g)).collect();
                    let g = by_id.get(&gid)?;
                    let count = |id: u32| effective_mask(id, &by_id, &own, fcs.n_events).iter().filter(|&&b| b).count();
                    let cnt = count(gid);
                    let par = match g.parent { Some(p) => count(p), None => fcs.n_events };
                    Some(if par > 0 { 100.0 * cnt as f64 / par as f64 } else { 0.0 })
                });
                let mut flags = Vec::new();
                if fcs.n_events < QC_MIN_EVENTS { flags.push(format!("low events ({})", fcs.n_events)); }
                if let Some(v) = viable { if v < QC_MIN_VIABLE { flags.push(format!("low viability ({:.0}%)", v)); } }
                if let Some(fr) = &flow { if fr.flagged { flags.push(format!("flow-rate Δ{:.0}%", fr.max_dev_pct)); } }
                if let Some((ch, m)) = &worst_margin { if *m > QC_MARGIN_PCT { flags.push(format!("{:.1}% off-scale on {}", m, ch)); } }
                let row = QcRow {
                    group, name, n_events: fcs.n_events, viable,
                    flow_dev: flow.as_ref().map(|f| f.max_dev_pct),
                    flow_bins: flow.map(|f| f.bins).unwrap_or_default(),
                    worst_margin, flags,
                };
                let _ = tx.send(QcMsg::Row(Box::new(row)));
            }
            let _ = tx.send(QcMsg::Done);
        });
        self.qc_rows.clear();
        self.qc_rx = Some(rx);
        self.qc_cancel = Some(cancel);
        self.qc_progress = Some((0, total));
        self.status = format!("QC scan started: 0/{}", total);
    }

    pub(super) fn cancel_qc(&mut self) {
        if let Some(c) = &self.qc_cancel { c.store(true, Ordering::Relaxed); }
        self.qc_rx = None; self.qc_cancel = None; self.qc_progress = None;
    }

    /// Drain QC results each frame while a scan runs (mirrors poll_batch, incl. the
    /// disconnect-without-Done = worker-panic detection).
    pub(super) fn poll_qc(&mut self, ctx: &egui::Context) {
        if self.qc_rx.is_none() { return; }
        let mut msgs: Vec<QcMsg> = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.qc_rx {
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
                QcMsg::Progress { done, total, name } => {
                    self.qc_progress = Some((done, total));
                    self.status = format!("QC {}/{}: {}", done, total, name);
                }
                QcMsg::Row(r) => self.qc_rows.push(*r),
                QcMsg::Skip(s, reason) => self.qc_rows.push(QcRow {
                    group: String::new(), name: s, n_events: 0, viable: None, flow_dev: None,
                    flow_bins: Vec::new(), worst_margin: None, flags: vec![format!("skipped: {}", reason)],
                }),
                QcMsg::Done => got_done = true,
            }
        }
        if got_done || disconnected {
            let n = self.qc_rows.len();
            let bad = self.qc_rows.iter().filter(|r| !r.flags.is_empty()).count();
            self.qc_rx = None; self.qc_cancel = None; self.qc_progress = None;
            self.status = if got_done {
                format!("QC done: {} tube(s), {} flagged", n, bad)
            } else {
                format!("{} QC ended early — a sample may have failed", icon::WARNING)
            };
        } else {
            ctx.request_repaint();
        }
    }

    pub(super) fn qc_view(&mut self, ui: &mut egui::Ui) {
        ui.heading(format!("{} Acquisition QC", icon::HEARTBEAT));
        if self.samples.is_empty() {
            ui.label(RichText::new("Open one or more FCS files, then run a QC scan.").color(Color32::GRAY));
            return;
        }
        let running = self.qc_rx.is_some();
        ui.horizontal(|ui| {
            ui.label("Viability gate:");
            let cur = self.qc_live_gate
                .and_then(|id| self.gates.iter().find(|g| g.id == id))
                .map(|g| g.name.clone()).unwrap_or_else(|| "(none)".into());
            egui::ComboBox::from_id_salt("qc_live").selected_text(cur).show_ui(ui, |ui| {
                ui.selectable_value(&mut self.qc_live_gate, None, "(none)");
                let gates: Vec<(u32, String)> = self.gates.iter().map(|g| (g.id, g.name.clone())).collect();
                for (id, name) in gates { ui.selectable_value(&mut self.qc_live_gate, Some(id), name); }
            });
            ui.separator();
            if running {
                ui.add(egui::Spinner::new());
                if let Some((d, t)) = self.qc_progress { ui.label(format!("{}/{}", d, t)); }
                if ui.button(format!("{} Cancel", icon::X)).clicked() { self.cancel_qc(); }
            } else {
                if ui.button(format!("{} Run QC scan", icon::HEARTBEAT)).clicked() { self.run_qc(); }
                if !self.qc_rows.is_empty() && ui.button(format!("{} Export CSV", icon::EXPORT)).clicked() {
                    self.export_qc_csv();
                }
            }
        });
        ui.label(RichText::new(format!(
            "Flags: events <{} · viability <{:.0}% · flow-rate Δ>{:.0}% (clog) · off-scale >{:.0}%. \
             Pick a live/viable gate above for %viable.",
            QC_MIN_EVENTS, QC_MIN_VIABLE, QC_FLOW_DEV, QC_MARGIN_PCT)).small().weak());
        ui.separator();
        if self.qc_rows.is_empty() {
            ui.label(RichText::new("Run a scan to see per-tube quality.").color(Color32::GRAY));
            return;
        }
        let amber = Color32::from_rgb(220, 150, 50);
        let green = Color32::from_rgb(90, 180, 90);
        TableBuilder::new(ui).striped(true)
            .column(Column::auto().at_least(150.0))
            .column(Column::auto().at_least(64.0))
            .column(Column::auto().at_least(64.0))
            .column(Column::auto().at_least(74.0))
            .column(Column::auto().at_least(80.0))
            .column(Column::remainder().at_least(160.0))
            .header(20.0, |mut h| {
                for t in ["Sample", "Events", "%Viable", "Flow", "Off-scale", "Status"] {
                    h.col(|ui| { ui.strong(t); });
                }
            })
            .body(|mut body| {
                for r in &self.qc_rows {
                    body.row(20.0, |mut row| {
                        let bad = !r.flags.is_empty();
                        row.col(|ui| { ui.label(&r.name); });
                        row.col(|ui| {
                            let t = RichText::new(fmt_count(r.n_events));
                            ui.label(if r.n_events < QC_MIN_EVENTS { t.color(amber) } else { t });
                        });
                        row.col(|ui| {
                            ui.label(r.viable.map(|v| format!("{:.1}%", v)).unwrap_or_else(|| "—".into()));
                        });
                        row.col(|ui| {
                            if r.flow_bins.is_empty() {
                                ui.label(RichText::new("n/a").weak()).on_hover_text("no usable Time channel");
                            } else {
                                let flagged = r.flow_dev.map(|d| d > QC_FLOW_DEV).unwrap_or(false);
                                flow_sparkline(ui, &r.flow_bins, flagged).on_hover_text(format!(
                                    "flow-rate Δ {:.0}% over {} time bins (a dip = clog)",
                                    r.flow_dev.unwrap_or(0.0), r.flow_bins.len()));
                            }
                        });
                        row.col(|ui| {
                            ui.label(r.worst_margin.as_ref().map(|(_, m)| format!("{:.1}%", m)).unwrap_or_else(|| "—".into()));
                        });
                        row.col(|ui| {
                            if bad {
                                ui.label(RichText::new(format!("{} {}", icon::WARNING, r.flags.join("; "))).color(amber));
                            } else {
                                ui.label(RichText::new(format!("{} pass", icon::CHECK)).color(green));
                            }
                        });
                    });
                }
            });
    }

    pub(super) fn export_qc_csv(&mut self) {
        let Some(path) = rfd::FileDialog::new().add_filter("CSV", &["csv"])
            .set_file_name("qc.csv").save_file() else { return; };
        let esc = |x: &str| if x.contains(',') || x.contains('"') {
            format!("\"{}\"", x.replace('"', "\"\""))
        } else { x.to_string() };
        let mut s = String::from("group,sample,events,pct_viable,flow_dev_pct,offscale_pct,offscale_channel,flags\n");
        for r in &self.qc_rows {
            let v = r.viable.map(|v| format!("{:.2}", v)).unwrap_or_default();
            let fd = r.flow_dev.map(|d| format!("{:.2}", d)).unwrap_or_default();
            let (mc, mp) = r.worst_margin.clone()
                .map(|(c, m)| (c, format!("{:.2}", m))).unwrap_or_default();
            s.push_str(&format!("{},{},{},{},{},{},{},{}\n",
                esc(&r.group), esc(&r.name), r.n_events, v, fd, mp, esc(&mc), esc(&r.flags.join("; "))));
        }
        match std::fs::write(&path, s) {
            Ok(_) => self.status = format!("Wrote QC table → {}", path.display()),
            Err(e) => self.status = format!("QC export error: {}", e),
        }
    }
}

