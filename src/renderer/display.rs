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
    #[cfg(target_arch = "x86")]
    hud: Option<super::hud::Hud>,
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
            #[cfg(target_arch = "x86")]
            hud: None,
        });
        Ok(())
    }

    #[cfg(target_arch = "x86")]
    pub(crate) fn enable_hud(
        &mut self,
        pool: &crate::executor::Executor,
        visible: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        if let Some(display) = &mut self.display {
            display.hud = Some(super::hud::Hud::new(pool.telemetry(), visible.clone()));
        }
    }

    fn window_image(&mut self) -> Result<ID3D11Texture2D> {
        #[cfg(target_arch = "x86")]
        let size = self.size();
        let display = self
            .display
            .as_mut()
            .ok_or_else(|| invalid("no window attached"))?;
        // SAFETY: identical formats and extents. Copy on the same context that drew
        // the frame. The temporary back buffer is dropped before the next resize.
        unsafe {
            let dst: ID3D11Texture2D = display.chain.GetBuffer(0)?;
            self.context.CopyResource(&dst, &self.target.color);
            #[cfg(target_arch = "x86")]
            if let Some(hud) = &mut display.hud {
                hud.draw(&self.assets.device, &self.context, &dst, size);
            }
            Ok(dst)
        }
    }

    pub fn present(&mut self) -> Result<()> {
        self.window_image()?;
        let display = self.display.as_ref().unwrap();
        // SAFETY: window_image validated the display and released the buffer.
        unsafe {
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

#[cfg(all(test, target_arch = "x86"))]
#[test]
#[ignore = "requires a desktop and a native D3D11 swap chain"]
fn hardware_hud_is_only_on_the_display() {
    use super::{Driver, Frame, Target};
    use crate::{executor::Executor, game_device::fixture::hidden_window_size};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    };
    let host = hidden_window_size(800, 600);
    let pool = Executor::new(2).unwrap();
    let mut gpu = Renderer::with_samples(Driver::Hardware, 800, 600, 2).unwrap();
    gpu.attach_display(host.0, false, true).unwrap();
    let visible = Arc::new(AtomicBool::new(true));
    gpu.enable_hud(&pool, &visible);
    for [w, h] in [[800, 600], [640, 400], [1920, 1080]] {
        gpu.resize(w, h).unwrap();
        gpu.draw(
            &Frame {
                clear: [1., 0., 0., 1.],
                ..Default::default()
            },
            &pool,
        )
        .unwrap();
        let mut output = Target::new(&gpu.assets.device, w, h, 1, false).unwrap();
        let mut read = |enabled| {
            visible.store(enabled, Relaxed);
            let image = gpu.window_image().unwrap();
            // SAFETY: both resources belong to this device and match the window.
            unsafe {
                gpu.context.CopyResource(&output.color, &image);
            }
            output.pixels(&gpu.assets.device, &gpu.context).unwrap()
        };
        let frame = read(true);
        assert!(read(true) == frame);
        let hidden = read(false);
        assert!(hidden.iter().all(|&p| p == [255, 0, 0, 255]));
        let expected = super::hud::WIDTH * super::hud::HEIGHT * h.div_ceil(540).pow(2);
        let changed = frame.iter().zip(&hidden).filter(|(a, b)| a != b).count();
        assert_eq!(changed as u32, expected);
        visible.store(true, Relaxed);
        gpu.present().unwrap();
        assert!(gpu.pixels().unwrap() == hidden);
        println!(
            "display hud width={w} height={h} overlay={changed} scene_differences=0 hidden_differences=0"
        );
    }
    gpu.detach_window();
}
