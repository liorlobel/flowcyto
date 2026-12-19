//! Channel list, axis-transform pickers and manual axis limits.

use super::*;

impl FlowCytoApp {

    pub(super) fn ui_channels(&mut self, ui: &mut egui::Ui) {
        ui.heading("Channels");
        // Extract owned values so no immutable borrow of `self` is held across
        // the `&mut self` transform-combo calls below.
        let (names, n_events, has_spill) = match &self.fcs {
            Some(f) => (
                f.parameters.iter().map(|p| match &p.label {
                    Some(l) if !l.is_empty() => format!("{} ({})", p.name, l),
                    _ => p.name.clone(),
                }).collect::<Vec<String>>(),
                f.n_events,
                f.spillover_keyword().is_some(),
            ),
            None => { ui.label(RichText::new("No file loaded.").color(Color32::GRAY)); return; }
        };
        let n = names.len();

        let mut ch_changed = false;
        let mut tf_changed = false;

        // X axis
        ui.horizontal(|ui| {
            ui.label("X:");
            egui::ComboBox::from_id_salt("xch")
                .selected_text(names.get(self.x_ch).cloned().unwrap_or_default())
                .width(150.0)
                .show_ui(ui, |ui| {
                    for (i, nm) in names.iter().enumerate() {
                        ch_changed |= ui.selectable_value(&mut self.x_ch, i, nm).changed();
                    }
                });
        });
        tf_changed |= self.ui_transform_combo(ui, "xtf", self.x_ch);

        // Y axis
        ui.horizontal(|ui| {
            ui.label("Y:");
            egui::ComboBox::from_id_salt("ych")
                .selected_text(names.get(self.y_ch).cloned().unwrap_or_default())
                .width(150.0)
                .show_ui(ui, |ui| {
                    for (i, nm) in names.iter().enumerate() {
                        ch_changed |= ui.selectable_value(&mut self.y_ch, i, nm).changed();
                    }
                });
        });
        tf_changed |= self.ui_transform_combo(ui, "ytf", self.y_ch);

        // Apply the X channel's transform to every fluorescence channel at once —
        // saves setting Logicle/asinh one-by-one across a big panel.
        if ui.add(egui::Button::new(RichText::new(format!("{} X scale → all fluorescence", icon::ARROW_LINE_DOWN)).small()))
            .on_hover_text("Set every fluorescence channel's scale to match the current X channel")
            .clicked()
        {
            let tf = self.cur_tf(self.x_ch);
            if let Some(fcs) = &self.fcs {
                for i in crate::transform::fluorescence_indices(&fcs.parameters) {
                    if i < self.channel_tf.len() { self.channel_tf[i] = tf.clone(); }
                }
            }
            tf_changed = true;
        }

        ui.add_space(4.0);
        if let Some(p) = &self.file_path {
            ui.label(RichText::new(p.file_name().unwrap_or_default().to_string_lossy()).small());
        }
        ui.label(format!("{} events · {} ch", n_events, n));
        if has_spill {
            ui.label(RichText::new(format!("$SPILLOVER {}", icon::CHECK)).small().color(Color32::from_rgb(80, 180, 80)));
        }

        if ch_changed || tf_changed { self.needs_rescatter = true; }
    }

    /// Transform picker for one channel. Returns true if changed.
    pub(super) fn ui_transform_combo(&mut self, ui: &mut egui::Ui, id: &str, ch: usize) -> bool {
        let mut changed = false;
        let cur = self.cur_tf(ch);
        ui.horizontal(|ui| {
            ui.add_space(18.0);
            ui.label(RichText::new("scale:").small());
            egui::ComboBox::from_id_salt(id)
                .selected_text(cur.short_label())
                .width(110.0)
                .show_ui(ui, |ui| {
                    let opts = [
                        ("Linear", AxisTransform::Linear),
                        ("Log", AxisTransform::default_log()),
                        ("Asinh", AxisTransform::Asinh { cofactor: 150.0 }),
                        ("Logicle", AxisTransform::default_logicle()),
                    ];
                    for (lbl, tf) in opts {
                        let selected = cur.short_label() == lbl;
                        if ui.selectable_label(selected, lbl).clicked() && !selected {
                            if ch < self.channel_tf.len() { self.channel_tf[ch] = tf; }
                            changed = true;
                        }
                    }
                });
            // Cofactor editor for asinh
            if let AxisTransform::Asinh { cofactor } = self.cur_tf(ch) {
                let mut cf = cofactor;
                if ui.add(egui::DragValue::new(&mut cf).speed(5.0).range(1.0..=100000.0)).changed() {
                    if ch < self.channel_tf.len() { self.channel_tf[ch] = AxisTransform::Asinh { cofactor: cf }; }
                    changed = true;
                }
            }
        });
        changed
    }

    /// Compact per-axis scale picker for a grid cell. Edits the channel's shared
    /// transform (same one the left panel uses), so it updates everywhere.
    pub(super) fn grid_axis_scale(&mut self, ui: &mut egui::Ui, id: &str, ch: usize, width: f32) {
        let cur = self.cur_tf(ch);
        egui::ComboBox::from_id_salt(id).selected_text(cur.short_label()).width(width).show_ui(ui, |ui| {
            let opts = [
                ("Linear", AxisTransform::Linear),
                ("Log", AxisTransform::default_log()),
                ("Asinh", AxisTransform::Asinh { cofactor: 150.0 }),
                ("Logicle", AxisTransform::default_logicle()),
            ];
            for (lbl, tf) in opts {
                let selected = cur.short_label() == lbl;
                if ui.selectable_label(selected, lbl).clicked() && !selected && ch < self.channel_tf.len() {
                    self.channel_tf[ch] = tf;
                }
            }
        });
    }

    pub(super) fn ui_axis_limits(&mut self, ui: &mut egui::Ui) {
        ui.heading("Axis limits");
        ui.label(RichText::new("(data units; off = auto-fit)").small().color(Color32::GRAY));
        let mut changed = false;
        ui.horizontal(|ui| {
            changed |= ui.checkbox(&mut self.x_manual, "X").changed();
            ui.add_enabled(self.x_manual, egui::DragValue::new(&mut self.x_lo).prefix("min ").speed(100.0));
            ui.add_enabled(self.x_manual, egui::DragValue::new(&mut self.x_hi).prefix("max ").speed(100.0));
        });
        ui.horizontal(|ui| {
            changed |= ui.checkbox(&mut self.y_manual, "Y").changed();
            ui.add_enabled(self.y_manual, egui::DragValue::new(&mut self.y_lo).prefix("min ").speed(100.0));
            ui.add_enabled(self.y_manual, egui::DragValue::new(&mut self.y_hi).prefix("max ").speed(100.0));
        });
        let _ = changed; // bounds applied each frame in scatter_plot
    }
}

