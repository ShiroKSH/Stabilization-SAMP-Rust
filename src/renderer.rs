//! Retained geometry, parallel visibility and an immediate Direct3D 11 context.
macro_rules! shader {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".cso")).as_slice()
    };
}
mod assets;
mod blit;
pub mod bridge;
pub mod camera;
mod compiler;
pub mod d3d9;
pub mod device9;
mod display;
mod horizon;
#[cfg(target_arch = "x86")]
mod hud;
mod lighting;
mod motion;
pub use lighting::Lighting;
mod occlusion;
pub use occlusion::{Occlusion, OcclusionCounts};
mod merger;
mod pipeline;
mod scene;
mod shaders;
mod sharing;
pub use sharing::SharedFrames;
mod target;
mod worker;
use crate::executor::{Executor, Report};
pub use assets::{Assets, Mesh, Texture};
pub use pipeline::FixedBlend;
use pipeline::{Pipeline, VertexMode};
pub use scene::{
    AlphaComparison, Anisotropy, Blend, Cull, Draw, Fog, FogCurve, FogDepth, Frame, IDENTITY,
    Matrix, MipFilter, RasterState, Sampling, TextureLayer, TextureStage, TextureTransform, Vertex,
    compose,
};
use scene::{Commands, Instance};
use target::{Stream, Target};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG};
use windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT;
use windows::core::{Error, Result};
pub use worker::{Progress, RenderWorker};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Driver {
    Hardware,
    Warp,
}

fn invalid(description: &str) -> Error {
    Error::new(E_INVALIDARG, description)
}
fn output<T>(create: impl FnOnce(*mut Option<T>) -> Result<()>) -> Result<T> {
    let mut slot = None;
    create(&mut slot)?;
    slot.ok_or_else(|| Error::new(E_FAIL, "missing Direct3D object"))
}

#[derive(Clone, Copy, Debug)]
pub struct FrameStats {
    pub preparation: Report,
    pub joint_work: Report,
    pub colour_copies: usize,
    pub culled: usize,
    pub instances: usize,
    /// Depth candidates, not a readback of the GPU survivor count.
    pub occlusion_tests: usize,
    /// Completed, non-blocking sample of an earlier automatic pass.
    pub occlusion_sample: Option<OcclusionCounts>,
    pub ambient_occlusion: bool,
    pub late_camera: bool,
    pub draws: usize,
}

pub struct Renderer {
    assets: Assets,
    context: ID3D11DeviceContext,
    target: Target,
    pipeline: Pipeline,
    white: Texture,
    commands: Commands,
    stream: Stream,
    parameters: lighting::ParameterStream,
    occlusion: occlusion::Filter,
    ambient: Option<horizon::Pass>,
    display: Option<display::Display>,
    publisher: Option<sharing::Publisher>,
}
impl Renderer {
    pub fn new(driver: Driver, width: u32, height: u32) -> Result<Self> {
        Self::with_samples(driver, width, height, 1)
    }
    pub fn with_samples(driver: Driver, width: u32, height: u32, samples: u32) -> Result<Self> {
        Self::create(driver, width, height, samples, false)
    }
    fn create(
        driver: Driver,
        width: u32,
        height: u32,
        samples: u32,
        stencil: bool,
    ) -> Result<Self> {
        let (assets, context) = Assets::create(driver)?;
        let target = Target::new(&assets.device, width, height, samples, stencil)?;
        let pipeline = Pipeline::new(&assets)?;
        let white = assets.texture(1, 1, &[[255; 4]])?;
        Ok(Self {
            assets,
            context,
            target,
            pipeline,
            white,
            commands: Commands::default(),
            stream: Stream::default(),
            parameters: Default::default(),
            occlusion: Default::default(),
            ambient: None,
            display: None,
            publisher: None,
        })
    }
    pub fn assets(&self) -> Assets {
        self.assets.clone()
    }
    pub fn size(&self) -> [u32; 2] {
        [self.target.width, self.target.height]
    }
    pub fn samples(&self) -> u32 {
        self.target.samples
    }
    pub fn set_occlusion(&mut self, mode: Occlusion) {
        self.occlusion.reset();
        self.occlusion.mode = mode;
    }

    /// Horizon-based ambient occlusion strength, in percent. Zero disables it.
    /// Submit the isolated projection with draw_with_projection for this pass.
    pub fn set_ambient_occlusion(&mut self, percent: u32) -> Result<()> {
        self.ambient = if percent == 0 {
            None
        } else {
            Some(horizon::Pass::new(
                &self.assets.device,
                self.samples(),
                percent,
            )?)
        };
        Ok(())
    }

    /// Read indirect draw counts for the last frame. This explicit diagnostic
    /// waits for the GPU. Ordinary draw and presentation never call it.
    pub fn occlusion_counts(&self) -> Result<Option<OcclusionCounts>> {
        self.occlusion.counts(&self.assets.device, &self.context)
    }
    pub fn occlusion_error(&self) -> Option<&Error> {
        self.occlusion.error.as_ref()
    }
    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.resize_target([width, height], self.samples())
    }

    fn resize_target(&mut self, [width, height]: [u32; 2], samples: u32) -> Result<()> {
        let resized = self.size() != [width, height];
        if resized || self.samples() != samples {
            if self.publisher.is_some() {
                return Err(invalid("detach shared output before resizing"));
            }
            let next = Target::new(
                &self.assets.device,
                width,
                height,
                samples,
                self.target.stencil,
            )?;
            // Only the depth sampler changes type between 1x and MSAA. Prepare
            // all replacements before changing the swap chain or active pass.
            let replacement = self
                .ambient
                .as_ref()
                .filter(|_| (self.samples() > 1) != (samples > 1))
                .map(|pass| horizon::Pass::new(&self.assets.device, samples, pass.percent))
                .transpose()?;
            if resized && let Some(display) = &self.display {
                display.resize(width, height)?;
            }
            if let Some(pass) = replacement {
                self.ambient = Some(pass);
            }
            self.target = next;
            self.occlusion.reset();
        }
        Ok(())
    }

    pub fn draw(&mut self, frame: &Frame, pool: &Executor) -> Result<FrameStats> {
        self.draw_with_projection(frame, pool, None)
    }

    /// The optional matrix must describe the perspective projection shared
    /// by all depth writers. Omit it for screen-space or mixed-camera frames.
    pub fn draw_with_projection(
        &mut self,
        frame: &Frame,
        pool: &Executor,
        projection: Option<&Matrix>,
    ) -> Result<FrameStats> {
        self.draw_with_camera(frame, pool, projection, None)
    }

    /// Apply relative motion to depth-tested geometry at preparation time.
    /// The sample must correspond to this exact frame and isolated projection.
    pub fn draw_with_camera(
        &mut self,
        frame: &Frame,
        pool: &Executor,
        projection: Option<&Matrix>,
        sample: Option<&camera::Sample>,
    ) -> Result<FrameStats> {
        let correction = sample
            .zip(projection)
            .and_then(|(mouse, lens)| mouse.correction(lens));
        self.draw_corrected(frame, pool, projection, correction.as_ref(), None)
    }

    fn draw_corrected(
        &mut self,
        frame: &Frame,
        pool: &Executor,
        projection: Option<&Matrix>,
        correction: Option<&Matrix>,
        motion: Option<motion::Step<'_>>,
    ) -> Result<FrameStats> {
        self.draw_composite(frame, pool, projection, correction, motion, &[])
    }

    fn draw_composite(
        &mut self,
        frame: &Frame,
        pool: &Executor,
        projection: Option<&Matrix>,
        correction: Option<&Matrix>,
        motion: Option<motion::Step<'_>>,
        copies: &[blit::Transfer],
    ) -> Result<FrameStats> {
        let preparation =
            self.commands
                .prepare(frame, pool, &self.assets, self.size(), correction, motion)?;
        let instances = self.commands.instances.len();
        let mut stats = FrameStats {
            preparation,
            joint_work: self.commands.joint_work,
            colour_copies: 0,
            culled: frame.draws.len() - instances,
            instances,
            occlusion_tests: 0,
            occlusion_sample: None,
            ambient_occlusion: false,
            late_camera: correction.is_some(),
            draws: self.commands.groups.len(),
        };
        let extent = self.size();
        let ctx = &self.context;
        let stream = if instances != 0 {
            Some(
                self.stream
                    .fill(&self.assets.device, ctx, &self.commands.instances)?,
            )
        } else {
            None
        };
        let parameters =
            self.parameters
                .fill(&self.assets.device, ctx, &self.commands.parameters)?;
        if let Some(src) = stream {
            self.occlusion.prepare(
                &self.assets.device,
                ctx,
                &self.target,
                src,
                &self.commands,
                frame,
            )?;
            stats.occlusion_tests = self.occlusion.tests();
            stats.occlusion_sample = self.occlusion.sample;
        } else {
            self.occlusion.empty();
        }
        self.target.bind(ctx, &frame.clear);
        if let Some(stream) = stream {
            self.pipeline.bind(ctx);
            // SAFETY: the parameter table and normal buffers belong to this device.
            unsafe {
                ctx.PSSetShaderResources(2, Some(std::slice::from_ref(&parameters)));
                ctx.VSSetShaderResources(0, Some(&[parameters]));
            }
            let strides = [
                size_of::<Vertex>() as u32,
                size_of::<Instance>() as u32,
                size_of::<lighting::LightVertex>() as u32,
                size_of::<d3d9::BlendVertex>() as u32,
            ];
            let offsets = [0u32; 4];
            let mut last = None;
            let mut last_raster = None;
            let mut last_clear = None;
            let mut last_depth = merger::Clear {
                after: 0,
                value: 1.0,
            };
            let mut last_detail = None;
            let mut last_program = None;
            let mut last_mode = VertexMode::Model;
            let mut viewport = None;
            let mut line_view = None;
            let horizon =
                self.ambient
                    .as_ref()
                    .zip(projection)
                    .and_then(|(pass, camera)| {
                        let last_writer = self.commands.groups.iter().rposition(|group| {
                            occlusion::depth(frame.draws[group.state].blend).1
                        })?;
                        Some((last_writer, pass, camera))
                    });
            for (index, batch) in self.commands.groups.iter().enumerate() {
                let item = &frame.draws[batch.state];
                // A culled group can skip more than one copy boundary. Preserve
                // the order of the surviving colour writes and their consumers.
                while stats.colour_copies < usize::from(item.copy_phase) {
                    let copy = copies
                        .get(stats.colour_copies)
                        .ok_or_else(|| invalid("missing colour copy"))?;
                    copy.execute(&self.assets, ctx, &mut self.target)?;
                    stats.colour_copies += 1;
                }
                if let Some(stamp) = item.depth_pass
                    && stamp != last_depth
                {
                    self.target.clear_depth(ctx, stamp.value);
                    last_depth = stamp;
                }
                let indirect = self.occlusion.draw(ctx, &self.target, index);
                if viewport != item.viewport {
                    viewport = item.viewport;
                    let view = viewport.unwrap_or_else(|| self.target.viewport());
                    // SAFETY: the capture path checked the bounds against this target.
                    unsafe { ctx.RSSetViewports(Some(&[view])) };
                }
                let mesh = &item.mesh.0;
                let image = &item.texture.as_ref().unwrap_or(&self.white).0.view;
                let detail = item.detail.as_ref();
                let sampling = detail.map(|d| d.sampling);
                let program = item
                    .program
                    .as_ref()
                    .map(|b| std::sync::Arc::as_ptr(&b.program));
                let mode = if item.mesh.quad().is_some() {
                    VertexMode::ScreenQuad
                } else if item.pose.is_some() {
                    VertexMode::Animated
                } else {
                    VertexMode::Model
                };
                if last_detail != sampling || last_program != program || last_mode != mode {
                    let pair = item
                        .program
                        .as_ref()
                        .map(|b| b.program.ready())
                        .transpose()?;
                    self.pipeline.detail(ctx, sampling, pair, mode);
                    last_mode = mode;
                    last_detail = sampling;
                    last_program = program;
                }
                let lines = item.mesh.lines();
                let expand = lines && self.target.samples > 1;
                let raster_override = if lines {
                    Some(self.pipeline.line_raster(expand))
                } else {
                    item.output.as_ref().and_then(merger::Binding::raster)
                };
                if last_raster != Some((item.raster, raster_override)) {
                    self.pipeline
                        .raster(ctx, item.raster, extent, raster_override);
                    last_raster = Some((item.raster, raster_override));
                }
                let output = (item.blend, item.output.as_ref());
                if last != Some(output) {
                    self.pipeline.material(ctx, item.blend);
                    if let Some(binding) = &item.output {
                        if let Some(stamp) = binding.initial
                            && last_clear != Some(stamp)
                        {
                            self.target.clear_stencil(ctx, stamp.value);
                            last_clear = Some(stamp);
                        }
                        binding.bind(ctx);
                    }
                    last = Some(output);
                }
                if expand {
                    if line_view != Some(viewport) {
                        self.pipeline
                            .line_viewport(ctx, viewport.unwrap_or_else(|| self.target.viewport()));
                        line_view = Some(viewport);
                    }
                    self.pipeline.lines(ctx, true, detail.is_some());
                }
                let buffers = [
                    Some(mesh.vertices.clone()),
                    Some(indirect.map_or(stream, |(visible, _, _)| visible).clone()),
                    mesh.light_vertices.clone(),
                    mesh.blend_vertices.clone(),
                ];
                // SAFETY: instances needing a secondary stream were checked above. Batch ranges are
                // contiguous slices of the mapped array, all indices validated on upload.
                unsafe {
                    ctx.IASetVertexBuffers(
                        0,
                        buffers.len() as u32,
                        Some(buffers.as_ptr()),
                        Some(strides.as_ptr()),
                        Some(offsets.as_ptr()),
                    );
                    ctx.IASetIndexBuffer(&mesh.indices, DXGI_FORMAT_R32_UINT, 0);
                    ctx.IASetPrimitiveTopology(mesh.topology);
                    let extra =
                        detail.map(|d| d.texture.as_ref().unwrap_or(&self.white).0.view.clone());
                    ctx.PSSetShaderResources(0, Some(&[Some(image.clone()), extra]));
                    if let Some((_, args, offset)) = indirect {
                        ctx.DrawIndexedInstancedIndirect(args, offset);
                    } else {
                        ctx.DrawIndexedInstanced(mesh.count, batch.count, 0, 0, batch.base);
                    }
                }
                if expand {
                    self.pipeline.lines(ctx, false, detail.is_some());
                }
                if let Some((at, pass, camera)) = horizon
                    && index == at
                    && pass.apply(ctx, &self.target, &self.pipeline, camera)
                {
                    stats.ambient_occlusion = true;
                    last = None;
                    last_raster = None;
                    last_detail = None;
                    last_program = None;
                    last_mode = VertexMode::Model;
                }
            }
        }
        // SAFETY: release target bindings before copies, resize or presentation.
        unsafe {
            ctx.OMSetRenderTargets(None, None);
            ctx.VSSetShaderResources(0, Some(&[None]));
            ctx.PSSetShaderResources(0, Some(&[None, None, None]));
        }
        self.target.resolve(ctx);
        self.occlusion.finish(&self.assets.device, ctx);
        Ok(stats)
    }

    /// Synchronous GPU readback for diagnostics. Never invoked by normal drawing.
    pub fn pixels(&mut self) -> Result<Vec<[u8; 4]>> {
        self.target.pixels(&self.assets.device, &self.context)
    }
}
