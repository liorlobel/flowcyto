//! Titration tab: stain index across a dilution series.

use super::*;

impl FlowCytoApp {

    /// Titration tab — per-sample stain index across a dilution series. A pure view over
    /// the batch population-stats tables (run a batch first): for the chosen channel,
    /// SI = (MFI⁺ − MFI⁻)/(2·rSD⁻) using the user's positive and negative populations.
    pub(super) fn titration_view(&mut self, ui: &mut egui::Ui) {
        ui.heading(format!("{} Titration", icon::DROP));
        ui.label(RichText::new("Stain index across a dilution series. Tag each sample with its antibody concentration (Samples panel), run a batch, then pick the channel and its positive/negative populations — the highest stain index is the optimal amount.")
            .small().color(Color32::GRAY));
        ui.separator();

        // Titration reads the batch results.
        let have_batch = self.batch.as_ref().map(|b| !b.tables.is_empty()).unwrap_or(false);
        if !have_batch {
            let running = self.batch_rx.is_some();
            ui.label(RichText::new("No batch results yet — titration reads the per-sample population stats.").color(Color32::GRAY));
            if ui.add_enabled(!running, egui::Button::new(format!("{} Run batch over all samples", icon::STACK))).clicked() {
                self.run_batch();
            }
            if let Some((done, total)) = self.batch_progress {
                let frac = if total > 0 { done as f32 / total as f32 } else { 0.0 };
                ui.add(egui::ProgressBar::new(frac).show_percentage().text(format!("{}/{}", done, total)));
            }
            return;
        }

        // Channel union + gate options as owned data, so the mutating combos below don't
        // also borrow self.batch / self.gates.
        let channels: Vec<String> = {
            let mut v: Vec<String> = Vec::new();
            if let Some(b) = &self.batch {
                for (_, _, t) in &b.tables {
                    for c in &t.channels {
                        if !v.iter().any(|x| x.eq_ignore_ascii_case(c)) { v.push(c.clone()); }
                    }
                }
            }
            v
        };
        if channels.is_empty() { ui.label("No channels in the batch results."); return; }
        let gate_opts: Vec<(u32, String)> = self.gates.iter().map(|g| (g.id, g.name.clone())).collect();
        let ci = self.titration_channel.min(channels.len() - 1);
        let pos_disp = self.titration_pos.and_then(|id| gate_opts.iter().find(|(gid, _)| *gid == id))
            .map(|(_, n)| n.clone()).unwrap_or_else(|| "(pick a gate)".into());
        let neg_disp = self.titration_neg.and_then(|id| gate_opts.iter().find(|(gid, _)| *gid == id))
            .map(|(_, n)| n.clone()).unwrap_or_else(|| "All events (rough)".into());

        ui.horizontal(|ui| {
            ui.label("Channel:");
            egui::ComboBox::from_id_salt("titr_ch").selected_text(&channels[ci]).show_ui(ui, |ui| {
                for (i, c) in channels.iter().enumerate() { ui.selectable_value(&mut self.titration_channel, i, c); }
            });
            ui.separator();
            ui.label("Positive:");
            egui::ComboBox::from_id_salt("titr_pos").selected_text(pos_disp).show_ui(ui, |ui| {
                for (id, name) in &gate_opts { ui.selectable_value(&mut self.titration_pos, Some(*id), name); }
            });
            ui.label("Negative:");
            egui::ComboBox::from_id_salt("titr_neg").selected_text(neg_disp).show_ui(ui, |ui| {
                ui.selectable_value(&mut self.titration_neg, None, "All events (rough)");
                for (id, name) in &gate_opts { ui.selectable_value(&mut self.titration_neg, Some(*id), name); }
            });
            ui.separator();
            ui.checkbox(&mut self.titration_logx, "log dose");
        });

        // Need a positive population to compute the stain index.
        let pos_name = match self.titration_pos.and_then(|id| gate_opts.iter().find(|(gid, _)| *gid == id)) {
            Some((_, n)) => n.clone(),
            None => {
                ui.label(RichText::new("Pick the positive population to compute the stain index.").color(Color32::from_rgb(220, 170, 60)));
                return;
            }
        };
        let neg_name = self.titration_neg.and_then(|id| gate_opts.iter().find(|(gid, _)| *gid == id))
            .map(|(_, n)| n.clone()).unwrap_or_else(|| "All events".into());
        let channel = channels[ci].clone();

        // Pure compute — returns owned rows, so no borrow on self.batch is held after.
        let rows = match &self.batch {
            Some(b) => crate::titration::titration_rows(&b.tables, &channel, &pos_name, &neg_name),
            None => return,
        };

        ui.horizontal(|ui| {
            if ui.button(format!("{} Export CSV", icon::EXPORT)).clicked() { self.export_titration_csv(&rows); }
            if ui.button(format!("{} Export XLSX", icon::EXPORT)).clicked() { self.export_titration_xlsx(&channel, &rows); }
            if self.titration_neg.is_none() {
                ui.label(RichText::new("negative = All events (rough; gate a real negative for accuracy)").small().color(Color32::from_rgb(220, 170, 60)));
            }
        });
        ui.label(RichText::new(format!("Stain index = (MFI⁺ − MFI⁻) / (2 · rSD⁻) on {} · rSD = robust SD of the negative", channel))
            .small().color(Color32::GRAY));

        let best = rows.iter().enumerate().filter(|(_, r)| r.si.is_finite())
            .max_by(|a, b| a.1.si.partial_cmp(&b.1.si).unwrap_or(std::cmp::Ordering::Equal)).map(|(i, _)| i);
        let teal = Color32::from_rgb(38, 162, 156);
        let num = |ui: &mut egui::Ui, s: String, hl: bool| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if hl { ui.monospace(RichText::new(s).strong().color(teal)); } else { ui.monospace(s); }
            });
        };
        TableBuilder::new(ui)
            .striped(true).resizable(true)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::auto().at_least(120.0).clip(true))
            .column(Column::auto().at_least(70.0))
            .column(Column::auto().at_least(60.0))
            .column(Column::auto().at_least(80.0))
            .column(Column::auto().at_least(80.0))
            .column(Column::auto().at_least(70.0))
            .column(Column::remainder().at_least(80.0))
            .header(22.0, |mut h| {
                for t in ["Sample", "Conc", "% Pos", "MFI⁺", "MFI⁻", "rSD⁻", "Stain index"] {
                    h.col(|ui| { ui.strong(t); });
                }
            })
            .body(|body| {
                body.rows(20.0, rows.len(), |mut row| {
                    let i = row.index();
                    let r = &rows[i];
                    let hl = Some(i) == best;
                    row.col(|ui| { let t = RichText::new(&r.sample); ui.label(if hl { t.strong().color(teal) } else { t }); });
                    row.col(|ui| num(ui, r.conc.map(fmt).unwrap_or_else(|| r.group.clone()), hl));
                    row.col(|ui| num(ui, if r.pct_pos.is_finite() { format!("{:.1}%", r.pct_pos) } else { "NA".into() }, hl));
                    row.col(|ui| num(ui, fmt(r.mfi_pos), hl));
                    row.col(|ui| num(ui, fmt(r.mfi_neg), hl));
                    row.col(|ui| num(ui, fmt(r.rsd_neg), hl));
                    row.col(|ui| num(ui, if r.si.is_finite() { format!("{:.2}", r.si) } else { "NA".into() }, hl));
                });
            });

        // Stain index vs concentration — only samples with a numeric concentration tag
        // (and, in log mode, a positive one); others have no real place on the dose axis.
        ui.separator();
        let logx = self.titration_logx;
        let xof = |conc: Option<f64>| -> Option<f64> {
            let c = conc?;
            if logx { (c > 0.0).then(|| c.log10()) } else { Some(c) }
        };
        let mut pts: Vec<[f64; 2]> = rows.iter()
            .filter(|r| r.si.is_finite())
            .filter_map(|r| xof(r.conc).map(|x| [x, r.si]))
            .collect();
        if pts.is_empty() {
            ui.label(RichText::new("Nothing to plot — tag samples with a numeric concentration (positive, for the log axis) and a finite stain index.").small().color(Color32::GRAY));
        } else {
            pts.sort_by(|a, b| a[0].partial_cmp(&b[0]).unwrap_or(std::cmp::Ordering::Equal));
            let xlab = if logx { "log10(concentration)" } else { "concentration" };
            Plot::new("titration_plot").height(240.0).allow_scroll(false)
                .x_axis_label(xlab).y_axis_label("stain index")
                .show(ui, |pu| {
                    pu.line(Line::new("fit", PlotPoints::new(pts.clone())).color(teal).width(1.5_f32));
                    pu.points(Points::new("points", PlotPoints::new(pts)).radius(4.0_f32).color(teal));
                    if let Some(bp) = best.and_then(|bi| xof(rows[bi].conc).map(|x| [x, rows[bi].si])) {
                        pu.points(Points::new("breakpoint", PlotPoints::new(vec![bp]))
                            .radius(7.0_f32).color(Color32::from_rgb(240, 190, 40)));
                    }
                });
        }
    }

    pub(super) fn export_titration_csv(&mut self, rows: &[crate::titration::TitrationRow]) {
        if let Some(path) = rfd::FileDialog::new().add_filter("CSV", &["csv"]).set_file_name("titration.csv").save_file() {
            let esc = |s: &str| if s.contains(',') || s.contains('"') { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() };
            let n4 = |v: f64| if v.is_finite() { format!("{:.4}", v) } else { "NA".to_string() };
            let mut s = String::from("group,sample,concentration,pct_positive,mfi_pos,mfi_neg,rsd_neg,stain_index\n");
            for r in rows {
                s.push_str(&format!("{},{},{},{},{},{},{},{}\n",
                    esc(&r.group), esc(&r.sample), r.conc.map(|c| c.to_string()).unwrap_or_default(),
                    n4(r.pct_pos), n4(r.mfi_pos), n4(r.mfi_neg), n4(r.rsd_neg), n4(r.si)));
            }
            self.status = match std::fs::write(&path, s) {
                Ok(_) => format!("Exported titration ({} samples) → {}", rows.len(), path.display()),
                Err(e) => format!("Export error: {}", e),
            };
        }
    }

    pub(super) fn export_titration_xlsx(&mut self, channel: &str, rows: &[crate::titration::TitrationRow]) {
        if let Some(path) = rfd::FileDialog::new().add_filter("Excel", &["xlsx"]).set_file_name("titration.xlsx").save_file() {
            use crate::xlsx::Cell;
            let mfi_pos_hdr = format!("mfi_pos ({})", channel);
            let headers: Vec<&str> = vec!["group", "sample", "concentration", "pct_positive", &mfi_pos_hdr, "mfi_neg", "rsd_neg", "stain_index"];
            let cells: Vec<Vec<Cell>> = rows.iter().map(|r| vec![
                Cell::Text(r.group.clone()), Cell::Text(r.sample.clone()),
                r.conc.map(Cell::Num).unwrap_or_else(|| Cell::Text(String::new())), // blank, keep the column numeric
                Cell::Num(r.pct_pos), Cell::Num(r.mfi_pos), Cell::Num(r.mfi_neg), Cell::Num(r.rsd_neg), Cell::Num(r.si),
            ]).collect();
            self.status = match crate::xlsx::sheet_bytes("Titration", &headers, &cells).and_then(|b| std::fs::write(&path, b).map_err(|e| e.to_string())) {
                Ok(_) => format!("Exported titration → {}", path.display()),
                Err(e) => format!("XLSX export error: {}", e),
            };
        }
    }
}

