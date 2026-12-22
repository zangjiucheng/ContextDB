//! `ctxd`'s log lines (`<data>/ctxd.log`): each starts with a UTC RFC 3339
//! time. A request line names the method, its outcome, its duration and the
//! epoch; never a payload, key, body or query.
use std::{
    fmt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// A request at least this slow is logged: half the hooks' default
/// `timeout_ms` (500 ms), the budget one hook run shares across its calls.
pub const SLOW_REQUEST: Duration = Duration::from_millis(250);

/// [`SLOW_REQUEST`], or in a debug build `CTXD_SLOW_MS` (tests).
pub fn slow_request() -> Duration {
    #[cfg(debug_assertions)]
    {
        static SLOW: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
        *SLOW.get_or_init(|| {
            std::env::var("CTXD_SLOW_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .map_or(SLOW_REQUEST, Duration::from_millis)
        })
    }
    #[cfg(not(debug_assertions))]
    SLOW_REQUEST
}

/// A UTC time as RFC 3339 with milliseconds: `2026-12-22T14:03:07.123Z`.
pub struct Stamp(pub SystemTime);
impl fmt::Display for Stamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let t = self.0.duration_since(UNIX_EPOCH).unwrap_or_default();
        let (secs, ms) = (t.as_secs(), t.subsec_millis());
        // Days to a civil date (H. Hinnant, `civil_from_days`), from 1970.
        let z = secs / 86_400 + 719_468;
        let (era, doe) = (z / 146_097, z % 146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = era * 400 + yoe + u64::from(month <= 2);
        let s = secs % 86_400;
        write!(
            f,
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{ms:03}Z",
            s / 3600,
            s / 60 % 60,
            s % 60
        )
    }
}

/// Writes one line to stderr, after the current time. A failed write (a full
/// disk under `ctxd.log`) is dropped, where `eprintln!` would panic.
#[macro_export]
macro_rules! ctxd_log {
    ($($t:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(
            std::io::stderr(),
            "{} {}",
            $crate::log::Stamp(std::time::SystemTime::now()),
            format_args!($($t)*)
        );
    }};
}

/// One served request.
pub struct Request<'a> {
    pub method: &'static str,
    /// `ok`, or the error code.
    pub outcome: &'a str,
    pub elapsed: Duration,
    pub epoch: u64,
}
impl Request<'_> {
    /// Whether it gets a line: a `Busy` or `Timeout` reply, or one after at
    /// least `slow`. A long-poll waits on purpose, so only its rejections do.
    pub fn due(&self, long_poll: bool, slow: Duration) -> bool {
        matches!(self.outcome, "Busy" | "Timeout") || (!long_poll && self.elapsed >= slow)
    }
}
impl fmt::Display for Request<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ctxd: request {} outcome={} ms={} epoch={}",
            self.method,
            self.outcome,
            self.elapsed.as_millis(),
            self.epoch
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> Stamp {
        Stamp(UNIX_EPOCH + Duration::from_millis(ms))
    }

    #[test]
    fn stamp_is_utc_rfc3339_with_millis() {
        assert_eq!(at(0).to_string(), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            at(1_709_251_199_999).to_string(),
            "2024-02-29T23:59:59.999Z"
        );
        assert_eq!(at(951_868_800_000).to_string(), "2000-03-01T00:00:00.000Z");
        assert_eq!(
            at(1_798_207_387_123).to_string(),
            "2026-12-25T14:03:07.123Z"
        );
    }

    #[test]
    fn request_line_names_method_outcome_ms_epoch() {
        let r = Request {
            method: "Record",
            outcome: "Busy",
            elapsed: Duration::from_micros(3_900),
            epoch: 41,
        };
        assert_eq!(
            format!("{} {r}", at(1_798_207_387_123)),
            "2026-12-25T14:03:07.123Z ctxd: request Record outcome=Busy ms=3 epoch=41"
        );
    }

    #[test]
    fn only_rejections_timeouts_and_slow_requests_are_due() {
        let slow = SLOW_REQUEST;
        let r = |outcome, ms| Request {
            method: "Check",
            outcome,
            elapsed: Duration::from_millis(ms),
            epoch: 1,
        };
        assert!(!r("ok", 249).due(false, slow));
        assert!(!r("NotFound", 10).due(false, slow));
        assert!(r("ok", 250).due(false, slow));
        assert!(r("Busy", 0).due(false, slow));
        assert!(r("Timeout", 30_000).due(true, slow));
        assert!(!r("ok", 30_000).due(true, slow), "a long-poll's wait");
    }
}
