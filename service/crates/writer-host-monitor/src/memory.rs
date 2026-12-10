//! Host OS physical memory monitor using `/usr/sbin/sysctl -n hw.memsize` on
//! macOS or `/proc/meminfo` on Linux with zero `unsafe` code, cached once.

use std::sync::OnceLock;

use writer_agent_contract::{AgentFuture, HostMemoryMonitor};

/// Reads host physical memory via `/usr/sbin/sysctl -n hw.memsize` on macOS or
/// `/proc/meminfo` on Linux with zero `unsafe` code, caching the result once.
#[derive(Debug, Default)]
pub struct OsMemoryMonitor {
    cached: OnceLock<Option<u32>>,
}

impl OsMemoryMonitor {
    pub fn new() -> Self {
        Self::default()
    }
}

impl HostMemoryMonitor for OsMemoryMonitor {
    fn total_memory_gb(&self) -> AgentFuture<'_, Option<u32>> {
        Box::pin(async move {
            if let Some(value) = self.cached.get() {
                return *value;
            }
            let detected = detect_os_memory_gb().await;
            let _ = self.cached.set(detected);
            detected
        })
    }
}

#[cfg(target_os = "macos")]
async fn detect_os_memory_gb() -> Option<u32> {
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "hw.memsize"])
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    parse_bytes_to_gb(&text)
}

#[cfg(target_os = "linux")]
async fn detect_os_memory_gb() -> Option<u32> {
    tokio::task::spawn_blocking(|| {
        let content = std::fs::read_to_string("/proc/meminfo").ok()?;
        parse_proc_meminfo_gb(&content)
    })
    .await
    .ok()
    .flatten()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
async fn detect_os_memory_gb() -> Option<u32> {
    None
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_bytes_to_gb(raw: &str) -> Option<u32> {
    let bytes: u64 = raw.trim().parse().ok()?;
    if bytes == 0 {
        return None;
    }
    let gib = (bytes.saturating_add(536_870_912)) / 1_073_741_824;
    u32::try_from(gib.max(1)).ok()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_proc_meminfo_gb(content: &str) -> Option<u32> {
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            if kb == 0 {
                return None;
            }
            let gib = (kb.saturating_add(524_288)) / 1_048_576;
            return u32::try_from(gib.max(1)).ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_parsers_handle_macos_and_linux_outputs() {
        assert_eq!(parse_bytes_to_gb("137438953472\n"), Some(128));
        assert_eq!(parse_bytes_to_gb("17179869184"), Some(16));
        assert_eq!(parse_bytes_to_gb("0"), None);
        assert_eq!(parse_bytes_to_gb("invalid"), None);

        let meminfo = "MemTotal:       32891008 kB\nMemFree:        123456 kB\n";
        assert_eq!(parse_proc_meminfo_gb(meminfo), Some(31));
        assert_eq!(parse_proc_meminfo_gb("MemTotal: 16777216 kB\n"), Some(16));
        assert_eq!(parse_proc_meminfo_gb("MemFree: 100 kB\n"), None);
    }
}
