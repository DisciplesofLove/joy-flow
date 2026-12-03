//! Time: now, ISO dates, the local clock (for schedules) and cron lines.
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Days since 1970-01-01 to (year, month, day).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Parts {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// 0 = Sunday.
    pub weekday: u32,
}

pub fn parts(secs: i64) -> Parts {
    let days = secs.div_euclid(86_400);
    let s = secs.rem_euclid(86_400) as u32;
    let (year, month, day) = civil(days);
    Parts { year, month, day, hour: s / 3600, minute: s / 60 % 60, second: s % 60, weekday: (days + 4).rem_euclid(7) as u32 }
}

/// Seconds the local clock is ahead of UTC: $JOYFLOW_UTC_OFFSET (minutes), else what the
/// system says.
pub fn local_offset(secs: i64) -> i64 {
    if let Some(m) = std::env::var("JOYFLOW_UTC_OFFSET").ok().and_then(|v| v.parse::<i64>().ok()) {
        return m * 60;
    }
    system_offset(secs)
}

#[cfg(unix)]
fn system_offset(secs: i64) -> i64 {
    unsafe {
        let t = secs as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            0
        } else {
            tm.tm_gmtoff as i64
        }
    }
}

/// Windows has no `tm_gmtoff`: the offset is the local wall clock read as if it were UTC,
/// less the real time.
#[cfg(windows)]
fn system_offset(secs: i64) -> i64 {
    unsafe {
        let t = secs as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_s(&mut tm, &t) != 0 {
            return 0;
        }
        let days = days_from_civil(tm.tm_year as i64 + 1900, tm.tm_mon as u32 + 1, tm.tm_mday as u32);
        days * 86_400 + tm.tm_hour as i64 * 3600 + tm.tm_min as i64 * 60 + tm.tm_sec as i64 - secs
    }
}

#[cfg(not(any(unix, windows)))]
fn system_offset(_secs: i64) -> i64 {
    0
}

pub fn local_parts(secs: i64) -> Parts {
    parts(secs + local_offset(secs))
}

pub fn iso(ms: i64) -> String {
    let p = parts(ms.div_euclid(1000));
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", p.year, p.month, p.day, p.hour, p.minute, p.second)
}

/// As `format`, in UTC.
pub fn format_utc(ms: i64, f: &str) -> String {
    format_parts(parts(ms.div_euclid(1000)), f)
}

/// `%Y %m %d %H %M %S %a %b` in local time.
pub fn format(ms: i64, f: &str) -> String {
    format_parts(local_parts(ms.div_euclid(1000)), f)
}

fn format_parts(p: Parts, f: &str) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut out = String::new();
    let mut c = f.chars();
    while let Some(ch) = c.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match c.next() {
            Some('Y') => out += &format!("{:04}", p.year),
            Some('m') => out += &format!("{:02}", p.month),
            Some('d') => out += &format!("{:02}", p.day),
            Some('H') => out += &format!("{:02}", p.hour),
            Some('M') => out += &format!("{:02}", p.minute),
            Some('S') => out += &format!("{:02}", p.second),
            Some('a') => out += DAYS[p.weekday as usize],
            Some('b') => out += MONTHS[p.month as usize - 1],
            Some('A') => out += ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"][p.weekday as usize],
            Some('B') => out += ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"][p.month as usize - 1],
            Some('y') => out += &format!("{:02}", p.year.rem_euclid(100)),
            Some('e') => out += &format!("{:2}", p.day),
            Some('I') => out += &format!("{:02}", if p.hour % 12 == 0 { 12 } else { p.hour % 12 }),
            Some('p') => out += if p.hour < 12 { "AM" } else { "PM" },
            Some('F') => out += &format!("{:04}-{:02}-{:02}", p.year, p.month, p.day),
            Some('T') => out += &format!("{:02}:{:02}:{:02}", p.hour, p.minute, p.second),
            Some('R') => out += &format!("{:02}:{:02}", p.hour, p.minute),
            Some('%') => out.push('%'),
            Some(o) => {
                out.push('%');
                out.push(o)
            }
            None => out.push('%'),
        }
    }
    out
}

/// `2026-01-31`, `2026-01-31T10:00:00Z`, `2026-01-31 10:00`, with `+02:00` style offsets.
pub fn parse_iso(s: &str) -> Option<i64> {
    let s = s.trim();
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let mut secs = days_from_civil(y, m as u32, d as u32) * 86_400;
    if s.len() >= 16 {
        secs += n(11, 13)? * 3600 + n(14, 16)? * 60;
        if s.len() >= 19 && s.as_bytes()[16] == b':' {
            secs += n(17, 19)?;
        }
        let tail = &s[16..];
        if let Some(i) = tail.rfind(|c| c == '+' || c == '-') {
            let z = &tail[i..];
            if z.len() >= 6 {
                let off = z[1..3].parse::<i64>().ok()? * 3600 + z[4..6].parse::<i64>().ok()? * 60;
                secs -= if z.starts_with('-') { -off } else { off };
            }
        }
    }
    Some(secs * 1000)
}

/// One cron field (`*`, `5`, `1-5`, `*/15`, `1,15,30`, `mon-fri`) against a value.
fn field(spec: &str, v: u32, lo: u32, names: &[&str]) -> Result<bool, String> {
    let n = |t: &str| -> Result<u32, String> {
        let t = t.to_lowercase();
        if let Some(i) = names.iter().position(|x| *x == t) {
            return Ok(i as u32 + lo);
        }
        t.parse::<u32>().map_err(|_| format!("'{t}' is not understood in a schedule"))
    };
    let mut hit = false;
    for part in spec.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, s.parse::<u32>().ok().filter(|s| *s > 0).ok_or(format!("'{part}' has a bad step"))?),
            None => (part, 1),
        };
        let (a, b) = if range == "*" {
            (lo, u32::MAX)
        } else if let Some((a, b)) = range.split_once('-') {
            (n(a)?, n(b)?)
        } else {
            let a = n(range)?;
            (a, if part.contains('/') { u32::MAX } else { a })
        };
        if v >= a && v <= b && (v - a) % step == 0 {
            hit = true;
        }
    }
    Ok(hit)
}

/// Whether a five-field cron line (minute hour day month weekday) matches this minute.
pub fn cron_matches(line: &str, p: &Parts) -> Result<bool, String> {
    let f: Vec<&str> = line.split_whitespace().collect();
    if f.len() != 5 {
        return Err("a schedule line needs five parts: minute hour day month weekday".into());
    }
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
    let dow = field(f[4], p.weekday, 0, &DAYS)? || (p.weekday == 0 && field(f[4], 7, 0, &DAYS)?);
    let dom = field(f[2], p.day, 1, &[])?;
    // As in cron: when both day fields are set, either may match.
    let day = if f[2] != "*" && f[4] != "*" { dom || dow } else { dom && dow };
    Ok(field(f[0], p.minute, 0, &[])? && field(f[1], p.hour, 0, &[])? && field(f[3], p.month, 1, &MONTHS)? && day)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dates() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_796_089_593_000), "2026-12-01T01:46:33Z");
        assert_eq!(parse_iso("2026-12-01T01:46:33Z"), Some(1_796_089_593_000));
        assert_eq!(parse_iso("2026-12-01T03:46:33+02:00"), Some(1_796_089_593_000));
        assert_eq!(parse_iso("2026-12-01"), Some(1_796_083_200_000));
        assert_eq!(parts(1_796_089_593).weekday, 2); // a Tuesday
    }
    #[test]
    fn cron() {
        let p = Parts { year: 2026, month: 12, day: 1, hour: 9, minute: 30, second: 0, weekday: 2 };
        assert!(cron_matches("30 9 * * *", &p).unwrap());
        assert!(cron_matches("*/15 9-17 * * mon-fri", &p).unwrap());
        assert!(!cron_matches("*/20 * * * *", &p).unwrap());
        assert!(cron_matches("0,30 * 1 dec *", &p).unwrap());
        assert!(!cron_matches("30 9 * * sat,sun", &p).unwrap());
        assert!(cron_matches("30 9 15 * tue", &p).unwrap());
        assert!(cron_matches("30 9 * * 7", &Parts { weekday: 0, ..p }).unwrap());
        assert!(cron_matches("bad", &p).is_err());
    }
}

/// A time in milliseconds from what people and services write: milliseconds or seconds as a
/// number, `2026-01-31T10:00:00+02:00`, `2026-01-31 10:00:00` and `2026-01-31` (local
/// time when no zone is given), or a mail-style `Tue, 01 Dec 2026 10:00:00 +0000`.
pub fn parse_any(v: &serde_json::Value) -> Option<i64> {
    if let Some(n) = v.as_f64() {
        return Some(if n > 1e11 { n as i64 } else { (n * 1000.0) as i64 });
    }
    let s = v.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(n) = s.parse::<f64>() {
        return Some(if n > 1e11 { n as i64 } else { (n * 1000.0) as i64 });
    }
    let b = s.as_bytes();
    if b.len() >= 10 && b[4] == b'-' && b[7] == b'-' && b[..4].iter().all(u8::is_ascii_digit) {
        let ms = parse_iso(s)?;
        let zoned = s.len() > 10 && (s.ends_with('Z') || s.ends_with('z') || s[10..].contains('+') || s[11..].contains('-'));
        return Some(if zoned { ms } else { ms - local_offset(ms / 1000) * 1000 });
    }
    // Tue, 01 Dec 2026 10:00:00 +0000 (the day name is optional)
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let rest = s.split_once(',').map(|(_, r)| r).unwrap_or(s);
    let w: Vec<&str> = rest.split_whitespace().collect();
    if w.len() >= 4 {
        let d = w[0].parse::<u32>().ok()?;
        let m = MONTHS.iter().position(|x| w[1].to_lowercase().starts_with(x))? as u32 + 1;
        let y = w[2].parse::<i64>().ok()?;
        let mut t = w[3].split(':').map(|x| x.parse::<i64>().ok());
        let mut secs = days_from_civil(y, m, d) * 86_400 + t.next()?? * 3600 + t.next()?? * 60 + t.next().flatten().unwrap_or(0);
        match w.get(4) {
            Some(z) if z.len() == 5 && (z.starts_with('+') || z.starts_with('-')) => {
                let off = z[1..3].parse::<i64>().ok()? * 3600 + z[3..5].parse::<i64>().ok()? * 60;
                secs -= if z.starts_with('-') { -off } else { off };
            }
            Some(z) if z.eq_ignore_ascii_case("gmt") || z.eq_ignore_ascii_case("utc") || z.eq_ignore_ascii_case("z") => {}
            _ => secs -= local_offset(secs),
        }
        return Some(secs * 1000);
    }
    None
}

/// A time with its zone, like `2026-01-31T12:00:00+02:00` (local time).
pub fn iso_local(ms: i64) -> String {
    let off = local_offset(ms.div_euclid(1000));
    let p = parts(ms.div_euclid(1000) + off);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}{:02}:{:02}", p.year, p.month, p.day, p.hour, p.minute, p.second, if off < 0 { '-' } else { '+' }, off.abs() / 3600, off.abs() % 3600 / 60)
}
