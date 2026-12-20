//! Top bar, side panels, sample list, keyboard shortcuts, help, update check.

use super::*;

impl FlowCytoApp {
    /// Open .fcs files dropped onto the window; show a hint while hovering.
    pub(super) fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering {
            egui::Area::new(egui::Id::unique("drop_hint")).fixed_pos(egui::pos2(20.0, 40.0)).show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label(RichText::new(format!("{} Drop .fcs files to open", icon::ARROW_LINE_DOWN)).size(16.0));
                });
            });
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw.dropped_files.iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| p.extension().map(|e| e.eq_ignore_ascii_case("fcs")).unwrap_or(false))
                .collect()
        });
        if !dropped.is_empty() { self.open_files(dropped); }
    }

    /// Keyboard shortcuts. Skipped while a text field has focus so typing names
    /// or numbers is never hijacked.
    pub(super) fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() { return; }
        use egui::Key;
        struct Keys {
            undo: bool, redo: bool, save: bool, esc: bool, help: bool,
            rect: bool, ellipse: bool, poly: bool, quad: bool, edit: bool, nav: bool,
            tabs: [bool; 7],
        }
        let k = ctx.input(|i| {
            let cmd = i.modifiers.command;
            let plain = !cmd && !i.modifiers.shift && !i.modifiers.alt;
            Keys {
                undo: cmd && !i.modifiers.shift && i.key_pressed(Key::Z),
                redo: cmd && i.modifiers.shift && i.key_pressed(Key::Z),
                save: cmd && i.key_pressed(Key::S),
                esc: i.key_pressed(Key::Escape),
                help: i.key_pressed(Key::F1) || (i.modifiers.shift && i.key_pressed(Key::Slash)),
                rect: plain && i.key_pressed(Key::R),
                ellipse: plain && i.key_pressed(Key::E),
                poly: plain && i.key_pressed(Key::P),
                quad: plain && i.key_pressed(Key::Q),
                edit: plain && i.key_pressed(Key::G),
                nav: plain && i.key_pressed(Key::V),
                tabs: [
                    plain && i.key_pressed(Key::Num1), plain && i.key_pressed(Key::Num2),
                    plain && i.key_pressed(Key::Num3), plain && i.key_pressed(Key::Num4),
                    plain && i.key_pressed(Key::Num5), plain && i.key_pressed(Key::Num6),
                    plain && i.key_pressed(Key::Num7),
                ],
            }
        });

        if k.save { self.save_gates(); }
        if k.undo { self.undo(); }
        if k.redo { self.redo(); }
        if k.help { self.show_help = !self.show_help; }

        let set_mode = |app: &mut Self, m: DrawMode| {
            app.draw_mode = if app.draw_mode == m { DrawMode::Navigate } else { m };
            app.drag_start = None; app.drag_current = None; app.poly_vertices.clear();
        };
        if k.rect { set_mode(self, DrawMode::Rect); }
        if k.ellipse { set_mode(self, DrawMode::Ellipse); }
        if k.poly { set_mode(self, DrawMode::Polygon); }
        if k.quad { set_mode(self, DrawMode::Quadrant); }
        if k.edit { set_mode(self, DrawMode::Edit); }
        if k.esc && self.show_help { self.show_help = false; } // Esc closes the overlay first
        if k.nav || k.esc {
            self.draw_mode = DrawMode::Navigate;
            self.drag_start = None; self.drag_current = None; self.poly_vertices.clear();
        }

        const TAB_ORDER: [ActiveTab; 7] = [
            ActiveTab::Plot, ActiveTab::Histogram, ActiveTab::Stats, ActiveTab::Batch, ActiveTab::Spillover, ActiveTab::QC, ActiveTab::Titration,
        ];
        for (t, &on) in TAB_ORDER.iter().zip(k.tabs.iter()) {
            if on { self.active_tab = *t; }
        }
    }

    /// Dispatch native-menu clicks. Actions mirror the toolbar/keyboard exactly,
    /// so the menu never diverges from the in-app controls.
    #[cfg(target_os = "macos")]
    pub(super) fn handle_menu_events(&mut self, ctx: &egui::Context) {
        enum A { Open, SaveGates, SaveSession, LoadSession, SavePlot, Report, CheckUpdates, Undo, Redo, Theme, Help, Tab(usize), ZoomIn, ZoomOut, ZoomReset }
        let mut acts: Vec<A> = Vec::new();
        if let Some(st) = &self.menu {
            while let Ok(ev) = muda::MenuEvent::receiver().try_recv() {
                let id = ev.id;
                if id == st.open { acts.push(A::Open); }
                else if id == st.save_gates { acts.push(A::SaveGates); }
                else if id == st.save_session { acts.push(A::SaveSession); }
                else if id == st.load_session { acts.push(A::LoadSession); }
                else if id == st.save_plot { acts.push(A::SavePlot); }
                else if id == st.report { acts.push(A::Report); }
                else if id == st.check_updates { acts.push(A::CheckUpdates); }
                else if id == st.undo { acts.push(A::Undo); }
                else if id == st.redo { acts.push(A::Redo); }
                else if id == st.theme { acts.push(A::Theme); }
                else if id == st.help { acts.push(A::Help); }
                else if id == st.zoom_in { acts.push(A::ZoomIn); }
                else if id == st.zoom_out { acts.push(A::ZoomOut); }
                else if id == st.zoom_reset { acts.push(A::ZoomReset); }
                else if let Some(i) = st.tabs.iter().position(|t| *t == id) { acts.push(A::Tab(i)); }
            }
        }
        const TABS: [ActiveTab; 7] = [
            ActiveTab::Plot, ActiveTab::Histogram, ActiveTab::Stats, ActiveTab::Batch, ActiveTab::Spillover, ActiveTab::QC, ActiveTab::Titration,
        ];
        for a in acts {
            match a {
                A::Open => if let Some(paths) = rfd::FileDialog::new()
                    .add_filter("FCS files", &["fcs", "FCS"]).pick_files() { self.open_files(paths); },
                A::SaveGates => self.save_gates(),
                A::SaveSession => self.save_session(),
                A::LoadSession => self.load_session(),
                A::SavePlot => self.request_plot_png(ctx),
                A::Report => self.export_report(),
                A::CheckUpdates => self.start_update_check(),
                A::Undo => self.undo(),
                A::Redo => self.redo(),
                A::Theme => { self.dark_mode = !self.dark_mode; self.needs_rescatter = true; }
                A::Help => self.show_help = true,
                A::ZoomIn => ctx.set_zoom_factor((ctx.zoom_factor() * 1.1).min(3.0)),
                A::ZoomOut => ctx.set_zoom_factor((ctx.zoom_factor() / 1.1).max(0.5)),
                A::ZoomReset => ctx.set_zoom_factor(1.0),
                A::Tab(i) => self.active_tab = TABS[i],
            }
        }
    }

    pub(super) fn panel_top(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button(format!("{}  Open FCS", icon::FILE_PLUS)).clicked() {
                    if let Some(paths) = rfd::FileDialog::new()
                        .add_filter("FCS files", &["fcs", "FCS"]).pick_files()
                    {
                        self.open_files(paths);
                    }
                }
                // Recent files
                {
                    let recent = self.recent_files.clone();
                    let mut pick: Option<PathBuf> = None;
                    let mut clear = false;
                    ui.menu_button(format!("{} Recent", icon::CLOCK_COUNTER_CLOCKWISE), |ui| {
                        if recent.is_empty() { ui.label(RichText::new("(none)").weak()); }
                        for p in &recent {
                            let name = p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                            if ui.button(name).on_hover_text(p.to_string_lossy()).clicked() {
                                pick = Some(p.clone()); ui.close();
                            }
                        }
                        if !recent.is_empty() {
                            ui.separator();
                            if ui.button("Clear recent").clicked() { clear = true; ui.close(); }
                        }
                    });
                    if clear { self.recent_files.clear(); self.save_recent(); }
                    if let Some(p) = pick { self.open_files(vec![p]); }
                }
                if ui.button(format!("{} Save session", icon::FLOPPY_DISK)).on_hover_text("Save workspace + gates + transforms + compensation").clicked() {
                    self.save_session();
                }
                if ui.button(format!("{} Load session", icon::FOLDER_OPEN)).clicked() { self.load_session(); }
                if ui.button(format!("{} Report", icon::FILE_TEXT)).on_hover_text("Export a self-contained HTML reproducibility report (provenance + gates + stats)").clicked() { self.export_report(); }
                ui.separator();
                if ui.checkbox(&mut self.do_compensate, "Compensate").changed() {
                    self.needs_reprocess = true;
                }
                ui.separator();
                // Theme toggle
                let theme_label = if self.dark_mode { format!("{} Light", icon::SUN) } else { format!("{} Dark", icon::MOON) };
                if ui.button(theme_label).clicked() {
                    self.dark_mode = !self.dark_mode;
                    self.needs_rescatter = true; // recolor density floor
                }
                ui.separator();
                ui.selectable_value(&mut self.active_tab, ActiveTab::Plot, format!("{} Plot", icon::CHART_SCATTER));
                ui.selectable_value(&mut self.active_tab, ActiveTab::Histogram, format!("{} Histogram", icon::CHART_BAR));
                ui.selectable_value(&mut self.active_tab, ActiveTab::Stats, format!("{} Stats", icon::TABLE));
                ui.selectable_value(&mut self.active_tab, ActiveTab::Batch, format!("{} Batch", icon::STACK));
                ui.selectable_value(&mut self.active_tab, ActiveTab::Spillover, format!("{} Spillover", icon::GRID_NINE));
                ui.selectable_value(&mut self.active_tab, ActiveTab::QC, format!("{} QC", icon::HEARTBEAT));
                ui.selectable_value(&mut self.active_tab, ActiveTab::Titration, format!("{} Titration", icon::DROP));

                // Right-aligned: manual update check (the app's only network call).
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.ui_update_check(ui);
                    if ui.button(icon::QUESTION).on_hover_text("Keyboard shortcuts (F1 or ?)").clicked() {
                        self.show_help = true;
                    }
                });
            });
        });
    }

    /// Keep the OS window/taskbar title in sync with the active sample, so it's
    /// obvious which tube a window is showing (and alt-tab / taskbar grouping work).
    /// Only sends the command when the title actually changed.
    pub(super) fn sync_viewport_title(&mut self, ctx: &egui::Context) {
        let title = match &self.fcs {
            None => "flowcyto".to_string(),
            Some(_) => {
                let name = self.samples.get(self.active_sample)
                    .map(|s| s.name.clone())
                    .or_else(|| self.file_path.as_ref()
                        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_string())))
                    .unwrap_or_else(|| "sample".into());
                format!("flowcyto — {}", name)
            }
        };
        if title != self.viewport_title {
            self.viewport_title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
    }

    /// Keyboard-shortcuts overlay — opened with F1 or `?`, or the toolbar "?" button.
    /// The modifier prefix is platform-aware (⌘ on macOS, Ctrl elsewhere) so the
    /// listing matches what the keys actually do on each OS.
    pub(super) fn help_window(&mut self, ctx: &egui::Context) {
        let cmd = if cfg!(target_os = "macos") { "⌘" } else { "Ctrl+" };
        egui::Window::new(format!("{} Keyboard shortcuts", icon::KEYBOARD))
            .open(&mut self.show_help)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                egui::Grid::new("shortcut_grid")
                    .spacing([28.0, 5.0])
                    .show(ui, |ui| {
                        let row = |ui: &mut egui::Ui, keys: &str, desc: &str| {
                            ui.monospace(keys);
                            ui.label(desc);
                            ui.end_row();
                        };
                        ui.heading("Gating");
                        ui.end_row();
                        row(ui, "R / E / P", "Draw rectangle / ellipse / polygon");
                        row(ui, "Q", "Quadrant gate");
                        row(ui, "G", "Edit mode (move, rotate, resize)");
                        row(ui, "V / Esc", "Navigate (cancel drawing / close this help)");
                        row(ui, "double-click", "Drill into a gate's population");
                        ui.heading("Tabs");
                        ui.end_row();
                        row(ui, "1 … 7", "Plot · Histogram · Stats · Batch · Spillover · QC · Titration");
                        ui.heading("General");
                        ui.end_row();
                        row(ui, &format!("{cmd}Z / {cmd}⇧Z"), "Undo / redo");
                        row(ui, &format!("{cmd}S"), "Save gates");
                        row(ui, "Ctrl+scroll, Ctrl +/−", "UI zoom");
                        row(ui, "drag & drop", "Open .fcs files onto the window");
                        row(ui, "F1 or ?", "Toggle this help");
                    });
            });
    }

    /// Toolbar "Check for Updates" control. Rendered inside a right-to-left layout, so
    /// the first widget added is the right-most. Network happens only on click.
    pub(super) fn ui_update_check(&mut self, ui: &mut egui::Ui) {
        if self.update_rx.is_some() {
            ui.add(egui::Spinner::new());
            ui.label(RichText::new("checking…").weak());
            return;
        }
        if ui.button(format!("{} Updates", icon::ARROWS_CLOCKWISE))
            .on_hover_text("Check GitHub for a newer version — the app's only network call, made only when you click this")
            .clicked()
        {
            self.start_update_check();
        }
        if let Some(info) = self.update_found.clone() {
            if ui.button(RichText::new(format!("{} Download v{}", icon::DOWNLOAD_SIMPLE, info.latest))
                    .strong().color(Color32::from_rgb(90, 200, 90)))
                .on_hover_text(format!("Open {}", info.url))
                .clicked()
            {
                let _ = open::that(&info.url);
            }
        } else if let Some(msg) = &self.update_msg {
            ui.label(RichText::new(msg).weak());
        }
    }

    /// Spawn the (blocking) GitHub Releases check on a background thread.
    pub(super) fn start_update_check(&mut self) {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || { let _ = tx.send(crate::update::check_latest()); });
        self.update_rx = Some(rx);
        self.update_msg = Some("Checking for updates…".into());
        self.update_found = None;
    }

    /// Drain the update-check result (called each frame while a check is in flight).
    pub(super) fn poll_updates(&mut self, ctx: &egui::Context) {
        let done = match &self.update_rx {
            Some(rx) => match rx.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => { ctx.request_repaint(); None }
                Err(TryRecvError::Disconnected) => Some(Err("update check stopped unexpectedly".to_string())),
            },
            None => return,
        };
        if let Some(result) = done {
            self.update_rx = None;
            match result {
                Ok(info) => {
                    self.update_msg = Some(if info.newer {
                        format!("v{} available (you have {})", info.latest, info.current)
                    } else {
                        format!("Up to date (v{})", info.current)
                    });
                    self.update_found = if info.newer { Some(info) } else { None };
                }
                Err(e) => {
                    self.update_msg = Some(format!("Update check failed: {e}"));
                    self.update_found = None;
                }
            }
        }
    }

    pub(super) fn panel_left(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("left").resizable(true).default_size(260.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                self.ui_samples(ui);
                self.ui_channels(ui);
                ui.separator();
                self.ui_axis_limits(ui);
                ui.separator();
                self.ui_gates(ui);
            });
        });
    }
}

impl FlowCytoApp {

    pub(super) fn panel_status(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&self.status).small());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(sc) = &self.scatter {
                        let shown: usize = sc.buckets.iter().map(|b| b.len()).sum();
                        let total = self.fcs.as_ref().map(|f| f.n_events).unwrap_or(0);
                        ui.label(RichText::new(format!("showing {}/{} events", shown, total))
                            .small().color(Color32::GRAY));
                    }
                    if let Some(c) = &self.cursor_label {
                        ui.separator();
                        ui.label(RichText::new(format!("⌖ {}", c)).small().monospace()
                            .color(Color32::from_rgb(120, 160, 210)));
                    }
                    if !self.gates.is_empty() {
                        ui.separator();
                        ui.label(RichText::new(format!("{} gates", self.gates.len()))
                            .small().color(Color32::GRAY));
                    }
                });
            });
        });
    }

    pub(super) fn panel_central(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            match self.active_tab {
                ActiveTab::Plot => self.scatter_plot(ui),
                ActiveTab::Histogram => self.histogram_view(ui),
                ActiveTab::Stats => self.stats_table(ui),
                ActiveTab::Batch => self.batch_view(ui),
                ActiveTab::Spillover => self.spillover_view(ui),
                ActiveTab::QC => self.qc_view(ui),
                ActiveTab::Titration => self.titration_view(ui),
            }
        });
    }
}

impl FlowCytoApp {

    pub(super) fn ui_samples(&mut self, ui: &mut egui::Ui) {
        // Show the panel for any non-empty workspace so the group-tag editor and Clear
        // button are reachable even with a single sample (the switch/overlay controls
        // simply have nothing to act on yet).
        if self.samples.is_empty() {
            return;
        }
        let n_low = self.samples.iter().filter(|s| s.n_events.map(|n| n < QC_MIN_EVENTS).unwrap_or(false)).count();
        ui.heading(format!("Samples ({})", self.samples.len()));
        if n_low > 0 {
            ui.label(RichText::new(format!("{} {} low-event tube(s)", icon::WARNING, n_low))
                .small().color(Color32::from_rgb(220, 150, 50)));
        }
        let active = self.active_sample;
        let mut switch_to: Option<usize> = None;
        let mut clear = false;
        let mut overlay_pick: Option<Option<usize>> = None;
        egui::ScrollArea::vertical().max_height(220.0).id_salt("samples_scroll").show(ui, |ui| {
            for (i, s) in self.samples.iter_mut().enumerate() {
                let low = s.n_events.map(|n| n < QC_MIN_EVENTS).unwrap_or(false);
                let ev = s.n_events.map(fmt_count).unwrap_or_else(|| "?".into());
                let lbl = format!("{}{}  · {} ev", if low { format!("{} ", icon::WARNING) } else { String::new() }, s.name, ev);
                let txt = if low { RichText::new(lbl).color(Color32::from_rgb(220, 150, 50)) } else { RichText::new(lbl) };
                ui.horizontal(|ui| {
                    if ui.selectable_label(i == active, txt).clicked() { switch_to = Some(i); }
                    // reference-overlay toggle (👁) — overlay this sample behind the active one
                    let is_ref = self.ref_sample == Some(i);
                    if i != active && ui.selectable_label(is_ref, icon::EYE).on_hover_text("overlay behind active sample").clicked() {
                        overlay_pick = Some(if is_ref { None } else { Some(i) });
                    }
                });
                ui.horizontal(|ui| {
                    ui.add_space(14.0);
                    ui.label(RichText::new("group:").small().color(Color32::GRAY));
                    ui.add(egui::TextEdit::singleline(&mut s.group)
                        .desired_width(130.0).hint_text("(condition)"));
                });
            }
        });
        ui.horizontal(|ui| {
            if ui.small_button(format!("{} Clear", icon::X)).clicked() { clear = true; }
            if self.ref_sample.is_some() && ui.small_button(format!("{} overlay", icon::EYE_SLASH)).clicked() { overlay_pick = Some(None); }
        });
        ui.separator();

        if let Some(r) = overlay_pick { self.ref_sample = r; self.ref_scatter = None; }

        if let Some(i) = switch_to {
            if i != active {
                if self.ref_sample == Some(i) { self.ref_sample = None; self.ref_scatter = None; }
                self.start_load(i, false);
            }
        }
        if clear {
            self.samples.clear();
            self.fcs = None;
            self.compensated.clear();
            self.batch = None;
            self.active_sample = 0;
            self.ref_sample = None;
            self.ref_scatter = None;
            self.gates.clear();
            self.active_pop = None;
            self.selected_gate = None;
            self.status = "Workspace cleared.".into();
        }
    }
}

