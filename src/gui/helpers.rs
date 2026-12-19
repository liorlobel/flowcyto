//! Small shared helpers: formatting, colours, transforms, recent-file store.

use super::*;


// ── Free helpers ────────────────────────────────────────────────────────────

/// Compensation that doesn't borrow the app — usable from a background thread.
/// Returns Ok(raw) when no matrix applies; Err only when a matrix exists but fails.
pub(super) fn compensate_for(fcs: &FcsFile, do_compensate: bool, ov: Option<&SpillOverride>) -> Result<Vec<f64>, String> {
    if !do_compensate {
        return Ok(fcs.events.clone());
    }
    if let Some(ov) = ov {
        return SpilloverMatrix::from_parts(ov.channels.clone(), &ov.rows)
            .and_then(|s| s.apply(fcs)).map_err(|e| e.to_string());
    }
    if let Some(kw) = fcs.spillover_keyword() {
        return SpilloverMatrix::from_keyword(kw)
            .and_then(|s| s.apply(fcs)).map_err(|e| e.to_string());
    }
    Ok(fcs.events.clone()) // no matrix present → uncompensated (legitimate)
}

/// Smooth + normalize raw bin counts per the chosen mode.
pub(super) fn normalize_hist(counts: Vec<f64>, norm: HistNorm) -> Vec<f64> {
    let counts = smooth_hist(&counts, 2);
    match norm {
        HistNorm::Modal => {
            let mx = counts.iter().cloned().fold(0.0_f64, f64::max).max(1e-9);
            counts.iter().map(|c| c / mx).collect()
        }
        HistNorm::Count => counts,
    }
}

/// Distinct color per overlaid sample.
pub(super) fn sample_color(i: usize) -> Color32 {
    const P: [(u8, u8, u8); 8] = [
        (60, 120, 220), (220, 80, 60), (40, 170, 90), (210, 140, 0),
        (150, 60, 200), (0, 160, 170), (230, 100, 160), (130, 130, 130),
    ];
    let (r, g, b) = P[i % 8];
    Color32::from_rgb(r, g, b)
}

/// Moving-average histogram smoothing (two passes of a (2·radius+1)-bin window),
/// so sparse populations read as smooth curves rather than spikes.
pub(super) fn smooth_hist(counts: &[f64], radius: usize) -> Vec<f64> {
    let pass = |c: &[f64]| -> Vec<f64> {
        let n = c.len();
        (0..n).map(|i| {
            let lo = i.saturating_sub(radius);
            let hi = (i + radius + 1).min(n);
            c[lo..hi].iter().sum::<f64>() / (hi - lo) as f64
        }).collect()
    };
    pass(&pass(counts))
}

/// Make a string safe to embed in a filename.
pub(super) fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

/// Per-user path where the recent-files list is stored.
pub(super) fn recent_store_path() -> Option<PathBuf> {
    let dir = if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support/flowcyto"))
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("flowcyto"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .map(|c| c.join("flowcyto"))
    };
    dir.map(|d| d.join("recent.json"))
}

/// Load the recent-files list, dropping entries that no longer exist on disk.
pub(super) fn load_recent() -> Vec<PathBuf> {
    let p = match recent_store_path() { Some(p) => p, None => return Vec::new() };
    let txt = match std::fs::read_to_string(&p) { Ok(t) => t, Err(_) => return Vec::new() };
    serde_json::from_str::<Vec<String>>(&txt).unwrap_or_default()
        .into_iter().map(PathBuf::from).filter(|p| p.exists()).collect()
}

/// Axis-aligned bounding box of a 2-D gate in display coords (xmin,xmax,ymin,ymax).
/// `None` for 1-D interval gates.
pub(super) fn shape_display_bbox(s: &GateShape) -> Option<(f64, f64, f64, f64)> {
    match s {
        GateShape::Rect { x_min, x_max, y_min, y_max } => Some((*x_min, *x_max, *y_min, *y_max)),
        GateShape::Ellipse { cx, cy, rx, ry, angle } => {
            // Half-extents of a rotated ellipse (axis-aligned box of the rotated shape).
            let (s, c) = angle.sin_cos();
            let hx = (rx * c).hypot(ry * s);
            let hy = (rx * s).hypot(ry * c);
            Some((cx - hx, cx + hx, cy - hy, cy + hy))
        }
        GateShape::Polygon { vertices } => {
            if vertices.is_empty() { return None; }
            let (mut xmn, mut xmx, mut ymn, mut ymx) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
            for v in vertices {
                xmn = xmn.min(v[0]); xmx = xmx.max(v[0]);
                ymn = ymn.min(v[1]); ymx = ymx.max(v[1]);
            }
            Some((xmn, xmx, ymn, ymx))
        }
        GateShape::Range { .. } => None,
        GateShape::Boolean { .. } => None,
    }
}

pub(super) fn shape_label(s: &GateShape) -> &'static str {
    match s {
        GateShape::Rect { .. } => "rect",
        GateShape::Ellipse { .. } => "ellipse",
        GateShape::Polygon { .. } => "polygon",
        GateShape::Range { .. } => "interval",
        GateShape::Boolean { .. } => "boolean",
    }
}

/// Default per-channel transforms: scatter/Time linear, fluorescence logicle.
pub(super) fn default_transforms(fcs: &FcsFile) -> Vec<AxisTransform> {
    fcs.parameters.iter().map(|p| {
        let n = p.name.to_uppercase();
        if n.starts_with("FSC") || n.starts_with("SSC") || n.eq_ignore_ascii_case("TIME") {
            AxisTransform::Linear
        } else {
            AxisTransform::default_logicle()
        }
    }).collect()
}

/// Carry transforms to a new sample by channel NAME (panels may differ in order),
/// falling back to defaults for channels the previous sample didn't have.
pub(super) fn rekey_transforms(
    old_fcs: Option<&FcsFile>, old_tf: &[AxisTransform], new_fcs: &FcsFile,
) -> Vec<AxisTransform> {
    let mut by_name: HashMap<String, AxisTransform> = HashMap::new();
    if let Some(of) = old_fcs {
        for (i, p) in of.parameters.iter().enumerate() {
            if let Some(t) = old_tf.get(i) {
                by_name.insert(p.name.to_uppercase(), t.clone());
            }
        }
    }
    let defaults = default_transforms(new_fcs);
    new_fcs.parameters.iter().enumerate().map(|(i, p)| {
        by_name.get(&p.name.to_uppercase()).cloned().unwrap_or_else(|| defaults[i].clone())
    }).collect()
}

/// Channels referenced by any gate that are absent from `fcs` (panel mismatch).
pub(super) fn missing_gate_channels(gates: &[crate::gating::Gate], fcs: &FcsFile) -> Vec<String> {
    let mut miss: Vec<String> = Vec::new();
    for g in gates {
        for ch in [&g.x_channel, &g.y_channel] {
            if fcs.param_index(ch).is_none() && !miss.iter().any(|m| m.eq_ignore_ascii_case(ch)) {
                miss.push(ch.clone());
            }
        }
    }
    miss
}

pub(super) fn param_full_label(f: &FcsFile, i: usize) -> String {
    let p = &f.parameters[i];
    match &p.label { Some(l) if !l.is_empty() => format!("{} ({})", p.name, l), _ => p.name.clone() }
}

/// Strip the " (stain)" suffix to recover the bare $PnN channel name.
pub(super) fn x_name_base(full: &str) -> String {
    match full.find(" (") { Some(i) => full[..i].to_string(), None => full.to_string() }
}

/// Compact channel name (drop the "-A" area suffix) for gate labels.
pub(super) fn short_chan(name: &str) -> String {
    name.strip_suffix("-A").unwrap_or(name).to_string()
}

/// Human description of a display transform (for the reproducibility report).
pub(super) fn describe_tf(t: &AxisTransform) -> String {
    match t {
        AxisTransform::Linear => "Linear".into(),
        AxisTransform::Log { .. } => "Log".into(),
        AxisTransform::Asinh { cofactor } => format!("Asinh (cofactor {})", cofactor),
        AxisTransform::Logicle { t, w, m, a } => format!("Logicle (t={}, w={}, m={}, a={})", t, w, m, a),
    }
}

/// Format a gate bound, collapsing the ±1e12 quadrant sentinels to ±∞.
pub(super) fn rb(v: f64) -> String {
    if v >= 1e11 { "+∞".into() } else if v <= -1e11 { "−∞".into() } else { format!("{:.1}", v) }
}

/// One-line gate shape description in display coordinates (for the report).
pub(super) fn shape_desc(s: &GateShape) -> String {
    match s {
        GateShape::Rect { x_min, x_max, y_min, y_max } =>
            format!("rect: X∈[{}, {}], Y∈[{}, {}]", rb(*x_min), rb(*x_max), rb(*y_min), rb(*y_max)),
        GateShape::Ellipse { cx, cy, rx, ry, angle } =>
            format!("ellipse: c=({:.1}, {:.1}), r=({:.1}, {:.1}), θ={:.0}°", cx, cy, rx, ry, angle.to_degrees()),
        GateShape::Polygon { vertices } => format!("polygon: {} vertices", vertices.len()),
        GateShape::Range { x_min, x_max } => format!("interval: [{}, {}]", rb(*x_min), rb(*x_max)),
        GateShape::Boolean { op, refs } => format!("{:?} of {} gate(s)", op, refs.len()),
    }
}

