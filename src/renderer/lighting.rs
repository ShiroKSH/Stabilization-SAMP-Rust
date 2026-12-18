use super::{Matrix, invalid, output};
use std::sync::Arc;
use windows::Win32::Graphics::Direct3D::D3D11_SRV_DIMENSION_BUFFER;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32A32_FLOAT;
use windows::core::Result;

pub(super) type Normal = [[f32; 3]; 3];

/// Inverse transpose of the linear part, using the row-vector convention.
/// The caller falls back to native drawing for singular bone transforms.
pub(super) fn normal_transform(m: &Matrix) -> Option<Normal> {
    let [a, b, c, _] = m.map(|[x, y, z, _]| [x, y, z]);
    let cross =
        |[x, y, z]: [f32; 3], [u, v, w]: [f32; 3]| [y * w - z * v, z * u - x * w, x * v - y * u];
    let cofactors = [cross(b, c), cross(c, a), cross(a, b)];
    let [x, y, z] = cofactors[0];
    let det = x * a[0] + y * a[1] + z * a[2];
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let result = cofactors.map(|row| row.map(|v| v / det));
    result
        .iter()
        .flatten()
        .all(|v| v.is_finite())
        .then_some(result)
}

/// Immutable lighting captured at the time of a D3D9 draw. The data is
/// independent of mesh identity, so moving a light never reloads a mesh.
#[derive(Clone)]
pub struct Lighting {
    pub(super) rows: Arc<[[f32; 4]]>,
    pub(super) shaded: bool,
    pub(super) vertex_specular: bool,
}
impl Lighting {
    pub(super) fn same_sources(&self, other: &Self) -> bool {
        // The first six rows are recomputed from the per-object transform.
        // Without shading only range fog may carry a position transform.
        self.shaded == other.shaded
            && self.vertex_specular == other.vertex_specular
            && (!self.shaded || self.rows[6..] == other.rows[6..])
    }
}

// Keep the secondary vertex stream optional. The shader reads the last
// word as an integer, preserving every possible packed colour bit pattern.
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(super) struct LightVertex {
    pub normal: [f32; 3],
    pub specular: [u8; 4],
    pub uv1: [f32; 2],
}
const _: () = assert!(size_of::<LightVertex>() == 24);

struct Buffer {
    data: ID3D11Buffer,
    view: ID3D11ShaderResourceView,
    capacity: usize,
}
#[derive(Default)]
pub(super) struct ParameterStream(Option<Buffer>);
impl ParameterStream {
    pub fn fill(
        &mut self,
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        rows: &[[f32; 4]],
    ) -> Result<Option<ID3D11ShaderResourceView>> {
        if rows.is_empty() {
            return Ok(None);
        }
        if rows.len() > 1 << 22 {
            return Err(invalid("oversized vertex parameter table"));
        }
        if self.0.as_ref().is_none_or(|b| b.capacity < rows.len()) {
            let capacity = rows.len().next_power_of_two().max(64);
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: (capacity * 16) as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let spec = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                ViewDimension: D3D11_SRV_DIMENSION_BUFFER,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D11_BUFFER_SRV {
                        Anonymous1: D3D11_BUFFER_SRV_0 { FirstElement: 0 },
                        Anonymous2: D3D11_BUFFER_SRV_1 {
                            NumElements: capacity as u32,
                        },
                    },
                },
            };
            // SAFETY: the typed view spans the exact number of float4 elements
            // in the dynamic buffer and stays on its owning D3D11 device.
            self.0 = Some(unsafe {
                let data = output(|p| device.CreateBuffer(&desc, None, Some(p)))?;
                let view =
                    output(|p| device.CreateShaderResourceView(&data, Some(&spec), Some(p)))?;
                Buffer {
                    data,
                    view,
                    capacity,
                }
            });
        }
        let buffer = self
            .0
            .as_ref()
            .ok_or_else(|| invalid("missing vertex parameter buffer"))?;
        let mut dest = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the current frame owns this discard mapping through Unmap.
        unsafe {
            ctx.Map(&buffer.data, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut dest))?;
            std::ptr::copy_nonoverlapping(rows.as_ptr(), dest.pData.cast(), rows.len());
            ctx.Unmap(&buffer.data, 0);
        }
        Ok(Some(buffer.view.clone()))
    }
}

#[test]
fn normals_remain_perpendicular_under_scale_and_shear() {
    let mut m = super::IDENTITY;
    m[0] = [0., 2., 1., 0.];
    m[1] = [-1., 0., 0., 0.];
    m[2] = [0., 0., 3., 0.];
    let n = normal_transform(&m).unwrap();
    for (i, u) in n.iter().enumerate() {
        for (j, v) in m[..3].iter().enumerate() {
            let dot = u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
            assert!((dot - f32::from(i == j)).abs() < 1e-6);
        }
    }
    m[2] = m[1];
    assert!(normal_transform(&m).is_none());
}
