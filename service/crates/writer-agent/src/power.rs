//! OS power and battery state reporting for ADR 0011 and ADR 0013 without
//! `unsafe` code.
//!
//! Reads `/usr/bin/pmset` on macOS via `tokio::process::Command` and
//! `/sys/class/power_supply/` on Linux via `spawn_blocking`, behind a 5-second
//! cache. Tests and scripted mode use [`FixedPowerMonitor`].

use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

use crate::AgentFuture;

/// Short typing-pause window on AC power (ADR 0011 / ADR 0013: 2.6 s).
pub const AC_PAUSE_WINDOW_MS: u32 = 2_600;
/// Short typing-pause window on battery power above 20% (ADR 0011 / ADR 0013: 12 s).
pub const BATTERY_PAUSE_WINDOW_MS: u32 = 12_000;
/// Battery percentage threshold at or below which background review auto-pauses.
pub const LOW_BATTERY_PERCENT: u8 = 20;
/// Rolling duty-cycle window on battery (10 minutes).
pub const BATTERY_DUTY_WINDOW: Duration = Duration::from_secs(600);
/// Maximum active background GPU time within [`BATTERY_DUTY_WINDOW`] (10% = 60 s).
pub const BATTERY_DUTY_BUDGET: Duration = Duration::from_secs(60);

const CACHE_TTL: Duration = Duration::from_secs(5);

/// Host power source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerSource {
    Ac,
    Battery,
}

/// Active background-review power policy derived from OS power state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerPolicy {
    Ac,
    Battery,
    LowBatteryAutoPaused,
}

/// Raw OS power telemetry before applying session `resume_anyway` or duty cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawPowerReading {
    pub source: PowerSource,
    pub battery_percent: Option<u8>,
    pub low_power_mode: bool,
}

impl Default for RawPowerReading {
    fn default() -> Self {
        Self {
            source: PowerSource::Ac,
            battery_percent: None,
            low_power_mode: false,
        }
    }
}

impl RawPowerReading {
    /// Parses `WRITER_SCRIPTED_POWER` overrides:
    /// `ac`, `battery`, `battery:<0-100>`, `low-battery`, `low-power`.
    pub fn parse_override(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim().to_ascii_lowercase();
        if trimmed.is_empty() || trimmed == "ac" {
            return Ok(Self::default());
        }
        if trimmed == "battery" {
            return Ok(Self {
                source: PowerSource::Battery,
                battery_percent: Some(75),
                low_power_mode: false,
            });
        }
        if trimmed == "low-battery" {
            return Ok(Self {
                source: PowerSource::Battery,
                battery_percent: Some(15),
                low_power_mode: false,
            });
        }
        if trimmed == "low-power" {
            return Ok(Self {
                source: PowerSource::Battery,
                battery_percent: Some(60),
                low_power_mode: true,
            });
        }
        if let Some(pct_str) = trimmed.strip_prefix("battery:")
            && let Ok(pct) = pct_str.parse::<u8>()
            && pct <= 100
        {
            return Ok(Self {
                source: PowerSource::Battery,
                battery_percent: Some(pct),
                low_power_mode: false,
            });
        }
        Err(
            "WRITER_SCRIPTED_POWER must be 'ac', 'battery', 'battery:<0-100>', 'low-battery', or 'low-power'"
                .to_owned(),
        )
    }

    pub fn is_low_battery_or_low_power(self) -> bool {
        self.low_power_mode
            || (self.source == PowerSource::Battery
                && self
                    .battery_percent
                    .is_some_and(|pct| pct <= LOW_BATTERY_PERCENT))
    }

    /// Evaluates ADR 0011's power policy given `paused`, `resume_anyway`, and
    /// whether the 10% battery duty-cycle budget is currently exhausted.
    pub fn evaluate_policy(
        self,
        global_paused: bool,
        resume_anyway: bool,
        duty_cycle_limited: bool,
    ) -> PowerPolicyStatus {
        let low = self.is_low_battery_or_low_power();
        let policy = if low {
            PowerPolicy::LowBatteryAutoPaused
        } else if self.source == PowerSource::Battery {
            PowerPolicy::Battery
        } else {
            PowerPolicy::Ac
        };
        let pause_window_ms = match self.source {
            PowerSource::Ac if !low => AC_PAUSE_WINDOW_MS,
            _ => BATTERY_PAUSE_WINDOW_MS,
        };
        let chapter_settled_deferred = self.source == PowerSource::Battery || low;
        let auto_paused = low && !resume_anyway;
        let background_allowed = !global_paused && !auto_paused;

        PowerPolicyStatus {
            source: self.source,
            battery_percent: self.battery_percent,
            low_power_mode: self.low_power_mode,
            policy,
            pause_window_ms,
            background_allowed,
            chapter_settled_deferred,
            duty_cycle_limited: self.source == PowerSource::Battery && duty_cycle_limited,
        }
    }
}

/// Power policy state exposed by `GET /api/v1/pair-writer` (ADR 0011 / ADR 0013).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerPolicyStatus {
    pub source: PowerSource,
    pub battery_percent: Option<u8>,
    pub low_power_mode: bool,
    pub policy: PowerPolicy,
    pub pause_window_ms: u32,
    pub background_allowed: bool,
    pub chapter_settled_deferred: bool,
    pub duty_cycle_limited: bool,
}

/// Reads host OS power state for [`crate::AgentCoordinator`].
pub trait PowerMonitor: Send + Sync {
    fn read(&self) -> AgentFuture<'_, RawPowerReading>;

    /// Optional scripted-only pause-window override in milliseconds.
    /// Production OS monitors always return `None`, preserving ADR 0011's
    /// 2,600 ms AC and 12,000 ms battery pause windows.
    fn pause_window_override_ms(&self) -> Option<u32> {
        None
    }
}

/// Deterministic in-memory power monitor for scripted mode and tests.
#[derive(Debug, Clone)]
pub struct FixedPowerMonitor {
    reading: Arc<RwLock<RawPowerReading>>,
    pause_window_override_ms: Option<u32>,
}

impl FixedPowerMonitor {
    pub fn new(reading: RawPowerReading) -> Self {
        Self {
            reading: Arc::new(RwLock::new(reading)),
            pause_window_override_ms: None,
        }
    }

    pub fn ac() -> Self {
        Self::new(RawPowerReading::default())
    }

    /// Configures a scripted-only pause-window override in milliseconds.
    pub fn with_pause_window_override_ms(mut self, pause_window_ms: Option<u32>) -> Self {
        self.pause_window_override_ms = pause_window_ms;
        self
    }

    pub fn set(&self, reading: RawPowerReading) {
        let mut guard = self
            .reading
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = reading;
    }
}

impl PowerMonitor for FixedPowerMonitor {
    fn read(&self) -> AgentFuture<'_, RawPowerReading> {
        let reading = *self
            .reading
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Box::pin(async move { reading })
    }

    fn pause_window_override_ms(&self) -> Option<u32> {
        self.pause_window_override_ms
    }
}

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
pub(crate) fn parse_macos_pmset_batt(output: &str) -> (PowerSource, Option<u8>) {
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
pub(crate) fn parse_macos_pmset_low_power(output: &str) -> bool {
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
    fn evaluates_adr_0011_battery_policies() {
        let ac = RawPowerReading {
            source: PowerSource::Ac,
            battery_percent: Some(100),
            low_power_mode: false,
        };
        let s = ac.evaluate_policy(false, false, false);
        assert_eq!(s.policy, PowerPolicy::Ac);
        assert_eq!(s.pause_window_ms, AC_PAUSE_WINDOW_MS);
        assert!(s.background_allowed);
        assert!(!s.chapter_settled_deferred);

        let batt = RawPowerReading {
            source: PowerSource::Battery,
            battery_percent: Some(55),
            low_power_mode: false,
        };
        let s = batt.evaluate_policy(false, false, false);
        assert_eq!(s.policy, PowerPolicy::Battery);
        assert_eq!(s.pause_window_ms, BATTERY_PAUSE_WINDOW_MS);
        assert!(s.background_allowed);
        assert!(s.chapter_settled_deferred);

        let low = RawPowerReading {
            source: PowerSource::Battery,
            battery_percent: Some(20),
            low_power_mode: false,
        };
        let paused = low.evaluate_policy(false, false, false);
        assert_eq!(paused.policy, PowerPolicy::LowBatteryAutoPaused);
        assert!(!paused.background_allowed);

        let resumed = low.evaluate_policy(false, true, false);
        assert_eq!(resumed.policy, PowerPolicy::LowBatteryAutoPaused);
        assert!(resumed.background_allowed);

        // Global pause always blocks background work even when resume_anyway is set.
        let global = low.evaluate_policy(true, true, false);
        assert!(!global.background_allowed);
    }

    #[test]
    fn parses_scripted_power_overrides() {
        assert_eq!(
            RawPowerReading::parse_override("ac").unwrap().source,
            PowerSource::Ac
        );
        assert_eq!(
            RawPowerReading::parse_override("battery:15").unwrap(),
            RawPowerReading {
                source: PowerSource::Battery,
                battery_percent: Some(15),
                low_power_mode: false,
            }
        );
        assert!(
            RawPowerReading::parse_override("low-power")
                .unwrap()
                .low_power_mode
        );
        assert!(RawPowerReading::parse_override("battery:101").is_err());
        assert!(RawPowerReading::parse_override("bogus").is_err());
    }

    #[test]
    fn pause_window_override_applies_only_to_fixed_monitor() {
        let default_fixed = FixedPowerMonitor::ac();
        assert_eq!(default_fixed.pause_window_override_ms(), None);

        let fast_fixed = FixedPowerMonitor::ac().with_pause_window_override_ms(Some(350));
        assert_eq!(fast_fixed.pause_window_override_ms(), Some(350));

        let os = OsPowerMonitor::new();
        assert_eq!(os.pause_window_override_ms(), None);
    }
}
