//! Compact formatting for process and tempo facts in Studio.

/// Render a byte count the way a status bar wants it: three significant
/// figures and a unit, never a twelve-digit number.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [(&str, u64); 4] = [
        ("GB", 1024 * 1024 * 1024),
        ("MB", 1024 * 1024),
        ("kB", 1024),
        ("B", 1),
    ];
    for (unit, scale) in UNITS {
        if bytes >= scale {
            let value = bytes as f64 / scale as f64;
            return if value >= 100.0 || scale == 1 {
                format!("{value:.0}{unit}")
            } else if value >= 10.0 {
                format!("{value:.1}{unit}")
            } else {
                format!("{value:.2}{unit}")
            };
        }
    }
    "0B".to_owned()
}

/// Render a CPU share the way a status bar wants it: whole percents once
/// they are one, a single decimal while the process is under one - a
/// quiescent studio sits near 0.1%, and "0%" for that reads as dead -
/// and plain zero only when there is genuinely nothing to show.
pub fn format_cpu_percent(value: f32) -> String {
    if value < 0.1 {
        "0%".to_owned()
    } else if value < 1.0 {
        format!("{value:.1}%")
    } else {
        format!("{value:.0}%")
    }
}

/// Beats per minute for a cycles-per-second tempo.
///
/// The clock is cycles, not beats. The shared convention is four beats to a
/// cycle, matching `setcpm(bpm/4)`.
pub fn beats_per_minute(cps: f64) -> f64 {
    cps * 60.0 * 4.0
}
