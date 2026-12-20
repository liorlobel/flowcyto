//! Gate tree, numeric inspector, drawing tools, gate import/export.

use super::*;

impl FlowCytoApp {

    pub(super) fn ui_gates(&mut self, ui: &mut egui::Ui) {
        ui.heading("Gates");
        // "Gate from here" breadcrumb: which population the plot is restricted to.
        {
            let path = self.population_path(self.active_pop);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Viewing:").small());
                if ui.small_button("All events").clicked() {
                    self.active_pop = None; self.scatter = None;
                }
                for (id, nm) in &path {
                    ui.label(RichText::new("›").small().color(Color32::GRAY));
                    if ui.small_button(nm).clicked() {
                        self.active_pop = Some(*id); self.new_gate_parent = Some(*id); self.scatter = None;
                    }
                }
                if self.active_pop.is_some() {
                    ui.separator();
                    if ui.checkbox(&mut self.backgate, "backgate").changed() { self.scatter = None; }
                }
            });
        }
        if self.fcs.is_none() {
            ui.label(RichText::new("Load a file to gate.").color(Color32::GRAY));
            return;
        }

        // Draw-mode buttons
        ui.horizontal(|ui| {
            self.draw_btn(ui, DrawMode::Rect, &format!("{} Rect", icon::RECTANGLE));
            self.draw_btn(ui, DrawMode::Ellipse, &format!("{} Ellipse", icon::CIRCLE));
            self.draw_btn(ui, DrawMode::Polygon, &format!("{} Polygon", icon::POLYGON));
            self.draw_btn(ui, DrawMode::Quadrant, &format!("{} Quad", icon::CROSSHAIR_SIMPLE));
            self.draw_btn(ui, DrawMode::Edit, &format!("{} Edit", icon::PENCIL_SIMPLE));
        });
        ui.horizontal(|ui| {
            if ui.button(format!("{} Suggest singlets", icon::MAGIC_WAND))
                .on_hover_text("Fit a diagonal FSC-A × FSC-H singlet band (a starting suggestion to review)")
                .clicked() { self.suggest_singlets(); }
            if ui.button(format!("{} Auto-threshold X", icon::MAGIC_WAND))
                .on_hover_text("Split the current X channel at its density valley (a suggestion to review)")
                .clicked() { self.auto_threshold(); }
        });
        let mod_key = if cfg!(target_os = "macos") { "⌘" } else { "Ctrl" };
        if ui.small_button(format!(
                "{} keys: R/E/P/Q draw · G edit · V/Esc nav · {}Z undo · 1–7 tabs · F1 all shortcuts",
                icon::KEYBOARD, mod_key))
            .on_hover_text("Click (or press F1) to see every keyboard shortcut").clicked()
        {
            self.show_help = true;
        }
        if self.draw_mode != DrawMode::Navigate {
            ui.horizontal(|ui| {
                let hint = match self.draw_mode {
                    DrawMode::Polygon => "click to add points · close: click the green dot, double-click, or Finish",
                    DrawMode::Quadrant => "click to set the quadrant center",
                    DrawMode::Edit => "select a gate (■): drag handles to resize, body to move, outer handle to rotate",
                    _ => "drag on plot",
                };
                ui.label(RichText::new(format!("{} {}", icon::PENCIL_SIMPLE, hint)).color(Color32::from_rgb(220, 170, 0)).small());
                if self.draw_mode == DrawMode::Polygon && self.poly_vertices.len() >= 3
                    && ui.small_button("Finish").clicked()
                {
                    self.finish_polygon();
                }
                if ui.small_button("Cancel").clicked() {
                    self.draw_mode = DrawMode::Navigate;
                    self.drag_start = None; self.drag_current = None; self.poly_vertices.clear();
                }
            });
        }

        // Parent selector for next gate
        let gate_names: Vec<(u32, String)> = self.gates.iter().map(|g| (g.id, g.name.clone())).collect();
        ui.horizontal(|ui| {
            ui.label(RichText::new("New gate parent:").small());
            let sel = self.new_gate_parent
                .and_then(|pid| gate_names.iter().find(|(id, _)| *id == pid).map(|(_, n)| n.clone()))
                .unwrap_or_else(|| "All events".into());
            egui::ComboBox::from_id_salt("parentsel").selected_text(sel).width(140.0).show_ui(ui, |ui| {
                ui.selectable_value(&mut self.new_gate_parent, None, "All events");
                for (id, nm) in &gate_names {
                    ui.selectable_value(&mut self.new_gate_parent, Some(*id), nm);
                }
            });
        });

        // Undo / redo
        ui.horizontal(|ui| {
            if ui.add_enabled(!self.undo_stack.is_empty(), egui::Button::new(format!("{} Undo", icon::ARROW_ARC_LEFT)))
                .on_hover_text("Undo gate change (Ctrl/Cmd+Z)").clicked() { self.undo(); }
            if ui.add_enabled(!self.redo_stack.is_empty(), egui::Button::new(format!("{} Redo", icon::ARROW_ARC_RIGHT)))
                .on_hover_text("Redo (Ctrl/Cmd+Shift+Z)").clicked() { self.redo(); }
        });

        // Save / load
        ui.horizontal(|ui| {
            if ui.button(format!("{} Save", icon::FLOPPY_DISK)).clicked() { self.save_gates(); }
            if ui.button(format!("{} Load", icon::FOLDER_OPEN))
                .on_hover_text("Load gates from JSON or Gating-ML 2.0 XML").clicked()
            { self.load_gates(); }
            if ui.button(format!("{} Gating-ML", icon::EXPORT))
                .on_hover_text("Export gates to Gating-ML 2.0 XML (flowCore/CytoML/FlowKit interop)").clicked()
            { self.export_gatingml(); }
        });

        // Boolean (AND/OR/NOT) gate builder.
        if !self.gates.is_empty() {
            let gate_list: Vec<(u32, String)> = self.gates.iter().map(|g| (g.id, g.name.clone())).collect();
            let mut create_bool = false;
            egui::CollapsingHeader::new(format!("{} Boolean gate", icon::PLUS)).id_salt("bool_builder").show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Op:");
                    ui.selectable_value(&mut self.bool_op, BoolOp::And, "AND");
                    ui.selectable_value(&mut self.bool_op, BoolOp::Or, "OR");
                    ui.selectable_value(&mut self.bool_op, BoolOp::Not, "NOT");
                });
                for (id, name) in &gate_list {
                    let mut on = self.bool_refs.contains(id);
                    if ui.checkbox(&mut on, name).changed() {
                        if on { self.bool_refs.insert(*id); } else { self.bool_refs.remove(id); }
                    }
                }
                let hint = if self.bool_op == BoolOp::Not { "(pick exactly 1)" } else { "(pick 2+)" };
                ui.horizontal(|ui| {
                    if ui.button("Create").clicked() { create_bool = true; }
                    ui.label(RichText::new(hint).small().color(Color32::GRAY));
                });
            });
            if create_bool {
                let refs: Vec<u32> = gate_list.iter().map(|(id, _)| *id).filter(|id| self.bool_refs.contains(id)).collect();
                self.commit_boolean(self.bool_op, refs);
                self.bool_refs.clear();
            }
        }

        ui.separator();

        // Hierarchical gate list (depth-first).
        let order = crate::gating::gate_tree_order(&self.gates);
        let mut to_delete: Option<u32> = None;
        let mut reparent: Option<(u32, Option<u32>)> = None;
        let mut zoom_to: Option<u32> = None;
        let mut export_gid: Option<u32> = None;
        for (gid, depth) in order {
            let idx = match self.gates.iter().position(|g| g.id == gid) { Some(i) => i, None => continue };
            let (color, _) = gate_color(gid);
            let (n_in, n_parent) = self.gate_counts.get(&gid).copied().unwrap_or((0, 0));
            let pct_par = if n_parent > 0 { 100.0 * n_in as f64 / n_parent as f64 } else { 0.0 };
            let (name, shape_lbl, xch, ych, is_bool) = {
                let g = &self.gates[idx];
                (g.name.clone(), shape_label(&g.shape), g.x_channel.clone(), g.y_channel.clone(),
                 matches!(g.shape, GateShape::Boolean { .. }))
            };

            ui.horizontal(|ui| {
                ui.add_space(depth as f32 * 14.0);
                let sel = self.selected_gate == Some(gid);
                if ui.selectable_label(sel, RichText::new("■").color(color)).clicked() {
                    self.selected_gate = if sel { None } else { Some(gid) };
                }
                let mut nm = name.clone();
                if ui.add(egui::TextEdit::singleline(&mut nm).desired_width(96.0)).changed() {
                    self.gates[idx].name = nm;
                }
                if ui.small_button("▶").on_hover_text("gate from here (plot only this population)").clicked() {
                    self.active_pop = Some(gid); self.new_gate_parent = Some(gid); self.scatter = None;
                }
                let hidden = self.scatter_hidden.contains(&gid);
                if ui.small_button(if hidden { icon::EYE_SLASH } else { icon::EYE })
                    .on_hover_text("show / hide this gate's outline on the plot").clicked()
                {
                    if hidden { self.scatter_hidden.remove(&gid); } else { self.scatter_hidden.insert(gid); }
                }
                if ui.small_button(icon::MAGNIFYING_GLASS_PLUS).on_hover_text("zoom the plot to this gate").clicked() { zoom_to = Some(gid); }
                if ui.small_button(icon::TRASH).clicked() { to_delete = Some(gid); }
            });
            ui.horizontal(|ui| {
                ui.add_space(depth as f32 * 14.0 + 16.0);
                let detail = if is_bool {
                    format!("{} · {}/{} ({:.1}%)", shape_lbl, n_in, n_parent, pct_par)
                } else {
                    format!("{} · {}×{} · {}/{} ({:.1}%)", shape_lbl, xch, ych, n_in, n_parent, pct_par)
                };
                ui.label(RichText::new(detail).small().color(Color32::GRAY));
            });
            // Reparent combo
            ui.horizontal(|ui| {
                ui.add_space(depth as f32 * 14.0 + 16.0);
                ui.label(RichText::new("parent:").small());
                let cur_parent_name = self.gates[idx].parent
                    .and_then(|pid| self.gates.iter().find(|g| g.id == pid).map(|g| g.name.clone()))
                    .unwrap_or_else(|| "All".into());
                egui::ComboBox::from_id_salt(format!("rep{}", gid))
                    .selected_text(cur_parent_name).width(120.0).show_ui(ui, |ui| {
                        if ui.selectable_label(false, "All events").clicked() {
                            reparent = Some((gid, None));
                        }
                        for g in &self.gates {
                            if g.id == gid { continue; }
                            if ui.selectable_label(false, &g.name).clicked() {
                                reparent = Some((gid, Some(g.id)));
                            }
                        }
                    });
            });

            // Numeric inspector for the selected gate (bounds edited in DATA units).
            if self.selected_gate == Some(gid) {
                // Snapshot the pre-edit tree so a drag on any field is undoable.
                let before = self.gates.clone();
                let xt = self.gates[idx].x_transform.compile();
                let yt = self.gates[idx].y_transform.compile();
                let ind = depth as f32 * 14.0 + 16.0;
                let quad_group = self.gates[idx].quad_group;
                if let Some(group) = quad_group {
                    // Linked quadrant: one center editor drives all four rectangles.
                    if let Some((cx, cy)) = self.quadrant_center(group) {
                        let mut dx = xt.inverse(cx);
                        let mut dy = yt.inverse(cy);
                        let (mut q_changed, mut q_started) = (false, false);
                        ui.horizontal(|ui| { ui.add_space(ind); ui.label(RichText::new("quad center x").small());
                            let r = ui.add(egui::DragValue::new(&mut dx).speed(10.0));
                            if r.drag_started() { q_started = true; }
                            if r.changed() { q_changed = true; } });
                        ui.horizontal(|ui| { ui.add_space(ind); ui.label(RichText::new("quad center y").small());
                            let r = ui.add(egui::DragValue::new(&mut dy).speed(10.0));
                            if r.drag_started() { q_started = true; }
                            if r.changed() { q_changed = true; } });
                        ui.horizontal(|ui| { ui.add_space(ind);
                            ui.label(RichText::new("linked quadrant — moves all 4").small().color(Color32::GRAY)); });
                        if q_started { self.push_undo_state(before); }
                        if q_changed {
                            self.set_quadrant_center(group, xt.forward(dx), yt.forward(dy));
                            self.needs_regate = true;
                            if self.active_pop.is_some() { self.scatter = None; }
                        }
                    }
                } else {
                    let mut changed = false;
                    let mut started = false;
                    // (changed, drag_started) for a DragValue editing a data-unit field.
                    let row = |ui: &mut egui::Ui, lab: &str, disp: &mut f64, t: &CompiledTransform| -> (bool, bool) {
                        let mut v = t.inverse(*disp);
                        let (mut ch, mut st) = (false, false);
                        ui.horizontal(|ui| {
                            ui.add_space(ind);
                            ui.label(RichText::new(lab).small());
                            let resp = ui.add(egui::DragValue::new(&mut v).speed(10.0));
                            if resp.drag_started() { st = true; }
                            if resp.changed() { *disp = t.forward(v); ch = true; }
                        });
                        (ch, st)
                    };
                    macro_rules! apply { ($e:expr) => {{ let (c, s) = $e; changed |= c; started |= s; }} }
                    match &mut self.gates[idx].shape {
                        GateShape::Rect { x_min, x_max, y_min, y_max } => {
                            apply!(row(ui, "x min", x_min, &xt)); apply!(row(ui, "x max", x_max, &xt));
                            apply!(row(ui, "y min", y_min, &yt)); apply!(row(ui, "y max", y_max, &yt));
                        }
                        GateShape::Range { x_min, x_max } => {
                            apply!(row(ui, "min", x_min, &xt)); apply!(row(ui, "max", x_max, &xt));
                        }
                        GateShape::Ellipse { cx, cy, rx, ry, angle } => {
                            apply!(row(ui, "center x", cx, &xt)); apply!(row(ui, "center y", cy, &yt));
                            // radii are in display units; edit directly
                            ui.horizontal(|ui| { ui.add_space(ind); ui.label(RichText::new("radius x (disp)").small());
                                let r = ui.add(egui::DragValue::new(rx).speed(0.01));
                                if r.drag_started() { started = true; }
                                if r.changed() { changed = true; } });
                            ui.horizontal(|ui| { ui.add_space(ind); ui.label(RichText::new("radius y (disp)").small());
                                let r = ui.add(egui::DragValue::new(ry).speed(0.01));
                                if r.drag_started() { started = true; }
                                if r.changed() { changed = true; } });
                            // rotation in degrees (stored as radians)
                            let mut deg = angle.to_degrees();
                            ui.horizontal(|ui| { ui.add_space(ind); ui.label(RichText::new("rotation (°)").small());
                                let r = ui.add(egui::DragValue::new(&mut deg).speed(1.0).range(-180.0..=180.0));
                                if r.drag_started() { started = true; }
                                if r.changed() { *angle = deg.to_radians(); changed = true; } });
                        }
                        GateShape::Polygon { .. } => {
                            ui.horizontal(|ui| { ui.add_space(ind);
                                ui.label(RichText::new("polygon — redraw to change").small().color(Color32::GRAY)); });
                        }
                        GateShape::Boolean { .. } => {
                            ui.horizontal(|ui| { ui.add_space(ind);
                                ui.label(RichText::new("boolean gate — delete & recreate to change").small().color(Color32::GRAY)); });
                        }
                    }
                    if started { self.push_undo_state(before); }
                    if changed { self.needs_regate = true; }
                }
                ui.horizontal(|ui| {
                    ui.add_space(ind);
                    if ui.button(format!("{} Export events → .fcs", icon::EXPORT))
                        .on_hover_text("Write this population's events to a new FCS file").clicked()
                    { export_gid = Some(gid); }
                });
            }
            ui.separator();
        }

        if let Some(gid) = zoom_to { self.zoom_to_gate(gid); }
        if let Some(gid) = export_gid { self.export_gated_fcs(gid); }
        if let Some(gid) = to_delete {
            self.push_undo();
            // Re-parent children of the deleted gate to its parent (avoid orphans).
            let parent_of = self.gates.iter().find(|g| g.id == gid).and_then(|g| g.parent);
            for g in &mut self.gates {
                if g.parent == Some(gid) { g.parent = parent_of; }
                // Drop the deleted gate from any boolean combination that referenced it.
                if let GateShape::Boolean { refs, .. } = &mut g.shape { refs.retain(|r| *r != gid); }
            }
            self.gates.retain(|g| g.id != gid);
            self.bool_refs.remove(&gid);
            if self.new_gate_parent == Some(gid) { self.new_gate_parent = parent_of; }
            if self.hist_sample_pop == Some(gid) { self.hist_sample_pop = None; self.hist_cache = None; }
            if self.qc_live_gate == Some(gid) { self.qc_live_gate = None; }
            if self.selected_gate == Some(gid) { self.selected_gate = None; }
            if self.active_pop == Some(gid) { self.active_pop = parent_of; self.scatter = None; }
            self.hist_hidden.remove(&gid);
            self.needs_regate = true;
        }
        if let Some((gid, new_parent)) = reparent {
            if !self.would_cycle(gid, new_parent) {
                self.push_undo();
                if let Some(g) = self.gates.iter_mut().find(|g| g.id == gid) { g.parent = new_parent; }
                self.needs_regate = true;
            } else {
                self.status = "Cannot set parent: would create a cycle".into();
            }
        }
    }

    pub(super) fn draw_btn(&mut self, ui: &mut egui::Ui, mode: DrawMode, label: &str) {
        let active = self.draw_mode == mode;
        let txt = if active { RichText::new(label).color(Color32::from_rgb(220, 170, 0)) } else { RichText::new(label) };
        if ui.selectable_label(active, txt).clicked() {
            self.draw_mode = if active { DrawMode::Navigate } else { mode };
            self.drag_start = None; self.drag_current = None; self.poly_vertices.clear();
        }
    }

    /// Shared (display-coord) center of a quadrant group, read from any member.
    pub(super) fn quadrant_center(&self, group: u32) -> Option<(f64, f64)> {
        const HALF: f64 = 5.0e11;
        for g in &self.gates {
            if g.quad_group == Some(group) {
                if let GateShape::Rect { x_min, x_max, y_min, y_max } = &g.shape {
                    let cx = if *x_min > -HALF { *x_min } else { *x_max };
                    let cy = if *y_min > -HALF { *y_min } else { *y_max };
                    return Some((cx, cy));
                }
            }
        }
        None
    }

    /// Move a whole quadrant group's shared center (display coords) — all four
    /// rectangles update together.
    pub(super) fn set_quadrant_center(&mut self, group: u32, cx: f64, cy: f64) {
        const HALF: f64 = 5.0e11;
        for g in &mut self.gates {
            if g.quad_group == Some(group) {
                if let GateShape::Rect { x_min, x_max, y_min, y_max } = &mut g.shape {
                    if *x_min > -HALF { *x_min = cx; } else if *x_max < HALF { *x_max = cx; }
                    if *y_min > -HALF { *y_min = cy; } else if *y_max < HALF { *y_max = cy; }
                }
            }
        }
    }

    pub(super) fn would_cycle(&self, gid: u32, new_parent: Option<u32>) -> bool {
        let mut cur = new_parent;
        let mut guard = 0;
        while let Some(id) = cur {
            if id == gid { return true; }
            guard += 1; if guard > 1000 { return true; }
            cur = self.gates.iter().find(|g| g.id == id).and_then(|g| g.parent);
        }
        false
    }

    pub(super) fn save_gates(&mut self) {
        if self.gates.is_empty() { self.status = "No gates to save.".into(); return; }
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("JSON", &["json"]).set_file_name("gates.json").save_file()
        {
            match serde_json::to_string_pretty(&self.gates).map_err(|e| e.to_string())
                .and_then(|s| std::fs::write(&path, s).map_err(|e| e.to_string()))
            {
                Ok(_) => self.status = format!("Saved {} gates → {}", self.gates.len(), path.display()),
                Err(e) => self.status = format!("Save error: {}", e),
            }
        }
    }

    /// Export the gate tree to Gating-ML 2.0 XML (interoperates with flowCore/CytoML,
    /// FlowKit, …). Validated: a flowcyto-exported file, re-read by FlowKit, reproduces
    /// flowcyto's population counts exactly (linear + asinh gates, full hierarchy).
    pub(super) fn export_gatingml(&mut self) {
        if self.gates.is_empty() { self.status = "No gates to export.".into(); return; }
        let comp_channels: Vec<String> = self.fcs.as_ref()
            .and_then(|f| f.spillover_keyword())
            .and_then(|kw| crate::compensation::parse_spillover(kw).ok())
            .map(|(ch, _)| ch)
            .unwrap_or_default();
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Gating-ML", &["xml"]).set_file_name("gates.xml").save_file()
        {
            let (xml, warnings) = crate::gatingml::to_gating_ml(&self.gates, &comp_channels, self.do_compensate);
            match std::fs::write(&path, xml).map_err(|e| e.to_string()) {
                Ok(_) => {
                    let mut s = format!("Exported {} gate(s) → {} (Gating-ML 2.0)", self.gates.len(), path.display());
                    if self.spill_override.is_some() {
                        s.push_str(" · note: compensation references the file's $SPILLOVER, not the in-app override");
                    }
                    if !warnings.is_empty() { s.push_str(&format!(" · ⚠ {}", warnings.join("; "))); }
                    self.status = s;
                }
                Err(e) => self.status = format!("Gating-ML export error: {}", e),
            }
        }
    }

    pub(super) fn load_gates(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Gates", &["json"])
            .add_filter("Gating-ML", &["xml"])
            .pick_file()
        else { return; };
        let is_xml = path.extension().and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("xml"));
        if is_xml {
            // Gating-ML import: channels must match the open file's parameters.
            let channels: Vec<String> = match &self.fcs {
                Some(f) => f.parameters.iter().map(|p| p.name.clone()).collect(),
                None => {
                    self.status = "Open the FCS file first — imported gate channels must match its parameters.".into();
                    return;
                }
            };
            match std::fs::read_to_string(&path).map_err(|e| e.to_string())
                .and_then(|s| crate::gatingml::from_gating_ml(&s, &channels))
            {
                Ok((gates, warnings)) => {
                    self.push_undo();
                    self.next_gate_id = gates.iter().map(|g| g.id).max().unwrap_or(0) + 1;
                    self.gates = gates;
                    self.new_gate_parent = None;
                    self.needs_regate = true;
                    let mut s = format!("Imported {} gate(s) from {} (Gating-ML 2.0)", self.gates.len(), path.display());
                    if self.spill_override.is_some() {
                        s.push_str(" · note: imported gates apply to the in-app compensated data");
                    }
                    if !warnings.is_empty() { s.push_str(&format!(" · ⚠ {}", warnings.join("; "))); }
                    self.status = s;
                }
                Err(e) => self.status = format!("Gating-ML import error: {}", e),
            }
            return;
        }
        match std::fs::read_to_string(&path).map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str::<Vec<Gate>>(&s).map_err(|e| e.to_string()))
        {
            Ok(gates) => {
                self.push_undo();
                self.next_gate_id = gates.iter().map(|g| g.id).max().unwrap_or(0) + 1;
                self.gates = gates;
                self.new_gate_parent = None;
                self.needs_regate = true;
                self.status = format!("Loaded {} gates from {}", self.gates.len(), path.display());
            }
            Err(e) => self.status = format!("Load error: {}", e),
        }
    }
}

