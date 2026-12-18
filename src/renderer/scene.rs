use super::assets::{Mesh, Texture};
use crate::executor::{Executor, Report};
use std::ffi::c_void;
use std::ops::Range;

/// Row vectors, left-to-right composition. Translation occupies row 3.
pub type Matrix = [[f32; 4]; 4];
pub const IDENTITY: Matrix = [
    [1., 0., 0., 0.],
    [0., 1., 0., 0.],
    [0., 0., 1., 0.],
    [0., 0., 0., 1.],
];

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Vertex {
    pub position: [f32; 3],
    pub rgba: [u8; 4],
    pub uv: [f32; 2],
    /// One for world coordinates. Screen-space vertices retain the source 1/w.
    pub rhw: f32,
}
impl Default for Vertex {
    fn default() -> Self {
        Self {
            position: [0.; 3],
            rgba: [255; 4],
            uv: [0.; 2],
            rhw: 1.,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Blend {
    #[default]
    Opaque,
    Alpha,
    Additive,
    Overlay,
    Copy,
    LegacyAlpha,
    LegacyOverlay,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cull {
    #[default]
    None,
    Clockwise,
    CounterClockwise,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MipFilter {
    #[default]
    Disabled,
    Point,
    Linear,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sampling {
    pub mip: MipFilter,
    pub point_min: bool,
    pub point_mag: bool,
    pub clamp_u: bool,
    pub clamp_v: bool,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RasterState {
    pub cull: Cull,
    /// Inclusive left/top, exclusive right/bottom in render-target pixels.
    pub scissor: Option<[u32; 4]>,
    pub sampling: Sampling,
}

#[derive(Clone)]
pub struct Draw {
    pub mesh: Mesh,
    pub texture: Option<Texture>,
    pub world: Matrix,
    pub tint: [u8; 4],
    pub alpha_test: u8,
    pub blend: Blend,
    pub raster: RasterState,
}
impl Draw {
    pub fn new(mesh: Mesh) -> Self {
        Self {
            mesh,
            texture: None,
            world: IDENTITY,
            tint: [255; 4],
            alpha_test: 0,
            blend: Blend::Opaque,
            raster: Default::default(),
        }
    }
    pub(super) fn same_state(&self, next: &Self) -> bool {
        self.mesh.matches(&next.mesh)
            && self.blend == next.blend
            && self.raster == next.raster
            && match (&self.texture, &next.texture) {
                (Some(a), Some(b)) => a.matches(b),
                (None, None) => true,
                _ => false,
            }
    }
}

#[derive(Clone)]
pub struct Frame {
    pub clear: [f32; 4],
    pub view_projection: Matrix,
    pub draws: Vec<Draw>,
}
impl Default for Frame {
    fn default() -> Self {
        Self {
            clear: [0., 0., 0., 1.],
            view_projection: IDENTITY,
            draws: Vec::new(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Bounds {
    low: [f32; 3],
    high: [f32; 3],
}
impl Bounds {
    pub fn from_vertices(input: &[Vertex]) -> Option<Self> {
        let mut low = [f32::INFINITY; 3];
        let mut high = [f32::NEG_INFINITY; 3];
        for v in input {
            if !v.position.iter().chain(&v.uv).all(|c| c.is_finite())
                || !v.rhw.is_finite()
                || v.rhw <= 0.
                || !v.rhw.recip().is_finite()
            {
                return None;
            }
            for axis in 0..3 {
                low[axis] = low[axis].min(v.position[axis]);
                high[axis] = high[axis].max(v.position[axis]);
            }
        }
        (!input.is_empty()).then_some(Self { low, high })
    }

    fn visible(&self, clip: &Matrix) -> bool {
        // Maximise each homogeneous clip inequality over the local box. The near
        // plane in Direct3D is z >= 0. No perspective divide across the eye plane.
        for (axis, sign, w) in [
            (0, 1., 1.),
            (0, -1., 1.),
            (1, 1., 1.),
            (1, -1., 1.),
            (2, 1., 0.),
            (2, -1., 1.),
        ] {
            let coefficient = |r: usize| clip[r][3] * w + sign * clip[r][axis];
            let mut max = coefficient(3);
            let mut scale = max.abs();
            for r in 0..3 {
                let c = coefficient(r);
                let term = c * if c < 0. { self.low[r] } else { self.high[r] };
                max += term;
                scale += term.abs();
            }
            if max < -8. * f32::EPSILON * scale.max(1.) {
                return false;
            }
        }
        true
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Instance {
    pub clip: Matrix,
    pub tint: [u8; 4],
    pub cutoff: f32,
}
const _: () = assert!(size_of::<Vertex>() == 28 && size_of::<Instance>() == 72);

pub fn compose(left: &Matrix, right: &Matrix) -> Matrix {
    left.map(|row| {
        std::array::from_fn(|c| {
            row[0] * right[0][c]
                + row[1] * right[1][c]
                + row[2] * right[2][c]
                + row[3] * right[3][c]
        })
    })
}

struct Work<'a> {
    frame: &'a Frame,
    slots: *mut Option<Instance>,
}

unsafe fn project(arg: *const c_void, range: Range<usize>) {
    // SAFETY: dispatch partitions a pre-sized array. The immutable frame and its
    // asset references live through the synchronous join. No GPU calls on helpers.
    let job = unsafe { &*arg.cast::<Work<'_>>() };
    for i in range {
        let draw = unsafe { job.frame.draws.get_unchecked(i) };
        let clip = if draw.blend == Blend::Overlay {
            draw.world
        } else {
            compose(&draw.world, &job.frame.view_projection)
        };
        let keep =
            clip.iter().flatten().all(|v| v.is_finite()) && draw.mesh.0.bounds.visible(&clip);
        let value = keep.then_some(Instance {
            clip,
            tint: draw.tint,
            cutoff: f32::from(draw.alpha_test) / 255.,
        });
        unsafe {
            job.slots.add(i).write(value);
        }
    }
}

pub(super) struct Group {
    pub state: usize,
    pub base: u32,
    pub count: u32,
}

#[derive(Default)]
pub(super) struct Commands {
    slots: Vec<Option<Instance>>,
    pub instances: Vec<Instance>,
    pub groups: Vec<Group>,
}
impl Commands {
    pub fn prepare(&mut self, frame: &Frame, pool: &Executor) -> Report {
        let n = frame.draws.len();
        self.slots.resize(n, None);
        let job = Work {
            frame,
            slots: self.slots.as_mut_ptr(),
        };
        // SAFETY: all ranges fit both slices and project cannot unwind.
        let result = unsafe { pool.dispatch(n, 1024, project, std::ptr::from_ref(&job).cast()) };
        self.instances.clear();
        self.groups.clear();
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(instance) = slot else { continue };
            let base = self.instances.len() as u32;
            self.instances.push(*instance);
            // Only merge adjacent compatible draws. Preserve equal-depth ordering,
            // alpha composition and overlay boundaries.
            if let Some(last) = self.groups.last_mut()
                && frame.draws[last.state].same_state(&frame.draws[index])
            {
                last.count += 1;
            } else {
                self.groups.push(Group {
                    state: index,
                    base,
                    count: 1,
                });
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clips_in_d3d_homogeneous_coordinates() {
        let b = Bounds {
            low: [-0.25; 3],
            high: [0.25; 3],
        };
        for (axis, edge, outside) in [
            (0, -1.25, -1.26),
            (0, 1.25, 1.26),
            (1, -1.25, -1.26),
            (1, 1.25, 1.26),
            (2, -0.25, -0.26),
            (2, 1.25, 1.26),
        ] {
            let mut m = IDENTITY;
            m[3][axis] = edge;
            assert!(b.visible(&m));
            m[3][axis] = outside;
            assert!(!b.visible(&m));
        }
        let mut projection = IDENTITY;
        projection[3][3] = 0.;
        projection[2][3] = 1.;
        assert!(b.visible(&projection));
        projection[3][3] = -1.;
        assert!(!b.visible(&projection));
    }
    #[test]
    fn row_transform_order() {
        let mut translate = IDENTITY;
        translate[3][0] = 7.;
        let mut scale = IDENTITY;
        scale[0][0] = 3.;
        assert_eq!(compose(&translate, &scale)[3][0], 21.);
        assert_eq!(compose(&scale, &translate)[3][0], 7.);
    }
}
