//! Interpolate observed rigid and skeletal poses. Work in the latest model's local
//! coordinates so projection, culling, lighting and fog agree at every sample.
use super::{Matrix, Mesh};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod bones;
pub(super) use bones::Animation;

fn dot(a: [f32; 4], b: [f32; 4]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn rigid(m: &Matrix) -> bool {
    let [a, b, c, _] = *m;
    m.map(|r| r[3]) == [0., 0., 0., 1.]
        && m.iter().flatten().all(|v| v.is_finite())
        && [a, b, c]
            .into_iter()
            .all(|row| (dot(row, row) - 1.).abs() < 0.0001)
        && [dot(a, b), dot(b, c), dot(c, a)]
            .into_iter()
            .all(|x| x.abs() < 0.0001)
        && dot(
            c,
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
                0.,
            ],
        ) > 0.
}

#[derive(Clone, Copy)]
struct Change {
    translation: [f32; 3],
    rotation: [f32; 4],
}
impl Change {
    fn between(old: &Matrix, current: &Matrix) -> Option<Self> {
        if old == current || !rigid(old) || !rigid(current) {
            return None;
        }
        let delta = std::array::from_fn(|i| old[3][i] - current[3][i]);
        if dot(delta, delta) > 16. {
            return None;
        }
        // The inverse of a rigid basis is its transpose. Only rotations of
        // at most 45 degrees use the positive-trace quaternion branch.
        let r = |i: usize, j: usize| dot(old[i], current[j]);
        let trace = r(0, 0) + r(1, 1) + r(2, 2);
        if trace < 1. + std::f32::consts::SQRT_2 {
            return None;
        }
        let w = 0.5 * (1. + trace).sqrt();
        let k = 0.25 / w;
        Some(Self {
            translation: std::array::from_fn(|i| dot(delta, current[i])),
            rotation: [
                (r(2, 1) - r(1, 2)) * k,
                (r(0, 2) - r(2, 0)) * k,
                (r(1, 0) - r(0, 1)) * k,
                w,
            ],
        })
    }

    fn local(self, remaining: f32) -> Matrix {
        // Normalized linear interpolation to identity preserves lengths.
        let [x, y, z, mut w] = self.rotation.map(|v| v * remaining);
        w += 1. - remaining;
        let s = 2. / (x * x + y * y + z * z + w * w);
        let [a, b, c] = self.translation.map(|v| v * remaining);
        [
            [
                1. - s * (y * y + z * z),
                s * (x * y - z * w),
                s * (x * z + y * w),
                0.,
            ],
            [
                s * (x * y + z * w),
                1. - s * (x * x + z * z),
                s * (y * z - x * w),
                0.,
            ],
            [
                s * (x * z - y * w),
                s * (y * z + x * w),
                1. - s * (x * x + y * y),
                0.,
            ],
            [a, b, c, 1.],
        ]
    }
}

#[derive(Clone, PartialEq)]
pub(super) enum Transform {
    Rigid(Matrix),
    Skeleton(Arc<[[f32; 4]]>),
}

#[derive(Clone)]
enum Transition {
    Rigid(Change),
    Skeleton(Arc<[bones::Joint]>),
}

impl Transform {
    fn between(&self, current: &Self) -> Option<Transition> {
        match (self, current) {
            (Self::Rigid(a), Self::Rigid(b)) => Change::between(a, b).map(Transition::Rigid),
            (Self::Skeleton(a), Self::Skeleton(b)) => {
                bones::between(a, b).map(Transition::Skeleton)
            }
            _ => None,
        }
    }
}

struct Pose {
    mesh: Mesh,
    model: Transform,
    change: Option<Transition>,
}

#[derive(Default)]
pub(super) struct History {
    poses: HashMap<usize, Option<Pose>>,
    time: Option<Instant>,
}

pub(super) struct Motion {
    start: Instant,
    span: Duration,
    pub interval: Duration,
    changes: Vec<Option<Transition>>,
}

#[derive(Clone, Copy)]
pub(super) struct Step<'a> {
    remaining: f32,
    changes: &'a [Option<Transition>],
}

impl History {
    pub fn capture<'a>(
        &mut self,
        now: Instant,
        interval: Duration,
        draws: impl Iterator<Item = (&'a Mesh, Option<Transform>)> + Clone,
    ) -> Option<Motion> {
        let span = self
            .time
            .replace(now)
            .map(|t| now.saturating_duration_since(t))
            .filter(|&s| s > interval && s <= Duration::from_millis(40));
        let mut next = HashMap::with_capacity(self.poses.len());
        let key = |m: &Mesh| Arc::as_ptr(&m.0).addr();
        for (mesh, model) in draws.clone() {
            let Some(model) = model else { continue };
            // Multiple parts may repeat one pose. A mesh at distinct positions
            // has no reliable object identity, even when draw order is stable.
            next.entry(key(mesh))
                .and_modify(|p: &mut Option<Pose>| {
                    if p.as_ref().is_some_and(|v| v.model != model) {
                        *p = None;
                    }
                })
                .or_insert_with(|| {
                    let change = span
                        .and_then(|_| self.poses.get(&key(mesh))?.as_ref())
                        .filter(|old| mesh.matches(&old.mesh))
                        .and_then(|old| old.model.between(&model));
                    Some(Pose {
                        mesh: mesh.clone(),
                        model,
                        change,
                    })
                });
        }
        self.poses = next;
        let span = span?;
        if !self
            .poses
            .values()
            .flatten()
            .any(|pose| pose.change.is_some())
        {
            return None;
        }
        let changes = draws
            .map(|(mesh, model)| {
                model?;
                self.poses.get(&key(mesh))?.as_ref()?.change.clone()
            })
            .collect();
        Some(Motion {
            start: now,
            span,
            interval,
            changes,
        })
    }
}
impl Motion {
    pub fn compatible_rate(&self, interval: Duration) -> bool {
        interval < self.span
    }

    pub fn step(&self, now: Instant) -> Option<Step<'_>> {
        let elapsed = now.saturating_duration_since(self.start);
        (elapsed < self.span).then(|| Step {
            remaining: 1. - elapsed.as_secs_f32() / self.span.as_secs_f32(),
            changes: &self.changes,
        })
    }
}
impl Step<'_> {
    pub fn local(self, index: usize) -> Option<Matrix> {
        let Transition::Rigid(change) = self.changes.get(index)?.as_ref()? else {
            return None;
        };
        Some(change.local(self.remaining))
    }
}
pub(super) fn column(local: &Matrix, values: [f32; 4], normal: bool) -> [f32; 4] {
    let mut result = local.map(|r| dot(r, values) + r[3] * values[3]);
    if normal {
        result[3] = 0.;
    }
    result
}

#[cfg(test)]
mod tests;
