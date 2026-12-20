use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::fcs::Parameter;
use crate::transform::AxisTransform;

/// A 2-D gate.
///
/// Geometry is stored in **display (transformed) coordinates** — the space the
/// user actually draws in. The transform context binds to the *channel*
/// (`x_channel` + `x_transform`), so a gate keeps its meaning no matter which
/// axis a channel is parked on. Membership re-applies these transforms to the
/// data before the geometric test.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Gate {
    pub id: u32,
    pub name: String,
    #[serde(default)]
    pub parent: Option<u32>,
    pub x_channel: String,
    pub y_channel: String,
    #[serde(default)]
    pub x_transform: AxisTransform,
    #[serde(default)]
    pub y_transform: AxisTransform,
    pub shape: GateShape,
    /// Quadrant linkage: the four rects of one quadrant share a group id, so their
    /// common center can be moved together. `None` for ordinary gates.
    #[serde(default)]
    pub quad_group: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum GateShape {
    /// Axis-aligned rectangle in display coordinates.
    Rect { x_min: f64, x_max: f64, y_min: f64, y_max: f64 },
    /// Ellipse in display coordinates (rotation in radians, 0 = axis-aligned).
    Ellipse { cx: f64, cy: f64, rx: f64, ry: f64, angle: f64 },
    /// Polygon in display coordinates (auto-closed).
    Polygon { vertices: Vec<[f64; 2]> },
    /// 1-D interval on the x channel only (drawn on a histogram). `y` is ignored;
    /// for such gates the Gate's y_channel/y_transform mirror x.
    Range { x_min: f64, x_max: f64 },
    /// Logical combination of other gates' populations (AND / OR / NOT). Not drawn
    /// on the plot; membership comes from the referenced gates' effective masks.
    Boolean { op: BoolOp, refs: Vec<u32> },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoolOp { And, Or, Not }

impl GateShape {
    /// Point-in-shape test, in display coordinates.
    pub fn contains(&self, x: f64, y: f64) -> bool {
        match self {
            GateShape::Rect { x_min, x_max, y_min, y_max } => {
                x >= *x_min && x <= *x_max && y >= *y_min && y <= *y_max
            }
            GateShape::Ellipse { cx, cy, rx, ry, angle } => {
                if *rx <= 0.0 || *ry <= 0.0 { return false; }
                let (s, c) = angle.sin_cos();
                let dx = x - cx;
                let dy = y - cy;
                // rotate point into ellipse-local frame
                let xl = dx * c + dy * s;
                let yl = -dx * s + dy * c;
                (xl / rx).powi(2) + (yl / ry).powi(2) <= 1.0
            }
            GateShape::Polygon { vertices } => point_in_polygon(x, y, vertices),
            GateShape::Range { x_min, x_max } => x >= *x_min && x <= *x_max,
            GateShape::Boolean { .. } => false, // not geometric — handled by compute_own_masks
        }
    }

    /// Outline as a closed list of display-space points (for rendering).
    pub fn outline(&self) -> Vec<[f64; 2]> {
        match self {
            GateShape::Rect { x_min, x_max, y_min, y_max } => vec![
                [*x_min, *y_min], [*x_max, *y_min],
                [*x_max, *y_max], [*x_min, *y_max], [*x_min, *y_min],
            ],
            GateShape::Ellipse { cx, cy, rx, ry, angle } => {
                let (s, c) = angle.sin_cos();
                let n = 64;
                (0..=n).map(|i| {
                    let th = std::f64::consts::TAU * i as f64 / n as f64;
                    let ex = rx * th.cos();
                    let ey = ry * th.sin();
                    [cx + ex * c - ey * s, cy + ex * s + ey * c]
                }).collect()
            }
            GateShape::Polygon { vertices } => {
                let mut v: Vec<[f64; 2]> = vertices.clone();
                if let Some(first) = vertices.first() {
                    v.push(*first);
                }
                v
            }
            // Range is rendered specially on the histogram; no 2-D outline.
            GateShape::Range { .. } => Vec::new(),
            GateShape::Boolean { .. } => Vec::new(), // not drawn on the plot
        }
    }

    /// A representative point for placing the gate label.
    pub fn label_anchor(&self) -> [f64; 2] {
        match self {
            GateShape::Rect { x_min, x_max, y_max, .. } => [(x_min + x_max) / 2.0, *y_max],
            GateShape::Ellipse { cx, cy, ry, .. } => [*cx, *cy + *ry],
            GateShape::Polygon { vertices } => {
                if vertices.is_empty() { return [0.0, 0.0]; }
                let n = vertices.len() as f64;
                let cx = vertices.iter().map(|p| p[0]).sum::<f64>() / n;
                let cy = vertices.iter().map(|p| p[1])
                    .max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
                    .unwrap_or(0.0);
                [cx, cy]
            }
            GateShape::Range { x_min, x_max } => [(x_min + x_max) / 2.0, 0.0],
            GateShape::Boolean { .. } => [0.0, 0.0],
        }
    }
}

/// "Own" membership mask for a single gate (geometric test only, no parent).
pub fn gate_membership(
    gate: &Gate,
    events: &[f64],
    params: &[Parameter],
    n_events: usize,
    n_params: usize,
) -> Result<Vec<bool>> {
    // Boolean gates aren't geometric — their mask is built by `compute_own_masks`.
    if let GateShape::Boolean { .. } = gate.shape {
        return Ok(vec![false; n_events]);
    }
    let xi = param_idx(params, &gate.x_channel)?;
    let yi = param_idx(params, &gate.y_channel)?;
    let xt = gate.x_transform.compile();
    let yt = gate.y_transform.compile();

    // Parallel over events: each test is an independent pure map (same result
    // regardless of thread split), so the mask is bit-identical to sequential.
    use rayon::prelude::*;
    let mask: Vec<bool> = (0..n_events)
        .into_par_iter()
        .map(|ev| {
            let base = ev * n_params;
            let dx = xt.forward(events[base + xi]);
            let dy = yt.forward(events[base + yi]);
            gate.shape.contains(dx, dy)
        })
        .collect();
    Ok(mask)
}

/// Depth-first ordering of gates as (id, depth) — parents before children.
pub fn gate_tree_order(gates: &[Gate]) -> Vec<(u32, usize)> {
    let mut out = Vec::new();
    fn visit(gates: &[Gate], parent: Option<u32>, depth: usize, out: &mut Vec<(u32, usize)>) {
        for g in gates.iter().filter(|g| g.parent == parent) {
            out.push((g.id, depth));
            visit(gates, Some(g.id), depth + 1, out);
        }
    }
    visit(gates, None, 0, &mut out);
    // Append any orphans (parent id not present) so nothing is dropped.
    for g in gates {
        if !out.iter().any(|(id, _)| *id == g.id) {
            out.push((g.id, 0));
        }
    }
    out
}

/// Own membership masks for every gate, handling both geometric gates and Boolean
/// (AND/OR/NOT) combinations of other gates' *effective* populations. Boolean gates
/// are resolved in dependency order (a Boolean may reference another Boolean).
pub fn compute_own_masks(
    gates: &[Gate],
    events: &[f64],
    params: &[Parameter],
    n_events: usize,
) -> std::collections::HashMap<u32, Vec<bool>> {
    let n_params = params.len();
    let mut own: HashMap<u32, Vec<bool>> = HashMap::new();
    // Gates whose membership cannot be *evaluated* on this sample (e.g. their channel
    // is absent). This is distinct from "evaluated to empty": a Boolean NOT/OR of an
    // unevaluable population must itself be unevaluable (all-false), NOT inflate to the
    // parent count. (A NOT of a *legitimately empty* gate correctly stays all-true.)
    let mut unevaluable: HashSet<u32> = HashSet::new();
    // Pass 1: geometric gates.
    for g in gates {
        if !matches!(g.shape, GateShape::Boolean { .. }) {
            match gate_membership(g, events, params, n_events, n_params) {
                Ok(m) => { own.insert(g.id, m); }
                Err(_) => { own.insert(g.id, vec![false; n_events]); unevaluable.insert(g.id); }
            }
        }
    }
    let by_id: HashMap<u32, &Gate> = gates.iter().map(|g| (g.id, g)).collect();
    // Pass 2: resolve Boolean gates whose refs (and their ancestors) are all ready.
    let mut pending: Vec<&Gate> = gates.iter().filter(|g| matches!(g.shape, GateShape::Boolean { .. })).collect();
    let mut guard = 0;
    while !pending.is_empty() {
        guard += 1;
        let mut still = Vec::new();
        let mut progressed = false;
        for g in pending {
            if let GateShape::Boolean { op, refs } = &g.shape {
                let ready = refs.iter().all(|r| ref_ready(*r, &by_id, &own));
                if !ready || guard > 1000 {
                    if guard > 1000 { own.insert(g.id, vec![false; n_events]); }
                    else { still.push(g); }
                    continue;
                }
                // If any referenced population is unevaluable (itself or via an
                // unevaluable ancestor), this combination can't be evaluated either —
                // mark it all-false rather than inverting/dropping a missing input.
                if refs.iter().any(|r| eff_unevaluable(*r, &by_id, &unevaluable)) {
                    own.insert(g.id, vec![false; n_events]);
                    unevaluable.insert(g.id);
                } else {
                    own.insert(g.id, boolean_mask(*op, refs, &by_id, &own, n_events));
                }
                progressed = true;
            }
        }
        pending = still;
        if !progressed {
            for g in &pending { own.insert(g.id, vec![false; n_events]); } // unresolvable (cycle/missing)
            break;
        }
    }
    own
}

/// True if `id` — or any of its ancestors — could not be evaluated (e.g. a missing
/// channel). Lets Boolean combinations distinguish an unevaluable population from a
/// legitimately empty one. Walks the parent chain with a cycle guard.
fn eff_unevaluable(id: u32, by_id: &HashMap<u32, &Gate>, unevaluable: &HashSet<u32>) -> bool {
    let mut cur = Some(id);
    let mut guard = 0;
    while let Some(c) = cur {
        guard += 1;
        if guard > 1000 { break; }
        if unevaluable.contains(&c) { return true; }
        cur = by_id.get(&c).and_then(|g| g.parent);
    }
    false
}

/// A reference gate is ready when it and all its ancestors have own masks computed.
fn ref_ready(id: u32, by_id: &HashMap<u32, &Gate>, own: &HashMap<u32, Vec<bool>>) -> bool {
    let mut cur = Some(id);
    let mut guard = 0;
    while let Some(c) = cur {
        guard += 1; if guard > 1000 { return false; }
        if !own.contains_key(&c) { return false; }
        cur = by_id.get(&c).and_then(|g| g.parent);
    }
    true
}

fn boolean_mask(op: BoolOp, refs: &[u32], by_id: &HashMap<u32, &Gate>, own: &HashMap<u32, Vec<bool>>, n: usize) -> Vec<bool> {
    match op {
        BoolOp::And => {
            if refs.is_empty() { return vec![false; n]; }
            let mut m = vec![true; n];
            for r in refs { let e = effective_mask(*r, by_id, own, n); for i in 0..n { m[i] &= e[i]; } }
            m
        }
        BoolOp::Or => {
            let mut m = vec![false; n];
            for r in refs { let e = effective_mask(*r, by_id, own, n); for i in 0..n { m[i] |= e[i]; } }
            m
        }
        BoolOp::Not => match refs.first() {
            Some(r) => effective_mask(*r, by_id, own, n).iter().map(|b| !b).collect(),
            None => vec![false; n],
        },
    }
}

/// Effective mask of a gate = own mask AND all ancestors' masks.
/// `own` maps gate id → own membership mask.
pub fn effective_mask(
    gate_id: u32,
    gates_by_id: &HashMap<u32, &Gate>,
    own: &HashMap<u32, Vec<bool>>,
    n_events: usize,
) -> Vec<bool> {
    let mut result = vec![true; n_events];
    let mut current = Some(gate_id);
    let mut guard = 0;
    while let Some(id) = current {
        guard += 1;
        if guard > 1000 { break; } // cycle guard
        if let Some(m) = own.get(&id) {
            for i in 0..n_events {
                result[i] &= m[i];
            }
        }
        current = gates_by_id.get(&id).and_then(|g| g.parent);
    }
    result
}

#[derive(Debug)]
pub struct GateResult {
    pub name: String,
    pub n_in: usize,
    pub n_parent: usize,
    pub n_total: usize,
}

impl GateResult {
    pub fn pct_total(&self) -> f64 {
        if self.n_total == 0 { 0.0 } else { 100.0 * self.n_in as f64 / self.n_total as f64 }
    }
    pub fn pct_parent(&self) -> f64 {
        if self.n_parent == 0 { 0.0 } else { 100.0 * self.n_in as f64 / self.n_parent as f64 }
    }
}

/// Evaluate all gates (respecting hierarchy) and return counts.
pub fn apply_gates(
    gates: &[Gate],
    events: &[f64],
    params: &[Parameter],
    n_events: usize,
) -> Result<Vec<GateResult>> {
    // Own masks (geometric + Boolean combinations).
    let own = compute_own_masks(gates, events, params, n_events);
    let by_id: HashMap<u32, &Gate> = gates.iter().map(|g| (g.id, g)).collect();

    let mut results = Vec::with_capacity(gates.len());
    for g in gates {
        let eff = effective_mask(g.id, &by_id, &own, n_events);
        let n_in = eff.iter().filter(|&&b| b).count();
        let n_parent = match g.parent {
            Some(pid) => {
                let pm = effective_mask(pid, &by_id, &own, n_events);
                pm.iter().filter(|&&b| b).count()
            }
            None => n_events,
        };
        results.push(GateResult { name: g.name.clone(), n_in, n_parent, n_total: n_events });
    }
    Ok(results)
}

// ── Helpers ───────────────────────────────────────────────────────────────

fn param_idx(params: &[Parameter], name: &str) -> Result<usize> {
    params
        .iter()
        .position(|p| p.name.eq_ignore_ascii_case(name))
        .with_context(|| {
            format!(
                "gate channel '{}' not found; available: [{}]",
                name,
                params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")
            )
        })
}

/// Even-odd ray-casting point-in-polygon.
fn point_in_polygon(px: f64, py: f64, verts: &[[f64; 2]]) -> bool {
    let n = verts.len();
    if n < 3 { return false; }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = (verts[i][0], verts[i][1]);
        let (xj, yj) = (verts[j][0], verts[j][1]);
        if ((yi > py) != (yj > py))
            && (px < (xj - xi) * (py - yi) / (yj - yi) + xi)
        {
            inside = !inside;
        }
        j = i;
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::param;

    fn gate(id: u32, name: &str, parent: Option<u32>, shape: GateShape) -> Gate {
        Gate {
            id,
            name: name.to_string(),
            parent,
            x_channel: "X".to_string(),
            y_channel: "Y".to_string(),
            x_transform: AxisTransform::Linear,
            y_transform: AxisTransform::Linear,
            shape,
            quad_group: None,
        }
    }

    // ── GateShape::contains ────────────────────────────────────────────────

    #[test]
    fn rect_contains() {
        let r = GateShape::Rect { x_min: 0.0, x_max: 10.0, y_min: 0.0, y_max: 10.0 };
        assert!(r.contains(5.0, 5.0));
        assert!(r.contains(0.0, 0.0)); // boundary inclusive
        assert!(r.contains(10.0, 10.0));
        assert!(!r.contains(-0.1, 5.0));
        assert!(!r.contains(5.0, 10.1));
    }

    #[test]
    fn range_ignores_y() {
        let r = GateShape::Range { x_min: 1.0, x_max: 3.0 };
        assert!(r.contains(2.0, -9999.0));
        assert!(!r.contains(0.5, 0.0));
    }

    #[test]
    fn ellipse_axis_aligned() {
        let e = GateShape::Ellipse { cx: 0.0, cy: 0.0, rx: 2.0, ry: 1.0, angle: 0.0 };
        assert!(e.contains(0.0, 0.0));
        assert!(e.contains(2.0, 0.0)); // on boundary along major axis
        assert!(e.contains(0.0, 1.0));
        assert!(!e.contains(0.0, 1.5));
        assert!(!e.contains(2.0, 1.0));
    }

    #[test]
    fn ellipse_rotated_90_degrees() {
        // Rotating a 2×1 ellipse by 90° swaps which axis is long.
        let e = GateShape::Ellipse {
            cx: 0.0, cy: 0.0, rx: 2.0, ry: 1.0,
            angle: std::f64::consts::FRAC_PI_2,
        };
        // Now the long axis is vertical: (0, 2) inside, (2, 0) outside.
        assert!(e.contains(0.0, 1.9));
        assert!(!e.contains(1.9, 0.0));
    }

    #[test]
    fn ellipse_zero_radius_is_empty() {
        let e = GateShape::Ellipse { cx: 0.0, cy: 0.0, rx: 0.0, ry: 1.0, angle: 0.0 };
        assert!(!e.contains(0.0, 0.0));
    }

    #[test]
    fn polygon_triangle_and_concave() {
        let tri = GateShape::Polygon {
            vertices: vec![[0.0, 0.0], [4.0, 0.0], [2.0, 4.0]],
        };
        assert!(tri.contains(2.0, 1.0));
        assert!(!tri.contains(0.0, 3.0));

        // Degenerate polygon (< 3 vertices) contains nothing.
        let line = GateShape::Polygon { vertices: vec![[0.0, 0.0], [1.0, 1.0]] };
        assert!(!line.contains(0.5, 0.5));
    }

    #[test]
    fn outline_rect_is_closed() {
        let r = GateShape::Rect { x_min: 0.0, x_max: 1.0, y_min: 0.0, y_max: 1.0 };
        let o = r.outline();
        assert_eq!(o.first(), o.last());
        assert_eq!(o.len(), 5);
    }

    #[test]
    fn label_anchor_rect_top_center() {
        let r = GateShape::Rect { x_min: 0.0, x_max: 10.0, y_min: 0.0, y_max: 4.0 };
        assert_eq!(r.label_anchor(), [5.0, 4.0]);
    }

    // ── tree ordering ──────────────────────────────────────────────────────

    #[test]
    fn tree_order_parents_before_children() {
        let g = vec![
            gate(1, "root", None, GateShape::Rect { x_min: 0.0, x_max: 1.0, y_min: 0.0, y_max: 1.0 }),
            gate(2, "child", Some(1), GateShape::Rect { x_min: 0.0, x_max: 1.0, y_min: 0.0, y_max: 1.0 }),
            gate(3, "grandchild", Some(2), GateShape::Rect { x_min: 0.0, x_max: 1.0, y_min: 0.0, y_max: 1.0 }),
        ];
        let order = gate_tree_order(&g);
        assert_eq!(order, vec![(1, 0), (2, 1), (3, 2)]);
    }

    #[test]
    fn tree_order_appends_orphans() {
        // Gate 2's parent (99) is absent → it's an orphan, must still appear.
        let g = vec![
            gate(1, "root", None, GateShape::Rect { x_min: 0.0, x_max: 1.0, y_min: 0.0, y_max: 1.0 }),
            gate(2, "orphan", Some(99), GateShape::Rect { x_min: 0.0, x_max: 1.0, y_min: 0.0, y_max: 1.0 }),
        ];
        let order = gate_tree_order(&g);
        assert!(order.iter().any(|&(id, _)| id == 2), "orphan must not be dropped");
        assert_eq!(order.len(), 2);
    }

    // ── masks & counts ─────────────────────────────────────────────────────

    fn xy(params: &[Parameter], events: &[f64], n: usize) -> (Vec<Parameter>, Vec<f64>, usize) {
        (params.to_vec(), events.to_vec(), n)
    }

    #[test]
    fn effective_mask_ands_with_ancestors() {
        let params = vec![param(1, "X"), param(2, "Y")];
        // Three events at x = 1, 5, 9 (y = 0).
        let events = vec![1.0, 0.0, 5.0, 0.0, 9.0, 0.0];
        let (params, events, n) = xy(&params, &events, 3);

        let parent = gate(1, "P", None, GateShape::Rect { x_min: 0.0, x_max: 6.0, y_min: -1.0, y_max: 1.0 });
        let child = gate(2, "C", Some(1), GateShape::Rect { x_min: 4.0, x_max: 100.0, y_min: -1.0, y_max: 1.0 });

        let mut own = HashMap::new();
        own.insert(1, gate_membership(&parent, &events, &params, n, 2).unwrap());
        own.insert(2, gate_membership(&child, &events, &params, n, 2).unwrap());
        let by_id: HashMap<u32, &Gate> =
            [(1u32, &parent), (2u32, &child)].into_iter().collect();

        // Parent admits x∈[0,6] → events 0,1. Child admits x≥4 → events 1,2.
        // Effective child = AND → only event 1.
        let eff = effective_mask(2, &by_id, &own, n);
        assert_eq!(eff, vec![false, true, false]);
    }

    #[test]
    fn effective_mask_cycle_guard_terminates() {
        // a→b→a cycle; guard must stop rather than loop forever.
        let a = gate(1, "a", Some(2), GateShape::Rect { x_min: 0.0, x_max: 1.0, y_min: 0.0, y_max: 1.0 });
        let b = gate(2, "b", Some(1), GateShape::Rect { x_min: 0.0, x_max: 1.0, y_min: 0.0, y_max: 1.0 });
        let by_id: HashMap<u32, &Gate> = [(1u32, &a), (2u32, &b)].into_iter().collect();
        let mut own = HashMap::new();
        own.insert(1, vec![true]);
        own.insert(2, vec![true]);
        let _ = effective_mask(1, &by_id, &own, 1); // must return, not hang
    }

    #[test]
    fn apply_gates_counts_and_percentages() {
        let params = vec![param(1, "X"), param(2, "Y")];
        // 4 events at x = 1, 2, 3, 8.
        let events = vec![1.0, 0.0, 2.0, 0.0, 3.0, 0.0, 8.0, 0.0];

        let parent = gate(1, "P", None, GateShape::Rect { x_min: 0.0, x_max: 5.0, y_min: -1.0, y_max: 1.0 });
        let child = gate(2, "C", Some(1), GateShape::Rect { x_min: 0.0, x_max: 2.5, y_min: -1.0, y_max: 1.0 });

        let res = apply_gates(&[parent, child], &events, &params, 4).unwrap();
        // Parent: x≤5 → 3 of 4. Child: x≤2.5 ∧ parent → 2.
        assert_eq!(res[0].n_in, 3);
        assert_eq!(res[0].n_parent, 4);
        assert_eq!(res[1].n_in, 2);
        assert_eq!(res[1].n_parent, 3);
        assert!((res[1].pct_parent() - 100.0 * 2.0 / 3.0).abs() < 1e-9);
        assert!((res[1].pct_total() - 50.0).abs() < 1e-9);
    }

    #[test]
    fn boolean_gates_and_or_not() {
        let params = vec![param(1, "X"), param(2, "Y")];
        // 4 events at x = 1, 2, 3, 8.
        let events = vec![1.0, 0.0, 2.0, 0.0, 3.0, 0.0, 8.0, 0.0];
        let a = gate(1, "A", None, GateShape::Rect { x_min: 0.0, x_max: 2.5, y_min: -1.0, y_max: 1.0 }); // {0,1}
        let b = gate(2, "B", None, GateShape::Rect { x_min: 1.5, x_max: 9.0, y_min: -1.0, y_max: 1.0 }); // {1,2,3}
        let and = gate(3, "A&B", None, GateShape::Boolean { op: BoolOp::And, refs: vec![1, 2] });
        let or = gate(4, "A|B", None, GateShape::Boolean { op: BoolOp::Or, refs: vec![1, 2] });
        let not = gate(5, "!A", None, GateShape::Boolean { op: BoolOp::Not, refs: vec![1] });
        let gates = vec![a, b, and, or, not];
        let own = compute_own_masks(&gates, &events, &params, 4);
        let cnt = |id: u32| own[&id].iter().filter(|&&x| x).count();
        assert_eq!(cnt(1), 2);
        assert_eq!(cnt(2), 3);
        assert_eq!(cnt(3), 1, "A AND B");
        assert_eq!(cnt(4), 4, "A OR B");
        assert_eq!(cnt(5), 2, "NOT A");
    }

    #[test]
    fn boolean_gate_referencing_boolean_resolves() {
        let params = vec![param(1, "X"), param(2, "Y")];
        let events = vec![1.0, 0.0, 2.0, 0.0, 3.0, 0.0, 8.0, 0.0];
        let a = gate(1, "A", None, GateShape::Rect { x_min: 0.0, x_max: 2.5, y_min: -1.0, y_max: 1.0 }); // {0,1}
        let not_a = gate(2, "!A", None, GateShape::Boolean { op: BoolOp::Not, refs: vec![1] });          // {2,3}
        let b = gate(3, "B", None, GateShape::Rect { x_min: 2.5, x_max: 3.5, y_min: -1.0, y_max: 1.0 }); // {2}
        let nested = gate(4, "!A & B", None, GateShape::Boolean { op: BoolOp::And, refs: vec![2, 3] });  // {2}
        let gates = vec![a, not_a, b, nested];
        let own = compute_own_masks(&gates, &events, &params, 4);
        assert_eq!(own[&4].iter().filter(|&&x| x).count(), 1, "boolean of a boolean");
    }

    #[test]
    fn boolean_not_of_missing_channel_is_empty_not_parent() {
        // Regression (audit H1): NOT of a gate whose channel is absent must report 0,
        // not ~100% of its parent. Previously the missing-channel all-false own mask
        // was inverted to all-true.
        let params = vec![param(1, "X"), param(2, "Y")];
        let events = vec![1.0, 0.0, 2.0, 0.0, 3.0, 0.0, 8.0, 0.0]; // 4 events
        let mut dead = gate(1, "Dead", None, GateShape::Rect { x_min: 0.0, x_max: 10.0, y_min: -1.0, y_max: 1.0 });
        dead.x_channel = "ABSENT".to_string(); // channel not present in this sample
        let live = gate(2, "Live", None, GateShape::Boolean { op: BoolOp::Not, refs: vec![1] });
        let own = compute_own_masks(&[dead, live], &events, &params, 4);
        assert_eq!(own[&1].iter().filter(|&&b| b).count(), 0, "missing-channel gate is empty");
        assert_eq!(own[&2].iter().filter(|&&b| b).count(), 0, "NOT of unevaluable is empty, not parent");
    }

    #[test]
    fn boolean_not_of_legitimately_empty_is_full() {
        // Contrast with the above: NOT of a present-channel gate that genuinely matches
        // 0 events IS all-true — the complement of an empty population is everything.
        let params = vec![param(1, "X"), param(2, "Y")];
        let events = vec![1.0, 0.0, 2.0, 0.0, 3.0, 0.0, 8.0, 0.0]; // 4 events
        let empty = gate(1, "empty", None, GateShape::Rect { x_min: 100.0, x_max: 200.0, y_min: -1.0, y_max: 1.0 });
        let notg = gate(2, "!empty", None, GateShape::Boolean { op: BoolOp::Not, refs: vec![1] });
        let own = compute_own_masks(&[empty, notg], &events, &params, 4);
        assert_eq!(own[&1].iter().filter(|&&b| b).count(), 0);
        assert_eq!(own[&2].iter().filter(|&&b| b).count(), 4, "complement of empty is everything");
    }

    #[test]
    fn boolean_or_with_missing_channel_ref_is_unevaluable() {
        // Regression (audit M4): OR must not silently drop a missing-channel ref
        // (previously `A OR bad` collapsed to just A's count).
        let params = vec![param(1, "X"), param(2, "Y")];
        let events = vec![1.0, 0.0, 2.0, 0.0, 3.0, 0.0, 8.0, 0.0]; // 4 events
        let a = gate(1, "A", None, GateShape::Rect { x_min: 0.0, x_max: 2.5, y_min: -1.0, y_max: 1.0 }); // {0,1}
        let mut bad = gate(2, "bad", None, GateShape::Rect { x_min: 0.0, x_max: 10.0, y_min: -1.0, y_max: 1.0 });
        bad.x_channel = "ABSENT".to_string();
        let or = gate(3, "A|bad", None, GateShape::Boolean { op: BoolOp::Or, refs: vec![1, 2] });
        let own = compute_own_masks(&[a, bad, or], &events, &params, 4);
        assert_eq!(own[&3].iter().filter(|&&b| b).count(), 0, "OR with an unevaluable ref is unevaluable");
    }

    #[test]
    fn gate_membership_unknown_channel_errors() {
        let params = vec![param(1, "X"), param(2, "Y")];
        let events = vec![1.0, 2.0];
        let mut g = gate(1, "g", None, GateShape::Rect { x_min: 0.0, x_max: 1.0, y_min: 0.0, y_max: 1.0 });
        g.x_channel = "NOPE".to_string();
        assert!(gate_membership(&g, &events, &params, 1, 2).is_err());
    }

    #[test]
    fn gate_result_zero_denominator_guards() {
        let r = GateResult { name: "x".into(), n_in: 0, n_parent: 0, n_total: 0 };
        assert_eq!(r.pct_parent(), 0.0);
        assert_eq!(r.pct_total(), 0.0);
    }
}
