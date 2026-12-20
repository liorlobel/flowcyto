//! Zebra plot: events sorted along one channel, each selected marker drawn as
//! a horizontal colour band — co-expression "stripes" become visible along the
//! sort gradient (a compact alternative to a grid of pairwise scatters).
//!
//! Pure matrix building: the GUI subsamples the sorted events, applies the
//! per-channel display transforms and renders the rows as a texture.

/// Cap on texture columns: the GUI stride-samples the sorted events down to
/// this many columns (3000 × rows keeps the heat texture GPU-friendly).
pub const MAX_COLS: usize = 3_000;

/// Sort event indices by `sort_col` and gather `markers` alongside.
///
/// Sorting uses raw compensated values: the GUI's axis transforms are monotone,
/// so raw order == display order. Ties break by event index → deterministic.
/// Returns `(rows, order)`: `rows[m][c]` is marker `m`'s raw value at sorted
/// column `c`, `order[c]` is the original event index of column `c`.
pub fn build(
    data: &[f64], n: usize, d: usize, sort_col: usize, markers: &[usize],
) -> (Vec<Vec<f64>>, Vec<usize>) {
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| {
        data[a * d + sort_col]
            .total_cmp(&data[b * d + sort_col])
            .then_with(|| a.cmp(&b))
    });
    let rows = markers
        .iter()
        .map(|&m| order.iter().map(|&e| data[e * d + m]).collect())
        .collect();
    (rows, order)
}

/// Per-row [min, max] over finite values, for the GUI's [0,1] colour
/// normalisation. Empty or all-non-finite rows → (0.0, 1.0).
pub fn row_extents(rows: &[Vec<f64>]) -> Vec<(f64, f64)> {
    rows.iter()
        .map(|row| {
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            for &v in row {
                if v.is_finite() {
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
            }
            if lo > hi { (0.0, 1.0) } else { (lo, hi) }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_sorts_and_gathers() {
        // 3 events × 2 channels: e0=(5,100), e1=(1,200), e2=(9,300);
        // sort by col 0 → 1, 5, 9, marker = col 1
        let data = vec![5.0, 100.0, 1.0, 200.0, 9.0, 300.0];
        let (rows, order) = build(&data, 3, 2, 0, &[1]);
        assert_eq!(order, vec![1, 0, 2]);
        assert_eq!(rows, vec![vec![200.0, 100.0, 300.0]]);
    }

    #[test]
    fn build_ties_break_by_index() {
        // sort values 7, 10, 7 → tied 7s keep original order
        let data = vec![7.0, 9.0, 10.0, 20.0, 7.0, 30.0];
        let (_rows, order) = build(&data, 3, 2, 0, &[]);
        assert_eq!(order, vec![0, 2, 1]);
    }

    #[test]
    fn build_multiple_markers_and_empty() {
        let data = vec![2.0, 5.0, 1.0, 1.0, 3.0, 2.0]; // 3×2; sort col 1 → 5, 1, 2
        let (rows, order) = build(&data, 3, 2, 1, &[0, 1]);
        assert_eq!(order, vec![1, 2, 0]);
        assert_eq!(rows[0], vec![1.0, 3.0, 2.0]); // marker 0 (col 0) in sort order
        assert_eq!(rows[1], vec![1.0, 2.0, 5.0]); // marker 1 (col 1) in sort order
        // empty input still returns one (empty) row per marker
        let (rows, order) = build(&[], 0, 2, 0, &[0, 1]);
        assert!(order.is_empty());
        assert_eq!(rows, vec![Vec::<f64>::new(), Vec::<f64>::new()]);
    }

    #[test]
    fn row_extents_edges() {
        assert_eq!(row_extents(&[]), vec![]);
        assert_eq!(row_extents(&[vec![]]), vec![(0.0, 1.0)]);
        assert_eq!(row_extents(&[vec![4.0; 3]]), vec![(4.0, 4.0)]); // constant row
        assert_eq!(row_extents(&[vec![1.0, f64::NAN, 3.0]]), vec![(1.0, 3.0)]); // NaN skipped
    }
}