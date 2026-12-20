//! Gating-ML 2.0 export *and import* — serialize flowcyto's gate tree to the ISAC
//! Gating-ML 2.0 XML standard so gates interoperate with flowCore/CytoML, FlowKit,
//! and other tools (`to_gating_ml`), and read such documents back (`from_gating_ml`).
//!
//! Approach (the key trick): flowcyto stores gate bounds in *display* (post-transform)
//! coordinates. Each axis-aligned gate (Rect, Range) is emitted as a Gating-ML
//! `RectangleGate` with its bounds converted back to **data space** via the axis
//! transform's inverse — exact for any monotonic transform, because a rectangle in
//! display space is a rectangle in data space. So we never declare a Gating-ML
//! transform: gates are written on the (compensated) raw parameters directly. A
//! `Polygon`/`Ellipse` is emitted as a `PolygonGate` with vertices converted to data
//! space — exact on linear axes; an N-gon approximation of the display-space edges on
//! nonlinear axes (flagged as a known limitation). `Boolean` → `BooleanGate`.
//!
//! Compensation: a dimension on a channel present in the file's `$SPILLOVER` (and with
//! compensation active) carries `compensation-ref="FCS"` (FlowKit/flowCore then apply
//! the file's embedded matrix); scatter/uncompensated channels carry `"uncompensated"`.
//! A custom in-app spillover override is NOT embedded (a known limitation) — export
//! reflects the file's embedded matrix.

use crate::gating::{BoolOp, Gate, GateShape};
use crate::transform::AxisTransform;
use std::collections::{HashMap, HashSet};

const NS_G: &str = "http://www.isac-net.org/std/Gating-ML/v2.0/gating";
const NS_DT: &str = "http://www.isac-net.org/std/Gating-ML/v2.0/datatypes";
const NS_TF: &str = "http://www.isac-net.org/std/Gating-ML/v2.0/transformations";

/// Bounds beyond this (in data space) are treated as open (omitted) — the FCS data
/// lives within ±2^18, so this never clips a real boundary, only "unbounded" sentinels.
const OPEN: f64 = 1e9;

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A unique, XML-safe id per gate (its name, sanitized, disambiguated by numeric id on
/// collision), so `parent_id` / boolean `gateReference` always resolve.
fn build_ids(gates: &[Gate]) -> HashMap<u32, String> {
    let mut used: HashSet<String> = HashSet::new();
    let mut out: HashMap<u32, String> = HashMap::new();
    for g in gates {
        let base: String = g.name.chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
            .collect();
        let base = if base.is_empty() { format!("gate_{}", g.id) } else { base };
        let mut id = base.clone();
        if !used.insert(id.clone()) {
            id = format!("{}_{}", base, g.id);
            used.insert(id.clone());
        }
        out.insert(g.id, id);
    }
    out
}

fn num(v: f64) -> String {
    // Compact, locale-independent; integers stay integer-looking.
    if v == v.trunc() && v.abs() < 1e15 { format!("{}", v as i64) } else { format!("{}", v) }
}

/// One `<gating:dimension>` for an axis: min/max in DATA space (transform inverse of the
/// display bounds), omitting an open end. `comp_ref` is "FCS" or "uncompensated".
fn dimension(channel: &str, comp_ref: &str, tf: &AxisTransform, d_min: f64, d_max: f64) -> String {
    let ct = tf.compile();
    let (lo, hi) = (ct.inverse(d_min), ct.inverse(d_max));
    let mut attrs = format!("gating:compensation-ref=\"{}\"", comp_ref);
    if lo.is_finite() && lo > -OPEN { attrs.push_str(&format!(" gating:min=\"{}\"", num(lo))); }
    if hi.is_finite() && hi < OPEN { attrs.push_str(&format!(" gating:max=\"{}\"", num(hi))); }
    format!(
        "    <gating:dimension {attrs}>\n      <data-type:fcs-dimension data-type:name=\"{}\"/>\n    </gating:dimension>\n",
        esc(channel)
    )
}

/// Vertices of a shape's outline in DATA space (transform inverse per axis), for polygon
/// export. Returns `(points, exact)` — `exact` is false when a nonlinear transform makes
/// the straight-in-display edges only approximate in data space.
fn polygon_points(g: &Gate) -> (Vec<[f64; 2]>, bool) {
    let xt = g.x_transform.compile();
    let yt = g.y_transform.compile();
    let exact = matches!(g.x_transform, AxisTransform::Linear) && matches!(g.y_transform, AxisTransform::Linear);
    // PolygonGate vertices are implicitly closed — emit the raw vertices, not the
    // rendering outline (which repeats the first vertex).
    let raw: Vec<[f64; 2]> = match &g.shape {
        GateShape::Polygon { vertices } => vertices.clone(),
        _ => g.shape.outline(),
    };
    let pts = raw.iter().map(|p| [xt.inverse(p[0]), yt.inverse(p[1])]).collect();
    (pts, exact)
}

/// Serialize a gate list to a Gating-ML 2.0 document. `comp_channels` are the channel
/// names present in the file's `$SPILLOVER`; `compensate` is whether compensation is
/// active. Returns `(xml, warnings)`.
pub fn to_gating_ml(gates: &[Gate], comp_channels: &[String], compensate: bool) -> (String, Vec<String>) {
    let ids = build_ids(gates);
    let mut warnings = Vec::new();
    let comp_ref = |ch: &str| -> &'static str {
        if compensate && comp_channels.iter().any(|c| c == ch) { "FCS" } else { "uncompensated" }
    };

    let mut x = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    x.push_str(&format!(
        "<gating:Gating-ML xmlns:gating=\"{NS_G}\" xmlns:data-type=\"{NS_DT}\" xmlns:transforms=\"{NS_TF}\">\n"
    ));

    for g in gates {
        let id = &ids[&g.id];
        let parent = g.parent.and_then(|p| ids.get(&p))
            .map(|pid| format!(" gating:parent_id=\"{}\"", pid)).unwrap_or_default();

        match &g.shape {
            GateShape::Rect { x_min, x_max, y_min, y_max } => {
                x.push_str(&format!("  <gating:RectangleGate gating:id=\"{id}\"{parent}>\n"));
                x.push_str(&dimension(&g.x_channel, comp_ref(&g.x_channel), &g.x_transform, *x_min, *x_max));
                x.push_str(&dimension(&g.y_channel, comp_ref(&g.y_channel), &g.y_transform, *y_min, *y_max));
                x.push_str("  </gating:RectangleGate>\n");
            }
            GateShape::Range { x_min, x_max } => {
                x.push_str(&format!("  <gating:RectangleGate gating:id=\"{id}\"{parent}>\n"));
                x.push_str(&dimension(&g.x_channel, comp_ref(&g.x_channel), &g.x_transform, *x_min, *x_max));
                x.push_str("  </gating:RectangleGate>\n");
            }
            GateShape::Polygon { .. } | GateShape::Ellipse { .. } => {
                let (pts, exact) = polygon_points(g);
                if !exact {
                    warnings.push(format!(
                        "gate '{}': {} on a nonlinear axis is exported as a straight-edge polygon approximation",
                        g.name, if matches!(g.shape, GateShape::Ellipse{..}) { "ellipse" } else { "polygon" }));
                }
                x.push_str(&format!("  <gating:PolygonGate gating:id=\"{id}\"{parent}>\n"));
                x.push_str(&format!("    <gating:dimension gating:compensation-ref=\"{}\"><data-type:fcs-dimension data-type:name=\"{}\"/></gating:dimension>\n",
                    comp_ref(&g.x_channel), esc(&g.x_channel)));
                x.push_str(&format!("    <gating:dimension gating:compensation-ref=\"{}\"><data-type:fcs-dimension data-type:name=\"{}\"/></gating:dimension>\n",
                    comp_ref(&g.y_channel), esc(&g.y_channel)));
                for p in pts {
                    x.push_str(&format!(
                        "    <gating:vertex><gating:coordinate data-type:value=\"{}\"/><gating:coordinate data-type:value=\"{}\"/></gating:vertex>\n",
                        num(p[0]), num(p[1])));
                }
                x.push_str("  </gating:PolygonGate>\n");
            }
            GateShape::Boolean { op, refs } => {
                let tag = match op { BoolOp::And => "and", BoolOp::Or => "or", BoolOp::Not => "not" };
                let valid: Vec<&String> = refs.iter().filter_map(|r| ids.get(r)).collect();
                if valid.is_empty() {
                    warnings.push(format!("boolean gate '{}' has no resolvable references — skipped", g.name));
                    continue;
                }
                x.push_str(&format!("  <gating:BooleanGate gating:id=\"{id}\"{parent}>\n    <gating:{tag}>\n"));
                for r in valid {
                    x.push_str(&format!("      <gating:gateReference gating:ref=\"{}\"/>\n", r));
                }
                x.push_str(&format!("    </gating:{tag}>\n  </gating:BooleanGate>\n"));
            }
        }
    }
    x.push_str("</gating:Gating-ML>\n");
    (x, warnings)
}

// ── Import ─────────────────────────────────────────────────────────────────
//
// Parse a Gating-ML 2.0 document back into flowcyto gates. Gating-ML bounds are
// scale (data) values, so every imported gate carries an identity transform: it
// then gates the (compensated) file data exactly, independent of the display
// transform. Supported: RectangleGate (1 dim → Range, 2 dims → Rect), PolygonGate,
// EllipsoidGate (2-D → Ellipse via the covariance eigendecomposition), BooleanGate
// (and/or/not). Skipped with a warning: QuadrantGate (FlowJo & co. already write
// quadrants as rectangles), dimensions with a transformation-ref or new-dimension
// (ratio), gates with gate-level transformations/inverseTransform, external
// spectrumMatrix compensation refs, and gates whose channels aren't in the file.
// `min` is inclusive / `max` exclusive per spec; flowcyto tests bounds inclusively
// — a measure-zero difference on continuous data, kept for exact round-tripping.

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

/// Open-bound sentinel; mirrors `OPEN` on the export side so an imported open
/// bound re-exports as open.
const UNBOUNDED: f64 = 1e9;

fn attr_str(e: &BytesStart, name: &str) -> Option<String> {
    e.attributes().flatten()
        .find(|a| a.key.local_name().as_ref() == name)
        .and_then(|a| a.normalized_value_with(quick_xml::XmlVersion::Implicit1_0, 128, quick_xml::escape::resolve_predefined_entity).ok())
        .map(|v| v.into_owned())
}

fn attr_num(e: &BytesStart, name: &str) -> Option<f64> {
    attr_str(e, name).and_then(|v| v.trim().parse().ok())
}

fn local_name(name: &str) -> String {
    name.to_string()
}

struct RawDim {
    name: String,
    min: Option<f64>,
    max: Option<f64>,
    comp_ref: String,
    tf_ref: Option<String>,
    /// `data-type:new-dimension` (ratio) — never a real channel.
    is_new: bool,
}

enum RawKind {
    Rect { dims: Vec<RawDim> },
    Poly { dims: Vec<RawDim>, verts: Vec<[f64; 2]> },
    Ellip { dims: Vec<RawDim>, mean: Vec<f64>, cov: Vec<Vec<f64>>, dist: Option<f64> },
    Bool { op: &'static str, refs: Vec<(String, bool)> },
    Other(&'static str),
}

struct RawGate {
    id: String,
    name: Option<String>,
    parent: Option<String>,
    kind: RawKind,
}

const GATE_TAGS: [&str; 5] = ["RectangleGate", "PolygonGate", "EllipsoidGate", "QuadrantGate", "BooleanGate"];

/// Walk the document, collecting gate elements at any depth (FlowJo-style
/// containers are transparent). Errors on a non-Gating-ML root.
fn parse_gates(xml: &str) -> Result<Vec<RawGate>, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let mut root_seen = false;
    loop {
        let ev = reader.read_event_into(&mut buf).map_err(|e| format!("XML parse error: {}", e))?;
        match ev {
            Event::Start(e) => {
                let e = e.to_owned();
                let name = local_name(e.local_name().as_ref());
                if !root_seen {
                    if name != "Gating-ML" {
                        return Err(format!("not a Gating-ML document (root element <{name}>)"));
                    }
                    root_seen = true;
                } else if GATE_TAGS.contains(&name.as_str()) {
                    if name == "QuadrantGate" {
                        out.push(RawGate {
                            id: attr_str(&e, "id").unwrap_or_default(),
                            name: attr_str(&e, "name"),
                            parent: attr_str(&e, "parent_id"),
                            kind: RawKind::Other("QuadrantGate"),
                        });
                        skip_subtree(&mut reader, &mut buf)?;
                    } else {
                        out.push(read_gate(&mut reader, &mut buf, &e, &name)?);
                    }
                } else if matches!(name.as_str(), "transformation" | "spectrumMatrix") {
                    skip_subtree(&mut reader, &mut buf)?;
                } else {
                    out.extend(parse_gates_in(&mut reader, &mut buf)?);
                }
            }
            Event::Empty(e) if local_name(e.local_name().as_ref()) == "Gating-ML" => root_seen = true,
            Event::Eof => break,
            _ => {}
        }
    }
    if !root_seen {
        return Err("not a Gating-ML document (no <Gating-ML> element)".into());
    }
    Ok(out)
}

/// Continue inside an already-entered container element.
fn parse_gates_in<R: std::io::BufRead>(reader: &mut Reader<R>, buf: &mut Vec<u8>) -> Result<Vec<RawGate>, String> {
    let mut out = Vec::new();
    loop {
        let ev = reader.read_event_into(buf).map_err(|e| format!("XML parse error: {}", e))?;
        match ev {
            Event::Start(e) => {
                let e = e.to_owned();
                let name = local_name(e.local_name().as_ref());
                if GATE_TAGS.contains(&name.as_str()) {
                    if name == "QuadrantGate" {
                        out.push(RawGate {
                            id: attr_str(&e, "id").unwrap_or_default(),
                            name: attr_str(&e, "name"),
                            parent: attr_str(&e, "parent_id"),
                            kind: RawKind::Other("QuadrantGate"),
                        });
                        skip_subtree(reader, buf)?;
                    } else {
                        out.push(read_gate(reader, buf, &e, &name)?);
                    }
                } else if matches!(name.as_str(), "transformation" | "spectrumMatrix") {
                    skip_subtree(reader, buf)?;
                } else {
                    out.extend(parse_gates_in(reader, buf)?);
                }
            }
            Event::End(_) => return Ok(out),
            Event::Eof => return Ok(out),
            _ => {}
        }
    }
}

fn skip_subtree<R: std::io::BufRead>(reader: &mut Reader<R>, buf: &mut Vec<u8>) -> Result<(), String> {
    let mut depth = 1i32;
    loop {
        match reader.read_event_into(buf).map_err(|e| format!("XML parse error: {}", e))? {
            Event::Start(_) => depth += 1,
            Event::End(_) => {
                depth -= 1;
                if depth == 0 { return Ok(()); }
            }
            Event::Eof => return Err("unexpected end of XML".into()),
            _ => {}
        }
    }
}

/// Read one gate element (the caller has consumed its `Start`); stops at the
/// matching `End`.
fn read_gate<R: std::io::BufRead>(
    reader: &mut Reader<R>,
    buf: &mut Vec<u8>,
    start: &BytesStart,
    local: &str,
) -> Result<RawGate, String> {
    let id = attr_str(start, "id").unwrap_or_default();
    let name = attr_str(start, "name");
    let parent = attr_str(start, "parent_id");

    let mut dims: Vec<RawDim> = Vec::new();
    let mut verts: Vec<[f64; 2]> = Vec::new();
    let mut cur_coords: Vec<f64> = Vec::new();
    let mut mean: Vec<f64> = Vec::new();
    let mut cov: Vec<Vec<f64>> = Vec::new();
    let mut cur_row: Vec<f64> = Vec::new();
    let mut in_mean = false;
    let mut in_cov = false;
    let mut in_row = false;
    let mut dist: Option<f64> = attr_num(start, "distanceSquare");
    let mut bool_op: Option<&'static str> = None;
    let mut refs: Vec<(String, bool)> = Vec::new();

    let mut depth = 1i32;
    loop {
        let ev = reader.read_event_into(buf)
            .map_err(|e| format!("XML parse error (gate '{}'): {}", id, e))?;
        let e = match ev {
            Event::Start(e) => { depth += 1; e }
            Event::Empty(e) => e,
            Event::End(e) => {
                match local_name(e.local_name().as_ref()).as_str() {
                    "mean" => in_mean = false,
                    "covarianceMatrix" => in_cov = false,
                    "row" => { if in_cov { cov.push(std::mem::take(&mut cur_row)); } in_row = false; }
                    "vertex" => {
                        if cur_coords.len() == 2 {
                            verts.push([cur_coords[0], cur_coords[1]]);
                        }
                        cur_coords.clear();
                    }
                    _ => {}
                }
                depth -= 1;
                if depth == 0 { break; }
                continue;
            }
            Event::Eof => return Err(format!("unexpected end of XML inside gate '{}'", id)),
            _ => continue,
        };
        match local_name(e.local_name().as_ref()).as_str() {
            "dimension" => dims.push(RawDim {
                name: String::new(),
                min: attr_num(&e, "min"),
                max: attr_num(&e, "max"),
                comp_ref: attr_str(&e, "compensation-ref").unwrap_or_default(),
                tf_ref: attr_str(&e, "transformation-ref"),
                is_new: false,
            }),
            "fcs-dimension" => {
                if let (Some(d), Some(v)) = (dims.last_mut(), attr_str(&e, "name")) { d.name = v; }
            }
            "new-dimension" => {
                if let Some(d) = dims.last_mut() {
                    d.is_new = true;
                    if d.tf_ref.is_none() { d.tf_ref = attr_str(&e, "transformation-ref"); }
                }
            }
            "coordinate" => {
                if let Some(v) = attr_num(&e, "value") {
                    if in_mean { mean.push(v); } else { cur_coords.push(v); }
                }
            }
            "vertex" => cur_coords.clear(),
            "mean" => in_mean = true,
            "covarianceMatrix" => in_cov = true,
            "row" => { in_row = true; cur_row.clear(); }
            "entry" => {
                if in_row { if let Some(v) = attr_num(&e, "value") { cur_row.push(v); } }
            }
            "distanceSquare" => { if dist.is_none() { dist = attr_num(&e, "value"); } }
            "and" | "or" | "not" => bool_op = Some(match local_name(e.local_name().as_ref()).as_str() {
                "and" => "and", "or" => "or", _ => "not",
            }),
            "gateReference" => {
                let r = attr_str(&e, "ref").unwrap_or_default();
                let comp = attr_str(&e, "use-as-complement").is_some_and(|v| v.trim() == "true");
                refs.push((r, comp));
            }
            "transformation" | "inverseTransform" | "inverseDimensions" => {
                // Gate-level transform machinery: bounds would not be raw scale
                // values. Flag it; the gate is skipped below.
                if let Some(d) = dims.last_mut() { if d.tf_ref.is_none() { d.tf_ref = Some(String::new()); } }
            }
            _ => {}
        }
    }

    let kind = match local {
        "RectangleGate" => RawKind::Rect { dims },
        "PolygonGate" => RawKind::Poly { dims, verts },
        "EllipsoidGate" => RawKind::Ellip { dims, mean, cov, dist },
        "BooleanGate" => RawKind::Bool { op: bool_op.unwrap_or("and"), refs },
        _ => RawKind::Other("unknown gate"),
    };
    Ok(RawGate { id, name, parent, kind })
}

/// Eigen-decomposition of a 2×2 symmetric covariance into a flowcyto ellipse:
/// `(p−m)ᵀ C⁻¹ (p−m) ≤ d²` is the ellipse with semi-axis `d·√λᵢ` along the
/// eigenvector of λᵢ. `None` if not a positive-definite 2×2.
fn ellipse_from_cov(mean: [f64; 2], cov: [[f64; 2]; 2], dist_sq: f64) -> Option<GateShape> {
    let (a, b, c) = (cov[0][0], cov[0][1], cov[1][1]);
    let tr = a + c;
    let disc = (((a - c) / 2.0).powi(2) + b * b).max(0.0).sqrt();
    let (l1, l2) = (tr / 2.0 + disc, tr / 2.0 - disc);
    if l1.is_nan() || l1 <= 0.0 || l2.is_nan() || l2 <= 0.0 || !dist_sq.is_finite() || dist_sq < 0.0 { return None; }
    let d = dist_sq.sqrt();
    // Eigenvector of l1 is (b, l1−a); when both vanish the matrix is isotropic.
    let (vx, vy) = (b, l1 - a);
    let angle = if vx * vx + vy * vy > 1e-300 { vy.atan2(vx) } else { 0.0 };
    Some(GateShape::Ellipse { cx: mean[0], cy: mean[1], rx: d * l1.sqrt(), ry: d * l2.sqrt(), angle })
}

/// Import gates from a Gating-ML 2.0 document. `known_channels` are the FCS
/// file's parameter names (case-insensitive); gates whose dimensions don't match
/// are skipped with a warning, as are unsupported constructs (QuadrantGate,
/// gate-level transformations, ratio dimensions, external compensation matrices).
/// Bounds are read as scale (data) values and imported with identity transforms.
/// Errors only on malformed XML / a wrong root; per-gate issues go to `warnings`.
pub fn from_gating_ml(xml: &str, known_channels: &[String]) -> Result<(Vec<Gate>, Vec<String>), String> {
    let raw = parse_gates(xml)?;
    let mut warnings: Vec<String> = Vec::new();
    let mut id_map: HashMap<String, u32> = HashMap::new();
    let mut dropped: HashSet<u32> = HashSet::new();
    let mut next_id: u32 = 1;
    // (gate, parent id-string, boolean info) — booleans resolve after the pass.
    let mut built: Vec<(Gate, Option<String>)> = Vec::new();
    let mut bools: Vec<(usize, &'static str, Vec<String>)> = Vec::new();

    let known = |n: &str| known_channels.iter().any(|c| c.eq_ignore_ascii_case(n));
    let bad_dim = |g: &str, d: &RawDim| -> Option<String> {
        if d.is_new {
            Some(format!("gate '{g}': ratio (new) dimensions are unsupported"))
        } else if d.name.is_empty() {
            Some(format!("gate '{g}': dimension without an fcs-dimension name"))
        } else if d.tf_ref.as_ref().is_some_and(|t| !t.is_empty()) {
            Some(format!("gate '{g}': dimension '{}' references a Gating-ML transformation — bounds must be raw scale values", d.name))
        } else if !known(&d.name) {
            Some(format!("gate '{g}': channel '{}' is not a parameter of this file", d.name))
        } else if !d.comp_ref.is_empty() && d.comp_ref != "FCS" && d.comp_ref != "uncompensated" {
            Some(format!("gate '{g}': dimension '{}' references an external spectrum matrix ('{}') — unsupported", d.name, d.comp_ref))
        } else {
            None
        }
    };

    for g in raw {
        let id_s = g.id.clone();
        if id_s.is_empty() {
            warnings.push("a gate has no gating:id — skipped".into());
            continue;
        }
        if id_map.contains_key(&id_s) {
            warnings.push(format!("gate '{id_s}': duplicate id — keeping the first definition"));
            continue;
        }
        let gid = next_id;
        next_id += 1;
        id_map.insert(id_s.clone(), gid);
        let gname = g.name.clone().unwrap_or_else(|| id_s.clone());
        let parent = g.parent.clone();

        match g.kind {
            RawKind::Rect { dims } => {
                let issue = if dims.is_empty() {
                    Some(format!("gate '{id_s}': rectangle has no dimension"))
                } else if dims.len() > 2 {
                    Some(format!("gate '{id_s}': {}-dimensional rectangle — flowcyto gates are 2-D", dims.len()))
                } else {
                    dims.iter().find_map(|d| bad_dim(&id_s, d))
                };
                if let Some(w) = issue { warnings.push(w); dropped.insert(gid); continue; }
                let x = &dims[0];
                let shape = if dims.len() == 1 {
                    GateShape::Range { x_min: x.min.unwrap_or(-UNBOUNDED), x_max: x.max.unwrap_or(UNBOUNDED) }
                } else {
                    let y = &dims[1];
                    GateShape::Rect {
                        x_min: x.min.unwrap_or(-UNBOUNDED), x_max: x.max.unwrap_or(UNBOUNDED),
                        y_min: y.min.unwrap_or(-UNBOUNDED), y_max: y.max.unwrap_or(UNBOUNDED),
                    }
                };
                built.push((Gate {
                    id: gid, name: gname, parent: None,
                    x_channel: x.name.clone(), y_channel: dims.get(1).map(|d| d.name.clone()).unwrap_or_else(|| x.name.clone()),
                    x_transform: AxisTransform::Linear, y_transform: AxisTransform::Linear,
                    shape, quad_group: None,
                }, parent));
            }
            RawKind::Poly { dims, mut verts } => {
                let issue = if dims.len() != 2 {
                    Some(format!("gate '{id_s}': polygon needs 2 dimensions, found {}", dims.len()))
                } else if verts.len() < 3 {
                    Some(format!("gate '{id_s}': polygon needs at least 3 vertices, found {}", verts.len()))
                } else {
                    dims.iter().find_map(|d| bad_dim(&id_s, d))
                };
                if let Some(w) = issue { warnings.push(w); dropped.insert(gid); continue; }
                // Drop an explicit closing vertex (first == last) — flowcyto auto-closes.
                if verts.len() > 3 && verts.first() == verts.last() { verts.pop(); }
                built.push((Gate {
                    id: gid, name: gname, parent: None,
                    x_channel: dims[0].name.clone(), y_channel: dims[1].name.clone(),
                    x_transform: AxisTransform::Linear, y_transform: AxisTransform::Linear,
                    shape: GateShape::Polygon { vertices: verts }, quad_group: None,
                }, parent));
            }
            RawKind::Ellip { dims, mean, cov, dist } => {
                let issue = if dims.len() != 2 {
                    Some(format!("gate '{id_s}': flowcyto ellipses are 2-D (gate has {} dimensions)", dims.len()))
                } else if mean.len() != 2 {
                    Some(format!("gate '{id_s}': ellipse mean needs 2 coordinates"))
                } else if cov.len() != 2 || cov.iter().any(|r| r.len() != 2) {
                    Some(format!("gate '{id_s}': ellipse covariance must be 2×2"))
                } else {
                    dims.iter().find_map(|d| bad_dim(&id_s, d))
                };
                let dist = match dist {
                    Some(d) => d,
                    None => {
                        dropped.insert(gid);
                        warnings.push(format!("gate '{id_s}': EllipsoidGate has no distanceSquare — skipped"));
                        continue;
                    }
                };
                if let Some(w) = issue { dropped.insert(gid); warnings.push(w); continue; }
                let shape = ellipse_from_cov(
                    [mean[0], mean[1]],
                    [[cov[0][0], cov[0][1]], [cov[1][0], cov[1][1]]],
                    dist,
                );
                match shape {
                    Some(shape) => built.push((Gate {
                        id: gid, name: gname, parent: None,
                        x_channel: dims[0].name.clone(), y_channel: dims[1].name.clone(),
                        x_transform: AxisTransform::Linear, y_transform: AxisTransform::Linear,
                        shape, quad_group: None,
                    }, parent)),
                    None => { dropped.insert(gid); warnings.push(format!("gate '{id_s}': ellipse covariance is not positive definite — skipped")); }
                }
            }
            RawKind::Bool { op, refs } => {
                if op != "and" && op != "or" && op != "not" {
                    dropped.insert(gid);
                    warnings.push(format!("gate '{id_s}': unknown boolean operator '{op}'"));
                    continue;
                }
                bools.push((built.len(), op, refs.iter().map(|(r, _)| r.clone()).collect()));
                // Placeholder gate; real shape/refs filled once all gates are known.
                built.push((Gate {
                    id: gid, name: gname, parent: None,
                    x_channel: String::new(), y_channel: String::new(),
                    x_transform: AxisTransform::Linear, y_transform: AxisTransform::Linear,
                    shape: GateShape::Boolean { op: BoolOp::And, refs: Vec::new() }, quad_group: None,
                }, parent));
                if refs.iter().any(|(_, comp)| *comp) {
                    dropped.insert(gid);
                    warnings.push(format!("gate '{id_s}': use-as-complement references are unsupported — skipped"));
                }
            }
            RawKind::Other(what) => {
                dropped.insert(gid);
                warnings.push(match what {
                    "QuadrantGate" => format!("gate '{id_s}': QuadrantGate is unsupported — convert it to rectangles in the source tool"),
                    _ => format!("gate '{id_s}': unsupported element"),
                });
            }
        }
    }

    // Resolve boolean references now that every gate id is known.
    let mut bool_done: Vec<(usize, &'static str, Vec<u32>)> = Vec::new();
    for (bi, op, refs) in bools {
        if dropped.contains(&built[bi].0.id) { continue; } // already dropped (complement)
        let mut resolved = Vec::new();
        let mut ok = true;
        for r in &refs {
            match id_map.get(r) {
                Some(&gid) if !dropped.contains(&gid) => resolved.push(gid),
                _ => { ok = false; break; }
            }
        }
        if !ok || resolved.is_empty() || (op == "not" && resolved.len() != 1) {
            dropped.insert(built[bi].0.id);
            warnings.push(format!("gate '{}': unresolvable boolean reference(s) — skipped", built[bi].0.name));
            continue;
        }
        bool_done.push((bi, op, resolved));
    }
    for (bi, op, resolved) in bool_done {
        let (gate, _) = &mut built[bi];
        gate.shape = GateShape::Boolean {
            op: match op { "and" => BoolOp::And, "or" => BoolOp::Or, _ => BoolOp::Not },
            refs: resolved,
        };
    }

    // Resolve parents last (a parent may be defined after its child).
    for (gate, parent) in built.iter_mut() {
        if let Some(p) = parent.take() {
            match id_map.get(&p) {
                Some(&pid) if !dropped.contains(&pid) => gate.parent = Some(pid),
                _ => warnings.push(format!("gate '{}': parent '{p}' is not an imported gate — made a root gate", gate.name)),
            }
        }
    }

    let gates: Vec<Gate> = built.into_iter().filter(|(g, _)| !dropped.contains(&g.id)).map(|(g, _)| g).collect();
    if gates.is_empty() && !warnings.is_empty() {
        return Err(format!("no gates could be imported: {}", warnings.join("; ")));
    }
    Ok((gates, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lin() -> AxisTransform { AxisTransform::Linear }

    #[test]
    fn exports_rect_range_polygon_with_hierarchy_and_comp_ref() {
        let gates = vec![
            Gate { id: 1, name: "Cells".into(), parent: None, x_channel: "FSC-A".into(), y_channel: "SSC-A".into(),
                x_transform: lin(), y_transform: lin(),
                shape: GateShape::Rect { x_min: 20000.0, x_max: 1e6, y_min: -1e6, y_max: 1e6 }, quad_group: None },
            Gate { id: 2, name: "FITCpos".into(), parent: Some(1), x_channel: "FITC-A".into(), y_channel: "FITC-A".into(),
                x_transform: lin(), y_transform: lin(),
                shape: GateShape::Range { x_min: 5000.0, x_max: 1e6 }, quad_group: None },
            Gate { id: 3, name: "PEpos".into(), parent: None, x_channel: "PE-A".into(), y_channel: "SSC-A".into(),
                x_transform: lin(), y_transform: lin(),
                shape: GateShape::Polygon { vertices: vec![[5000.0, -1e6], [50000.0, -1e6], [50000.0, 1e6], [5000.0, 1e6]] }, quad_group: None },
        ];
        let (xml, warns) = to_gating_ml(&gates, &["FITC-A".into(), "PE-A".into(), "PE-Cy7-A".into()], true);
        assert!(warns.is_empty(), "linear-axis gates should export without warnings: {warns:?}");
        assert!(xml.contains("Gating-ML"));
        assert!(xml.contains("RectangleGate gating:id=\"Cells\""));
        assert!(xml.contains("gating:parent_id=\"Cells\""), "hierarchy must be emitted");
        assert!(xml.contains("PolygonGate gating:id=\"PEpos\""));
        // FSC (scatter) uncompensated; FITC (fluor in spillover) -> FCS
        assert!(xml.contains("name=\"FSC-A\"") && xml.contains("compensation-ref=\"uncompensated\""));
        assert!(xml.contains("compensation-ref=\"FCS\""), "fluor dimension should reference FCS compensation");
        assert!(xml.contains("gating:min=\"20000\""), "linear bound exported verbatim");
        assert!(xml.contains("<gating:vertex>"));
    }

    #[test]
    fn asinh_axis_aligned_gate_exports_in_data_space() {
        // Asinh-display Range -> data-space RectangleGate (exact, axis-aligned). The
        // display bound 2.0 maps to data sinh(2)*150 ≈ 543.9.
        let g = vec![Gate { id: 1, name: "pos".into(), parent: None,
            x_channel: "FITC-A".into(), y_channel: "FITC-A".into(),
            x_transform: AxisTransform::Asinh { cofactor: 150.0 }, y_transform: AxisTransform::Asinh { cofactor: 150.0 },
            shape: GateShape::Range { x_min: 2.0, x_max: 100.0 }, quad_group: None }];
        let (xml, warns) = to_gating_ml(&g, &["FITC-A".into()], true);
        assert!(warns.is_empty(), "axis-aligned asinh gate is exact (no warning)");
        let expected = (2.0_f64).sinh() * 150.0; // ≈ 543.9
        assert!(xml.contains(&format!("gating:min=\"{}\"", num(expected))), "asinh bound must be inverse-mapped to data space; xml=\n{xml}");
        assert!(!xml.contains("gating:max"), "open upper bound (asinh 100 -> huge) should be omitted");
    }

    // ── Import ──────────────────────────────────────────────────────────────

    const CH: &[&str] = &["FSC-A", "SSC-A", "FITC-A", "PE-A"];
    fn channels() -> Vec<String> { CH.iter().map(|s| s.to_string()).collect() }

    #[test]
    fn export_then_import_round_trips_exactly() {
        // Linear-axis gates export bounds verbatim (data space) and import back
        // with identity transforms — geometry, names, hierarchy and booleans survive.
        let gates = vec![
            Gate { id: 1, name: "Cells".into(), parent: None, x_channel: "FSC-A".into(), y_channel: "SSC-A".into(),
                x_transform: lin(), y_transform: lin(),
                shape: GateShape::Rect { x_min: 20000.0, x_max: 1e6, y_min: -1e6, y_max: 1e6 }, quad_group: None },
            Gate { id: 2, name: "FITCpos".into(), parent: Some(1), x_channel: "FITC-A".into(), y_channel: "FITC-A".into(),
                x_transform: lin(), y_transform: lin(),
                shape: GateShape::Range { x_min: 5000.0, x_max: 1e6 }, quad_group: None },
            Gate { id: 3, name: "PEpos".into(), parent: None, x_channel: "PE-A".into(), y_channel: "SSC-A".into(),
                x_transform: lin(), y_transform: lin(),
                shape: GateShape::Polygon { vertices: vec![[5000.0, -1e6], [50000.0, -1e6], [50000.0, 1e6], [5000.0, 1e6]] }, quad_group: None },
            Gate { id: 4, name: "Both".into(), parent: Some(1), x_channel: "FITC-A".into(), y_channel: "PE-A".into(),
                x_transform: lin(), y_transform: lin(),
                shape: GateShape::Boolean { op: BoolOp::And, refs: vec![2, 3] }, quad_group: None },
        ];
        let (xml, warns) = to_gating_ml(&gates, &["FITC-A".into(), "PE-A".into()], true);
        assert!(warns.is_empty());
        let (back, warns) = from_gating_ml(&xml, &channels()).expect("import");
        assert!(warns.is_empty(), "round trip should be warning-free: {warns:?}");
        assert_eq!(back.len(), 4);
        // Document order preserved → ids 1..4 map onto the original ids.
        let by_name: HashMap<&str, &Gate> = back.iter().map(|g| (g.name.as_str(), g)).collect();
        assert_eq!(by_name["Cells"].shape, GateShape::Rect { x_min: 20000.0, x_max: 1e6, y_min: -1e6, y_max: 1e6 });
        assert_eq!(by_name["FITCpos"].shape, GateShape::Range { x_min: 5000.0, x_max: 1e6 });
        assert_eq!(by_name["PEpos"].shape, GateShape::Polygon {
            vertices: vec![[5000.0, -1e6], [50000.0, -1e6], [50000.0, 1e6], [5000.0, 1e6]] });
        assert_eq!(by_name["FITCpos"].parent, Some(by_name["Cells"].id), "hierarchy must survive");
        assert_eq!(by_name["Both"].parent, Some(by_name["Cells"].id));
        match &by_name["Both"].shape {
            GateShape::Boolean { op, refs } => {
                assert_eq!(*op, BoolOp::And);
                assert_eq!(refs.len(), 2);
                assert!(refs.contains(&by_name["FITCpos"].id) && refs.contains(&by_name["PEpos"].id));
            }
            s => panic!("expected Boolean, got {s:?}"),
        }
        assert!(back.iter().all(|g| matches!(g.x_transform, AxisTransform::Linear)
            && matches!(g.y_transform, AxisTransform::Linear)));
        // Channels survive verbatim.
        assert_eq!(by_name["PEpos"].x_channel, "PE-A");
        assert_eq!(by_name["PEpos"].y_channel, "SSC-A");
    }

    #[test]
    fn import_ellipsoid_gate_becomes_ellipse() {
        let xml = format!(r#"<?xml version="1.0" encoding="UTF-8"?>
<gating:Gating-ML xmlns:gating="{NS_G}" xmlns:data-type="{NS_DT}">
  <gating:EllipsoidGate gating:id="E1" gating:name="Lymph">
    <gating:dimension gating:compensation-ref="FCS"><data-type:fcs-dimension data-type:name="FITC-A"/></gating:dimension>
    <gating:dimension gating:compensation-ref="FCS"><data-type:fcs-dimension data-type:name="PE-A"/></gating:dimension>
    <gating:mean>
      <gating:coordinate data-type:value="100"/>
      <gating:coordinate data-type:value="200"/>
    </gating:mean>
    <gating:covarianceMatrix>
      <gating:row><gating:entry data-type:value="400"/><gating:entry data-type:value="0"/></gating:row>
      <gating:row><gating:entry data-type:value="0"/><gating:entry data-type:value="100"/></gating:row>
    </gating:covarianceMatrix>
    <gating:distanceSquare data-type:value="4"/>
  </gating:EllipsoidGate>
</gating:Gating-ML>"#);
        let (gates, warns) = from_gating_ml(&xml, &channels()).expect("import");
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(gates.len(), 1);
        // λ = (400, 100), d = 2 → semi-axes 2·20 = 40 (x) and 2·10 = 20 (y).
        assert_eq!(gates[0].name, "Lymph");
        match &gates[0].shape {
            GateShape::Ellipse { cx, cy, rx, ry, angle } => {
                assert!((*cx, *cy, *rx, *ry, *angle) == (100.0, 200.0, 40.0, 20.0, 0.0));
            }
            s => panic!("expected Ellipse, got {s:?}"),
        }
    }

    #[test]
    fn import_rotated_ellipsoid_matches_quadratic_form() {
        // cov [[2,1],[1,2]], d²=1: λ = (3,1), major axis at 45°. A point on the
        // major semi-axis must be inside; a point off the minor axis outside.
        let xml = format!(r#"<gating:Gating-ML xmlns:gating="{NS_G}" xmlns:data-type="{NS_DT}">
  <gating:EllipsoidGate gating:id="E1">
    <gating:dimension><data-type:fcs-dimension data-type:name="FITC-A"/></gating:dimension>
    <gating:dimension><data-type:fcs-dimension data-type:name="PE-A"/></gating:dimension>
    <gating:mean><gating:coordinate data-type:value="0"/><gating:coordinate data-type:value="0"/></gating:mean>
    <gating:covarianceMatrix>
      <gating:row><gating:entry data-type:value="2"/><gating:entry data-type:value="1"/></gating:row>
      <gating:row><gating:entry data-type:value="1"/><gating:entry data-type:value="2"/></gating:row>
    </gating:covarianceMatrix>
    <gating:distanceSquare data-type:value="1"/>
  </gating:EllipsoidGate>
</gating:Gating-ML>"#);
        let (gates, warns) = from_gating_ml(&xml, &channels()).expect("import");
        assert!(warns.is_empty(), "{warns:?}");
        let GateShape::Ellipse { rx, ry, angle, .. } = &gates[0].shape else { panic!("expected Ellipse") };
        assert!((angle - std::f64::consts::FRAC_PI_4).abs() < 1e-9, "major axis at 45°, got {angle}");
        assert!((rx - 3f64.sqrt()).abs() < 1e-9 && (ry - 1.0).abs() < 1e-9);
        let s = std::f64::consts::FRAC_PI_4.sin();
        // Just inside the major semi-axis and just outside it (float-safe margins:
        // the exact boundary point can land a ulp outside due to the 45° rotation).
        assert!(gates[0].shape.contains(0.99 * 3.0_f64.sqrt() * s, 0.99 * 3.0_f64.sqrt() * s));
        assert!(!gates[0].shape.contains(1.01 * 3.0_f64.sqrt() * s, 1.01 * 3.0_f64.sqrt() * s));
        // Along the minor axis, 1% beyond the semi-axis — outside.
        assert!(!gates[0].shape.contains(1.01 * s, -1.01 * s));
    }

    #[test]
    fn import_skips_unsupported_constructs_with_warnings() {
        let xml = format!(r#"<gating:Gating-ML xmlns:gating="{NS_G}" xmlns:data-type="{NS_DT}">
  <gating:QuadrantGate gating:id="Q1"><gating:divider gating:id="d1"/></gating:QuadrantGate>
  <gating:RectangleGate gating:id="R1">
    <gating:dimension gating:transformation-ref="t1"><data-type:fcs-dimension data-type:name="FITC-A"/></gating:dimension>
  </gating:RectangleGate>
  <gating:RectangleGate gating:id="R2">
    <gating:dimension><data-type:fcs-dimension data-type:name="ZZZ-A"/></gating:dimension>
  </gating:RectangleGate>
  <gating:RectangleGate gating:id="R3">
    <gating:dimension><data-type:new-dimension gating:transformation-ref="t2"/></gating:dimension>
  </gating:RectangleGate>
  <gating:RectangleGate gating:id="R5">
    <gating:dimension gating:compensation-ref="M1"><data-type:fcs-dimension data-type:name="FITC-A"/></gating:dimension>
  </gating:RectangleGate>
  <gating:BooleanGate gating:id="B1">
    <gating:and><gating:gateReference gating:ref="NOPE"/></gating:and>
  </gating:BooleanGate>
  <gating:BooleanGate gating:id="B2">
    <gating:and>
      <gating:gateReference gating:ref="R4" gating:use-as-complement="true"/>
      <gating:gateReference gating:ref="R4"/>
    </gating:and>
  </gating:BooleanGate>
  <gating:RectangleGate gating:id="R4">
    <gating:dimension gating:min="100"><data-type:fcs-dimension data-type:name="FITC-A"/></gating:dimension>
  </gating:RectangleGate>
</gating:Gating-ML>"#);
        let (gates, warns) = from_gating_ml(&xml, &channels()).expect("import");
        assert_eq!(gates.len(), 1, "only R4 survives: {gates:?}");
        assert_eq!(gates[0].shape, GateShape::Range { x_min: 100.0, x_max: 1e9 }, "open max → sentinel");
        let all = warns.join(" | ");
        for needle in ["QuadrantGate", "transformation", "ZZZ-A", "ratio", "spectrum matrix", "unresolvable", "use-as-complement"] {
            assert!(all.contains(needle), "missing warning about {needle}: {all}");
        }
    }

    #[test]
    fn import_rejects_non_gatingml_root_and_empty_doc() {
        assert!(from_gating_ml("<Workspace><x/></Workspace>", &channels()).is_err());
        assert!(from_gating_ml("not xml at all <<<", &channels()).is_err());
        let (gates, warns) = from_gating_ml(&format!("<gating:Gating-ML xmlns:gating=\"{NS_G}\"/>"), &channels()).unwrap();
        assert!(gates.is_empty() && warns.is_empty());
    }

    #[test]
    fn import_open_bounds_and_parent_after_child() {
        // A child declared before its parent, and fully open dimensions.
        let xml = format!(r#"<gating:Gating-ML xmlns:gating="{NS_G}" xmlns:data-type="{NS_DT}">
  <gating:RectangleGate gating:id="child" gating:parent_id="parent">
    <gating:dimension><data-type:fcs-dimension data-type:name="FITC-A"/></gating:dimension>
    <gating:dimension><data-type:fcs-dimension data-type:name="PE-A"/></gating:dimension>
  </gating:RectangleGate>
  <gating:RectangleGate gating:id="parent">
    <gating:dimension gating:max="500"><data-type:fcs-dimension data-type:name="FSC-A"/></gating:dimension>
    <gating:dimension gating:min="-500"><data-type:fcs-dimension data-type:name="SSC-A"/></gating:dimension>
  </gating:RectangleGate>
</gating:Gating-ML>"#);
        let (gates, warns) = from_gating_ml(&xml, &channels()).expect("import");
        assert!(warns.is_empty(), "{warns:?}");
        assert_eq!(gates.len(), 2);
        let child = gates.iter().find(|g| g.name == "child").unwrap();
        let parent = gates.iter().find(|g| g.name == "parent").unwrap();
        assert_eq!(child.parent, Some(parent.id), "forward parent reference must resolve");
        assert_eq!(child.shape, GateShape::Rect { x_min: -1e9, x_max: 1e9, y_min: -1e9, y_max: 1e9 });
        assert_eq!(parent.shape, GateShape::Rect { x_min: -1e9, x_max: 500.0, y_min: -500.0, y_max: 1e9 });
    }
}
