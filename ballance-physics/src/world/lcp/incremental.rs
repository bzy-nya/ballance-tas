//! Incremental active-set pressure solve for changes in the contact basis.
use crate::numerics::{
    CertifiedDot, SplitExtended, div_to_double, load, store_double, sub_to_double,
};

pub(super) const EPS: f64 = 1e-7_f32 as f64;
const LU_EPS: f64 = 10. * EPS;
const MAX_STEP: f64 = 10_000.;
const MAX_STEPS: usize = 250;
const STABILITY_INTERVAL: usize = 7;
const STABILITY_EPS: f64 = 1000. * EPS;
const NO_BOUND_STEP: f64 = f64::from_bits(0x54e6_dc18_6ef9_f45c);

#[derive(Default, PartialEq, Eq)]
enum BasisState {
    #[default]
    Ready,
    UseGaussian,
    RebuildAfterStep,
}

// Both boundaries refer to positions in the permutation. The three ranges
// hold active, processed inactive, and unchecked variables.
#[derive(Default)]
struct ActiveSet {
    order: Vec<usize>,
    active: usize,
    ignored: usize,
    permutation: [usize; 4],
    basis_state: BasisState,
}

impl ActiveSet {
    fn permute(&mut self) {
        // Retail do_a_little_random_permutation (0x10034990).
        if self.active < 2 {
            return;
        }
        let [a, b, c, d] = &mut self.permutation;
        *a = (*a + 1) % self.active;
        *b = (*b + 2) % self.active;
        self.order.swap(*a, *b);
        *c += 1;
        *d += 2;
        let free = self.order.len().saturating_sub(self.ignored + 1);
        if free >= 2 {
            *c %= free;
            *d %= free;
            self.order
                .swap(self.ignored + 1 + *c, self.ignored + 1 + *d);
        }
    }

    #[cold]
    fn restart(
        &mut self,
        basis: &mut Basis,
        matrix: &super::FlatMatrix,
        desired: &[f64],
        x: &mut [f64],
        residual: &mut [f64],
        workspace: (&mut [f64], &mut [f64], &mut super::ElimScratch),
    ) -> Option<()> {
        let (rhs, linear, elim) = workspace;
        loop {
            // full_setup (0x100354e0) tries LU after a deterministic
            // permutation, then reorders by pressure before trying Gaussian.
            self.permute();
            let result = &mut linear[..self.active];
            if basis.rebuild(matrix, &self.order[..self.active]) {
                self.basis_state = BasisState::Ready;
                for (value, &id) in rhs.iter_mut().zip(&self.order[..self.active]) {
                    *value = desired[id];
                }
                basis.solve(rhs, result);
            } else {
                self.basis_state = BasisState::UseGaussian;
                for i in 1..self.active {
                    let mut j = i;
                    while j > 0 && x[self.order[j - 1]] < x[self.order[j]] {
                        self.order.swap(j - 1, j);
                        j -= 1;
                    }
                }
                self.permute();
                result.copy_from_slice(super::eliminate_active(
                    matrix,
                    desired,
                    &self.order[..self.active],
                    EPS,
                    elim,
                )?);
            }
            x.fill(0.);
            for (&id, &pressure) in self.order[..self.active].iter().zip(result.iter()) {
                x[id] = pressure;
            }
            setup_residuals(matrix, desired, x, residual, &self.order, self.active);

            // full_setup_test_ranges (0x100356b0) keeps negligible pressures
            // inactive and moves infeasible rows behind all unchecked rows.
            let mut rebuild = false;
            let mut index = 0;
            while index < self.active {
                let id = self.order[index];
                if x[id] >= EPS {
                    index += 1;
                    continue;
                }
                self.active -= 1;
                self.basis_state = BasisState::RebuildAfterStep;
                if x[id] > -EPS {
                    x[id] = 0.;
                    self.order.swap(index, self.active);
                } else {
                    self.order[index..].rotate_left(1);
                    self.ignored -= 1;
                    rebuild = true;
                }
            }
            index = self.active;
            while index < self.ignored {
                if residual[self.order[index]] < 0. {
                    self.order[index..].rotate_left(1);
                    self.ignored -= 1;
                } else {
                    index += 1;
                }
            }
            if !rebuild {
                return Some(());
            }
        }
    }

    fn is_stable(
        &self,
        matrix: &super::FlatMatrix,
        desired: &[f64],
        x: &[f64],
        residual: &[f64],
    ) -> bool {
        // The stability check accumulates from the last column and stores
        // the residual after FSUB (0x10034340–0x10034385). The subsequent
        // comparison of inactive residuals keeps its subtraction in x87.
        let epsilon = load(STABILITY_EPS);
        let n = x.len();
        let x_all_finite = x.iter().all(|v| v.is_finite());
        let scale_err = f64::from(n as u32 + 4) * f64::EPSILON;
        self.order.iter().enumerate().all(|(i, &id)| {
            let row = &matrix[id];
            let d = desired[id];
            if x_all_finite && d.is_finite() {
                // Fast contiguous f64 pass: STABILITY_EPS (~1e-4) is ~10^10x larger
                // than binary64 dot-product rounding error. Fall back to CertifiedDot
                // / PC64 only when a row lands near STABILITY_EPS or is non-finite.
                let mut sum = 0.0_f64;
                let mut abs_sum = 0.0_f64;
                for (&a, &v) in row[..n].iter().zip(x.iter()) {
                    let p = a * v;
                    sum += p;
                    abs_sum += p.abs();
                }
                let stored = sum - d;
                let err = (abs_sum + d.abs()) * scale_err + 1e-100;
                if stored.is_finite() && err.is_finite() {
                    if i < self.active {
                        let mag = stored.abs();
                        if mag + err < STABILITY_EPS {
                            return true;
                        }
                        if mag - err > STABILITY_EPS {
                            return false;
                        }
                    } else {
                        let res = residual[id];
                        if res.is_finite() {
                            let diff = (stored - res).abs();
                            let diff_err = err + (stored.abs() + res.abs()) * (4. * f64::EPSILON);
                            if diff + diff_err < STABILITY_EPS {
                                return true;
                            }
                            if diff - diff_err > STABILITY_EPS {
                                return false;
                            }
                        }
                    }
                }
            }
            let mut dot = CertifiedDot::new();
            if let Some(cols) = matrix.nonzero_cols(id).filter(|_| x_all_finite) {
                for &col in cols.iter().rev() {
                    dot.push(row[col], x[col]);
                }
            } else {
                for (&a, &v) in row.iter().zip(x).rev() {
                    dot.push(a, v);
                }
            }
            dot.add_scalar(-d);
            let stored = dot.finish_double().unwrap_or_else(|| {
                let response = row.iter().zip(x).rev().fold(load(0.), |sum, (&a, &v)| {
                    super::accumulate_product(sum, a, v)
                });
                store_double(response - load(d))
            });
            if i < self.active {
                return !(stored.abs() > STABILITY_EPS);
            }
            if stored.is_finite() && residual[id].is_finite() {
                let approx = (stored - residual[id]).abs();
                if approx < STABILITY_EPS * 0.99 {
                    return true;
                }
                if approx > STABILITY_EPS * 1.01 {
                    return false;
                }
            }
            let error = load(stored) - load(residual[id]);
            !matches!(
                error.abs().partial_cmp(&epsilon),
                Some(std::cmp::Ordering::Greater)
            )
        })
    }
}

fn setup_residuals(
    matrix: &super::FlatMatrix,
    desired: &[f64],
    x: &[f64],
    residual: &mut [f64],
    order: &[usize],
    active: usize,
) {
    // get_values_when_setup (0x100352c0) stores the forward matrix product
    // in f64 before subtracting the desired velocity.
    for &id in &order[..active] {
        residual[id] = 0.;
    }
    let x_all_finite = x.iter().all(|v| v.is_finite());
    for &id in &order[active..] {
        let row = &matrix[id];
        let mut dot = CertifiedDot::new();
        if let Some(cols) = matrix.nonzero_cols(id).filter(|_| x_all_finite) {
            for &col in cols {
                dot.push(row[col], x[col]);
            }
        } else {
            for (&a, &v) in row.iter().zip(x) {
                dot.push(a, v);
            }
        }
        let response = dot.finish_double().unwrap_or_else(|| {
            store_double(row.iter().zip(x).fold(load(0.), |sum, (&a, &v)| {
                super::accumulate_product(sum, a, v)
            }))
        });
        residual[id] = sub_to_double(response, desired[id]);
    }
}

// Left records the row operations. Upper has a unit diagonal.
// Both matrices are stored in contiguous row-major flat buffers of `stride * stride`.
#[derive(Default)]
struct Basis {
    left: Vec<f64>,
    upper: Vec<f64>,
    stride: usize,
    size: usize,
    pivot_cols: Vec<usize>,
    rhs_nz: Vec<(usize, f64)>,
    left_finite: bool,
}

#[inline(always)]
fn subtract_row(
    matrix: &mut [f64],
    stride: usize,
    from: usize,
    to: usize,
    start: usize,
    n: usize,
    factor: f64,
) -> (bool, bool) {
    let (source, target) = if from < to {
        let (lo, hi) = matrix.split_at_mut(to * stride);
        (
            &lo[from * stride + start..from * stride + n],
            &mut hi[start..n],
        )
    } else {
        let (lo, hi) = matrix.split_at_mut(from * stride);
        (&hi[start..n], &mut lo[to * stride + start..to * stride + n])
    };
    super::scaled_row_update::<true>(target, source, factor)
}

fn swap_rows(matrix: &mut [f64], stride: usize, a: usize, b: usize, cols: usize) {
    let (lo, hi) = if a < b { (a, b) } else { (b, a) };
    let (first, second) = matrix.split_at_mut(hi * stride);
    first[lo * stride..lo * stride + cols].swap_with_slice(&mut second[..cols]);
}

impl Basis {
    fn grow(&mut self, capacity: usize) {
        self.stride = capacity;
        let needed = capacity * capacity;
        if self.left.len() < needed {
            self.left.resize(needed, 0.);
            self.upper.resize(needed, 0.);
        }
    }

    #[inline]
    fn upper_row(&self, row: usize) -> &[f64] {
        let start = row * self.stride;
        &self.upper[start..start + self.size]
    }

    fn rebuild(&mut self, matrix: &super::FlatMatrix, active: &[usize]) -> bool {
        self.size = active.len();
        if self.size >= 6
            && let Some(ok) = self.rebuild_packed(matrix, active)
        {
            return ok;
        }
        self.rebuild_dense(matrix, active)
    }

    fn load_upper(&mut self, matrix: &super::FlatMatrix, active: &[usize]) {
        self.left_finite = true;
        for (i, &id) in active.iter().enumerate() {
            let src = &matrix[id];
            let start = i * self.stride;
            for (dst, &col) in self.upper[start..start + self.size].iter_mut().zip(active) {
                *dst = src[col];
            }
        }
    }

    fn select_pivot(&self, pivot: usize) -> usize {
        let value = |row: usize| self.upper[row * self.stride + pivot].abs();
        (pivot + 1..self.size).rev().fold(
            pivot,
            |best, row| {
                if value(row) > value(best) { row } else { best }
            },
        )
    }

    // Before pivot k, each remaining row of the left matrix can only
    // contain the first k pivot columns and its own implicit 1. Store
    // those k coefficients in the vacated lower triangle of upper.
    // Once the pivot is chosen, its column holds the new left coefficient
    // instead, so one contiguous row update advances both matrices.
    fn rebuild_packed(&mut self, matrix: &super::FlatMatrix, active: &[usize]) -> Option<bool> {
        self.load_upper(matrix, active);
        let n = self.size;
        let stride = self.stride;
        self.pivot_cols.clear();
        self.pivot_cols.extend(0..n);
        for pivot in 0..n {
            let row = self.select_pivot(pivot);
            if row != pivot {
                swap_rows(&mut self.upper, stride, pivot, row, n);
                self.pivot_cols.swap(pivot, row);
            }
            let start = pivot * stride;
            let (top, below) = self.upper[..n * stride].split_at_mut(start + stride);
            let u = &mut top[start..start + n];
            let diagonal = u[pivot];
            if diagonal.abs() < LU_EPS {
                return Some(false);
            }
            if !diagonal.is_finite() {
                return None;
            }
            u[pivot] = 1.;
            if diagonal != 1. {
                let reciprocal = SplitExtended::new(load(1.) / load(diagonal));
                for value in u.iter_mut() {
                    *value = reciprocal.mul_to_double(*value);
                    if !value.is_finite() {
                        return None;
                    }
                }
            }
            // Restore the original column order before any dot products.
            // A negative pivot also flips the sign of implicit zeroes.
            let left = &mut self.left[start..start + n];
            left.fill(0.0_f64.copysign(diagonal));
            for (&col, &value) in self.pivot_cols.iter().zip(&u[..=pivot]) {
                left[col] = value;
            }
            for dst in below.chunks_exact_mut(stride).rev() {
                let factor = dst[pivot];
                dst[pivot] = 0.;
                if factor != 0. {
                    let (_, finite) =
                        super::scaled_row_update_ex::<true, false>(&mut dst[..n], u, factor);
                    if !finite {
                        return None;
                    }
                }
            }
            u[..pivot].fill(0.);
            u[pivot] = 1.;
        }
        Some(true)
    }

    // Small systems avoid permutation bookkeeping. Rebuild here as well
    // if a non-finite value could invalidate an implicit zero (0 * inf).
    fn rebuild_dense(&mut self, matrix: &super::FlatMatrix, active: &[usize]) -> bool {
        self.load_upper(matrix, active);
        let n = self.size;
        let stride = self.stride;
        for i in 0..n {
            let left = &mut self.left[i * stride..i * stride + n];
            left.fill(0.);
            left[i] = 1.;
        }
        for pivot in 0..n {
            let row = self.select_pivot(pivot);
            if row != pivot {
                swap_rows(&mut self.upper, stride, pivot, row, n);
                swap_rows(&mut self.left, stride, pivot, row, n);
            }
            if !self.normalize(pivot, false) {
                return false;
            }
            for row in (pivot + 1..n).rev() {
                let factor = self.upper[row * stride + pivot];
                if factor != 0. {
                    self.eliminate(pivot, row, factor);
                }
            }
        }
        true
    }

    fn normalize(&mut self, row: usize, left: bool) -> bool {
        let stride = self.stride;
        let base = row * stride;
        let diagonal = if left {
            self.left[base + row]
        } else {
            self.upper[base + row]
        };
        if diagonal.abs() < LU_EPS {
            return false;
        }
        let diag_finite = diagonal.is_finite();
        let diag_neg = diagonal.is_sign_negative();
        if diagonal.to_bits() == 1.0_f64.to_bits() && self.left_finite {
            if left {
                self.left[base + row] = 1.;
                return true;
            }
            if self.upper[base + row + 1..base + self.size]
                .iter()
                .all(|v| v.is_finite())
            {
                self.upper[base + row] = 1.;
                return true;
            }
        }
        let reciprocal = SplitExtended::new(load(1.) / load(diagonal));
        let mut l_finite = true;
        if diag_finite && !diag_neg {
            for value in &mut self.left[base..base + self.size] {
                if *value != 0. {
                    let scaled = reciprocal.mul_to_double(*value);
                    l_finite &= scaled.is_finite();
                    *value = scaled;
                }
            }
        } else if diag_finite {
            for value in &mut self.left[base..base + self.size] {
                if *value == 0. {
                    *value = -*value;
                } else {
                    let scaled = reciprocal.mul_to_double(*value);
                    l_finite &= scaled.is_finite();
                    *value = scaled;
                }
            }
        } else {
            for value in &mut self.left[base..base + self.size] {
                let scaled = reciprocal.mul_to_double(*value);
                l_finite &= scaled.is_finite();
                *value = scaled;
            }
        }
        self.left_finite &= l_finite;
        if left {
            self.left[base + row] = 1.;
        } else {
            self.upper[base + row] = 1.;
            if diag_finite && !diag_neg {
                for value in &mut self.upper[base + row + 1..base + self.size] {
                    if *value != 0. {
                        *value = reciprocal.mul_to_double(*value);
                    }
                }
            } else if diag_finite {
                for value in &mut self.upper[base + row + 1..base + self.size] {
                    if *value == 0. {
                        *value = -*value;
                    } else {
                        *value = reciprocal.mul_to_double(*value);
                    }
                }
            } else {
                for value in &mut self.upper[base + row + 1..base + self.size] {
                    *value = reciprocal.mul_to_double(*value);
                }
            }
        }
        true
    }

    fn eliminate(&mut self, from: usize, to: usize, factor: f64) {
        let stride = self.stride;
        self.upper[to * stride + from] = 0.;
        subtract_row(
            &mut self.upper,
            stride,
            from,
            to,
            from + 1,
            self.size,
            factor,
        );
        let (_, finite) = subtract_row(&mut self.left, stride, from, to, 0, self.size, factor);
        self.left_finite &= finite;
    }

    fn add(&mut self, matrix: &super::FlatMatrix, active: &[usize]) -> bool {
        let row = self.size;
        let stride = self.stride;
        let index = active[row];
        let src_row = &matrix[index];
        let mut row_has_neg_zero = false;
        let mut col_finite = true;
        self.rhs_nz.clear();
        for j in (0..row).rev() {
            let v = matrix[active[j]][index];
            col_finite &= v.is_finite();
            if v != 0. {
                self.rhs_nz.push((j, v));
            }
        }
        let sparse_col = col_finite && self.left_finite;
        for (i, &other) in active[..row].iter().enumerate() {
            let l_i = &self.left[i * stride..i * stride + row];
            self.upper[i * stride + row] = if sparse_col {
                dot_sparse_reversed(l_i, &self.rhs_nz)
            } else {
                dot_reversed(l_i, col_finite, |j| matrix[active[j]][index])
            };
            let val = src_row[other];
            row_has_neg_zero |= val.to_bits() == (-0.0_f64).to_bits();
            self.upper[row * stride + i] = val;
            self.left[i * stride + row] = 0.;
            self.left[row * stride + i] = 0.;
        }
        self.left[row * stride + row] = 1.;
        let diag = src_row[index];
        row_has_neg_zero |= diag.to_bits() == (-0.0_f64).to_bits();
        self.upper[row * stride + row] = diag;
        self.size += 1;
        for pivot in 0..row {
            let factor = self.upper[row * stride + pivot];
            if factor == 0. && !row_has_neg_zero {
                self.upper[row * stride + pivot] = 0.;
                continue;
            }
            self.eliminate(pivot, row, factor);
            row_has_neg_zero = true;
        }
        self.normalize(row, false)
    }

    fn remove(&mut self, column: usize) -> bool {
        // Move the released variable to the last column, then remove its
        // influence from the retained rows of the factorization.
        let last = self.size - 1;
        let stride = self.stride;
        for row in 0..self.size {
            let base = row * stride;
            self.left.swap(base + column, base + last);
            self.upper.swap(base + column, base + last);
        }
        if column != last {
            for row in (column + 1..last).rev() {
                let factor = self.upper[row * stride + column];
                // decrement_l_u skips zero factors (0x10035d45–0x10035d64).
                if factor < 0. || factor > 0. {
                    let (_, finite) =
                        subtract_row(&mut self.left, stride, last, row, 0, self.size, factor);
                    self.left_finite &= finite;
                }
                self.upper[row * stride + column] = 0.;
            }
            if !self.normalize(column, false) {
                let (_, finite) =
                    subtract_row(&mut self.left, stride, last, column, 0, self.size, -1.);
                self.left_finite &= finite;
                self.upper[column * stride + column] = 1.;
            }
            for row in column..last {
                let factor = self.upper[last * stride + row];
                if factor < 0. || factor > 0. {
                    self.eliminate(row, last, factor);
                }
            }
        }
        if !self.normalize(last, true) {
            return false;
        }
        for row in (0..last).rev() {
            let factor = self.left[row * stride + last];
            // 0x10035e45 skips an equal or unordered factor. On an update,
            // subtract_row_L clears the released column to +0 (0x10035acf).
            if factor < 0. || factor > 0. {
                let (_, finite) =
                    subtract_row(&mut self.left, stride, last, row, 0, self.size, factor);
                self.left_finite &= finite;
                self.left[row * stride + last] = 0.;
            }
        }
        self.size = last;
        true
    }

    fn solve(&mut self, rhs: &[f64], result: &mut [f64]) {
        let size = self.size;
        let stride = self.stride;
        let mut rhs_finite = true;
        self.rhs_nz.clear();
        for j in (0..size).rev() {
            let v = rhs[j];
            rhs_finite &= v.is_finite();
            if v != 0. {
                self.rhs_nz.push((j, v));
            }
        }
        if rhs_finite && self.left_finite {
            for i in 0..size {
                let row = &self.left[i * stride..i * stride + size];
                result[i] = dot_sparse_reversed(row, &self.rhs_nz);
            }
        } else {
            for i in 0..size {
                let row = &self.left[i * stride..i * stride + size];
                result[i] = dot_reversed(row, rhs_finite, |j| rhs[j]);
            }
        }
        for i in (0..size).rev() {
            let u_tail = &self.upper_row(i)[i + 1..size];
            let r_tail = &result[i + 1..size];
            let mut dot = CertifiedDot::new();
            for (&a, &x) in u_tail.iter().zip(r_tail).rev() {
                dot.push(a, x);
            }
            result[i] = dot.finish_sub_from_double(result[i]).unwrap_or_else(|| {
                let sum = u_tail
                    .iter()
                    .zip(r_tail)
                    .rev()
                    .fold(load(0.), |sum, (&a, &x)| {
                        super::accumulate_product(sum, a, x)
                    });
                store_double(load(result[i]) - sum)
            });
        }
    }
}

/// Exact reversed dot product when both `row` and all entries of `values` are finite
/// and `values_nz` lists `(col, value)` for all nonzero entries in descending `col` order.
#[inline]
fn dot_sparse_reversed(row: &[f64], values_nz: &[(usize, f64)]) -> f64 {
    if values_nz.len() <= 4096 {
        let mut sum = 0.0_f64;
        let mut err = 0.0_f64;
        let mut abs_acc = 0.0_f64;
        let mut ok = true;
        let mut nonzero = false;
        for &(col, v) in values_nz {
            let a = row[col];
            if a == 0. {
                continue;
            }
            let p = a * v;
            let p_abs = p.abs();
            if !(p_abs >= 2.0_f64.powi(-963) && p_abs < f64::INFINITY) {
                ok = false;
                break;
            }
            let e = crate::numerics::two_prod_err(a, v, p);
            let s = sum + p;
            let w = s - sum;
            let s_err = (sum - (s - w)) + (p - w);
            err += s_err + e;
            sum = s;
            abs_acc += p_abs + s.abs();
            nonzero = true;
        }
        if ok {
            if !nonzero {
                return 0.0;
            }
            if let Some(val) =
                crate::numerics::certify_double_sum(sum, err, abs_acc * 2.0_f64.powi(-63))
            {
                return val;
            }
        }
    }
    dot_sparse_reversed_slow(row, values_nz)
}

#[cold]
#[inline(never)]
fn dot_sparse_reversed_slow(row: &[f64], values_nz: &[(usize, f64)]) -> f64 {
    store_double(values_nz.iter().fold(load(0.), |sum, &(col, v)| {
        let a = row[col];
        if a == 0. {
            sum
        } else {
            super::accumulate_product(sum, a, v)
        }
    }))
}

fn dot_reversed(row: &[f64], values_finite: bool, values: impl Fn(usize) -> f64) -> f64 {
    let mut dot = CertifiedDot::new();
    if values_finite {
        for (i, &a) in row.iter().enumerate().rev() {
            if a != 0. {
                dot.push(a, values(i));
            }
        }
    } else {
        for (i, &a) in row.iter().enumerate().rev() {
            dot.push(a, values(i));
        }
    }
    dot.finish_double().unwrap_or_else(|| {
        store_double(row.iter().enumerate().rev().fold(load(0.), |sum, (i, &a)| {
            super::accumulate_product(sum, a, values(i))
        }))
    })
}

#[derive(Default)]
pub(in crate::world) struct Scratch {
    set: ActiveSet,
    basis: Basis,
    x: Vec<f64>,
    residual: Vec<f64>,
    work: Vec<f64>,
    seen: Vec<bool>,
    elim: super::ElimScratch,
}

pub(super) fn solve<'a>(
    matrix: &super::FlatMatrix,
    desired: &[f64],
    prior: &[usize],
    scratch: &'a mut Scratch,
) -> Option<&'a [f64]> {
    let Scratch {
        set,
        basis,
        x,
        residual,
        work,
        seen,
        elim,
    } = scratch;
    let n = desired.len();
    seen.resize(n, false);
    seen.fill(false);
    let order = &mut set.order;
    order.clear();
    for &i in prior {
        order.push(i);
        seen[i] = true;
    }
    for i in 0..n {
        if !seen[i] {
            order.push(i);
        }
    }
    let mut active = prior.len();
    basis.grow(n);
    x.resize(n, 0.);
    x.fill(0.);
    residual.clear();
    residual.extend(desired.iter().map(|v| -v));
    // The native solver takes its direction and LU buffers from the
    // environment scratch arena (alloc_memory, 0x10034420). Rebuild
    // and add initialize the active basis, and each pivot writes its work.
    work.resize(4 * n, 0.);
    let (rhs, work) = work.split_at_mut(n);
    let (linear, work) = work.split_at_mut(n);
    let (dx, dw) = work.split_at_mut(n);
    if basis.rebuild(matrix, &order[..active]) {
        while active > 0 {
            for (value, &id) in rhs.iter_mut().zip(&order[..active]) {
                *value = desired[id];
            }
            let result = &mut linear[..active];
            basis.solve(rhs, result);
            // A negative warm pressure releases the last such variable.
            // Keep the reduced basis and retry with the new active order.
            if let Some(column) = result.iter().rposition(|&value| value < 0.) {
                active -= 1;
                order.swap(column, active);
                if !basis.remove(column) {
                    // startup_setup clears both vectors if a warm release
                    // fails to downgrade its LU factorization (0x100354a1).
                    active = 0;
                    basis.size = 0;
                    residual.fill(0.);
                }
                continue;
            }
            for (&i, &value) in order[..active].iter().zip(result.iter()) {
                x[i] = value;
            }
            setup_residuals(matrix, desired, x, residual, order, active);
            break;
        }
    } else {
        active = 0;
        basis.size = 0;
    }
    set.active = active;
    set.ignored = active;
    set.permutation = [0; 4];
    set.basis_state = BasisState::Ready;
    let mut changed = false;
    let mut steps = 0;
    let mut zero_steps = 0;
    let mut stability_countdown = STABILITY_INTERVAL;
    let mut restart_requested = false;
    loop {
        // solve_lc counts physical steps and restart attempts. The original
        // re-enters after the stability check when a direction requests setup.
        if !restart_requested {
            steps += usize::from(changed);
            if steps > MAX_STEPS {
                return None;
            }
            if stability_countdown == 0 {
                restart_requested = !set.is_stable(matrix, desired, x, residual);
                stability_countdown = STABILITY_INTERVAL;
            } else {
                stability_countdown -= 1;
            }
        }
        if restart_requested {
            steps += 1;
            if steps > MAX_STEPS {
                return None;
            }
            set.restart(basis, matrix, desired, x, residual, (rhs, linear, elim))?;
            zero_steps = 0;
            stability_countdown = STABILITY_INTERVAL;
            restart_requested = false;
        }
        if set.ignored >= n {
            return Some(x);
        }
        match set.basis_state {
            BasisState::RebuildAfterStep if changed => {
                set.permute();
                if basis.rebuild(matrix, &set.order[..set.active]) {
                    set.basis_state = BasisState::Ready;
                }
            }
            BasisState::UseGaussian => set.basis_state = BasisState::RebuildAfterStep,
            _ => (),
        }

        let current = set.order[set.ignored];
        let mut bound = set.ignored;
        if residual[current] <= -EPS {
            let direction = &mut linear[..set.active];
            if set.basis_state == BasisState::Ready {
                for (value, &id) in rhs.iter_mut().zip(&set.order[..set.active]) {
                    *value = -matrix[id][current];
                }
                basis.solve(rhs, direction);
            } else {
                for (value, row) in rhs.iter_mut().zip(matrix.rows()) {
                    *value = -row[current];
                }
                let Some(result) =
                    super::eliminate_active(matrix, rhs, &set.order[..set.active], EPS, elim)
                else {
                    restart_requested = true;
                    continue;
                };
                direction.copy_from_slice(result);
            }
            dx.fill(0.);
            let mut dx_all_finite = true;
            for (&id, &value) in set.order[..set.active].iter().zip(direction.iter()) {
                dx[id] = value;
                dx_all_finite &= value.is_finite();
            }
            dw.fill(0.);
            for &id in &set.order[set.active..] {
                let row = &matrix[id];
                let certified =
                    if let Some(cols) = matrix.nonzero_cols(id).filter(|_| dx_all_finite) {
                        let mut dot = CertifiedDot::new();
                        for &col in cols {
                            dot.push(row[col], dx[col]);
                        }
                        dot.add_scalar(row[current]);
                        dot.finish_double_unordered()
                    } else {
                        let mut dot = CertifiedDot::new();
                        for (&i, &d) in set.order[..set.active].iter().zip(direction.iter()) {
                            dot.push(row[i], d);
                        }
                        dot.add_scalar(row[current]);
                        dot.finish_double()
                    };
                dw[id] = certified.unwrap_or_else(|| {
                    let sum = set.order[..set.active]
                        .iter()
                        .fold(load(0.), |sum, &i| sum + (load(row[i]) * load(dx[i])));
                    store_double(sum + load(row[current]))
                });
            }
            dx[current] = 1.;
            let mut step = if load(-residual[current]) < (load(dw[current]) * load(MAX_STEP)) {
                div_to_double(-residual[current], dw[current])
            } else {
                bound = n;
                NO_BOUND_STEP
            };
            let mut remove_negligible = false;
            for (i, &id) in set.order[..set.active].iter().enumerate() {
                if dx[id] >= -EPS {
                    continue;
                }
                if x[id] >= EPS && step.is_finite() && x[id].is_finite() && dx[id].is_finite() {
                    let thresh = (-dx[id]) * (step + EPS) * (1. + 1e-12);
                    if thresh.is_finite() && x[id] > thresh {
                        continue;
                    }
                }
                // FDIVR keeps the candidate in x87 through both comparisons.
                // Only the selected step is stored (0x10034c6b–0x10034ca2).
                let local = -(load(x[id]) / load(dx[id]));
                if local.abs() < load(EPS) && x[id] < EPS {
                    step = store_double(local);
                    bound = i;
                    remove_negligible = true;
                    break;
                }
                if local < (load(step) + load(EPS)) {
                    step = store_double(local);
                    bound = i;
                }
            }
            if !remove_negligible {
                for (i, &id) in set
                    .order
                    .iter()
                    .enumerate()
                    .take(set.ignored)
                    .skip(set.active)
                {
                    if dw[id] >= -EPS {
                        continue;
                    }
                    if step >= 2. * EPS
                        && step.is_finite()
                        && residual[id].is_finite()
                        && dw[id].is_finite()
                    {
                        let thresh = (-dw[id]) * (step - EPS) * (1. + 1e-12);
                        if thresh.is_finite() && residual[id] > thresh {
                            continue;
                        }
                    }
                    // The inactive bound also compares before its FSTP m64
                    // (0x10034cd9–0x10034cf1).
                    let local = -(load(residual[id]) / load(dw[id]));
                    if local < (load(step) - load(EPS)) {
                        step = store_double(local);
                        bound = i;
                    }
                }
                if step < 0. {
                    step = 0.;
                }
            }
            if bound == n || !step.is_finite() {
                return None;
            }
            // solve_lc enters full_setup on an overlong step or too many
            // consecutive near-zero steps (0x10034d36–0x10034d8d).
            if step > MAX_STEP {
                restart_requested = true;
                continue;
            }
            if step < EPS {
                zero_steps += 1;
                if zero_steps > (n >> 1) + 2 {
                    restart_requested = true;
                    continue;
                }
            } else {
                zero_steps = 0;
            }
            // update_step_vars loads the stored step once and uses FMUL,
            // FADD and FSTP m64 for both vectors (0x10034f4d–0x10034f7b).
            super::scaled_row_update::<false>(&mut x[..n], &dx[..n], step);
            super::scaled_row_update::<false>(&mut residual[..n], &dw[..n], step);
            for &id in &set.order[..set.active] {
                if x[id] < 0. {
                    x[id] = 0.;
                }
            }
            for &id in &set.order[set.active..set.ignored] {
                if residual[id] < 0. {
                    residual[id] = 0.;
                }
            }
            changed = true;
            if bound < set.active {
                x[set.order[bound]] = 0.;
                set.active -= 1;
                set.order.swap(bound, set.active);
                if set.basis_state == BasisState::Ready && !basis.remove(bound) {
                    set.basis_state = BasisState::UseGaussian;
                }
                continue;
            }
            if bound < set.ignored && step <= EPS {
                residual[set.order[bound]] = 0.;
                set.order.swap(set.active, bound);
                set.active += 1;
                if set.basis_state == BasisState::Ready
                    && !basis.add(matrix, &set.order[..set.active])
                {
                    set.basis_state = BasisState::UseGaussian;
                }
                continue;
            }
        } else if residual[current] >= EPS || x[current].abs() < EPS {
            changed = false;
            x[current] = 0.;
            if residual[current] < 0. {
                residual[current] = 0.;
            }
            set.ignored += 1;
            if set.ignored == n {
                stability_countdown = 0;
            }
            continue;
        }
        let mut i = 0;
        while i < set.active {
            if x[set.order[i]] < EPS {
                x[set.order[i]] = 0.;
                set.active -= 1;
                set.order.swap(i, set.active);
                if set.basis_state == BasisState::Ready && !basis.remove(i) {
                    set.basis_state = BasisState::UseGaussian;
                }
            } else {
                i += 1;
            }
        }
        residual[set.order[bound]] = 0.;
        if bound == set.ignored && x[set.order[bound]] < 0. {
            x[set.order[bound]] = 0.;
        }
        set.order.swap(set.active, bound);
        set.active += 1;
        if bound == set.ignored {
            set.ignored += 1;
        }
        if set.ignored == n {
            stability_countdown = 0;
        } else if set.basis_state == BasisState::Ready
            && !basis.add(matrix, &set.order[..set.active])
        {
            set.basis_state = BasisState::UseGaussian;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_basis_matches_dense_after_pivoting_and_reuse() {
        let mut packed = Basis::default();
        let mut dense = Basis::default();
        for n in [24, 6, 31, 7] {
            let stride = n + 3;
            let active: Vec<_> = (1..=n).rev().collect();
            let mut matrix = super::super::FlatMatrix::default();
            matrix.resize_zero(stride);
            // Shift the dominant column to force row swaps. Negative
            // pivots also test the signs of the implicit identity entries.
            for (i, &row) in active.iter().enumerate() {
                for (j, &col) in active.iter().enumerate() {
                    matrix[row][col] = if j == (i + 1) % n {
                        if i % 2 == 0 { -4. } else { 4. }
                    } else if (i + j) % 3 == 0 {
                        -0.
                    } else {
                        (i * 3 + j) as f64 / 1021.
                    };
                }
            }
            packed.grow(stride);
            dense.grow(stride);
            packed.size = n;
            dense.size = n;
            assert_eq!(packed.rebuild_packed(&matrix, &active), Some(true));
            assert!(dense.rebuild_dense(&matrix, &active));
            for i in 0..n {
                for j in 0..n {
                    let k = i * stride + j;
                    assert_eq!(packed.left[k].to_bits(), dense.left[k].to_bits());
                    if j >= i {
                        assert_eq!(packed.upper[k].to_bits(), dense.upper[k].to_bits());
                    }
                }
            }
            let rhs: Vec<_> = (1..=n).map(|i| 1. / i as f64).collect();
            let mut a = vec![0.; n];
            let mut b = vec![0.; n];
            packed.solve(&rhs, &mut a);
            dense.solve(&rhs, &mut b);
            assert!(a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits()));
        }
    }

    #[test]
    fn packed_basis_distinguishes_a_singular_pivot_from_overflow() {
        let mut basis = Basis::default();
        let mut matrix = super::super::FlatMatrix::default();
        let active = [0, 1, 2, 3, 4, 5];
        basis.grow(active.len());
        basis.size = active.len();
        matrix.resize_zero(active.len());
        assert_eq!(basis.rebuild_packed(&matrix, &active), Some(false));
        matrix[0][0] = 0.5;
        matrix[0][1] = f64::MAX;
        assert_eq!(basis.rebuild_packed(&matrix, &active), None);
    }

    #[test]
    fn removing_lu_column_skips_original_zero_rows() {
        let mut basis = Basis {
            left: vec![1., -0., -0., 0.5, 2., 0.25, 0.5, 0.25, 2.],
            upper: vec![1., 0., 0., 0., 1., 0., 0., 0., 1.],
            stride: 3,
            size: 3,
            ..Default::default()
        };
        assert!(basis.remove(2));
        assert_eq!(basis.size, 2);
        assert_eq!(basis.left[1].to_bits(), (-0.0_f64).to_bits());
        assert_eq!(basis.left[2].to_bits(), (-0.0_f64).to_bits());
        assert_eq!(&basis.left[3..6], [0.4375, 1.96875, 0.]);
        assert_eq!(basis.left[5].to_bits(), 0);
    }

    #[test]
    fn row_updates_preserve_x87_zero_products_and_nonfinite_values() {
        let values = [
            0.,
            -0.,
            1.,
            -1.,
            f64::MAX,
            f64::MIN,
            f64::from_bits(1),
            -f64::from_bits(1),
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::from_bits(0x7ff0_0000_0000_0001),
            f64::from_bits(0xfff8_0000_0000_0002),
        ];
        let stride = values.len();
        for factor in values {
            for original in values {
                let mut matrix = Vec::with_capacity(2 * stride);
                matrix.extend_from_slice(&values);
                matrix.resize(2 * stride, original);
                subtract_row(&mut matrix, stride, 0, 1, 0, stride, factor);
                for (source, actual) in values.into_iter().zip(&matrix[stride..2 * stride]) {
                    let expected = store_double(load(original) - load(source) * load(factor));
                    assert_eq!(actual.to_bits(), expected.to_bits());
                }
            }
        }
    }
}
