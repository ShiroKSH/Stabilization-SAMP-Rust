//! Less common output states are compiled on first use while native replay
//! is still possible. The stencil reference and clear value belong to the
//! current pass, outside the device-state cache.
use super::{Assets, Blend, Cull, FixedBlend, invalid, output};
use std::collections::HashMap;
use std::sync::Arc;
use windows::Win32::Graphics::{Direct3D9::*, Direct3D11::*};
use windows::core::Result;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Clear<T = u8> {
    // Two clears with the same value still separate writes from later reads.
    pub after: usize,
    pub value: T,
}

pub(super) fn matching_depth(
    d: &IDirect3DDevice9,
    size: [u32; 2],
    samples: u32,
    stencil: bool,
) -> bool {
    let mut desc = D3DSURFACE_DESC::default();
    // SAFETY: query only the current attachment on its owning device thread.
    if unsafe {
        d.GetDepthStencilSurface()
            .and_then(|surface| surface.GetDesc(&mut desc))
    }
    .is_err()
    {
        return false;
    }
    let count = if desc.MultiSampleType == D3DMULTISAMPLE_NONE {
        1
    } else {
        desc.MultiSampleType.0 as u32
    };
    (desc.Format == D3DFMT_D24S8 || (!stencil && desc.Format == D3DFMT_D24X8))
        && [desc.Width, desc.Height] == size
        && count == samples
        && desc.MultiSampleQuality == 0
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct Face {
    comparison: u32,
    fail: u32,
    hidden: u32,
    pass: u32,
}
impl Face {
    const KEEP: Self = Self {
        comparison: D3DCMP_ALWAYS.0 as u32,
        fail: D3DSTENCILOP_KEEP.0 as u32,
        hidden: D3DSTENCILOP_KEEP.0 as u32,
        pass: D3DSTENCILOP_KEEP.0 as u32,
    };

    fn describe(self) -> Result<D3D11_DEPTH_STENCILOP_DESC> {
        let op = |n| match D3DSTENCILOP(n as i32) {
            D3DSTENCILOP_KEEP => Ok(D3D11_STENCIL_OP_KEEP),
            D3DSTENCILOP_ZERO => Ok(D3D11_STENCIL_OP_ZERO),
            D3DSTENCILOP_REPLACE => Ok(D3D11_STENCIL_OP_REPLACE),
            D3DSTENCILOP_INCRSAT => Ok(D3D11_STENCIL_OP_INCR_SAT),
            D3DSTENCILOP_DECRSAT => Ok(D3D11_STENCIL_OP_DECR_SAT),
            D3DSTENCILOP_INVERT => Ok(D3D11_STENCIL_OP_INVERT),
            D3DSTENCILOP_INCR => Ok(D3D11_STENCIL_OP_INCR),
            D3DSTENCILOP_DECR => Ok(D3D11_STENCIL_OP_DECR),
            _ => Err(invalid("invalid stencil operation")),
        };
        Ok(D3D11_DEPTH_STENCILOP_DESC {
            StencilFunc: comparison(self.comparison)?,
            StencilFailOp: op(self.fail)?,
            StencilDepthFailOp: op(self.hidden)?,
            StencilPassOp: op(self.pass)?,
        })
    }
}

fn comparison(n: u32) -> Result<D3D11_COMPARISON_FUNC> {
    Ok(match D3DCMPFUNC(n as i32) {
        D3DCMP_NEVER => D3D11_COMPARISON_NEVER,
        D3DCMP_LESS => D3D11_COMPARISON_LESS,
        D3DCMP_EQUAL => D3D11_COMPARISON_EQUAL,
        D3DCMP_LESSEQUAL => D3D11_COMPARISON_LESS_EQUAL,
        D3DCMP_GREATER => D3D11_COMPARISON_GREATER,
        D3DCMP_NOTEQUAL => D3D11_COMPARISON_NOT_EQUAL,
        D3DCMP_GREATEREQUAL => D3D11_COMPARISON_GREATER_EQUAL,
        D3DCMP_ALWAYS => D3D11_COMPARISON_ALWAYS,
        _ => return Err(invalid("invalid buffer comparison")),
    })
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct Stencil {
    front: Face,
    back: Face,
    read: u8,
    write: u8,
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub(super) struct Bias {
    cull: Cull,
    constant: i32,
    slope: u32,
}
impl Bias {
    pub fn from_d24(cull: Cull, constant: u32, slope: u32) -> Result<Option<Self>> {
        let value = f32::from_bits(constant);
        let rate = f32::from_bits(slope);
        if value == 0. && rate == 0. {
            return Ok(None);
        }
        if !(-1.0..=1.0).contains(&value) || !rate.is_finite() {
            return Err(invalid("invalid depth offset"));
        }
        // D3D9 uses normalized depth. D3D11 specifies an integer number of
        // depth increments and a separate floating-point slope multiplier.
        // Round toward minus infinity to match the native D24 threshold.
        let constant = (value * 16_777_216.).floor() as i32;
        Ok(Some(Self {
            cull,
            constant,
            slope,
        }))
    }
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct Key {
    blend: FixedBlend,
    bias: Option<Bias>,
    channels: u8,
    depth: u32,
    stencil: Option<Stencil>,
}

struct States {
    raster: Option<ID3D11RasterizerState>,
    depth: Option<ID3D11DepthStencilState>,
    color: Option<ID3D11BlendState>,
    recedes: bool,
}
impl Key {
    fn build(self, assets: &Assets) -> Result<States> {
        let device = &assets.device;
        let function = comparison(self.depth)?;
        let depth = if self.stencil.is_some() || function != D3D11_COMPARISON_LESS_EQUAL {
            let stencil = self.stencil.unwrap_or(Stencil {
                front: Face::KEEP,
                back: Face::KEEP,
                read: 255,
                write: 255,
            });
            let desc = D3D11_DEPTH_STENCIL_DESC {
                DepthEnable: self.blend.test.into(),
                DepthWriteMask: if self.blend.write {
                    D3D11_DEPTH_WRITE_MASK_ALL
                } else {
                    D3D11_DEPTH_WRITE_MASK_ZERO
                },
                DepthFunc: function,
                StencilEnable: self.stencil.is_some().into(),
                StencilReadMask: stencil.read,
                StencilWriteMask: stencil.write,
                FrontFace: stencil.front.describe()?,
                BackFace: stencil.back.describe()?,
            };
            // SAFETY: all descriptor fields are validated D3D11 values.
            Some(unsafe { output(|out| device.CreateDepthStencilState(&desc, Some(out)))? })
        } else {
            None
        };
        let color = if self.channels == 15 {
            None
        } else {
            Some(self.blend.masked(device, self.channels)?)
        };
        let recedes = self.blend.write
            && !matches!(
                function,
                D3D11_COMPARISON_NEVER
                    | D3D11_COMPARISON_LESS
                    | D3D11_COMPARISON_LESS_EQUAL
                    | D3D11_COMPARISON_EQUAL
            );
        Ok(States {
            raster: self
                .bias
                .map(|b| {
                    super::pipeline::raster_state(
                        device,
                        b.cull,
                        b.constant,
                        f32::from_bits(b.slope),
                    )
                })
                .transpose()?,
            depth,
            color,
            recedes,
        })
    }
}

#[derive(Clone)]
pub(super) struct Binding {
    states: Arc<States>,
    reference: u8,
    pub initial: Option<Clear>,
}
impl PartialEq for Binding {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.states, &other.states)
            && self.reference == other.reference
            && self.initial == other.initial
    }
}
impl Binding {
    pub fn raster(&self) -> Option<&ID3D11RasterizerState> {
        self.states.raster.as_ref()
    }

    pub fn can_recede(&self) -> bool {
        self.states.recedes
    }

    pub fn bind(&self, ctx: &ID3D11DeviceContext) {
        // SAFETY: the default material has just been bound on the same device.
        unsafe {
            if let Some(depth) = &self.states.depth {
                ctx.OMSetDepthStencilState(depth, u32::from(self.reference));
            }
            if let Some(color) = &self.states.color {
                ctx.OMSetBlendState(color, None, u32::MAX);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Cache(HashMap<Key, Arc<States>>);
const MAX_STATES: usize = 256;
impl Cache {
    pub fn capture(
        &mut self,
        d: &IDirect3DDevice9,
        assets: &Assets,
        mode: Blend,
        clear: Option<Clear>,
        bias: Option<Bias>,
    ) -> Result<Option<Binding>> {
        let Blend::Fixed(blend) = mode else {
            return Err(invalid("missing D3D9 blend state"));
        };
        let get = |kind| -> Result<u32> {
            let mut value = 0;
            // SAFETY: read the actual device state, including applied state blocks.
            unsafe {
                d.GetRenderState(kind, &mut value)?;
            }
            Ok(value)
        };
        let depth = if blend.test {
            get(D3DRS_ZFUNC)?
        } else {
            D3DCMP_LESSEQUAL.0 as u32
        };
        let channels = get(D3DRS_COLORWRITEENABLE)?;
        let enabled = get(D3DRS_STENCILENABLE)? != 0;
        if !enabled && depth == D3DCMP_LESSEQUAL.0 as u32 && channels == 15 && bias.is_none() {
            return Ok(None);
        }
        if channels > 15 {
            return Err(invalid("invalid color write mask"));
        }
        let (stencil, reference, initial) = if enabled {
            let initial = clear.ok_or_else(|| invalid("stencil requires full D24S8 clear"))?;
            let front = Face {
                comparison: get(D3DRS_STENCILFUNC)?,
                fail: get(D3DRS_STENCILFAIL)?,
                hidden: get(D3DRS_STENCILZFAIL)?,
                pass: get(D3DRS_STENCILPASS)?,
            };
            // Both rasterizers use clockwise fronts. The CCW registers only
            // participate when D3D9 explicitly enables two-sided stencil.
            let back = if get(D3DRS_TWOSIDEDSTENCILMODE)? != 0 {
                Face {
                    comparison: get(D3DRS_CCW_STENCILFUNC)?,
                    fail: get(D3DRS_CCW_STENCILFAIL)?,
                    hidden: get(D3DRS_CCW_STENCILZFAIL)?,
                    pass: get(D3DRS_CCW_STENCILPASS)?,
                }
            } else {
                front
            };
            let stencil = Stencil {
                front,
                back,
                read: get(D3DRS_STENCILMASK)? as u8,
                write: get(D3DRS_STENCILWRITEMASK)? as u8,
            };
            (Some(stencil), get(D3DRS_STENCILREF)? as u8, Some(initial))
        } else {
            (None, 0, None)
        };
        let key = Key {
            blend,
            bias,
            depth,
            channels: channels as u8,
            stencil,
        };
        let states = if let Some(hit) = self.0.get(&key) {
            hit.clone()
        } else {
            if self.0.len() >= MAX_STATES {
                self.0.retain(|_, s| Arc::strong_count(s) > 1);
                if self.0.len() >= MAX_STATES {
                    return Err(invalid("output state limit"));
                }
            }
            let value = Arc::new(key.build(assets)?);
            self.0.insert(key, value.clone());
            value
        };
        Ok(Some(Binding {
            states,
            reference,
            initial,
        }))
    }
}
