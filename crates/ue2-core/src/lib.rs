//! U64-II / C64 Ultimate machine core. See docs/ARCHITECTURE.md.

pub mod absent;
pub mod bus;
pub mod c64host;
pub mod coreprof;
pub mod devices;
pub mod fpgacore;
pub mod fwlayout;
pub mod host;
pub mod io;
pub mod irq;
pub mod loader;
pub mod machine;
pub mod render;
pub mod settings;
pub mod symbols;
pub mod time;
pub mod txu;

pub use machine::{Machine, MachineConfig, RunExit, TrxIo};
