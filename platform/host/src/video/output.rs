//! Connector identity and active output timing are separate properties.

use glium::winit::{monitor::MonitorHandle, window::Window};

#[cfg(target_os = "linux")]
mod linux;

/// Scan structure of the active signal. Unknown is not a connector heuristic.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ScanMode {
    /// The window system does not expose the active scan structure.
    #[default]
    Unknown,
    /// Each refresh scans a complete raster.
    Progressive,
    /// Successive fields scan opposite row parities.
    Interlaced,
}

/// Active signal metadata for the monitor containing the window.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OutputInfo {
    /// Display-server output name, for diagnostics only.
    pub name: Option<String>,
    /// Connector classification and its source, independent of scan mode.
    pub composite: Option<(bool, &'static str)>,
    /// Active signal raster before any desktop transform.
    pub raster: Option<(u32, u32)>,
    /// Scan structure from the active mode flags.
    pub scan: ScanMode,
    /// Complete raster periods per second, as an exact ratio.
    pub frame_rate: Option<(u64, u64)>,
    /// Field periods per second. None for a progressive or unknown mode.
    pub field_rate: Option<(u64, u64)>,
    /// The window maps directly to the full untransformed raster.
    pub native_fullscreen: bool,
}

/// Reads the current output. Unsupported window systems report unknown timing.
#[must_use]
pub fn current(window: &Window) -> OutputInfo {
    #[cfg(target_os = "linux")]
    if let Some(info) = linux::current(window) {
        return info;
    }
    let name = window.current_monitor().and_then(|monitor| monitor.name());
    let composite = std::env::var("DVDP4_COMPOSITE_OUTPUT")
        .ok()
        .filter(|selected| name.as_deref() == Some(selected.as_str()))
        .map(|_| (true, "override"));
    OutputInfo {
        name,
        composite,
        ..OutputInfo::default()
    }
}

#[cfg(any(target_os = "linux", test))]
type ModeRates = ((u64, u64), Option<(u64, u64)>);

#[cfg(any(target_os = "linux", test))]
fn rates(
    clock: u32,
    horizontal: u16,
    vertical: u16,
    interlaced: bool,
    double_scan: bool,
) -> Option<ModeRates> {
    if clock == 0 || horizontal == 0 || vertical == 0 {
        return None;
    }
    let numerator = u64::from(clock);
    let denominator = u64::from(horizontal) * u64::from(vertical) * if double_scan { 2 } else { 1 };
    let reduce = |n, d| {
        let (mut a, mut b) = (n, d);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        (n / a, d / a)
    };
    Some((
        reduce(numerator, denominator),
        interlaced.then(|| reduce(numerator * 2, denominator)),
    ))
}

pub(super) fn composite_monitor(window: &Window) -> Option<(MonitorHandle, &'static str)> {
    let monitors: Vec<_> = window.available_monitors().collect();
    if let Ok(name) = std::env::var("DVDP4_COMPOSITE_OUTPUT") {
        let selected = monitors
            .into_iter()
            .find(|monitor| monitor.name().as_deref() == Some(&name));
        if selected.is_none() {
            crate::diagnostic_log!(
                "video composite override {name:?} does not name an active monitor"
            );
        }
        return selected.map(|monitor| (monitor, "override"));
    }
    #[cfg(target_os = "linux")]
    {
        linux::composite_monitor(window, monitors)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

// A known connector type takes precedence over its display-server name.
#[cfg(any(target_os = "linux", test))]
fn classify(metadata: Option<(bool, &'static str)>, name: Option<&str>) -> Option<&'static str> {
    match metadata {
        Some((true, source)) => Some(source),
        Some((false, _)) => None,
        None => name
            .filter(|name| name.starts_with("Composite-"))
            .map(|_| "name-fallback"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connector_metadata_wins_over_names() {
        assert_eq!(classify(Some((true, "drm")), Some("TV-1")), Some("drm"));
        assert_eq!(classify(Some((false, "randr")), Some("Composite-1")), None);
        assert_eq!(classify(Some((true, "randr")), None), Some("randr"));
        assert_eq!(classify(None, Some("Composite-1")), Some("name-fallback"));
        assert_eq!(classify(None, Some("HDMI-1")), None);
        assert_eq!(classify(None, None), None);
    }

    #[test]
    fn active_mode_rates_distinguish_frames_from_fields() {
        assert_eq!(
            rates(13_500_000, 858, 525, true, false),
            Some(((30_000, 1001), Some((60_000, 1001))))
        );
        assert_eq!(
            rates(74_250_000, 2200, 1125, false, false),
            Some(((30, 1), None))
        );
        assert_eq!(
            rates(13_500_000, 864, 625, true, false),
            Some(((25, 1), Some((50, 1))))
        );
        assert_eq!(rates(0, 858, 525, true, false), None);
    }
}
