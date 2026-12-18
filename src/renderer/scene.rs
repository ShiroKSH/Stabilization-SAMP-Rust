use super::assets::{Assets, Mesh, Texture};
use crate::executor::{Executor, Report};
use std::ffi::c_void;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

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
    Fixed(super::FixedBlend),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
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
#[repr(u8)]
pub enum Anisotropy {
    #[default]
    Off = 0,
    X2 = 1,
    X4 = 2,
    X8 = 3,
    X16 = 4,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sampling {
    pub mip: MipFilter,
    pub anisotropy: Anisotropy,
    pub point_min: bool,
    pub point_mag: bool,
    pub clamp_u: bool,
    pub clamp_v: bool,
}
impl Sampling {
    pub(super) fn supports_anisotropy(self) -> bool {
        !self.point_min && !self.point_mag && self.mip != MipFilter::Point
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RasterState {
    pub cull: Cull,
    /// Inclusive left/top, exclusive right/bottom in render-target pixels.
    pub scissor: Option<[u32; 4]>,
    pub sampling: Sampling,
}

#[derive(Clone, Copy, Debug)]
pub enum FogCurve {
    Linear { start: f32, end: f32 },
    Exponential(f32),
    ExponentialSquared(f32),
}

#[derive(Clone, Copy, Debug)]
pub enum FogDepth {
    /// Interpolated Z from vertices that were already in screen space.
    PixelZ,
    /// Homogeneous Z before the perspective divide.
    ClipZ,
    PixelW,
    /// Camera-space Z column of the local-to-view transform.
    Vertex([f32; 4]),
}

/// Per-instance parameters. The default bypasses fog, including for HUD draws.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fog {
    color_curve: [u8; 4],
    depth: u32,
    parameters: [f32; 2],
    view_z: [f32; 4],
}

impl Fog {
    pub(super) fn vertex_alpha([r, g, b]: [u8; 3]) -> Self {
        Self {
            color_curve: [r, g, b, 0],
            depth: 6,
            ..Default::default()
        }
    }

    pub(super) fn with_range(mut self) -> Self {
        self.depth = 5;
        self
    }

    pub(super) fn needs_eye_position(&self) -> bool {
        self.depth == 5
    }

    pub fn new(
        [r, g, b]: [u8; 3],
        curve: FogCurve,
        depth: FogDepth,
    ) -> windows::core::Result<Self> {
        let (mode, parameters) = match curve {
            FogCurve::Linear { start, end }
                if start.is_finite()
                    && end.is_finite()
                    && end > start
                    && (end - start).is_finite() =>
            {
                (1, [start, end])
            }
            FogCurve::Exponential(d) if d.is_finite() && d >= 0. => (2, [d, 0.]),
            FogCurve::ExponentialSquared(d) if d.is_finite() && d >= 0. => (3, [d, 0.]),
            _ => return Err(super::invalid("invalid fog parameters")),
        };
        let (depth, view_z) = match depth {
            FogDepth::PixelZ => (1, [0.; 4]),
            FogDepth::ClipZ => (4, [0.; 4]),
            FogDepth::PixelW => (2, [0.; 4]),
            FogDepth::Vertex(z) if z.iter().all(|c| c.is_finite()) => (3, z),
            _ => return Err(super::invalid("invalid fog depth")),
        };
        Ok(Self {
            color_curve: [r, g, b, mode],
            depth,
            parameters,
            view_z,
        })
    }
}

/// A fixed-function stage. Default multiplies the texture and current colour.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
#[repr(C)]
pub struct TextureStage {
    pub(super) operations: u32,
    pub(super) factor: [u8; 4],
}

/// Row-vector mapping from (u, v, 1) to (s, t, q). The pixel shader
/// divides by q after interpolation, independently for each texture.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct TextureTransform([[f32; 3]; 3]);
impl TextureTransform {
    pub fn new(rows: [[f32; 3]; 3]) -> windows::core::Result<Self> {
        if !rows.iter().flatten().all(|v| v.is_finite()) || rows.iter().all(|row| row[2] == 0.) {
            return Err(super::invalid("invalid texture transform"));
        }
        Ok(Self(rows))
    }

    fn append(self, parameters: &mut Vec<[f32; 4]>) {
        for col in 0..3 {
            parameters.push([self.0[0][col], self.0[1][col], self.0[2][col], 0.]);
        }
    }
}

#[derive(Clone, Default)]
pub struct TextureLayer {
    pub texture: Option<Texture>,
    pub stage: TextureStage,
    pub sampling: Sampling,
    pub uv1: bool,
    pub uv_transform: Option<TextureTransform>,
}

fn same_texture(left: &Option<Texture>, right: &Option<Texture>) -> bool {
    match (left, right) {
        (Some(a), Some(b)) => a.matches(b),
        (None, None) => true,
        _ => false,
    }
}

/// Bits 0, 1 and 2 allow an alpha value below, equal to or above the reference.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum AlphaComparison {
    Never = 0,
    Less = 1,
    Equal = 2,
    LessEqual = 3,
    Greater = 4,
    NotEqual = 5,
    #[default]
    GreaterEqual = 6,
    Always = 7,
}
impl AlphaComparison {
    fn encode(self, reference: u8) -> u32 {
        if self == Self::Always || (self == Self::GreaterEqual && reference == 0) {
            return 0;
        }
        ((self as u32 + 1) << 8) | u32::from(reference)
    }
}

#[derive(Clone)]
pub struct Draw {
    pub(super) copy_phase: u8,
    pub(super) viewport: Option<windows::Win32::Graphics::Direct3D11::D3D11_VIEWPORT>,
    pub(super) depth_pass: Option<super::merger::Clear<f32>>,
    pub(super) output: Option<super::merger::Binding>,
    pub(super) program: Option<super::shaders::Binding>,
    pub(super) pose: Option<std::sync::Arc<[[f32; 4]]>>,
    pub mesh: Mesh,
    pub texture: Option<Texture>,
    pub stage: TextureStage,
    pub uv1: bool,
    pub uv_transform: Option<TextureTransform>,
    pub detail: Option<TextureLayer>,
    pub world: Matrix,
    pub tint: [u8; 4],
    pub alpha_test: u8,
    /// An explicit comparison uses the eight-bit D3D9 alpha test. None keeps
    /// the original continuous cutoff used by the scene API and the C bridge.
    pub alpha_comparison: Option<AlphaComparison>,
    pub blend: Blend,
    pub raster: RasterState,
    pub fog: Fog,
    pub lighting: Option<super::Lighting>,
}
impl Draw {
    pub fn new(mesh: Mesh) -> Self {
        Self {
            copy_phase: 0,
            viewport: None,
            output: None,
            depth_pass: None,
            program: None,
            pose: None,
            mesh,
            texture: None,
            stage: TextureStage::default(),
            uv1: false,
            uv_transform: None,
            detail: None,
            world: IDENTITY,
            tint: [255; 4],
            alpha_test: 0,
            alpha_comparison: None,
            blend: Blend::Opaque,
            raster: Default::default(),
            fog: Fog::default(),
            lighting: None,
        }
    }
    fn detail_transform(&self) -> Option<TextureTransform> {
        self.detail.as_ref().and_then(|d| d.uv_transform)
    }
    fn invalid_for(&self, assets: &Assets, [width, height]: [u32; 2]) -> bool {
        if !assets.owns(&self.mesh, self.texture.as_ref())
            || self.mesh.quad().is_some() && (self.lighting.is_some() || self.custom_vertex())
            || self
                .program
                .as_ref()
                .is_some_and(|p| !p.program.ready_on(assets))
            || self.pose.is_some()
                && (self.mesh.0.blend_vertices.is_none()
                    || self.lighting.is_some()
                    || self.custom_vertex())
            || self
                .lighting
                .as_ref()
                .is_some_and(|l| l.shaded || l.vertex_specular)
                && self.mesh.0.light_vertices.is_none()
        {
            return true;
        }
        // A vertex shader can generate TEXCOORD1 even when the mesh lacks it.
        if !self.mesh.quad().map_or(self.mesh.0.has_uv1, |q| q.uv1)
            && (self.uv1 || self.detail.as_ref().is_some_and(|layer| layer.uv1))
            && !self.custom_vertex()
        {
            return true;
        }
        let unsupported = |s: Sampling| s.anisotropy != Anisotropy::Off && !s.supports_anisotropy();
        unsupported(self.raster.sampling)
            || self.detail.as_ref().is_some_and(|layer| {
                !assets.owns(&self.mesh, layer.texture.as_ref()) || unsupported(layer.sampling)
            })
            || self
                .raster
                .scissor
                .is_some_and(|[x, y, r, b]| x > r || y > b || r > width || b > height)
    }
    pub(super) fn parameter_rows(&self) -> usize {
        self.lighting.as_ref().map_or(0, |light| light.rows.len())
            + self.mesh.quad().map_or(0, |q| q.rows.len())
            + self.pose.as_ref().map_or(0, |rows| rows.len())
            + self.program.as_ref().map_or(0, |b| b.values.len())
            + 3 * (usize::from(self.uv_transform.is_some())
                + usize::from(self.detail_transform().is_some()))
    }
    pub(super) fn same_state(&self, next: &Self) -> bool {
        self.copy_phase == next.copy_phase
            && self.mesh.matches(&next.mesh)
            && self.viewport == next.viewport
            && self.depth_pass == next.depth_pass
            && self.pose.is_some() == next.pose.is_some()
            && self.output == next.output
            && match (&self.program, &next.program) {
                (Some(a), Some(b)) => std::sync::Arc::ptr_eq(&a.program, &b.program),
                (None, None) => true,
                _ => false,
            }
            && self.blend == next.blend
            && self.raster == next.raster
            && same_texture(&self.texture, &next.texture)
            && match (&self.detail, &next.detail) {
                (Some(a), Some(b)) => {
                    a.sampling == b.sampling && same_texture(&a.texture, &b.texture)
                }
                (None, None) => true,
                _ => false,
            }
    }

    pub(super) fn custom_vertex(&self) -> bool {
        self.program
            .as_ref()
            .is_some_and(|p| p.program.custom_vertex())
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
    pub low: [f32; 3],
    pub high: [f32; 3],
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
    pub cutoff: u32,
    pub fog: Fog,
    pub light_base: u32,
    pub stage: TextureStage,
    pub detail: TextureStage,
    pub coords: u32,
}
const _: () = assert!(size_of::<Vertex>() == 28 && size_of::<Instance>() == 128);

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
    assets: &'a Assets,
    extent: [u32; 2],
    rows: AtomicUsize,
    correction: Option<Matrix>,
    motion: Option<super::motion::Step<'a>>,
    slots: *mut Option<Instance>,
}

unsafe fn project(arg: *const c_void, range: Range<usize>) {
    // SAFETY: dispatch partitions a pre-sized array. The immutable frame and its
    // asset references live through the synchronous join. No GPU calls on helpers.
    let job = unsafe { &*arg.cast::<Work<'_>>() };
    let mut rows = 0usize;
    for i in range {
        let draw = unsafe { job.frame.draws.get_unchecked(i) };
        // Validate even culled objects. A failed tile invalidates the whole
        // frame before the owner can consume any partial results.
        if draw.invalid_for(job.assets, job.extent) {
            job.rows.store(usize::MAX, Relaxed);
            return;
        }
        rows = rows.saturating_add(draw.parameter_rows());
        let mut fog = draw.fog;
        let world = if let Some(local) = job.motion.and_then(|step| step.local(i)) {
            if fog.depth == 3 {
                fog.view_z = super::motion::column(&local, fog.view_z, false);
            }
            compose(&local, &draw.world)
        } else {
            draw.world
        };
        let clip = if draw.blend == Blend::Overlay || draw.custom_vertex() {
            world
        } else if let Some(adjusted) = &job.correction
            && super::occlusion::depth(draw.blend).0
        {
            compose(&world, adjusted)
        } else {
            compose(&world, &job.frame.view_projection)
        };
        let keep = clip.iter().flatten().all(|v| v.is_finite())
            && (draw.custom_vertex() || draw.pose.is_some() || draw.mesh.bounds().visible(&clip));
        let value = keep.then_some(Instance {
            clip,
            tint: draw.tint,
            cutoff: draw
                .alpha_comparison
                .map_or(u32::from(draw.alpha_test), |op| op.encode(draw.alpha_test)),
            fog,
            light_base: 0,
            stage: draw.stage,
            detail: draw
                .detail
                .as_ref()
                .map_or_else(TextureStage::default, |d| d.stage),
            coords: u32::from(draw.uv1)
                | (u32::from(draw.detail.as_ref().is_some_and(|d| d.uv1)) << 1),
        });
        unsafe {
            job.slots.add(i).write(value);
        }
    }
    if rows != 0 {
        job.rows
            .update(Relaxed, Relaxed, |n| n.saturating_add(rows));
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
    animation: super::motion::Animation,
    pub joint_work: Report,
    pub instances: Vec<Instance>,
    pub parameters: Vec<[f32; 4]>,
    pub groups: Vec<Group>,
}
impl Commands {
    pub fn prepare(
        &mut self,
        frame: &Frame,
        pool: &Executor,
        assets: &Assets,
        extent: [u32; 2],
        correction: Option<&Matrix>,
        motion: Option<super::motion::Step<'_>>,
    ) -> windows::core::Result<Report> {
        if frame.draws.len() > 262_144
            || !frame
                .clear
                .iter()
                .chain(frame.view_projection.iter().flatten())
                .all(|v| v.is_finite())
        {
            return Err(super::invalid("invalid frame or foreign device"));
        }
        let n = frame.draws.len();
        self.slots.resize(n, None);
        let job = Work {
            frame,
            assets,
            extent,
            rows: AtomicUsize::new(0),
            correction: correction.map(|c| compose(&frame.view_projection, c)),
            motion,
            slots: self.slots.as_mut_ptr(),
        };
        // SAFETY: all ranges fit both slices and project cannot unwind.
        let result = unsafe { pool.dispatch(n, 1024, project, std::ptr::from_ref(&job).cast()) };
        if job.rows.into_inner() > 1 << 22 {
            return Err(super::invalid("invalid frame or foreign device"));
        }
        self.instances.clear();
        self.parameters.clear();
        self.groups.clear();
        self.animation.clear();
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(instance) = slot else { continue };
            let base = self.instances.len() as u32;
            let mut item = *instance;
            let draw = &frame.draws[index];
            if let Some(binding) = &draw.program {
                let offsets = binding.append(&mut self.parameters);
                // A custom vertex stage replaces fixed lighting. Keep both
                // texture operations intact when the pixel stage is fixed.
                if binding.program.custom_vertex() {
                    item.light_base = offsets.operations;
                }
                if binding.program.custom_pixel() {
                    item.stage = offsets;
                }
            }
            if let Some(quad) = draw.mesh.quad() {
                item.light_base = self.parameters.len() as u32;
                self.parameters.extend_from_slice(&quad.rows);
            } else if let Some(rows) = &draw.pose {
                item.light_base = self.parameters.len() as u32;
                if let Some(step) = motion {
                    self.animation
                        .append(step, index, self.parameters.len(), rows.len());
                }
                self.parameters.extend_from_slice(rows);
            } else if let Some(light) = &draw.lighting {
                // Row count is capped at 2^22. Reserve the high bits for
                // calculated lighting and unlit vertex highlights.
                item.light_base = self.parameters.len() as u32
                    | (u32::from(light.shaded) << 31)
                    | (u32::from(light.vertex_specular) << 30);
                let start = self.parameters.len();
                self.parameters.extend_from_slice(&light.rows);
                if let Some(local) = motion.and_then(|step| step.local(index)) {
                    for (i, row) in self.parameters[start..].iter_mut().take(6).enumerate() {
                        *row = super::motion::column(&local, *row, i >= 3);
                    }
                }
            }
            // Bits 0 and 1 choose the UV set. Bits 2 and 3 select matrices.
            // Keep the row offset in the instance so compaction preserves it.
            let detail = draw.detail_transform();
            if draw.uv_transform.is_some() || detail.is_some() {
                item.coords |= (self.parameters.len() as u32) << 4;
                if let Some(matrix) = draw.uv_transform {
                    item.coords |= 4;
                    matrix.append(&mut self.parameters);
                }
                if let Some(matrix) = detail {
                    item.coords |= 8;
                    matrix.append(&mut self.parameters);
                }
            }
            self.instances.push(item);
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
        self.joint_work = motion.map_or_else(Report::default, |step| {
            self.animation.apply(step, pool, &mut self.parameters)
        });
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parallel_checks_cover_hidden_geometry_and_recover_after_failure() {
        let (assets, _ctx) = Assets::create(super::super::Driver::Warp).unwrap();
        let mesh = assets.mesh(&[Vertex::default(); 3], &[0, 1, 2]).unwrap();
        let mut hidden = Draw::new(mesh.clone());
        hidden.world[3][0] = 2.;
        hidden.lighting = Some(super::super::Lighting {
            rows: vec![[0.; 4]; 1024].into(),
            shaded: false,
            vertex_specular: false,
        });
        let mut frame = Frame {
            draws: vec![hidden.clone(); 4096],
            ..Default::default()
        };
        let pool = Executor::new(7).unwrap();
        let mut commands = Commands::default();
        let prepare = |cmd: &mut Commands, frame: &Frame| {
            cmd.prepare(frame, &pool, &assets, [64, 64], None, None)
        };
        assert!(prepare(&mut commands, &frame).unwrap().scheduled);
        assert!(commands.parameters.is_empty());
        frame.draws.push(hidden);
        assert!(prepare(&mut commands, &frame).is_err());
        frame.draws.pop();
        frame.draws[0] = Draw::new(mesh);
        for i in [1, 128, 2051, 4095] {
            frame.draws[i].raster.scissor = Some([0, 0, 65, 64]);
            assert!(prepare(&mut commands, &frame).is_err());
            frame.draws[i].raster.scissor = None;
        }
        prepare(&mut commands, &frame).unwrap();
        assert_eq!((commands.instances.len(), commands.groups.len()), (1, 1));
        assert_eq!(commands.groups[0].state, 0);
    }

    #[test]
    #[ignore = "CPU timing for frame preparation with immutable device assets"]
    fn measure_frame_preparation() {
        use std::{hint::black_box, time::Instant};
        let (assets, _ctx) = Assets::create(super::super::Driver::Warp).unwrap();
        let mesh = assets.mesh(&[Vertex::default(); 3], &[0, 1, 2]).unwrap();
        let white = assets.texture(1, 1, &[[255; 4]]).unwrap();
        let matrix = TextureTransform::new([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]).unwrap();
        let mut commands = Commands::default();
        for n in [128, 5304, 16384] {
            let frame = Frame {
                draws: (0..n)
                    .map(|i| {
                        let mut draw = Draw::new(mesh.clone());
                        draw.world[3][0] = if i % 5 == 4 {
                            2.
                        } else {
                            (i % 64) as f32 / 64.
                        };
                        draw.texture = Some(white.clone());
                        if i % 3 == 0 {
                            draw.detail = Some(TextureLayer {
                                texture: Some(white.clone()),
                                uv_transform: Some(matrix),
                                ..Default::default()
                            });
                        }
                        draw
                    })
                    .collect(),
                ..Default::default()
            };
            for helpers in [0, 7] {
                let pool = Executor::new(helpers).unwrap();
                let mut times = Vec::new();
                let mut mask = 0;
                let repeats = if n < 1024 { 64 } else { 4 };
                for pass in 0..111 {
                    let start = Instant::now();
                    for _ in 0..repeats {
                        let report = commands
                            .prepare(black_box(&frame), &pool, &assets, [128, 64], None, None)
                            .unwrap();
                        mask |= report.cpu_mask;
                        black_box(&commands);
                    }
                    let ns = start.elapsed().as_nanos() / repeats;
                    if pass >= 10 {
                        times.push(ns);
                    }
                }
                times.sort_unstable();
                assert_eq!(commands.instances.len(), n - n / 5);
                assert_eq!(
                    commands.parameters.len(),
                    (0..n).filter(|i| i % 5 != 4 && i % 3 == 0).count() * 3
                );
                println!(
                    "prepare items={n} lanes={} mask={mask:08X} median_ns={} p95_ns={}",
                    pool.lanes(),
                    times[50],
                    times[95]
                );
            }
        }
    }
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
