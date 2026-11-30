//! Number formatting (units are not translated: Mbps / ms / MB are the same in ar/tr UIs).

/// Bits per second: `"950 kbps"`, `"12.4 Mbps"`, `"1.20 Gbps"`.
pub fn bps(bits: f64) -> String {
    let b = bits.max(0.0);
    if b >= 1e9 {
        format!("{:.2} Gbps", b / 1e9)
    } else if b >= 1e7 {
        format!("{:.0} Mbps", b / 1e6)
    } else if b >= 1e6 {
        format!("{:.1} Mbps", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.0} kbps", b / 1e3)
    } else {
        format!("{b:.0} bps")
    }
}

/// Megabits per second with one decimal below 100: `"8.4 Mbps"`, `"312 Mbps"`.
pub fn mbps(m: f64) -> String {
    if m >= 100.0 {
        format!("{m:.0} Mbps")
    } else {
        format!("{m:.1} Mbps")
    }
}

/// Link speed in bits per second: `"1 Gbps"`, `"866.7 Mbps"`, `"100 Mbps"`.
pub fn link(bits: u64) -> String {
    if bits == 0 || bits == u64::MAX {
        return String::new();
    }
    let b = bits as f64;
    if b >= 1e9 {
        let g = b / 1e9;
        if (g - g.round()).abs() < 0.01 {
            format!("{:.0} Gbps", g)
        } else {
            format!("{g:.1} Gbps")
        }
    } else {
        let m = b / 1e6;
        if (m - m.round()).abs() < 0.05 {
            format!("{:.0} Mbps", m)
        } else {
            format!("{m:.1} Mbps")
        }
    }
}

/// Bytes: `"512 B"`, `"3.4 KB"`, `"12.0 MB"`, `"1.25 GB"`.
pub fn bytes(n: u64) -> String {
    let f = n as f64;
    if f >= 1e9 {
        format!("{:.2} GB", f / 1e9)
    } else if f >= 1e6 {
        format!("{:.1} MB", f / 1e6)
    } else if f >= 1e3 {
        format!("{:.1} KB", f / 1e3)
    } else {
        format!("{n} B")
    }
}

/// Bytes per second as a rate: `"1.2 MB/s"`.
pub fn rate(bytes_per_sec: f64) -> String {
    format!("{}/s", bytes(bytes_per_sec.max(0.0) as u64))
}

/// Milliseconds: `"23 ms"`, `"0.8 ms"`.
pub fn ms(v: f64) -> String {
    if v < 10.0 {
        format!("{v:.1} ms")
    } else {
        format!("{v:.0} ms")
    }
}

/// Unix seconds → local `"2026-11-27 14:05"`.
pub fn local_time(unix: i64) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    use windows::Win32::System::Time::FileTimeToSystemTime;
    if unix <= 0 {
        return String::new();
    }
    let ft = 116_444_736_000_000_000u64 + unix as u64 * 10_000_000;
    let utc = FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
    let mut local = FILETIME::default();
    let mut st = SYSTEMTIME::default();
    unsafe {
        if FileTimeToLocalFileTime(&utc, &mut local).is_err() || FileTimeToSystemTime(&local, &mut st).is_err() {
            return String::new();
        }
    }
    format!("{:04}-{:02}-{:02} {:02}:{:02}", st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units() {
        assert_eq!(bps(950_000.0), "950 kbps");
        assert_eq!(bps(12_400_000.0), "12 Mbps");
        assert_eq!(bps(2_400_000.0), "2.4 Mbps");
        assert_eq!(bps(1_200_000_000.0), "1.20 Gbps");
        assert_eq!(link(1_000_000_000), "1 Gbps");
        assert_eq!(link(866_700_000), "866.7 Mbps");
        assert_eq!(link(100_000_000), "100 Mbps");
        assert_eq!(link(0), "");
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(12_000_000), "12.0 MB");
        assert_eq!(ms(0.84), "0.8 ms");
        assert_eq!(ms(23.4), "23 ms");
        assert_eq!(mbps(8.44), "8.4 Mbps");
    }
}
