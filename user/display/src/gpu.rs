//! A virtio-gpu driver: modesetting and 2D updates (virtio 1.2, section 5.7).
//!
//! The device is driven by messages on a queue in shared memory. To light the
//! screen the driver asks what size it should be, creates a *resource* (an
//! image on the host) of that size, gives it guest memory to be filled from,
//! and points the *scanout* (the monitor) at it. From then on an update is two
//! commands: copy this rectangle from guest memory into the resource, then
//! show that rectangle.
//!
//! Updates are not waited for. Each is queued, and the driver only blocks when
//! every command slot is in use, so drawing costs the broker a memory copy and
//! one register write. The device takes commands in order, which keeps the
//! copy ahead of the show.
//!
//! The kernel reads PCI configuration space and reports where the registers
//! are (`DeviceInfo::virtio_common` and its neighbours). There is no bindable
//! interrupt in WritOS yet, so completions are polled.
//!
//! Not here: 3D (virgl), the hardware cursor, more than one monitor, and
//! following the host window when it is resized.
use core::sync::atomic::{fence, Ordering};
use libdraw::Canvas;
use libwrit::abi::types::{device_kind, MapFlags};
use libwrit::device::{Device, Dma};
use libwrit::mem::Mapping;
use libwrit::{clock_ns, println, yield_now, Error};

// Common configuration registers (section 4.1.4.3).
const DEVICE_FEATURE_SELECT: u64 = 0;
const DEVICE_FEATURE: u64 = 4;
const DRIVER_FEATURE_SELECT: u64 = 8;
const DRIVER_FEATURE: u64 = 12;
const DEVICE_STATUS: u64 = 20;
const QUEUE_SELECT: u64 = 22;
const QUEUE_SIZE: u64 = 24;
const QUEUE_ENABLE: u64 = 28;
const QUEUE_NOTIFY_OFF: u64 = 30;
const QUEUE_DESC: u64 = 32;
const QUEUE_DRIVER: u64 = 40;
const QUEUE_DEVICE: u64 = 48;
const COMMON_LEN: u64 = 56;

const ACKNOWLEDGE: u8 = 1;
const DRIVER: u8 = 2;
const DRIVER_OK: u8 = 4;
const FEATURES_OK: u8 = 8;

/// Feature bit 32, in the second word: the device speaks virtio 1.0.
const VERSION_1: u32 = 1 << 0;

// Commands and responses (section 5.7.6.7).
const GET_DISPLAY_INFO: u32 = 0x0100;
const RESOURCE_CREATE_2D: u32 = 0x0101;
const SET_SCANOUT: u32 = 0x0103;
const RESOURCE_FLUSH: u32 = 0x0104;
const TRANSFER_TO_HOST_2D: u32 = 0x0105;
const RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const OK_NODATA: u32 = 0x1100;
const OK_DISPLAY_INFO: u32 = 0x1101;

/// B8G8R8X8: a little-endian `0x00RRGGBB`, which is what `Canvas` draws.
const FORMAT_BGRX: u32 = 2;
/// The one resource this driver makes. Zero means "none".
const SCREEN: u32 = 1;

/// Commands in flight at once. Each takes two descriptors: the request, and
/// the response the device writes.
const SLOTS: u16 = 16;
const QUEUE_LEN: u16 = SLOTS * 2;
/// Bytes per slot: the request at the start, the response at `RESPONSE`.
const SLOT_LEN: u64 = 512;
const RESPONSE: u64 = 64;
/// The longest response: a header and sixteen 24-byte monitors.
const RESPONSE_LEN: u32 = 24 + 16 * 24;

// Where things are in the queue's memory.
const DESC: u64 = 0;
const AVAIL: u64 = 1024;
const USED: u64 = 2048;
const COMMANDS: u64 = 4096;
const QUEUE_BYTES: u64 = COMMANDS + SLOTS as u64 * SLOT_LEN;

const DESC_NEXT: u16 = 1;
const DESC_WRITE: u16 = 2;
/// "Do not interrupt": nobody would answer.
const AVAIL_NO_INTERRUPT: u16 = 1;

/// The largest DMA block the kernel hands out, and so the largest screen.
const MAX_FRAME: u64 = 4 << 20;
/// Used when the host's window would not fit in `MAX_FRAME`.
const FALLBACK: (u32, u32) = (1280, 800);

/// How long the device may take over anything before it counts as broken.
const TIMEOUT_NS: u64 = 2_000_000_000;

#[repr(C)]
#[derive(Clone, Copy)]
struct Descriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

/// The header of a request, whose other fields (flags, fence, context) this
/// driver leaves zero.
#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    kind: u32,
    zero: [u32; 5],
}

impl Header {
    fn new(kind: u32) -> Self {
        Self { kind, zero: [0; 5] }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

#[repr(C)]
struct CreateResource {
    header: Header,
    resource: u32,
    format: u32,
    width: u32,
    height: u32,
}

#[repr(C)]
struct AttachBacking {
    header: Header,
    resource: u32,
    entries: u32,
    address: u64,
    length: u32,
    padding: u32,
}

#[repr(C)]
struct SetScanout {
    header: Header,
    rect: Rect,
    scanout: u32,
    resource: u32,
}

#[repr(C)]
struct Transfer {
    header: Header,
    rect: Rect,
    offset: u64,
    resource: u32,
    padding: u32,
}

#[repr(C)]
struct Flush {
    header: Header,
    rect: Rect,
    resource: u32,
    padding: u32,
}

/// The device's registers.
struct Registers {
    mapping: Mapping,
    common: u64,
}

impl Registers {
    /// The register at `offset` in the common configuration.
    fn at<T>(&self, offset: u64) -> *mut T {
        (self.mapping.base() + self.common + offset) as *mut T
    }
    fn read<T: Copy>(&self, offset: u64) -> T {
        // SAFETY: `Gpu::start` checked that the common configuration is inside
        // the mapping, and every offset above is naturally aligned in it.
        unsafe { self.at::<T>(offset).read_volatile() }
    }
    fn write<T: Copy>(&self, offset: u64, value: T) {
        // SAFETY: as `read`.
        unsafe { self.at::<T>(offset).write_volatile(value) }
    }
    /// 64-bit registers are written as two halves, as the specification asks.
    fn write64(&self, offset: u64, value: u64) {
        self.write(offset, value as u32);
        self.write(offset + 4, (value >> 32) as u32);
    }
    fn status(&self, bit: u8) {
        self.write(DEVICE_STATUS, self.read::<u8>(DEVICE_STATUS) | bit);
    }
}

pub(crate) struct Gpu {
    registers: Registers,
    /// Offset in the mapping of the control queue's notification register.
    notify: u64,
    queue: Dma,
    /// The screen's pixels, which the device copies from.
    frame: Option<Dma>,
    pitch: u32,
    /// Free command slots, a bit each.
    free: u16,
    /// Our ends of the two rings' indexes.
    available: u16,
    used: u16,
    /// Given up on: the last picture stays on the monitor.
    broken: bool,
    _device: Device,
}

impl Gpu {
    /// Bring the device up and light the screen. The canvas is the screen's
    /// memory, valid for as long as the `Gpu` is.
    ///
    /// On an error the device is reset, which gives a `virtio-vga` back to the
    /// boot framebuffer.
    pub(crate) fn start(device: Device) -> Result<(Self, Canvas), Error> {
        let info = device.info()?;
        let fits = |offset: u32, len: u64| offset as u64 + len <= info.mmio_len;
        if info.kind != device_kind::VIRTIO_GPU || !fits(info.virtio_common, COMMON_LEN) {
            return Err(Error::NotSupported);
        }
        let mapping = device.map(info.mmio_len, MapFlags::READ.or(MapFlags::WRITE).or(MapFlags::DEVICE))?;
        let registers = Registers { mapping, common: info.virtio_common as u64 };

        registers.write(DEVICE_STATUS, 0u8);
        wait_until(|| registers.read::<u8>(DEVICE_STATUS) == 0)?;
        registers.status(ACKNOWLEDGE);
        registers.status(DRIVER);

        // Version 1 is the only feature 2D needs.
        registers.write(DEVICE_FEATURE_SELECT, 1u32);
        if registers.read::<u32>(DEVICE_FEATURE) & VERSION_1 == 0 {
            return Err(Error::NotSupported);
        }
        for (word, features) in [(0u32, 0u32), (1, VERSION_1)] {
            registers.write(DRIVER_FEATURE_SELECT, word);
            registers.write(DRIVER_FEATURE, features);
        }
        registers.status(FEATURES_OK);
        if registers.read::<u8>(DEVICE_STATUS) & FEATURES_OK == 0 {
            return Err(Error::NotSupported);
        }

        // Queue 0 carries the commands. Queue 1 is the hardware cursor's.
        registers.write(QUEUE_SELECT, 0u16);
        if registers.read::<u16>(QUEUE_SIZE) < QUEUE_LEN {
            return Err(Error::NotSupported);
        }
        let queue = device.dma_alloc(QUEUE_BYTES)?;
        // SAFETY: inside the queue's memory, which the device has not been
        // told about yet.
        unsafe { queue.at::<u16>(AVAIL).write_volatile(AVAIL_NO_INTERRUPT) };
        registers.write(QUEUE_SIZE, QUEUE_LEN);
        registers.write64(QUEUE_DESC, queue.phys() + DESC);
        registers.write64(QUEUE_DRIVER, queue.phys() + AVAIL);
        registers.write64(QUEUE_DEVICE, queue.phys() + USED);
        let notify = info.virtio_notify as u64
            + registers.read::<u16>(QUEUE_NOTIFY_OFF) as u64 * info.virtio_notify_multiplier as u64;
        if notify + 2 > info.mmio_len || !notify.is_multiple_of(2) {
            return Err(Error::NotSupported);
        }
        registers.write(QUEUE_ENABLE, 1u16);
        registers.status(DRIVER_OK);

        let mut gpu = Self {
            registers,
            notify,
            queue,
            frame: None,
            pitch: 0,
            free: u16::MAX,
            available: 0,
            used: 0,
            broken: false,
            _device: device,
        };
        match gpu.light() {
            Ok(canvas) => Ok((gpu, canvas)),
            Err(error) => {
                gpu.registers.write(DEVICE_STATUS, 0u8);
                Err(error)
            }
        }
    }

    /// Set the mode.
    fn light(&mut self) -> Result<Canvas, Error> {
        let slot = self.command(Header::new(GET_DISPLAY_INFO), OK_DISPLAY_INFO)?;
        // SAFETY: the response holds the header, then the first monitor's
        // rectangle and whether it is enabled. The slot is free, but nothing
        // is queued before it has been read.
        let (preferred, enabled) = unsafe {
            let monitor = self.queue.at::<u32>(response(slot) + 24);
            (monitor.cast::<Rect>().read_volatile(), monitor.add(4).read_volatile() != 0)
        };
        let bytes = preferred.w as u64 * preferred.h as u64 * 4;
        let (width, height) =
            if enabled && bytes != 0 && bytes <= MAX_FRAME { (preferred.w, preferred.h) } else { FALLBACK };
        self.pitch = width * 4;
        let length = self.pitch * height;

        let frame = self._device.dma_alloc(length as u64)?;
        self.command(
            CreateResource {
                header: Header::new(RESOURCE_CREATE_2D),
                resource: SCREEN,
                format: FORMAT_BGRX,
                width,
                height,
            },
            OK_NODATA,
        )?;
        self.command(
            AttachBacking {
                header: Header::new(RESOURCE_ATTACH_BACKING),
                resource: SCREEN,
                entries: 1,
                address: frame.phys(),
                length,
                padding: 0,
            },
            OK_NODATA,
        )?;
        let rect = Rect { x: 0, y: 0, w: width, h: height };
        self.command(
            SetScanout { header: Header::new(SET_SCANOUT), rect, scanout: 0, resource: SCREEN },
            OK_NODATA,
        )?;
        // SAFETY: the memory is `length` bytes, mapped, and kept in `self`.
        // The device only reads it.
        let canvas = unsafe { Canvas::from_raw(frame.at::<u8>(0), width, height, self.pitch) };
        self.frame = Some(frame);
        Ok(canvas)
    }

    /// Show a rectangle of the canvas, which must be inside it.
    pub(crate) fn update(&mut self, x: u32, y: u32, w: u32, h: u32) {
        if self.broken {
            return;
        }
        let rect = Rect { x, y, w, h };
        let transfer = Transfer {
            header: Header::new(TRANSFER_TO_HOST_2D),
            rect,
            offset: y as u64 * self.pitch as u64 + x as u64 * 4,
            resource: SCREEN,
            padding: 0,
        };
        let flush = Flush { header: Header::new(RESOURCE_FLUSH), rect, resource: SCREEN, padding: 0 };
        let queued = self.queue(transfer).and_then(|_| self.queue(flush));
        self.ring();
        if let Err(error) = queued {
            println!("display: the GPU stopped answering ({error:?})");
            self.broken = true;
        }
    }

    /// Run one command to completion, and check that its response is `wanted`.
    /// Returns the slot the response is in.
    fn command<T>(&mut self, request: T, wanted: u32) -> Result<u16, Error> {
        let slot = self.queue(request)?;
        self.ring();
        wait_until(|| {
            self.reap();
            self.free & (1 << slot) != 0
        })?;
        // SAFETY: inside the queue's memory; the device is done with the slot.
        let kind = unsafe { self.queue.at::<u32>(response(slot)).read_volatile() };
        if kind == wanted {
            Ok(slot)
        } else {
            println!("display: the GPU refused a command ({kind:#x})");
            Err(Error::NotSupported)
        }
    }

    /// Queue a request, waiting for a free slot if there is none. The device
    /// looks at it after the next [`Gpu::ring`].
    fn queue<T>(&mut self, request: T) -> Result<u16, Error> {
        const { assert!(size_of::<T>() as u64 <= RESPONSE) };
        self.reap();
        if self.free == 0 {
            // What is queued has to be seen before it can finish.
            self.ring();
            wait_until(|| {
                self.reap();
                self.free != 0
            })?;
        }
        let slot = self.free.trailing_zeros() as u16;
        self.free &= !(1 << slot);
        let at = COMMANDS + slot as u64 * SLOT_LEN;
        // SAFETY: all of this is inside the queue's memory. The slot was free,
        // so the device is not using it or its two descriptors, and it does
        // not look at the ring entry until the index moves past it.
        unsafe {
            self.queue.at::<T>(at).write_volatile(request);
            let descriptors = self.queue.at::<Descriptor>(DESC).add(slot as usize * 2);
            descriptors.write_volatile(Descriptor {
                address: self.queue.phys() + at,
                length: size_of::<T>() as u32,
                flags: DESC_NEXT,
                next: slot * 2 + 1,
            });
            descriptors.add(1).write_volatile(Descriptor {
                address: self.queue.phys() + response(slot),
                length: RESPONSE_LEN,
                flags: DESC_WRITE,
                next: 0,
            });
            let ring = self.queue.at::<u16>(AVAIL + 4);
            ring.add((self.available % QUEUE_LEN) as usize).write_volatile(slot * 2);
            fence(Ordering::SeqCst);
            self.available = self.available.wrapping_add(1);
            self.queue.at::<u16>(AVAIL + 2).write_volatile(self.available);
        }
        Ok(slot)
    }

    /// Tell the device there is something in the queue.
    fn ring(&self) {
        // The pixels and the queue must be in memory before the device looks.
        fence(Ordering::SeqCst);
        // SAFETY: `start` checked that the register is inside the mapping.
        unsafe { ((self.registers.mapping.base() + self.notify) as *mut u16).write_volatile(0) };
    }

    /// Take back the slots of the commands the device has finished.
    fn reap(&mut self) {
        // SAFETY: the used ring is inside the queue's memory. Its entries are
        // a descriptor index and a length, valid up to the device's index.
        unsafe {
            while self.used != self.queue.at::<u16>(USED + 2).read_volatile() {
                fence(Ordering::SeqCst);
                let entry = self.queue.at::<u32>(USED + 4).add((self.used % QUEUE_LEN) as usize * 2);
                let slot = entry.read_volatile() / 2;
                if slot < SLOTS as u32 {
                    self.free |= 1 << slot;
                }
                self.used = self.used.wrapping_add(1);
            }
        }
    }
}

/// Offset in the queue's memory of `slot`'s response.
fn response(slot: u16) -> u64 {
    COMMANDS + slot as u64 * SLOT_LEN + RESPONSE
}

/// Poll until `done`, letting other threads run in between.
fn wait_until(mut done: impl FnMut() -> bool) -> Result<(), Error> {
    let start = clock_ns();
    while !done() {
        if clock_ns().wrapping_sub(start) > TIMEOUT_NS {
            return Err(Error::TimedOut);
        }
        yield_now();
    }
    Ok(())
}
