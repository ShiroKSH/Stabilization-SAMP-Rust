//! Keep only the previous submitted frame. Keys include the captured contents,
//! so reusing a dynamic buffer or changing a texture never returns stale data.
use super::super::{Assets, Mesh, Texture};
use super::{Batch, Executor, Frame, Totals, input::Geometry, invalid, state::Surface};
use std::collections::HashMap;
use std::ffi::c_void;
use std::hash::Hash;
use std::ops::Range;
use std::sync::{Arc, OnceLock};
use windows::Win32::Graphics::Direct3D9::D3DFORMAT;
use windows::core::Result;

type Slot<T> = OnceLock<Result<T>>;
type Resources<K, V> = HashMap<Arc<K>, Slot<V>>;
#[derive(Default)]
pub(super) struct Cache {
    meshes: Resources<Geometry, Mesh>,
    textures: Resources<Surface, Texture>,
}

fn reuse<K: Hash + Eq, V>(next: &mut Resources<K, V>, old: &mut Resources<K, V>, key: &Arc<K>) {
    next.entry(key.clone())
        .or_insert_with(|| old.remove(key).unwrap_or_default());
}
fn ready<K: Hash + Eq, V: Clone>(map: &Resources<K, V>, key: &Arc<K>) -> Result<V> {
    map.get(key)
        .and_then(OnceLock::get)
        .ok_or_else(|| invalid("missing device resource"))?
        .clone()
}

enum Task<'a> {
    Mesh(&'a Geometry, &'a Slot<Mesh>),
    Texture(&'a Surface, &'a Slot<Texture>),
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
            Task::Mesh(g, dest) => {
                let _ = dest.set(g.upload(work.assets, work.extent, work.pool));
            }
            Task::Texture(t, dest) => {
                let _ = dest.set(
                    work.assets
                        .raster(t.size, D3DFORMAT(t.format), t.row, &t.data),
                );
            }
        }
    }
}

impl Cache {
    pub fn prepare(
        &mut self,
        batch: &Batch,
        assets: &Assets,
        extent: [u32; 2],
        pool: &Executor,
        totals: &mut Totals,
    ) -> Result<Frame> {
        let mut next = Self::default();
        for packet in &batch.packets {
            reuse(&mut next.meshes, &mut self.meshes, &packet.geometry);
            if let Some(texture) = &packet.material.texture {
                reuse(&mut next.textures, &mut self.textures, texture);
            }
        }
        let mut tasks = Vec::new();
        for (key, slot) in &next.meshes {
            if slot.get().is_none() {
                tasks.push(Task::Mesh(key, slot))
            }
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
        fn assert_sync<T: Sync>(_: &T) {}
        assert_sync(&work);
        // SAFETY: one task per unique missing resource, with a separate result
        // slot for each. A lone large mesh can still split its vertices.
        let report = unsafe {
            pool.dispatch_tiled(
                work.tasks.len(),
                32,
                1,
                upload,
                std::ptr::from_ref(&work).cast(),
            )
        };
        totals.uploads += report.items as u64;
        totals.helper_uploads += report.offloaded as u64;
        totals.upload_mask |= report.cpu_mask as u32;
        totals.upload_peak = totals.upload_peak.max(report.peak);
        let mut frame = Frame {
            clear: batch.clear,
            draws: Vec::with_capacity(batch.packets.len()),
            ..Default::default()
        };
        for packet in &batch.packets {
            let mesh = ready(&next.meshes, &packet.geometry)?;
            let texture = packet
                .material
                .texture
                .as_ref()
                .map(|t| ready(&next.textures, t))
                .transpose()?;
            frame.draws.push(packet.draw(mesh, texture));
        }
        *self = next;
        Ok(frame)
    }
}
