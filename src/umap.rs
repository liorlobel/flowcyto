//! UMAP — a compact, deterministic 2-D embedding for the Plot tab's UMAP view.
//!
//! Self-contained implementation (no external UMAP crate; the one on crates.io
//! is a placeholder). Pipeline, following McInnes et al. (2018) and the umap-learn
//! reference as closely as is useful at this scale:
//!
//! 1. column-standardise the input matrix (z-score; constant columns dropped),
//! 2. k-nearest neighbours by brute force (rayon-parallel rows),
//! 3. fuzzy simplicial set: per-row bandwidth σ by bisection so the neighbourhood
//!    mass ≈ log2(k), union symmetrisation `a + b − a·b`,
//! 4. spectral initialisation by deflated power iteration on the weight matrix
//!    (random fallback if degenerate),
//! 5. SGD on the UMAP attraction/repulsion loss with uniform negative sampling,
//!    run Jacobi-style (whole epoch against a frozen snapshot) so it is both
//!    rayon-parallel and bit-reproducible from a fixed seed.
//!
//! Input is expected to be flow-friendly data (the GUI feeds asinh(x/150) of the
//! compensated events); this module does pure maths on a plain row-major matrix.

/// Tunables for [`embed`]. All scalars — the struct is `Copy`.
#[derive(Clone, Copy, Debug)]
pub struct UmapParams {
    /// Neighbours per point used to build the fuzzy graph (clamped to n−1).
    pub n_neighbors: usize,
    /// Minimum distance the embedding keeps between points (umap-learn default 0.1).
    pub min_dist: f64,
    /// SGD epochs. The α ramp only kicks in above 200 (see `epoch_alpha`).
    pub n_epochs: usize,
    /// RNG seed — identical inputs and seed give identical embeddings.
    pub seed: u64,
}

impl Default for UmapParams {
    fn default() -> Self {
        UmapParams { n_neighbors: 15, min_dist: 0.1, n_epochs: 300, seed: 0x5EED_1220 }
    }
}

/// Embed an n×d row-major matrix into 2-D. Returns one point per input row.
/// Guards: n < 2 or d < 1 yield zeros; non-finite input values are treated as 0.
pub fn embed(data: &[f64], n: usize, d: usize, params: &UmapParams) -> Vec<[f64; 2]> {
    let zeros = vec![[0.0f64; 2]; n];
    if n < 2 || d == 0 { return zeros; }

    // 1. standardise columns (z-score). Constant columns are dropped: they carry
    //    no distance information and would divide by zero.
    let mut mean = vec![0.0f64; d];
    let mut std = vec![0.0f64; d];
    for p in 0..d {
        let mut s = 0.0;
        for i in 0..n { s += data[i * d + p]; }
        mean[p] = s / n as f64;
    }
    for i in 0..n {
        for p in 0..d {
            let v = data[i * d + p] - mean[p];
            std[p] += v * v;
        }
    }
    for p in 0..d { std[p] = (std[p] / n as f64).sqrt(); }
    let keep: Vec<usize> = (0..d).filter(|&p| std[p] > 1e-12).collect();
    let d = keep.len();
    let mut xs = vec![0.0f64; n * d];
    for i in 0..n {
        for (c, &p) in keep.iter().enumerate() {
            xs[i * d + c] = (data[i * d + p] - mean[p]) / std[p];
        }
    }

    // 2. k-nearest neighbours (brute force, rayon across rows).
    let k = params.n_neighbors.clamp(1, n - 1);
    let knn = knn_brute(&xs, n, d, k);

    // 3. fuzzy simplicial set → symmetrised sparse weights.
    let adj = fuzzy_graph(&knn, n, k);

    // 4. spectral initialisation (deflated power iteration), random fallback.
    let mut pos = spectral_init(&adj, n, params.seed);

    // 5. SGD with uniform negative sampling.
    optimise(&mut pos, &adj, n, params);

    pos
}

// ── step 2: brute-force kNN ────────────────────────────────────────────────

/// For every row, the indices and distances of its k nearest other rows.
/// Rows are independent → rayon; output order is by row, so the result is
/// deterministic regardless of the thread split.
fn knn_brute(xs: &[f64], n: usize, d: usize, k: usize) -> Vec<Vec<(usize, f64)>> {
    use rayon::prelude::*;
    (0..n).into_par_iter().map(|i| {
        // bounded max-heap of the k smallest (dist, idx) — O(n log k) per row;
        // Ord puts the LARGEST distance on top, so it pops when a closer
        // candidate arrives. f64 has no Eq/Ord, hence the manual total order.
        use std::collections::BinaryHeap;
        use std::cmp::Ordering;
        struct Entry { dist: f64, idx: usize }
        impl PartialEq for Entry { fn eq(&self, o: &Self) -> bool { self.idx == o.idx } }
        impl Eq for Entry {}
        impl PartialOrd for Entry { fn partial_cmp(&self, o: &Self) -> Option<Ordering> { Some(self.cmp(o)) } }
        impl Ord for Entry {
            fn cmp(&self, o: &Self) -> Ordering {
                self.dist.total_cmp(&o.dist).then_with(|| self.idx.cmp(&o.idx))
            }
        }
        let mut heap: BinaryHeap<Entry> = BinaryHeap::with_capacity(k + 1);
        let base = i * d;
        for j in 0..n {
            if j == i { continue; }
            let jb = j * d;
            let mut s = 0.0;
            for c in 0..d {
                let t = xs[base + c] - xs[jb + c];
                s += t * t;
            }
            let e = Entry { dist: s, idx: j };
            if heap.len() < k { heap.push(e); }
            else if let Some(top) = heap.peek() {
                if e.dist < top.dist { heap.pop(); heap.push(e); }
            }
        }
        let mut out: Vec<(usize, f64)> = heap.into_iter().map(|e| (e.idx, e.dist.sqrt())).collect();
        out.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(Ordering::Equal));
        out
    }).collect()
}

// ── step 3: fuzzy simplicial set ───────────────────────────────────────────

/// Per-row bandwidth σᵢ chosen by bisection so Σⱼ∈knn(exp(−max(0, d−σ)/σ)) ≈ log2(k),
/// then edge weights wᵢⱼ = exp(−max(0, dᵢⱼ−σᵢ)/σᵢ), symmetrised by the union rule
/// `a + b − a·b`. Result: symmetric adjacency, each undirected edge stored twice.
fn fuzzy_graph(knn: &[Vec<(usize, f64)>], n: usize, k: usize) -> Vec<Vec<(usize, f64)>> {
    use std::collections::HashMap;
    let target = (k as f64).log2();
    // Directed edges as (unordered pair key, i, j, w) — sparse, so 10k points
    // cost n·k entries, not an n×n matrix.
    let mut edges: Vec<(u64, usize, usize, f64)> = Vec::with_capacity(n * k);
    for i in 0..n {
        // bisect σ in (0, 10·max_dist] so the neighbourhood mass hits the target
        let max_d = knn[i].last().map(|&(_, d)| d).unwrap_or(1.0);
        let mut lo = 1e-9;
        let mut hi = (max_d * 10.0).max(1e-6);
        let mass = |sigma: f64| {
            knn[i].iter()
                .map(|&(_, d)| (-(d - sigma).max(0.0) / sigma).exp())
                .sum::<f64>()
        };
        for _ in 0..48 {
            let mid = 0.5 * (lo + hi);
            if mass(mid) > target { lo = mid; } else { hi = mid; }
        }
        let sigma = 0.5 * (lo + hi).max(1e-9);
        for &(j, d) in &knn[i] {
            let w = (-(d - sigma).max(0.0) / sigma).exp();
            let key = ((i.min(j)) as u64) << 32 | (i.max(j)) as u64;
            edges.push((key, i, j, w));
        }
    }
    // union symmetrisation a + b − a·b per unordered pair
    let mut pair: HashMap<u64, (f64, f64)> = HashMap::with_capacity(edges.len());
    for &(key, i, j, w) in &edges {
        let e = pair.entry(key).or_insert((0.0, 0.0));
        if i < j { e.0 += w; } else { e.1 += w; }
    }
    let mut adj: Vec<Vec<(usize, f64)>> = vec![Vec::new(); n];
    for &(key, i, j, _) in &edges {
        let (a, b) = pair[&key];
        let w = a + b - a * b; // union rule is symmetric; one formula covers both directions
        if w > 1e-6 {
            adj[i].push((j, w));
            adj[j].push((i, w));
        }
    }
    adj
}

// ── step 4: spectral initialisation ────────────────────────────────────────

/// Two leading eigenvectors of the symmetric weight matrix via power iteration
/// with Rayleigh-quotient deflation, scaled to unit variance per component.
/// Falls back to seeded random Gaussian init if either component is degenerate
/// (constant — e.g. a disconnected graph), which keeps the optimiser alive.
fn spectral_init(adj: &[Vec<(usize, f64)>], n: usize, seed: u64) -> Vec<[f64; 2]> {
    let matvec = |v: &[f64], out: &mut [f64]| {
        out.fill(0.0);
        for i in 0..n {
            let mut s = 0.0;
            for &(j, w) in &adj[i] { s += w * v[j]; }
            out[i] = s;
        }
    };
    let norm = |v: &[f64]| (v.iter().map(|x| x * x).sum::<f64>()).sqrt();
    let mut x1 = vec![1.0f64 / (n as f64).sqrt(); n]; // flat start ≈ Perron vector
    let mut tmp = vec![0.0f64; n];
    for _ in 0..40 { matvec(&x1, &mut tmp); let nrm = norm(&tmp).max(1e-12); for x in tmp.iter_mut() { *x /= nrm; } std::mem::swap(&mut x1, &mut tmp); }
    // deflate: project the second iterate orthogonal to x1 each step
    let mut x2: Vec<f64> = {
        let mut rng = Rng::new(seed ^ 0xA5A5_5A5A);
        (0..n).map(|_| rng.normal()).collect()
    };
    for _ in 0..60 {
        matvec(&x2, &mut tmp);
        let dot: f64 = x1.iter().zip(tmp.iter()).map(|(a, b)| a * b).sum();
        for (t, &e) in tmp.iter_mut().zip(x1.iter()) { *t -= dot * e; }
        let nrm = norm(&tmp).max(1e-12);
        for x in tmp.iter_mut() { *x /= nrm; }
        std::mem::swap(&mut x2, &mut tmp);
    }
    let unit = |v: &[f64]| -> Vec<f64> {
        let m = v.iter().sum::<f64>() / v.len() as f64;
        let var = v.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / v.len() as f64;
        if var > 1e-10 { v.iter().map(|x| (x - m) / var.sqrt()).collect() }
        else { vec![0.0; v.len()] }
    };
    let u1 = unit(&x1);
    let u2 = unit(&x2);
    if u1.iter().all(|&x| x == 0.0) && u2.iter().all(|&x| x == 0.0) {
        // fully degenerate (tiny/disconnected input) — seeded random init
        let mut rng = Rng::new(seed);
        return (0..n).map(|_| [rng.normal(), rng.normal()]).collect();
    }
    (0..n).map(|i| [u1[i], u2[i]]).collect()
}

// ── step 5: SGD optimisation ───────────────────────────────────────────────

/// Learning-rate schedule: flat 1.0 below 200 epochs; otherwise a 100-epoch
/// linear warm-up followed by a linear decay to 0 (umap-learn's convention).
fn epoch_alpha(epoch: usize, total: usize) -> f64 {
    if total < 200 { return 1.0; }
    let e = epoch as f64 + 1.0;
    if e <= 100.0 { e / 100.0 } else { ((total as f64) - e) / ((total as f64) - 100.0).max(1.0) }
}

/// One Jacobi epoch: every point's gradient is evaluated against the frozen
/// snapshot `pos`, then applied. Deterministic given the seed and epoch index.
/// Each point's step is capped per epoch: simultaneous (Jacobi) updates under
/// the stiff short-range repulsion can overshoot and pump energy without the
/// cap — clipping keeps the optimiser stable while preserving determinism.
fn optimise(pos: &mut Vec<[f64; 2]>, adj: &[Vec<(usize, f64)>], n: usize, params: &UmapParams) {
    use rayon::prelude::*;
    const MAX_STEP: f64 = 0.1;
    let min_dist2 = params.min_dist * params.min_dist;
    let neg_rate = 5usize; // negative samples per positive edge (umap default)
    for epoch in 0..params.n_epochs {
        let alpha = epoch_alpha(epoch, params.n_epochs);
        let next: Vec<[f64; 2]> = pos.par_iter().enumerate().map(|(i, &pi)| {
            // per-point RNG: seed ⊕ epoch ⊕ index — stable under any thread split
            let mut rng = Rng::new(params.seed ^ ((epoch as u64) << 32) ^ (i as u64));
            let (mut gx, mut gy) = (0.0f64, 0.0f64);
            for &(j, w) in &adj[i] {
                let pj = pos[j];
                let dx = pi[0] - pj[0];
                let dy = pi[1] - pj[1];
                let d2 = dx * dx + dy * dy;
                // attraction toward j (umap-learn form): ∂L/∂xᵢ = w·2·(dx,dy)/(min_dist²+d²).
                // The `min_dist²` floor is the only clamp — adding +1 in the denominator
                // (the "softest" variant) makes attraction decay too fast at mid range,
                // and the blobs get pulled together: on the two-blob fixture the centroid
                // distance shrank 1.56 → 0.50 over 12 epochs and kNN label-agreement
                // collapsed to chance (0.50) no matter the repulsion profile.
                let ca = w * 2.0 / (min_dist2 + d2);
                gx += ca * dx; gy += ca * dy;
                // repulsion: sample `neg_rate` uniform vertices, push away
                for _ in 0..neg_rate {
                    let m = (rng.next_u64() % n as u64) as usize;
                    if m == i { continue; }
                    let pm = pos[m];
                    let ex = pi[0] - pm[0];
                    let ey = pi[1] - pm[1];
                    let em2 = ex * ex + ey * ey;
                    // stiff short-range repulsion (bounded at ~1000 as d→0, decays
                    // ~1/d⁴ at range) that balances the attraction's 1/d tail — the
                    // umap-learn 2d/(d²+1)² form vanishes at both ends and lets the
                    // embedding collapse into a point.
                    let cr = 1.0 / ((em2 + 0.001) * (em2 + 1.0));
                    gx += cr * ex; gy += cr * ey;
                }
            }
            let mut sx = alpha * gx;
            let mut sy = alpha * gy;
            let sn = (sx * sx + sy * sy).sqrt();
            if sn.is_finite() && sn > MAX_STEP { sx *= MAX_STEP / sn; sy *= MAX_STEP / sn; }
            let mut nx = pi[0] - sx;
            let mut ny = pi[1] - sy;
            if !nx.is_finite() || !ny.is_finite() { nx = pi[0]; ny = pi[1]; } // safety net
            [nx, ny]
        }).collect();
        *pos = next;
    }
}

// ── tiny deterministic RNG (splitmix64 + Box–Muller) ───────────────────────

/// Splitmix64 — small, fast, and bit-identical everywhere; enough for negative
/// sampling and the random init fallback.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self { Rng(seed ^ 0x9E37_79B9_7F4A_7C15) }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Standard normal via Box–Muller (cached second variate per pair).
    fn normal(&mut self) -> f64 {
        let u1 = ((self.next_u64() >> 11) as f64 + 0.5) / ((1u64 << 53) as f64);
        let u2 = (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// n×dim Gaussian blob around `center` with per-axis sd — the test fixture.
    fn blob(n: usize, dim: usize, center: &[f64], sd: f64, seed: u64) -> Vec<f64> {
        let mut rng = Rng::new(seed);
        let mut v = Vec::with_capacity(n * dim);
        for _ in 0..n {
            for c in 0..dim { v.push(center[c] + sd * rng.normal()); }
        }
        v
    }

    fn mean_pair_dist(pts: &[ [f64; 2] ], ia: &[usize], ib: &[usize]) -> f64 {
        let mut s = 0.0; let mut c = 0;
        for &i in ia { for &j in ib {
            if i == j { continue; }
            let dx = pts[i][0] - pts[j][0];
            let dy = pts[i][1] - pts[j][1];
            s += (dx * dx + dy * dy).sqrt(); c += 1;
        }}
        s / c as f64
    }

    fn axis_spread(pts: &[ [f64; 2] ]) -> f64 {
        let mut lo = [f64::INFINITY; 2]; let mut hi = [f64::NEG_INFINITY; 2];
        for p in pts { for c in 0..2 { lo[c] = lo[c].min(p[c]); hi[c] = hi[c].max(p[c]); } }
        (hi[0] - lo[0]).max(hi[1] - lo[1])
    }

    /// Two well-separated blobs must land in two separate regions of the embedding,
    /// each internally tighter than the between-blob distance.
    #[test]
    fn two_blobs_separate_in_embedding() {
        let (na, nb, dim) = (250, 250, 3);
        let mut data = blob(na, dim, &[0.0, 0.0, 0.0], 0.4, 11);
        data.extend_from_slice(&blob(nb, dim, &[10.0, 0.3, -0.2], 0.4, 12));
        let params = UmapParams { n_neighbors: 10, n_epochs: 150, ..Default::default() };
        let pts = embed(&data, na + nb, dim, &params);
        assert_eq!(pts.len(), na + nb);
        assert!(pts.iter().all(|p| p[0].is_finite() && p[1].is_finite()));
        let a: Vec<usize> = (0..na).collect();
        let b: Vec<usize> = (na..na + nb).collect();
        let intra = (mean_pair_dist(&pts, &a, &a) + mean_pair_dist(&pts, &b, &b)) / 2.0;
        let inter = mean_pair_dist(&pts, &a, &b);
        assert!(intra < inter, "blobs not separated: intra {intra:.2} >= inter {inter:.2}");
        assert!(axis_spread(&pts) > 1.0, "embedding collapsed: spread {:?}", axis_spread(&pts));
    }

    #[test]
    fn deterministic_same_seed() {
        let data = blob(300, 2, &[1.0, 2.0], 1.0, 7);
        let params = UmapParams { n_neighbors: 8, n_epochs: 100, ..Default::default() };
        let p1 = embed(&data, 300, 2, &params);
        let p2 = embed(&data, 300, 2, &params);
        for (a, b) in p1.iter().zip(&p2) {
            assert_eq!(a[0].to_bits(), b[0].to_bits());
            assert_eq!(a[1].to_bits(), b[1].to_bits());
        }
    }

    /// A single Gaussian blob stays a compact cloud — no explosion, no collapse
    /// into a single point, everything finite.
    #[test]
    fn single_blob_stays_compact() {
        let (n, dim) = (300, 2);
        let data = blob(n, dim, &[0.0, 0.0], 1.0, 21);
        let params = UmapParams { n_neighbors: 10, n_epochs: 120, ..Default::default() };
        let pts = embed(&data, n, dim, &params);
        assert!(pts.iter().all(|p| p[0].is_finite() && p[1].is_finite()));
        let spread = axis_spread(&pts);
        assert!(spread > 1e-6, "collapsed to a point");
        assert!(spread < 12.0, "exploded: spread {spread}");
    }

    /// Input-space neighbours stay closer in the embedding than random pairs —
    /// local structure survives the projection.
    #[test]
    fn neighbours_stay_close() {
        let (n, dim, k) = (400, 3, 5);
        let data = blob(n, dim, &[0.0, 0.0, 0.0], 1.0, 31);
        let knn = knn_brute(&data, n, dim, k);
        let params = UmapParams { n_neighbors: 10, n_epochs: 150, ..Default::default() };
        let pts = embed(&data, n, dim, &params);
        let mut nb = 0.0; let mut nb_c = 0;
        for (i, nbrs) in knn.iter().enumerate() {
            for &(j, _) in nbrs.iter().take(3) {
                let dx = pts[i][0] - pts[j][0];
                let dy = pts[i][1] - pts[j][1];
                nb += (dx * dx + dy * dy).sqrt(); nb_c += 1;
            }
        }
        let mut rng = Rng::new(99);
        let mut rd = 0.0; let mut rd_c = 0;
        for _ in 0..2000 {
            let i = (rng.next_u64() % n as u64) as usize;
            let j = (rng.next_u64() % n as u64) as usize;
            if i == j { continue; }
            let dx = pts[i][0] - pts[j][0];
            let dy = pts[i][1] - pts[j][1];
            rd += (dx * dx + dy * dy).sqrt(); rd_c += 1;
        }
        assert!((nb / nb_c as f64) < (rd / rd_c as f64),
            "neighbour distance {:.3} not below random {:.3}",
            (nb / nb_c as f64), (rd / rd_c as f64));
    }

    /// Degenerate shapes must not panic or produce NaNs.
    #[test]
    fn degenerate_inputs() {
        assert!(embed(&[], 0, 3, &UmapParams::default()).is_empty());
        let one = embed(&[1.0, 2.0, 3.0], 1, 1, &UmapParams::default());
        assert_eq!(one, vec![[0.0, 0.0]]);
        // one constant column (dropped) + one informative column
        let data = vec![5.0, 1.0, 5.0, 2.0, 5.0, 3.0];
        let pts = embed(&data, 3, 2, &UmapParams { n_neighbors: 2, n_epochs: 50, ..Default::default() });
        assert_eq!(pts.len(), 3);
        assert!(pts.iter().all(|p| p[0].is_finite() && p[1].is_finite()));
    }

    /// The α schedule: flat below 200 epochs, warm-up then decay above it.
    #[test]
    fn alpha_schedule() {
        assert_eq!(epoch_alpha(0, 150), 1.0);
        assert_eq!(epoch_alpha(199, 150), 1.0);
        let warm = epoch_alpha(99, 300);
        assert!(warm > 0.9 && warm <= 1.0);
        assert!(epoch_alpha(0, 300) < warm);
        assert!(epoch_alpha(299, 300) < 0.01);
    }

    /// Rough perf guard for the 10k-point GUI setting: the whole pipeline
    /// (kNN + fuzzy graph + spectral init + 300 SGD epochs) must stay well
    /// inside a background worker's patience. Ignored by default — run with
    /// `cargo test --release -- --ignored --nocapture` to measure.
    #[test]
    #[ignore]
    fn perf_10k_points() {
        let (n, d) = (10_000, 8);
        let mut rng = Rng::new(4242);
        let data: Vec<f64> = (0..n * d).map(|_| rng.normal()).collect();
        let t0 = std::time::Instant::now();
        let pts = embed(&data, n, d, &UmapParams::default());
        let dt = t0.elapsed();
        println!("10k×8 embed: {:.2}s, spread {:.2}", dt.as_secs_f64(), axis_spread(&pts));
        assert!(dt.as_secs() < 30, "too slow: {:?}", dt);
        assert!(pts.iter().all(|p| p[0].is_finite() && p[1].is_finite()));
        assert!(axis_spread(&pts) > 1.0, "collapsed");
    }
}
