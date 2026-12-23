//! The kernel's minimal in-kernel device support.
//!
//! WritOS keeps two output drivers in the kernel -- the debug UART, and the
//! boot framebuffer as a log console for machines without one -- because the
//! panic path must not depend on userspace being alive. For the same reason it
//! can reset a GPU, and nothing more ([`gpu`]). Everything else
//! (block, network, input, GPU, timers beyond the scheduler tick) is a
//! userspace service holding an `Irq` and `Device` capability.

pub mod fbcon;
pub mod gpu;
pub mod serial;
