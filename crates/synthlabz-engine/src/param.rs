//! Parameter smoothing and modulation, evaluated on the audio thread.

use crate::types::{ParamCurve, ParamDesc};

/// Smoothing time constant for continuous parameters (zipper-noise free knobs).
pub const SMOOTHING_SECONDS: f32 = 0.005;

/// Audio-thread state of one parameter: the target set by the UI and the current
/// smoothed value.
#[derive(Debug, Clone, Copy)]
pub struct ParamState {
    pub desc: ParamDesc,
    pub target: f32,
    pub current: f32,
    coef: f32,
}

impl ParamState {
    pub fn new(desc: ParamDesc, value: f32, sample_rate: f32) -> Self {
        let v = desc.clamp(value);
        let coef = if desc.curve == ParamCurve::Stepped {
            1.0
        } else {
            1.0 - (-1.0 / (SMOOTHING_SECONDS * sample_rate)).exp()
        };
        Self { desc, target: v, current: v, coef }
    }

    pub fn set(&mut self, value: f32) {
        self.target = self.desc.clamp(value);
    }

    /// Fills `out` with the smoothed value, adding `modulation` (bipolar CV where
    /// ±1 sweeps the full normalised range of the parameter) when present.
    pub fn render(&mut self, out: &mut [f32], modulation: Option<&[f32]>) {
        // Snap once the remaining distance is inaudible; a one-pole filter in f32
        // otherwise stalls a few ulps away from the target and never settles.
        let settled = (self.current - self.target).abs() <= 1e-6 * (self.desc.max - self.desc.min);
        if settled {
            self.current = self.target;
        }
        match modulation {
            None if settled => out.fill(self.current),
            None => {
                for o in out.iter_mut() {
                    self.current += (self.target - self.current) * self.coef;
                    *o = self.current;
                }
            }
            Some(m) => {
                let desc = self.desc;
                for (o, cv) in out.iter_mut().zip(m) {
                    self.current += (self.target - self.current) * self.coef;
                    *o = modulate(&desc, self.current, *cv);
                }
            }
        }
    }
}

/// Applies bipolar modulation `cv` to `base` in the parameter's normalised space.
#[inline]
pub fn modulate(desc: &ParamDesc, base: f32, cv: f32) -> f32 {
    if cv == 0.0 {
        return base;
    }
    match desc.curve {
        ParamCurve::Linear => (base + cv * (desc.max - desc.min)).clamp(desc.min, desc.max),
        ParamCurve::Stepped => desc.clamp(base + cv * (desc.max - desc.min)),
        ParamCurve::Exponential => desc.from_norm(desc.to_norm(base) + cv),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoothing_converges_towards_target() {
        let desc = ParamDesc::linear("gain", 0.0, 1.0, 0.0, "");
        let mut p = ParamState::new(desc, 0.0, 48_000.0);
        p.set(1.0);
        let mut buf = [0.0; 512];
        p.render(&mut buf, None);
        assert!(buf[0] > 0.0 && buf[0] < 0.1, "first sample jumps: {}", buf[0]);
        assert!(buf.windows(2).all(|w| w[1] >= w[0]), "monotonic ramp");
        for _ in 0..20 {
            p.render(&mut buf, None);
        }
        assert!((buf[511] - 1.0).abs() < 1e-4);
    }

    #[test]
    fn stepped_params_jump_immediately() {
        let desc = ParamDesc::choice("shape", &["a", "b", "c"], 0);
        let mut p = ParamState::new(desc, 0.0, 48_000.0);
        p.set(2.0);
        let mut buf = [0.0; 4];
        p.render(&mut buf, None);
        assert_eq!(buf, [2.0; 4]);
    }

    #[test]
    fn exponential_modulation_moves_in_octaves() {
        let desc = ParamDesc::exp("cutoff", 20.0, 20480.0, 640.0, "Hz");
        // Range is 10 octaves, so +0.1 = +1 octave.
        assert!((modulate(&desc, 640.0, 0.1) - 1280.0).abs() < 0.5);
        assert_eq!(modulate(&desc, 640.0, 5.0), 20480.0);
        assert_eq!(modulate(&desc, 640.0, -5.0), 20.0);
    }

    #[test]
    fn modulated_render_uses_cv_per_sample() {
        let desc = ParamDesc::linear("level", 0.0, 1.0, 0.5, "");
        let mut p = ParamState::new(desc, 0.5, 48_000.0);
        let cv = [0.0, 0.25, -0.25, 1.0];
        let mut out = [0.0; 4];
        p.render(&mut out, Some(&cv));
        assert_eq!(out, [0.5, 0.75, 0.25, 1.0]);
    }
}
