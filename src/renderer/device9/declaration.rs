use super::super::d3d9::Channels;
use super::invalid;
use windows::Win32::Graphics::Direct3D9::*;
use windows::core::Result;

#[derive(Clone, Copy)]
pub(super) struct Input {
    pub fvf: u32,
    pub channels: Channels,
    pub stride: u32,
}

#[derive(Default)]
pub(super) struct Cache(Option<(IDirect3DVertexDeclaration9, Input)>);
impl Cache {
    pub fn read(&mut self, device: &IDirect3DDevice9) -> Result<Input> {
        // SAFETY: query only the immutable layout bound on the owning thread.
        unsafe {
            // A synthesized FVF does not guarantee canonical field ordering.
            let source = device.GetVertexDeclaration()?;
            if let Some((old, input)) = &self.0
                && *old == source
            {
                return Ok(*input);
            }
            let mut elements = [D3DVERTEXELEMENT9::default(); 65];
            let mut n = 0;
            source.GetDeclaration(std::ptr::null_mut(), &mut n)?;
            if !(2..=elements.len() as u32).contains(&n) {
                return Err(invalid("invalid vertex declaration size"));
            }
            source.GetDeclaration(elements.as_mut_ptr(), &mut n)?;
            let input = parse(
                elements
                    .get(..n as usize)
                    .ok_or_else(|| invalid("changed vertex declaration"))?,
            )?;
            self.0 = Some((source, input));
            Ok(input)
        }
    }
}

fn parse(elements: &[D3DVERTEXELEMENT9]) -> Result<Input> {
    let Some((end, attributes)) = elements.split_last() else {
        return Err(invalid("empty vertex declaration"));
    };
    if end.Stream != 255 || end.Type != D3DDECLTYPE_UNUSED.0 as u8 {
        return Err(invalid("missing vertex declaration terminator"));
    }
    let (mut position, mut normal, mut diffuse, mut uv) = (None, None, None, None);
    let mut specular = None;
    let mut flags = 0;
    let mut weights = 0;
    let mut indexed = false;
    let mut stride = 0;
    let mut uv1 = None;
    for element in attributes {
        let at = usize::from(element.Offset);
        if element.Stream != 0 || element.Method != D3DDECLMETHOD_DEFAULT.0 as u8 || at != stride {
            return Err(invalid("noncontiguous or multiple vertex streams"));
        }
        let kind = D3DDECLTYPE(i32::from(element.Type));
        let usage = D3DDECLUSAGE(i32::from(element.Usage));
        stride += match (usage, element.UsageIndex, kind) {
            (D3DDECLUSAGE_POSITION, 0, D3DDECLTYPE_FLOAT3) if position.is_none() => {
                position = Some(at);
                flags |= D3DFVF_XYZ;
                12
            }
            (D3DDECLUSAGE_POSITIONT, 0, D3DDECLTYPE_FLOAT4) if position.is_none() => {
                position = Some(at);
                flags |= D3DFVF_XYZRHW;
                16
            }
            (
                D3DDECLUSAGE_BLENDWEIGHT,
                0,
                D3DDECLTYPE_FLOAT1 | D3DDECLTYPE_FLOAT2 | D3DDECLTYPE_FLOAT3 | D3DDECLTYPE_FLOAT4,
            ) if at == 12 && position == Some(0) && !indexed => {
                weights = kind.0 as usize + 1;
                weights * 4
            }
            (D3DDECLUSAGE_BLENDINDICES, 0, D3DDECLTYPE_UBYTE4)
                if at == 12 + weights * 4 && position == Some(0) && !indexed =>
            {
                indexed = true;
                4
            }
            (D3DDECLUSAGE_NORMAL, 0, D3DDECLTYPE_FLOAT3) if flags & D3DFVF_NORMAL == 0 => {
                normal = Some(at);
                flags |= D3DFVF_NORMAL;
                12
            }
            (D3DDECLUSAGE_COLOR, 0, D3DDECLTYPE_D3DCOLOR) if diffuse.is_none() => {
                diffuse = Some(at);
                flags |= D3DFVF_DIFFUSE;
                4
            }
            (D3DDECLUSAGE_COLOR, 1, D3DDECLTYPE_D3DCOLOR) if specular.is_none() => {
                specular = Some(at);
                flags |= D3DFVF_SPECULAR;
                4
            }
            (D3DDECLUSAGE_TEXCOORD, 0, D3DDECLTYPE_FLOAT2) if uv.is_none() => {
                uv = Some(at);
                8
            }
            (D3DDECLUSAGE_TEXCOORD, 1, D3DDECLTYPE_FLOAT2) if uv1.is_none() => {
                uv1 = Some(at);
                8
            }
            _ => return Err(invalid("unsupported vertex declaration element")),
        }
    }
    let position = position.ok_or_else(|| invalid("missing vertex position"))?;
    flags |= match (uv, uv1) {
        (Some(_), Some(_)) => D3DFVF_TEX2,
        (Some(_), None) => D3DFVF_TEX1,
        (None, None) => 0,
        (None, Some(_)) => return Err(invalid("noncontiguous texture coordinates")),
    };
    let slots = weights + usize::from(indexed);
    if slots > 0 {
        if flags & D3DFVF_POSITION_MASK != D3DFVF_XYZ {
            return Err(invalid("non-spatial blend"));
        }
        flags = (flags & !D3DFVF_POSITION_MASK) | (D3DFVF_XYZB1 + 2 * (slots as u32 - 1));
        if indexed {
            flags |= D3DFVF_LASTBETA_UBYTE4;
        }
    }
    Ok(Input {
        fvf: flags,
        channels: Channels {
            position,
            normal,
            diffuse,
            specular,
            uv,
            uv1,
        },
        stride: stride as u32,
    })
}
