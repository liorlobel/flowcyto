//! Session save/load and the crash-recovery autosave mirror.

use super::*;

impl FlowCytoApp {

    // ── Session save / load ───────────────────────────────────────────

    /// Snapshot of the current workspace as a [`Session`] (same payload the manual
    /// save writes; shared by save_session, the crash-recovery autosave and the
    /// restore prompt).
    pub(super) fn current_session(&self) -> Session {
        Session {
            sample_paths: self.samples.iter().map(|s| s.path.clone()).collect(),
            groups: self.samples.iter().map(|s| s.group.clone()).collect(),
            active_sample: self.active_sample,
            do_compensate: self.do_compensate,
            dark_mode: self.dark_mode,
            viridis: self.colormap == ColorMap::Viridis,
            colormap: Some(self.colormap.label().to_string()),
            channel_tf: self.channel_tf.clone(),
            x_ch: self.x_ch,
            y_ch: self.y_ch,
            hist_ch: self.hist_ch,
            gates: self.gates.clone(),
            spill_override: self.spill_override.clone(),
        }
    }

    pub(super) fn save_session(&mut self) {
        if self.samples.is_empty() { self.status = "No workspace to save.".into(); return; }
        let session = self.current_session();
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("JSON", &["json"]).set_file_name("session.json").save_file()
        {
            match serde_json::to_string_pretty(&session).map_err(|e| e.to_string())
                .and_then(|s| std::fs::write(&path, s).map_err(|e| e.to_string()))
            {
                Ok(_) => self.status = format!("Saved session ({} samples) → {}", self.samples.len(), path.display()),
                Err(e) => self.status = format!("Session save error: {}", e),
            }
        }
    }

    // ── Crash-recovery autosave ─────────────────────────────────────────────

    /// Temp-dir location of the autosave mirror (fixed name so a crash is found
    /// on the next launch).
    pub(super) fn autosave_path() -> std::path::PathBuf {
        std::env::temp_dir().join("flowcyto-autosave.json")
    }

    /// Throttled autosave: every few seconds, mirror the session JSON to the temp
    /// dir — but only when the content actually changed (the read-back compare is
    /// a few KB). An empty workspace deletes the file (intentional fresh start);
    /// an unwritable temp dir disables the feature for the session. Called from
    /// `update`; never blocks long enough to matter.
    pub(super) fn autosave_tick(&mut self, ctx: &egui::Context) {
        // First frame: offer back an autosave left by a crashed / killed session.
        if !self.autosave_checked {
            self.autosave_checked = true;
            if let Ok(s) = std::fs::read_to_string(Self::autosave_path()) {
                if let Ok(session) = serde_json::from_str::<Session>(&s) {
                    if !session.sample_paths.is_empty() { self.autosave_prompt = Some(session); }
                }
            }
        }

        // Wake-up source: an idle egui window renders on demand only, and the
        // delayed `request_repaint_after` does NOT wake it on this stack (Windows
        // + egui-winit 0.29) — verified empirically: the frame stream stops after
        // the last interaction. A background heartbeat issuing an immediate
        // request_repaint() does wake it, so the timer below advances even with a
        // perfectly still mouse. The thread exits when `autosave_running` is
        // cleared in `save()` (eframe calls it on clean exit), so closing the
        // window never leaves the process lingering on the sleeper.
        if self.autosave_heartbeat.is_none() {
            let running = self.autosave_running.clone();
            let ctx2 = ctx.clone();
            self.autosave_heartbeat = Some(std::thread::spawn(move || {
                use std::sync::atomic::Ordering::Relaxed;
                while running.load(Relaxed) {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    if running.load(Relaxed) { ctx2.request_repaint(); }
                }
            }));
        }

        // Don't overwrite (or delete) the autosave while the user is deciding.
        if self.autosave_prompt.is_some() || self.autosave_disabled { return; }

        self.autosave_timer += ctx.input(|i| i.stable_dt);
        if self.autosave_timer < 4.0 { return; }
        self.autosave_timer = 0.0;

        let path = Self::autosave_path();
        if self.samples.is_empty() {
            let _ = std::fs::remove_file(&path);
            return;
        }
        match serde_json::to_string(&self.current_session()) {
            Ok(s) => {
                if std::fs::read_to_string(&path).ok().as_deref() != Some(s.as_str())
                    && std::fs::write(&path, s).is_err()
                {
                    self.autosave_disabled = true;
                }
            }
            Err(_) => { self.autosave_disabled = true; }
        }
    }

    pub(super) fn load_session(&mut self) {
        let path = match rfd::FileDialog::new().add_filter("JSON", &["json"]).pick_file() {
            Some(p) => p, None => return,
        };
        let session: Session = match std::fs::read_to_string(&path).map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str(&s).map_err(|e| e.to_string()))
        {
            Ok(s) => s,
            Err(e) => { self.status = format!("Session load error: {}", e); return; }
        };
        self.apply_session(session, &path.display().to_string());
    }

    /// Apply a parsed [`Session`] to the app state (reset workspace, reopen files,
    /// restore tags/transforms/gates/compensation). Split out of `load_session` so
    /// it can be driven without a file dialog.
    pub(super) fn apply_session(&mut self, session: Session, src: &str) {
        // Reset the workspace, then reopen the saved files (sample 0 fresh).
        self.samples.clear();
        self.fcs = None; self.compensated.clear();
        self.ref_sample = None; self.ref_scatter = None; self.batch = None;
        self.undo_stack.clear(); self.redo_stack.clear();
        // Keep (path, group) paired while dropping missing files, so tags stay
        // aligned, and track how the active index shifts past dropped predecessors.
        let mut surviving: Vec<(PathBuf, String)> = Vec::new();
        let mut missing = 0usize;
        let mut active_shift = 0usize; // survivors before the originally-active sample
        for (i, p) in session.sample_paths.iter().enumerate() {
            if p.exists() {
                if i < session.active_sample { active_shift += 1; }
                let g = session.groups.get(i).cloned().unwrap_or_default();
                surviving.push((p.clone(), g));
            } else {
                missing += 1;
            }
        }
        if surviving.is_empty() { self.status = "Session files not found on disk.".into(); return; }
        let paths: Vec<PathBuf> = surviving.iter().map(|(p, _)| p.clone()).collect();
        self.add_files(paths);

        // Restore tags + analysis state.
        for (s, (_, g)) in self.samples.iter_mut().zip(surviving.iter()) { s.group = g.clone(); }
        self.do_compensate = session.do_compensate;
        self.dark_mode = session.dark_mode;
        self.colormap = session.colormap.as_deref().and_then(ColorMap::from_name)
            .unwrap_or(if session.viridis { ColorMap::Viridis } else { ColorMap::Jet });
        self.spill_override = session.spill_override;
        // Validate a session-supplied override is square before any panel indexes it
        // (every other override entry point validates; a hand-edited session might not).
        if let Some(ov) = &self.spill_override {
            let n = ov.channels.len();
            if n == 0 || ov.rows.len() != n || ov.rows.iter().any(|r| r.len() != n) {
                self.spill_override = None;
            }
        }
        self.gates = session.gates;
        self.next_gate_id = self.gates.iter().map(|g| g.id).max().unwrap_or(0) + 1;
        // Reconcile gate-id-keyed UI state against the loaded gates so a stale id can't
        // dangle (effective_mask of an unknown id returns all-true → wrong histogram).
        if let Some(h) = self.hist_sample_pop { if !self.gates.iter().any(|g| g.id == h) { self.hist_sample_pop = None; } }
        if let Some(q) = self.qc_live_gate { if !self.gates.iter().any(|g| g.id == q) { self.qc_live_gate = None; } }
        self.hist_hidden.retain(|id| self.gates.iter().any(|g| g.id == *id));
        self.scatter_hidden.retain(|id| self.gates.iter().any(|g| g.id == *id));
        self.bool_refs.retain(|id| self.gates.iter().any(|g| g.id == *id));

        // Activate the saved sample (loads its events, keeps the gate tree), then
        // override the transforms/axes with the saved ones (same files → same panel).
        let active = active_shift.min(self.samples.len().saturating_sub(1));
        self.activate_sample(active, false);
        if session.channel_tf.len() == self.channel_tf.len() {
            self.channel_tf = session.channel_tf;
        }
        let np = self.fcs.as_ref().map(|f| f.n_params()).unwrap_or(1).max(1);
        self.x_ch = session.x_ch.min(np - 1);
        self.y_ch = session.y_ch.min(np - 1);
        self.hist_ch = session.hist_ch.min(np - 1);
        self.needs_reprocess = true; self.needs_rescatter = true; self.needs_regate = true;
        self.scatter = None; self.hist_cache = None;
        self.status = if missing == 0 {
            format!("Loaded session ({} samples) from {}", self.samples.len(), src)
        } else {
            format!("Loaded session — {} {} file(s) missing and skipped", icon::WARNING, missing)
        };
    }
}

