//! Feasible principal pivots for coupled unilateral contact constraints.
use crate::numerics::{
    CertifiedDot, Extended, SplitExtended, add as wide_add, div_to_double, load, mul,
    multiply_to_double, store_double, sub as wide_sub,
};

mod incremental;
pub(super) use incremental::Scratch as IncrementalPressureScratch;

// The warm pressure matrix keeps its constructor's f64 threshold
// (0x100362f0 and 0x10034104–0x1003410a).
const MATRIX_EPS: f64 = 1e-9;

/// Contiguous row-major square scratch matrix (zero nested row allocations),
/// with optional CSR nonzero column indices built once per solve.
#[derive(Default, Debug)]
pub(super) struct FlatMatrix {
    data: Vec<f64>,
    stride: usize,
    row_nz_offsets: Vec<usize>,
    row_nz_cols: Vec<usize>,
    has_sparsity: bool,
}

impl FlatMatrix {
    pub(super) fn resize_zero(&mut self, n: usize) {
        self.stride = n;
        self.data.clear();
        self.data.resize(n * n, 0.0);
        self.has_sparsity = false;
    }

    #[inline(never)]
    pub(super) fn normalize_and_index(&mut self, scale: SplitExtended) {
        let n = self.stride;
        let total = n * n;
        if n < 24 {
            for v in &mut self.data[..total] {
                if *v != 0. {
                    *v = scale.mul_to_double(*v);
                }
            }
            self.has_sparsity = false;
            return;
        }
        let mut nnz = 0usize;
        for v in &mut self.data[..total] {
            if *v != 0. {
                let scaled = scale.mul_to_double(*v);
                *v = scaled;
                nnz += usize::from(scaled != 0.);
            }
        }
        // Only build CSR indices for larger, genuinely sparse matrices (< 50% nonzero).
        // Dense small contact islands (~97% nonzero) run faster with contiguous slices.
        if nnz * 2 < total {
            self.row_nz_offsets.clear();
            self.row_nz_cols.clear();
            self.row_nz_offsets.reserve(n + 1);
            self.row_nz_cols.reserve(nnz);
            self.row_nz_offsets.push(0);
            for r in 0..n {
                let row = &self.data[r * n..(r + 1) * n];
                for (c, &v) in row.iter().enumerate() {
                    if v != 0. {
                        self.row_nz_cols.push(c);
                    }
                }
                self.row_nz_offsets.push(self.row_nz_cols.len());
            }
            self.has_sparsity = true;
        } else {
            self.has_sparsity = false;
        }
    }

    #[cfg(test)]
    pub(super) fn build_sparsity(&mut self) {
        let n = self.stride;
        if n < 8 {
            self.has_sparsity = false;
            return;
        }
        self.row_nz_offsets.clear();
        self.row_nz_cols.clear();
        self.row_nz_offsets.reserve(n + 1);
        self.row_nz_offsets.push(0);
        for r in 0..n {
            let row = &self.data[r * n..(r + 1) * n];
            for (c, &v) in row.iter().enumerate() {
                if v != 0.0 {
                    self.row_nz_cols.push(c);
                }
            }
            self.row_nz_offsets.push(self.row_nz_cols.len());
        }
        self.has_sparsity = true;
    }

    #[inline]
    pub(super) fn nonzero_cols(&self, row: usize) -> Option<&[usize]> {
        if !self.has_sparsity {
            return None;
        }
        let start = self.row_nz_offsets[row];
        let end = self.row_nz_offsets[row + 1];
        Some(&self.row_nz_cols[start..end])
    }

    #[cfg(test)]
    pub(super) fn from_rows(rows: &[Vec<f64>]) -> Self {
        let n = rows.len();
        let mut data = Vec::with_capacity(n * n);
        for row in rows {
            data.extend_from_slice(&row[..n]);
        }
        let mut m = Self {
            data,
            stride: n,
            row_nz_offsets: Vec::new(),
            row_nz_cols: Vec::new(),
            has_sparsity: false,
        };
        m.build_sparsity();
        m
    }

    #[inline]
    pub(super) fn rows(&self) -> std::slice::ChunksExact<'_, f64> {
        self.data.chunks_exact(self.stride.max(1))
    }
}

impl std::ops::Index<usize> for FlatMatrix {
    type Output = [f64];

    #[inline]
    fn index(&self, row: usize) -> &[f64] {
        let start = row * self.stride;
        &self.data[start..start + self.stride]
    }
}

impl std::ops::IndexMut<usize> for FlatMatrix {
    #[inline]
    fn index_mut(&mut self, row: usize) -> &mut [f64] {
        let start = row * self.stride;
        &mut self.data[start..start + self.stride]
    }
}

pub(super) fn incremental_pressures<'a>(
    a: &FlatMatrix,
    b: &[f64],
    active: &[usize],
    scratch: &'a mut IncrementalPressureScratch,
) -> Option<&'a [f64]> {
    // solve_linear_equation_and_push (ivp_friction_gaps.cxx) accepts the
    // unilateral solver's IVP_OK at 0x10036454 and factors the result.
    // A completed basis can retain residuals from earlier pivots.
    incremental::solve(a, b, active, scratch)
}

pub(super) fn solve_joint_equalities(matrix: &mut [[f64; 6]], desired: &mut [f64]) -> bool {
    // The joint constraint solver writes a widened f32 after construction
    // (0x10029afd and 0x10029b0d).
    eliminate_in_place(matrix, desired, f64::from(1e-9_f32)).is_some()
}

const NEG_ZERO_BITS: u64 = (-0.0_f64).to_bits();

#[inline(always)]
pub(super) fn is_clean_f64(v: f64) -> bool {
    v.is_finite() && v.to_bits() != NEG_ZERO_BITS
}

#[derive(Default)]
pub(super) struct ElimScratch {
    matrix: Vec<f64>,
    rhs: Vec<f64>,
}

#[derive(Default)]
pub(super) struct WarmPressureScratch {
    elim: ElimScratch,
    result: Vec<f64>,
    is_active: Vec<bool>,
    // Reusable scratch for pure-f64 LU fast rejection.
    lu: Vec<f64>,
    x_fast: Vec<f64>,
    err_buf: Vec<f64>,
    perm: Vec<usize>,
    full_err: Vec<f64>,
}

/// Fast pure-f64 LU with partial pivoting + rigorous O(m^2) componentwise
/// forward error bound. Returns `true` ONLY when `warm_pressures` is
/// mathematically guaranteed to return `None` under exact PC64 elimination.
#[inline(never)]
fn try_fast_reject_warm(
    a: &FlatMatrix,
    b: &[f64],
    active: &[usize],
    inverse_mass: &impl Fn(usize) -> f32,
    impulse_scale: f64,
    gravity: f32,
    scratch: &mut WarmPressureScratch,
) -> bool {
    let m = active.len();
    if m < 2 || !impulse_scale.is_finite() || impulse_scale < 0. || !gravity.is_finite() {
        return false;
    }
    let lu = &mut scratch.lu;
    let x_fast = &mut scratch.x_fast;
    let err_buf = &mut scratch.err_buf;
    let perm = &mut scratch.perm;
    lu.clear();
    lu.reserve(m * m);
    x_fast.clear();
    perm.clear();
    for (k, &row_idx) in active.iter().enumerate() {
        let bv = b[row_idx];
        if !bv.is_finite() {
            return false;
        }
        x_fast.push(bv);
        perm.push(k);
        let src = &a[row_idx];
        for &col_idx in active {
            let v = src[col_idx];
            if !v.is_finite() {
                return false;
            }
            lu.push(v);
        }
    }
    // Pure f64 Gaussian elimination with partial pivoting (storing L multipliers in lower triangle).
    let mut max_u = 0.0_f64;
    for p in 0..m {
        let mut best = p;
        let mut best_abs = lu[p * m + p].abs();
        for i in (p + 1..m).rev() {
            let v = lu[i * m + p].abs();
            if v > best_abs {
                best_abs = v;
                best = i;
            }
        }
        if best != p {
            let (lo, hi) = lu.split_at_mut(best * m);
            lo[p * m..(p + 1) * m].swap_with_slice(&mut hi[..m]);
            x_fast.swap(p, best);
            perm.swap(p, best);
        }
        let diag = lu[p * m + p];
        // Stay well away from MATRIX_EPS (1e-9) so PC64 cannot treat the pivot as singular.
        if !(diag.abs() > 1e-6) || !diag.is_finite() {
            return false;
        }
        if diag.abs() > max_u {
            max_u = diag.abs();
        }
        let inv = 1.0 / diag;
        let (processed, remaining) = lu.split_at_mut((p + 1) * m);
        let pivot_row = &processed[p * m + p + 1..(p + 1) * m];
        let xp = x_fast[p];
        for (row, x_i) in remaining.chunks_exact_mut(m).zip(&mut x_fast[p + 1..]) {
            let entry = row[p];
            if entry.abs() <= MATRIX_EPS {
                row[p] = 0.;
                continue;
            }
            let mult = entry * inv;
            row[p] = mult;
            for (&src, dst) in pivot_row.iter().zip(&mut row[p + 1..m]) {
                let v = *dst - mult * src;
                max_u = max_u.max(v.abs());
                *dst = v;
            }
            *x_i -= mult * xp;
        }
    }
    // Back-substitution U x = y
    let mut x_l1 = 0.0_f64;
    for i in (0..m).rev() {
        let row = &lu[i * m..(i + 1) * m];
        let mut s = x_fast[i];
        for j in i + 1..m {
            s -= row[j] * x_fast[j];
        }
        let xi = s / row[i];
        if !xi.is_finite() {
            return false;
        }
        x_fast[i] = xi;
        x_l1 += xi.abs();
    }
    if !max_u.is_finite() || !x_l1.is_finite() {
        return false;
    }

    // Quick uncertified pre-screen BEFORE paying for O(m^2) residual & error bounds:
    // On passing calls (~36% of calls), neither active nor inactive constraints fail
    // in plain f64, so we can bail out immediately without computing error bounds.
    let min_val = f64::from(0.01_f32) * f64::from(gravity);
    let mut cand_active = None;
    for (k, &idx) in active.iter().enumerate() {
        let im = f64::from(inverse_mass(idx));
        if !im.is_finite() || im < 0. {
            return false;
        }
        if im * impulse_scale * x_fast[k] < min_val {
            cand_active = Some(k);
            break;
        }
    }
    let n = b.len();
    let tol_factor = f64::from(1e-5_f32);
    let mut cand_inactive = None;
    if cand_active.is_none() && m < n {
        let is_active = &mut scratch.is_active;
        is_active.resize(n, false);
        is_active.fill(false);
        for &idx in active {
            is_active[idx] = true;
        }
        for (index, row) in a.rows().enumerate().take(n) {
            if is_active[index] {
                continue;
            }
            let bi = b[index];
            if !bi.is_finite() {
                return false;
            }
            let mut resp = 0.0_f64;
            for (k, &col) in active.iter().enumerate() {
                resp += row[col] * x_fast[k];
            }
            let tol = bi.abs() * tol_factor;
            if resp + tol < bi {
                cand_inactive = Some(index);
                break;
            }
        }
        if cand_inactive.is_none() {
            return false;
        }
    } else if cand_active.is_none() {
        return false;
    }

    // Rigorous O(m^2) componentwise bound on |x_fast - x_pc64|:
    // Compute residual r = b - A x_fast and bound backward error of both f64 and PC64 solves
    // (including any entries <= MATRIX_EPS that PC64 elimination may skip).
    let backward_scale = 32. * (m as f64) * f64::EPSILON;
    let growth_term = (max_u * backward_scale + 2.0 * MATRIX_EPS) * x_l1;
    err_buf.clear();
    err_buf.resize(m, 0.);
    for i in 0..m {
        let row_idx = active[i];
        let src = &a[row_idx];
        let mut ax = 0.0_f64;
        let mut abs_ax = 0.0_f64;
        for (j, &col_idx) in active.iter().enumerate() {
            let prod = src[col_idx] * x_fast[j];
            ax += prod;
            abs_ax += prod.abs();
        }
        let res = (b[row_idx] - ax).abs();
        let db = res + (b[row_idx].abs() + abs_ax) * backward_scale + growth_term + 1e-100;
        if !db.is_finite() {
            return false;
        }
        err_buf[i] = db;
    }
    // Forward bound: (I - |L_strict|) y_err = P delta_b -> y_err[i] = delta_b[perm[i]] + sum_{k<i} |L[i,k]| y_err[k]
    let full_err = &mut scratch.full_err;
    full_err.resize(m, 0.);
    for i in 0..m {
        let mut s = err_buf[perm[i]];
        let row = &lu[i * m..i * m + i];
        for k in 0..i {
            s += row[k].abs() * full_err[k];
        }
        full_err[i] = s;
    }
    // Backward bound: |U| x_err = y_err (2x safety factor for bound rounding itself)
    for i in (0..m).rev() {
        let row = &lu[i * m..(i + 1) * m];
        let mut s = full_err[i];
        for k in i + 1..m {
            s += row[k].abs() * err_buf[k];
        }
        let bound = (s / row[i].abs()) * 2.0;
        if !bound.is_finite() {
            return false;
        }
        err_buf[i] = bound;
    }
    // Check 1: Active velocity_change < minimum?
    let min_lo = min_val - min_val.abs() * 1e-12 - 1e-15;
    if let Some(start_k) = cand_active {
        for (k, &idx) in active.iter().enumerate().skip(start_k) {
            let im = f64::from(inverse_mass(idx));
            if !im.is_finite() || im < 0. {
                return false;
            }
            let upper_imp = x_fast[k] + err_buf[k];
            let upper_dv = im * impulse_scale * upper_imp;
            let upper_dv_safe = upper_dv + upper_dv.abs() * 1e-12 + 1e-15;
            if upper_dv_safe < min_lo {
                return true;
            }
        }
    }
    // Check 2: Any inactive row provably violates response + tol >= b[index]?
    if m < n {
        let is_active = &mut scratch.is_active;
        if cand_active.is_some() {
            is_active.resize(n, false);
            is_active.fill(false);
            for &idx in active {
                is_active[idx] = true;
            }
        }
        let start_row = cand_inactive.unwrap_or(0);
        let dot_eps = f64::from(m as u32 + 4) * f64::EPSILON;
        for (index, row) in a.rows().enumerate().take(n).skip(start_row) {
            if is_active[index] {
                continue;
            }
            let bi = b[index];
            if !bi.is_finite() {
                return false;
            }
            let mut resp = 0.0_f64;
            let mut resp_err = 0.0_f64;
            for (k, &col) in active.iter().enumerate() {
                let coeff = row[col];
                let p = coeff * x_fast[k];
                resp += p;
                resp_err += coeff.abs() * err_buf[k] + p.abs() * dot_eps;
            }
            let tol = bi.abs() * tol_factor;
            let margin = (resp + tol) - bi;
            let total_err = resp_err + (resp.abs() + tol + bi.abs()) * (8. * f64::EPSILON) + 1e-15;
            if margin.is_finite() && total_err.is_finite() && margin + total_err < 0. {
                return true;
            }
        }
    }
    false
}

pub(super) fn warm_pressures<'a>(
    a: &FlatMatrix,
    b: &[f64],
    active: &[usize],
    inverse_mass: impl Fn(usize) -> f32,
    impulse_scale: f64,
    gravity: f32,
    scratch: &'a mut WarmPressureScratch,
) -> Option<&'a [f64]> {
    if try_fast_reject_warm(a, b, active, &inverse_mass, impulse_scale, gravity, scratch) {
        return None;
    }
    // The native solve uses the environment arena for the active matrix
    // and both vectors (0x10036316–0x10036399).
    let impulses = eliminate_active(a, b, active, MATRIX_EPS, &mut scratch.elim)?;
    let minimum_f64 = f64::from(0.01_f32) * f64::from(gravity);
    let min_err = minimum_f64.abs() * (8. * f64::EPSILON) + 1e-100;
    let mut minimum_wide = None;
    let n = b.len();
    let result = &mut scratch.result;
    result.resize(n, 0.);
    result.fill(0.);
    let is_active = &mut scratch.is_active;
    is_active.resize(n, false);
    is_active.fill(false);
    for (&index, &impulse) in active.iter().zip(impulses) {
        if !impulse.is_finite() {
            return None;
        }
        let im_f32 = inverse_mass(index);
        let dv = f64::from(im_f32) * impulse_scale * impulse;
        let dv_err = dv.abs() * (8. * f64::EPSILON) + min_err;
        if dv.is_finite() && dv_err.is_finite() {
            if dv + dv_err < minimum_f64 {
                return None;
            }
            if dv - dv_err >= minimum_f64 {
                result[index] = impulse;
                is_active[index] = true;
                continue;
            }
        }
        let minimum = *minimum_wide
            .get_or_insert_with(|| mul(load(f64::from(0.01_f32)), load(f64::from(gravity))));
        let inverse_mass = load(f64::from(im_f32));
        let velocity_change = mul(mul(inverse_mass, load(impulse_scale)), load(impulse));
        if velocity_change < minimum {
            return None;
        }
        result[index] = impulse;
        is_active[index] = true;
    }
    // The native warm solve tolerates an inactive row's residual in
    // proportion to its requested velocity (0x10033d80).
    let dot_eps = f64::from(n as u32 + 4) * f64::EPSILON;
    let tol_factor = f64::from(1e-5_f32);
    for (index, row) in a.rows().enumerate().take(n) {
        if is_active[index] {
            continue;
        }
        let bi = b[index];
        if bi.is_finite() {
            let mut sum = 0.0_f64;
            let mut abs_sum = 0.0_f64;
            for (&c, &imp) in row[..n].iter().zip(result[..n].iter()) {
                let p = c * imp;
                sum += p;
                abs_sum += p.abs();
            }
            let tol = bi.abs() * tol_factor;
            let margin = (sum + tol) - bi;
            let err = (abs_sum + tol + bi.abs()) * dot_eps + 1e-100;
            if margin.is_finite() && err.is_finite() {
                if margin > err {
                    continue;
                }
                if margin < -err {
                    return None;
                }
            }
        }
        let mut dot = CertifiedDot::new();
        if let Some(cols) = a.nonzero_cols(index) {
            for &col in cols {
                dot.push(row[col], result[col]);
            }
        } else {
            for (&coefficient, &impulse) in row.iter().zip(result.iter()) {
                dot.push(coefficient, impulse);
            }
        }
        dot.push(bi.abs(), tol_factor);
        dot.add_scalar(-bi);
        let failed = dot.finish_is_negative().unwrap_or_else(|| {
            let response = row
                .iter()
                .zip(result.iter())
                .fold(load(0.), |sum, (&coefficient, &impulse)| {
                    accumulate_product(sum, coefficient, impulse)
                });
            let tolerance = mul(load(bi.abs()), load(tol_factor));
            wide_add(response, tolerance) < load(bi)
        });
        if failed {
            return None;
        }
    }
    Some(result)
}

fn eliminate_active<'a>(
    a: &FlatMatrix,
    b: &[f64],
    active: &[usize],
    constraint_epsilon: f64,
    scratch: &'a mut ElimScratch,
) -> Option<&'a [f64]> {
    let n = active.len();
    let ElimScratch { matrix, rhs } = scratch;
    matrix.clear();
    matrix.reserve(n * n);
    rhs.clear();
    rhs.extend(active.iter().map(|&i| b[i]));
    for &i in active {
        let row = &a[i];
        matrix.extend(active.iter().map(|&j| row[j]));
    }
    eliminate_in_place_flat(matrix, n, rhs, constraint_epsilon)?;
    Some(rhs)
}

fn eliminate_in_place_flat(
    m: &mut [f64],
    n: usize,
    x: &mut [f64],
    constraint_epsilon: f64,
) -> Option<()> {
    for p in 0..n {
        let best = (p + 1..n).rev().fold(p, |best, i| {
            if m[i * n + p].abs() > m[best * n + p].abs() {
                i
            } else {
                best
            }
        });
        if best != p {
            let (lo, hi) = m.split_at_mut(best * n);
            lo[p * n..(p + 1) * n].swap_with_slice(&mut hi[..n]);
            x.swap(p, best);
        }
        let diagonal = m[p * n + p];
        if diagonal.abs() < constraint_epsilon {
            continue;
        }
        let inv = div_to_double(-1., diagonal);
        let (processed, remaining) = m.split_at_mut((p + 1) * n);
        let pivot = &processed[p * n + p + 1..(p + 1) * n];
        let desired_pivot = x[p];
        for (row, desired) in remaining.chunks_exact_mut(n).zip(&mut x[p + 1..]) {
            if row[p].abs() <= constraint_epsilon {
                continue;
            }
            let factor = multiply_to_double(row[p], inv);
            scaled_row_update::<false>(&mut row[p + 1..n], pivot, factor);
            *desired = scaled_entry::<false>(*desired, desired_pivot, factor);
        }
    }
    for i in (0..n).rev() {
        let row = &m[i * n..(i + 1) * n];
        let diag = row[i];
        if diag.abs() >= constraint_epsilon {
            let mut dot = CertifiedDot::with_initial(x[i]);
            for j in (i + 1..n).rev() {
                dot.push_sub(x[j], row[j]);
            }
            if let Some(val) = dot.finish_div_double(diag) {
                x[i] = val;
                continue;
            }
        }
        let mut rhs = load(x[i]);
        for j in (i + 1..n).rev() {
            rhs = wide_sub(rhs, mul(load(x[j]), load(row[j])));
        }
        if diag.abs() < constraint_epsilon {
            let residual_limit = mul(load(constraint_epsilon), load(1000.));
            if rhs.abs() < residual_limit {
                x[i] = 0.;
            } else {
                return None;
            }
        } else {
            x[i] = store_double(rhs / load(diag));
        }
    }
    Some(())
}

fn eliminate_in_place<Row: AsRef<[f64]> + AsMut<[f64]>>(
    m: &mut [Row],
    x: &mut [f64],
    constraint_epsilon: f64,
) -> Option<()> {
    let n = x.len();
    for p in 0..n {
        let pivot_magnitude = |row: usize| m[row].as_ref()[p].abs();
        let best = (p + 1..n).rev().fold(p, |best, i| {
            if pivot_magnitude(i) > pivot_magnitude(best) {
                i
            } else {
                best
            }
        });
        m.swap(p, best);
        x.swap(p, best);
        let diagonal = m[p].as_ref()[p];
        if diagonal.abs() < constraint_epsilon {
            // IVP_Great_Matrix_Many_Zero::transform_to_lower_null_triangle
            // (ivp_great_matrix.cxx, Physics_RT 0x10033f80) skips this column.
            continue;
        }
        let inv = div_to_double(-1., diagonal);
        let (processed, remaining) = m.split_at_mut(p + 1);
        let pivot = &processed[p].as_ref()[p + 1..n];
        let desired_pivot = x[p];
        for (row, desired) in remaining.iter_mut().zip(&mut x[p + 1..]) {
            let row = row.as_mut();
            if row[p].abs() <= constraint_epsilon {
                continue;
            }
            let factor = multiply_to_double(row[p], inv);
            scaled_row_update::<false>(&mut row[p + 1..n], pivot, factor);
            *desired = scaled_entry::<false>(*desired, desired_pivot, factor);
        }
    }
    for i in (0..n).rev() {
        let row = m[i].as_ref();
        let diag = row[i];
        if diag.abs() >= constraint_epsilon {
            let mut dot = CertifiedDot::with_initial(x[i]);
            for j in (i + 1..n).rev() {
                dot.push_sub(x[j], row[j]);
            }
            if let Some(val) = dot.finish_div_double(diag) {
                x[i] = val;
                continue;
            }
        }
        let mut rhs = load(x[i]);
        for j in (i + 1..n).rev() {
            rhs = wide_sub(rhs, mul(load(x[j]), load(row[j])));
        }
        if diag.abs() < constraint_epsilon {
            // solve_lower_null_matrix (ivp_great_matrix.cxx, Physics_RT
            // 0x10034030) sets a free component to zero for a consistent row.
            let residual_limit = mul(load(constraint_epsilon), load(1000.));
            if rhs.abs() < residual_limit {
                x[i] = 0.;
            } else {
                return None;
            }
        } else {
            x[i] = store_double(rhs / load(diag));
        }
    }
    Some(())
}

#[inline]
fn accumulate_product(sum: Extended, a: f64, b: f64) -> Extended {
    // These dot products start at +0. Products of finite binary64 values
    // cannot underflow in PC64, so cancellation can only produce +0.
    if (a == 0. && b.is_finite()) || (b == 0. && a.is_finite()) {
        sum
    } else {
        wide_add(sum, mul(load(a), load(b)))
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn scaled_pair_neon<const HANDLE_ZERO: bool>(
    t: std::arch::aarch64::float64x2_t,
    s: std::arch::aarch64::float64x2_t,
    f: std::arch::aarch64::float64x2_t,
) -> (
    std::arch::aarch64::float64x2_t,
    std::arch::aarch64::uint64x2_t,
) {
    use std::arch::aarch64::*;
    // SAFETY: Caller guarantees aarch64 NEON availability.
    unsafe {
        let rounded = vfmaq_f64(t, s, f);
        // TwoSum(t, -rounded) splits the difference exactly. Cancelling
        // its high part with the product in a second FMA gives the residual
        // to O(eps_f64^2) in |t| + |rounded|. The product magnitude is at
        // most this sum up to binary64 rounding, so 2^-62 covers both
        // PC64 roundings (multiply and add) plus residual error.
        let delta = vsubq_f64(t, rounded);
        let b = vsubq_f64(delta, t);
        let low = vsubq_f64(vsubq_f64(t, vsubq_f64(delta, b)), vaddq_f64(rounded, b));
        let residual = vabsq_f64(vaddq_f64(vfmaq_f64(delta, s, f), low));
        let uncertainty = vmulq_f64(
            vaddq_f64(vabsq_f64(t), vabsq_f64(rounded)),
            vdupq_n_f64(2.0_f64.powi(-62)),
        );
        let exp_mask = vdupq_n_u64(0x7ff0_0000_0000_0000);
        let abs_rnd = vreinterpretq_u64_f64(vabsq_f64(rounded));
        // The previous representable magnitude gives the smaller spacing
        // at powers of two. Use the scalar path for tiny or non-finite results.
        let binade = vandq_u64(vsubq_u64(abs_rnd, vdupq_n_u64(1)), exp_mask);
        let half_ulp = vreinterpretq_f64_u64(vsubq_u64(binade, vdupq_n_u64(53u64 << 52)));
        let safe = vcltq_u64(
            vsubq_u64(abs_rnd, vdupq_n_u64(64u64 << 52)),
            vdupq_n_u64((0x7ff - 64u64) << 52),
        );
        let certified = vcltq_f64(vaddq_f64(residual, uncertainty), half_ulp);
        let normal_ok = vandq_u64(safe, certified);
        if HANDLE_ZERO {
            // Also certify `source == 0 && target is clean` (finite and not -0.0) in SIMD.
            let src_zero = vceqq_f64(s, vdupq_n_f64(0.0));
            let t_bits = vreinterpretq_u64_f64(t);
            let t_abs_bits = vreinterpretq_u64_f64(vabsq_f64(t));
            let t_finite = vcltq_u64(t_abs_bits, exp_mask);
            let t_is_neg_zero = vceqq_u64(t_bits, vdupq_n_u64(NEG_ZERO_BITS));
            let skip_ok = vandq_u64(src_zero, vbicq_u64(t_finite, t_is_neg_zero));
            let out = vbslq_f64(skip_ok, t, rounded);
            let ok = vorrq_u64(normal_ok, skip_ok);
            (out, ok)
        } else {
            (rounded, normal_ok)
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn scaled_quad_avx2<const HANDLE_ZERO: bool>(
    t: std::arch::x86_64::__m256d,
    s: std::arch::x86_64::__m256d,
    f: std::arch::x86_64::__m256d,
) -> (
    std::arch::x86_64::__m256d,
    std::arch::x86_64::__m256i,
) {
    use std::arch::x86_64::*;
    let sign_bit = _mm256_set1_pd(-0.0);
    let prod = _mm256_mul_pd(s, f);
    let sum = _mm256_add_pd(t, prod);
    let p_err = _mm256_fmsub_pd(s, f, prod);
    let abs_prod_f = _mm256_andnot_pd(sign_bit, prod);
    let abs_t_f = _mm256_andnot_pd(sign_bit, t);
    let gt = _mm256_cmp_pd::<_CMP_GT_OQ>(abs_prod_f, abs_t_f);
    let big = _mm256_blendv_pd(t, prod, gt);
    let sml = _mm256_blendv_pd(prod, t, gt);
    let s_err = _mm256_add_pd(_mm256_sub_pd(big, sum), sml);
    let tail = _mm256_add_pd(p_err, s_err);
    let rounded = _mm256_add_pd(sum, tail);
    let residual = _mm256_andnot_pd(
        sign_bit,
        _mm256_add_pd(_mm256_sub_pd(sum, rounded), tail),
    );
    let abs_sum_f = _mm256_andnot_pd(sign_bit, sum);
    let uncertainty = _mm256_mul_pd(
        _mm256_add_pd(abs_prod_f, abs_sum_f),
        _mm256_set1_pd(2.0_f64.powi(-62)),
    );

    let zero_i = _mm256_setzero_si256();
    let exp_mask = _mm256_set1_epi64x(0x7ff0_0000_0000_0000_u64 as i64);
    let abs_prod = _mm256_castpd_si256(abs_prod_f);
    let abs_sum = _mm256_castpd_si256(abs_sum_f);
    let abs_rnd = _mm256_castpd_si256(_mm256_andnot_pd(sign_bit, rounded));
    let prod_exp = _mm256_and_si256(abs_prod, exp_mask);
    let sum_exp = _mm256_and_si256(abs_sum, exp_mask);
    let binade = _mm256_and_si256(abs_rnd, exp_mask);

    // All abs/exp bit patterns have sign bit 0, so signed i64 comparisons are exact.
    let prod_norm = _mm256_and_si256(
        _mm256_cmpgt_epi64(prod_exp, zero_i),
        _mm256_cmpgt_epi64(exp_mask, prod_exp),
    );
    let sum_norm = _mm256_and_si256(
        _mm256_cmpgt_epi64(sum_exp, zero_i),
        _mm256_cmpgt_epi64(exp_mask, sum_exp),
    );

    let is_pow2 = _mm256_cmpeq_epi64(abs_rnd, binade);
    let shift53 = _mm256_set1_epi64x((53_u64 << 52) as i64);
    let shift54 = _mm256_set1_epi64x((54_u64 << 52) as i64);
    let shift = _mm256_castpd_si256(_mm256_blendv_pd(
        _mm256_castsi256_pd(shift53),
        _mm256_castsi256_pd(shift54),
        _mm256_castsi256_pd(is_pow2),
    ));
    let half_ulp_bits = _mm256_sub_epi64(binade, shift);
    let binade_norm = _mm256_and_si256(
        _mm256_cmpgt_epi64(binade, shift),
        _mm256_cmpgt_epi64(exp_mask, binade),
    );
    let half_ulp = _mm256_castsi256_pd(half_ulp_bits);
    let certified = _mm256_castpd_si256(_mm256_cmp_pd::<_CMP_LT_OQ>(
        _mm256_add_pd(residual, uncertainty),
        half_ulp,
    ));
    let normal_ok = _mm256_and_si256(
        _mm256_and_si256(prod_norm, sum_norm),
        _mm256_and_si256(binade_norm, certified),
    );

    if HANDLE_ZERO {
        let src_zero = _mm256_castpd_si256(_mm256_cmp_pd::<_CMP_EQ_OQ>(s, _mm256_setzero_pd()));
        let t_bits = _mm256_castpd_si256(t);
        let t_abs_bits = _mm256_castpd_si256(abs_t_f);
        let t_finite = _mm256_cmpgt_epi64(exp_mask, t_abs_bits);
        let t_is_neg_zero = _mm256_cmpeq_epi64(t_bits, _mm256_set1_epi64x(NEG_ZERO_BITS as i64));
        let skip_ok = _mm256_and_si256(src_zero, _mm256_andnot_si256(t_is_neg_zero, t_finite));
        let out = _mm256_blendv_pd(rounded, t, _mm256_castsi256_pd(skip_ok));
        let ok = _mm256_or_si256(normal_ok, skip_ok);
        (out, ok)
    } else {
        (rounded, normal_ok)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn scaled_pair_avx2<const HANDLE_ZERO: bool>(
    t: std::arch::x86_64::__m128d,
    s: std::arch::x86_64::__m128d,
    f: std::arch::x86_64::__m128d,
) -> (
    std::arch::x86_64::__m128d,
    std::arch::x86_64::__m128i,
) {
    use std::arch::x86_64::*;
    let sign_bit = _mm_set1_pd(-0.0);
    let prod = _mm_mul_pd(s, f);
    let sum = _mm_add_pd(t, prod);
    let p_err = _mm_fmsub_pd(s, f, prod);
    let abs_prod_f = _mm_andnot_pd(sign_bit, prod);
    let abs_t_f = _mm_andnot_pd(sign_bit, t);
    let gt = _mm_cmp_pd::<_CMP_GT_OQ>(abs_prod_f, abs_t_f);
    let big = _mm_blendv_pd(t, prod, gt);
    let sml = _mm_blendv_pd(prod, t, gt);
    let s_err = _mm_add_pd(_mm_sub_pd(big, sum), sml);
    let tail = _mm_add_pd(p_err, s_err);
    let rounded = _mm_add_pd(sum, tail);
    let residual = _mm_andnot_pd(sign_bit, _mm_add_pd(_mm_sub_pd(sum, rounded), tail));
    let abs_sum_f = _mm_andnot_pd(sign_bit, sum);
    let uncertainty = _mm_mul_pd(_mm_add_pd(abs_prod_f, abs_sum_f), _mm_set1_pd(2.0_f64.powi(-62)));

    let zero_i = _mm_setzero_si128();
    let exp_mask = _mm_set1_epi64x(0x7ff0_0000_0000_0000_u64 as i64);
    let abs_prod = _mm_castpd_si128(abs_prod_f);
    let abs_sum = _mm_castpd_si128(abs_sum_f);
    let abs_rnd = _mm_castpd_si128(_mm_andnot_pd(sign_bit, rounded));
    let prod_exp = _mm_and_si128(abs_prod, exp_mask);
    let sum_exp = _mm_and_si128(abs_sum, exp_mask);
    let binade = _mm_and_si128(abs_rnd, exp_mask);

    let prod_norm = _mm_and_si128(
        _mm_cmpgt_epi64(prod_exp, zero_i),
        _mm_cmpgt_epi64(exp_mask, prod_exp),
    );
    let sum_norm = _mm_and_si128(
        _mm_cmpgt_epi64(sum_exp, zero_i),
        _mm_cmpgt_epi64(exp_mask, sum_exp),
    );

    let is_pow2 = _mm_cmpeq_epi64(abs_rnd, binade);
    let shift53 = _mm_set1_epi64x((53_u64 << 52) as i64);
    let shift54 = _mm_set1_epi64x((54_u64 << 52) as i64);
    let shift = _mm_castpd_si128(_mm_blendv_pd(
        _mm_castsi128_pd(shift53),
        _mm_castsi128_pd(shift54),
        _mm_castsi128_pd(is_pow2),
    ));
    let half_ulp_bits = _mm_sub_epi64(binade, shift);
    let binade_norm = _mm_and_si128(
        _mm_cmpgt_epi64(binade, shift),
        _mm_cmpgt_epi64(exp_mask, binade),
    );
    let half_ulp = _mm_castsi128_pd(half_ulp_bits);
    let certified = _mm_castpd_si128(_mm_cmp_pd::<_CMP_LT_OQ>(
        _mm_add_pd(residual, uncertainty),
        half_ulp,
    ));
    let normal_ok = _mm_and_si128(
        _mm_and_si128(prod_norm, sum_norm),
        _mm_and_si128(binade_norm, certified),
    );

    if HANDLE_ZERO {
        let src_zero = _mm_castpd_si128(_mm_cmp_pd::<_CMP_EQ_OQ>(s, _mm_setzero_pd()));
        let t_bits = _mm_castpd_si128(t);
        let t_abs_bits = _mm_castpd_si128(abs_t_f);
        let t_finite = _mm_cmpgt_epi64(exp_mask, t_abs_bits);
        let t_is_neg_zero = _mm_cmpeq_epi64(t_bits, _mm_set1_epi64x(NEG_ZERO_BITS as i64));
        let skip_ok = _mm_and_si128(src_zero, _mm_andnot_si128(t_is_neg_zero, t_finite));
        let out = _mm_blendv_pd(rounded, t, _mm_castsi128_pd(skip_ok));
        let ok = _mm_or_si128(normal_ok, skip_ok);
        (out, ok)
    } else {
        (rounded, normal_ok)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn scaled_one_avx2<const HANDLE_ZERO: bool>(
    t: f64,
    s: f64,
    signed_factor: f64,
) -> Option<f64> {
    if HANDLE_ZERO && s == 0.0 && is_clean_f64(t) {
        return Some(t);
    }
    let prod = s * signed_factor;
    let sum = t + prod;
    let p_err = s.mul_add(signed_factor, -prod);
    let s_err = if prod.abs() > t.abs() {
        (prod - sum) + t
    } else {
        (t - sum) + prod
    };
    let tail = p_err + s_err;
    let rounded = sum + tail;
    let residual = ((sum - rounded) + tail).abs();
    let uncertainty = (prod.abs() + sum.abs()) * 2.0_f64.powi(-62);

    let exp_mask = 0x7ff0_0000_0000_0000_u64;
    let prod_exp = prod.abs().to_bits() & exp_mask;
    let sum_exp = sum.abs().to_bits() & exp_mask;
    let abs_rnd = rounded.abs().to_bits();
    let binade = abs_rnd & exp_mask;
    let shift = if abs_rnd == binade { 54 << 52 } else { 53 << 52 };
    if prod_exp > 0
        && prod_exp < exp_mask
        && sum_exp > 0
        && sum_exp < exp_mask
        && binade > shift
        && binade < exp_mask
        && residual + uncertainty < f64::from_bits(binade - shift)
    {
        Some(rounded)
    } else {
        None
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn scaled_row_update_avx2<const SUBTRACT: bool, const HANDLE_ZERO: bool>(
    target: &mut [f64],
    source: &[f64],
    factor: f64,
) -> (bool, bool) {
    use std::arch::x86_64::*;
    let len = target.len();
    let signed_factor = if SUBTRACT { -factor } else { factor };
    let mut all_clean = true;
    let mut all_finite = true;
    let mut i = 0;
    // SAFETY: Caller guarantees AVX2 + FMA and bounds are checked before pointer ops.
    unsafe {
        let t_ptr = target.as_mut_ptr();
        let s_ptr = source.as_ptr();
        if i + 4 <= len {
            let vf = _mm256_set1_pd(signed_factor);
            while i + 4 <= len {
                let t0 = _mm256_loadu_pd(t_ptr.add(i));
                let s0 = _mm256_loadu_pd(s_ptr.add(i));
                let (r0, ok0) = scaled_quad_avx2::<HANDLE_ZERO>(t0, s0, vf);
                if _mm256_movemask_pd(_mm256_castsi256_pd(ok0)) == 0b1111 {
                    _mm256_storeu_pd(t_ptr.add(i), r0);
                } else {
                    let (c, f) = scaled_row_fallback_slice::<SUBTRACT>(
                        &mut target[i..i + 4],
                        &source[i..i + 4],
                        factor,
                    );
                    all_clean &= c;
                    all_finite &= f;
                }
                i += 4;
            }
        }
        if i + 2 <= len {
            let vf2 = _mm_set1_pd(signed_factor);
            let t0 = _mm_loadu_pd(t_ptr.add(i));
            let s0 = _mm_loadu_pd(s_ptr.add(i));
            let (r0, ok0) = scaled_pair_avx2::<HANDLE_ZERO>(t0, s0, vf2);
            if _mm_movemask_pd(_mm_castsi128_pd(ok0)) == 0b11 {
                _mm_storeu_pd(t_ptr.add(i), r0);
            } else {
                let (c, f) = scaled_row_fallback_slice::<SUBTRACT>(
                    &mut target[i..i + 2],
                    &source[i..i + 2],
                    factor,
                );
                all_clean &= c;
                all_finite &= f;
            }
            i += 2;
        }
        if i < len {
            if let Some(next) = scaled_one_avx2::<HANDLE_ZERO>(target[i], source[i], signed_factor) {
                target[i] = next;
            } else {
                let (c, f) = scaled_row_fallback_slice::<SUBTRACT>(
                    &mut target[i..i + 1],
                    &source[i..i + 1],
                    factor,
                );
                all_clean &= c;
                all_finite &= f;
            }
        }
    }
    (all_clean, all_finite)
}

#[inline]
#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
fn scaled_row_scalar_slice<const SUBTRACT: bool>(
    target: &mut [f64],
    source: &[f64],
    factor: f64,
) -> (bool, bool) {
    let factor_finite = factor.is_finite();
    let mut all_clean = true;
    let mut all_finite = true;
    for (&s, t) in source.iter().zip(target.iter_mut()) {
        let next = if s == 0. && factor_finite && is_clean_f64(*t) {
            *t
        } else if s != 0. && factor != 0. && factor_finite {
            scaled_entry_nonzero::<SUBTRACT>(*t, s, factor)
        } else {
            scaled_entry::<SUBTRACT>(*t, s, factor)
        };
        *t = next;
        all_clean &= is_clean_f64(next);
        all_finite &= next.is_finite();
    }
    (all_clean, all_finite)
}

#[cold]
#[inline(never)]
fn scaled_row_fallback_slice<const SUBTRACT: bool>(
    target: &mut [f64],
    source: &[f64],
    factor: f64,
) -> (bool, bool) {
    scaled_row_scalar_slice::<SUBTRACT>(target, source, factor)
}

/// Update `target[i] = store_double(load(target[i]) ± load(source[i]) * load(factor))`
/// for all `i`, returning `(all_clean, all_finite)` of the resulting `target` slice.
#[inline(always)]
pub(super) fn scaled_row_update_ex<const SUBTRACT: bool, const HANDLE_ZERO: bool>(
    target: &mut [f64],
    source: &[f64],
    factor: f64,
) -> (bool, bool) {
    debug_assert_eq!(target.len(), source.len());
    let factor_finite = factor.is_finite();
    if factor != 0. && factor_finite {
        #[cfg(target_arch = "aarch64")]
        {
            use std::arch::aarch64::*;
            let len = target.len();
            let signed_factor = if SUBTRACT { -factor } else { factor };
            let mut all_clean = true;
            let mut all_finite = true;
            let mut i = 0;
            // SAFETY: NEON is unconditionally available on aarch64 and bounds
            // `i + 4 <= len` / `i + 2 <= len` are checked explicitly.
            unsafe {
                let vf = vdupq_n_f64(signed_factor);
                let t_ptr = target.as_mut_ptr();
                let s_ptr = source.as_ptr();
                while i + 4 <= len {
                    let t0 = vld1q_f64(t_ptr.add(i));
                    let s0 = vld1q_f64(s_ptr.add(i));
                    let t1 = vld1q_f64(t_ptr.add(i + 2));
                    let s1 = vld1q_f64(s_ptr.add(i + 2));
                    let (r0, ok0) = scaled_pair_neon::<HANDLE_ZERO>(t0, s0, vf);
                    let (r1, ok1) = scaled_pair_neon::<HANDLE_ZERO>(t1, s1, vf);
                    let both = vandq_u64(ok0, ok1);
                    if vminvq_u32(vreinterpretq_u32_u64(both)) == u32::MAX {
                        vst1q_f64(t_ptr.add(i), r0);
                        vst1q_f64(t_ptr.add(i + 2), r1);
                    } else {
                        let (c, f) = scaled_row_fallback_slice::<SUBTRACT>(
                            &mut target[i..i + 4],
                            &source[i..i + 4],
                            factor,
                        );
                        all_clean &= c;
                        all_finite &= f;
                    }
                    i += 4;
                }
                if i + 2 <= len {
                    let t0 = vld1q_f64(t_ptr.add(i));
                    let s0 = vld1q_f64(s_ptr.add(i));
                    let (r0, ok0) = scaled_pair_neon::<HANDLE_ZERO>(t0, s0, vf);
                    if vminvq_u32(vreinterpretq_u32_u64(ok0)) == u32::MAX {
                        vst1q_f64(t_ptr.add(i), r0);
                    } else {
                        let (c, f) = scaled_row_fallback_slice::<SUBTRACT>(
                            &mut target[i..i + 2],
                            &source[i..i + 2],
                            factor,
                        );
                        all_clean &= c;
                        all_finite &= f;
                    }
                    i += 2;
                }
            }
            if i < len {
                let s = source[i];
                let t = target[i];
                let next = if s == 0. && is_clean_f64(t) {
                    t
                } else if s != 0. {
                    scaled_entry_nonzero::<SUBTRACT>(t, s, factor)
                } else {
                    scaled_entry::<SUBTRACT>(t, s, factor)
                };
                target[i] = next;
                all_clean &= is_clean_f64(next);
                all_finite &= next.is_finite();
            }
            return (all_clean, all_finite);
        }
        #[cfg(target_arch = "x86_64")]
        {
            #[cfg(all(target_feature = "avx2", target_feature = "fma"))]
            {
                if target.len() == 1 {
                    let s = source[0];
                    let t = target[0];
                    let next = if s == 0. && is_clean_f64(t) {
                        t
                    } else if s != 0. {
                        scaled_entry_nonzero::<SUBTRACT>(t, s, factor)
                    } else {
                        scaled_entry::<SUBTRACT>(t, s, factor)
                    };
                    target[0] = next;
                    return (is_clean_f64(next), next.is_finite());
                }
                if target.len() >= 2 {
                    // SAFETY: Compile-time target_feature confirmed AVX2 + FMA availability.
                    return unsafe {
                        scaled_row_update_avx2::<SUBTRACT, HANDLE_ZERO>(target, source, factor)
                    };
                }
                return (true, true);
            }
            #[cfg(not(all(target_feature = "avx2", target_feature = "fma")))]
            {
                if !target.is_empty()
                    && std::arch::is_x86_feature_detected!("avx2")
                    && std::arch::is_x86_feature_detected!("fma")
                {
                    // SAFETY: Runtime check confirmed AVX2 + FMA availability.
                    return unsafe {
                        scaled_row_update_avx2::<SUBTRACT, HANDLE_ZERO>(target, source, factor)
                    };
                }
                return scaled_row_scalar_slice::<SUBTRACT>(target, source, factor);
            }
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        {
            return scaled_row_scalar_slice::<SUBTRACT>(target, source, factor);
        }
    }
    scaled_row_fallback_slice::<SUBTRACT>(target, source, factor)
}

#[inline(always)]
pub(super) fn scaled_row_update<const SUBTRACT: bool>(
    target: &mut [f64],
    source: &[f64],
    factor: f64,
) -> (bool, bool) {
    scaled_row_update_ex::<SUBTRACT, true>(target, source, factor)
}

#[inline(always)]
fn scaled_entry<const SUBTRACT: bool>(target: f64, source: f64, factor: f64) -> f64 {
    // The Gaussian and LU update loops both do FMUL, FADD and FSTP m64
    // (0x10033e1f and 0x10035a19). LU negates the product before adding it.
    if ((factor == 0. && source.is_finite()) || (source == 0. && factor.is_finite()))
        && target.is_finite()
    {
        return if SUBTRACT {
            target - source * factor
        } else {
            target + source * factor
        };
    }
    scaled_entry_nonzero::<SUBTRACT>(target, source, factor)
}

#[inline(always)]
fn scaled_entry_nonzero<const SUBTRACT: bool>(target: f64, source: f64, factor: f64) -> f64 {
    // Branchless TwoSum and the FMA residual recover the low part of the
    // binary64 multiply-add. Certify its final store away from a midpoint;
    // FMUL and FADD each contribute at most half a PC64 ulp.
    let signed = if SUBTRACT { -source } else { source };
    let product = signed * factor;
    let sum = target + product;
    if product.is_normal() && sum.is_normal() {
        let error = if product.abs() > target.abs() {
            (product - sum) + target
        } else {
            (target - sum) + product
        };
        let tail = crate::numerics::two_prod_err(signed, factor, product) + error;
        let rounded = sum + tail;
        let residual = ((sum - rounded) + tail).abs();
        let uncertainty = (product.abs() + sum.abs()) * 2.0_f64.powi(-62);
        // At an exact power of two the lower neighbor is one binade
        // smaller. Otherwise both neighbors have the current binade's ulp.
        let abs_bits = rounded.abs().to_bits();
        let binade = abs_bits & 0x7ff0_0000_0000_0000;
        let shift = if abs_bits == binade {
            54u64 << 52
        } else {
            53u64 << 52
        };
        if binade > shift {
            let half_ulp = f64::from_bits(binade - shift);
            if residual + uncertainty < half_ulp {
                return rounded;
            }
        }
    }
    scaled_entry_fallback::<SUBTRACT>(target, source, factor)
}

#[cold]
fn scaled_entry_fallback<const SUBTRACT: bool>(target: f64, source: f64, factor: f64) -> f64 {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return if SUBTRACT {
            crate::numerics::sub_mul_to_double(target, source, factor)
        } else {
            crate::numerics::add_mul_to_double(target, source, factor)
        };
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        let product = mul(load(source), load(factor));
        if target == 0. && product.is_finite() && !product.is_zero() {
            // A nonzero PC64 product is unchanged by adding either sign of
            // zero. Its final rounding still has to happen at the f64 store.
            return store_double(if SUBTRACT { -product } else { product });
        }
        store_double(if SUBTRACT {
            wide_sub(load(target), product)
        } else {
            wide_add(load(target), product)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certified_matrix_updates_match_pc64_including_cancellation() {
        let mut seed = 0x9294_820a_3b02_24efu64;
        let mut number = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let exponent = 1023 + (seed >> 55) as i32 - 256;
            f64::from_bits(seed & 0x800f_ffff_ffff_ffff | ((exponent as u64) << 52))
        };
        for _ in 0..10_000 {
            let (a, b, c) = (number(), number(), number());
            for x in [a, (b * c).next_up(), b * c, -(b * c).next_down()] {
                let product = mul(load(b), load(c));
                assert_eq!(
                    scaled_entry::<true>(x, b, c).to_bits(),
                    store_double(load(x) - product).to_bits()
                );
                assert_eq!(
                    scaled_entry::<false>(x, b, c).to_bits(),
                    store_double(load(x) + product).to_bits()
                );
            }
        }
    }

    #[test]
    fn warm_pressure_and_joint_thresholds_follow_their_original_callers() {
        let widened_single = f64::from(1e-9_f32);
        let solve = |pivot| {
            warm_pressures(
                &FlatMatrix::from_rows(&[vec![pivot]]),
                &[2. * pivot],
                &[0],
                |_| 1.,
                1.,
                0.,
                &mut WarmPressureScratch::default(),
            )
            .map(<[f64]>::to_vec)
        };
        assert_eq!(solve(widened_single), Some(vec![0.]));
        assert_eq!(solve(MATRIX_EPS), Some(vec![2.]));
        let mut joint = [[widened_single, 0., 0., 0., 0., 0.]];
        let mut desired = [2. * widened_single];
        assert!(solve_joint_equalities(&mut joint, &mut desired));
        assert_eq!(desired, [2.]);
    }

    #[test]
    fn gaussian_row_updates_preserve_the_native_zero_bits() {
        let factor = 2.0_f64.powi(-60);
        let source = [1., -0., f64::MIN_POSITIVE, -f64::MIN_POSITIVE, 3.];
        let target = [0., -0., -0., 0., -2.];
        let expected = [factor, -0., 0., -0., -2.];
        for ((source, target), expected) in source.into_iter().zip(target).zip(expected) {
            let actual = scaled_entry::<false>(target, source, factor);
            assert_eq!(actual.to_bits(), f64::to_bits(expected));
        }
    }

    #[test]
    fn native_gaussian_elimination_handles_dependent_constraints() {
        let a = [[1., 1., 0., 0., 0., 0.]; 2];
        let mut consistent_matrix = a;
        let mut consistent = [2., 2.];
        assert!(solve_joint_equalities(
            &mut consistent_matrix,
            &mut consistent
        ));
        assert_eq!(consistent, [2., 0.]);
        let mut contradictory_matrix = a;
        assert!(!solve_joint_equalities(
            &mut contradictory_matrix,
            &mut [2., 3.]
        ));
    }

    #[test]
    fn incremental_pressure_compares_bounds_before_storing_the_step() {
        // The first release is below epsilon in x87 and rounds to epsilon
        // in f64. The native solver releases it before checking the next row.
        let cross = f64::from_bits(0x3fe7_ffff_ffff_ffff);
        let pressure = f64::from_bits(0x3e74_21f5_f7ff_ffff);
        let mut scratch = IncrementalPressureScratch::default();
        let matrix =
            FlatMatrix::from_rows(&[vec![1., 0., cross], vec![0., 1., 0.5], vec![cross, 0.5, 1.]]);
        let result =
            incremental_pressures(&matrix, &[pressure, 1e-8, 2e-7], &[0, 1], &mut scratch).unwrap();
        // Physics_RT init_and_solve_lc at 0x100346e0.
        assert_eq!(result, [0., 0., f64::from_bits(0x3e8d_8724_77ab_2ae6)]);

        // The same ratio activates a previously separating row when it is
        // strictly below the current step minus epsilon.
        let matrix = FlatMatrix::from_rows(&[vec![1., -cross], vec![-cross, 1.]]);
        let desired = [-pressure, 2. * incremental::EPS];
        let result = incremental_pressures(&matrix, &desired, &[], &mut scratch).unwrap();
        assert_eq!(
            result,
            [
                f64::from_bits(0x3e87_023d_adb6_db6a),
                f64::from_bits(0x3e96_0cd0_7124_9248),
            ]
        );
    }

    #[test]
    fn incremental_pressure_restarts_an_overlong_step_with_native_gaussian_setup() {
        let matrix = FlatMatrix::from_rows(&[
            vec![1.00000001, -1., 0.5],
            vec![-1., 1.00000001, -0.5],
            vec![0.5, -0.5, 0.25000001],
        ]);
        let mut scratch = IncrementalPressureScratch::default();
        let result =
            incremental_pressures(&matrix, &[1., -0.9999, 0.5001], &[0, 1], &mut scratch).unwrap();
        // Physics_RT enters full_setup at 0x100354e0 and falls back to
        // Gaussian because the reordered warm submatrix fails LU.
        assert_eq!(
            result,
            [
                0.,
                f64::from_bits(0x40af_3e66_632e_116f),
                f64::from_bits(0x40bf_4066_686b_fa18),
            ]
        );
    }

    #[test]
    fn incremental_pressure_rechecks_stability_before_accepting_the_solution() {
        let coefficients = [0.5, -0.50001, 0.99999, 1.00001, 0.99999, -0.49999];
        let matrix = coefficients.map(|a| coefficients.map(|b| a * b).to_vec());
        let mut matrix = matrix;
        for (i, row) in matrix.iter_mut().enumerate() {
            row[i] += 1e-8;
        }
        let desired = [
            0.25000001,
            -0.24999499999999997,
            0.500005000000001,
            0.500105,
            0.499984999999999,
            -0.24998499999999998,
        ];
        let matrix = FlatMatrix::from_rows(&matrix);
        let mut scratch = IncrementalPressureScratch::default();
        let result = incremental_pressures(&matrix, &desired, &[0, 1, 2, 3], &mut scratch).unwrap();
        // The retail stability check rejects two completed bases at
        // 0x100343a0 before 0x100346e0 returns these pressures.
        assert_eq!(
            result,
            [
                0.,
                f64::from_bits(0x40b2_bffb_7f4c_3a21),
                f64::from_bits(0x40a2_c120_6728_82d1),
                0.,
                0.,
                0.,
            ]
        );
    }

    #[test]
    fn coupled_ball_box_floor_constraints_do_not_return_tension() {
        // Original HS01 contact system: six rows, two movable cores.
        let a = vec![
            vec![
                0.9931986994840036,
                -0.7190804526032655,
                0.18765475549716665,
                0.14789627220428478,
                -0.616384246835971,
                0.18912442948307595,
            ],
            vec![
                -0.7190804377041241,
                0.6416223401208263,
                -0.2379640454611558,
                -0.08788501409816676,
                0.3412003545111879,
                -0.13989439784378327,
            ],
            vec![
                0.18765474855153627,
                -0.2379640585994611,
                0.9952645788891807,
                -0.1484818196661657,
                0.19109452511089814,
                -0.6164888887956191,
            ],
            vec![
                0.1478962737342431,
                -0.08788501431128107,
                -0.1484818227850887,
                0.4444235211037202,
                -0.14779209877342925,
                0.14859096157851495,
            ],
            vec![
                -0.6163842218851816,
                0.34120035182200864,
                0.1910945383893683,
                -0.14779209639381205,
                1.0,
                0.19255660930989052,
            ],
            vec![
                0.18912444230418263,
                -0.13989438796617953,
                -0.6164888972069253,
                0.14859096108991707,
                0.19255661684619169,
                0.9981436454002607,
            ],
        ];
        let b = vec![
            1.0,
            -0.46232048265835374,
            0.7054328411642943,
            -0.06117889923214351,
            -0.6381931579940295,
            -0.3105623769334597,
        ];
        let a = FlatMatrix::from_rows(&a);
        let mut scratch = IncrementalPressureScratch::default();
        let pressure = incremental_pressures(&a, &b, &[], &mut scratch).unwrap();
        // Physics_RT init_and_solve_lc at 0x100346e0.
        let expected = [
            0x4007_9214_7fb9_4d7c,
            0x4007_a4c2_c2c0_025f,
            0x3fed_f456_a282_9848,
            0,
            0,
            0x3fbf_7b46_c671_d524,
        ];
        assert_eq!(
            pressure.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn warm_pressure_scratch_resets_rows_that_are_no_longer_active() {
        let matrix = [vec![1., 0.], vec![0., 1.]];
        let mut scratch = WarmPressureScratch::default();
        let mut solve = |active: &[usize], desired: &[f64]| {
            let flat = FlatMatrix::from_rows(&matrix[..desired.len()]);
            warm_pressures(&flat, desired, active, |_| 1., 1., 0., &mut scratch)
                .map(<[f64]>::to_vec)
        };
        assert_eq!(solve(&[0, 1], &[2., 3.]), Some(vec![2., 3.]));
        assert_eq!(solve(&[], &[0.]), Some(vec![0.]));
        assert_eq!(solve(&[1], &[0., 8.]), Some(vec![0., 8.]));
    }

    #[test]
    fn row_update_rounding_near_powers_of_two_matches_pc64() {
        for exponent in [-960, -959, -500, 0, 500, 1022] {
            let p = 2.0_f64.powi(exponent);
            let half = p * 2.0_f64.powi(-53);
            for factor in [1., 1. - f64::EPSILON, 1. + f64::EPSILON, -1.] {
                let src = [p, p, p, p, p, p, half, -half];
                let initial = [p, p.next_up(), p.next_down(), half, -half, 0., p, p];
                let mut actual = initial;
                scaled_row_update_ex::<true, false>(&mut actual, &src, factor);
                for i in 0..src.len() {
                    let expected = store_double(load(initial[i]) - load(src[i]) * load(factor));
                    assert_eq!(actual[i].to_bits(), expected.to_bits());
                }
            }
        }
    }

    #[test]
    fn simd_scaled_row_update_matches_pc64_across_lengths_zeros_and_cancellation() {
        let mut seed = 0x51a7_9b23_c0de_f00d_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let exponent = 1023 + ((seed >> 55) as i32 % 40) - 20;
            f64::from_bits((seed & 0x800f_ffff_ffff_ffff) | ((exponent as u64) << 52))
        };
        let specials = [0.0, -0.0, 1.0, -1.0, 2.0_f64.powi(-60), f64::MIN_POSITIVE];
        for len in [0, 1, 2, 3, 4, 5, 7, 8, 13, 19, 24, 31] {
            for trial in 0..50 {
                let factor = if trial == 0 {
                    0.0
                } else if trial == 1 {
                    -0.0
                } else {
                    next()
                };
                let source: Vec<f64> = (0..len)
                    .map(|i| {
                        if (i + trial) % 5 == 0 {
                            specials[(i + trial) % specials.len()]
                        } else {
                            next()
                        }
                    })
                    .collect();
                let init: Vec<f64> = (0..len)
                    .map(|i| {
                        if (i + trial) % 7 == 0 {
                            source[i] * factor
                        } else if (i + trial) % 11 == 0 {
                            specials[(i + trial) % specials.len()]
                        } else {
                            next()
                        }
                    })
                    .collect();
                let mut sub_out = init.clone();
                let (clean_sub, fin_sub) = scaled_row_update::<true>(&mut sub_out, &source, factor);
                let mut add_out = init.clone();
                let (clean_add, fin_add) = scaled_row_update::<false>(&mut add_out, &source, factor);
                let mut exp_clean_sub = true;
                let mut exp_fin_sub = true;
                let mut exp_clean_add = true;
                let mut exp_fin_add = true;
                for i in 0..len {
                    let prod = mul(load(source[i]), load(factor));
                    let exp_sub = store_double(wide_sub(load(init[i]), prod));
                    let exp_add = store_double(wide_add(load(init[i]), prod));
                    assert_eq!(sub_out[i].to_bits(), exp_sub.to_bits());
                    assert_eq!(add_out[i].to_bits(), exp_add.to_bits());
                    exp_clean_sub &= is_clean_f64(exp_sub);
                    exp_fin_sub &= exp_sub.is_finite();
                    exp_clean_add &= is_clean_f64(exp_add);
                    exp_fin_add &= exp_add.is_finite();
                }
                assert!(clean_sub <= exp_clean_sub);
                assert!(fin_sub <= exp_fin_sub);
                assert!(clean_add <= exp_clean_add);
                assert!(fin_add <= exp_fin_add);
            }
        }
    }
}
