//! The screen: pixels, and whatever it takes to make them visible.
//!
//! With the boot loader's framebuffer, writing a pixel shows it. With a GPU
//! (`gpu.rs`) the pixels are ordinary memory, and nothing changes on the
//! monitor until the driver says which rectangle did. So everything the broker
//! draws goes through here, which remembers the rectangle that covers it, and
//! the main loop calls [`Screen::present`] once per turn.
use crate::gpu::Gpu;
use libdraw::Canvas;
use libwrit::abi::types::MapFlags;
use libwrit::device::Device;
use libwrit::mem::Mapping;
use libwrit::println;

enum Output {
    /// The loader's framebuffer, mapped for as long as the canvas is used.
    Framebuffer { _mapping: Mapping },
    Gpu(Gpu),
}

pub(crate) struct Screen {
    canvas: Canvas,
    output: Output,
    /// Left, top, right and bottom of what was drawn since `present`.
    damage: Option<(u32, u32, u32, u32)>,
}

impl Screen {
    /// The GPU if there is one and it works, else the loader's framebuffer.
    pub(crate) fn open(framebuffer: Option<Device>, gpu: Option<Device>) -> Option<Self> {
        if let Some(device) = gpu {
            match Gpu::start(device) {
                Ok((gpu, canvas)) => {
                    println!("display: virtio-gpu, {}x{}", canvas.width(), canvas.height());
                    return Some(Self { canvas, output: Output::Gpu(gpu), damage: None });
                }
                Err(error) => println!("display: the GPU did not start ({error:?}); using the boot framebuffer"),
            }
        }
        let device = framebuffer?;
        let info = device.info().ok()?;
        if info.bpp != 32 {
            return None;
        }
        let mapping = device
            .map(info.pitch as u64 * info.height as u64, MapFlags::WRITE.or(MapFlags::WRITE_COMBINE))
            .ok()?;
        // SAFETY: this broker alone owns the framebuffer mapping, which lives
        // in `output` beside the canvas.
        let canvas = unsafe { Canvas::from_raw(mapping.base() as *mut u8, info.width, info.height, info.pitch) };
        Some(Self { canvas, output: Output::Framebuffer { _mapping: mapping }, damage: None })
    }

    pub(crate) fn width(&self) -> u32 {
        self.canvas.width()
    }

    pub(crate) fn height(&self) -> u32 {
        self.canvas.height()
    }

    pub(crate) fn clear(&mut self, color: u32) {
        self.canvas.clear(color);
        self.touch(0, 0, self.width(), self.height());
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn blit(&mut self, x: u32, y: u32, src: &Canvas, src_x: u32, src_y: u32, w: u32, h: u32) {
        self.canvas.blit(x, y, src, src_x, src_y, w, h);
        self.touch(x, y, w, h);
    }

    pub(crate) fn put_pixel(&mut self, x: u32, y: u32, color: u32) {
        self.canvas.put_pixel(x, y, color);
        self.touch(x, y, 1, 1);
    }

    fn touch(&mut self, x: u32, y: u32, w: u32, h: u32) {
        let right = x.saturating_add(w).min(self.width());
        let bottom = y.saturating_add(h).min(self.height());
        if x >= right || y >= bottom {
            return;
        }
        self.damage = Some(match self.damage {
            Some((l, t, r, b)) => (l.min(x), t.min(y), r.max(right), b.max(bottom)),
            None => (x, y, right, bottom),
        });
    }

    /// Put what was drawn on the monitor.
    pub(crate) fn present(&mut self) {
        if let (Some((left, top, right, bottom)), Output::Gpu(gpu)) = (self.damage.take(), &mut self.output) {
            gpu.update(left, top, right - left, bottom - top);
        }
    }
}
