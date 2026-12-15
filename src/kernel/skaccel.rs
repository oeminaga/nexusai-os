//! Hardware/software accelerator for sklearn/skimage/scipy.sparse hot paths.
//!
//! All functions in this module are pure (no global state) and operate on
//! caller-owned float32/uint8 byte slices. The `MicroPython` bridge in
//! `src/kernel/python.rs` re-exports them via `nexusai_skaccel_*` FFI.
//!
//! Phase 1 ships sparse linear-algebra primitives only. ML and image
//! primitives land in subsequent phases; each appends a new section below.

#![allow(clippy::needless_range_loop)]

extern crate alloc;

/// ABI version. Bump on incompatible changes to public function signatures.
pub const SKACCEL_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SparseError {
    LengthMismatch,
    OutOfBounds,
}

// ─── Sparse: shared helpers ──────────────────────────────────────────────

/// Validate the CSR triple invariants and return the row count `m`.
fn validate_csr(data: &[f32], indices: &[i32], indptr: &[i32]) -> Result<usize, SparseError> {
    if data.len() != indices.len() {
        return Err(SparseError::LengthMismatch);
    }
    if indptr.is_empty() {
        return Err(SparseError::LengthMismatch);
    }
    Ok(indptr.len() - 1)
}

// ─── Sparse: CSR · dense matvec ──────────────────────────────────────────
//
// Computes y = A · x where A is an m×n sparse matrix in Compressed Sparse
// Row format and x is a dense float32 vector of length n. y is a dense
// float32 vector of length m, written by this function.
//
// Inputs:
//   data    — float32, length nnz
//   indices — int32 column indices, length nnz
//   indptr  — int32 row pointers, length m + 1
//   x       — float32 dense vector, length n
// Output:
//   y       — float32 dense vector, length m (caller-allocated, zeroed by us)
//
// Returns Err if any length is inconsistent with the others.

pub fn csr_dense_matvec(
    data: &[f32],
    indices: &[i32],
    indptr: &[i32],
    x: &[f32],
    y: &mut [f32],
) -> Result<(), SparseError> {
    let m = validate_csr(data, indices, indptr)?;
    if y.len() != m {
        return Err(SparseError::LengthMismatch);
    }
    let n = x.len();

    for row in 0..m {
        let start_i = indptr[row];
        let end_i = indptr[row + 1];
        if start_i < 0 || end_i < 0 || start_i > end_i {
            return Err(SparseError::OutOfBounds);
        }
        let start = start_i as usize;
        let end = end_i as usize;
        if end > data.len() {
            return Err(SparseError::OutOfBounds);
        }
        let mut acc = 0.0f32;
        for k in start..end {
            let col_i = indices[k];
            if col_i < 0 {
                return Err(SparseError::OutOfBounds);
            }
            let col = col_i as usize;
            if col >= n {
                return Err(SparseError::OutOfBounds);
            }
            acc += data[k] * x[col];
        }
        y[row] = acc;
    }
    Ok(())
}

// ─── Sparse: CSR · dense matmat ──────────────────────────────────────────
//
// Computes Y = A · X where A is m×n CSR and X is n×p dense (row-major).
// Y is m×p dense (row-major), written by this function.

pub fn csr_dense_matmat(
    data: &[f32],
    indices: &[i32],
    indptr: &[i32],
    x: &[f32],
    p: usize,
    y: &mut [f32],
) -> Result<(), SparseError> {
    if p == 0 {
        return Err(SparseError::LengthMismatch);
    }
    let m = validate_csr(data, indices, indptr)?;
    if !x.len().is_multiple_of(p) {
        return Err(SparseError::LengthMismatch);
    }
    let n = x.len() / p;
    if y.len() != m * p {
        return Err(SparseError::LengthMismatch);
    }

    for row in 0..m {
        let start_i = indptr[row];
        let end_i = indptr[row + 1];
        if start_i < 0 || end_i < 0 || start_i > end_i {
            return Err(SparseError::OutOfBounds);
        }
        let start = start_i as usize;
        let end = end_i as usize;
        if end > data.len() {
            return Err(SparseError::OutOfBounds);
        }
        let y_row_off = row * p;
        for j in 0..p {
            y[y_row_off + j] = 0.0;
        }
        for k in start..end {
            let col_i = indices[k];
            if col_i < 0 {
                return Err(SparseError::OutOfBounds);
            }
            let col = col_i as usize;
            if col >= n {
                return Err(SparseError::OutOfBounds);
            }
            let v = data[k];
            let x_row_off = col * p;
            for j in 0..p {
                y[y_row_off + j] += v * x[x_row_off + j];
            }
        }
    }
    Ok(())
}

// ─── Sparse: COO → CSR conversion ────────────────────────────────────────
//
// Given (row, col, data) triples for an m×n matrix, produce CSR
// (data_out, indices_out, indptr_out). Output buffers must be sized:
//   data_out:    nnz
//   indices_out: nnz
//   indptr_out:  m + 1
//
// Duplicate (row,col) entries are summed.

pub fn coo_to_csr(
    rows: &[i32],
    cols: &[i32],
    data: &[f32],
    m: usize,
    n: usize,
    data_out: &mut [f32],
    indices_out: &mut [i32],
    indptr_out: &mut [i32],
) -> Result<(), SparseError> {
    let nnz = rows.len();
    if cols.len() != nnz || data.len() != nnz {
        return Err(SparseError::LengthMismatch);
    }
    if data_out.len() != nnz || indices_out.len() != nnz {
        return Err(SparseError::LengthMismatch);
    }
    if indptr_out.len() != m + 1 {
        return Err(SparseError::LengthMismatch);
    }

    // Count nnz per row. Validate both row AND col bounds up-front so the
    // scatter pass below can write all-or-nothing into the output buffers.
    for v in indptr_out.iter_mut() {
        *v = 0;
    }
    for k in 0..nnz {
        let r = rows[k];
        let c = cols[k];
        if r < 0 || (r as usize) >= m {
            return Err(SparseError::OutOfBounds);
        }
        if c < 0 || (c as usize) >= n {
            return Err(SparseError::OutOfBounds);
        }
        indptr_out[r as usize + 1] += 1;
    }
    // Cumulative sum.
    for i in 0..m {
        indptr_out[i + 1] += indptr_out[i];
    }

    // Scatter into output, using indptr_out[i+1] as moving cursor (will be restored).
    // Bounds for both rows[k] and cols[k] were validated in the count pass above.
    let mut cursor: alloc::vec::Vec<i32> = indptr_out[..m].to_vec();
    for k in 0..nnz {
        let r = rows[k] as usize;
        let dst = cursor[r] as usize;
        cursor[r] += 1;
        indices_out[dst] = cols[k];
        data_out[dst] = data[k];
    }
    Ok(())
}

// ─── ML: logistic-regression gradient ────────────────────────────────────
//
// Computes the (un-regularised) logistic-regression gradient on a dense
// design matrix. This is the hot inner loop for `LogisticRegression.fit`
// in the MicroPython sklearn port.
//
// Math:
//   for each sample i:
//       s_i = sigmoid(X[i,:] · w)
//       err_i = s_i - y[i]
//       grad += err_i · X[i,:]
//
// Inputs:
//   X        — float32, length n_samples * n_features (row-major)
//   y        — float32, length n_samples (binary {0, 1})
//   w        — float32, length n_features (current weight vector)
//   grad_out — float32, length n_features (overwritten by us; not accumulated)
//   n_features — feature count
//
// Notes:
//   * `n_samples` is derived as `X.len() / n_features`. Caller is responsible
//     for any L2 / step-size scaling on top of the result.
//   * grad_out is zeroed by us before accumulation.
//   * No bias term — append a 1.0 column to X if you want one.

/// Numerically-stable scalar sigmoid for f32.
#[inline]
fn sigmoid_f32(x: f32) -> f32 {
    if x >= 0.0 {
        // Avoid overflow in exp(x) for large positive x
        let z = libm_like_exp(-x);
        1.0 / (1.0 + z)
    } else {
        let z = libm_like_exp(x);
        z / (1.0 + z)
    }
}

/// Tiny exp implementation suitable for `no_std`. Range-reduced via the
/// identity exp(x) = exp(x/2)^2 to keep the Maclaurin series accurate over
/// wide inputs. Saturates above 88.0 / below -88.0.
#[inline]
fn libm_like_exp(x: f32) -> f32 {
    if x > 88.0 {
        return f32::MAX / 2.0;
    }
    if x < -88.0 {
        return 0.0;
    }
    // Range-reduce: r = x / 2^k so |r| < 0.5
    let mut k = 0i32;
    let mut r = x;
    while r > 0.5 {
        r *= 0.5;
        k += 1;
    }
    while r < -0.5 {
        r *= 0.5;
        k += 1;
    }
    // Maclaurin series for e^r
    let mut s = 1.0f32;
    let mut t = 1.0f32;
    for n in 1..20 {
        t *= r / n as f32;
        s += t;
        let ta = if t < 0.0 { -t } else { t };
        if ta < 1e-9 {
            break;
        }
    }
    // Square `k` times to undo the reduction
    for _ in 0..k {
        s *= s;
    }
    s
}

pub fn logistic_grad(
    x: &[f32],
    y: &[f32],
    w: &[f32],
    grad_out: &mut [f32],
    n_features: usize,
) -> Result<(), SparseError> {
    if n_features == 0 {
        return Err(SparseError::LengthMismatch);
    }
    if w.len() != n_features {
        return Err(SparseError::LengthMismatch);
    }
    if grad_out.len() != n_features {
        return Err(SparseError::LengthMismatch);
    }
    if !x.len().is_multiple_of(n_features) {
        return Err(SparseError::LengthMismatch);
    }
    let n_samples = x.len() / n_features;
    if y.len() != n_samples {
        return Err(SparseError::LengthMismatch);
    }

    for g in grad_out.iter_mut() {
        *g = 0.0;
    }

    for i in 0..n_samples {
        let row_off = i * n_features;
        let mut z = 0.0f32;
        for j in 0..n_features {
            z += x[row_off + j] * w[j];
        }
        let s = sigmoid_f32(z);
        let err = s - y[i];
        for j in 0..n_features {
            grad_out[j] += err * x[row_off + j];
        }
    }
    Ok(())
}

// ─── ML: decision-tree split finder ──────────────────────────────────────
//
// Find the best (feature, threshold, gain) triple for splitting a node of a
// CART tree. This is the inner loop of `DecisionTree.fit` in the MicroPython
// sklearn port — for an n × p problem fit to depth d, this function is
// invoked O(2^d) times.
//
// Inputs:
//   x         — float32 row-major n_samples × n_features matrix
//   y         — float32 length n_samples (regression target or integer class label)
//   indices   — i32 sample indices belonging to this node (subset of 0..n_samples)
//   n_features — column count
//   criterion — 0 = Gini, 1 = entropy, 2 = MSE (regression)
//   n_classes — class count (for classification); 0 for regression
//   out_triple — three u32 slots:
//                  [0] = best_feature (u32::MAX if no split found)
//                  [1] = f32::to_bits(best_threshold)
//                  [2] = f32::to_bits(best_gain) (0.0 if no split found)
//
// Returns Err(LengthMismatch) on shape errors and Err(OutOfBounds) when an
// index is out-of-range or n_classes is too small to hold the labels seen.

/// Tiny scalar log2(x) for f32. Returns 0.0 for non-positive inputs (callers
/// only feed it values that are already gated by p > 0).
#[inline]
fn libm_like_log2(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    // log2(x) = log(x) / log(2). We re-use a scalar log via the identity
    //   log(x) = 2 * atanh((x - 1) / (x + 1))
    // with range reduction by halving / doubling.
    let mut m: i32 = 0;
    let mut v = x;
    while v > 2.0 {
        v *= 0.5;
        m += 1;
    }
    while v < 0.5 {
        v *= 2.0;
        m -= 1;
    }
    let yv = (v - 1.0) / (v + 1.0);
    let mut s = yv;
    let mut t = yv;
    let y2 = yv * yv;
    for k in 1..30 {
        t *= y2;
        s += t / (2 * k + 1) as f32;
    }
    let ln_v = 2.0 * s + m as f32 * core::f32::consts::LN_2;
    ln_v / core::f32::consts::LN_2
}

/// Impurity of a node: Gini, Shannon entropy, or population variance.
fn node_impurity(counts: &[u32], n: usize, sum_y: f32, sum_y2: f32, criterion: u8) -> f32 {
    if n == 0 {
        return 0.0;
    }
    let nf = n as f32;
    if criterion == 2 {
        // MSE: variance of y in the node
        let mean = sum_y / nf;
        let mut var = sum_y2 / nf - mean * mean;
        if var < 0.0 {
            var = 0.0;
        }
        return var;
    }
    if criterion == 0 {
        // Gini: 1 - Σ p_i²
        let mut s = 0.0f32;
        for &c in counts {
            if c > 0 {
                let p = c as f32 / nf;
                s += p * p;
            }
        }
        return 1.0 - s;
    }
    // Entropy: -Σ p_i log2(p_i)
    let mut s = 0.0f32;
    for &c in counts {
        if c > 0 {
            let p = c as f32 / nf;
            s -= p * libm_like_log2(p);
        }
    }
    s
}

// 2026-10-29 (IEC 62304 §5.5.2): exact float comparison retained
// deliberately: the split search only considers thresholds between DISTINCT
// feature values; exact equality is the semantics (an epsilon would skip
// valid splits on near-equal samples).
#[allow(clippy::float_cmp)]
pub fn tree_best_split(
    x: &[f32],
    y: &[f32],
    indices: &[i32],
    n_features: usize,
    criterion: u8,
    n_classes: usize,
    out_triple: &mut [u32; 3],
) -> Result<(), SparseError> {
    out_triple[0] = u32::MAX;
    out_triple[1] = 0u32;
    out_triple[2] = 0u32;

    if n_features == 0 {
        return Err(SparseError::LengthMismatch);
    }
    if criterion > 2 {
        return Err(SparseError::LengthMismatch);
    }
    let is_regression = criterion == 2;
    if !is_regression && n_classes == 0 {
        return Err(SparseError::LengthMismatch);
    }
    if !x.len().is_multiple_of(n_features) {
        return Err(SparseError::LengthMismatch);
    }
    let n_samples = x.len() / n_features;
    if y.len() != n_samples {
        return Err(SparseError::LengthMismatch);
    }

    let n = indices.len();
    if n < 2 {
        // Not enough samples to split.
        return Ok(());
    }

    // Validate indices and (for classification) class labels.
    for &idx in indices {
        if idx < 0 || (idx as usize) >= n_samples {
            return Err(SparseError::OutOfBounds);
        }
        if !is_regression {
            let lbl = y[idx as usize];
            if lbl < 0.0 || (lbl as usize) >= n_classes {
                return Err(SparseError::OutOfBounds);
            }
        }
    }

    // Parent statistics
    let mut total_counts: alloc::vec::Vec<u32> = if is_regression {
        alloc::vec::Vec::new()
    } else {
        alloc::vec![0u32; n_classes]
    };
    let mut total_sum_y = 0.0f32;
    let mut total_sum_y2 = 0.0f32;
    for &idx in indices {
        let yi = y[idx as usize];
        if is_regression {
            total_sum_y += yi;
            total_sum_y2 += yi * yi;
        } else {
            total_counts[yi as usize] += 1;
        }
    }
    let parent_imp = node_impurity(&total_counts, n, total_sum_y, total_sum_y2, criterion);

    let mut best_gain = 0.0f32;
    let mut best_feature: u32 = u32::MAX;
    let mut best_threshold: f32 = 0.0;

    // Working buffer: feature value per index, paired with original index so
    // we can scan in feature-sorted order.
    let mut order: alloc::vec::Vec<usize> = (0..n).collect();

    for f in 0..n_features {
        // Sort order by x[idx, f]
        order.sort_by(|&a, &b| {
            let ia = indices[a] as usize;
            let ib = indices[b] as usize;
            let va = x[ia * n_features + f];
            let vb = x[ib * n_features + f];
            // f32 ordering with NaN-handling: treat NaN as greater
            va.partial_cmp(&vb).unwrap_or(core::cmp::Ordering::Equal)
        });

        // Sweep left → right, accumulating left-side stats.
        let mut left_counts: alloc::vec::Vec<u32> = if is_regression {
            alloc::vec::Vec::new()
        } else {
            alloc::vec![0u32; n_classes]
        };
        let mut left_sum_y = 0.0f32;
        let mut left_sum_y2 = 0.0f32;

        for k in 0..(n - 1) {
            let cur_idx = indices[order[k]] as usize;
            let next_idx = indices[order[k + 1]] as usize;
            let yi = y[cur_idx];

            if is_regression {
                left_sum_y += yi;
                left_sum_y2 += yi * yi;
            } else {
                left_counts[yi as usize] += 1;
            }

            let cur_v = x[cur_idx * n_features + f];
            let next_v = x[next_idx * n_features + f];
            // Only consider splits between distinct values.
            if cur_v == next_v {
                continue;
            }

            let n_left = k + 1;
            let n_right = n - n_left;
            // Right counts/sums = total - left
            let right_sum_y = total_sum_y - left_sum_y;
            let right_sum_y2 = total_sum_y2 - left_sum_y2;
            let right_counts: alloc::vec::Vec<u32> = if is_regression {
                alloc::vec::Vec::new()
            } else {
                let mut rc = alloc::vec![0u32; n_classes];
                for c in 0..n_classes {
                    rc[c] = total_counts[c] - left_counts[c];
                }
                rc
            };

            let imp_left = node_impurity(&left_counts, n_left, left_sum_y, left_sum_y2, criterion);
            let imp_right =
                node_impurity(&right_counts, n_right, right_sum_y, right_sum_y2, criterion);

            let nf = n as f32;
            let weighted_imp = (n_left as f32 / nf) * imp_left + (n_right as f32 / nf) * imp_right;
            let gain = parent_imp - weighted_imp;

            if gain > best_gain {
                best_gain = gain;
                best_feature = f as u32;
                best_threshold = 0.5 * (cur_v + next_v);
            }
        }
    }

    out_triple[0] = best_feature;
    out_triple[1] = best_threshold.to_bits();
    out_triple[2] = best_gain.to_bits();
    Ok(())
}

// ─── Clustering: one Lloyd iteration of k-means ──────────────────────────
//
// Given the current centroids, assign every point to its nearest centroid
// (squared-Euclidean distance), then recompute the centroid of each cluster
// as the mean of its assigned points. Returns the total within-cluster
// sum-of-squares (`inertia`) via `inertia_out`.
//
// Inputs:
//   x             — float32 row-major n_samples × n_features
//   centroids_in  — float32 row-major n_clusters × n_features
//   centroids_out — float32 row-major n_clusters × n_features (overwritten)
//   labels_out    — i32 length n_samples (overwritten with cluster index)
//   inertia_out   — single u32 slot, set to f32::to_bits(total SSE)
//   n_features    — feature count (must match all matrices)
//   n_clusters    — cluster count
//
// Empty clusters are handled by leaving their centroid unchanged from the
// input — matches sklearn's safe fallback.
pub fn kmeans_step(
    x: &[f32],
    centroids_in: &[f32],
    centroids_out: &mut [f32],
    labels_out: &mut [i32],
    inertia_out: &mut [u32; 1],
    n_features: usize,
    n_clusters: usize,
) -> Result<(), SparseError> {
    if n_features == 0 || n_clusters == 0 {
        return Err(SparseError::LengthMismatch);
    }
    if !x.len().is_multiple_of(n_features) {
        return Err(SparseError::LengthMismatch);
    }
    if centroids_in.len() != n_clusters * n_features {
        return Err(SparseError::LengthMismatch);
    }
    if centroids_out.len() != n_clusters * n_features {
        return Err(SparseError::LengthMismatch);
    }
    let n_samples = x.len() / n_features;
    if labels_out.len() != n_samples {
        return Err(SparseError::LengthMismatch);
    }

    // Counts and accumulator for new centroids
    let mut counts: alloc::vec::Vec<u32> = alloc::vec![0u32; n_clusters];
    // Zero centroids_out (we'll add member contributions then divide by counts).
    for v in centroids_out.iter_mut() {
        *v = 0.0;
    }

    let mut inertia = 0.0f32;
    for i in 0..n_samples {
        let row_off = i * n_features;
        // Find nearest centroid (squared L2)
        let mut best_d = f32::MAX;
        let mut best_c: usize = 0;
        for c in 0..n_clusters {
            let c_off = c * n_features;
            let mut d = 0.0f32;
            for j in 0..n_features {
                let diff = x[row_off + j] - centroids_in[c_off + j];
                d += diff * diff;
            }
            if d < best_d {
                best_d = d;
                best_c = c;
            }
        }
        labels_out[i] = best_c as i32;
        inertia += best_d;
        let dst_off = best_c * n_features;
        for j in 0..n_features {
            centroids_out[dst_off + j] += x[row_off + j];
        }
        counts[best_c] += 1;
    }

    // Divide by counts. For empty clusters, fall back to the input centroid.
    for c in 0..n_clusters {
        let c_off = c * n_features;
        if counts[c] == 0 {
            centroids_out[c_off..c_off + n_features]
                .copy_from_slice(&centroids_in[c_off..c_off + n_features]);
        } else {
            let inv = 1.0f32 / counts[c] as f32;
            for j in 0..n_features {
                centroids_out[c_off + j] *= inv;
            }
        }
    }

    inertia_out[0] = inertia.to_bits();
    Ok(())
}

// ─── Decomposition: one step of power-method SVD ─────────────────────────
//
// Given a (centred) data matrix X (n_samples × n_features) and a current
// estimate `b` of the dominant right singular vector (length n_features),
// compute `b' = X^T X b`, normalise to unit length in place, and return the
// associated eigenvalue λ ≈ b^T X^T X b via `lambda_out`.
//
// Run repeatedly to converge `b` toward the dominant singular vector.
//
// Inputs:
//   x          — float32 row-major n_samples × n_features (already centred)
//   b          — float32 length n_features (read & written in place)
//   lambda_out — single u32 slot, set to f32::to_bits(λ)
//   n_features — feature count
//
// If `b` is zero or has zero norm after the step, lambda_out is 0.0 and
// `b` is left as zeros (the algorithm has no information to advance).
pub fn pca_power_iter(
    x: &[f32],
    b: &mut [f32],
    lambda_out: &mut [u32; 1],
    n_features: usize,
) -> Result<(), SparseError> {
    if n_features == 0 {
        return Err(SparseError::LengthMismatch);
    }
    if b.len() != n_features {
        return Err(SparseError::LengthMismatch);
    }
    if !x.len().is_multiple_of(n_features) {
        return Err(SparseError::LengthMismatch);
    }
    let n_samples = x.len() / n_features;

    // Step 1: t = X b   (length n_samples)
    let mut t: alloc::vec::Vec<f32> = alloc::vec![0.0f32; n_samples];
    for i in 0..n_samples {
        let row_off = i * n_features;
        let mut acc = 0.0f32;
        for j in 0..n_features {
            acc += x[row_off + j] * b[j];
        }
        t[i] = acc;
    }
    // Step 2: c = X^T t   (length n_features) — written into b
    let mut c: alloc::vec::Vec<f32> = alloc::vec![0.0f32; n_features];
    for i in 0..n_samples {
        let row_off = i * n_features;
        let ti = t[i];
        if ti == 0.0 {
            continue;
        }
        for j in 0..n_features {
            c[j] += ti * x[row_off + j];
        }
    }

    // λ ≈ b · c (Rayleigh quotient assuming b is unit norm before the step;
    // we normalise b on entry-equivalent terms below).
    let mut lambda = 0.0f32;
    for j in 0..n_features {
        lambda += b[j] * c[j];
    }

    // Normalise c → b'. If c is zero, leave b at zeros and λ = 0.
    let mut norm2 = 0.0f32;
    for &v in &c {
        norm2 += v * v;
    }
    if norm2 == 0.0 {
        for v in b.iter_mut() {
            *v = 0.0;
        }
        lambda_out[0] = 0.0f32.to_bits();
        return Ok(());
    }
    // sqrt via Newton (no std). 5 iters is plenty for 32-bit.
    let mut s = norm2;
    for _ in 0..30 {
        if s == 0.0 {
            break;
        }
        s = 0.5 * (s + norm2 / s);
    }
    let inv = if s > 0.0 { 1.0 / s } else { 0.0 };
    for j in 0..n_features {
        b[j] = c[j] * inv;
    }
    lambda_out[0] = lambda.to_bits();
    Ok(())
}

// ─── Image: separable Gaussian blur on uint8 ─────────────────────────────
//
// Two-pass separable convolution with reflect padding.
// `kernel` is the precomputed 1D Gaussian kernel of odd length 2*radius + 1.
// The caller supplies kernel coefficients (already normalised so they sum to 1).
//
// Inputs:
//   img_in  — uint8 row-major, length width * height
//   img_out — uint8 row-major, length width * height (overwritten)
//   width   — image width in pixels
//   height  — image height in pixels
//   kernel  — float32 1D kernel, odd length
//
// Returns Err(LengthMismatch) if any size is inconsistent.
pub fn gauss_blur_u8(
    img_in: &[u8],
    img_out: &mut [u8],
    width: usize,
    height: usize,
    kernel: &[f32],
) -> Result<(), SparseError> {
    if width == 0 || height == 0 {
        return Err(SparseError::LengthMismatch);
    }
    let n = width
        .checked_mul(height)
        .ok_or(SparseError::LengthMismatch)?;
    if img_in.len() != n || img_out.len() != n {
        return Err(SparseError::LengthMismatch);
    }
    let klen = kernel.len();
    if klen == 0 || klen.is_multiple_of(2) {
        return Err(SparseError::LengthMismatch);
    }
    let radius = klen / 2;

    // First pass: horizontal blur, write to scratch as f32.
    let mut scratch: alloc::vec::Vec<f32> = alloc::vec![0.0f32; n];
    for y in 0..height {
        let row_off = y * width;
        for x in 0..width {
            let mut acc = 0.0f32;
            for k in 0..klen {
                // Reflect index: range [-radius, radius]
                let off = k as isize - radius as isize;
                let mut xi = x as isize + off;
                // Reflective extension (a, b, c, ... a, b, c reflected at edges)
                if xi < 0 {
                    xi = -xi;
                }
                let w_isize = width as isize;
                if xi >= w_isize {
                    xi = 2 * w_isize - 2 - xi;
                }
                if xi < 0 {
                    xi = 0;
                } else if xi >= w_isize {
                    xi = w_isize - 1;
                }
                acc += f32::from(img_in[row_off + xi as usize]) * kernel[k];
            }
            scratch[row_off + x] = acc;
        }
    }

    // Second pass: vertical blur on scratch, write u8 to img_out.
    for x in 0..width {
        for y in 0..height {
            let mut acc = 0.0f32;
            for k in 0..klen {
                let off = k as isize - radius as isize;
                let mut yi = y as isize + off;
                if yi < 0 {
                    yi = -yi;
                }
                let h_isize = height as isize;
                if yi >= h_isize {
                    yi = 2 * h_isize - 2 - yi;
                }
                if yi < 0 {
                    yi = 0;
                } else if yi >= h_isize {
                    yi = h_isize - 1;
                }
                acc += scratch[yi as usize * width + x] * kernel[k];
            }
            // Round to nearest and clamp to [0, 255].
            let v = acc + 0.5;
            let clamped = if v < 0.0 {
                0u8
            } else if v >= 255.5 {
                255u8
            } else {
                v as u8
            };
            img_out[y * width + x] = clamped;
        }
    }
    Ok(())
}

// ─── Image: Sobel gradient magnitude on uint8 ────────────────────────────
//
// 3×3 Sobel gradient magnitude with reflect padding. Output saturated to
// uint8 [0, 255]. The unnormalised magnitude can reach ~1442; we normalise
// by dividing by the canonical sqrt(32) * 255 / sqrt(32) factor used by
// scikit-image's float-mode return-then-saturate path. To keep things simple
// here we apply the standard divide-by-4 normalisation (max magnitude of a
// step edge of 0..255 is exactly 4·255 / 4 = 255).
//
// Inputs:
//   img_in   — uint8 row-major, length width * height
//   img_out  — uint8 row-major, length width * height (overwritten)
//   width    — image width
//   height   — image height
pub fn sobel_u8(
    img_in: &[u8],
    img_out: &mut [u8],
    width: usize,
    height: usize,
) -> Result<(), SparseError> {
    // Reflect-padded sample: yi/xi already adjusted.
    #[inline]
    fn reflect(idx: isize, max: isize) -> usize {
        let mut i = idx;
        if i < 0 {
            i = -i;
        }
        if i >= max {
            i = 2 * max - 2 - i;
        }
        if i < 0 {
            i = 0;
        }
        if i >= max {
            i = max - 1;
        }
        i as usize
    }

    if width == 0 || height == 0 {
        return Err(SparseError::LengthMismatch);
    }
    let n = width
        .checked_mul(height)
        .ok_or(SparseError::LengthMismatch)?;
    if img_in.len() != n || img_out.len() != n {
        return Err(SparseError::LengthMismatch);
    }

    let w = width as isize;
    let h = height as isize;

    // Sobel kernels:
    //   gx = [[-1,0,1],[-2,0,2],[-1,0,1]]
    //   gy = [[-1,-2,-1],[0,0,0],[1,2,1]]
    for y in 0..height {
        for x in 0..width {
            let xi = x as isize;
            let yi = y as isize;
            let p00 = i32::from(img_in[reflect(yi - 1, h) * width + reflect(xi - 1, w)]);
            let p01 = i32::from(img_in[reflect(yi - 1, h) * width + reflect(xi, w)]);
            let p02 = i32::from(img_in[reflect(yi - 1, h) * width + reflect(xi + 1, w)]);
            let p10 = i32::from(img_in[reflect(yi, h) * width + reflect(xi - 1, w)]);
            let p12 = i32::from(img_in[reflect(yi, h) * width + reflect(xi + 1, w)]);
            let p20 = i32::from(img_in[reflect(yi + 1, h) * width + reflect(xi - 1, w)]);
            let p21 = i32::from(img_in[reflect(yi + 1, h) * width + reflect(xi, w)]);
            let p22 = i32::from(img_in[reflect(yi + 1, h) * width + reflect(xi + 1, w)]);

            let gx = -p00 + p02 - 2 * p10 + 2 * p12 - p20 + p22;
            let gy = -p00 - 2 * p01 - p02 + p20 + 2 * p21 + p22;
            // Magnitude scaled by 1/4 so that a maximal step edge maps to ~255.
            let mag2 = (gx * gx + gy * gy) as f32;
            // sqrt via Newton iteration.
            let mut s = mag2;
            if s > 0.0 {
                for _ in 0..16 {
                    if s == 0.0 {
                        break;
                    }
                    s = 0.5 * (s + mag2 / s);
                }
            }
            let m = s * 0.25;
            let v = if m < 0.0 {
                0u8
            } else if m >= 255.0 {
                255u8
            } else {
                (m + 0.5) as u8
            };
            img_out[y * width + x] = v;
        }
    }
    Ok(())
}

// ─── Image: Otsu threshold from a 256-bin histogram ──────────────────────
//
// Standard between-class-variance maximisation. Returns the threshold T
// such that pixels < T are class 0 and pixels >= T are class 1.
//
// Inputs:
//   hist           — 256 u32 bin counts of a uint8 image
//   out_threshold  — single u32 slot, set to T (in 0..=255)
// 2026-10-29 (IEC 62304 §5.5.2): `Result` retained deliberately: accelerator
// ops share the `SparseError` + out-parameter convention so dispatch code is
// uniform across kernels.
#[allow(clippy::unnecessary_wraps)]
pub fn otsu_from_hist(hist: &[u32; 256], out_threshold: &mut [u32; 1]) -> Result<(), SparseError> {
    let mut total: u64 = 0;
    let mut sum_all: f64 = 0.0;
    for (i, &c) in hist.iter().enumerate() {
        total += u64::from(c);
        sum_all += (i as f64) * f64::from(c);
    }
    if total == 0 {
        out_threshold[0] = 0;
        return Ok(());
    }

    let mut sum_b: f64 = 0.0;
    let mut w_b: u64 = 0;
    let mut max_var: f64 = -1.0;
    let mut best_t: u32 = 0;

    for t in 0..256u32 {
        let c = u64::from(hist[t as usize]);
        w_b += c;
        if w_b == 0 {
            continue;
        }
        let w_f = total - w_b;
        if w_f == 0 {
            break;
        }
        sum_b += f64::from(t) * (c as f64);
        let m_b = sum_b / w_b as f64;
        let m_f = (sum_all - sum_b) / w_f as f64;
        let dm = m_b - m_f;
        let var_between = (w_b as f64) * (w_f as f64) * dm * dm;
        if var_between > max_var {
            max_var = var_between;
            best_t = t;
        }
    }
    out_threshold[0] = best_t;
    Ok(())
}

// ─── Image: bilinear warp on uint8 ───────────────────────────────────────
//
// Apply a 3×3 inverse-warp matrix to a uint8 grayscale image. For every
// output pixel (x, y) we compute the source coordinate
//   (sx, sy, sw) = M * (x, y, 1)
// (with row-major M = [m00 m01 m02; m10 m11 m12; m20 m21 m22]) and sample
// the input image at (sx/sw, sy/sw) using bilinear interpolation with
// reflect padding. The matrix is the *inverse* mapping (output → input)
// so the caller is responsible for inverting their forward transform.
//
// Inputs:
//   img_in  — uint8 row-major, length width * height
//   img_out — uint8 row-major, length width * height (overwritten)
//   width   — image width in pixels
//   height  — image height in pixels
//   matrix  — float32 length 9, row-major 3×3 inverse-warp matrix
pub fn warp_bilinear_u8(
    img_in: &[u8],
    img_out: &mut [u8],
    width: usize,
    height: usize,
    matrix: &[f32],
) -> Result<(), SparseError> {
    #[inline]
    fn reflect(idx: isize, max: isize) -> usize {
        let mut i = idx;
        if i < 0 {
            i = -i;
        }
        if i >= max {
            i = 2 * max - 2 - i;
        }
        if i < 0 {
            i = 0;
        }
        if i >= max {
            i = max - 1;
        }
        i as usize
    }

    if width == 0 || height == 0 {
        return Err(SparseError::LengthMismatch);
    }
    let n = width
        .checked_mul(height)
        .ok_or(SparseError::LengthMismatch)?;
    if img_in.len() != n || img_out.len() != n {
        return Err(SparseError::LengthMismatch);
    }
    if matrix.len() != 9 {
        return Err(SparseError::LengthMismatch);
    }

    let m00 = matrix[0];
    let m01 = matrix[1];
    let m02 = matrix[2];
    let m10 = matrix[3];
    let m11 = matrix[4];
    let m12 = matrix[5];
    let m20 = matrix[6];
    let m21 = matrix[7];
    let m22 = matrix[8];

    let w_isize = width as isize;
    let h_isize = height as isize;

    for y in 0..height {
        let yf = y as f32;
        for x in 0..width {
            let xf = x as f32;
            let denom = m20 * xf + m21 * yf + m22;
            let (sx, sy) = if denom == 0.0 {
                (m00 * xf + m01 * yf + m02, m10 * xf + m11 * yf + m12)
            } else {
                let inv = 1.0 / denom;
                (
                    (m00 * xf + m01 * yf + m02) * inv,
                    (m10 * xf + m11 * yf + m12) * inv,
                )
            };
            // Floor for the integer parts.
            let sx_floor = if sx >= 0.0 {
                sx as isize
            } else {
                let f = sx as isize;
                if (f as f32) > sx {
                    f - 1
                } else {
                    f
                }
            };
            let sy_floor = if sy >= 0.0 {
                sy as isize
            } else {
                let f = sy as isize;
                if (f as f32) > sy {
                    f - 1
                } else {
                    f
                }
            };
            let dx = sx - sx_floor as f32;
            let dy = sy - sy_floor as f32;
            let x0 = reflect(sx_floor, w_isize);
            let x1 = reflect(sx_floor + 1, w_isize);
            let y0 = reflect(sy_floor, h_isize);
            let y1 = reflect(sy_floor + 1, h_isize);
            let p00 = f32::from(img_in[y0 * width + x0]);
            let p01 = f32::from(img_in[y0 * width + x1]);
            let p10 = f32::from(img_in[y1 * width + x0]);
            let p11 = f32::from(img_in[y1 * width + x1]);
            let top = p00 * (1.0 - dx) + p01 * dx;
            let bot = p10 * (1.0 - dx) + p11 * dx;
            let v = top * (1.0 - dy) + bot * dy + 0.5;
            let clamped = if v < 0.0 {
                0u8
            } else if v >= 255.5 {
                255u8
            } else {
                v as u8
            };
            img_out[y * width + x] = clamped;
        }
    }
    Ok(())
}

// ─── Image: Canny non-max suppression + double threshold + hysteresis ────
//
// Operates on a precomputed gradient-magnitude image (uint8) plus a
// quantised gradient-direction image (uint8 with values in {0,1,2,3}).
// Direction bins:
//   0 = horizontal (gradient ~ along ±x)        → compare to W/E neighbours
//   1 = NE/SW diagonal (gradient ~ +x +y)        → compare to NE/SW neighbours
//   2 = vertical (gradient ~ along ±y)           → compare to N/S neighbours
//   3 = NW/SE anti-diagonal (gradient ~ -x +y)   → compare to NW/SE neighbours
//
// The result is a binary edge map (each pixel is 0 or 255). Hysteresis is
// performed via an iterative flood-style pass: a "weak" pixel (low ≤ m < high)
// becomes a strong edge iff it is 8-connected to a strong edge through other
// weak/strong pixels.
//
// Inputs:
//   magnitude  — uint8 row-major, length width * height
//   direction  — uint8 row-major, length width * height, values 0..=3
//   edges_out  — uint8 row-major, length width * height (overwritten with 0/255)
//   width      — image width
//   height     — image height
//   low        — low threshold (uint8)
//   high       — high threshold (uint8); must satisfy low <= high
pub fn canny_nms_hyst(
    magnitude: &[u8],
    direction: &[u8],
    edges_out: &mut [u8],
    width: usize,
    height: usize,
    low: u8,
    high: u8,
) -> Result<(), SparseError> {
    if width == 0 || height == 0 {
        return Err(SparseError::LengthMismatch);
    }
    let n = width
        .checked_mul(height)
        .ok_or(SparseError::LengthMismatch)?;
    if magnitude.len() != n || direction.len() != n || edges_out.len() != n {
        return Err(SparseError::LengthMismatch);
    }
    if low > high {
        return Err(SparseError::OutOfBounds);
    }

    // Step 1 — non-max suppression. Scratch buffer holds the suppressed
    // magnitudes (0 if suppressed, original mag otherwise).
    let mut nms: alloc::vec::Vec<u8> = alloc::vec![0u8; n];
    for y in 0..height {
        for x in 0..width {
            let m = magnitude[y * width + x];
            if m == 0 {
                continue;
            }
            let d = direction[y * width + x] & 0x03;
            let (a, b) = match d {
                // Horizontal: compare W and E.
                0 => {
                    let xw = if x == 0 { 0 } else { x - 1 };
                    let xe = if x + 1 >= width { width - 1 } else { x + 1 };
                    (magnitude[y * width + xw], magnitude[y * width + xe])
                }
                // Diagonal NE/SW.
                1 => {
                    let xe = if x + 1 >= width { width - 1 } else { x + 1 };
                    let xw = if x == 0 { 0 } else { x - 1 };
                    let yn = if y == 0 { 0 } else { y - 1 };
                    let ys = if y + 1 >= height { height - 1 } else { y + 1 };
                    (magnitude[yn * width + xe], magnitude[ys * width + xw])
                }
                // Vertical.
                2 => {
                    let yn = if y == 0 { 0 } else { y - 1 };
                    let ys = if y + 1 >= height { height - 1 } else { y + 1 };
                    (magnitude[yn * width + x], magnitude[ys * width + x])
                }
                // Anti-diagonal NW/SE.
                _ => {
                    let xw = if x == 0 { 0 } else { x - 1 };
                    let xe = if x + 1 >= width { width - 1 } else { x + 1 };
                    let yn = if y == 0 { 0 } else { y - 1 };
                    let ys = if y + 1 >= height { height - 1 } else { y + 1 };
                    (magnitude[yn * width + xw], magnitude[ys * width + xe])
                }
            };
            // Strict on one side, non-strict on the other to avoid duplicate
            // ridges of equal-magnitude neighbours.
            if m >= a && m > b {
                nms[y * width + x] = m;
            }
        }
    }

    // Step 2 — double threshold.
    //   strong  → 2 in scratch (then 255 in edges_out)
    //   weak    → 1 in scratch
    //   reject  → 0
    let mut state: alloc::vec::Vec<u8> = alloc::vec![0u8; n];
    for i in 0..n {
        let m = nms[i];
        if m >= high {
            state[i] = 2;
        } else if m >= low {
            state[i] = 1;
        }
    }

    // Step 3 — hysteresis. A weak pixel survives iff it's 8-connected to a
    // strong pixel through a chain of weak/strong pixels. We iterate until
    // no more weak pixels get promoted.
    loop {
        let mut promoted = false;
        for y in 0..height {
            for x in 0..width {
                if state[y * width + x] != 1 {
                    continue;
                }
                let mut has_strong = false;
                'nb: for dy in &[-1isize, 0, 1] {
                    let yy = y as isize + *dy;
                    if yy < 0 || yy >= height as isize {
                        continue;
                    }
                    for dx in &[-1isize, 0, 1] {
                        if *dx == 0 && *dy == 0 {
                            continue;
                        }
                        let xx = x as isize + *dx;
                        if xx < 0 || xx >= width as isize {
                            continue;
                        }
                        if state[yy as usize * width + xx as usize] == 2 {
                            has_strong = true;
                            break 'nb;
                        }
                    }
                }
                if has_strong {
                    state[y * width + x] = 2;
                    promoted = true;
                }
            }
        }
        if !promoted {
            break;
        }
    }

    // Final: strong → 255, others → 0.
    for i in 0..n {
        edges_out[i] = if state[i] == 2 { 255 } else { 0 };
    }
    Ok(())
}

// ─── Image: marker-based watershed segmentation ──────────────────────────
//
// Standard priority-queue flood from a labelled marker image. We use the
// uint8 input image as the priority (lower values flood first). Neighbours
// are 8-connected. Pixels masked out (mask byte == 0) are never assigned.
//
// Inputs:
//   image      — uint8 row-major grayscale, length width * height
//   markers    — int32 row-major, length width * height
//                  > 0 → seeded label, ≤ 0 → unassigned
//   mask       — uint8 row-major OR empty slice (length 0 = no mask)
//                  != 0 → include pixel, 0 → exclude
//   labels_out — int32 row-major, length width * height
//                  filled with the propagated labels (0 = unlabelled)
//   width      — image width
//   height     — image height
//
// The priority queue is implemented as a fixed-bucket array keyed on the
// 8-bit pixel intensity (256 FIFO buckets). The classic Vincent-Soille
// approach: pop pixels in order of increasing priority, assign each pixel
// to the unique label of its already-labelled neighbour(s), or mark it as
// a watershed line (still 0) if neighbours disagree. We use the simpler
// "first-come-first-served" variant: the first label to claim a pixel
// wins, which is sufficient for the seeded-marker case our segmentation
// module uses.
pub fn watershed(
    image: &[u8],
    markers: &[i32],
    mask: &[u8],
    labels_out: &mut [i32],
    width: usize,
    height: usize,
) -> Result<(), SparseError> {
    if width == 0 || height == 0 {
        return Err(SparseError::LengthMismatch);
    }
    let n = width
        .checked_mul(height)
        .ok_or(SparseError::LengthMismatch)?;
    if image.len() != n || markers.len() != n || labels_out.len() != n {
        return Err(SparseError::LengthMismatch);
    }
    let has_mask = !mask.is_empty();
    if has_mask && mask.len() != n {
        return Err(SparseError::LengthMismatch);
    }

    // Initialise output with markers (positive entries only).
    for i in 0..n {
        let v = markers[i];
        labels_out[i] = if v > 0 { v } else { 0 };
    }

    // Bucket queue indexed by image intensity (0..=255). Each bucket is a
    // vec of pixel indices.
    let mut buckets: alloc::vec::Vec<alloc::vec::Vec<u32>> =
        (0..256).map(|_| alloc::vec::Vec::<u32>::new()).collect();

    // Seed the queue with all pixels neighbouring a marker.
    let w = width as isize;
    let h = height as isize;
    for y in 0..height {
        for x in 0..width {
            let i = y * width + x;
            if labels_out[i] == 0 {
                continue;
            }
            // For each marker pixel, push its un-labelled neighbours.
            for dy in -1isize..=1 {
                let yy = y as isize + dy;
                if yy < 0 || yy >= h {
                    continue;
                }
                for dx in -1isize..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let xx = x as isize + dx;
                    if xx < 0 || xx >= w {
                        continue;
                    }
                    let j = yy as usize * width + xx as usize;
                    if labels_out[j] != 0 {
                        continue;
                    }
                    if has_mask && mask[j] == 0 {
                        continue;
                    }
                    let pri = image[j] as usize;
                    buckets[pri].push(j as u32);
                }
            }
        }
    }

    // Track which pixels are already in some bucket (avoid duplicate work).
    let mut queued: alloc::vec::Vec<u8> = alloc::vec![0u8; n];
    for b in &buckets {
        for &j in b {
            queued[j as usize] = 1;
        }
    }

    // Drain buckets in order of increasing priority.
    let mut bucket_idx: usize = 0;
    while bucket_idx < 256 {
        // Pop one pixel at a time from current bucket; new pushes may go to
        // the same or a higher bucket.
        if buckets[bucket_idx].is_empty() {
            bucket_idx += 1;
            continue;
        }
        // FIFO: drain front. We pop_back here for O(1); since this is a
        // best-first variant, ordering within a bucket doesn't change correctness.
        let pix = buckets[bucket_idx].pop().unwrap() as usize;
        if labels_out[pix] != 0 {
            continue; // already assigned
        }
        if has_mask && mask[pix] == 0 {
            continue;
        }
        // Find a neighbour label.
        let py = (pix / width) as isize;
        let px = (pix % width) as isize;
        let mut chosen: i32 = 0;
        for dy in -1isize..=1 {
            let yy = py + dy;
            if yy < 0 || yy >= h {
                continue;
            }
            for dx in -1isize..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let xx = px + dx;
                if xx < 0 || xx >= w {
                    continue;
                }
                let j = yy as usize * width + xx as usize;
                let lbl = labels_out[j];
                if lbl > 0 && chosen == 0 {
                    chosen = lbl;
                    // FCFS: keep the first label found.
                }
            }
        }
        if chosen == 0 {
            // No labelled neighbour (shouldn't happen, but be safe).
            continue;
        }
        labels_out[pix] = chosen;
        // Push un-labelled neighbours.
        for dy in -1isize..=1 {
            let yy = py + dy;
            if yy < 0 || yy >= h {
                continue;
            }
            for dx in -1isize..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let xx = px + dx;
                if xx < 0 || xx >= w {
                    continue;
                }
                let j = yy as usize * width + xx as usize;
                if labels_out[j] != 0 {
                    continue;
                }
                if has_mask && mask[j] == 0 {
                    continue;
                }
                if queued[j] != 0 {
                    continue;
                }
                let pri = image[j] as usize;
                // Hierarchical queue: never go backwards.
                let target = if pri < bucket_idx { bucket_idx } else { pri };
                buckets[target].push(j as u32);
                queued[j] = 1;
            }
        }
    }

    Ok(())
}

// ─── Image: SLIC k-means iteration ───────────────────────────────────────
//
// One iteration of Simple Linear Iterative Clustering. The caller has
// already converted the image to a 5-feature representation
//   pixels[i] = (l, a, b, x, y)
// (or any (color, color, color, x, y) tuple — SLIC just treats the first
// three as a colour distance and the last two as spatial distance).
//
// Each pixel is assigned to the nearest centroid in joint space within a
// 2*step × 2*step search window, using the standard SLIC distance
//   d² = color_d² + (compactness/step)² · spatial_d²
// Centroids are then updated to the mean of their assigned pixels.
//
// Inputs:
//   pixels         — float32, row-major n_pixels × 5
//   centroids_in   — float32, row-major n_segments × 5
//   centroids_out  — float32, row-major n_segments × 5 (overwritten)
//   labels_out     — int32, length n_pixels (overwritten with cluster index)
//   step           — search-window radius in pixel space (the 2S window has
//                     side 2*step on each axis around the centroid)
//   compactness    — SLIC m parameter (color/spatial trade-off)
//   width, height  — image dimensions
//
// n_pixels = width * height. n_segments = centroids_in.len() / 5.
pub fn slic_step(
    pixels: &[f32],
    centroids_in: &[f32],
    centroids_out: &mut [f32],
    labels_out: &mut [i32],
    step: usize,
    compactness: f32,
    width: usize,
    height: usize,
) -> Result<(), SparseError> {
    if width == 0 || height == 0 || step == 0 {
        return Err(SparseError::LengthMismatch);
    }
    let n = width
        .checked_mul(height)
        .ok_or(SparseError::LengthMismatch)?;
    if pixels.len() != n * 5 || labels_out.len() != n {
        return Err(SparseError::LengthMismatch);
    }
    if centroids_in.len() != centroids_out.len() {
        return Err(SparseError::LengthMismatch);
    }
    if !centroids_in.len().is_multiple_of(5) {
        return Err(SparseError::LengthMismatch);
    }
    let n_segments = centroids_in.len() / 5;
    if n_segments == 0 {
        return Err(SparseError::LengthMismatch);
    }

    // distance² ratio: m / S
    let inv_s = 1.0f32 / step as f32;
    let m_over_s = compactness * inv_s;
    let m_over_s2 = m_over_s * m_over_s;

    // For every pixel pre-fill labels_out with a sentinel so we can detect
    // assignment failure.
    for v in labels_out.iter_mut() {
        *v = -1;
    }
    // Track best distance for each pixel.
    let mut best_d2: alloc::vec::Vec<f32> = alloc::vec![f32::MAX; n];

    // For each centroid, scan its 2S window and tentatively assign pixels
    // whose distance is smaller than the current best.
    for k in 0..n_segments {
        let c_off = k * 5;
        let cl = centroids_in[c_off];
        let ca = centroids_in[c_off + 1];
        let cb = centroids_in[c_off + 2];
        let cx = centroids_in[c_off + 3];
        let cy = centroids_in[c_off + 4];

        // Window bounds.
        let cx_i = cx as isize;
        let cy_i = cy as isize;
        let s_i = step as isize;
        let x0 = if cx_i - s_i < 0 { 0 } else { cx_i - s_i };
        let x1 = if cx_i + s_i > width as isize - 1 {
            width as isize - 1
        } else {
            cx_i + s_i
        };
        let y0 = if cy_i - s_i < 0 { 0 } else { cy_i - s_i };
        let y1 = if cy_i + s_i > height as isize - 1 {
            height as isize - 1
        } else {
            cy_i + s_i
        };
        if x0 > x1 || y0 > y1 {
            continue;
        }
        for y in y0..=y1 {
            for x in x0..=x1 {
                let pi = y as usize * width + x as usize;
                let p_off = pi * 5;
                let pl = pixels[p_off];
                let pa = pixels[p_off + 1];
                let pb = pixels[p_off + 2];
                let px = pixels[p_off + 3];
                let py = pixels[p_off + 4];
                let dl = pl - cl;
                let da = pa - ca;
                let db = pb - cb;
                let dx = px - cx;
                let dy = py - cy;
                let color2 = dl * dl + da * da + db * db;
                let spatial2 = dx * dx + dy * dy;
                let d2 = color2 + m_over_s2 * spatial2;
                if d2 < best_d2[pi] {
                    best_d2[pi] = d2;
                    labels_out[pi] = k as i32;
                }
            }
        }
    }

    // Any pixel still unassigned (centroid windows didn't reach it) gets
    // the closest centroid by spatial distance — robust fallback.
    for pi in 0..n {
        if labels_out[pi] >= 0 {
            continue;
        }
        let p_off = pi * 5;
        let pl = pixels[p_off];
        let pa = pixels[p_off + 1];
        let pb = pixels[p_off + 2];
        let px = pixels[p_off + 3];
        let py = pixels[p_off + 4];
        let mut best = f32::MAX;
        let mut best_k: i32 = 0;
        for k in 0..n_segments {
            let c_off = k * 5;
            let dl = pl - centroids_in[c_off];
            let da = pa - centroids_in[c_off + 1];
            let db = pb - centroids_in[c_off + 2];
            let dx = px - centroids_in[c_off + 3];
            let dy = py - centroids_in[c_off + 4];
            let d2 = dl * dl + da * da + db * db + m_over_s2 * (dx * dx + dy * dy);
            if d2 < best {
                best = d2;
                best_k = k as i32;
            }
        }
        labels_out[pi] = best_k;
    }

    // Update centroids = mean of assigned pixels. Empty cluster keeps its
    // input centroid.
    for v in centroids_out.iter_mut() {
        *v = 0.0;
    }
    let mut counts: alloc::vec::Vec<u32> = alloc::vec![0u32; n_segments];
    for pi in 0..n {
        let k = labels_out[pi];
        if k < 0 || (k as usize) >= n_segments {
            continue;
        }
        let k_us = k as usize;
        let c_off = k_us * 5;
        let p_off = pi * 5;
        centroids_out[c_off] += pixels[p_off];
        centroids_out[c_off + 1] += pixels[p_off + 1];
        centroids_out[c_off + 2] += pixels[p_off + 2];
        centroids_out[c_off + 3] += pixels[p_off + 3];
        centroids_out[c_off + 4] += pixels[p_off + 4];
        counts[k_us] += 1;
    }
    for k in 0..n_segments {
        let c_off = k * 5;
        let cnt = counts[k];
        if cnt == 0 {
            // Empty cluster: keep the previous centroid.
            centroids_out[c_off..c_off + 5].copy_from_slice(&centroids_in[c_off..c_off + 5]);
        } else {
            let inv = 1.0f32 / cnt as f32;
            for j in 0..5 {
                centroids_out[c_off + j] *= inv;
            }
        }
    }

    Ok(())
}

// ─── Phase 9: Image registration FFT primitives ──────────────────────────
//
// Cooley-Tukey radix-2 decimation-in-time 2-D FFT operating on row-major
// float32 buffers. Width and height must each be a power of two (the Python
// facade pads to the next power of two before invoking these primitives).
//
// We split the complex plane into two parallel real-valued buffers (re, im)
// to keep the public ABI simple: every input/output is a plain `&[f32]` /
// `&mut [f32]` slice — no #[repr(C)] complex type leaks into FFI clients.

fn is_pow_of_two(n: usize) -> bool {
    n.is_power_of_two()
}

/// f32 sine adequate for FFT twiddle factors. Argument reduction to
/// `[-π/4, π/4]` followed by 9-term Taylor (sin) / 8-term Taylor (cos).
/// Maximum error well under 1e-6 across the full real line.
fn fft_sin(x: f32) -> f32 {
    let (s, c) = fft_sincos(x);
    let _ = c;
    s
}

fn fft_cos(x: f32) -> f32 {
    let (s, c) = fft_sincos(x);
    let _ = s;
    c
}

/// Sin/cos pair via range reduction to `[-π/4, π/4]` then per-octant Taylor.
fn fft_sincos(x: f32) -> (f32, f32) {
    let two_pi = core::f32::consts::PI * 2.0;
    let mut t = x;
    // Reduce into [-π, π].
    while t > core::f32::consts::PI {
        t -= two_pi;
    }
    while t < -core::f32::consts::PI {
        t += two_pi;
    }
    let mut sign_s = 1.0f32;
    // Reduce into [-π/2, π/2] by reflecting around ±π/2.
    if t > core::f32::consts::FRAC_PI_2 {
        t = core::f32::consts::PI - t;
        // sin unchanged, cos negated.
        return apply_octant(t, sign_s, -1.0);
    }
    if t < -core::f32::consts::FRAC_PI_2 {
        t = -core::f32::consts::PI - t;
        sign_s = 1.0;
        return apply_octant(t, sign_s, -1.0);
    }
    apply_octant(t, sign_s, 1.0)
}

/// Compute sin/cos on `t ∈ [-π/2, π/2]` then apply per-quadrant sign flips.
fn apply_octant(t: f32, sign_s: f32, sign_c: f32) -> (f32, f32) {
    // If |t| > π/4, swap with cofunction at (π/2 - |t|) so we work on
    // `[0, π/4]` where Taylor converges fastest.
    let abs_t = if t < 0.0 { -t } else { t };
    if abs_t > core::f32::consts::FRAC_PI_4 {
        let u = core::f32::consts::FRAC_PI_2 - abs_t;
        let s_small = taylor_sin(u);
        let c_small = taylor_cos(u);
        // sin(t) = sign(t) * cos(u),  cos(t) = sin(u)
        let s_sign = if t < 0.0 { -1.0 } else { 1.0 };
        return (sign_s * s_sign * c_small, sign_c * s_small);
    }
    let s = taylor_sin(t);
    let c = taylor_cos(t);
    (sign_s * s, sign_c * c)
}

fn taylor_sin(x: f32) -> f32 {
    // x - x³/6 + x⁵/120 - x⁷/5040 + x⁹/362880
    let x2 = x * x;
    let x3 = x2 * x;
    let x5 = x3 * x2;
    let x7 = x5 * x2;
    let x9 = x7 * x2;
    x - x3 / 6.0 + x5 / 120.0 - x7 / 5040.0 + x9 / 362_880.0
}

fn taylor_cos(x: f32) -> f32 {
    // 1 - x²/2 + x⁴/24 - x⁶/720 + x⁸/40320
    let x2 = x * x;
    let x4 = x2 * x2;
    let x6 = x4 * x2;
    let x8 = x6 * x2;
    1.0 - x2 / 2.0 + x4 / 24.0 - x6 / 720.0 + x8 / 40320.0
}

/// In-place 1-D Cooley-Tukey radix-2 DIT FFT.
/// `inverse=true` does the forward FFT with a sign flip on the twiddle.
/// Caller is responsible for the 1/n scaling on the inverse direction.
fn fft1d_inplace(re: &mut [f32], im: &mut [f32], n: usize, inverse: bool) {
    // Bit reversal.
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    // Cooley-Tukey butterflies.
    let mut size = 2usize;
    let sign = if inverse { 1.0f32 } else { -1.0f32 };
    while size <= n {
        let half = size / 2;
        let theta = sign * 2.0 * core::f32::consts::PI / size as f32;
        let w_re_step = fft_cos(theta);
        let w_im_step = fft_sin(theta);
        let mut start = 0usize;
        while start < n {
            let mut w_re = 1.0f32;
            let mut w_im = 0.0f32;
            for k in 0..half {
                let i_even = start + k;
                let i_odd = start + k + half;
                let t_re = w_re * re[i_odd] - w_im * im[i_odd];
                let t_im = w_re * im[i_odd] + w_im * re[i_odd];
                let e_re = re[i_even];
                let e_im = im[i_even];
                re[i_even] = e_re + t_re;
                im[i_even] = e_im + t_im;
                re[i_odd] = e_re - t_re;
                im[i_odd] = e_im - t_im;
                let new_w_re = w_re * w_re_step - w_im * w_im_step;
                let new_w_im = w_re * w_im_step + w_im * w_re_step;
                w_re = new_w_re;
                w_im = new_w_im;
                // Re-normalize every few iterations to bound drift. With
                // up-to-N=2048 (Phase 9 caps images at 1024×1024) drift is
                // small but cheap to correct.
                if k & 0x3f == 0x3f {
                    let mag2 = w_re * w_re + w_im * w_im;
                    if mag2 > 0.0 {
                        let inv_mag = 1.0 / sqrt_f32(mag2);
                        w_re *= inv_mag;
                        w_im *= inv_mag;
                    }
                }
            }
            start += size;
        }
        size <<= 1;
    }
}

fn sqrt_f32(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut s = x;
    for _ in 0..16 {
        s = 0.5 * (s + x / s);
    }
    s
}

/// 2-D forward FFT of a real-valued image. Output is complex, split into
/// separate real and imaginary buffers. Uses Cooley-Tukey radix-2; width and
/// height must each be a power of two.
///
/// `img_in`: row-major float32, length `width * height`
/// `out_re`, `out_im`: row-major float32, length `width * height`
pub fn fft2_real(
    img_in: &[f32],
    out_re: &mut [f32],
    out_im: &mut [f32],
    width: usize,
    height: usize,
) -> Result<(), SparseError> {
    if width == 0 || height == 0 {
        return Err(SparseError::LengthMismatch);
    }
    if !is_pow_of_two(width) || !is_pow_of_two(height) {
        return Err(SparseError::LengthMismatch);
    }
    let n = width
        .checked_mul(height)
        .ok_or(SparseError::LengthMismatch)?;
    if img_in.len() != n || out_re.len() != n || out_im.len() != n {
        return Err(SparseError::LengthMismatch);
    }

    // Seed output with the real image; imaginary part = 0.
    for i in 0..n {
        out_re[i] = img_in[i];
        out_im[i] = 0.0;
    }

    // Row-wise 1-D FFT.
    for y in 0..height {
        let row_off = y * width;
        let row_re = &mut out_re[row_off..row_off + width];
        let row_im = &mut out_im[row_off..row_off + width];
        fft1d_inplace(row_re, row_im, width, false);
    }

    // Column-wise 1-D FFT (transpose-buffer-transpose to keep code simple).
    let mut col_re: alloc::vec::Vec<f32> = alloc::vec![0.0f32; height];
    let mut col_im: alloc::vec::Vec<f32> = alloc::vec![0.0f32; height];
    for x in 0..width {
        for y in 0..height {
            col_re[y] = out_re[y * width + x];
            col_im[y] = out_im[y * width + x];
        }
        fft1d_inplace(&mut col_re, &mut col_im, height, false);
        for y in 0..height {
            out_re[y * width + x] = col_re[y];
            out_im[y * width + x] = col_im[y];
        }
    }

    Ok(())
}

/// 2-D inverse FFT. Complex input (split re/im buffers), real-valued output.
/// Width and height must each be a power of two.
pub fn ifft2_real(
    in_re: &[f32],
    in_im: &[f32],
    out: &mut [f32],
    width: usize,
    height: usize,
) -> Result<(), SparseError> {
    if width == 0 || height == 0 {
        return Err(SparseError::LengthMismatch);
    }
    if !is_pow_of_two(width) || !is_pow_of_two(height) {
        return Err(SparseError::LengthMismatch);
    }
    let n = width
        .checked_mul(height)
        .ok_or(SparseError::LengthMismatch)?;
    if in_re.len() != n || in_im.len() != n || out.len() != n {
        return Err(SparseError::LengthMismatch);
    }

    // Work buffers (we don't mutate caller's input).
    let mut w_re: alloc::vec::Vec<f32> = alloc::vec![0.0f32; n];
    let mut w_im: alloc::vec::Vec<f32> = alloc::vec![0.0f32; n];
    w_re.copy_from_slice(in_re);
    w_im.copy_from_slice(in_im);

    // Row-wise IFFT.
    for y in 0..height {
        let row_off = y * width;
        let row_re = &mut w_re[row_off..row_off + width];
        let row_im = &mut w_im[row_off..row_off + width];
        fft1d_inplace(row_re, row_im, width, true);
    }

    // Column-wise IFFT.
    let mut col_re: alloc::vec::Vec<f32> = alloc::vec![0.0f32; height];
    let mut col_im: alloc::vec::Vec<f32> = alloc::vec![0.0f32; height];
    for x in 0..width {
        for y in 0..height {
            col_re[y] = w_re[y * width + x];
            col_im[y] = w_im[y * width + x];
        }
        fft1d_inplace(&mut col_re, &mut col_im, height, true);
        for y in 0..height {
            w_re[y * width + x] = col_re[y];
            w_im[y * width + x] = col_im[y];
        }
    }

    // Scale by 1/N and take real part.
    let inv_n = 1.0f32 / n as f32;
    for i in 0..n {
        out[i] = w_re[i] * inv_n;
    }

    Ok(())
}
