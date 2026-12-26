//! Visual motion for the QuickShot-controlled pointer. Positions are overlay-local
//! pixels. The actual pointer and the sprite hotspot always stay on the flight path.
use std::time::{Duration, Instant};

pub(super) const FRAME: Duration = Duration::from_nanos(16_666_667);
pub(super) const RIPPLE_LIFE: Duration = Duration::from_millis(460);

type Point = (f32, f32);

#[derive(Clone, Copy, Debug)]
struct Spring {
    value: f32,
    velocity: f32,
}

impl Spring {
    fn step(&mut self, target: f32, stiffness: f32, drag: f32, ticks: f32) {
        self.velocity += (target - self.value) * stiffness * ticks;
        self.velocity *= drag.powf(ticks);
        self.value += self.velocity * ticks;
    }

    fn settle(&mut self, target: f32, epsilon: f32) {
        if (self.value - target).abs() < epsilon && self.velocity.abs() < epsilon {
            self.value = target;
            self.velocity = 0.0;
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Motion {
    pub halo: Point,
    pub dot: Point,
    last: Point,
    filtered_x: f32,
    angle: Spring,
    scale: Spring,
    clicked: Option<Instant>,
    updated: Instant,
}

fn follow(position: &mut Point, target: Point, rate: f32, ticks: f32) {
    let blend = 1.0 - (1.0 - rate).powf(ticks);
    position.0 += (target.0 - position.0) * blend;
    position.1 += (target.1 - position.1) * blend;
}

impl Motion {
    pub fn new(p: Point, now: Instant) -> Self {
        Self {
            halo: p,
            dot: p,
            last: p,
            filtered_x: p.0,
            angle: Spring {
                value: 0.,
                velocity: 0.,
            },
            scale: Spring {
                value: 1.,
                velocity: 0.,
            },
            clicked: None,
            updated: now,
        }
    }

    pub fn click(&mut self, now: Instant) {
        self.scale = Spring {
            value: 0.76,
            velocity: 0.08,
        };
        self.clicked = Some(now);
    }

    pub fn tilt(&self) -> f32 {
        self.angle.value.to_radians()
    }

    pub fn scale(&self) -> f32 {
        self.scale.value
    }

    pub fn moving(&self) -> bool {
        self.angle.value != 0.
            || self.angle.velocity != 0.
            || self.scale.value != 1.
            || self.scale.velocity != 0.
            || self.halo != self.last
            || self.dot != self.last
            || self.filtered_x != self.last.0
    }

    /// The reference uses a 60 Hz tick. Subdivide slower frames to keep the
    /// spring stable and interpolate input samples over each elapsed interval.
    pub fn advance(&mut self, target: Point, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.updated);
        if elapsed.is_zero() {
            return 0.;
        }
        if target == self.last && !self.moving() {
            self.updated = now;
            return 0.;
        }
        if elapsed > Duration::from_millis(200) {
            *self = Self::new(target, now);
            return 0.;
        }
        let ticks = elapsed.as_secs_f32() * 60.;
        let steps = (ticks - 0.001).ceil().max(1.) as usize;
        let dt = ticks / steps as f32;
        let delta = (target.0 - self.last.0, target.1 - self.last.1);
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let p = (self.last.0 + delta.0 * t, self.last.1 + delta.1 * t);
            // Feed the reference's smoothed horizontal velocity into rotation
            // only. Never lag the pointer behind a verified button or a stroke.
            let vx = p.0 - self.filtered_x;
            self.filtered_x += vx * (1. - 0.58_f32.powf(dt));
            self.angle
                .step((vx * 0.85).clamp(-24., 24.), 0.22, 0.72, dt);
            follow(&mut self.halo, p, 0.14, dt);
            follow(&mut self.dot, p, 0.22, dt);
        }
        if let Some(clicked) = self.clicked {
            // Count only time since the click, even when it landed between frames.
            let ticks = now
                .saturating_duration_since(self.updated.max(clicked))
                .as_secs_f32()
                * 60.;
            let n = (ticks - 0.001).ceil().max(1.) as usize;
            for _ in 0..n {
                self.scale.step(1., 0.24, 0.70, ticks / n as f32);
            }
            self.scale.settle(1., 0.001);
            if self.scale.value == 1. && self.scale.velocity == 0. {
                self.clicked = None;
            }
        }
        self.angle.settle(0., 0.04);
        if (self.filtered_x - target.0).abs() < 0.05 {
            self.filtered_x = target.0;
        }
        for pos in [&mut self.halo, &mut self.dot] {
            if (pos.0 - target.0).hypot(pos.1 - target.1) < 0.4 {
                *pos = target;
            }
        }
        self.last = target;
        self.updated = now;
        delta.0.hypot(delta.1) / ticks.max(0.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tilt_follows_direction_and_rebounds_after_stopping() {
        let start = Instant::now();
        for sign in [-1., 1.] {
            let mut m = Motion::new((0., 0.), start);
            for i in 1..=10 {
                m.advance((30. * i as f32 * sign, 0.), start + FRAME * i);
            }
            assert!(m.tilt().to_degrees() * sign > 15.);
            assert!(m.halo.0 * sign < m.dot.0 * sign && m.dot.0 * sign < 300.);
            let mut rebound = false;
            for i in 11..=100 {
                m.advance((300. * sign, 0.), start + FRAME * i);
                rebound |= m.tilt() * sign < -0.001;
            }
            assert!(rebound);
            assert!(!m.moving());
        }
    }

    #[test]
    fn click_springs_back_and_stalls_clear_history() {
        let start = Instant::now();
        let mut m = Motion::new((80., 60.), start);
        m.click(start);
        assert_eq!(m.scale(), 0.76);
        let mut overshoot = false;
        for i in 1..=60 {
            m.advance((80., 60.), start + FRAME * i);
            overshoot |= m.scale() > 1.01;
            assert_eq!(m.tilt(), 0.);
        }
        assert!(overshoot && !m.moving());
        m.click(start + FRAME * 62);
        m.advance((1000., 700.), start + FRAME * 90);
        assert_eq!(m.halo, (1000., 700.));
        assert!(!m.moving());
    }

    #[test]
    fn variable_frame_intervals_preserve_the_trail() {
        let start = Instant::now();
        let mut fast = Motion::new((0., 0.), start);
        let mut slow = fast;
        for i in 1..=12 {
            let p = (i as f32 * 10., i as f32 * 4.);
            fast.advance(p, start + FRAME * i);
            if i % 3 == 0 {
                slow.advance(p, start + FRAME * i);
            }
        }
        assert!((fast.tilt() - slow.tilt()).abs() < 0.001);
        assert!((fast.dot.0 - slow.dot.0).abs() < 0.01);
        assert!((fast.halo.1 - slow.halo.1).abs() < 0.01);
    }
}
