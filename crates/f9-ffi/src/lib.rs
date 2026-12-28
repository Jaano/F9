//! The C ABI that Swift `F9MacShell` links against (`libf9_ffi.a`): entry points, callback
//! bridges and the data types they pass. The runtime itself is `f9-app`.

mod abi;
mod bridges;
pub mod config_bridge;
mod runtime_borrow;
#[cfg(test)]
mod tests;

pub use abi::*;
pub use bridges::*;
pub use f9_app::F9Runtime;
use f9_contracts::TextCell;

/// Coalesced dirty rectangle mirrored to C (`F9DirtyRect`).
pub type F9DirtyRect = f9_app::DirtyRect;

/// Zero-copy read-only view over the active `CellGrid` passed to Swift `ConsoleView`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct F9GridView {
    pub cells: *const TextCell,
    pub len: usize,
    pub cols: u16,
    pub rows: u16,
    pub generation: u64,
    pub dirty_rects: *const F9DirtyRect,
    pub dirty_rect_count: usize,
}
