//! Host OS power monitor using `/usr/bin/pmset` on macOS and
//! `/sys/class/power_supply/` on Linux, cached for 5 seconds.

use std::time::{Duration, Instant};

use tokio::sync::Mutex;
use writer_agent_contract::{AgentFuture, PowerMonitor, PowerSource, RawPowerReading};

const CACHE_TTL: Duration = Duration::from_secs(5);

struct CachedReading {
    reading: RawPowerReading,
    fetched_at: Instant,
}

/// Host OS power monitor using `/usr/bin/pmset` on macOS and
/// `/sys/class/power_supply/` on Linux, cached for 5 seconds.
pub struct OsPowerMonitor {
    cache: Mutex<Option<CachedReading>>,
    ttl: Duration,
}

impl Default for OsPowerMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl OsPowerMonitor {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(None),
            ttl: CACHE_TTL,
        }
    }
}

impl PowerMonitor for OsPowerMonitor {
    fn read(&self) -> AgentFuture<'_, RawPowerReading> {
        Box::pin(async move {
            let mut guard = self.cache.lock().await;
            if let Some(cached) = guard.as_ref()
                && cached.fetched_at.elapsed() < self.ttl
            {
                return cached.reading;
            }
            let reading = read_os_power().await;
            *guard = Some(CachedReading {
                reading,
                fetched_at: Instant::now(),
            });
            reading
        })
    }
}

async fn read_os_power() -> RawPowerReading {
    #[cfg(target_os = "macos")]
    {
        read_macos_pmset().await
    }
    #[cfg(target_os = "linux")]
    {
        tokio::task::spawn_blocking(read_linux_sysfs)
            .await
            .unwrap_or_default()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        RawPowerReading::default()
    }
}

#[cfg(target_os = "macos")]
async fn read_macos_pmset() -> RawPowerReading {
    use tokio::process::Command;

    let batt_out = tokio::time::timeout(
        Duration::from_secs(2),
        Command::new("/usr/bin/pmset").args(["-g", "batt"]).output(),
    )
    .await;
    let (source, battery_percent) = match batt_out {
        Ok(Ok(out)) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            parse_macos_pmset_batt(&text)
        }
        _ => (PowerSource::Ac, None),
    };

    let mode_out = tokio::time::timeout(
        Duration::from_secs(2),
        Command::new("/usr/bin/pmset").arg("-g").output(),
    )
    .await;
    let low_power_mode = match mode_out {
        Ok(Ok(out)) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            parse_macos_pmset_low_power(&text)
        }
        _ => false,
    };

    RawPowerReading {
        source,
        battery_percent,
        low_power_mode,
    }
}

/// Parses output of `/usr/bin/pmset -g batt`.
#[cfg(any(target_os = "macos", test))]
fn parse_macos_pmset_batt(output: &str) -> (PowerSource, Option<u8>) {
    let source = if output.contains("'Battery Power'") {
        PowerSource::Battery
    } else {
        PowerSource::Ac
    };
    let mut percent = None;
    for line in output.lines() {
        if let Some(pos) = line.find('%') {
            let prefix = &line[..pos];
            let digits: String = prefix
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            if let Ok(val) = digits.parse::<u8>()
                && val <= 100
            {
                percent = Some(val);
                break;
            }
        }
    }
    (source, percent)
}

/// Parses output of `/usr/bin/pmset -g` for `lowpowermode 1` or `powermode 1`.
#[cfg(any(target_os = "macos", test))]
fn parse_macos_pmset_low_power(output: &str) -> bool {
    for line in output.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let Some(val) = parts.next() else {
            continue;
        };
        if (key == "lowpowermode" || key == "powermode") && val == "1" {
            return true;
        }
    }
    false
}

#[cfg(target_os = "linux")]
fn read_linux_sysfs() -> RawPowerReading {
    use std::fs;
    use std::path::Path;

    let base = Path::new("/sys/class/power_supply");
    let Ok(entries) = fs::read_dir(base) else {
        return RawPowerReading::default();
    };

    let mut ac_online: Option<bool> = None;
    let mut battery_percent: Option<u8> = None;
    let mut saw_battery = false;

    for entry in entries.flatten() {
        let path = entry.path();
        let kind = fs::read_to_string(path.join("type"))
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if kind == "mains" || kind == "usb" {
            if let Ok(online) = fs::read_to_string(path.join("online")) {
                if online.trim() == "1" {
                    ac_online = Some(true);
                } else if ac_online.is_none() {
                    ac_online = Some(false);
                }
            }
        } else if kind == "battery" {
            saw_battery = true;
            if let Ok(cap) = fs::read_to_string(path.join("capacity"))
                && let Ok(pct) = cap.trim().parse::<u8>()
                && pct <= 100
            {
                battery_percent = Some(pct);
            }
        }
    }

    let low_power_mode = fs::read_to_string("/sys/firmware/acpi/platform_profile")
        .map(|s| s.trim().eq_ignore_ascii_case("low-power"))
        .unwrap_or(false);

    let source = if !saw_battery || ac_online == Some(true) {
        PowerSource::Ac
    } else {
        PowerSource::Battery
    };

    RawPowerReading {
        source,
        battery_percent,
        low_power_mode,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_macos_pmset_ac_and_battery() {
        let ac = "Now drawing from 'AC Power'\n -InternalBattery-0 (id=123)\t100%; charged; 0:00 remaining present: true\n";
        assert_eq!(parse_macos_pmset_batt(ac), (PowerSource::Ac, Some(100)));

        let batt = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=123)\t18%; discharging; 1:12 remaining present: true\n";
        assert_eq!(
            parse_macos_pmset_batt(batt),
            (PowerSource::Battery, Some(18))
        );
    }

    #[test]
    fn parses_macos_pmset_low_power_mode() {
        let normal = "System-wide power settings:\n powermode 0\n lowpowermode 0\n";
        assert!(!parse_macos_pmset_low_power(normal));

        let lpm = "System-wide power settings:\n lowpowermode         1\n";
        assert!(parse_macos_pmset_low_power(lpm));

        let pm = "System-wide power settings:\n powermode            1\n";
        assert!(parse_macos_pmset_low_power(pm));
    }

    #[test]
    fn os_power_monitor_never_overrides_pause_window() {
        let os = OsPowerMonitor::new();
        assert_eq!(os.pause_window_override_ms(), None);
    }
}
