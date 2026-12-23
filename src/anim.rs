//! Motion primitives.
//!
//! Everything that moves in this app is driven by a damped spring, integrated
//! with fixed sub-steps so the motion is identical at any frame rate.
//! Retargeting a spring keeps its velocity, which is what gives the UI its
//! continuous, non-linear feel.

#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    pub target: f32,
    pub velocity: f32,
    pub stiffness: f32,
    pub damping: f32,
}

impl Spring {
    pub fn new(value: f32, stiffness: f32, damping: f32) -> Self {
        Self {
            value,
            target: value,
            velocity: 0.0,
            stiffness,
            damping,
        }
    }

    /// Fast response with a hint of overshoot.
    pub fn snappy(value: f32) -> Self {
        Self::new(value, 560.0, 38.0)
    }

    /// Noticeable bounce, used for celebratory feedback.
    pub fn bouncy(value: f32) -> Self {
        Self::new(value, 430.0, 23.0)
    }

    /// Calm, almost critically damped glide.
    pub fn gentle(value: f32) -> Self {
        Self::new(value, 210.0, 29.0)
    }

    /// Stiff and near-critical: crisp controls that never wobble.
    pub fn stiff(value: f32) -> Self {
        Self::new(value, 900.0, 58.0)
    }

    pub fn to(&mut self, target: f32) {
        self.target = target;
    }

    /// Adds velocity without touching position (used for flicks and shakes).
    pub fn kick(&mut self, impulse: f32) {
        self.velocity += impulse;
    }

    pub fn jump(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    /// Advances the spring by `dt` seconds and returns the new value.
    pub fn step(&mut self, dt: f32) -> f32 {
        let dt = dt.clamp(0.0, 0.05);
        if dt > 0.0 {
            let steps = (dt * 240.0).ceil().max(1.0) as usize;
            let h = dt / steps as f32;
            for _ in 0..steps {
                let acc =
                    -self.stiffness * (self.value - self.target) - self.damping * self.velocity;
                self.velocity += acc * h;
                self.value += self.velocity * h;
            }
            if self.settled() {
                self.value = self.target;
                self.velocity = 0.0;
            }
        }
        self.value
    }

    pub fn settled(&self) -> bool {
        (self.value - self.target).abs() < 0.0004 && self.velocity.abs() < 0.0004
    }

    pub fn active(&self) -> bool {
        !self.settled()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ease {
    OutCubic,
    OutBack,
}

impl Ease {
    pub fn apply(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Ease::OutCubic => 1.0 - (1.0 - t).powi(3),
            Ease::OutBack => {
                const C1: f32 = 1.70158;
                const C3: f32 = C1 + 1.0;
                1.0 + C3 * (t - 1.0).powi(3) + C1 * (t - 1.0).powi(2)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_converges_and_overshoots_when_underdamped() {
        let mut s = Spring::bouncy(0.0);
        s.to(1.0);
        let mut peak: f32 = 0.0;
        for _ in 0..600 {
            peak = peak.max(s.step(1.0 / 60.0));
        }
        assert!(peak > 1.01, "bouncy spring should overshoot, peak={peak}");
        assert!((s.value - 1.0).abs() < 1e-3);
        assert!(s.settled());
    }

    #[test]
    fn spring_step_size_does_not_change_the_result() {
        let mut a = Spring::snappy(0.0);
        let mut b = Spring::snappy(0.0);
        a.to(1.0);
        b.to(1.0);
        for _ in 0..60 {
            a.step(1.0 / 60.0);
        }
        for _ in 0..144 {
            b.step(1.0 / 144.0);
        }
        assert!(
            (a.value - b.value).abs() < 0.01,
            "{} vs {}",
            a.value,
            b.value
        );
    }

    #[test]
    fn retargeting_keeps_velocity() {
        let mut s = Spring::snappy(0.0);
        s.to(1.0);
        for _ in 0..5 {
            s.step(1.0 / 60.0);
        }
        let v = s.velocity;
        s.to(0.0);
        assert_eq!(s.velocity, v);
        assert!(v > 0.0);
    }

    #[test]
    fn easing_endpoints_and_back_overshoot() {
        for e in [Ease::OutCubic, Ease::OutBack] {
            assert!((e.apply(0.0) - 0.0).abs() < 1e-4, "{e:?}");
            assert!((e.apply(1.0) - 1.0).abs() < 1e-4, "{e:?}");
        }
        let peak = (0..100)
            .map(|i| Ease::OutBack.apply(i as f32 / 100.0))
            .fold(0.0f32, f32::max);
        assert!(peak > 1.05);
    }
}
