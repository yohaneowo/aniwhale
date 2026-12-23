//! HTTP `Range: bytes=…` for one file (RFC 9110 §14.1.2); only a single range.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    /// no Range header: the whole file, 200
    Full,
    /// inclusive bytes, 206
    Part { start: u64, end: u64 },
    /// 416
    Unsatisfiable,
}

pub fn parse(header: Option<&str>, len: u64) -> Range {
    let Some(h) = header.map(str::trim) else { return Range::Full };
    let Some(spec) = h.strip_prefix("bytes=") else { return Range::Full };
    // several ranges: serve the first one only (mpv never asks for more)
    let spec = spec.split(',').next().unwrap_or("").trim();
    let Some((a, b)) = spec.split_once('-') else { return Range::Unsatisfiable };
    let (a, b) = (a.trim(), b.trim());
    if len == 0 {
        return Range::Unsatisfiable;
    }
    if a.is_empty() {
        // suffix: the last N bytes
        let Ok(n) = b.parse::<u64>() else { return Range::Unsatisfiable };
        if n == 0 {
            return Range::Unsatisfiable;
        }
        return Range::Part { start: len.saturating_sub(n), end: len - 1 };
    }
    let Ok(start) = a.parse::<u64>() else { return Range::Unsatisfiable };
    if start >= len {
        return Range::Unsatisfiable;
    }
    let end = if b.is_empty() {
        len - 1
    } else {
        match b.parse::<u64>() {
            Ok(e) if e >= start => e.min(len - 1),
            _ => return Range::Unsatisfiable,
        }
    };
    Range::Part { start, end }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse(None, 100), Range::Full);
        assert_eq!(parse(Some("bytes=0-"), 100), Range::Part { start: 0, end: 99 });
        assert_eq!(parse(Some("bytes=10-19"), 100), Range::Part { start: 10, end: 19 });
        assert_eq!(parse(Some("bytes=90-500"), 100), Range::Part { start: 90, end: 99 }, "end clipped");
        assert_eq!(parse(Some("bytes=-10"), 100), Range::Part { start: 90, end: 99 });
        assert_eq!(parse(Some("bytes=-500"), 100), Range::Part { start: 0, end: 99 });
        assert_eq!(parse(Some("bytes=100-"), 100), Range::Unsatisfiable);
        assert_eq!(parse(Some("bytes=20-10"), 100), Range::Unsatisfiable);
        assert_eq!(parse(Some("bytes=x-1"), 100), Range::Unsatisfiable);
        assert_eq!(parse(Some("bytes=-0"), 100), Range::Unsatisfiable);
        assert_eq!(parse(Some("bytes=0-0,5-6"), 100), Range::Part { start: 0, end: 0 });
        assert_eq!(parse(Some("items=0-1"), 100), Range::Full, "an unknown unit is ignored");
        assert_eq!(parse(Some("bytes=0-"), 0), Range::Unsatisfiable);
    }
}
