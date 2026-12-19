use super::lighting::LightVertex;
use super::scene::{Bounds, Vertex};
use super::{Anisotropy, Driver, invalid, output};
use std::sync::Arc;
use windows::Win32::Foundation::{E_INVALIDARG, HMODULE};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::{Common::*, IDXGIDevice};
use windows::core::{Interface, Result};

#[derive(Clone)]
pub struct Mesh(
    pub(super) Arc<Geometry>,
    pub(super) Option<Arc<super::d3d9::Quad>>,
);
pub(super) struct Geometry {
    pub vertices: ID3D11Buffer,
    pub light_vertices: Option<ID3D11Buffer>,
    pub blend_vertices: Option<ID3D11Buffer>,
    pub has_uv1: bool,
    pub indices: ID3D11Buffer,
    pub count: u32,
    pub buffer_bytes: usize,
    pub topology: D3D_PRIMITIVE_TOPOLOGY,
    pub bounds: Bounds,
    owner: Arc<()>,
}
impl Mesh {
    pub(super) fn quad(&self) -> Option<&super::d3d9::Quad> {
        self.1.as_deref()
    }

    pub(super) fn bounds(&self) -> &Bounds {
        self.quad().map_or(&self.0.bounds, |quad| &quad.bounds)
    }
    pub(super) fn lines(&self) -> bool {
        matches!(
            self.0.topology,
            D3D_PRIMITIVE_TOPOLOGY_LINELIST | D3D_PRIMITIVE_TOPOLOGY_LINESTRIP
        )
    }
    pub(super) fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
#[derive(Clone)]
pub struct Texture(pub(super) Arc<Image>);
pub(super) struct Image {
    pub view: ID3D11ShaderResourceView,
    owner: Arc<()>,
}
impl Texture {
    pub(super) fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Immutable resources can be uploaded from any producer. Only the renderer
/// owns the immediate context. Device identity rejects assets from a prior reset.
#[derive(Clone)]
pub struct Assets {
    pub(super) device: ID3D11Device,
    owner: Arc<()>,
    pub(super) level: D3D_FEATURE_LEVEL,
}
impl Assets {
    pub(super) fn create(driver: Driver) -> Result<(Self, ID3D11DeviceContext)> {
        let kind = match driver {
            Driver::Hardware => D3D_DRIVER_TYPE_HARDWARE,
            Driver::Warp => D3D_DRIVER_TYPE_WARP,
        };
        let open = |levels: &[D3D_FEATURE_LEVEL]| {
            let (mut device, mut context, mut level) = (None, None, D3D_FEATURE_LEVEL::default());
            // SAFETY: null adapter selects the requested driver. No single-thread
            // flag, because producers may create immutable buffers concurrently.
            unsafe {
                D3D11CreateDevice(
                    None,
                    kind,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    Some(&mut level),
                    Some(&mut context),
                )?;
            }
            Ok((
                Self {
                    device: device.ok_or_else(|| invalid("missing D3D11 device"))?,
                    owner: Arc::new(()),
                    level,
                },
                context.ok_or_else(|| invalid("missing immediate context"))?,
            ))
        };
        let result: Result<_> = open(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]);
        match result {
            Err(e) if e.code() == E_INVALIDARG => open(&[D3D_FEATURE_LEVEL_11_0]),
            other => other,
        }
    }

    pub(super) fn description(&self) -> Result<windows::Win32::Graphics::Dxgi::DXGI_ADAPTER_DESC> {
        let dx: IDXGIDevice = self.device.cast()?;
        // SAFETY: the adapter is retained through the query.
        unsafe { dx.GetAdapter()?.GetDesc() }
    }

    pub fn adapter(&self) -> Result<String> {
        let desc = self.description()?;
        let end = desc
            .Description
            .iter()
            .position(|&x| x == 0)
            .unwrap_or(desc.Description.len());
        Ok(String::from_utf16_lossy(&desc.Description[..end]))
    }

    /// Keep the application's sampler when the operating system cannot
    /// report a memory budget or the local segment is under pressure.
    pub fn recommended_anisotropy(&self) -> Anisotropy {
        use windows::Win32::Graphics::Dxgi::{
            DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3,
        };
        let query = || -> Result<Anisotropy> {
            let dx: IDXGIDevice = self.device.cast()?;
            let mut memory = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            // SAFETY: query node zero of the adapter that owns this device.
            unsafe {
                let adapter: IDXGIAdapter3 = dx.GetAdapter()?.cast()?;
                let dedicated = adapter.GetDesc()?.DedicatedVideoMemory;
                adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut memory)?;
                Ok(quality(memory.Budget, memory.CurrentUsage, dedicated))
            }
        };
        query().unwrap_or_default()
    }
    pub fn feature_level(&self) -> &'static str {
        if self.level == D3D_FEATURE_LEVEL_11_1 {
            "11.1"
        } else {
            "11.0"
        }
    }

    pub(super) fn owns(&self, mesh: &Mesh, texture: Option<&Texture>) -> bool {
        Arc::ptr_eq(&self.owner, &mesh.0.owner)
            && texture.is_none_or(|t| Arc::ptr_eq(&self.owner, &t.0.owner))
    }

    pub(super) fn sampled_target(&self, target: &super::Target) -> Result<Texture> {
        self.sampled_image(&target.color)
    }

    pub(super) fn sampled_image(&self, image: &ID3D11Texture2D) -> Result<Texture> {
        // SAFETY: this single-sample image belongs to our device and was
        // created with the shader-resource bind flag.
        let view =
            unsafe { output(|out| self.device.CreateShaderResourceView(image, None, Some(out)))? };
        Ok(Texture(Arc::new(Image {
            view,
            owner: self.owner.clone(),
        })))
    }

    fn upload<T>(&self, data: &[T], bind: D3D11_BIND_FLAG) -> Result<ID3D11Buffer> {
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: u32::try_from(size_of_val(data)).map_err(|_| invalid("oversized buffer"))?,
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: bind.0 as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: data.as_ptr().cast(),
            ..Default::default()
        };
        // SAFETY: called with packed vertices, normals or indices. CreateBuffer takes
        // a synchronous copy of exactly ByteWidth bytes.
        unsafe { output(|p| self.device.CreateBuffer(&desc, Some(&init), Some(p))) }
    }
    pub fn mesh(&self, vertices: &[Vertex], indices: &[u32]) -> Result<Mesh> {
        self.primitive(
            vertices,
            indices,
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            None,
            None,
            false,
        )
    }
    pub(super) fn primitive(
        &self,
        vertices: &[Vertex],
        indices: &[u32],
        topology: D3D_PRIMITIVE_TOPOLOGY,
        light_vertices: Option<&[LightVertex]>,
        blend_vertices: Option<&[super::d3d9::BlendVertex]>,
        has_uv1: bool,
    ) -> Result<Mesh> {
        let valid = match topology {
            D3D_PRIMITIVE_TOPOLOGY_POINTLIST => true,
            D3D_PRIMITIVE_TOPOLOGY_LINELIST => indices.len().is_multiple_of(2),
            D3D_PRIMITIVE_TOPOLOGY_LINESTRIP => indices.len() >= 2,
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST => indices.len().is_multiple_of(3),
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP => indices.len() >= 3,
            _ => false,
        };
        if vertices.len() > 4_194_304
            || indices.len() > 16_777_216
            || indices.is_empty()
            || (has_uv1 && light_vertices.is_none())
            || blend_vertices.is_some_and(|v| {
                v.len() != vertices.len()
                    || !v.iter().all(|x| x.weights.iter().all(|n| n.is_finite()))
            })
            || light_vertices.is_some_and(|v| {
                v.len() != vertices.len()
                    || !v
                        .iter()
                        .all(|x| x.normal.iter().chain(&x.uv1).all(|n| n.is_finite()))
            })
            || !valid
            || indices.iter().any(|&i| i as usize >= vertices.len())
        {
            return Err(invalid("invalid primitive or index"));
        }
        let bounds = Bounds::from_vertices(vertices).ok_or_else(|| invalid("invalid vertex"))?;
        Ok(Mesh(
            Arc::new(Geometry {
                has_uv1,
                vertices: self.upload(vertices, D3D11_BIND_VERTEX_BUFFER)?,
                light_vertices: light_vertices
                    .map(|n| self.upload(n, D3D11_BIND_VERTEX_BUFFER))
                    .transpose()?,
                blend_vertices: blend_vertices
                    .map(|n| self.upload(n, D3D11_BIND_VERTEX_BUFFER))
                    .transpose()?,
                indices: self.upload(indices, D3D11_BIND_INDEX_BUFFER)?,
                count: indices.len() as u32,
                buffer_bytes: size_of_val(vertices)
                    + size_of_val(indices)
                    + light_vertices.map_or(0, size_of_val)
                    + blend_vertices.map_or(0, size_of_val),
                topology,
                bounds,
                owner: self.owner.clone(),
            }),
            None,
        ))
    }
    pub fn texture(&self, width: u32, height: u32, rgba: &[[u8; 4]]) -> Result<Texture> {
        if !(1..=8192).contains(&width)
            || !(1..=8192).contains(&height)
            || rgba.len() != (width * height) as usize
        {
            return Err(invalid("invalid texture dimensions"));
        }
        self.texture_data(
            width,
            height,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            &[(width * 4, rgba.as_flattened())],
        )
    }
    pub(super) fn texture_data(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
        levels: &[(u32, &[u8])],
    ) -> Result<Texture> {
        let (block, bytes) = match format {
            DXGI_FORMAT_A8_UNORM => (1, 1),
            DXGI_FORMAT_R8G8B8A8_UNORM
            | DXGI_FORMAT_B8G8R8A8_UNORM
            | DXGI_FORMAT_B8G8R8X8_UNORM => (1, 4),
            DXGI_FORMAT_B5G6R5_UNORM | DXGI_FORMAT_B5G5R5A1_UNORM | DXGI_FORMAT_B4G4R4A4_UNORM => {
                (1, 2)
            }
            DXGI_FORMAT_BC1_UNORM => (4, 8),
            DXGI_FORMAT_BC2_UNORM | DXGI_FORMAT_BC3_UNORM => (4, 16),
            _ => return Err(invalid("unsupported texture format")),
        };
        if !(1..=8192).contains(&width)
            || !(1..=8192).contains(&height)
            || !width.is_multiple_of(block)
            || !height.is_multiple_of(block)
            || levels.is_empty()
            || levels.len() > width.max(height).ilog2() as usize + 1
        {
            return Err(invalid("invalid texture dimensions or mip count"));
        }
        let mut init = Vec::with_capacity(levels.len());
        for (i, &(pitch, data)) in levels.iter().enumerate() {
            let columns = (width >> i).max(1).div_ceil(block);
            let rows = (height >> i).max(1).div_ceil(block);
            if pitch < columns * bytes || u64::from(pitch) * u64::from(rows) > data.len() as u64 {
                return Err(invalid("invalid texture stride or size"));
            }
            init.push(D3D11_SUBRESOURCE_DATA {
                pSysMem: data.as_ptr().cast(),
                SysMemPitch: pitch,
                SysMemSlicePitch: 0,
            });
        }
        let spec = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: levels.len() as u32,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        // SAFETY: every mip has a validated pitch and backing slice, alive
        // through CreateTexture2D. The resource view retains the texture.
        let view = unsafe {
            let image = output(|p| {
                self.device
                    .CreateTexture2D(&spec, Some(init.as_ptr()), Some(p))
            })?;
            output(|p| self.device.CreateShaderResourceView(&image, None, Some(p)))?
        };
        Ok(Texture(Arc::new(Image {
            view,
            owner: self.owner.clone(),
        })))
    }
}

fn quality(budget: u64, usage: u64, dedicated: usize) -> Anisotropy {
    let free = budget.saturating_sub(usage);
    if free < 256 << 20 || free < budget / 10 {
        Anisotropy::Off
    } else if dedicated < 512 << 20 || free < 768 << 20 {
        Anisotropy::X2
    } else if free < 2048u64 << 20 {
        Anisotropy::X4
    } else {
        Anisotropy::X8
    }
}

#[test]
fn filter_respects_memory_pressure() {
    let mb = 1u64 << 20;
    let card = 1024usize << 20;
    assert_eq!(quality(0, 0, card), Anisotropy::Off);
    assert_eq!(quality(4096 * mb, 4200 * mb, card), Anisotropy::Off);
    assert_eq!(quality(4096 * mb, 3700 * mb, card), Anisotropy::Off);
    assert_eq!(quality(4096 * mb, 0, 0), Anisotropy::X2);
    assert_eq!(quality(4096 * mb, 3500 * mb, card), Anisotropy::X2);
    assert_eq!(quality(4096 * mb, 3000 * mb, card), Anisotropy::X4);
    assert_eq!(quality(4096 * mb, 512 * mb, card), Anisotropy::X8);
}
