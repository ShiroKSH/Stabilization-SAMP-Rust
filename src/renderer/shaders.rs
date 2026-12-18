//! Translate a bounded Direct3D 9 program once. Draws sharing the same
//! instructions can retain distinct constant tables in one instanced draw.
#[cfg(test)]
mod tests;
mod tokens;
use super::{
    Assets, invalid, output,
    pipeline::{bytes, compile},
};
use std::fmt::Write;
use std::sync::{Arc, OnceLock};
use windows::Win32::Graphics::Direct3D9::*;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11PixelShader, ID3D11VertexShader};
use windows::core::{BOOL, Interface, Result, s};

pub(super) struct Pair {
    pub device: ID3D11Device,
    pub vertex: Option<ID3D11VertexShader>,
    pub pixel: Option<ID3D11PixelShader>,
}
pub(super) struct Program {
    vertex: Option<tokens::Stage>,
    pixel: Option<tokens::Stage>,
    gpu: OnceLock<Result<Pair>>,
}

#[derive(Clone)]
pub(super) struct Binding {
    pub program: Arc<Program>,
    pub values: Arc<[[f32; 4]]>,
    pub split: usize,
}
impl Binding {
    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.program, &other.program) && self.values == other.values
    }
    pub fn append(&self, params: &mut Vec<[f32; 4]>) -> super::TextureStage {
        let start = params.len() as u32;
        params.extend_from_slice(&self.values);
        super::TextureStage {
            operations: start,
            factor: (start + self.split as u32).to_le_bytes(),
        }
    }
}

impl Program {
    fn decode(vertex: Option<&[u32]>, pixel: Option<&[u32]>) -> Option<Self> {
        let (vertex, pixel) = tokens::translate(vertex, pixel)?;
        Some(Self {
            vertex,
            pixel,
            gpu: OnceLock::new(),
        })
    }
    pub fn custom_vertex(&self) -> bool {
        self.vertex.is_some()
    }
    pub fn custom_pixel(&self) -> bool {
        self.pixel.is_some()
    }
    pub fn writes_depth(&self) -> bool {
        self.pixel.as_ref().is_some_and(|p| p.writes_depth)
    }
    pub fn outputs_uv(&self, index: usize) -> bool {
        self.vertex
            .as_ref()
            .is_some_and(|v| v.outputs[4 + index] & 3 == 3)
    }
    pub fn samples(&self, index: u32) -> bool {
        self.pixel
            .as_ref()
            .is_some_and(|p| p.samplers & (1 << index) != 0)
    }
    pub fn coordinate(&self, index: u32) -> bool {
        self.vertex.is_none()
            && self
                .pixel
                .as_ref()
                .is_some_and(|p| p.inputs[4 + index as usize] != 0)
    }

    pub fn pending(&self) -> bool {
        self.gpu.get().is_none()
    }
    // Both handles are clones of the same interface. Avoid a COM identity
    // query or creating thread-local error objects during parallel checks.
    pub fn ready_on(&self, assets: &Assets) -> bool {
        matches!(self.gpu.get(), Some(Ok(pair)) if pair.device.as_raw() == assets.device.as_raw())
    }
    pub fn ready(&self) -> Result<&Pair> {
        self.gpu
            .get()
            .ok_or_else(|| invalid("missing shader compilation"))?
            .as_ref()
            .map_err(Clone::clone)
    }
    pub fn prepare(&self, assets: &Assets) {
        self.gpu.get_or_init(|| self.build(assets));
    }
    fn build(&self, assets: &Assets) -> Result<Pair> {
        let device = &assets.device;
        let mut source = String::from("#define TWO_STAGES 1\n");
        if assets.description().is_ok_and(|d| d.VendorId == 0x10de) {
            source.push_str("#define NVIDIA_UNORM 1\n");
        }
        source.push_str(include_str!("mesh.hlsl"));
        source.push_str(
            "
Buffer<float4> coefficients:register(t2);
struct Varying {
    float4 position:SV_Position;
    float4 c0:COLOR0;
    float4 c1:COLOR1;
    float4 uv0:TEXCOORD0;
    float4 uv1:TEXCOORD1;
    nointerpolation uint threshold:THRESHOLD;
    nointerpolation uint2 stage:MATERIAL;
};
",
        );
        let mut locals = String::new();
        for n in 0..32 {
            let _ = writeln!(locals, "float4 r{n}=0;");
        }
        let vertex = if let Some(v) = &self.vertex {
            if v.relative {
                source.push_str(
                    "
float4 read9(uint base,int index) {
    uint row=(uint)index;
    return row<256u ? parameters[base+min(row,255u)] : 0.0;
}
",
                );
            }
            source.push_str(
                "Varying transform9(Input v) {\nVarying result=(Varying)0;\nint4 addr9=0;\n",
            );
            source.push_str(&locals);
            for (slot, &n) in v.constants.iter().enumerate() {
                let i = if v.relative { n as usize } else { slot };
                let _ = writeln!(source, "float4 vc{n}=parameters[v.material.x+{i}u];");
            }
            let _ = writeln!(source, "const uint boolOffset={}u;", v.float_rows());
            let _ = writeln!(
                source,
                "const uint intOffset={}u;",
                v.float_rows() + v.booleans.len()
            );
            source.push_str(&v.body);
            source.push_str(
                "
    result.position.xy+=v.origin.xy*result.position.w;
    result.threshold=v.threshold;
    result.stage=v.material.yz;
    return result;
}
",
            );
            let entry = if self.custom_pixel() {
                s!("transform9")
            } else {
                source.push_str(
                    "
Pixel fixedSurfaceInput(Input v) {
    Varying o=transform9(v);
    Pixel p=(Pixel)0;
    p.position=o.position;
    p.color=saturate(o.c0);
    p.uv=float4(o.uv0.xy,o.uv1.xy);
    p.divisor=1;
    p.threshold=o.threshold;
    p.stage=o.stage;
    p.detail=v.layer.xy;
    return p;
}
",
                );
                s!("fixedSurfaceInput")
            };
            let code = compile(&source, entry, s!("vs_5_0"))?;
            // SAFETY: the compiler produced native bytecode for this device.
            Some(unsafe { output(|out| device.CreateVertexShader(bytes(&code), None, Some(out)))? })
        } else {
            None
        };
        let Some(pixel) = &self.pixel else {
            return Ok(Pair {
                device: device.clone(),
                vertex,
                pixel: None,
            });
        };
        let input = if vertex.is_some() { "Varying" } else { "Pixel" };
        let depth = if pixel.writes_depth {
            ",out float depth9:SV_Depth"
        } else {
            ""
        };
        let _ = writeln!(
            source,
            "float4 shade9({input} p{depth}):SV_Target {{\nfloat4 result=0;"
        );
        source.push_str(&locals);
        let _ = writeln!(source, "const uint boolOffset={}u;", pixel.constants.len());
        let _ = writeln!(
            source,
            "const uint intOffset={}u;",
            pixel.constants.len() + pixel.booleans.len()
        );
        source.push_str(&pixel.body);
        source.push_str("testAlpha(p.threshold,saturate(result));\nreturn result;\n}\n");
        let code = compile(&source, s!("shade9"), s!("ps_5_0"))?;
        let pixel =
            unsafe { output(|out| device.CreatePixelShader(bytes(&code), None, Some(out)))? };
        Ok(Pair {
            device: device.clone(),
            vertex,
            pixel: Some(pixel),
        })
    }
}

// This cache and all D3D9 interfaces remain on the device owner. Keeping
// references alongside the keys prevents pointer reuse across shader changes.
struct Entry {
    _vs: Option<IDirect3DVertexShader9>,
    _ps: Option<IDirect3DPixelShader9>,
    program: Option<Arc<Program>>,
}
const MAX_PROGRAMS: usize = 64;
struct Recipe {
    vertex: Option<Vec<u32>>,
    pixel: Option<Vec<u32>>,
    program: Arc<Program>,
}
#[derive(Default)]
pub(super) struct Cache {
    handles: std::collections::HashMap<(usize, usize), Entry>,
    programs: std::collections::VecDeque<Recipe>,
}

fn words(mut read: impl FnMut(*mut std::ffi::c_void, &mut u32) -> Result<()>) -> Result<Vec<u32>> {
    let mut size = 0;
    read(std::ptr::null_mut(), &mut size)?;
    if !size.is_multiple_of(4) || !(8..=tokens::MAX_WORDS * 4).contains(&(size as usize)) {
        return Err(invalid("invalid shader length"));
    }
    let mut result = vec![0u32; size as usize / 4];
    read(result.as_mut_ptr().cast(), &mut size)?;
    if size as usize != result.len() * 4 {
        return Err(invalid("changed shader length"));
    }
    Ok(result)
}

impl Cache {
    // Reset invalidates native state. The D3D11 renderer and immutable
    // programs survive. Reuse requires equality of both bytecode streams.
    pub fn reset(&mut self) {
        self.handles.clear();
    }

    fn find(
        &mut self,
        vertex: Option<Vec<u32>>,
        pixel: Option<Vec<u32>>,
    ) -> Result<Option<Arc<Program>>> {
        if let Some(i) = self
            .programs
            .iter()
            .position(|p| p.vertex == vertex && p.pixel == pixel)
        {
            let hit = self
                .programs
                .remove(i)
                .ok_or_else(|| invalid("missing shader"))?;
            let shader = hit.program.clone();
            self.programs.push_back(hit);
            return Ok(Some(shader));
        }
        let Some(decoded) = Program::decode(vertex.as_deref(), pixel.as_deref()) else {
            return Ok(None);
        };
        if self.programs.len() >= MAX_PROGRAMS {
            self.handles.clear();
            // Pinned entries can become available on the next frame. Do not
            // permanently label the incoming shader as unsupported.
            let index = self
                .programs
                .iter()
                .position(|p| Arc::strong_count(&p.program) == 1)
                .ok_or_else(|| invalid("shader cache in use"))?;
            self.programs.remove(index);
        }
        let program = Arc::new(decoded);
        self.programs.push_back(Recipe {
            vertex,
            pixel,
            program: program.clone(),
        });
        Ok(Some(program))
    }
    pub fn capture(&mut self, device: &IDirect3DDevice9, fvf: u32) -> Result<Option<Binding>> {
        // SAFETY: both methods return one owned reference or a successful null
        // for the fixed function path. Consume each reference exactly once.
        let (vs, ps) = unsafe {
            let mut raw = std::ptr::null_mut();
            (device.vtable().GetVertexShader)(device.as_raw(), &mut raw).ok()?;
            let vs = (!raw.is_null()).then(|| IDirect3DVertexShader9::from_raw(raw));
            let mut raw = std::ptr::null_mut();
            (device.vtable().GetPixelShader)(device.as_raw(), &mut raw).ok()?;
            let ps = (!raw.is_null()).then(|| IDirect3DPixelShader9::from_raw(raw));
            (vs, ps)
        };
        if vs.is_none() && ps.is_none() {
            return Ok(None);
        }
        let id = (
            vs.as_ref().map_or(0, |v| v.as_raw().addr()),
            ps.as_ref().map_or(0, |p| p.as_raw().addr()),
        );
        let entry = if let Some(entry) = self.handles.get(&id) {
            entry
        } else {
            if self.handles.len() >= MAX_PROGRAMS {
                self.handles.clear();
            }
            // SAFETY: each immutable object first returns its byte count, then
            // writes at most that many bytes to a properly aligned allocation.
            let (v, p) = unsafe {
                (
                    vs.as_ref()
                        .map(|shader| words(|ptr, len| shader.GetFunction(ptr, len)))
                        .transpose()?,
                    ps.as_ref()
                        .map(|shader| words(|ptr, len| shader.GetFunction(ptr, len)))
                        .transpose()?,
                )
            };
            let program = self.find(v, p)?;
            self.handles.entry(id).or_insert(Entry {
                _vs: vs,
                _ps: ps,
                program,
            })
        };
        let program = entry
            .program
            .as_ref()
            .ok_or_else(|| invalid("unsupported shader instructions"))?;
        if !program.pending() {
            program.ready()?;
        }
        if let Some(v) = &program.vertex {
            let coords = (fvf & D3DFVF_TEXCOUNT_MASK) >> D3DFVF_TEXCOUNT_SHIFT;
            let format = fvf & D3DFVF_POSITION_MASK;
            let slots = super::d3d9::blend_slots(format)
                .filter(|_| format != D3DFVF_XYZRHW)
                .ok_or_else(|| invalid("unsupported shader position"))?;
            let indexed = fvf & D3DFVF_LASTBETA_UBYTE4 != 0;
            let fields = [
                true,
                fvf & D3DFVF_NORMAL != 0,
                fvf & D3DFVF_DIFFUSE != 0,
                fvf & D3DFVF_SPECULAR != 0,
                coords > 0,
                coords > 1,
                slots > u32::from(indexed),
                indexed && slots > 0,
            ];
            if v.inputs
                .iter()
                .zip(fields)
                .any(|(&used, have)| used != 0 && !have)
            {
                return Err(invalid("missing programmable vertex input"));
            }
        }
        let rows = |stage: &tokens::Stage| {
            stage.float_rows() + stage.booleans.len() + stage.integers.len()
        };
        let split = program.vertex.as_ref().map_or(0, rows);
        let mut values = vec![[0f32; 4]; split + program.pixel.as_ref().map_or(0, rows)];
        // SAFETY: read only referenced float4 registers from this device.
        // Consecutive indices share one call, bounded by the snapshot size.
        for (is_vertex, stage, offset) in
            [(true, &program.vertex, 0), (false, &program.pixel, split)]
        {
            let Some(stage) = stage else { continue };
            let mut start = offset;
            if stage.relative {
                let count = stage.float_rows();
                let rows = &mut values[start..start + count];
                // SAFETY: this is one complete, per-draw VS constant table.
                // A failed device read aborts capture before the frame is queued.
                unsafe {
                    device.GetVertexShaderConstantF(0, rows.as_mut_ptr().cast(), count as u32)?;
                }
                for &(index, value) in &stage.overrides {
                    rows[index] = value;
                }
                start += count;
            } else {
                for run in stage.constants.chunk_by(|a, b| *b == *a + 1) {
                    unsafe {
                        let dst = values.as_mut_ptr().add(start).cast::<f32>();
                        if is_vertex {
                            device.GetVertexShaderConstantF(run[0], dst, run.len() as u32)?;
                        } else {
                            device.GetPixelShaderConstantF(run[0], dst, run.len() as u32)?;
                        }
                    }
                    start += run.len();
                }
            }
            // Boolean constants are per draw, just like floating-point rows.
            // A shader-local DEFB is resolved by the decoder and has no slot.
            for &n in &stage.booleans {
                let mut flag = BOOL::default();
                unsafe {
                    if is_vertex {
                        device.GetVertexShaderConstantB(n, &mut flag, 1)?;
                    } else {
                        device.GetPixelShaderConstantB(n, &mut flag, 1)?;
                    }
                }
                values[start][0] = f32::from(flag.as_bool());
                start += 1;
            }
            if !stage.integers.is_empty() {
                let mut counts = [0u8; 16];
                for (i, &n) in stage.integers.iter().enumerate() {
                    let mut row = [0i32; 4];
                    // SAFETY: exactly one int4 register, in a writable four-word array.
                    unsafe {
                        if is_vertex {
                            device.GetVertexShaderConstantI(n, row.as_mut_ptr(), 1)?;
                        } else {
                            device.GetPixelShaderConstantI(n, row.as_mut_ptr(), 1)?;
                        }
                    }
                    counts[i] =
                        u8::try_from(row[0]).map_err(|_| invalid("invalid shader loop count"))?;
                    values[start + i][0] = f32::from(counts[i]);
                }
                if !stage.within_budget(&counts) {
                    return Err(invalid("shader loop budget"));
                }
            }
        }
        if !values.iter().flatten().all(|v| v.is_finite()) {
            return Err(invalid("nonfinite shader constants"));
        }
        Ok(Some(Binding {
            program: program.clone(),
            values: values.into(),
            split,
        }))
    }
}
