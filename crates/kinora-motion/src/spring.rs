//! Analytic damped harmonic oscillator.
//!
//! Solving the spring in closed form (instead of integrating numerically) makes
//! the result independent of the step size, so preview and export agree.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringParams {
    /// Stiffness k.
    pub tension: f64,
    /// Damping c.
    pub friction: f64,
    pub mass: f64,
}

impl SpringParams {
    pub const fn new(tension: f64, friction: f64, mass: f64) -> Self {
        Self { tension, friction, mass }
    }
    pub fn from_tuple(t: (f64, f64, f64)) -> Self {
        Self::new(t.0, t.1, t.2)
    }
    pub fn damping_ratio(&self) -> f64 {
        self.friction / (2.0 * (self.tension * self.mass).sqrt())
    }
    /// Time constant used as a look-ahead to cancel steady-state lag.
    pub fn lag(&self) -> f64 {
        (self.friction / self.tension).min(0.25)
    }
}

/// Advance a spring by `dt` seconds. Returns (position, velocity).
pub fn spring_step(x: f64, v: f64, target: f64, p: SpringParams, dt: f64) -> (f64, f64) {
    let d = x - target;
    let w0 = (p.tension / p.mass).sqrt();
    let zeta = p.damping_ratio();
    if (zeta - 1.0).abs() < 1e-4 {
        // critically damped
        let a = d;
        let b = v + w0 * d;
        let e = (-w0 * dt).exp();
        let nd = (a + b * dt) * e;
        let nv = (b - w0 * (a + b * dt)) * e;
        (target + nd, nv)
    } else if zeta < 1.0 {
        let wd = w0 * (1.0 - zeta * zeta).sqrt();
        let a = zeta * w0;
        let ca = d;
        let cb = (v + a * d) / wd;
        let e = (-a * dt).exp();
        let (s, c) = (wd * dt).sin_cos();
        let nd = e * (ca * c + cb * s);
        let nv = e * ((-a * ca + wd * cb) * c + (-a * cb - wd * ca) * s);
        (target + nd, nv)
    } else {
        let sq = (zeta * zeta - 1.0).sqrt();
        let r1 = -w0 * (zeta - sq);
        let r2 = -w0 * (zeta + sq);
        let c2 = (v - r1 * d) / (r2 - r1);
        let c1 = d - c2;
        let e1 = (r1 * dt).exp();
        let e2 = (r2 * dt).exp();
        (target + c1 * e1 + c2 * e2, r1 * c1 * e1 + r2 * c2 * e2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settle(p: SpringParams) -> f64 {
        let (mut x, mut v) = (0.0, 0.0);
        for _ in 0..2400 {
            (x, v) = spring_step(x, v, 1.0, p, 1.0 / 240.0);
        }
        x
    }

    #[test]
    fn all_regimes_converge() {
        for p in [
            SpringParams::new(200.0, 26.0, 1.0), // under
            SpringParams::new(100.0, 20.0, 1.0), // critical
            SpringParams::new(100.0, 60.0, 1.0), // over
        ] {
            assert!((settle(p) - 1.0).abs() < 1e-3, "{p:?}");
        }
    }

    #[test]
    fn step_size_independent() {
        let p = SpringParams::new(170.0, 24.0, 1.0);
        let (a, _) = spring_step(0.0, 0.0, 1.0, p, 0.1);
        let (mut x, mut v) = (0.0, 0.0);
        for _ in 0..10 {
            (x, v) = spring_step(x, v, 1.0, p, 0.01);
        }
        assert!((a - x).abs() < 1e-9);
    }
}
