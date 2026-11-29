#[derive(Debug, Clone, Copy)]
pub struct SpringPreset {
    pub stiffness: f32,
    pub damping: f32,
    pub mass: f32,
}

pub const EXPAND_PRESET: SpringPreset = SpringPreset {
    stiffness: 350.0,
    damping: 27.0,
    mass: 1.0,
};

pub const COLLAPSE_PRESET: SpringPreset = SpringPreset {
    stiffness: 430.0,
    damping: 35.0,
    mass: 1.0,
};

pub const TAB_PRESET: SpringPreset = SpringPreset {
    stiffness: 480.0,
    damping: 34.0,
    mass: 1.0,
};

pub const HOVER_PRESET: SpringPreset = SpringPreset {
    stiffness: 320.0,
    damping: 28.0,
    mass: 1.0,
};

pub const MORPH_PRESET: SpringPreset = SpringPreset {
    stiffness: 390.0,
    damping: 29.5,
    mass: 0.92,
};

pub const CONTENT_PRESET: SpringPreset = SpringPreset {
    stiffness: 440.0,
    damping: 35.0,
    mass: 0.88,
};

pub const POP_PRESET: SpringPreset = SpringPreset {
    stiffness: 540.0,
    damping: 25.0,
    mass: 0.82,
};

#[derive(Debug, Clone, Copy)]
pub struct Spring {
    pub value: f32,
    pub target: f32,
    pub velocity: f32,
    pub stiffness: f32,
    pub damping: f32,
    pub mass: f32,
}

impl Spring {
    pub fn new(initial: f32, preset: SpringPreset) -> Self {
        Self {
            value: initial,
            target: initial,
            velocity: 0.0,
            stiffness: preset.stiffness,
            damping: preset.damping,
            mass: preset.mass,
        }
    }

    pub fn set_preset(&mut self, preset: SpringPreset) {
        self.stiffness = preset.stiffness;
        self.damping = preset.damping;
        self.mass = preset.mass;
    }

    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    pub fn step(&mut self, dt_secs: f32) -> f32 {
        let dt = dt_secs.clamp(0.001, 0.050);
        let steps = ((dt / 0.004).ceil() as usize).clamp(1, 16);
        let sub = dt / steps as f32;
        let inv_mass = 1.0 / self.mass.max(0.01);
        for _ in 0..steps {
            let force =
                -self.stiffness * (self.value - self.target) - self.damping * self.velocity;
            self.velocity += (force * inv_mass) * sub;
            self.value += self.velocity * sub;
        }
        self.value
    }

    pub fn is_settled(&self, eps: f32, vel_eps: f32) -> bool {
        (self.value - self.target).abs() < eps && self.velocity.abs() < vel_eps
    }

    pub fn settle_if_done(&mut self, eps: f32, vel_eps: f32) -> bool {
        if self.is_settled(eps, vel_eps) {
            self.value = self.target;
            self.velocity = 0.0;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_spring_overshoots_and_converges() {
        let mut sp = Spring::new(36.0, EXPAND_PRESET);
        sp.target = 268.0;
        let mut max_val = 0.0_f32;
        for _ in 0..120 {
            let v = sp.step(1.0 / 60.0);
            if v > max_val {
                max_val = v;
            }
        }
        assert!(max_val > 268.0, "expected organic overshoot, got {max_val}");
        assert!(sp.is_settled(0.5, 2.0));
    }

    #[test]
    fn mid_flight_reversal_preserves_continuity() {
        let mut sp = Spring::new(36.0, EXPAND_PRESET);
        sp.target = 268.0;
        for _ in 0..10 {
            sp.step(1.0 / 60.0);
        }
        let pos_before = sp.value;
        let vel_before = sp.velocity;
        assert!(vel_before > 100.0);

        // Reverse smoothly without snapping
        sp.set_preset(COLLAPSE_PRESET);
        sp.target = 36.0;
        sp.step(1.0 / 60.0);
        assert!((sp.value - pos_before).abs() < 25.0);
        assert!(sp.velocity < vel_before);
    }
}
