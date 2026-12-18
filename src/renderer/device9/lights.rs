use super::super::{Lighting, Matrix, invalid, lighting::normal_transform};
use windows::Win32::Graphics::{Direct3D::D3DVECTOR, Direct3D9::*};
use windows::core::{BOOL, Result};

const MAX_ACTIVE: usize = 8;
const MAX_TRACKED: usize = 256;

// A state block can re-enable an earlier light without another LightEnable
// call. Keep the list of slots, but never cache their values across draws.
#[derive(Default)]
pub(super) struct Slots {
    known: Vec<u32>,
    overflow: bool,
}
impl Slots {
    pub fn initial(d: &IDirect3DDevice9) -> Self {
        let mut slots = Self::default();
        for index in 0..MAX_TRACKED as u32 {
            let mut active = BOOL::default();
            // SAFETY: this is a read on the device's owning thread. Undefined
            // slots return an error and do not belong in the tracked set.
            if unsafe { d.GetLightEnable(index, &mut active) }.is_ok() && active.as_bool() {
                slots.track(index);
            }
        }
        slots
    }
    pub fn track(&mut self, index: u32) {
        if let Err(i) = self.known.binary_search(&index) {
            if self.known.len() >= MAX_TRACKED {
                self.overflow = true;
            } else {
                self.known.insert(i, index);
            }
        }
    }

    pub fn capture(
        &self,
        d: &IDirect3DDevice9,
        view: &Matrix,
        eye: &Matrix,
        channels: super::super::d3d9::Channels,
        state: impl Fn(D3DRENDERSTATETYPE) -> Result<u32>,
    ) -> Result<Lighting> {
        if self.overflow || eye.map(|r| r[3]) != [0., 0., 0., 1.] {
            return Err(invalid("unsupported lighting transform or light count"));
        }
        let normals = normal_transform(eye).ok_or_else(|| invalid("singular normal transform"))?;
        let mut mat = D3DMATERIAL9::default();
        // SAFETY: every state query completes on the D3D9 owner before
        // immutable numbers are transferred to the rendering worker.
        unsafe {
            d.GetMaterial(&mut mat)?;
        }
        let mut sources = 0;
        if (channels.diffuse.is_some() || channels.specular.is_some())
            && state(D3DRS_COLORVERTEX)? != 0
        {
            for (slot, bit) in [
                (D3DRS_DIFFUSEMATERIALSOURCE, 1),
                (D3DRS_AMBIENTMATERIALSOURCE, 2),
                (D3DRS_EMISSIVEMATERIALSOURCE, 4),
                (D3DRS_SPECULARMATERIALSOURCE, 8),
            ] {
                match D3DMATERIALCOLORSOURCE(state(slot)? as i32) {
                    D3DMCS_COLOR1 if channels.diffuse.is_some() => sources |= bit,
                    D3DMCS_COLOR2 if channels.specular.is_some() => sources |= bit << 4,
                    D3DMCS_MATERIAL | D3DMCS_COLOR1 | D3DMCS_COLOR2 => (),
                    _ => return Err(invalid("native material color source")),
                }
            }
        }
        let specular = state(D3DRS_SPECULARENABLE)? != 0;
        if specular {
            if mat.Power < 0. {
                return Err(invalid("invalid specular exponent"));
            }
            sources |= 256;
            if state(D3DRS_LOCALVIEWER)? != 0 {
                sources |= 512;
            }
        }
        let normalize = state(D3DRS_NORMALIZENORMALS)? != 0;
        let [b, g, r, _] = state(D3DRS_AMBIENT)?.to_le_bytes();
        let mut rows = Vec::with_capacity(11 + 6 * self.known.len().min(MAX_ACTIVE));
        for col in [0, 1, 2] {
            rows.push(eye.map(|row| row[col]));
        }
        for col in [0, 1, 2] {
            let [x, y, z] = normals.map(|r| r[col]);
            rows.push([x, y, z, 0.]);
        }
        rows.push([r as f32 / 255., g as f32 / 255., b as f32 / 255., 0.]);
        rows.push(rgb(mat.Diffuse, mat.Diffuse.a));
        rows.push(rgb(mat.Ambient, sources as f32));
        rows.push(rgb(mat.Emissive, f32::from(normalize)));
        rows.push(if specular {
            rgb(mat.Specular, mat.Power)
        } else {
            [0.; 4]
        });
        let mut count = 0;
        for &slot in &self.known {
            let mut enabled = BOOL::default();
            let mut light = D3DLIGHT9::default();
            unsafe {
                d.GetLightEnable(slot, &mut enabled)?;
                if !enabled.as_bool() {
                    continue;
                }
                if count == MAX_ACTIVE {
                    return Err(invalid("native active light count"));
                }
                d.GetLight(slot, &mut light)?;
            }
            append(&mut rows, light, view)?;
            count += 1;
        }
        rows[6][3] = count as f32;
        if !rows.iter().flatten().all(|v| v.is_finite()) {
            return Err(invalid("invalid light parameters"));
        }
        Ok(Lighting {
            rows: rows.into(),
            shaded: true,
            vertex_specular: false,
        })
    }
}

fn rgb(color: D3DCOLORVALUE, alpha: f32) -> [f32; 4] {
    [color.r, color.g, color.b, alpha]
}
fn project(v: D3DVECTOR, view: &Matrix, position: bool) -> [f32; 3] {
    std::array::from_fn(|c| {
        v.x * view[0][c]
            + v.y * view[1][c]
            + v.z * view[2][c]
            + if position { view[3][c] } else { 0. }
    })
}

fn append(rows: &mut Vec<[f32; 4]>, light: D3DLIGHT9, view: &Matrix) -> Result<()> {
    let kind = match light.Type {
        D3DLIGHT_DIRECTIONAL => 0,
        D3DLIGHT_POINT => 1,
        D3DLIGHT_SPOT => 2,
        _ => return Err(invalid("unknown light kind")),
    };
    let mut origin = [0.; 4];
    let mut axis = [0.; 4];
    let mut attenuation = [1., 0., 0., 0.];
    let (mut inner, mut outer) = (0., 0.);
    if kind != 0 {
        if !light.Range.is_finite() || light.Range <= 0. {
            return Err(invalid("invalid light range"));
        }
        origin[..3].copy_from_slice(&project(light.Position, view, true));
        origin[3] = kind as f32;
        axis[3] = light.Range;
        attenuation = [
            light.Attenuation0,
            light.Attenuation1,
            light.Attenuation2,
            0.,
        ];
        if attenuation[..3].iter().any(|&a| a < 0.) || attenuation[..3] == [0.; 3] {
            return Err(invalid("invalid light attenuation"));
        }
    }
    if kind != 1 {
        let v = project(light.Direction, view, false);
        let len = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if !len.is_finite() || len <= 1e-12 {
            return Err(invalid("invalid light direction"));
        }
        axis[..3].copy_from_slice(&v.map(|c| c / len));
    }
    if kind == 2 {
        if !(0.0..=std::f32::consts::PI).contains(&light.Phi)
            || !(0.0..light.Phi).contains(&light.Theta)
            || light.Falloff < 0.
        {
            return Err(invalid("unsupported spot cone"));
        }
        inner = (0.5 * light.Theta).cos();
        outer = (0.5 * light.Phi).cos();
        if inner <= outer {
            return Err(invalid("empty spot cone"));
        }
        attenuation[3] = light.Falloff;
    }
    rows.extend([
        origin,
        axis,
        rgb(light.Diffuse, inner),
        rgb(light.Ambient, outer),
        attenuation,
        rgb(light.Specular, 0.),
    ]);
    Ok(())
}
