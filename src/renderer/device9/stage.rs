use super::super::{TextureStage, invalid};
use windows::Win32::Graphics::Direct3D9::*;
use windows::core::Result;

#[derive(Default)]
struct Inputs {
    later: bool,
    texture: bool,
    factor: bool,
    constant: bool,
}
impl Inputs {
    fn argument(&mut self, value: u32) -> Result<u32> {
        if value & !(D3DTA_SELECTMASK | D3DTA_COMPLEMENT | D3DTA_ALPHAREPLICATE) != 0 {
            return Err(invalid("unsupported texture argument modifier"));
        }
        let source = match value & D3DTA_SELECTMASK {
            D3DTA_CURRENT => 0,
            D3DTA_DIFFUSE if self.later => 3,
            D3DTA_DIFFUSE => 0,
            D3DTA_TEXTURE => {
                self.texture = true;
                1
            }
            D3DTA_TFACTOR => {
                self.factor = true;
                2
            }
            D3DTA_CONSTANT => {
                self.constant = true;
                2
            }
            _ => return Err(invalid("native texture argument")),
        };
        Ok(source
            | (u32::from(value & D3DTA_COMPLEMENT != 0) << 2)
            | (u32::from(value & D3DTA_ALPHAREPLICATE != 0) << 3))
    }

    fn operation(&mut self, mode: D3DTEXTUREOP, left: u32, right: u32, bound: bool) -> Result<u32> {
        // An unbound stage with the default texture operand passes through
        // diffuse colour. The default white texture gives the same result.
        if !self.later
            && !bound
            && left == D3DTA_TEXTURE
            && (mode == D3DTOP_SELECTARG1
                || (mode == D3DTOP_MODULATE && matches!(right, D3DTA_CURRENT | D3DTA_DIFFUSE)))
        {
            return Ok(0);
        }
        let (mode, first, second) = match mode {
            D3DTOP_SELECTARG1 => (D3DTOP_SELECTARG1, self.argument(left)?, 0),
            D3DTOP_SELECTARG2 => (D3DTOP_SELECTARG1, self.argument(right)?, 0),
            D3DTOP_MODULATE
            | D3DTOP_MODULATE2X
            | D3DTOP_MODULATE4X
            | D3DTOP_ADD
            | D3DTOP_ADDSIGNED
            | D3DTOP_ADDSIGNED2X
            | D3DTOP_SUBTRACT
            | D3DTOP_ADDSMOOTH
            | D3DTOP_BLENDDIFFUSEALPHA
            | D3DTOP_BLENDTEXTUREALPHA
            | D3DTOP_BLENDFACTORALPHA
            | D3DTOP_BLENDCURRENTALPHA => (mode, self.argument(left)?, self.argument(right)?),
            _ => return Err(invalid("native texture operation")),
        };
        self.texture |= mode == D3DTOP_BLENDTEXTUREALPHA;
        self.factor |= mode == D3DTOP_BLENDFACTORALPHA;
        if (mode == D3DTOP_MODULATE && matches!((first, second), (0, 1) | (1, 0)))
            || (!bound && mode == D3DTOP_SELECTARG1 && first == 0)
        {
            return Ok(0);
        }
        // A 16-bit channel stores the D3DTEXTUREOP value and two four-bit
        // selectors. Texture and vertex colour use the fast path (zero).
        Ok(((mode.0 as u32) << 8) | (second << 4) | first)
    }
}

pub(super) fn read(
    device: &IDirect3DDevice9,
    stage: impl Fn(D3DTEXTURESTAGESTATETYPE) -> Result<u32>,
    bound: bool,
    later: bool,
    color: D3DTEXTUREOP,
) -> Result<(TextureStage, bool)> {
    if stage(D3DTSS_RESULTARG)? != D3DTA_CURRENT {
        return Err(invalid("native texture stage destination"));
    }
    let mut inputs = Inputs {
        later,
        ..Default::default()
    };
    let rgb = inputs.operation(
        color,
        stage(D3DTSS_COLORARG1)?,
        stage(D3DTSS_COLORARG2)?,
        bound,
    )?;
    let alpha = inputs.operation(
        D3DTEXTUREOP(stage(D3DTSS_ALPHAOP)? as i32),
        stage(D3DTSS_ALPHAARG1)?,
        stage(D3DTSS_ALPHAARG2)?,
        bound,
    )?;
    if (inputs.texture && !bound) || (inputs.constant && inputs.factor) {
        return Err(invalid("native texture stage inputs"));
    }
    let mut value = 0;
    if inputs.constant {
        value = stage(D3DTSS_CONSTANT)?;
    } else if inputs.factor {
        // SAFETY: this is a synchronous owner-thread read of one colour.
        unsafe {
            device.GetRenderState(D3DRS_TEXTUREFACTOR, &mut value)?;
        }
    }
    let [b, g, r, a] = value.to_le_bytes();
    Ok((
        TextureStage {
            operations: rgb | (alpha << 16),
            factor: [r, g, b, a],
        },
        inputs.texture,
    ))
}
