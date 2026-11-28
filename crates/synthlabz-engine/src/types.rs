//! Static descriptions of node types, ports and parameters.

use crate::processor::Processor;
use serde::{Deserialize, Serialize};

/// Kind of signal carried by a port. Audio, CV and Gate are all `f32` sample streams
/// and may be patched into each other (the distinction drives cable colours and
/// default ranges); MIDI ports only connect to MIDI ports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SignalType {
    Audio,
    Cv,
    Gate,
    Midi,
}

impl SignalType {
    /// Whether a cable from an output of type `self` may feed an input of type `to`.
    pub fn connects_to(self, to: SignalType) -> bool {
        match (self, to) {
            (SignalType::Midi, SignalType::Midi) => true,
            (SignalType::Midi, _) | (_, SignalType::Midi) => false,
            _ => true,
        }
    }

    /// Whether this port carries an `f32` sample buffer.
    pub fn has_buffer(self) -> bool {
        !matches!(self, SignalType::Midi)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Category {
    Oscillators,
    Filters,
    Envelopes,
    Modulation,
    Effects,
    Utilities,
    Midi,
    Routing,
}

impl Category {
    pub const ALL: [Category; 8] = [
        Category::Oscillators,
        Category::Filters,
        Category::Envelopes,
        Category::Modulation,
        Category::Effects,
        Category::Utilities,
        Category::Midi,
        Category::Routing,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::Oscillators => "Oscillators",
            Category::Filters => "Filters",
            Category::Envelopes => "Envelopes",
            Category::Modulation => "Modulation",
            Category::Effects => "Effects",
            Category::Utilities => "Utilities",
            Category::Midi => "MIDI",
            Category::Routing => "Routing",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PortDesc {
    pub name: &'static str,
    pub ty: SignalType,
    /// Value read by the node when nothing is patched into this input.
    pub default: f32,
}

impl PortDesc {
    pub const fn new(name: &'static str, ty: SignalType) -> Self {
        Self { name, ty, default: 0.0 }
    }

    pub const fn with_default(mut self, default: f32) -> Self {
        self.default = default;
        self
    }
}

/// Mapping between a parameter's normalised position (0..1, used by knobs and by
/// modulation) and its plain value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParamCurve {
    Linear,
    /// Logarithmic mapping; requires `min > 0`.
    Exponential,
    /// Integer steps between `min` and `max` (choices, channel numbers…). Never smoothed.
    Stepped,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamDesc {
    pub name: &'static str,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub curve: ParamCurve,
    pub unit: &'static str,
    /// Labels for stepped parameters (index = value - min).
    pub choices: &'static [&'static str],
}

impl ParamDesc {
    pub const fn linear(name: &'static str, min: f32, max: f32, default: f32, unit: &'static str) -> Self {
        Self { name, min, max, default, curve: ParamCurve::Linear, unit, choices: &[] }
    }

    pub const fn exp(name: &'static str, min: f32, max: f32, default: f32, unit: &'static str) -> Self {
        Self { name, min, max, default, curve: ParamCurve::Exponential, unit, choices: &[] }
    }

    pub const fn choice(name: &'static str, choices: &'static [&'static str], default: usize) -> Self {
        Self {
            name,
            min: 0.0,
            max: (choices.len() - 1) as f32,
            default: default as f32,
            curve: ParamCurve::Stepped,
            unit: "",
            choices,
        }
    }

    pub const fn stepped(name: &'static str, min: f32, max: f32, default: f32) -> Self {
        Self { name, min, max, default, curve: ParamCurve::Stepped, unit: "", choices: &[] }
    }

    /// Plain value → normalised 0..1.
    pub fn to_norm(&self, value: f32) -> f32 {
        let v = value.clamp(self.min, self.max);
        let n = match self.curve {
            ParamCurve::Linear | ParamCurve::Stepped => (v - self.min) / (self.max - self.min),
            ParamCurve::Exponential => (v / self.min).ln() / (self.max / self.min).ln(),
        };
        if n.is_finite() { n.clamp(0.0, 1.0) } else { 0.0 }
    }

    /// Normalised 0..1 → plain value.
    pub fn from_norm(&self, norm: f32) -> f32 {
        let n = norm.clamp(0.0, 1.0);
        match self.curve {
            ParamCurve::Linear => self.min + n * (self.max - self.min),
            ParamCurve::Stepped => (self.min + n * (self.max - self.min)).round(),
            ParamCurve::Exponential => self.min * (self.max / self.min).powf(n),
        }
    }

    pub fn clamp(&self, value: f32) -> f32 {
        let v = value.clamp(self.min, self.max);
        if self.curve == ParamCurve::Stepped { v.round() } else { v }
    }

    /// Human readable value, e.g. `"440 Hz"` or `"Saw"`.
    pub fn format(&self, value: f32) -> String {
        if !self.choices.is_empty() {
            let i = (value - self.min).round().max(0.0) as usize;
            return self.choices.get(i).copied().unwrap_or("?").to_string();
        }
        let abs = value.abs();
        let num = if self.curve == ParamCurve::Stepped {
            format!("{}", value.round() as i64)
        } else if abs >= 1000.0 {
            format!("{:.2}k", value / 1000.0)
        } else if abs >= 100.0 {
            format!("{value:.0}")
        } else if abs >= 10.0 {
            format!("{value:.1}")
        } else {
            format!("{value:.2}")
        };
        if self.unit.is_empty() { num } else { format!("{num} {}", self.unit) }
    }
}

/// Factory creating a fresh processor instance for a given sample rate. Runs on the
/// UI thread, so it may allocate (delay lines, tables…).
pub type Factory = fn(sample_rate: f32) -> Box<dyn Processor>;

/// Static description of a node type.
#[derive(Clone, Copy)]
pub struct NodeDescriptor {
    /// Stable identifier stored in project files, e.g. `"osc.vco"`.
    pub id: &'static str,
    pub name: &'static str,
    pub category: Category,
    pub description: &'static str,
    pub inputs: &'static [PortDesc],
    pub outputs: &'static [PortDesc],
    pub params: &'static [ParamDesc],
    pub factory: Factory,
}

impl std::fmt::Debug for NodeDescriptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeDescriptor").field("id", &self.id).finish()
    }
}

impl NodeDescriptor {
    pub fn default_params(&self) -> Vec<f32> {
        self.params.iter().map(|p| p.default).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn midi_only_connects_to_midi() {
        assert!(SignalType::Midi.connects_to(SignalType::Midi));
        assert!(!SignalType::Midi.connects_to(SignalType::Audio));
        assert!(!SignalType::Cv.connects_to(SignalType::Midi));
        assert!(SignalType::Audio.connects_to(SignalType::Cv));
        assert!(SignalType::Gate.connects_to(SignalType::Audio));
    }

    #[test]
    fn exponential_param_roundtrips_through_norm() {
        let p = ParamDesc::exp("cutoff", 20.0, 20000.0, 1000.0, "Hz");
        for v in [20.0, 200.0, 1000.0, 20000.0] {
            let back = p.from_norm(p.to_norm(v));
            assert!((back - v).abs() / v < 1e-4, "{v} -> {back}");
        }
        // Geometric midpoint sits at norm 0.5.
        assert!((p.to_norm((20.0f32 * 20000.0).sqrt()) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn stepped_params_round_and_format_choices() {
        let p = ParamDesc::choice("shape", &["Sine", "Saw"], 0);
        assert_eq!(p.from_norm(0.7), 1.0);
        assert_eq!(p.format(1.0), "Saw");
        assert_eq!(p.clamp(5.0), 1.0);
    }

    #[test]
    fn format_uses_units_and_kilo_prefix() {
        let p = ParamDesc::exp("cutoff", 20.0, 20000.0, 1000.0, "Hz");
        assert_eq!(p.format(1500.0), "1.50k Hz");
        assert_eq!(p.format(440.0), "440 Hz");
    }
}
