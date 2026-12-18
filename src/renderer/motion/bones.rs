//! One D3D9 palette stores each affine transform as three float4 columns.
//! Only the per-frame parameter buffer is changed. Each refresh samples the
//! original pose, so roundoff never accumulates between redraws.
use super::{Change, Matrix, Step, Transition, column};
use crate::executor::{Executor, Report};
use std::ffi::c_void;
use std::ops::Range;
use std::sync::Arc;

#[derive(Clone, Copy)]
pub(super) struct Joint {
    first: usize,
    delta: Change,
}

fn unpack(cols: &[[f32; 4]]) -> Matrix {
    std::array::from_fn(|r| [cols[0][r], cols[1][r], cols[2][r], f32::from(r == 3)])
}

pub(super) fn between(old: &[[f32; 4]], current: &[[f32; 4]]) -> Option<Arc<[Joint]>> {
    if old.len() != current.len() || !old.len().is_multiple_of(3) || old.len() > 256 * 3 {
        return None;
    }
    let mut joints = Vec::new();
    for (i, (a, b)) in old.chunks_exact(3).zip(current.chunks_exact(3)).enumerate() {
        // Sparse indices leave zero columns for unused joints. Skip equal
        // entries, but reject the entire transition on a cut or deformation.
        if a != b {
            let delta = Change::between(&unpack(a), &unpack(b))?;
            joints.push(Joint {
                first: i * 3,
                delta,
            });
        }
    }
    (!joints.is_empty()).then(|| joints.into())
}

#[derive(Default)]
pub(in super::super) struct Animation {
    joints: Vec<Joint>,
}

struct Work<'a> {
    joints: &'a [Joint],
    remaining: f32,
    destination: *mut [f32; 4],
}

unsafe fn sample(arg: *const c_void, range: Range<usize>) {
    // SAFETY: apply checks the last offset. append records ascending,
    // disjoint triples. Each worker exclusively owns the triples in its range.
    let job = unsafe { &*arg.cast::<Work<'_>>() };
    for joint in &job.joints[range] {
        let local = joint.delta.local(job.remaining);
        let columns =
            unsafe { std::slice::from_raw_parts_mut(job.destination.add(joint.first), 3) };
        for axis in columns {
            *axis = column(&local, *axis, false);
        }
    }
}

impl Animation {
    pub fn clear(&mut self) {
        self.joints.clear();
    }

    pub fn append(&mut self, step: Step<'_>, index: usize, first: usize, count: usize) {
        let Some(Some(Transition::Skeleton(changes))) = step.changes.get(index) else {
            return;
        };
        // The lifetime of the parameter vector is independent of the history.
        // Retain offsets only, since adding the next draw can move the vector.
        if self.joints.last().is_some_and(|j| j.first + 3 > first)
            || changes.last().is_some_and(|j| j.first + 3 > count)
            || first.checked_add(count).is_none()
        {
            return;
        }
        self.joints.extend(changes.iter().map(|j| Joint {
            first: first + j.first,
            delta: j.delta,
        }));
    }

    pub fn apply(&self, step: Step<'_>, pool: &Executor, buffer: &mut [[f32; 4]]) -> Report {
        if self
            .joints
            .last()
            .is_none_or(|j| j.first + 3 > buffer.len())
        {
            return Report::default();
        }
        let job = Work {
            joints: &self.joints,
            remaining: step.remaining,
            destination: buffer.as_mut_ptr(),
        };
        // SAFETY: dispatch joins all workers before the buffer can move or
        // be uploaded. Only the CPU-side shadow of this render pass is mutable.
        unsafe {
            pool.dispatch_tiled(
                self.joints.len(),
                4096,
                64,
                sample,
                std::ptr::from_ref(&job).cast(),
            )
        }
    }
}

#[test]
#[ignore = "compares dispatch costs for different joint counts"]
fn measure_pose_sampling() {
    use super::super::IDENTITY;
    use std::time::Instant;
    let parallel = Executor::new(7).unwrap();
    let local = Executor::new(0).unwrap();
    let mut target = IDENTITY;
    target[3][0] = 0.5;
    let delta = Change::between(&IDENTITY, &target).unwrap();
    let step = Step {
        remaining: 0.5,
        changes: &[],
    };
    for count in [256, 512, 1024, 2048, 4096, 8192, 16384, 32768] {
        let changes = Animation {
            joints: (0..count)
                .map(|i| Joint {
                    first: i * 3,
                    delta,
                })
                .collect(),
        };
        let baseline = (0..count * 3)
            .map(|n| target.map(|row| row[n % 3]))
            .collect::<Vec<_>>();
        let mut data = baseline.clone();
        let mut runs = [Vec::new(), Vec::new()];
        let mut report = Report::default();
        for k in 0..144 {
            let code = usize::from(matches!(k % 4, 1 | 2));
            data.copy_from_slice(&baseline);
            let start = Instant::now();
            let work = changes.apply(step, [&local, &parallel][code], &mut data);
            let elapsed = start.elapsed().as_nanos();
            if k >= 16 {
                runs[code].push(elapsed);
            }
            if code != 0 {
                report.merge(work);
            }
            assert!(
                data.chunks_exact(3).all(|c| c[0][3] == 0.25
                    && c[1] == [0., 1., 0., 0.]
                    && c[2] == [0., 0., 1., 0.])
            );
        }
        let [one, many] = runs.map(|mut times| {
            times.sort_unstable();
            (times[31] + times[32]) / 2
        });
        println!(
            "motion bones={count} local_ns={one} pool_ns={many} helpers={} mask={:08X} peak={}",
            report.offloaded, report.cpu_mask, report.peak
        );
    }
}
