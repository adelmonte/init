// SPDX-License-Identifier: GPL-3.0-or-later
//! Human-friendly formatting of durations and sizes, plus terminal colors.

/// "3d 4h", "21h 3m", "4m 12s", "38s", "0.4s".
pub fn duration(secs: f64) -> String {
    if secs < 10.0 {
        let s = format!("{secs:.1}s");
        return s.replace(".0s", "s");
    }
    let s = secs as u64;
    let (d, h, m, sec) = (s / 86400, (s / 3600) % 24, (s / 60) % 60, s % 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {sec}s")
    } else {
        format!("{sec}s")
    }
}

/// "512B", "4.0K", "5.7M", "1.2G".
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["K", "M", "G", "T"];
    if n < 1024 {
        return format!("{n}B");
    }
    let mut v = n as f64 / 1024.0;
    for unit in UNITS {
        if v < 1024.0 {
            return format!("{v:.1}{unit}");
        }
        v /= 1024.0;
    }
    format!("{v:.1}P")
}

#[derive(Clone, Copy)]
pub enum Color {
    Red,
    Green,
    Yellow,
    Blue,
    Cyan,
    Dim,
    Bold,
}

/// Paints text with ANSI colors when enabled.
#[derive(Clone, Copy)]
pub struct Paint {
    pub enabled: bool,
}

impl Paint {
    /// Colors on when `fd` is a terminal and NO_COLOR is not set.
    pub fn for_fd(fd: i32) -> Paint {
        Paint {
            enabled: crate::sys::is_tty(fd) && std::env::var_os("NO_COLOR").is_none(),
        }
    }

    pub fn paint(&self, color: Color, text: &str) -> String {
        if !self.enabled {
            return text.to_string();
        }
        let code = match color {
            Color::Red => "31",
            Color::Green => "32",
            Color::Yellow => "33",
            Color::Blue => "34",
            Color::Cyan => "36",
            Color::Dim => "2",
            Color::Bold => "1",
        };
        format!("\x1b[{code}m{text}\x1b[0m")
    }

    /// Color for a service state word.
    pub fn state(&self, state: &str) -> String {
        let color = match state {
            "running" | "done" => Color::Green,
            "listening" => Color::Cyan,
            "failed" => Color::Red,
            "starting" | "stopping" | "waiting" | "restarting" => Color::Yellow,
            _ => Color::Dim,
        };
        self.paint(color, state)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn durations() {
        assert_eq!(super::duration(0.42), "0.4s");
        assert_eq!(super::duration(3.0), "3s");
        assert_eq!(super::duration(38.0), "38s");
        assert_eq!(super::duration(252.0), "4m 12s");
        assert_eq!(super::duration(75780.0), "21h 3m");
        assert_eq!(super::duration(273600.0), "3d 4h");
    }

    #[test]
    fn sizes() {
        assert_eq!(super::bytes(512), "512B");
        assert_eq!(super::bytes(5_976_883), "5.7M");
    }
}
