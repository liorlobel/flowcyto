//! Sample loading / reprocessing pipeline, undo stack, gate commits, frame loop.

use super::*;


// ── Data loading & pipeline ───────────────────────────────────────────────

impl FlowCytoApp {
    /// Convenience for launching with one file (CLI initial file).
    pub fn load_file(&mut self, path: &Path) {
        self.open_files(vec![path.to_path_buf()]);
    }

    /// Add files to the workspace. If the workspace was empty, the first becomes
    /// active with a fresh panel setup; otherwise they are appended (analysis kept).
    pub fn add_files(&mut self, paths: Vec<PathBuf>) {
        self.push_recent(&paths);
        let was_empty = self.samples.is_empty();
        for p in paths {
            let name = p.file_stem().map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "sample".into());
            let n_events = FcsFile::peek_events(&p).ok();
            self.samples.push(SampleRef { path: p, name, n_events, group: String::new() });
        }
        self.batch = None;
        if was_empty && !self.samples.is_empty() {
            self.activate_sample(0, true);
        } else {
            self.status = format!("{} samples in workspace", self.samples.len());
        }
    }

    /// User-facing open: append the files, then load the first one in the
    /// BACKGROUND when the workspace was empty — parsing + compensating a large
    /// FCS synchronously would freeze the window. (`apply_session` still uses
    /// the synchronous [`add_files`] because it drives app state right after.)
    pub fn open_files(&mut self, paths: Vec<PathBuf>) {
        self.push_recent(&paths);
        let was_empty = self.samples.is_empty();
        for p in paths {
            let name = p.file_stem().map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "sample".into());
            let n_events = FcsFile::peek_events(&p).ok();
            self.samples.push(SampleRef { path: p, name, n_events, group: String::new() });
        }
        self.batch = None;
        if was_empty && !self.samples.is_empty() {
            self.start_load(0, true);
        } else {
            self.status = format!("{} samples in workspace", self.samples.len());
        }
    }

    /// Kick off a background parse + compensate for sample `index`; results are
    /// applied by [`poll_load`] → [`finish_load`]. A second call replaces any
    /// in-flight load (its result is simply dropped).
    pub(super) fn start_load(&mut self, index: usize, fresh: bool) {
        if index >= self.samples.len() { return; }
        let path = self.samples[index].path.clone();
        let name = self.samples[index].name.clone();
        let do_comp0 = self.do_compensate;
        let ov = self.spill_override.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new().name("fcs-load".into()).spawn(move || {
            let res = (|| -> Result<LoadedSample, String> {
                let fcs = FcsFile::open(&path).map_err(|e| e.to_string())?;
                // Fresh workspace: compensation follows the file's own spillover
                // matrix. Otherwise mirror exactly what reprocess() would use now.
                let do_comp = if fresh { fcs.spillover_keyword().is_some() } else { do_comp0 };
                let ov_ref = if fresh { None } else { ov.as_ref() };
                let compensated = compensate_for(&fcs, do_comp, ov_ref)?;
                Ok(LoadedSample { fcs, compensated, do_compensate: do_comp })
            })();
            let _ = tx.send(res);
        });
        if spawned.is_err() {
            self.status = format!("{} Could not start the sample loader", icon::WARNING);
            return;
        }
        self.status = format!("Loading {}…", name);
        self.loading = Some(LoadState { rx, name, index, fresh });
    }

    /// Drain the load worker's result; keep ticking while it runs.
    pub(super) fn poll_load(&mut self, ctx: &egui::Context) {
        let Some(st) = self.loading.take() else { return };
        match st.rx.try_recv() {
            Ok(Ok(ls)) => self.finish_load(ls, st),
            Ok(Err(e)) => { self.status = format!("Error: {}", e); }
            Err(TryRecvError::Empty) => { self.loading = Some(st); ctx.request_repaint(); }
            Err(TryRecvError::Disconnected) => {
                self.status = format!("{} Sample loader stopped unexpectedly", icon::WARNING);
            }
        }
    }

    /// Apply a finished background load — the same state changes the synchronous
    /// `activate_sample` makes, minus the parse/compensate (already done).
    pub(super) fn finish_load(&mut self, ls: LoadedSample, st: LoadState) {
        if st.index >= self.samples.len() { return; }
        let i = st.index;
        let path = self.samples[i].path.clone();

        if st.fresh {
            self.do_compensate = ls.do_compensate;
            self.channel_tf = default_transforms(&ls.fcs);
            self.x_ch = 0;
            self.y_ch = 3.min(ls.fcs.n_params().saturating_sub(1));
            self.gates.clear();
            self.gate_counts.clear();
            self.next_gate_id = 1;
            self.new_gate_parent = None;
            self.active_pop = None;
            self.selected_gate = None;
            self.spill_override = None;
        } else {
            // Carry transforms across by channel NAME (panels may differ in order).
            self.channel_tf = rekey_transforms(self.fcs.as_ref(), &self.channel_tf, &ls.fcs);
            self.x_ch = self.x_ch.min(ls.fcs.n_params().saturating_sub(1));
            self.y_ch = self.y_ch.min(ls.fcs.n_params().saturating_sub(1));
            // Warn if gates reference channels this sample lacks.
            let missing = missing_gate_channels(&self.gates, &ls.fcs);
            if !missing.is_empty() {
                self.status = format!("{} {} missing channel(s): {} — gates may not apply",
                    icon::WARNING, self.samples[i].name, missing.join(", "));
            } else {
                self.status = format!("Active: {} ({} events)", self.samples[i].name, ls.fcs.n_events);
            }
        }

        self.x_manual = false;
        self.y_manual = false;
        self.scatter = None;
        self.file_path = Some(path);
        self.fcs = Some(ls.fcs);
        self.compensated = ls.compensated;
        self.active_sample = i;
        self.needs_rescatter = true;
        self.needs_regate = true;
    }

    /// Record opened files at the front of the recent list (deduped, capped) and
    /// persist them.
    pub(super) fn push_recent(&mut self, paths: &[PathBuf]) {
        for p in paths {
            self.recent_files.retain(|x| x != p);
            self.recent_files.insert(0, p.clone());
        }
        self.recent_files.truncate(12);
        self.save_recent();
    }

    pub(super) fn save_recent(&self) {
        if let Some(store) = recent_store_path() {
            if let Some(dir) = store.parent() { let _ = std::fs::create_dir_all(dir); }
            let list: Vec<String> = self.recent_files.iter().map(|p| p.to_string_lossy().to_string()).collect();
            if let Ok(j) = serde_json::to_string_pretty(&list) { let _ = std::fs::write(&store, j); }
        }
    }

    /// Load a sample's events into the active slot.
    /// `fresh` = brand-new workspace (reset panel + gates); otherwise keep the
    /// gating tree/compensation and re-key transforms by channel name.
    pub(super) fn activate_sample(&mut self, i: usize, fresh: bool) {
        if i >= self.samples.len() { return; }
        let path = self.samples[i].path.clone();
        let fcs = match FcsFile::open(&path) {
            Ok(f) => f,
            Err(e) => { self.status = format!("Error: {}", e); return; }
        };

        if fresh {
            self.do_compensate = fcs.spillover_keyword().is_some();
            self.channel_tf = default_transforms(&fcs);
            self.x_ch = 0;
            self.y_ch = 3.min(fcs.n_params().saturating_sub(1));
            self.gates.clear();
            self.gate_counts.clear();
            self.next_gate_id = 1;
            self.new_gate_parent = None;
            self.active_pop = None;
            self.selected_gate = None;
            self.spill_override = None;
        } else {
            // Carry transforms across by channel NAME (panels may differ in order).
            self.channel_tf = rekey_transforms(self.fcs.as_ref(), &self.channel_tf, &fcs);
            self.x_ch = self.x_ch.min(fcs.n_params().saturating_sub(1));
            self.y_ch = self.y_ch.min(fcs.n_params().saturating_sub(1));
            // Warn if gates reference channels this sample lacks.
            let missing = missing_gate_channels(&self.gates, &fcs);
            if !missing.is_empty() {
                self.status = format!("{} {} missing channel(s): {} — gates may not apply",
                    icon::WARNING, self.samples[i].name, missing.join(", "));
            } else {
                self.status = format!("Active: {} ({} events)", self.samples[i].name, fcs.n_events);
            }
        }

        self.x_manual = false;
        self.y_manual = false;
        self.scatter = None;
        self.file_path = Some(path);
        self.fcs = Some(fcs);
        self.active_sample = i;
        self.reprocess();
        self.needs_rescatter = true;
        self.needs_regate = true;
    }

    /// Apply the current compensation settings (override > embedded) to a file's
    /// raw events, returning a compensated-linear event buffer. Used for the active
    /// sample (reprocess) and for each streamed sample in a batch run.
    /// Returns Ok(raw) when no matrix is present (not an error), Err only when a
    /// matrix exists but fails to build/invert/apply — so callers never silently
    /// pass off raw data as "compensated".
    pub(super) fn compensate_events(&self, fcs: &FcsFile) -> Result<Vec<f64>, String> {
        compensate_for(fcs, self.do_compensate, self.spill_override.as_ref())
    }

    pub(super) fn reprocess(&mut self) {
        let fcs = match &self.fcs { Some(f) => f, None => return };
        match self.compensate_events(fcs) {
            Ok(ev) => self.compensated = ev,
            Err(e) => {
                self.status = format!("{} Compensation failed — showing RAW data: {}", icon::WARNING, e);
                self.compensated = fcs.events.clone();
            }
        }
        self.pop_stats = None; // data changed → population stats stale
        self.hist_cache = None;
        self.ref_scatter = None; // compensation changed → reference overlay stale
        self.data_gen = self.data_gen.wrapping_add(1); // invalidate grid caches
    }

    pub(super) fn cur_tf(&self, ch: usize) -> AxisTransform {
        self.channel_tf.get(ch).cloned().unwrap_or(AxisTransform::Linear)
    }

    /// Kick off a scatter rebuild on a worker thread. The heavy part (transforms,
    /// density histogram, bucketing, contours, heat grid) moves off the UI thread
    /// so gating/recompensing a million-event file doesn't freeze the window; the
    /// old plot stays on screen until the new one lands. The UI thread only does
    /// the cheap gathers: the two raw channels and the population/backgate masks.
    pub(super) fn rebuild_scatter(&mut self) {
        let (n_events, n_params) = match &self.fcs {
            Some(f) => (f.n_events, f.n_params()), None => return,
        };
        if n_events == 0 || n_params == 0 { return; }
        // Guard: data not yet (re)processed for this file — avoid indexing panic.
        if self.compensated.len() < n_events * n_params { return; }

        let xi = self.x_ch.min(n_params - 1);
        let yi = self.y_ch.min(n_params - 1);
        let xt = self.cur_tf(xi);
        let yt = self.cur_tf(yi);

        // "Gate from here": restrict to the active population's events.
        let kept: Vec<usize> = match self.active_pop.map(|p| self.pop_mask(p)) {
            Some(m) => (0..n_events).filter(|&e| m.get(e).copied().unwrap_or(false)).collect(),
            None => (0..n_events).collect(),
        };

        // Backgating: parent population's events (greyed) for context behind the child.
        let back_idx: Vec<usize> = if self.backgate {
            if let Some(ap) = self.active_pop {
                let parent = self.gates.iter().find(|g| g.id == ap).and_then(|g| g.parent);
                let pmask = match parent { Some(pid) => self.pop_mask(pid), None => vec![true; n_events] };
                (0..n_events).filter(|&e| pmask.get(e).copied().unwrap_or(false)).collect()
            } else { Vec::new() }
        } else { Vec::new() };

        // Gather the two raw channels (strided copy — cheap next to the transforms;
        // each output element is an independent write, so rayon is safe here).
        use rayon::prelude::*;
        let mut raw_x = vec![0.0f64; n_events];
        let mut raw_y = vec![0.0f64; n_events];
        let comp = &self.compensated;
        raw_x.par_iter_mut().enumerate().for_each(|(e, s)| *s = comp[e * n_params + xi]);
        raw_y.par_iter_mut().enumerate().for_each(|(e, s)| *s = comp[e * n_params + yi]);

        let inp = std::sync::Arc::new(ScatterInput {
            raw_x, raw_y, xt, yt, kept, back_idx,
            show_contours: self.show_contours,
            xi, yi, pop: self.active_pop,
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new().name("scatter".into()).spawn({
            let inp = inp.clone();
            let tx = tx.clone();
            move || { let _ = tx.send(compute_scatter(&inp)); }
        });
        if spawned.is_err() {
            // No OS thread available: compute inline (correct, just blocking).
            self.scatter = Some(compute_scatter(&inp));
        } else {
            self.scatter_job = Some(ScatterJob { rx });
        }
    }

    /// Apply a finished scatter rebuild; keep ticking while the worker runs.
    pub(super) fn poll_scatter(&mut self, ctx: &egui::Context) {
        let Some(job) = self.scatter_job.take() else { return };
        match job.rx.try_recv() {
            Ok(cache) => { self.scatter = Some(cache); }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.scatter_job = Some(job);
                ctx.request_repaint();
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                // compute_scatter is total (its guards yield an empty cache), so
                // this should be unreachable — drop the stale plot rather than spin.
                self.status = format!("{} Scatter rebuild failed", icon::WARNING);
            }
        }
    }

    /// Kick off a UMAP embedding on a worker thread: evenly-spaced subsample of
    /// the events, asinh(x/150) compression, all parameters, embedding built by
    /// `crate::umap::embed`. Same job/poll pattern as the scatter rebuild; the
    /// staleness check in `umap_view` decides when this is needed.
    pub(super) fn rebuild_umap(&mut self) {
        let (n_events, n_params) = match &self.fcs {
            Some(f) => (f.n_events, f.n_params()),
            None => return,
        };
        if n_events == 0 || n_params == 0 { return; }
        if self.compensated.len() < n_events * n_params { return; }

        // evenly-spaced subsample (deterministic, covers the whole dynamic range)
        let n_sample = self.umap_max_points.min(n_events);
        let step = (n_events / n_sample).max(1);
        let sample: Vec<usize> = (0..n_events).step_by(step).take(n_sample).collect();
        let n = sample.len();
        // gather + compress: asinh(x/150) tames the fluorescence dynamic range
        // before z-scoring (the flow-cytometry convention, cf. flowCore's cofactor).
        let mut data = Vec::with_capacity(n * n_params);
        for &e in &sample {
            for p in 0..n_params {
                data.push((self.compensated[e * n_params + p] / 150.0).asinh());
            }
        }
        let params = crate::umap::UmapParams {
            n_neighbors: self.umap_neighbors,
            ..Default::default()
        };
        let inp = std::sync::Arc::new(UmapInput {
            data, n, d: n_params, params,
            gen: self.data_gen, max_points: self.umap_max_points, n_events,
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new().name("umap".into()).spawn({
            let inp = inp.clone();
            let tx = tx.clone();
            move || {
                let t0 = std::time::Instant::now();
                let points = crate::umap::embed(&inp.data, inp.n, inp.d, &inp.params);
                let _ = tx.send(UmapCache {
                    points,
                    gen: inp.gen,
                    max_points: inp.max_points,
                    neighbors: inp.params.n_neighbors,
                    n_events: inp.n_events,
                    n_params: inp.d,
                    ms: t0.elapsed().as_millis(),
                });
            }
        });
        if spawned.is_err() {
            // No OS thread available: compute inline (correct, just blocking).
            let t0 = std::time::Instant::now();
            let points = crate::umap::embed(&inp.data, inp.n, inp.d, &inp.params);
            self.umap = Some(UmapCache {
                points, gen: inp.gen,
                max_points: inp.max_points, neighbors: inp.params.n_neighbors,
                n_events: inp.n_events, n_params: inp.d, ms: t0.elapsed().as_millis(),
            });
        } else {
            self.umap_job = Some(UmapJob { rx });
        }
    }

    /// Apply a finished UMAP compute; keep ticking while the worker runs.
    pub(super) fn poll_umap(&mut self, ctx: &egui::Context) {
        let Some(job) = self.umap_job.take() else { return };
        match job.rx.try_recv() {
            Ok(cache) => {
                self.status = format!("UMAP: {} events embedded in {:.1}s",
                    fmt_count(cache.points.len()), cache.ms as f64 / 1000.0);
                self.umap = Some(cache);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.umap_job = Some(job);
                ctx.request_repaint();
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                // embed() is total (guards yield zeros), so this should be
                // unreachable — report rather than spin.
                self.status = format!("{} UMAP compute failed", icon::WARNING);
            }
        }
    }

    /// Kick off a zebra-plot build on a worker thread: sort all events by the
    /// chosen channel, stride-sample down to `zebra::MAX_COLS` columns, apply
    /// the per-channel display transforms. Same job/poll pattern as the scatter
    /// and UMAP rebuilds; the staleness check in `zebra_view` decides when.
    pub(super) fn rebuild_zebra(&mut self) {
        let (n_events, n_params) = match &self.fcs {
            Some(f) => (f.n_events, f.n_params()),
            None => return,
        };
        if n_events == 0 || n_params == 0 { return; }
        if self.compensated.len() < n_events * n_params { return; }
        if self.zebra_markers.is_empty() { return; }

        let sort_col = self.zebra_sort.min(n_params - 1);
        let markers: Vec<usize> = self.zebra_markers.iter().map(|&m| m.min(n_params - 1)).collect();
        let marker_tfs: Vec<AxisTransform> = markers.iter().map(|&m| self.cur_tf(m)).collect();
        let inp = std::sync::Arc::new(ZebraInput {
            data: self.compensated.clone(),
            n: n_events,
            d: n_params,
            sort_col,
            sort_tf: self.cur_tf(sort_col),
            markers,
            marker_tfs,
            gen: self.data_gen,
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new().name("zebra".into()).spawn({
            let inp = inp.clone();
            let tx = tx.clone();
            move || { let _ = tx.send(build_zebra_cache(&inp)); }
        });
        if spawned.is_err() {
            // No OS thread available: compute inline (correct, just blocking).
            self.zebra = Some(build_zebra_cache(&inp));
        } else {
            self.zebra_job = Some(ZebraJob { rx });
        }
    }

    /// Apply a finished zebra build; keep ticking while the worker runs.
    pub(super) fn poll_zebra(&mut self, ctx: &egui::Context) {
        let Some(job) = self.zebra_job.take() else { return };
        match job.rx.try_recv() {
            Ok(cache) => {
                self.status = format!(
                    "Zebra plot: {} markers × {} columns in {:.1}s",
                    cache.rows.len(), cache.sort_vals.len(), cache.ms as f64 / 1000.0);
                self.zebra = Some(cache);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.zebra_job = Some(job);
                ctx.request_repaint();
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                // build_zebra_cache is total, so this should be unreachable.
                self.status = format!("{} Zebra build failed", icon::WARNING);
            }
        }
    }

    /// Density buckets for an arbitrary channel pair (grid cells). Respects the
    /// active "gate from here" population, same as the main scatter.
    /// Event indices shown in the grid: the active "gate from here" population, or
    /// all events. Computed once per frame and shared across cells (it's the only
    /// expensive shared step, so we avoid recomputing it per cell).
    pub(super) fn grid_kept(&self) -> Vec<usize> {
        let n_events = self.fcs.as_ref().map(|f| f.n_events).unwrap_or(0);
        match self.active_pop.map(|p| self.pop_mask(p)) {
            Some(m) => (0..n_events).filter(|&e| m.get(e).copied().unwrap_or(false)).collect(),
            None => (0..n_events).collect(),
        }
    }

    pub(super) fn compute_cell_buckets(&self, xi: usize, yi: usize, kept: &[usize], cap: usize) -> Vec<Vec<[f64; 2]>> {
        let (n_events, n_params) = match &self.fcs {
            Some(f) => (f.n_events, f.n_params()), None => return Vec::new(),
        };
        if n_events == 0 || n_params == 0 || self.compensated.len() < n_events * n_params {
            return Vec::new();
        }
        let xi = xi.min(n_params - 1);
        let yi = yi.min(n_params - 1);
        let xt = self.cur_tf(xi).compile();
        let yt = self.cur_tf(yi).compile();
        let dx: Vec<f64> = kept.iter().map(|&e| xt.forward(self.compensated[e * n_params + xi])).collect();
        let dy: Vec<f64> = kept.iter().map(|&e| yt.forward(self.compensated[e * n_params + yi])).collect();
        bucketize(&dx, &dy, cap)
    }

    /// The gate drawn on channels (x_base, y_base) whose shape contains the plot
    /// point `p` (in the plot's display coords). Prefers the deepest (most specific)
    /// matching gate, so double-clicking nested gates drills to the innermost.
    pub(super) fn gate_at_point(&self, x_base: &str, y_base: &str, xt: &CompiledTransform, yt: &CompiledTransform, p: [f64; 2]) -> Option<u32> {
        let depths: HashMap<u32, usize> = crate::gating::gate_tree_order(&self.gates).into_iter().collect();
        let mut best: Option<(u32, usize)> = None;
        for g in &self.gates {
            if g.x_channel.eq_ignore_ascii_case(x_base) && g.y_channel.eq_ignore_ascii_case(y_base) {
                let gxt = g.x_transform.compile();
                let gyt = g.y_transform.compile();
                let gx = gxt.forward(xt.inverse(p[0]));
                let gy = gyt.forward(yt.inverse(p[1]));
                if g.shape.contains(gx, gy) {
                    let d = depths.get(&g.id).copied().unwrap_or(0);
                    if best.map(|(_, bd)| d > bd).unwrap_or(true) { best = Some((g.id, d)); }
                }
            }
        }
        best.map(|(id, _)| id)
    }

    /// Write the events in a population to a new FCS file (raw events + the sample's
    /// spillover, so it can be re-compensated downstream).
    pub(super) fn export_gated_fcs(&mut self, gid: u32) {
        let mask = self.pop_mask(gid);
        let (subset, gname) = {
            let fcs = match &self.fcs { Some(f) => f, None => return };
            let n = fcs.n_params();
            let mut sub: Vec<f64> = Vec::new();
            let mut count = 0usize;
            for e in 0..fcs.n_events {
                if mask.get(e).copied().unwrap_or(false) {
                    sub.extend_from_slice(&fcs.events[e * n..(e + 1) * n]);
                    count += 1;
                }
            }
            if count == 0 { self.status = "That population has 0 events — nothing to export.".into(); return; }
            let subset = FcsFile {
                version: fcs.version.clone(),
                keywords: fcs.keywords.clone(),
                parameters: fcs.parameters.clone(),
                n_events: count,
                events: sub,
            };
            let gname = self.gates.iter().find(|g| g.id == gid).map(|g| g.name.clone()).unwrap_or_else(|| "gated".into());
            (subset, gname)
        };
        let default = self.file_path.as_ref().and_then(|p| p.file_stem())
            .map(|s| format!("{}_{}.fcs", s.to_string_lossy(), sanitize(&gname)))
            .unwrap_or_else(|| "gated.fcs".into());
        if let Some(path) = rfd::FileDialog::new().add_filter("FCS", &["fcs"]).set_file_name(default).save_file() {
            self.status = match fcs_write::write_fcs(&subset, None, &path) {
                Ok(_) => format!("Exported {} events ({}) → {}", subset.n_events, gname, path.display()),
                Err(e) => format!("Export error: {}", e),
            };
        }
    }

    /// Frame the plot on a gate: switch X/Y to the gate's channels and set manual
    /// axis limits to its extent (+margin), in data units.
    pub(super) fn zoom_to_gate(&mut self, gid: u32) {
        let g = match self.gates.iter().find(|g| g.id == gid) { Some(g) => g.clone(), None => return };
        let bbox = match shape_display_bbox(&g.shape) {
            Some(b) => b,
            None => { self.status = "Interval gates have no 2-D extent to zoom to.".into(); return; }
        };
        let (xi, yi) = match &self.fcs {
            Some(f) => match (f.param_index(&g.x_channel), f.param_index(&g.y_channel)) {
                (Some(a), Some(b)) => (a, b),
                _ => { self.status = "Gate channels not in this sample.".into(); return; }
            },
            None => return,
        };
        let (dxmin, dxmax, dymin, dymax) = bbox;
        let xt = g.x_transform.compile();
        let yt = g.y_transform.compile();
        let mx = (dxmax - dxmin).abs().max(1e-9) * 0.15;
        let my = (dymax - dymin).abs().max(1e-9) * 0.15;
        let (x0, x1) = (xt.inverse(dxmin - mx), xt.inverse(dxmax + mx));
        let (y0, y1) = (yt.inverse(dymin - my), yt.inverse(dymax + my));
        self.x_ch = xi; self.y_ch = yi;
        self.x_lo = x0.min(x1); self.x_hi = x0.max(x1); self.x_manual = true;
        self.y_lo = y0.min(y1); self.y_hi = y0.max(y1); self.y_manual = true;
        self.scatter = None;
        self.needs_rescatter = true;
        self.status = format!("Zoomed to “{}”", g.name);
    }

    /// Drill into the gate under a double-clicked point ("gate from here"). Returns
    /// true if a gate was hit.
    pub(super) fn drill_at(&mut self, x_name: &str, y_name: &str, xt: &CompiledTransform, yt: &CompiledTransform, p: [f64; 2]) -> bool {
        match self.gate_at_point(&x_name_base(x_name), &x_name_base(y_name), xt, yt, p) {
            Some(id) => {
                self.active_pop = Some(id);
                self.new_gate_parent = Some(id);
                self.selected_gate = Some(id);
                self.scatter = None;
                if let Some(g) = self.gates.iter().find(|g| g.id == id) {
                    self.status = format!("Gating from “{}” (double-click a child to go deeper)", g.name);
                }
                true
            }
            None => false,
        }
    }

    /// Ancestor path (root → `pop`) as (id, name), for the gate-from-here breadcrumb.
    pub(super) fn population_path(&self, pop: Option<u32>) -> Vec<(u32, String)> {
        let mut chain = Vec::new();
        let mut cur = pop;
        let mut guard = 0;
        while let Some(id) = cur {
            guard += 1; if guard > 1000 { break; }
            match self.gates.iter().find(|g| g.id == id) {
                Some(g) => { chain.push((id, g.name.clone())); cur = g.parent; }
                None => break,
            }
        }
        chain.reverse();
        chain
    }

    /// Effective membership mask of a population (AND of the gate with its ancestors).
    pub(super) fn pop_mask(&self, pop: u32) -> Vec<bool> {
        let fcs = match &self.fcs { Some(f) => f, None => return Vec::new() };
        // Match the buffer guard every other engine consumer uses (audit N4).
        if self.compensated.len() < fcs.n_events * fcs.n_params() { return Vec::new(); }
        let own = compute_own_masks(&self.gates, &self.compensated, &fcs.parameters, fcs.n_events);
        let by_id: HashMap<u32, &Gate> = self.gates.iter().map(|g| (g.id, g)).collect();
        effective_mask(pop, &by_id, &own, fcs.n_events)
    }

    /// Build the reference-overlay point cloud (a faded background sample), resolving
    /// channels by NAME in the reference and using the active sample's transforms.
    pub(super) fn rebuild_ref_scatter(&mut self) {
        let ref_idx = match self.ref_sample {
            Some(i) if i < self.samples.len() && Some(i) != Some(self.active_sample) => i,
            _ => { self.ref_scatter = None; return; }
        };
        let n_params = match &self.fcs { Some(f) => f.n_params(), None => { self.ref_scatter = None; return; } };
        if n_params == 0 { self.ref_scatter = None; return; }
        let xi = self.x_ch.min(n_params - 1);
        let yi = self.y_ch.min(n_params - 1);
        let (x_name, y_name) = {
            let f = self.fcs.as_ref().unwrap();
            (f.parameters[xi].name.clone(), f.parameters[yi].name.clone())
        };
        let xt = self.cur_tf(xi).compile();
        let yt = self.cur_tf(yi).compile();

        let rf = match FcsFile::open(&self.samples[ref_idx].path) {
            Ok(f) => f, Err(_) => { self.ref_scatter = None; return; }
        };
        let (rxi, ryi) = match (rf.param_index(&x_name), rf.param_index(&y_name)) {
            (Some(a), Some(b)) => (a, b),
            _ => { self.ref_scatter = None; return; } // panel mismatch
        };
        let ev = match self.compensate_events(&rf) { Ok(e) => e, Err(_) => rf.events.clone() };
        let (ne, np) = (rf.n_events, rf.n_params());
        if ne == 0 || ev.len() < ne * np { self.ref_scatter = None; return; }
        let step = (ne / REF_OVERLAY_MAX.min(ne).max(1)).max(1);
        let points: Vec<[f64; 2]> = (0..ne).step_by(step)
            .map(|e| [xt.forward(ev[e * np + rxi]), yt.forward(ev[e * np + ryi])])
            .collect();
        self.ref_scatter = Some(RefScatter {
            ref_idx, x_ch: xi, y_ch: yi,
            x_label: self.cur_tf(xi).key(),
            y_label: self.cur_tf(yi).key(),
            points,
        });
    }

    pub(super) fn regate(&mut self) {
        let fcs = match &self.fcs { Some(f) => f, None => return };
        let n = fcs.n_params();
        if self.compensated.len() < fcs.n_events * n { return; } // not yet processed

        let own = compute_own_masks(&self.gates, &self.compensated, &fcs.parameters, fcs.n_events);
        let by_id: HashMap<u32, &Gate> = self.gates.iter().map(|g| (g.id, g)).collect();

        let mut counts = HashMap::new();
        for g in &self.gates {
            let eff = effective_mask(g.id, &by_id, &own, fcs.n_events);
            let n_in = eff.iter().filter(|&&b| b).count();
            let n_parent = match g.parent {
                Some(pid) => effective_mask(pid, &by_id, &own, fcs.n_events).iter().filter(|&&b| b).count(),
                None => fcs.n_events,
            };
            counts.insert(g.id, (n_in, n_parent));
        }
        self.gate_counts = counts;
        self.pop_stats = None; // gates changed → population stats stale
        self.hist_cache = None;
        if self.active_pop.is_some() {
            self.scatter = None; // filtered view depends on masks
            self.data_gen = self.data_gen.wrapping_add(1); // grid cells depend on masks too
        }
    }

    // ── Undo / redo (gate-tree snapshots) ─────────────────────────────

    /// Snapshot the current gate tree before a mutation. Clears the redo stack.
    pub(super) fn push_undo(&mut self) {
        let snap = self.gates.clone();
        self.push_undo_state(snap);
    }

    /// Push an explicit pre-mutation snapshot (used when the snapshot must be
    /// taken before an in-place widget edit). Clears the redo stack.
    pub(super) fn push_undo_state(&mut self, snap: Vec<Gate>) {
        const MAX: usize = 100;
        self.undo_stack.push(snap);
        if self.undo_stack.len() > MAX { self.undo_stack.remove(0); }
        self.redo_stack.clear();
    }

    pub(super) fn undo(&mut self) {
        if let Some(prev) = self.undo_stack.pop() {
            self.redo_stack.push(std::mem::replace(&mut self.gates, prev));
            self.after_gate_restore("Undo");
        } else {
            self.status = "Nothing to undo.".into();
        }
    }

    pub(super) fn redo(&mut self) {
        if let Some(next) = self.redo_stack.pop() {
            self.undo_stack.push(std::mem::replace(&mut self.gates, next));
            self.after_gate_restore("Redo");
        } else {
            self.status = "Nothing to redo.".into();
        }
    }

    /// Re-derive ids/selections and mark caches stale after restoring a snapshot.
    pub(super) fn after_gate_restore(&mut self, what: &str) {
        self.next_gate_id = self.gates.iter().map(|g| g.id).max().unwrap_or(0) + 1;
        if let Some(s) = self.selected_gate { if !self.gates.iter().any(|g| g.id == s) { self.selected_gate = None; } }
        if let Some(p) = self.new_gate_parent { if !self.gates.iter().any(|g| g.id == p) { self.new_gate_parent = None; } }
        if let Some(a) = self.active_pop { if !self.gates.iter().any(|g| g.id == a) { self.active_pop = None; } }
        if let Some(h) = self.hist_sample_pop { if !self.gates.iter().any(|g| g.id == h) { self.hist_sample_pop = None; } }
        if let Some(q) = self.qc_live_gate { if !self.gates.iter().any(|g| g.id == q) { self.qc_live_gate = None; } }
        self.hist_hidden.retain(|id| self.gates.iter().any(|g| g.id == *id));
        self.scatter = None;
        self.hist_cache = None;
        self.needs_regate = true;
        self.status = format!("{} ({} undo / {} redo)", what, self.undo_stack.len(), self.redo_stack.len());
    }

    pub(super) fn commit_gate(&mut self, shape: GateShape) {
        self.commit_gate_on(self.x_ch, self.y_ch, shape);
    }

    /// Commit a 2-D gate on an explicit channel pair (used by grid cells, which
    /// each have their own X/Y independent of the single-plot axes).
    pub(super) fn commit_gate_on(&mut self, xi: usize, yi: usize, shape: GateShape) {
        if self.fcs.is_none() { return; }
        self.push_undo();
        let fcs = match &self.fcs { Some(f) => f, None => return };
        let n = fcs.n_params();
        if n == 0 { return; }
        let xi = xi.min(n - 1);
        let yi = yi.min(n - 1);
        let id = self.next_gate_id;
        self.next_gate_id += 1;

        let gate = Gate {
            id,
            name: format!("Gate {}", id),
            parent: self.new_gate_parent,
            x_channel: fcs.parameters[xi].name.clone(),
            y_channel: fcs.parameters[yi].name.clone(),
            x_transform: self.cur_tf(xi),
            y_transform: self.cur_tf(yi),
            shape,
            quad_group: None,
        };
        self.gates.push(gate);
        self.needs_regate = true;
        self.status = format!("Added Gate {}", id);
    }

    /// Commit a quadrant gate: 4 rectangle populations split at (cx, cy) in display
    /// coords on the current X/Y channels — the natural tool for e.g. CD103×CD11b.
    pub(super) fn commit_quadrant(&mut self, cx: f64, cy: f64) {
        self.commit_quadrant_on(self.x_ch, self.y_ch, cx, cy);
    }

    pub(super) fn commit_quadrant_on(&mut self, xi: usize, yi: usize, cx: f64, cy: f64) {
        if self.fcs.is_none() { return; }
        self.push_undo();
        let fcs = match &self.fcs { Some(f) => f, None => return };
        let n = fcs.n_params();
        if n == 0 { return; }
        let xi = xi.min(n - 1);
        let yi = yi.min(n - 1);
        let xn = fcs.parameters[xi].name.clone();
        let yn = fcs.parameters[yi].name.clone();
        let (xt, yt) = (self.cur_tf(xi), self.cur_tf(yi));
        let xs = fcs.parameters[xi].label.clone().filter(|l| !l.is_empty()).unwrap_or_else(|| short_chan(&xn));
        let ys = fcs.parameters[yi].label.clone().filter(|l| !l.is_empty()).unwrap_or_else(|| short_chan(&yn));
        const BIG: f64 = 1.0e12;
        // Half-open split: the '-' side's upper edge is one ulp below the center so a
        // point exactly on a center line belongs to the '+' side only (no double-count).
        let cxm = cx.next_down();
        let cym = cy.next_down();
        // (name, x_range, y_range): UR, UL, LL, LR
        let quads = [
            (format!("{}+ {}+", xs, ys), (cx, BIG), (cy, BIG)),
            (format!("{}- {}+", xs, ys), (-BIG, cxm), (cy, BIG)),
            (format!("{}- {}-", xs, ys), (-BIG, cxm), (-BIG, cym)),
            (format!("{}+ {}-", xs, ys), (cx, BIG), (-BIG, cym)),
        ];
        let parent = self.new_gate_parent;
        let group = self.next_gate_id; // the first member's id doubles as the group id
        for (name, (x0, x1), (y0, y1)) in quads {
            let id = self.next_gate_id;
            self.next_gate_id += 1;
            self.gates.push(Gate {
                id, name, parent,
                x_channel: xn.clone(), y_channel: yn.clone(),
                x_transform: xt.clone(), y_transform: yt.clone(),
                shape: GateShape::Rect { x_min: x0, x_max: x1, y_min: y0, y_max: y1 },
                quad_group: Some(group),
            });
        }
        self.needs_regate = true;
        self.status = format!("Added linked quadrant on {}×{}", xs, ys);
    }

    /// Compensated (linear) values of channel `ci` over the active "gate-from-here"
    /// population (or all events). Used by the auto-gate suggestions.
    pub(super) fn channel_for_pop(&self, ci: usize) -> Vec<f64> {
        let fcs = match &self.fcs { Some(f) => f, None => return Vec::new() };
        let n = fcs.n_params();
        if ci >= n || self.compensated.len() < fcs.n_events * n { return Vec::new(); }
        let mask = self.active_pop.map(|p| self.pop_mask(p));
        (0..fcs.n_events)
            .filter(|&e| mask.as_ref().map(|m| m.get(e).copied().unwrap_or(false)).unwrap_or(true))
            .map(|e| self.compensated[e * n + ci])
            .collect()
    }

    /// Auto-threshold the current X channel at the density valley between its two
    /// peaks (a *suggestion* — the user adjusts it). Computed in the channel's current
    /// display space, so it works on logicle/log fluorescence.
    pub(super) fn auto_threshold(&mut self) {
        let (xi, name, np) = match &self.fcs {
            Some(f) => {
                let xi = self.x_ch.min(f.n_params().saturating_sub(1));
                (xi, f.parameters.get(xi).map(|p| p.name.clone()).unwrap_or_default(), f.n_params())
            }
            None => return,
        };
        if np == 0 { return; }
        let xt = self.cur_tf(xi);
        let ct = xt.compile();
        let vals: Vec<f64> = self.channel_for_pop(xi).iter().map(|&v| ct.forward(v)).collect();
        match crate::autogate::valley_threshold(&vals, 128) {
            Some((thr, depth)) => {
                let dmax = vals.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
                let xmax = if dmax.is_finite() && dmax > thr { dmax } else { thr };
                self.push_undo();
                let id = self.next_gate_id; self.next_gate_id += 1;
                self.gates.push(Gate {
                    id, name: format!("{}+ (auto)", short_chan(&name)),
                    parent: self.new_gate_parent,
                    x_channel: name.clone(), y_channel: name,
                    x_transform: xt.clone(), y_transform: xt,
                    shape: GateShape::Range { x_min: thr, x_max: xmax },
                    quad_group: None,
                });
                self.needs_regate = true;
                self.status = format!("Auto-threshold (valley depth {:.0}%) — review & adjust", depth * 100.0);
            }
            None => self.status = "No clear two populations on this channel — draw a gate manually.".into(),
        }
    }

    /// Suggest a singlet gate (FSC-A × FSC-H) as a diagonal band — a starting point.
    pub(super) fn suggest_singlets(&mut self) {
        let found = self.fcs.as_ref().and_then(|fcs| {
            let pick = |f: &dyn Fn(&str) -> bool| fcs.parameters.iter().position(|p| f(&p.name));
            let ai = pick(&|n| n.eq_ignore_ascii_case("FSC-A"))
                .or_else(|| pick(&|n| { let u = n.to_uppercase(); u.starts_with("FSC") && u.ends_with("-A") }));
            let hi = pick(&|n| n.eq_ignore_ascii_case("FSC-H"))
                .or_else(|| pick(&|n| { let u = n.to_uppercase(); u.starts_with("FSC") && u.ends_with("-H") }));
            match (ai, hi) {
                (Some(a), Some(h)) => Some((a, h, fcs.parameters[a].name.clone(), fcs.parameters[h].name.clone())),
                _ => None,
            }
        });
        let (ai, hi, an, hn) = match found {
            Some(x) => x,
            None => { self.status = "Need FSC-A and FSC-H channels for a singlet gate.".into(); return; }
        };
        let area = self.channel_for_pop(ai);
        let height = self.channel_for_pop(hi);
        match crate::autogate::singlet_polygon(&area, &height, 0.15) {
            Some(vertices) => {
                self.push_undo();
                let id = self.next_gate_id; self.next_gate_id += 1;
                let lin = AxisTransform::Linear; // scatter: display coords == data coords
                self.gates.push(Gate {
                    id, name: "Singlets (auto)".into(),
                    parent: self.new_gate_parent,
                    x_channel: an, y_channel: hn,
                    x_transform: lin.clone(), y_transform: lin,
                    shape: GateShape::Polygon { vertices },
                    quad_group: None,
                });
                self.x_ch = ai; self.y_ch = hi; // show FSC-A × FSC-H so the gate is visible
                self.needs_rescatter = true;
                self.needs_regate = true;
                self.status = "Suggested singlet gate on FSC-A × FSC-H — review & adjust.".into();
            }
            None => self.status = "Couldn't fit a singlet gate from the scatter data.".into(),
        }
    }

    /// Commit a 1-D interval gate on the current X channel (drawn on a histogram).
    pub(super) fn commit_range_gate(&mut self, x_min: f64, x_max: f64) {
        if self.fcs.is_none() { return; }
        self.push_undo();
        let fcs = match &self.fcs { Some(f) => f, None => return };
        let n = fcs.n_params();
        if n == 0 { return; }
        let xi = self.hist_ch.min(n - 1);
        let id = self.next_gate_id;
        self.next_gate_id += 1;
        let ch = fcs.parameters[xi].name.clone();
        let tf = self.cur_tf(xi);
        let gate = Gate {
            id,
            name: format!("Interval {}", id),
            parent: self.new_gate_parent,
            x_channel: ch.clone(),
            y_channel: ch,
            x_transform: tf.clone(),
            y_transform: tf,
            shape: GateShape::Range { x_min: x_min.min(x_max), x_max: x_min.max(x_max) },
            quad_group: None,
        };
        self.gates.push(gate);
        self.needs_regate = true;
        self.hist_cache = None;
        self.status = format!("Added interval gate {}", id);
    }

    /// Create a Boolean (AND/OR/NOT) gate combining the selected populations.
    pub(super) fn commit_boolean(&mut self, op: BoolOp, refs: Vec<u32>) {
        if refs.is_empty() { self.status = "Select at least one gate for the boolean.".into(); return; }
        if op == BoolOp::Not && refs.len() != 1 { self.status = "NOT combines exactly one gate.".into(); return; }
        self.push_undo();
        let ref_names: Vec<String> = refs.iter()
            .filter_map(|r| self.gates.iter().find(|g| g.id == *r).map(|g| g.name.clone())).collect();
        let name = match op {
            BoolOp::And => ref_names.join(" & "),
            BoolOp::Or => ref_names.join(" | "),
            BoolOp::Not => format!("NOT {}", ref_names.first().cloned().unwrap_or_default()),
        };
        let id = self.next_gate_id;
        self.next_gate_id += 1;
        self.gates.push(Gate {
            id, name, parent: self.new_gate_parent,
            x_channel: String::new(), y_channel: String::new(),
            x_transform: AxisTransform::Linear, y_transform: AxisTransform::Linear,
            shape: GateShape::Boolean { op, refs },
            quad_group: None,
        });
        self.needs_regate = true;
        self.status = "Added boolean gate".into();
    }

    /// Finish the in-progress polygon, committing it to the right channel pair —
    /// the active grid cell's channels in grid mode, else the single-plot axes.
    pub(super) fn finish_polygon(&mut self) {
        let verts = std::mem::take(&mut self.poly_vertices);
        if verts.len() >= 3 {
            if self.grid_mode {
                if let Some(c) = self.active_grid_cell {
                    let (xi, yi) = self.grid_channels.get(c).copied().unwrap_or((self.x_ch, self.y_ch));
                    self.commit_gate_on(xi, yi, GateShape::Polygon { vertices: verts });
                }
            } else {
                self.commit_gate(GateShape::Polygon { vertices: verts });
            }
        }
        self.draw_mode = DrawMode::Navigate;
        self.active_grid_cell = None;
    }

    /// Build per-population binned histogram of the current X channel (display space).
    pub(super) fn rebuild_histogram(&mut self) {
        let (n_events, n_params) = match &self.fcs {
            Some(f) => (f.n_events, f.n_params()), None => return,
        };
        if n_events == 0 || n_params == 0 || self.compensated.len() < n_events * n_params {
            return;
        }
        let xi = self.hist_ch.min(n_params - 1);
        let xt = self.cur_tf(xi).compile();
        let norm = self.hist_norm;
        let x_name = self.fcs.as_ref().map(|f| f.parameters[xi].name.clone()).unwrap_or_default();
        const B: usize = 256;

        let (centers, series) = if self.hist_mode == HistMode::Samples && self.samples.len() > 1 {
            // ── Overlay SAMPLES: stream each file once, collecting the chosen
            //    population's X display-values, then bin into a COMMON range so the
            //    curves are aligned (binning each by its own range would misalign them).
            let pop = self.hist_sample_pop;
            let mut per_sample: Vec<(String, Color32, Vec<f64>)> = Vec::new();
            let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
            for (si, s) in self.samples.iter().enumerate() {
                let fcs = match FcsFile::open(&s.path) { Ok(f) => f, Err(_) => continue };
                let cxi = match fcs.param_index(&x_name) { Some(i) => i, None => continue };
                let (ne, np) = (fcs.n_events, fcs.n_params());
                let ev = match self.compensate_events(&fcs) { Ok(e) => e, Err(_) => continue };
                if ev.len() < ne * np { continue; }

                let mask: Vec<bool> = if let Some(gid) = pop {
                    if !missing_gate_channels(&self.gates, &fcs).is_empty() { continue; }
                    let own = compute_own_masks(&self.gates, &ev, &fcs.parameters, ne);
                    let by_id: HashMap<u32, &Gate> = self.gates.iter().map(|g| (g.id, g)).collect();
                    effective_mask(gid, &by_id, &own, ne)
                } else {
                    vec![true; ne]
                };

                let vals: Vec<f64> = (0..ne).filter(|&e| mask[e])
                    .map(|e| xt.forward(ev[e * np + cxi])).collect();
                for &v in &vals {
                    if v.is_finite() { lo = lo.min(v); hi = hi.max(v); }
                }
                per_sample.push((s.name.clone(), sample_color(si), vals));
                // fcs + ev drop here → only one channel's values retained per sample
            }
            if !lo.is_finite() || !hi.is_finite() || lo >= hi { lo = 0.0; hi = 1.0; }
            let span = (hi - lo).max(1e-9);
            let centers: Vec<f64> = (0..B).map(|b| lo + (b as f64 + 0.5) * span / B as f64).collect();
            let binof = |x: f64| (((x - lo) / span * B as f64) as isize).clamp(0, B as isize - 1) as usize;
            let series = per_sample.into_iter().map(|(name, color, vals)| {
                let mut c = vec![0.0; B];
                for v in vals { c[binof(v)] += 1.0; }
                HistSeries { name, color, values: normalize_hist(c, norm) }
            }).collect();
            (centers, series)
        } else {
            // ── Overlay POPULATIONS within the active sample ──
            use rayon::prelude::*;
            let dx: Vec<f64> = (0..n_events)
                .into_par_iter()
                .map(|e| xt.forward(self.compensated[e * n_params + xi]))
                .collect();
            let (lo, hi) = data_range(&dx);
            let span = (hi - lo).max(1e-9);
            let centers: Vec<f64> = (0..B).map(|b| lo + (b as f64 + 0.5) * span / B as f64).collect();
            let binof = |x: f64| (((x - lo) / span * B as f64) as isize).clamp(0, B as isize - 1) as usize;

            let own = match &self.fcs {
                Some(fcs) => compute_own_masks(&self.gates, &self.compensated, &fcs.parameters, n_events),
                None => HashMap::new(),
            };
            let by_id: HashMap<u32, &Gate> = self.gates.iter().map(|g| (g.id, g)).collect();
            let mut series = Vec::new();
            if !self.hist_all_hidden {
                let mut c = vec![0.0; B];
                for &x in &dx { c[binof(x)] += 1.0; }
                series.push(HistSeries { name: "All events".into(), color: Color32::GRAY, values: normalize_hist(c, norm) });
            }
            for g in self.gates.iter() {
                if self.hist_hidden.contains(&g.id) { continue; }
                let eff = effective_mask(g.id, &by_id, &own, n_events);
                let mut c = vec![0.0; B];
                for e in 0..n_events {
                    if eff[e] { c[binof(dx[e])] += 1.0; }
                }
                series.push(HistSeries { name: g.name.clone(), color: gate_color(g.id).0, values: normalize_hist(c, norm) });
            }
            (centers, series)
        };

        let x_label = self.cur_tf(xi).key();
        self.hist_cache = Some(HistogramData {
            x_ch: xi, x_label, norm, mode: self.hist_mode, sample_pop: self.hist_sample_pop, centers, series,
        });
    }
}


// ── eframe::App ───────────────────────────────────────────────────────────

impl eframe::App for FlowCytoApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone(); // owned handle: frees `ui` for the panel calls below
        ctx.set_visuals(themed_visuals(self.dark_mode));

        // macOS Dock icon: assert it over the first few frames. Setting it in the
        // run_native closure does NOT stick — eframe/winit finishes launching after
        // the closure and macOS installs the default icon during that, clobbering an
        // early set. Re-applying for the first frames (after launch completes) wins.
        #[cfg(target_os = "macos")]
        if self.dock_icon_ticks < 8 {
            set_dock_icon();
            self.dock_icon_ticks += 1;
        }

        if self.needs_reprocess {
            self.reprocess();
            self.needs_reprocess = false;
            self.needs_rescatter = true;
            self.needs_regate = true;
        }
        if self.needs_regate {
            self.regate();
            self.needs_regate = false;
        }
        if self.needs_rescatter {
            self.rebuild_scatter();
            self.needs_rescatter = false;
        }
        self.poll_scatter(&ctx);
        self.poll_umap(&ctx);
        self.poll_zebra(&ctx);

        if self.draw_mode != DrawMode::Navigate {
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
        }

        #[cfg(target_os = "macos")]
        self.handle_menu_events(&ctx);
        self.handle_dropped_files(&ctx);
        self.poll_batch(&ctx);
        self.poll_qc(&ctx);
        self.poll_updates(&ctx);
        self.poll_load(&ctx);
        self.autosave_tick(&ctx);
        self.handle_keys(&ctx);

        self.panel_top(ui);
        self.panel_left(ui);
        self.panel_status(ui);
        self.panel_central(ui);

        self.help_window(&ctx);
        self.sync_viewport_title(&ctx);

        // Blocking-load feedback: a centered modal while the worker parses.
        if self.loading.is_some() {
            egui::Window::new("Loading")
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .collapsible(false)
                .resizable(false)
                .movable(false)
                .show(&ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        let name = self.loading.as_ref().map(|s| s.name.clone()).unwrap_or_default();
                        ui.label(format!("Loading {}…", name));
                    });
                });
        }

        // Crash-recovery: an autosave left by a previous session (crash, kill, or
        // plain forgetfulness) is offered back once, here, before any panel work.
        if self.autosave_prompt.is_some() {
            let mut restore = false;
            let mut discard = false;
            egui::Window::new("Unsaved session found")
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .collapsible(false)
                .resizable(false)
                .movable(false)
                .show(&ctx, |ui| {
                    ui.label("flowcyto closed without a manual session save.");
                    ui.label("Restore the unsaved workspace, or discard it?");
                    ui.horizontal(|ui| {
                        if ui.button("Restore").clicked() { restore = true; }
                        if ui.button("Discard").clicked() { discard = true; }
                    });
                });
            if restore {
                if let Some(session) = self.autosave_prompt.take() {
                    let _ = std::fs::remove_file(Self::autosave_path()); // consumed
                    self.apply_session(session, "crash autosave");
                }
            } else if discard {
                self.autosave_prompt = None;
                let _ = std::fs::remove_file(Self::autosave_path());
                self.status = "Discarded unsaved session.".into();
            }
        }

        self.poll_screenshot(&ctx);
    }

    /// eframe calls this on clean exit — stop the autosave heartbeat thread so a
    /// sleeping 2 s tick never delays process shutdown. (On a crash the thread
    /// dies with the process; that's exactly when the autosave file is wanted.)
    fn save(&mut self, _storage: &mut dyn eframe::Storage) {
        self.autosave_running.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Worker-side zebra build (runs off the UI thread): sort all events by the
/// sort channel, stride-sample the sorted order down to `zebra::MAX_COLS`
/// columns, apply the display transforms, and compute per-row extents.
fn build_zebra_cache(inp: &ZebraInput) -> ZebraCache {
    let t0 = std::time::Instant::now();
    let (rows, order) = crate::zebra::build(&inp.data, inp.n, inp.d, inp.sort_col, &inp.markers);
    // stride-sample the SORTED order, so the sampled columns spread evenly
    // along the sort gradient (file order is acquisition order).
    let cols = order.len().min(crate::zebra::MAX_COLS);
    let step = (order.len() / cols).max(1);
    let samp: Vec<usize> = order.iter().step_by(step).take(cols).copied().collect();
    let sort_ct = inp.sort_tf.compile();
    let sort_vals: Vec<f64> = samp.iter()
        .map(|&c| {
            let e = order[c];
            sort_ct.forward(inp.data[e * inp.d + inp.sort_col])
        })
        .collect();
    let out_rows: Vec<Vec<f64>> = inp.marker_tfs.iter()
        .enumerate()
        .map(|(m, tf)| {
            let ct = tf.compile();
            samp.iter().map(|&c| ct.forward(rows[m][c])).collect()
        })
        .collect();
    let extents = crate::zebra::row_extents(&out_rows);
    let tf_keys = {
        let mut k = inp.sort_tf.key();
        for tf in &inp.marker_tfs { k.push('|'); k.push_str(&tf.key()); }
        k
    };
    ZebraCache {
        rows: out_rows,
        extents,
        sort_vals,
        markers: inp.markers.clone(),
        sort_col: inp.sort_col,
        n_events: inp.n,
        tf_keys,
        gen: inp.gen,
        ms: t0.elapsed().as_millis(),
    }
}

