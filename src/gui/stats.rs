//! Statistics tab: per-population table and CSV/XLSX export.

use super::*;

impl FlowCytoApp {

    // ── Stats table ───────────────────────────────────────────────────

    pub(super) fn stats_table(&mut self, ui: &mut egui::Ui) {
        if self.fcs.is_none() {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("Load a file to see statistics.").color(Color32::GRAY));
            });
            return;
        }

        // Stat channels = all except Time. Compute + cache lazily.
        let stat_channels: Vec<usize> = match &self.fcs {
            Some(fcs) => fcs.parameters.iter().enumerate()
                .filter(|(_, p)| !p.name.eq_ignore_ascii_case("Time"))
                .map(|(i, _)| i).collect(),
            None => return,
        };
        if self.pop_stats.is_none() {
            if let Some(fcs) = &self.fcs {
                // Match the buffer-length guard every other rebuild path uses, so a
                // short `compensated` (e.g. mid-load) can't index out of bounds.
                if self.compensated.len() >= fcs.n_events * fcs.n_params() {
                    self.pop_stats = Some(population_stats(
                        &self.compensated, &fcs.parameters, fcs.n_events, &self.gates, &stat_channels,
                    ));
                }
            }
        }
        let table = match &self.pop_stats { Some(t) => t, None => return };

        let stage = if self.do_compensate { "compensated" } else { "raw" };
        ui.horizontal(|ui| {
            ui.heading("Population statistics");
            ui.label(RichText::new(format!("· MFI = median on {} (linear) data", stage))
                .small().color(Color32::GRAY));
        });
        let mut do_export = false;
        let mut do_xlsx = false;
        let mut do_copy = false;
        ui.horizontal(|ui| {
            if ui.button(format!("{} Export CSV (tidy)", icon::EXPORT)).clicked() { do_export = true; }
            if ui.button(format!("{} Export XLSX", icon::EXPORT)).clicked() { do_xlsx = true; }
            if ui.button(format!("{} Copy (TSV)", icon::COPY)).on_hover_text("Copy the table as tab-separated text (paste into R/Excel)").clicked() { do_copy = true; }
            ui.label(RichText::new(format!("{} populations × {} channels", table.rows.len(), table.channels.len()))
                .small().color(Color32::GRAY));
        });
        if do_copy {
            let mut s = String::from("Population\tCount\t%Parent\t%Total");
            for ch in &table.channels { s.push_str(&format!("\tMFI {}", ch)); }
            s.push('\n');
            for r in &table.rows {
                s.push_str(&format!("{}\t{}\t{:.2}\t{:.2}", r.name, r.count, r.pct_parent, r.pct_total));
                for m in &r.medians { s.push_str(&format!("\t{}", fmt(*m))); }
                s.push('\n');
            }
            ui.output_mut(|o| o.copied_text = s);
            self.status = "Copied population stats to clipboard (TSV).".into();
        }
        ui.separator();

        egui::ScrollArea::both().show(ui, |ui| {
            egui::Grid::new("popstats_grid").striped(true).spacing([14.0, 4.0]).show(ui, |ui| {
                ui.label(RichText::new("Population").strong());
                ui.label(RichText::new("Count").strong());
                ui.label(RichText::new("%Parent").strong());
                ui.label(RichText::new("%Total").strong());
                for ch in &table.channels {
                    ui.label(RichText::new(format!("MFI {}", ch)).strong());
                }
                ui.end_row();

                for r in &table.rows {
                    let indent = "    ".repeat(r.depth);
                    ui.label(RichText::new(format!("{}{}", indent, r.name)).monospace());
                    ui.label(r.count.to_string());
                    ui.label(format!("{:.2}%", r.pct_parent));
                    ui.label(format!("{:.2}%", r.pct_total));
                    for &m in &r.medians {
                        ui.label(fmt(m));
                    }
                    ui.end_row();
                }
            });
        });

        if do_export {
            self.export_popstats_csv();
        }
        if do_xlsx {
            self.export_stats_xlsx();
        }
    }

    pub(super) fn export_popstats_csv(&mut self) {
        let table = match &self.pop_stats { Some(t) => t, None => return };
        let default = self.file_path.as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| format!("{}_popstats.csv", s.to_string_lossy()))
            .unwrap_or_else(|| "popstats.csv".into());
        let sample = self.file_path.as_ref()
            .and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "sample".into());
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("CSV", &["csv"]).set_file_name(default).save_file()
        {
            let mut s = String::new();
            s.push_str(LONG_CSV_HEADER);
            s.push('\n');
            append_long_csv(&mut s, &sample, table);
            self.status = match std::fs::write(&path, s) {
                Ok(_) => format!("Exported population stats → {}", path.display()),
                Err(e) => format!("Export error: {}", e),
            };
        }
    }
}

impl FlowCytoApp {

    pub(super) fn export_stats_xlsx(&mut self) {
        let table = match &self.pop_stats { Some(t) => t, None => return };
        if let Some(path) = rfd::FileDialog::new().add_filter("Excel", &["xlsx"]).set_file_name("popstats.xlsx").save_file() {
            use crate::xlsx::Cell;
            let headers = ["population", "parent", "depth", "count", "pct_parent", "pct_total", "channel", "median", "mean", "cv", "rsd"];
            let mut cells: Vec<Vec<Cell>> = Vec::new();
            for r in &table.rows {
                for (k, ch) in table.channels.iter().enumerate() {
                    cells.push(vec![
                        Cell::Text(r.name.clone()), Cell::Text(r.parent_name.clone()),
                        Cell::Num(r.depth as f64), Cell::Num(r.count as f64), Cell::Num(r.pct_parent), Cell::Num(r.pct_total),
                        Cell::Text(ch.clone()), Cell::Num(r.medians[k]), Cell::Num(r.means[k]), Cell::Num(r.cvs[k]), Cell::Num(r.rsds[k]),
                    ]);
                }
            }
            let np = table.rows.len();
            self.status = match crate::xlsx::sheet_bytes("Population stats", &headers, &cells).and_then(|b| std::fs::write(&path, b).map_err(|e| e.to_string())) {
                Ok(_) => format!("Exported stats ({} populations) → {}", np, path.display()),
                Err(e) => format!("XLSX export error: {}", e),
            };
        }
    }
}

