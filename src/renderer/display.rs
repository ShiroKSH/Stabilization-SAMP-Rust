use super::{Renderer, invalid, target::spec};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::{Common::*, *};
use windows::core::{Interface, Result};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

pub(super) struct Display {
    chain: IDXGISwapChain1,
    interval: u32,
}
impl Display {
    pub fn resize(&self, width: u32, height: u32) -> Result<()> {
        // SAFETY: present never keeps a back buffer alive between frames.
        unsafe {
            self.chain.ResizeBuffers(
                0,
                width,
                height,
                DXGI_FORMAT_UNKNOWN,
                DXGI_SWAP_CHAIN_FLAG(0),
            )
        }
    }
}

impl Renderer {
    pub(super) fn reset_display(
        &mut self,
        size: [u32; 2],
        samples: u32,
        vsync: bool,
    ) -> Result<()> {
        if self.display.is_none() {
            return Err(invalid("no window attached"));
        }
        self.resize_target(size, samples)?;
        if let Some(display) = &mut self.display {
            display.interval = u32::from(vsync);
        }
        Ok(())
    }

    /// Bind one flip-model swap chain to an application-owned window.
    /// The window must not have another swap chain. Continue pumping its messages
    /// while a render worker presents or shuts down.
    pub fn attach_window(&mut self, window: HWND, vsync: bool) -> Result<()> {
        self.attach_display(window, vsync, false)
    }

    pub(super) fn attach_display(&mut self, window: HWND, vsync: bool, mixed: bool) -> Result<()> {
        if self.display.is_some() || self.publisher.is_some() || window.is_invalid() {
            return Err(invalid("invalid window or already attached"));
        }
        let mut owner = 0;
        // SAFETY: Windows validates this handle. Accept only the caller's own window.
        unsafe {
            if GetWindowThreadProcessId(window.0, &mut owner) == 0 || owner != GetCurrentProcessId()
            {
                return Err(invalid("window is not owned by this process"));
            }
        }
        let device = &self.assets.device;
        let dx: IDXGIDevice = device.cast()?;
        let source = spec(self.target.width, self.target.height);
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: source.Width,
            Height: source.Height,
            Format: source.Format,
            SampleDesc: source.SampleDesc,
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: if mixed { 1 } else { 2 },
            Scaling: DXGI_SCALING_STRETCH,
            // Alternating D3D9 and DXGI presentation to one HWND requires blit.
            SwapEffect: if mixed {
                DXGI_SWAP_EFFECT_DISCARD
            } else {
                DXGI_SWAP_EFFECT_FLIP_DISCARD
            },
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        // SAFETY: the matching factory comes from this device, never another GPU.
        let chain = unsafe {
            let factory: IDXGIFactory2 = dx.GetAdapter()?.GetParent()?;
            factory.CreateSwapChainForHwnd(device, window, &desc, None, None)?
        };
        self.display = Some(Display {
            chain,
            interval: u32::from(vsync),
        });
        Ok(())
    }

    pub fn present(&mut self) -> Result<()> {
        let display = self
            .display
            .as_ref()
            .ok_or_else(|| invalid("no window attached"))?;
        // SAFETY: identical formats and extents. Copy on the same context that drew
        // the frame. The temporary back buffer is dropped before the next resize.
        unsafe {
            let dst: ID3D11Texture2D = display.chain.GetBuffer(0)?;
            self.context.CopyResource(&dst, &self.target.color);
            display
                .chain
                .Present(display.interval, DXGI_PRESENT(0))
                .ok()
        }
    }

    pub fn detach_window(&mut self) {
        if self.display.take().is_some() {
            // SAFETY: discard deferred references before creating a replacement chain.
            unsafe {
                self.context.Flush();
            }
        }
    }
}
