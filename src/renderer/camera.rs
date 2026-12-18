//! Late camera updates use only relative motion since the frame's input sample.
//! They never change the simulation, gameplay camera or pointer position.
use super::{Matrix, compose, invalid};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::Result;

#[cfg(target_arch = "x86")]
pub(crate) mod raw;

pub(super) fn perspective(p: &Matrix) -> Option<[f32; 7]> {
    // Accept an isolated Direct3D perspective projection, including
    // off-centre and infinite far planes. Never invert a combined view.
    let [
        [x, 0., 0., 0.],
        [0., y, 0., 0.],
        [u, v, a, sign],
        [0., 0., b, 0.],
    ] = *p
    else {
        return None;
    };
    if !p.iter().flatten().all(|v| v.is_finite())
        || sign.abs() != 1.
        || !(0.001..=1000.).contains(&x.abs())
        || !(0.001..=1000.).contains(&y.abs())
        || u.abs() > 4.
        || v.abs() > 4.
        || !(1.0..=1000.).contains(&(a * sign))
        || !(-10000.0..=-0.00001).contains(&b)
    {
        return None;
    }
    Some([x, y, u, v, a, sign, b])
}

#[derive(Clone, Copy, Default)]
struct Position {
    x: i64,
    y: i64,
    epoch: u64,
}

struct Motion {
    position: Mutex<Position>,
    gain: f32,
}

#[derive(Clone)]
pub struct Mouse(Arc<Motion>);
#[derive(Clone)]
pub struct Sample {
    source: Mouse,
    start: Instant,
    original: Position,
}

impl Mouse {
    /// Sensitivity in microradians per relative mouse count.
    pub fn new(gain: u32) -> Result<Self> {
        if !(1..=5000).contains(&gain) {
            return Err(invalid("mouse sensitivity outside 1..5000"));
        }
        Ok(Self(Arc::new(Motion {
            position: Mutex::default(),
            gain: gain as f32 * 0.000001,
        })))
    }
    /// Supply relative motion from the application's focused window.
    pub fn relative(&self, x: i32, y: i32) {
        if let Ok(mut p) = self.0.position.lock() {
            if x.unsigned_abs() > 32767 || y.unsigned_abs() > 32767 {
                p.epoch = p.epoch.wrapping_add(1);
                return;
            }
            p.x = p.x.wrapping_add(i64::from(x));
            p.y = p.y.wrapping_add(i64::from(y));
        }
    }
    /// Cancel outstanding deltas on focus loss or a change of input mode.
    pub fn reset(&self) {
        if let Ok(mut p) = self.0.position.lock() {
            *p = Position {
                epoch: p.epoch.wrapping_add(1),
                ..Position::default()
            };
        }
    }
    /// Mark the instant the application last consumed input for this frame.
    pub fn sample(&self) -> Option<Sample> {
        let original = *self.0.position.lock().ok()?;
        Some(Sample {
            source: self.clone(),
            start: Instant::now(),
            original,
        })
    }
}

impl Sample {
    pub(super) fn correction(&self, p: &Matrix) -> Option<Matrix> {
        let now = *self.source.0.position.try_lock().ok()?;
        if self.start.elapsed() > Duration::from_millis(32) || now.epoch != self.original.epoch {
            return None;
        }
        let dx = now.x.wrapping_sub(self.original.x);
        let dy = now.y.wrapping_sub(self.original.y);
        if dx == 0 && dy == 0 {
            return None;
        }
        let [x, y, u, v, a, s, b] = perspective(p)?;
        let angle = -self.source.0.gain * s;
        let (mut yaw, mut pitch) = (dx as f32 * angle, dy as f32 * angle);
        let scale = (0.035 / yaw.hypot(pitch)).min(1.);
        yaw *= scale;
        pitch *= scale;
        let (sy, cy) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        let rotate = [
            [cy, sy * sp, -sy * cp, 0.],
            [0., cp, sp, 0.],
            [sy, -cy * sp, cy * cp, 0.],
            [0., 0., 0., 1.],
        ];
        // For row vectors the clip-space correction is P^-1 R P.
        // Shifted optical centres include the D3D9 half-pixel translation.
        let inverse = [
            [x.recip(), 0., 0., 0.],
            [0., y.recip(), 0., 0.],
            [0., 0., 0., b.recip()],
            [-s * u / x, -s * v / y, s, -s * a / b],
        ];
        let mut correction = compose(&inverse, &compose(&rotate, p));
        correction[2] = [0., 0., 1., 0.];
        Some(correction)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::renderer::IDENTITY;
    fn lens(sign: f32) -> Matrix {
        [
            [0.56, 0., 0., 0.],
            [0., 1.02, 0., 0.],
            [0.003, -0.002, 1.005 * sign, sign],
            [0., 0., -0.1, 0.],
        ]
    }

    #[test]
    fn sample_ignores_stale_motion_focus_changes_and_missing_projection() {
        assert!(Mouse::new(0).is_err());
        assert!(Mouse::new(5001).is_err());
        let mouse = Mouse::new(250).unwrap();
        let p = lens(1.);
        let mut sample = mouse.sample().unwrap();
        assert!(sample.correction(&p).is_none());
        mouse.relative(17, 7);
        assert!(sample.correction(&IDENTITY).is_none());
        assert!(sample.correction(&p).is_some());
        sample.start -= Duration::from_millis(100);
        assert!(sample.correction(&p).is_none());
        let s = mouse.sample().unwrap();
        mouse.relative(300, 0);
        mouse.reset();
        mouse.relative(10, 12);
        assert!(s.correction(&p).is_none());
        let s = mouse.sample().unwrap();
        mouse.relative(i32::MIN, 0);
        assert!(s.correction(&p).is_none());
    }

    #[test]
    fn camera_matches_view_rotation_and_limits_the_angular_change() {
        for sign in [1., -1.] {
            let mouse = Mouse::new(1000).unwrap();
            let p = lens(sign);
            for (dx, angle) in [(12, 0.012), (240, 0.035), (-3, -0.003)] {
                let sample = mouse.sample().unwrap();
                mouse.relative(dx, 0);
                let actual = compose(&p, &sample.correction(&p).unwrap());
                let (s, c) = (-angle * sign).sin_cos();
                let expected = compose(
                    &[
                        [c, 0., -s, 0.],
                        [0., 1., 0., 0.],
                        [s, 0., c, 0.],
                        [0., 0., 0., 1.],
                    ],
                    &p,
                );
                for (a, b) in actual.iter().flatten().zip(expected.iter().flatten()) {
                    assert!((a - b).abs() < 0.000002, "actual={a} expected={b}");
                }
            }
        }
    }
}
