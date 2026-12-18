//! Current-frame hierarchical depth. The prefix writes normal depth first.
//! Only later depth-tested draws can be rejected. No history or CPU fence.
mod gpu;
#[cfg(test)]
mod tests;
use super::{
    Blend, Frame, Target,
    scene::{Commands, Group},
};
use gpu::{Buffers, Kernels, Pyramid, Readback};
use windows::Win32::Graphics::Direct3D11::*;
use windows::core::Result;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Occlusion {
    Off,
    #[default]
    Auto,
    On,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OcclusionCounts {
    pub tested: u32,
    pub visible: u32,
    pub indirect_draws: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Tile {
    low: [f32; 3],
    base: u32,
    high: [f32; 3],
    count: u32,
    extent: u32,
    slot: u32,
    first: u32,
    indices: u32,
}
const _: () = assert!(size_of::<Tile>() == 48);

pub(super) fn depth(blend: Blend) -> (bool, bool) {
    match blend {
        Blend::Opaque => (true, true),
        Blend::Alpha | Blend::Additive | Blend::LegacyAlpha => (true, false),
        Blend::Overlay | Blend::Copy | Blend::LegacyOverlay => (false, false),
        Blend::Fixed(f) => (f.test, f.write),
    }
}
const DIRECT: u32 = u32::MAX;
const TILE_SIZE: u32 = 64;
const ARG_BYTES: u32 = 5 * size_of::<u32>() as u32;

#[derive(Default)]
struct Plan {
    slots: Vec<u32>,
    tiles: Vec<Tile>,
    start: usize,
    draws: u32,
    tested: u32,
    indices: u64,
}

impl Plan {
    fn clear(&mut self) {
        self.draws = 0;
        self.tested = 0;
        self.indices = 0;
        self.start = 0;
        self.slots.clear();
        self.tiles.clear();
    }

    fn build(&mut self, mode: Occlusion, frame: &Frame, commands: &Commands, target: &Target) {
        self.clear();
        let size = [target.width, target.height];
        let auto = mode == Occlusion::Auto;
        let groups = &commands.groups;
        if mode == Occlusion::Off || groups.len() < 2 || (auto && commands.instances.len() < 128) {
            return;
        }
        let state = |g: &Group| &frame.draws[g.state];
        // A clear can expose previously hidden objects. Only build a
        // hierarchy from a prefix of the last visible depth pass.
        let last = state(groups.last().unwrap()).depth_pass;
        let begin = groups
            .iter()
            .rposition(|g| state(g).depth_pass != last)
            .map_or(0, |i| i + 1);
        // A non-monotone depth write can remove an occluder. Never use a
        // hierarchy that is older than such a write.
        if groups[begin..]
            .iter()
            .any(|g| state(g).output.as_ref().is_some_and(|o| o.can_recede()))
        {
            return;
        }
        // A single prop rarely fills the screen. In automatic mode allow
        // more of the scene to accumulate before sampling current depth.
        // Later LESS_EQUAL writes can only bring the nearest sample closer.
        let mut writers = groups
            .iter()
            .enumerate()
            .skip(begin)
            .filter_map(|(i, g)| depth(state(g).blend).1.then_some(i));
        let runs = if auto { writers.clone().count() / 4 } else { 1 };
        let Some(prefix) = writers.nth(runs.saturating_sub(1)) else {
            return;
        };
        self.start = prefix + 1;
        if self.start >= groups.len() {
            return;
        }
        for g in &groups[self.start..] {
            let item = state(g);
            let mesh = &item.mesh.0;
            // Stencil depth failures can modify a later draw even when every
            // fragment would have failed the depth test. An explicit pixel
            // depth can also make a hidden primitive pass that test.
            if item.output.is_some()
                || item.mesh.quad().is_some()
                || item.viewport.is_some()
                || item.custom_vertex()
                || item.pose.is_some()
                || item.mesh.lines()
                || mesh.topology
                    == windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_POINTLIST
                || item
                    .program
                    .as_ref()
                    .is_some_and(|p| p.program.writes_depth())
                || !depth(item.blend).0
                || (auto && g.count < 8 && mesh.count < 512)
            {
                self.slots.push(DIRECT);
                continue;
            }
            let first = self.tiles.len() as u32;
            let n = g.count.div_ceil(TILE_SIZE);
            // Dispatch X is limited to 65535 thread groups. Each eligibility
            // decision leaves the original direct draw intact as a fallback.
            if first + n > 65535 {
                self.slots.push(DIRECT);
                continue;
            }
            self.slots.push(self.draws * ARG_BYTES);
            self.tiles.resize(
                (first + n) as usize,
                Tile {
                    low: mesh.bounds.low,
                    high: mesh.bounds.high,
                    base: g.base,
                    count: g.count,
                    extent: size[0] | (size[1] << 16),
                    slot: self.draws,
                    first,
                    indices: mesh.count,
                },
            );
            self.draws += 1;
            self.tested += g.count;
            self.indices += u64::from(g.count) * u64::from(mesh.count);
        }
        if auto && (self.tested < 128 || self.indices < minimum_work(target)) {
            self.clear();
        }
    }
}

// Reduction reads the entire depth image. Small draws save less work than
// the hierarchy costs, particularly at high resolutions or with MSAA.
fn minimum_work(target: &Target) -> u64 {
    (u64::from(target.width) * u64::from(target.height) * u64::from(target.samples + 3) / 4)
        .max(1 << 20)
}

#[derive(Default)]
struct Feedback {
    copy: Readback,
    pending: Option<(u32, u32, u64)>,
    skip: u32,
    interval: u32,
}

#[derive(Default)]
pub(super) struct Filter {
    pub mode: Occlusion,
    plan: Plan,
    kernels: Option<Kernels>,
    pyramid: Option<Pyramid>,
    buffers: Option<Buffers>,
    feedback: Feedback,
    pub sample: Option<OcclusionCounts>,
    pub error: Option<windows::core::Error>,
}
impl Filter {
    pub fn empty(&mut self) {
        self.sample = None;
        self.plan.clear();
    }
    pub fn reset(&mut self) {
        self.plan.clear();
        self.pyramid = None;
        self.buffers = None;
        self.feedback = Feedback::default();
        self.sample = None;
        self.error = None;
    }
    fn ready(&mut self, ctx: &ID3D11DeviceContext, target: &Target) -> Result<bool> {
        let f = &mut self.feedback;
        if let Some((tested, indirect_draws, total)) = f.pending
            && let Some((visible, indices)) = f.copy.read(ctx, false)?
        {
            f.pending = None;
            self.sample = Some(OcclusionCounts {
                tested,
                visible,
                indirect_draws,
            });
            let saved = total.saturating_sub(indices);
            if saved * 4 < minimum_work(target) * 3 || saved * 4 < total {
                f.skip = 48;
                f.interval = 0;
            } else {
                f.interval = 15;
            }
        }
        if f.skip != 0 {
            f.skip -= 1;
            return Ok(false);
        }
        Ok(true)
    }

    pub fn finish(&mut self, device: &ID3D11Device, ctx: &ID3D11DeviceContext) {
        if self.mode != Occlusion::Auto || self.plan.draws == 0 || self.feedback.pending.is_some() {
            return;
        }
        let f = &mut self.feedback;
        if f.interval != 0 {
            f.interval -= 1;
            return;
        }
        if let Some(buffers) = &self.buffers {
            match f.copy.copy(device, ctx, buffers, self.plan.draws) {
                Ok(()) => f.pending = Some((self.plan.tested, self.plan.draws, self.plan.indices)),
                Err(e) => self.error = Some(e),
            }
        }
    }
    pub fn prepare(
        &mut self,
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        target: &Target,
        src: &ID3D11Buffer,
        commands: &Commands,
        frame: &Frame,
    ) -> Result<()> {
        self.empty();
        if self.mode == Occlusion::Auto {
            if self.error.is_some() {
                return Ok(());
            }
            match self.ready(ctx, target) {
                Ok(true) => (),
                Ok(false) => return Ok(()),
                Err(e) => {
                    self.error = Some(e);
                    return Ok(());
                }
            }
        }
        let size = [target.width, target.height];
        self.plan.build(self.mode, frame, commands, target);
        if self.plan.draws == 0 {
            return Ok(());
        }
        let setup = (|| -> Result<()> {
            if self.kernels.is_none() {
                self.kernels = Some(Kernels::new(device)?);
            }
            if self.pyramid.as_ref().is_none_or(|p| p.size != size) {
                self.pyramid = Some(Pyramid::new(device, size)?);
            }
            let n = commands.instances.len();
            if self
                .buffers
                .as_ref()
                .is_none_or(|b| !b.fits(src, n, self.plan.tiles.len()))
            {
                self.buffers = Some(Buffers::new(device, src, n, self.plan.tiles.len())?);
            }
            self.buffers.as_ref().unwrap().upload(ctx, &self.plan.tiles)
        })();
        if let Err(e) = setup {
            self.plan.clear();
            self.error = Some(e.clone());
            if self.mode == Occlusion::On {
                return Err(e);
            }
        }
        Ok(())
    }

    pub fn tests(&self) -> usize {
        self.plan.tested as usize
    }

    pub fn draw<'a>(
        &'a self,
        ctx: &ID3D11DeviceContext,
        target: &Target,
        index: usize,
    ) -> Option<(&'a ID3D11Buffer, &'a ID3D11Buffer, u32)> {
        if self.plan.draws == 0 || index < self.plan.start {
            return None;
        }
        let buffers = self.buffers.as_ref()?;
        if index == self.plan.start {
            self.kernels.as_ref()?.run(
                ctx,
                target,
                self.pyramid.as_ref()?,
                buffers,
                self.plan.tiles.len() as u32,
            );
        }
        let offset = self.plan.slots[index - self.plan.start];
        (offset != DIRECT).then_some((buffers.vertices(), buffers.arguments(), offset))
    }

    pub fn counts(
        &self,
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
    ) -> Result<Option<OcclusionCounts>> {
        if self.plan.draws == 0 {
            return Ok(None);
        }
        let mut copy = Readback::default();
        copy.copy(device, ctx, self.buffers.as_ref().unwrap(), self.plan.draws)?;
        let (visible, _) = copy
            .read(ctx, true)?
            .ok_or_else(|| super::invalid("indirect copy unavailable"))?;
        Ok(Some(OcclusionCounts {
            tested: self.plan.tested,
            visible,
            indirect_draws: self.plan.draws,
        }))
    }
}
