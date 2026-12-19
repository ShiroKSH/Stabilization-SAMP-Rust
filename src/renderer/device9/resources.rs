//! Cache immutable contents, never object addresses. The main view can also
//! reuse resources that were absent for one intervening frame.
use super::super::{Assets, Draw, Mesh, Texture};
use super::{
    Batch, Executor, Frame, Material, Totals, input::Geometry, invalid, textures::Surface,
};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::{Arc, OnceLock};
use windows::core::Result;

type Slot<T> = OnceLock<Result<T>>;
type Resources<K, V> = HashMap<K, Slot<V>>;
#[derive(Default)]
pub(super) struct Cache {
    template: Option<Mesh>,
    meshes: Resources<MeshKey, Mesh>,
    textures: Resources<Arc<Surface>, Texture>,
    gap: Gap,
    pub previous_textures: HashMap<usize, std::sync::Weak<Surface>>,
    pub work: super::FrameWork,
}

#[derive(Default)]
struct Gap {
    meshes: Resources<MeshKey, Mesh>,
    textures: Resources<Arc<Surface>, Texture>,
}

const GAP_BYTES: usize = 16 << 20;
const GAP_ENTRIES: usize = 1024;

struct Budget {
    bytes: usize,
    entries: usize,
}

impl Budget {
    fn admit(&mut self, bytes: usize) -> bool {
        if self.entries == 0 || bytes > self.bytes {
            return false;
        }
        self.bytes -= bytes;
        self.entries -= 1;
        true
    }
}

#[derive(Clone, Eq, PartialEq)]
struct MeshKey {
    digest: u64,
    geometry: Arc<Geometry>,
}
impl Hash for MeshKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.digest.hash(state);
    }
}

struct Candidate {
    key: MeshKey,
    retained: Option<Mesh>,
    recent: bool,
}
struct Lookup<'a> {
    previous: &'a Resources<MeshKey, Mesh>,
    gap: &'a Resources<MeshKey, Mesh>,
    entries: *mut Candidate,
}

unsafe fn lookup(ptr: *const c_void, range: Range<usize>) {
    // SAFETY: the owner holds the old cache read-only. Each range owns
    // disjoint entries, all of which outlive the synchronous dispatch.
    let task = unsafe { &*ptr.cast::<Lookup<'_>>() };
    let entries =
        unsafe { std::slice::from_raw_parts_mut(task.entries.add(range.start), range.len()) };
    for candidate in entries {
        let mut hash = DefaultHasher::new();
        candidate.key.geometry.hash(&mut hash);
        candidate.key.digest = hash.finish();
        // A digest only locates a candidate. Equality checks the pose,
        // layout, vertex bytes and indices before reusing a GPU allocation.
        let recent = task.previous.get(&candidate.key);
        candidate.recent = recent.is_some();
        candidate.retained = recent
            .or_else(|| task.gap.get(&candidate.key))
            .and_then(OnceLock::get)
            .and_then(|result| result.as_ref().ok())
            .cloned();
    }
}

fn ready<'a, K: Hash + Eq, V>(map: &'a Resources<K, V>, key: &K) -> Result<&'a V> {
    map.get(key)
        .and_then(OnceLock::get)
        .ok_or_else(|| invalid("missing device resource"))?
        .as_ref()
        .map_err(Clone::clone)
}

struct Resolved<'a> {
    material: &'a Material,
    pose: &'a [super::state::Bone],
    mesh: &'a Mesh,
    base: Option<&'a Texture>,
    detail: Option<&'a Texture>,
}

impl Resolved<'_> {
    fn draw(&self, extent: [u32; 2]) -> Draw {
        let mut draw = self.material.draw(
            extent,
            self.mesh.clone(),
            self.base.cloned(),
            self.detail.cloned(),
        );
        if !self.pose.is_empty() {
            let mut rows = Vec::with_capacity(self.pose.len() * 3);
            for bone in self.pose {
                for axis in 0..3 {
                    rows.push(bone.map(|row| f32::from_bits(row[axis])));
                }
            }
            draw.pose = Some(rows.into());
        }
        draw
    }
}

struct Assembly<'a> {
    extent: [u32; 2],
    input: &'a [Resolved<'a>],
    output: *mut Draw,
}

unsafe fn assemble(raw: *const c_void, range: Range<usize>) {
    // SAFETY: every tile writes its exact interval in a preallocated vector.
    // No IDirect3DDevice9, state block or borrowed application buffer is shared.
    let task = unsafe { &*raw.cast::<Assembly<'_>>() };
    for index in range {
        let draw = task.input[index].draw(task.extent);
        unsafe { task.output.add(index).write(draw) };
    }
}

struct Quads<'a> {
    template: &'a Mesh,
    extent: [u32; 2],
    tasks: Vec<(&'a Geometry, &'a Slot<Mesh>)>,
}

unsafe fn prepare_quads(ptr: *const c_void, range: Range<usize>) {
    // SAFETY: the owner holds all immutable streams until dispatch returns.
    // Each unique geometry has its own output slot. No device calls here.
    let work = unsafe { &*ptr.cast::<Quads<'_>>() };
    for (geometry, slot) in &work.tasks[range] {
        let _ = slot.set(geometry.quad(work.extent, work.template));
    }
}

enum Task<'a> {
    Mesh(&'a Geometry, &'a Slot<Mesh>),
    Texture(&'a Surface, &'a Slot<Texture>),
    Shader(super::super::shaders::Job<'a>),
}
struct Work<'a> {
    assets: &'a Assets,
    extent: [u32; 2],
    pool: &'a Executor,
    tasks: Vec<Task<'a>>,
}

unsafe fn upload(ptr: *const c_void, range: Range<usize>) {
    // SAFETY: dispatch joins all workers before any input is released. These
    // are immutable records and a multithread-capable D3D11 device. No D3D9
    // interfaces or D3D11 immediate context are reachable from this task.
    let work = unsafe { &*ptr.cast::<Work<'_>>() };
    for task in &work.tasks[range] {
        match task {
            Task::Shader(job) => job.prepare(work.assets),
            Task::Mesh(g, dest) => {
                let _ = dest.set(g.upload(work.assets, work.extent, work.pool));
            }
            Task::Texture(t, dest) => {
                let _ = dest.set(t.upload(work.assets, work.pool));
            }
        }
    }
}

impl Cache {
    fn retain_missing(&mut self, old: &mut Self, batch: &Batch, recent: usize) {
        // Only promote from the last frame. Older misses expire here, so a
        // changing scene cannot accumulate stale models or old address hints.
        let mut budget = Budget {
            bytes: GAP_BYTES,
            entries: GAP_ENTRIES,
        };
        if recent < old.meshes.len() {
            // Avoid comparing large vertex streams again on the device thread.
            // A digest collision can only evict a candidate, never select one.
            let current = if recent == 0 {
                HashSet::new()
            } else {
                self.meshes.keys().map(|k| k.digest).collect()
            };
            old.meshes.retain(|key, slot| {
                let Some(Ok(mesh)) = slot.get() else {
                    return false;
                };
                // A new template supersedes all earlier individual screen buffers.
                if self.template.is_some() && key.geometry.can_quad() && mesh.quad().is_none() {
                    return false;
                }
                !current.contains(&key.digest) && budget.admit(key.geometry.retained_bytes(mesh))
            });
            self.gap.meshes = std::mem::take(&mut old.meshes);
        }
        // Matched textures have already moved into this frame. Render targets
        // and copies are produced anew and must never cross a frame boundary.
        old.textures
            .retain(|image, _| image.target.is_none() && budget.admit(image.retained_bytes()));
        if old.textures.is_empty() {
            return;
        }
        self.gap.textures = std::mem::take(&mut old.textures);
        if batch.previous_textures.is_empty() {
            return;
        }
        let saved: HashSet<_> = self.gap.textures.keys().map(Arc::as_ptr).collect();
        for (&key, hint) in &batch.previous_textures {
            if saved.contains(&hint.as_ptr()) {
                self.previous_textures
                    .entry(key)
                    .or_insert_with(|| hint.clone());
            }
        }
    }

    pub fn prepare(
        &mut self,
        batch: &Batch,
        assets: &Assets,
        extent: [u32; 2],
        pool: &Executor,
        totals: &mut Totals,
        rendered: &HashMap<(usize, u8), Texture>,
    ) -> Result<Frame> {
        // Adjacent instances share a single immutable geometry snapshot.
        // Keep all material changes and transforms in submission order.
        let groups = || batch.packets.chunk_by(super::Packet::same_geometry);
        let mut entries = Vec::with_capacity(batch.packets.len().min(1024));
        let mut bytes = 0;
        let mut poses = 0;
        for group in groups() {
            let packet = &group[0];
            bytes += packet.geometry_bytes();
            if !packet.pose.is_empty() {
                poses += group.len();
            }
            entries.push(Candidate {
                key: MeshKey {
                    digest: 0,
                    geometry: packet.geometry.clone(),
                },
                retained: None,
                recent: false,
            });
        }
        let lookup_work = Lookup {
            previous: &self.meshes,
            gap: &self.gap.meshes,
            entries: entries.as_mut_ptr(),
        };
        fn assert_sync<T: Sync>(_: &T) {}
        assert_sync(lookup_work.previous);
        fn assert_send<T: Send>() {}
        assert_send::<Candidate>();
        // SAFETY: no packet state or D3D9 interface crosses a thread
        // boundary. Workers only inspect owned geometry and the old cache.
        let report = unsafe {
            pool.dispatch_tiled(
                entries.len(),
                if bytes >= 256 * 1024 { 2 } else { 512 },
                1,
                lookup,
                std::ptr::from_ref(&lookup_work).cast(),
            )
        };
        let mut next = Self {
            template: self.template.clone(),
            meshes: HashMap::with_capacity(entries.len().min(1024)),
            textures: HashMap::with_capacity(batch.textures.len()),
            work: super::FrameWork {
                lookup: report,
                textures: batch.texture_work,
                indices: batch.index_work,
                ..Default::default()
            },
            previous_textures: batch
                .textures
                .iter()
                .filter(|(_, data)| data.target.is_none())
                .map(|(&key, data)| (key, Arc::downgrade(data)))
                .collect(),
            ..Default::default()
        };
        let mut eligible = 0;
        let mut recent = 0;
        for (group, entry) in groups().zip(&mut entries) {
            let mesh = next.meshes.entry(entry.key.clone()).or_insert_with(|| {
                if next.template.is_none() && entry.key.geometry.can_quad() {
                    eligible += 1;
                }
                Slot::new()
            });
            if let Some(retained) = entry.retained.take() {
                let cached_quad = retained.quad().is_some();
                if mesh.set(Ok(retained)).is_ok() {
                    recent += usize::from(entry.recent);
                    next.work.reused_quads += usize::from(cached_quad);
                }
            }
            for texture in group.iter().flat_map(|p| p.material.textures()).flatten() {
                if let Some(key) = texture.target {
                    // A reused D3D9 address never identifies last frame's GPU contents.
                    let image = rendered
                        .get(&key)
                        .ok_or_else(|| invalid("missing texture attachment"))?;
                    next.textures
                        .entry(texture.clone())
                        .or_insert_with(|| Slot::from(Ok(image.clone())));
                    continue;
                }
                next.textures.entry(texture.clone()).or_insert_with(|| {
                    self.textures
                        .remove(texture)
                        .or_else(|| self.gap.textures.remove(texture))
                        .unwrap_or_default()
                });
            }
        }
        // Alternating a few cached meshes does not justify a template. On
        // the first dense frame, convert previously cached corners as well.
        if eligible >= 32 {
            next.template = Some(super::super::d3d9::Quad::template(assets)?);
            totals.uploads += 1;
            for (key, slot) in &mut next.meshes {
                if key.geometry.can_quad() {
                    slot.take();
                }
            }
        }
        let mut tasks = Vec::new();
        let mut queued = std::collections::HashSet::new();
        for binding in batch
            .packets
            .iter()
            .filter_map(|p| p.material.program.as_ref())
        {
            if binding.program.pending() {
                for job in binding.program.jobs().into_iter().flatten() {
                    if queued.insert(job.id()) {
                        tasks.push(Task::Shader(job));
                    }
                }
            }
        }
        let mut quads = Vec::new();
        for (key, slot) in &next.meshes {
            if slot.get().is_some() {
                continue;
            }
            if next.template.is_some() && key.geometry.can_quad() {
                quads.push((key.geometry.as_ref(), slot));
            } else {
                tasks.push(Task::Mesh(&key.geometry, slot))
            }
        }
        if let Some(template) = &next.template {
            let work = Quads {
                template,
                extent,
                tasks: quads,
            };
            assert_sync(&work);
            // SAFETY: disjoint ranges of unique missing sprites, joined here.
            next.work.quads = unsafe {
                pool.dispatch_tiled(
                    work.tasks.len(),
                    32,
                    4,
                    prepare_quads,
                    std::ptr::from_ref(&work).cast(),
                )
            };
        }
        for (key, slot) in &next.textures {
            if slot.get().is_none() {
                tasks.push(Task::Texture(key, slot))
            }
        }
        let work = Work {
            assets,
            extent,
            pool,
            tasks,
        };
        assert_sync(&work);
        // SAFETY: one task per unique missing resource, with a separate result
        // slot for each. A lone large mesh can still split its vertices.
        let report = unsafe {
            pool.dispatch_tiled(
                work.tasks.len(),
                if queued.is_empty() { 32 } else { 2 },
                1,
                upload,
                std::ptr::from_ref(&work).cast(),
            )
        };
        for task in &work.tasks[..queued.len()] {
            if let Task::Shader(code) = task {
                code.ready()?;
            }
        }
        totals.uploads += report.items as u64;
        totals.helper_uploads += report.offloaded as u64;
        totals.upload_mask |= report.cpu_mask as u32;
        totals.upload_peak = totals.upload_peak.max(report.peak);
        let mut frame = Frame {
            clear: batch.clear.ok_or_else(|| invalid("missing colour clear"))?,
            draws: Vec::with_capacity(batch.packets.len()),
            ..Default::default()
        };
        let (threshold, grain) = if poses >= 32 { (32, 4) } else { (1024, 128) };
        let parallel = batch.packets.len() >= threshold && pool.lanes() > 1;
        let mut input = Vec::with_capacity(if parallel { batch.packets.len() } else { 0 });
        for (group, entry) in groups().zip(&entries) {
            let mesh = ready(&next.meshes, &entry.key)?;
            for packet in group {
                let [base, detail] = packet
                    .material
                    .textures()
                    .map(|image| image.map(|t| ready(&next.textures, t)).transpose());
                let resolved = Resolved {
                    material: &packet.material,
                    pose: &packet.pose,
                    mesh,
                    base: base?,
                    detail: detail?,
                };
                if parallel {
                    input.push(resolved);
                } else {
                    frame.draws.push(resolved.draw(extent));
                }
            }
        }
        if parallel {
            debug_assert_eq!(input.len(), batch.packets.len());
            assert_sync(&input);
            assert_send::<Draw>();
            let task = Assembly {
                extent,
                input: &input,
                output: frame.draws.as_mut_ptr(),
            };
            // SAFETY: all resources have been resolved. Dispatch joins after
            // initializing each destination exactly once, including local fallback.
            unsafe {
                next.work.assembly = pool.dispatch_tiled(
                    input.len(),
                    threshold,
                    grain,
                    assemble,
                    std::ptr::from_ref(&task).cast(),
                );
                frame.draws.set_len(input.len());
            }
        }
        if batch.offscreen.is_none() {
            next.retain_missing(self, batch, recent);
        }
        *self = next;
        Ok(frame)
    }
}
