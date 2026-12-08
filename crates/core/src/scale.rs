//! Sensitivity scaling without acceleration, with sub-pixel residue carry.

const EPS: f64 = 1e-9;

/// Linear `raw × sensitivity` with the fractional remainder carried over, so
/// no motion is lost at low sensitivity and the long-run sum is exact.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubpixelScaler {
    sens: f64,
    rx: f64,
    ry: f64,
}

impl SubpixelScaler {
    /// Allowed sensitivity range.
    pub const MIN: f64 = 0.01;
    /// Allowed sensitivity range.
    pub const MAX: f64 = 100.0;

    /// New scaler; sensitivity is clamped to `[MIN, MAX]`.
    pub fn new(sensitivity: f64) -> Self {
        Self {
            sens: Self::clamp(sensitivity),
            rx: 0.0,
            ry: 0.0,
        }
    }

    fn clamp(s: f64) -> f64 {
        if s.is_finite() {
            s.clamp(Self::MIN, Self::MAX)
        } else {
            1.0
        }
    }

    /// Current sensitivity.
    #[inline]
    pub fn sensitivity(&self) -> f64 {
        self.sens
    }

    /// Change sensitivity (residue is kept).
    pub fn set_sensitivity(&mut self, s: f64) {
        self.sens = Self::clamp(s);
    }

    /// Drop the residue (e.g. on host switch).
    pub fn reset(&mut self) {
        self.rx = 0.0;
        self.ry = 0.0;
    }

    /// Scale one raw delta.
    #[inline]
    pub fn scale(&mut self, dx: i32, dy: i32) -> (i32, i32) {
        if self.sens == 1.0 {
            return (dx, dy);
        }
        let x = f64::from(dx) * self.sens + self.rx;
        let y = f64::from(dy) * self.sens + self.ry;
        // Epsilon nudge so 0.3 × 10 sums to 3, not 2.999…
        let ix = (x + EPS.copysign(x)).trunc();
        let iy = (y + EPS.copysign(y)).trunc();
        self.rx = x - ix;
        self.ry = y - iy;
        // |x| <= i32::MAX * 100 fits f64 exactly enough; saturate on cast.
        (ix as i32, iy as i32)
    }
}

impl Default for SubpixelScaler {
    fn default() -> Self {
        Self::new(1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_fast_path() {
        let mut s = SubpixelScaler::new(1.0);
        assert_eq!(s.scale(-3, 7), (-3, 7));
    }

    #[test]
    fn half_sensitivity_is_exact_in_sum() {
        let mut s = SubpixelScaler::new(0.5);
        let (mut sx, mut sy) = (0, 0);
        for _ in 0..1001 {
            let (x, y) = s.scale(1, -1);
            sx += x;
            sy += y;
        }
        assert_eq!((sx, sy), (500, -500));
    }

    #[test]
    fn low_sensitivity_slow_motion_not_lost() {
        let mut s = SubpixelScaler::new(0.3);
        let total: i32 = (0..100).map(|_| s.scale(1, 0).0).sum();
        assert_eq!(total, 30);
    }

    #[test]
    fn direction_change_keeps_residue_signed() {
        let mut s = SubpixelScaler::new(0.75);
        let a = s.scale(1, 0).0; // 0.75 -> 0
        let b = s.scale(-1, 0).0; // 0.75 - 0.75 -> 0
        assert_eq!((a, b), (0, 0));
        assert_eq!(s.scale(2, 0).0, 1);
    }

    #[test]
    fn clamps_and_rejects_nan() {
        assert_eq!(SubpixelScaler::new(1e9).sensitivity(), SubpixelScaler::MAX);
        assert_eq!(SubpixelScaler::new(-1.0).sensitivity(), SubpixelScaler::MIN);
        assert_eq!(SubpixelScaler::new(f64::NAN).sensitivity(), 1.0);
    }
}
