pub struct Mat {
    size: usize,
    data: Vec<f64>,
}

impl Mat {
    pub fn zeros(size: usize) -> Self {
        Self {
            size,
            data: vec![0.0; size * size],
        }
    }

    pub fn get(&self, row: usize, column: usize) -> f64 {
        self.data[row * self.size + column]
    }

    fn set(&mut self, row: usize, column: usize, value: f64) {
        self.data[row * self.size + column] = value;
    }

    pub fn add(&mut self, row: usize, column: usize, value: f64) {
        self.data[row * self.size + column] += value;
    }
}

pub fn cholesky(matrix: &Mat) -> (Mat, Vec<bool>) {
    let size = matrix.size;
    let mut factor = Mat::zeros(size);
    let mut aliased = vec![false; size];
    for j in 0..size {
        let diagonal = matrix.get(j, j);
        let mut sum = diagonal;
        for k in (0..j).filter(|&k| !aliased[k]) {
            sum -= factor.get(j, k) * factor.get(j, k);
        }
        if diagonal <= 0.0 || sum <= 1e-10 * diagonal {
            aliased[j] = true;
            continue;
        }
        let pivot = sum.sqrt();
        factor.set(j, j, pivot);
        for i in j + 1..size {
            let mut value = matrix.get(i, j);
            for k in (0..j).filter(|&k| !aliased[k]) {
                value -= factor.get(i, k) * factor.get(j, k);
            }
            factor.set(i, j, value / pivot);
        }
    }
    (factor, aliased)
}

pub fn cholesky_solve(factor: &Mat, aliased: &[bool], rhs: &[f64]) -> Vec<f64> {
    let size = factor.size;
    let mut forward = vec![0.0; size];
    for i in (0..size).filter(|&i| !aliased[i]) {
        let mut value = rhs[i];
        for k in (0..i).filter(|&k| !aliased[k]) {
            value -= factor.get(i, k) * forward[k];
        }
        forward[i] = value / factor.get(i, i);
    }
    let mut solution = vec![0.0; size];
    for i in (0..size).rev().filter(|&i| !aliased[i]) {
        let mut value = forward[i];
        for k in (i + 1..size).filter(|&k| !aliased[k]) {
            value -= factor.get(k, i) * solution[k];
        }
        solution[i] = value / factor.get(i, i);
    }
    solution
}

pub fn cholesky_inverse(factor: &Mat, aliased: &[bool]) -> Mat {
    let size = factor.size;
    let mut inverse = Mat::zeros(size);
    let mut unit = vec![0.0; size];
    for column in 0..size {
        if aliased[column] {
            for row in 0..size {
                inverse.set(row, column, f64::NAN);
            }
            continue;
        }
        unit.fill(0.0);
        unit[column] = 1.0;
        let solved = cholesky_solve(factor, aliased, &unit);
        for (row, value) in solved.into_iter().enumerate() {
            inverse.set(row, column, if aliased[row] { f64::NAN } else { value });
        }
    }
    inverse
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solves_and_inverts_positive_definite_systems() {
        let mut matrix = Mat::zeros(2);
        matrix.set(0, 0, 4.0);
        matrix.set(0, 1, 2.0);
        matrix.set(1, 0, 2.0);
        matrix.set(1, 1, 3.0);
        let (factor, aliased) = cholesky(&matrix);
        assert_eq!(aliased, vec![false, false]);
        let solution = cholesky_solve(&factor, &aliased, &[2.0, 1.0]);
        assert!((solution[0] - 0.5).abs() < 1e-12 && solution[1].abs() < 1e-12);
        let inverse = cholesky_inverse(&factor, &aliased);
        assert!((inverse.get(0, 0) - 0.375).abs() < 1e-12);
        assert!((inverse.get(0, 1) + 0.25).abs() < 1e-12);
    }

    #[test]
    fn drops_aliased_columns() {
        let mut matrix = Mat::zeros(2);
        for (row, column) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
            matrix.set(row, column, 2.0);
        }
        let (_, aliased) = cholesky(&matrix);
        assert_eq!(aliased, vec![false, true]);
    }
}
