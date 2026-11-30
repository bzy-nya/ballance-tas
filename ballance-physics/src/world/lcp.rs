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

    pub(super) fn normalize_and_index(&mut self, scale: SplitExtended) {
        let n = self.stride;
        let build = n >= 8;
        if build {
            self.row_nz_offsets.clear();
            self.row_nz_cols.clear();
            self.row_nz_offsets.reserve(n + 1);
            self.row_nz_offsets.push(0);
        }
        for r in 0..n {
            let row = &mut self.data[r * n..(r + 1) * n];
            for (c, v) in row.iter_mut().enumerate() {
                if *v != 0. {
                    let scaled = scale.mul_to_double(*v);
                    *v = scaled;
                    if build && scaled != 0. {
                        self.row_nz_cols.push(c);
                    }
                }
            }
            if build {
                self.row_nz_offsets.push(self.row_nz_cols.len());
            }
        }
        self.has_sparsity = build;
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

#[derive(Default)]
pub(super) struct WarmPressureScratch {
    matrix: Vec<f64>,
    rhs: Vec<f64>,
    result: Vec<f64>,
    is_active: Vec<bool>,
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
    // The native solve uses the environment arena for the active matrix
    // and both vectors (0x10036316–0x10036399).
    let impulses = eliminate_active(a, b, active, MATRIX_EPS, &mut scratch.matrix, &mut scratch.rhs)?;
    let minimum = mul(load(f64::from(0.01_f32)), load(f64::from(gravity)));
    let n = b.len();
    let result = &mut scratch.result;
    result.resize(n, 0.);
    result.fill(0.);
    let is_active = &mut scratch.is_active;
    is_active.resize(n, false);
    is_active.fill(false);
    for (&index, &impulse) in active.iter().zip(impulses) {
        let inverse_mass = load(f64::from(inverse_mass(index)));
        let velocity_change = mul(mul(inverse_mass, load(impulse_scale)), load(impulse));
        if !impulse.is_finite() || velocity_change < minimum {
            return None;
        }
        result[index] = impulse;
        is_active[index] = true;
    }
    // The native warm solve tolerates an inactive row's residual in
    // proportion to its requested velocity (0x10033d80).
    for (index, row) in a.rows().enumerate().take(n) {
        if is_active[index] {
            continue;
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
        dot.push(b[index].abs(), f64::from(1e-5_f32));
        dot.add_scalar(-b[index]);
        let failed = dot.finish_is_negative().unwrap_or_else(|| {
            let response = row.iter().zip(result.iter()).fold(load(0.), |sum, (&coefficient, &impulse)| {
                accumulate_product(sum, coefficient, impulse)
            });
            let tolerance = mul(load(b[index].abs()), load(f64::from(1e-5_f32)));
            wide_add(response, tolerance) < load(b[index])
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
    matrix: &mut Vec<f64>,
    rhs: &'a mut Vec<f64>,
) -> Option<&'a [f64]> {
    let n = active.len();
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
            let wide_factor = load(factor);
            let factor_finite = factor.is_finite();
            for (&source, target) in pivot.iter().zip(&mut row[p + 1..n]) {
                if source == 0. && factor_finite && target.is_finite() && target.to_bits() != (-0.0_f64).to_bits() {
                    continue;
                }
                *target = scaled_entry::<false>(*target, source, factor, wide_factor);
            }
            *desired = scaled_entry::<false>(*desired, desired_pivot, factor, wide_factor);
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
            if pivot_magnitude(i) > pivot_magnitude(best) { i } else { best }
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
            let wide_factor = load(factor);
            let factor_finite = factor.is_finite();
            for (&source, target) in pivot.iter().zip(&mut row[p + 1..n]) {
                if source == 0. && factor_finite && target.is_finite() && target.to_bits() != (-0.0_f64).to_bits() {
                    continue;
                }
                *target = scaled_entry::<false>(*target, source, factor, wide_factor);
            }
            *desired = scaled_entry::<false>(*desired, desired_pivot, factor, wide_factor);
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

#[inline]
fn scaled_entry<const SUBTRACT: bool>(
    target: f64,
    source: f64,
    factor: f64,
    wide_factor: Extended,
) -> f64 {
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
    // FastTwoSum and the FMA residual recover the low part of the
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
        let tail = signed.mul_add(factor, -product) + error;
        let rounded = sum + tail;
        let residual = ((sum - rounded) + tail).abs();
        let uncertainty = (product.abs() + sum.abs()) * 2.0_f64.powi(-62);
        // At an exact power of two the lower neighbor is one binade
        // smaller. Otherwise both neighbors have the current binade's ulp.
        let binade = rounded.abs().to_bits() & 0x7ff0_0000_0000_0000;
        let half_ulp = f64::from_bits(binade) * if rounded.abs().to_bits() == binade {
            2.0_f64.powi(-54)
        } else {
            2.0_f64.powi(-53)
        };
        if residual + uncertainty < half_ulp {
            return rounded;
        }
    }
    let product = mul(load(source), wide_factor);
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
                assert_eq!(scaled_entry::<true>(x,b,c,load(c)).to_bits(), store_double(load(x)-product).to_bits());
                assert_eq!(scaled_entry::<false>(x,b,c,load(c)).to_bits(), store_double(load(x)+product).to_bits());
            }
        }
    }

    #[test]
    fn warm_pressure_and_joint_thresholds_follow_their_original_callers() {
        let widened_single = f64::from(1e-9_f32);
        let solve = |pivot| warm_pressures(
            &FlatMatrix::from_rows(&[vec![pivot]]), &[2. * pivot], &[0], |_| 1., 1., 0., &mut WarmPressureScratch::default(),
        ).map(<[f64]>::to_vec);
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
            let actual = scaled_entry::<false>(target, source, factor, load(factor));
            assert_eq!(actual.to_bits(), f64::to_bits(expected));
        }
    }

    #[test]
    fn native_gaussian_elimination_handles_dependent_constraints() {
        let a = [[1., 1., 0., 0., 0., 0.]; 2];
        let mut consistent_matrix = a;
        let mut consistent = [2., 2.];
        assert!(solve_joint_equalities(&mut consistent_matrix, &mut consistent));
        assert_eq!(consistent, [2., 0.]);
        let mut contradictory_matrix = a;
        assert!(!solve_joint_equalities(&mut contradictory_matrix, &mut [2., 3.]));
    }

    #[test]
    fn incremental_pressure_compares_bounds_before_storing_the_step() {
        // The first release is below epsilon in x87 and rounds to epsilon
        // in f64. The native solver releases it before checking the next row.
        let cross = f64::from_bits(0x3fe7_ffff_ffff_ffff);
        let pressure = f64::from_bits(0x3e74_21f5_f7ff_ffff);
        let mut scratch = IncrementalPressureScratch::default();
        let matrix = FlatMatrix::from_rows(&[vec![1., 0., cross], vec![0., 1., 0.5], vec![cross, 0.5, 1.]]);
        let result = incremental_pressures(&matrix, &[pressure, 1e-8, 2e-7], &[0, 1], &mut scratch)
            .unwrap();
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
        let result = incremental_pressures(&matrix, &[1., -0.9999, 0.5001], &[0, 1], &mut scratch)
            .unwrap();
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
        let result = incremental_pressures(&matrix, &desired, &[0, 1, 2, 3], &mut scratch)
            .unwrap();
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
        assert_eq!(pressure.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), expected);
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
}
