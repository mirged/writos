//! Taking the screen back from the GPU in a panic.
//!
//! The driver is in the display service (`user/display/src/gpu.rs`). While it
//! runs, the monitor shows the driver's memory rather than the loader's
//! framebuffer, so a panic drawn by [`super::fbcon`] would be invisible.
//! Resetting the device puts a `virtio-vga` back in the loader's mode. The
//! kernel uses that one register, and only when it is dying.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::mm::layout::IOREMAP_BASE;
use crate::mm::paging::PageFlags;

/// `fbcon` has the first gigabyte of the I/O window.
const WINDOW: u64 = IOREMAP_BASE + (1 << 30);
/// Offset of `device_status` in the virtio common configuration.
const DEVICE_STATUS: u64 = 20;

/// Kernel virtual address of the device's status register, or 0.
static STATUS: AtomicU64 = AtomicU64::new(0);

/// Map the GPU's common configuration, at physical address `common`.
///
/// # Safety
/// Once, after `mm::init`, with the address of a claimed virtio device's
/// common configuration.
pub unsafe fn remember(common: u64) {
    let register = common + DEVICE_STATUS;
    let offset = register & (crate::arch::PAGE_SIZE as u64 - 1);
    // PCD and PWT: strongly uncacheable, as device registers need.
    let flags = PageFlags::PRESENT
        .or(PageFlags::WRITABLE)
        .or(PageFlags::WRITE_THROUGH)
        .or(PageFlags::NO_CACHE)
        .or(PageFlags::NO_EXECUTE);
    // SAFETY: device memory, at an address nothing else in the window uses.
    if unsafe { crate::mm::kernel_mapper().map(WINDOW, register - offset, flags, true) }.is_ok() {
        STATUS.store(WINDOW + offset, Ordering::Release);
    }
}

/// Reset the GPU, if there is one.
///
/// # Safety
/// Only in a panic: the display service's driver does not survive it.
pub unsafe fn reset() {
    let status = STATUS.load(Ordering::Acquire);
    if status != 0 {
        // SAFETY: `remember` mapped the register. Writing 0 resets the device.
        unsafe { (status as *mut u8).write_volatile(0) };
    }
}
