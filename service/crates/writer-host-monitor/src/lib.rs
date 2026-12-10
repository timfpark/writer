//! OS power/battery and host memory monitors without `unsafe` code (ADR 0010,
//! ADR 0011, and ADR 0013).
//!
//! Reads `/usr/bin/pmset` and `/usr/sbin/sysctl` on macOS via
//! `tokio::process::Command`, and `/sys/class/power_supply/` and
//! `/proc/meminfo` on Linux via `spawn_blocking`.

mod memory;
mod power;

pub use memory::OsMemoryMonitor;
pub use power::OsPowerMonitor;
