//! Incremental active-set pressure solve for changes in the contact basis.
use crate::numerics::{load, store_double};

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
            self.order.swap(self.ignored + 1 + *c, self.ignored + 1 + *d);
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
        workspace: (&mut [f64], &mut [f64]),
    ) -> Option<()> {
        let (rhs, linear) = workspace;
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
                result.copy_from_slice(&super::eliminate(
                    matrix,
                    desired,
                    &self.order[..self.active],
                    EPS,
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

    fn is_stable(&self, matrix: &super::FlatMatrix, desired: &[f64], x: &[f64], residual: &[f64]) -> bool {
        // The stability check accumulates from the last column and stores
        // the residual after FSUB (0x10034340–0x10034385). The subsequent
        // comparison of inactive residuals keeps its subtraction in x87.
        let epsilon = load(STABILITY_EPS);
        self.order.iter().enumerate().all(|(i, &id)| {
            let response = matrix[id].iter().zip(x).rev().fold(load(0.), |sum, (&a, &v)| {
                super::accumulate_product(sum, a, v)
            });
            let stored = store_double(response - load(desired[id]));
            let error = if i < self.active {
                load(stored)
            } else {
                load(stored) - load(residual[id])
            };
            !matches!(error.abs().partial_cmp(&epsilon), Some(std::cmp::Ordering::Greater))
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
    for &id in &order[active..] {
        let response = matrix[id].iter().zip(x).fold(load(0.), |sum, (&a, &v)| {
            super::accumulate_product(sum, a, v)
        });
        residual[id] = store_double(load(store_double(response)) - load(desired[id]));
    }
}

// Left records the row operations. Upper has a unit diagonal.
#[derive(Default)]
struct Basis {
    left: Vec<Vec<f64>>,
    upper: Vec<Vec<f64>>,
    size: usize,
}

fn subtract_row(
    matrix: &mut [Vec<f64>],
    from: usize,
    to: usize,
    start: usize,
    n: usize,
    factor: f64,
) {
    let [source, target] = matrix.get_disjoint_mut([from, to]).unwrap();
    let factor_wide = load(factor);
    for (&source, target) in source[start..n].iter().zip(&mut target[start..n]) {
        *target = super::scaled_entry::<true>(*target, source, factor, factor_wide);
    }
}

impl Basis {
    fn grow(&mut self, capacity: usize) {
        if self.left.len() < capacity {
            for matrix in [&mut self.left, &mut self.upper] {
                matrix.resize_with(capacity, Vec::new);
                for row in matrix {
                    row.resize(capacity, 0.);
                }
            }
        }
    }

    fn rebuild(&mut self, matrix: &super::FlatMatrix, active: &[usize]) -> bool {
        self.size = active.len();
        for (i, &row) in active.iter().enumerate() {
            for (j, &col) in active.iter().enumerate() {
                self.left[i][j] = if i == j { 1. } else { 0. };
                self.upper[i][j] = matrix[row][col];
            }
        }
        for pivot in 0..self.size {
            let row = (pivot + 1..self.size).rev().fold(pivot, |best, row| {
                if self.upper[row][pivot].abs() > self.upper[best][pivot].abs() {
                    row
                } else {
                    best
                }
            });
            if row != pivot {
                self.upper.swap(pivot, row);
                self.left.swap(pivot, row);
            }
            if !self.normalize(pivot, false) {
                return false;
            }
            for row in (pivot + 1..self.size).rev() {
                let factor = self.upper[row][pivot];
                if factor != 0. {
                    self.eliminate(pivot, row, factor);
                }
            }
        }
        true
    }

    fn normalize(&mut self, row: usize, left: bool) -> bool {
        let diagonal = if left {
            self.left[row][row]
        } else {
            self.upper[row][row]
        };
        if diagonal.abs() < LU_EPS {
            return false;
        }
        let reciprocal = load(1.) / load(diagonal);
        for value in &mut self.left[row][..self.size] {
            *value = store_double(load(*value) * reciprocal);
        }
        if left {
            self.left[row][row] = 1.;
        } else {
            self.upper[row][row] = 1.;
            for value in &mut self.upper[row][row + 1..self.size] {
                *value = store_double(load(*value) * reciprocal);
            }
        }
        true
    }

    fn eliminate(&mut self, from: usize, to: usize, factor: f64) {
        self.upper[to][from] = 0.;
        subtract_row(&mut self.upper, from, to, from + 1, self.size, factor);
        subtract_row(&mut self.left, from, to, 0, self.size, factor);
    }

    fn add(&mut self, matrix: &super::FlatMatrix, active: &[usize]) -> bool {
        let row = self.size;
        let index = active[row];
        for (i, &other) in active[..row].iter().enumerate() {
            self.upper[i][row] = dot_reversed(&self.left[i][..row], |j| matrix[active[j]][index]);
            self.upper[row][i] = matrix[index][other];
            self.left[i][row] = 0.;
            self.left[row][i] = 0.;
        }
        self.left[row][row] = 1.;
        self.upper[row][row] = matrix[index][index];
        self.size += 1;
        for pivot in 0..row {
            self.eliminate(pivot, row, self.upper[row][pivot]);
        }
        self.normalize(row, false)
    }

    fn remove(&mut self, column: usize) -> bool {
        // Move the released variable to the last column, then remove its
        // influence from the retained rows of the factorization.
        let last = self.size - 1;
        for row in 0..self.size {
            self.left[row].swap(column, last);
            self.upper[row].swap(column, last);
        }
        if column != last {
            for row in (column + 1..last).rev() {
                let factor = self.upper[row][column];
                // decrement_l_u skips zero factors (0x10035d45–0x10035d64).
                if factor < 0. || factor > 0. {
                    subtract_row(&mut self.left, last, row, 0, self.size, factor);
                }
                self.upper[row][column] = 0.;
            }
            if !self.normalize(column, false) {
                subtract_row(&mut self.left, last, column, 0, self.size, -1.);
                self.upper[column][column] = 1.;
            }
            for row in column..last {
                let factor = self.upper[last][row];
                if factor < 0. || factor > 0. {
                    self.eliminate(row, last, factor);
                }
            }
        }
        if !self.normalize(last, true) {
            return false;
        }
        for row in (0..last).rev() {
            let factor = self.left[row][last];
            // 0x10035e45 skips an equal or unordered factor. On an update,
            // subtract_row_L clears the released column to +0 (0x10035acf).
            if factor < 0. || factor > 0. {
                subtract_row(&mut self.left, last, row, 0, self.size, factor);
                self.left[row][last] = 0.;
            }
        }
        self.size = last;
        true
    }

    fn solve(&self, rhs: &[f64], result: &mut [f64]) {
        for (row, value) in self.left[..self.size].iter().zip(result.iter_mut()) {
            *value = dot_reversed(&row[..self.size], |i| rhs[i]);
        }
        for i in (0..self.size).rev() {
            let sum = self.upper[i][i + 1..self.size]
                .iter()
                .zip(&result[i + 1..self.size])
                .rev()
                .fold(load(0.), |sum, (&a, &x)| {
                    super::accumulate_product(sum, a, x)
                });
            result[i] = store_double(load(result[i]) - sum);
        }
    }
}

fn dot_reversed(row: &[f64], values: impl Fn(usize) -> f64) -> f64 {
    store_double(row.iter().enumerate().rev().fold(load(0.), |sum, (i, &a)| {
        super::accumulate_product(sum, a, values(i))
    }))
}

#[derive(Default)]
pub(in crate::world) struct Scratch {
    set: ActiveSet,
    basis: Basis,
    x: Vec<f64>,
    residual: Vec<f64>,
    work: Vec<f64>,
}

pub(super) fn solve<'a>(
    matrix: &super::FlatMatrix,
    desired: &[f64],
    prior: &[usize],
    scratch: &'a mut Scratch,
) -> Option<&'a [f64]> {
    let Scratch { set, basis, x, residual, work } = scratch;
    let n = desired.len();
    let order = &mut set.order;
    order.clear();
    order.extend_from_slice(prior);
    order.extend((0..n).filter(|i| !prior.contains(i)));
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
            set.restart(basis, matrix, desired, x, residual, (rhs, linear))?;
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
                let Some(result) = super::eliminate(matrix, rhs, &set.order[..set.active], EPS)
                else {
                    restart_requested = true;
                    continue;
                };
                direction.copy_from_slice(&result);
            }
            dx.fill(0.);
            for (&id, &value) in set.order[..set.active].iter().zip(direction.iter()) {
                dx[id] = value;
            }
            dx[current] = 1.;
            dw.fill(0.);
            for &id in &set.order[set.active..] {
                let sum = set.order[..set.active].iter().fold(load(0.), |sum, &i| {
                    sum + (load(matrix[id][i]) * load(dx[i]))
                });
                dw[id] = store_double(sum + load(matrix[id][current]));
            }
            let mut step = if load(-residual[current]) < (load(dw[current]) * load(MAX_STEP))
            {
                store_double(load(-residual[current]) / load(dw[current]))
            } else {
                bound = n;
                NO_BOUND_STEP
            };
            let mut remove_negligible = false;
            for (i, &id) in set.order[..set.active].iter().enumerate() {
                if dx[id] >= -EPS {
                    continue;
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
                for (i, &id) in set.order.iter().enumerate().take(set.ignored).skip(set.active) {
                    if dw[id] >= -EPS {
                        continue;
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
            let step_wide = load(step);
            for i in 0..n {
                x[i] = super::scaled_entry::<false>(x[i], dx[i], step, step_wide);
                residual[i] = super::scaled_entry::<false>(residual[i], dw[i], step, step_wide);
            }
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
                if set.basis_state == BasisState::Ready && !basis.add(matrix, &set.order[..set.active]) {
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
        } else if set.basis_state == BasisState::Ready && !basis.add(matrix, &set.order[..set.active]) {
            set.basis_state = BasisState::UseGaussian;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_lu_column_skips_original_zero_rows() {
        let identity = vec![vec![1., 0., 0.], vec![0., 1., 0.], vec![0., 0., 1.]];
        let mut basis = Basis {
            left: vec![vec![1., -0., -0.], vec![0.5, 2., 0.25], vec![0.5, 0.25, 2.]],
            upper: identity,
            size: 3,
        };
        assert!(basis.remove(2));
        assert_eq!(basis.size, 2);
        assert_eq!(basis.left[0][1].to_bits(), (-0.0_f64).to_bits());
        assert_eq!(basis.left[0][2].to_bits(), (-0.0_f64).to_bits());
        assert_eq!(basis.left[1], [0.4375, 1.96875, 0.]);
        assert_eq!(basis.left[1][2].to_bits(), 0);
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
        for factor in values {
            for original in values {
                let mut matrix = [values.to_vec(), vec![original; values.len()]];
                subtract_row(&mut matrix, 0, 1, 0, values.len(), factor);
                for (source, actual) in values.into_iter().zip(&matrix[1]) {
                    let expected = store_double(load(original) - load(source) * load(factor));
                    assert_eq!(actual.to_bits(), expected.to_bits());
                }
            }
        }
    }
}
