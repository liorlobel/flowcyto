use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

use egui::{Color32, RichText, Stroke};
use egui_extras::{Column, TableBuilder};
use egui_phosphor::regular as icon;
use egui_plot::{
    GridMark, Legend, Line, Plot, PlotBounds, PlotImage, PlotPoint, PlotPoints, Points,
    Polygon as PlotPolygon, Text as PlotText,
};

use crate::compensation::{
    compute_spillover, fluor_token_in_filename, format_spillover, load_matrix_file,
    max_off_diagonal, parse_spillover, save_matrix_file, SpilloverMatrix,
};
use crate::fcs_write;
use crate::fcs::FcsFile;
use crate::qc;
use crate::gating::{compute_own_masks, effective_mask, BoolOp, Gate, GateShape};
use crate::popstats::{
    append_long_csv, append_long_csv_grouped, population_stats, PopulationStatsTable,
    LONG_CSV_HEADER, LONG_CSV_HEADER_GROUPED,
};
use crate::transform::{AxisTransform, CompiledTransform};

// Split out of the original single-file GUI: the app struct, shared types and
// constants live here; the panels and data maths live in the submodules below.
// Every submodule starts with `use super::*;`, so it sees the imports, constants
// and types declared in this file.
mod app;
mod batch;
mod channels;
mod gates;
mod helpers;
mod histogram;
mod menu;
mod plot;
mod qc_tab;
mod scatter_data;
mod session;
mod shape_ops;
mod spillover;
mod stats;
mod theme;
mod titration;
mod ui_shell;
mod umap_view;
mod zebra_view;

#[allow(unused_imports)]
use app::*;
#[allow(unused_imports)]
use batch::*;
#[allow(unused_imports)]
use channels::*;
#[allow(unused_imports)]
use gates::*;
#[allow(unused_imports)]
use helpers::*;
#[allow(unused_imports)]
use histogram::*;
#[allow(unused_imports)]
use menu::*;
#[allow(unused_imports)]
use plot::*;
#[allow(unused_imports)]
use qc_tab::*;
#[allow(unused_imports)]
use scatter_data::*;
#[allow(unused_imports)]
use session::*;
#[allow(unused_imports)]
use shape_ops::*;
#[allow(unused_imports)]
use spillover::*;
#[allow(unused_imports)]
use stats::*;
#[allow(unused_imports)]
use theme::*;
#[allow(unused_imports)]
use titration::*;
#[allow(unused_imports)]
use ui_shell::*;
#[allow(unused_imports)]
use umap_view::*;
#[allow(unused_imports)]
use zebra_view::*;

const MAX_SCATTER: usize = 20_000;
const DENSITY_BINS: usize = 160;
const N_BUCKETS: usize = 14;
/// Squared normalized distance (fraction of plot size) within which a click on the
/// first polygon vertex closes the polygon — generous so it's easy to hit.
const POLY_CLOSE_SQ: f64 = 0.0036; // ~6% of the plot's width/height
/// Rect/ellipse drags smaller than this (squared, normalized) are ignored, so a
/// stray click-with-jitter doesn't create a tiny accidental gate.
const MIN_DRAG_SQ: f64 = 0.00035; // ~1.9% of the plot's width/height
const QC_MIN_EVENTS: usize = 5_000;   // tubes below this are flagged in the Samples list
const QC_MIN_VIABLE: f64 = 50.0;      // %viable below this is flagged
const QC_FLOW_DEV: f64 = 40.0;        // flow-rate bin deviation % above this is flagged
const QC_MARGIN_PCT: f64 = 1.0;       // saturated/margin % above this is flagged
const QC_FLOW_BINS: usize = 20;       // time bins for the flow-rate check
const REF_OVERLAY_MAX: usize = 8_000; // points drawn for a reference-overlay sample

/// Compact event count: 141 → "141", 13897 → "13.9k", 354295 → "354.3k".
fn fmt_count(n: usize) -> String {
    if n >= 1_000_000 { format!("{:.1}M", n as f64 / 1e6) }
    else if n >= 1000 { format!("{:.1}k", n as f64 / 1e3) }
    else { n.to_string() }
}


// ── State ─────────────────────────────────────────────────────────────────

#[derive(PartialEq, Clone, Copy)]
enum DrawMode { Navigate, Rect, Ellipse, Polygon, Quadrant, Edit }

#[derive(PartialEq, Clone, Copy)]
enum ActiveTab { Plot, Histogram, Stats, Batch, Spillover, QC, Titration }

#[derive(PartialEq, Clone, Copy)]
enum BatchMetric { PctParent, PctTotal, Mfi }

impl BatchMetric {
    pub(super) fn label(self) -> &'static str {
        match self { BatchMetric::PctParent => "% parent", BatchMetric::PctTotal => "% total", BatchMetric::Mfi => "MFI" }
    }
}

/// Cached density buckets for one cell of the 2×2 grid view.
struct GridCell {
    xi: usize,
    yi: usize,
    x_label: String,
    y_label: String,
    pop: Option<u32>,               // active "gate from here" population this was built for
    gen: u64,                       // data generation this was built for
    buckets: Vec<Vec<[f64; 2]>>,
}

struct ScatterCache {
    buckets: Vec<Vec<[f64; 2]>>,
    x_ch: usize,
    y_ch: usize,
    x_label: String,  // transform short label, to detect changes
    y_label: String,
    pop: Option<u32>, // active population the plot is restricted to (gate-from-here)
    back_pts: Vec<[f64; 2]>, // parent population events (greyed) when backgating
    contours: Vec<[[f64; 2]; 2]>, // iso-density contour line segments (display coords)
    heat: Option<HeatGrid>, // density grid for the filled-heatmap render mode
}

/// Per-bin normalized density (sqrt-scaled, 0 = empty) for the filled heatmap,
/// with the display-coord extent it spans.
struct HeatGrid {
    t: Vec<f32>,      // len n*n, index = by*n + bx
    n: usize,
    extent: [f64; 4], // [xmin, xmax, ymin, ymax] in display coords
}

/// One cell of the N×N compensation cross-check: a density scatter (display space) plus
/// a residual mis-compensation flag (linear-space heuristic). Empty/None on the diagonal.
struct CompCell {
    buckets: Vec<Vec<[f64; 2]>>,
    residual: Option<f64>,
}

/// Cached N×N compensation cross-check over the spillover channels. Rebuilt only when the
/// section is open and a key changes (data/compensate/override/transform/population).
struct CompCheck {
    gen: u64,
    pop: Option<u32>,
    comp: bool,
    tkey: String,
    chans: Vec<(usize, String)>, // (param index, name) of the spillover channels
    cells: Vec<CompCell>,        // row-major r*N + c (x = column channel, y = row channel)
}

/// A user-supplied / edited spillover matrix that overrides the embedded one.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct SpillOverride {
    channels: Vec<String>,
    rows: Vec<Vec<f64>>,
}

/// A saved analysis session — enough to reopen the workspace and resume.
#[derive(serde::Serialize, serde::Deserialize)]
struct Session {
    sample_paths: Vec<PathBuf>,
    #[serde(default)]
    groups: Vec<String>,
    #[serde(default)]
    active_sample: usize,
    do_compensate: bool,
    #[serde(default)]
    dark_mode: bool,
    #[serde(default)]
    viridis: bool, // legacy (pre-0.1.9); superseded by `colormap`
    #[serde(default)]
    colormap: Option<String>,
    channel_tf: Vec<AxisTransform>,
    x_ch: usize,
    y_ch: usize,
    #[serde(default)]
    hist_ch: usize,
    gates: Vec<Gate>,
    #[serde(default)]
    spill_override: Option<SpillOverride>,
}

/// What a background sample-load worker produces: the parsed file plus its
/// compensated event buffer, computed off the UI thread so large files don't
/// freeze the window.
struct LoadedSample {
    fcs: FcsFile,
    compensated: Vec<f64>,
    do_compensate: bool,
}

/// An in-flight background load: channel receiver + which sample/mode to apply
/// when the worker finishes.
struct LoadState {
    rx: std::sync::mpsc::Receiver<Result<LoadedSample, String>>,
    name: String,
    index: usize,
    fresh: bool,
}

/// Everything a scatter-rebuild worker needs. The UI thread does only the cheap
/// parts (gather the two raw channels, filter the population/backgate indices);
/// the heavy work — transforms, density histogram, buckets, contours, heat grid —
/// runs in `compute_scatter` off-thread.
struct ScatterInput {
    raw_x: Vec<f64>,      // raw values of channel xi, one per event
    raw_y: Vec<f64>,      // raw values of channel yi, one per event
    xt: AxisTransform,
    yt: AxisTransform,
    kept: Vec<usize>,     // event indices inside the active population
    back_idx: Vec<usize>, // parent-population indices for backgating (empty = off)
    show_contours: bool,
    xi: usize,
    yi: usize,
    pop: Option<u32>,
}

/// In-flight scatter rebuild; the result lands in `self.scatter` via `poll_scatter`.
struct ScatterJob {
    rx: std::sync::mpsc::Receiver<ScatterCache>,
}

/// Everything a UMAP-compute worker needs — all owned, so the thread never
/// touches app state. `data` is row-major n×d: compensated events compressed
/// with asinh(x/150), restricted to the evenly-spaced subsample chosen at
/// gather time.
struct UmapInput {
    data: Vec<f64>,
    n: usize,
    d: usize,
    params: crate::umap::UmapParams,
    gen: u64,
    max_points: usize,
    n_events: usize,
}

/// In-flight UMAP compute; the result lands in `self.umap` via `poll_umap`.
struct UmapJob {
    rx: Receiver<UmapCache>,
}

/// Finished embedding. `points` are in embedding units (arbitrary scale);
/// the settings fields feed the staleness check that triggers a rebuild.
struct UmapCache {
    points: Vec<[f64; 2]>,
    gen: u64,
    max_points: usize,
    neighbors: usize,
    n_events: usize,
    n_params: usize,
    ms: u128,
}

/// Everything a zebra-plot build worker needs — all owned.
struct ZebraInput {
    data: Vec<f64>,              // raw compensated events, row-major n×d
    n: usize,
    d: usize,
    sort_col: usize,
    sort_tf: AxisTransform,
    markers: Vec<usize>,
    marker_tfs: Vec<AxisTransform>, // aligned with `markers`
    gen: u64,
}

/// In-flight zebra build; the result lands in `self.zebra` via `poll_zebra`.
struct ZebraJob {
    rx: Receiver<ZebraCache>,
}

/// Finished zebra build: display-space rows (one per marker, one per sampled
/// column), per-row extents for colouring, and the settings they were built
/// with (staleness check — `tf_keys` follows the M1 discipline: transform
/// parameter edits must invalidate).
struct ZebraCache {
    rows: Vec<Vec<f64>>,
    extents: Vec<(f64, f64)>,
    sort_vals: Vec<f64>, // display-space sort value per column (info readout)
    markers: Vec<usize>,
    sort_col: usize,
    n_events: usize,
    tf_keys: String,
    gen: u64,
    ms: u128,
}

#[derive(Clone, Copy, PartialEq)]
enum HistNorm { Modal, Count }

#[derive(Clone, Copy, PartialEq)]
enum HistMode { Populations, Samples }

struct HistSeries {
    name: String,
    color: Color32,
    values: Vec<f64>, // per-bin, normalized per `HistNorm`
}

struct HistogramData {
    x_ch: usize,
    x_label: String, // transform short-label, for staleness detection
    norm: HistNorm,
    mode: HistMode,
    sample_pop: Option<u32>,
    centers: Vec<f64>, // bin centers in display coords
    series: Vec<HistSeries>,
}

/// A sample in the workspace. Only the *active* sample's events are held in
/// memory (`self.fcs`/`self.compensated`); the rest are just path + name.
struct SampleRef {
    path: PathBuf,
    name: String,
    n_events: Option<usize>, // from a lightweight $TOT read, for QC display
    group: String,           // user condition/group tag, carried into the batch CSV
}

/// Cached points of a reference sample overlaid behind the active scatter.
struct RefScatter {
    ref_idx: usize,
    x_ch: usize,
    y_ch: usize,
    x_label: String,
    y_label: String,
    points: Vec<[f64; 2]>,
}

/// Result of a streamed batch run — per-sample population stat tables + skips.
struct BatchResult {
    tables: Vec<(String, String, PopulationStatsTable)>, // (group, sample, table)
    skipped: Vec<(String, String)>, // (sample, reason)
}

/// Messages streamed from the background batch worker to the UI thread.
enum BatchMsg {
    Progress { done: usize, total: usize, name: String },
    Table(String, String, PopulationStatsTable), // (group, sample, table)
    Skip(String, String),                        // (sample, reason)
    Done,
}

/// One row of the QC scan — per-tube acquisition-quality summary.
#[derive(Clone)]
struct QcRow {
    group: String,
    name: String,
    n_events: usize,
    viable: Option<f64>,              // designated live gate's % of parent (None = not set)
    flow_dev: Option<f64>,            // flow-rate max deviation %, None = no usable Time
    flow_bins: Vec<usize>,            // per-bin event counts (sparkline)
    worst_margin: Option<(String, f64)>, // (channel, % saturated)
    flags: Vec<String>,              // human-readable reasons, empty = pass
}

enum QcMsg {
    Progress { done: usize, total: usize, name: String },
    Row(Box<QcRow>),
    Skip(String, String),
    Done,
}

pub struct FlowCytoApp {
    fcs: Option<FcsFile>,            // the ACTIVE sample's parsed file
    file_path: Option<PathBuf>,
    compensated: Vec<f64>,           // active sample: raw → optional compensate (DATA space)

    recent_files: Vec<PathBuf>,      // recently opened FCS paths (most-recent first)

    // Workspace of samples (active one is loaded into `fcs`/`compensated`).
    samples: Vec<SampleRef>,
    active_sample: usize,
    batch: Option<BatchResult>,
    batch_channel: usize,            // channel index whose MFI shows in the batch table
    batch_plot_pop: Option<u32>,     // population charted across samples in the Batch tab (None = none)
    batch_plot_metric: BatchMetric,  // which stat the batch chart shows
    batch_rx: Option<Receiver<BatchMsg>>,        // streamed results from the worker thread
    batch_cancel: Option<Arc<AtomicBool>>,       // set to stop the worker early
    batch_progress: Option<(usize, usize)>,      // (done, total) while a batch runs
    // Titration tab — per-sample stain index across a dilution series (reads batch results).
    titration_channel: usize,                    // channel-union index = the titrated fluorochrome
    titration_pos: Option<u32>,                  // positive population gate id (None = unset)
    titration_neg: Option<u32>,                  // negative population gate id (None = "All events")
    titration_logx: bool,                        // log-scale the concentration (dose) axis
    comp_check_cache: Option<CompCheck>,         // N×N compensation cross-check (Spillover tab)
    // QC suite — per-tube acquisition quality, streamed like the batch.
    qc_live_gate: Option<u32>,                   // gate designated as the viability population
    qc_rows: Vec<QcRow>,
    qc_rx: Option<Receiver<QcMsg>>,
    qc_cancel: Option<Arc<AtomicBool>>,
    qc_progress: Option<(usize, usize)>,
    // Manual update check (the app's only network path; fires only on explicit click).
    update_rx: Option<Receiver<Result<crate::update::UpdateInfo, String>>>,
    update_msg: Option<String>,                  // last update-check result message
    update_found: Option<crate::update::UpdateInfo>, // Some when a newer release exists
    ref_sample: Option<usize>,       // reference sample overlaid behind the active scatter
    ref_scatter: Option<RefScatter>,

    do_compensate: bool,
    dark_mode: bool,
    colormap: ColorMap,
    cursor_label: Option<String>, // live data-coords readout under the plot cursor
    last_plot_rect: Option<egui::Rect>, // screen rect of the most recent plot (for PNG crop)
    screenshot_slot: Arc<Mutex<Option<image::RgbaImage>>>, // cropped frame handed over by egui's capture thread
    #[cfg(target_os = "macos")]
    dock_icon_ticks: u8,                // frames over which to (re)assert the Dock icon

    /// When Some, this matrix replaces the embedded $SPILLOVER everywhere.
    spill_override: Option<SpillOverride>,

    channel_tf: Vec<AxisTransform>,  // per-channel display transform
    x_ch: usize,
    y_ch: usize,

    // manual axis limits (DATA units)
    x_manual: bool,
    x_lo: f64,
    x_hi: f64,
    y_manual: bool,
    y_lo: f64,
    y_hi: f64,

    scatter: Option<ScatterCache>,
    grid_mode: bool,                  // Plot tab: show a grid of plots
    grid_cols: usize,                 // grid columns (1..=6)
    grid_rows: usize,                 // grid rows (1..=6)
    grid_channels: Vec<(usize, usize)>, // per-cell (x, y) channel indices
    grid_cache: Vec<Option<GridCell>>,  // per-cell density-bucket cache
    active_grid_cell: Option<usize>,    // cell index owning the in-progress draw gesture
    data_gen: u64,                    // bumped whenever compensated data changes

    // UMAP view (Plot tab layout) — 2-D embedding of all channels
    umap_mode: bool,                  // show the UMAP embedding instead of a channel scatter
    umap_max_points: usize,           // events fed to the embedding (2k / 5k / 10k)
    umap_neighbors: usize,            // fuzzy-graph neighbours k
    umap: Option<UmapCache>,          // latest embedding (staleness-checked via gen + settings)
    umap_job: Option<UmapJob>,        // background UMAP compute in flight

    // Zebra view (Plot tab layout) — events sorted along one axis, markers as bands
    zebra_mode: bool,                 // show the zebra strip plot instead of a channel scatter
    zebra_sort: usize,                // parameter index the events are sorted by
    zebra_markers: Vec<usize>,        // parameter indices drawn as rows
    zebra: Option<ZebraCache>,        // latest build (staleness-checked via gen + settings + tf keys)
    zebra_job: Option<ZebraJob>,      // background zebra build in flight

    gates: Vec<Gate>,
    undo_stack: Vec<Vec<Gate>>, // gate-tree snapshots for undo (pre-mutation states)
    redo_stack: Vec<Vec<Gate>>,
    next_gate_id: u32,
    gate_counts: HashMap<u32, (usize, usize)>, // id → (n_in_effective, n_parent)
    new_gate_parent: Option<u32>,
    bool_op: BoolOp,                          // op for the boolean-gate builder
    bool_refs: std::collections::HashSet<u32>, // gates selected in the boolean-gate builder

    draw_mode: DrawMode,
    drag_start: Option<[f64; 2]>,
    drag_current: Option<[f64; 2]>,
    poly_vertices: Vec<[f64; 2]>,
    selected_gate: Option<u32>,   // gate selected in the tree → shown in the numeric inspector
    active_pop: Option<u32>,      // "gate from here": plot restricted to this population's events
    backgate: bool,               // show the active population's PARENT events greyed behind it
    show_contours: bool,          // overlay iso-density contour lines (Plot tab)
    density_fill: bool,           // render a filled density heatmap instead of dots
    lock_view: bool,              // freeze plot pan/zoom so the view holds still while gating
    fit_view: bool,              // one-shot: reframe the next plot to the data extent
    scatter_hidden: std::collections::HashSet<u32>, // gate ids hidden on the scatter overlay
    grab_handle: Option<usize>,   // which handle of the selected gate is being dragged (Edit mode)
    gate_move_last: Option<[f64; 2]>, // last cursor pos (gate-display coords) while dragging a gate body

    pop_stats: Option<PopulationStatsTable>, // cached per-population table (Stats tab)

    // Histogram tab state
    hist_ch: usize,                    // channel histogrammed (independent of the Plot X axis)
    hist_norm: HistNorm,
    hist_mode: HistMode,               // overlay populations (1 sample) or samples
    hist_sample_pop: Option<u32>,      // in Samples mode: which population to histogram (None = all)
    hist_hidden: std::collections::HashSet<u32>, // gate ids hidden in overlay
    hist_all_hidden: bool,
    hist_draw_interval: bool,
    hist_cache: Option<HistogramData>,

    active_tab: ActiveTab,
    status: String,
    show_help: bool,              // keyboard-shortcuts overlay (F1 / ?)
    viewport_title: String,       // last title sent to the OS (only re-sent on change)
    loading: Option<LoadState>,   // background sample load in flight (parse + compensate)
    scatter_job: Option<ScatterJob>, // background scatter rebuild in flight

    // Crash-recovery autosave (Batch C): throttled mirror of the session JSON in
    // the temp dir, offered back on the next launch. See `autosave_tick`.
    autosave_timer: f32,          // seconds since last autosave attempt
    autosave_disabled: bool,      // temp dir unwritable — stop trying
    autosave_checked: bool,       // first-frame restore check done
    autosave_prompt: Option<Session>, // unsaved session awaiting a restore/discard choice
    autosave_heartbeat: Option<std::thread::JoinHandle<()>>, // pings an idle window so autosave ticks
    autosave_running: std::sync::Arc<std::sync::atomic::AtomicBool>, // false on clean exit → thread stops

    needs_reprocess: bool,
    needs_rescatter: bool,
    needs_regate: bool,

    #[cfg(target_os = "macos")]
    menu: Option<MenuState>, // native macOS menu bar (built once the NSApp exists)
}

impl Default for FlowCytoApp {
    fn default() -> Self {
        FlowCytoApp {
            fcs: None, file_path: None, compensated: Vec::new(),
            recent_files: Vec::new(),
            samples: Vec::new(), active_sample: 0, batch: None, batch_channel: 0,
            batch_plot_pop: None, batch_plot_metric: BatchMetric::PctParent,
            batch_rx: None, batch_cancel: None, batch_progress: None,
            titration_channel: 0, titration_pos: None, titration_neg: None, titration_logx: true,
            comp_check_cache: None,
            qc_live_gate: None, qc_rows: Vec::new(), qc_rx: None, qc_cancel: None, qc_progress: None,
            update_rx: None, update_msg: None, update_found: None,
            ref_sample: None, ref_scatter: None,
            do_compensate: false, dark_mode: true,
            colormap: ColorMap::Viridis,
            cursor_label: None,
            last_plot_rect: None,
            screenshot_slot: Arc::new(Mutex::new(None)),
            #[cfg(target_os = "macos")]
            dock_icon_ticks: 0,
            spill_override: None,
            channel_tf: Vec::new(), x_ch: 0, y_ch: 1,
            x_manual: false, x_lo: 0.0, x_hi: 262144.0,
            y_manual: false, y_lo: 0.0, y_hi: 262144.0,
            scatter: None,
            grid_mode: false,
            grid_cols: 2,
            grid_rows: 2,
            grid_channels: vec![(0, 1), (0, 2), (0, 3), (1, 2)],
            grid_cache: vec![None, None, None, None],
            active_grid_cell: None,
            data_gen: 0,
            umap_mode: false,
            umap_max_points: 5_000,
            umap_neighbors: 15,
            umap: None,
            umap_job: None,
            zebra_mode: false,
            zebra_sort: 0,
            zebra_markers: Vec::new(),
            zebra: None,
            zebra_job: None,
            gates: Vec::new(), undo_stack: Vec::new(), redo_stack: Vec::new(), next_gate_id: 1,
            gate_counts: HashMap::new(), new_gate_parent: None,
            bool_op: BoolOp::And, bool_refs: std::collections::HashSet::new(),
            draw_mode: DrawMode::Navigate,
            drag_start: None, drag_current: None, poly_vertices: Vec::new(),
            selected_gate: None,
            active_pop: None,
            backgate: false,
            show_contours: false,
            density_fill: false,
            lock_view: true,
            fit_view: false,
            scatter_hidden: std::collections::HashSet::new(),
            grab_handle: None,
            gate_move_last: None,
            pop_stats: None,
            hist_ch: 0,
            hist_norm: HistNorm::Modal,
            hist_mode: HistMode::Populations,
            hist_sample_pop: None,
            hist_hidden: std::collections::HashSet::new(),
            hist_all_hidden: false,
            hist_draw_interval: false,
            hist_cache: None,
            active_tab: ActiveTab::Plot,
            status: "Open an FCS file to begin.".into(),
            show_help: false,
            viewport_title: "flowcyto".into(),
            loading: None,
            scatter_job: None,
            autosave_timer: 0.0,
            autosave_disabled: false,
            autosave_checked: false,
            autosave_prompt: None,
            autosave_heartbeat: None,
            autosave_running: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            needs_reprocess: false, needs_rescatter: false, needs_regate: false,
            #[cfg(target_os = "macos")]
            menu: None,
        }
    }
}

pub fn run_gui(initial_file: Option<&Path>) {
    // Window/taskbar icon: effective on Windows + Linux/X11. On Windows this sets it
    // via WM_SETICON, independent of the .exe's embedded resource icon (which winit
    // does not install on its window class — it registers with hIcon = 0). No-op on
    // macOS; `set_dock_icon` covers that from `update()`.
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1500.0_f32, 950.0_f32]).with_title("flowcyto")
        // app_id = the Wayland app_id / X11 WM_CLASS. Matching the installed
        // `flowcyto.desktop` basename lets the compositor pick up the taskbar icon
        // on Wayland (where `with_icon` is a no-op, like macOS).
        .with_app_id("flowcyto");
    if let Some(icon) = app_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native("flowcyto", options, Box::new(|cc| {
        setup_fonts(&cc.egui_ctx);
        setup_style(&cc.egui_ctx);
        let mut app = FlowCytoApp { recent_files: load_recent(), ..Default::default() };
        if let Some(p) = initial_file { app.load_file(p); }
        #[cfg(target_os = "macos")]
        { app.menu = Some(build_menu()); }
        Ok(Box::new(app))
    })).expect("failed to launch GUI");
}
