//! v3.1.2 — recurrence timing for durable Schedule tasks.
//!
//! Implements the seven timing kinds the specification names: after, at, every,
//! daily, weekly, cron (Vixie five-field) and a bounded RFC 5545 RRULE subset.
//! Pure, deterministic functions over epoch milliseconds: the scheduler passes
//! an explicit clock, so tests can verify catch-up and restart behaviour
//! without sleeping.

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike, Utc};
use serde::{Deserialize, Serialize};

/// Minimum interval for an \`every\` task (seconds), matching the reference.
pub const MIN_EVERY_SECONDS: u64 = 60;
/// A guard against unbounded recurrence searches.
const MAX_RRULE_CANDIDATES: usize = 500_000;
const MAX_CRON_DAYS: i64 = 366 * 400;

/// A parsed zone: a fixed UTC offset in seconds and a stable label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zone {
    pub offset_secs: i32,
    pub label: String,
}

fn local_offset_now() -> i32 {
    use chrono::Offset;
    chrono::Local::now().offset().fix().local_minus_utc()
}

/// Resolve an explicit time-zone selector to a fixed offset.
///
/// Accepted: \`UTC\`/\`Z\`/\`Etc/UTC\`, \`local\`, a numeric offset (\`+08:00\`,
/// \`-05:00\`, \`UTC+8\`), and a built-in table of common IANA zone names at their
/// standard offsets. Unknown names are refused (never silently treated as UTC).
pub fn resolve_zone(tz: &str) -> Result<Zone, String> {
    let t = tz.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("UTC") || t.eq_ignore_ascii_case("Etc/UTC") || t == "Z" {
        return Ok(Zone { offset_secs: 0, label: "UTC".into() });
    }
    if t.eq_ignore_ascii_case("local") {
        return Ok(Zone { offset_secs: local_offset_now(), label: "local".into() });
    }
    if let Some(rest) = t.strip_prefix("UTC").or_else(|| t.strip_prefix("GMT")) {
        if let Some(off) = parse_numeric_offset(rest) {
            return Ok(Zone { offset_secs: off, label: t.to_string() });
        }
    }
    if let Some(off) = parse_numeric_offset(t) {
        return Ok(Zone { offset_secs: off, label: t.to_string() });
    }
    let known: &[(&str, i32)] = &[
        ("Asia/Shanghai", 8 * 3600),
        ("Asia/Chongqing", 8 * 3600),
        ("Asia/Hong_Kong", 8 * 3600),
        ("Asia/Singapore", 8 * 3600),
        ("Asia/Taipei", 8 * 3600),
        ("Asia/Tokyo", 9 * 3600),
        ("Asia/Seoul", 9 * 3600),
        ("Asia/Kolkata", 5 * 3600 + 1800),
        ("Asia/Dubai", 4 * 3600),
        ("Europe/London", 0),
        ("Europe/Paris", 3600),
        ("Europe/Berlin", 3600),
        ("Europe/Moscow", 3 * 3600),
        ("America/New_York", -5 * 3600),
        ("America/Chicago", -6 * 3600),
        ("America/Denver", -7 * 3600),
        ("America/Los_Angeles", -8 * 3600),
        ("America/Sao_Paulo", -3 * 3600),
        ("Australia/Sydney", 10 * 3600),
        ("Pacific/Auckland", 12 * 3600),
    ];
    if let Some((_, off)) = known.iter().find(|(n, _)| n.eq_ignore_ascii_case(t)) {
        return Ok(Zone { offset_secs: *off, label: t.to_string() });
    }
    Err(format!(
        "invalid_time_zone: unknown time zone {tz:?} (use UTC, local, ±HH:MM, or a supported IANA name)"
    ))
}

fn parse_numeric_offset(raw: &str) -> Option<i32> {
    let s = raw.trim();
    let sign = if let Some(rest) = s.strip_prefix('+') {
        (1, rest)
    } else if let Some(rest) = s.strip_prefix('-') {
        (-1, rest)
    } else if s.eq_ignore_ascii_case("Z") {
        return Some(0);
    } else {
        return None;
    };
    let (h, m) = if let Some((h, m)) = sign.1.split_once(':') {
        (h.parse::<i32>().ok()?, m.parse::<i32>().ok()?)
    } else if let Some((h, m)) = sign.1.split_once(|c| c == '\u{FF1A}') {
        (h.parse::<i32>().ok()?, m.parse::<i32>().ok()?)
    } else {
        let n = sign.1.parse::<i32>().ok()?;
        if s.contains(':') {
            return None;
        }
        // "UTC+8" means +8 hours; "UTC+530" is not accepted.
        if n > 14 {
            return None;
        }
        (n, 0)
    };
    if !(0..=14).contains(&h) || !(0..=59).contains(&m) || (h == 14 && m != 0) {
        return None;
    }
    Some(sign.0 * (h * 3600 + m * 60))
}

/// Parse \`HH:MM\` or \`HH:MM:SS\` (optional 1-3 fractional digits) into a local time.
pub fn parse_time_of_day(raw: &str) -> Result<NaiveTime, String> {
    let s = raw.trim();
    let mut parts = s.split(':');
    let h: u32 = parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("invalid time {raw:?}: expected HH:MM[:SS]"))?;
    let m: u32 = parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("invalid time {raw:?}: expected HH:MM[:SS]"))?;
    let sec_part = parts.next().unwrap_or("0");
    if parts.next().is_some() {
        return Err(format!("invalid time {raw:?}: expected HH:MM[:SS]"));
    }
    let (sec_str, frac) = match sec_part.split_once('.') {
        Some((s, f)) => (s, f),
        None => (sec_part, ""),
    };
    let sec: u32 = sec_str
        .parse()
        .map_err(|_| format!("invalid time {raw:?}: seconds must be numeric"))?;
    if !(0..=23).contains(&h) || !(0..=59).contains(&m) || !(0..=59).contains(&sec) {
        return Err(format!("invalid time {raw:?}: out of range"));
    }
    let mut nanos = 0u32;
    if !frac.is_empty() {
        if frac.len() > 3 || !frac.chars().all(|c| c.is_ascii_digit()) {
            return Err(format!("invalid time {raw:?}: fractional seconds allow 1-3 digits"));
        }
        let mut f = frac.to_string();
        while f.len() < 3 {
            f.push('0');
        }
        nanos = f.parse::<u32>().map_err(|_| format!("invalid time {raw:?}"))? * 1_000_000;
    }
    NaiveTime::from_hms_nano_opt(h, m, sec, nanos)
        .ok_or_else(|| format!("invalid time {raw:?}"))
}

fn utc_from_ms(ms: i64) -> chrono::DateTime<Utc> {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_else(|| Utc.timestamp_millis_opt(0).unwrap())
}

/// The local wall-clock naive date-time in \`zone\` at UTC instant \`ms\`.
pub fn local_naive_at(ms: i64, zone_offset_secs: i32) -> NaiveDateTime {
    let utc = utc_from_ms(ms);
    utc.naive_utc() + Duration::seconds(zone_offset_secs as i64)
}

/// Convert a local wall-clock naive date-time in \`zone\` to epoch ms.
pub fn ms_from_local_naive(naive: NaiveDateTime, zone_offset_secs: i32) -> i64 {
    let utc = naive - Duration::seconds(zone_offset_secs as i64);
    utc.and_utc().timestamp_millis()
}

/// Format an instant in the given zone as \`YYYY-MM-DDTHH:MM:SS.SSS+HH:MM\`.
pub fn format_local(ms: i64, zone_offset_secs: i32) -> String {
    let naive = local_naive_at(ms, zone_offset_secs);
    let sign = if zone_offset_secs >= 0 { '+' } else { '-' };
    let abs = zone_offset_secs.abs();
    let millis = ms.rem_euclid(1000);
    format!(
        "{}.{:03}{}{:02}:{:02}",
        naive.format("%Y-%m-%dT%H:%M:%S"),
        millis,
        sign,
        abs / 3600,
        (abs % 3600) / 60
    )
}

/// The timing rule of a durable task. Serialised with a \`kind\` tag so JSON is
/// self-describing and forward-compatible.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Timing {
    After { after_seconds: u64 },
    At { at: String },
    Every { every_seconds: u64 },
    Daily { time: String, time_zone: String },
    Weekly { time: String, time_zone: String, weekdays: Vec<u8> },
    Cron { expression: String, time_zone: String },
    Rrule { rrule: String },
}

impl Timing {
    /// Parse a JSON timing value (object with kind, or a bare rrule string).
    pub fn from_json(v: &serde_json::Value) -> Result<Timing, String> {
        if let Some(s) = v.as_str() {
            return Ok(Timing::Rrule { rrule: s.to_string() });
        }
        let kind = v
            .get("kind")
            .and_then(|k| k.as_str())
            .ok_or_else(|| "timing.kind is required (after | at | every | daily | weekly | cron | rrule)".to_string())?;
        let get_u64 = |key: &str| -> Result<u64, String> {
            v.get(key)
                .and_then(|x| x.as_u64())
                .ok_or_else(|| format!("timing.{key} is required for kind {kind}"))
        };
        let get_s = |key: &str| -> Result<String, String> {
            v.get(key)
                .and_then(|x| x.as_str())
                .map(str::to_string)
                .ok_or_else(|| format!("timing.{key} is required for kind {kind}"))
        };
        match kind {
            "after" => Ok(Timing::After { after_seconds: get_u64("after_seconds").or_else(|_| get_u64("afterSeconds"))? }),
            "at" => Ok(Timing::At { at: get_s("at")? }),
            "every" => Ok(Timing::Every { every_seconds: get_u64("every_seconds").or_else(|_| get_u64("everySeconds"))? }),
            "daily" => Ok(Timing::Daily { time: get_s("time")?, time_zone: get_s("time_zone").or_else(|_| get_s("timeZone"))? }),
            "weekly" => {
                let weekdays = v
                    .get("weekdays")
                    .and_then(|x| x.as_array())
                    .ok_or_else(|| "timing.weekdays is required for kind weekly".to_string())?
                    .iter()
                    .filter_map(|x| x.as_u64().map(|n| n as u8))
                    .collect::<Vec<u8>>();
                Ok(Timing::Weekly {
                    time: get_s("time")?,
                    time_zone: get_s("time_zone").or_else(|_| get_s("timeZone"))?,
                    weekdays,
                })
            }
            "cron" => Ok(Timing::Cron {
                expression: get_s("expression")?,
                time_zone: get_s("time_zone").or_else(|_| get_s("timeZone"))?,
            }),
            "rrule" => Ok(Timing::Rrule { rrule: get_s("rrule")? }),
            other => Err(format!("unknown timing kind {other:?}")),
        }
    }

    pub fn kind_str(&self) -> &'static str {
        match self {
            Timing::After { .. } => "after",
            Timing::At { .. } => "at",
            Timing::Every { .. } => "every",
            Timing::Daily { .. } => "daily",
            Timing::Weekly { .. } => "weekly",
            Timing::Cron { .. } => "cron",
            Timing::Rrule { .. } => "rrule",
        }
    }

    pub fn is_one_shot(&self) -> bool {
        matches!(self, Timing::After { .. } | Timing::At { .. })
    }

    /// Whether the task's rule can ever produce a future occurrence. Used by
    /// \`schedule_edit active=true\` to refuse resuming an exhausted rule.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Timing::After { after_seconds } => {
                if *after_seconds == 0 || *after_seconds > 10 * 365 * 86_400 {
                    Err("invalid_rule: after_seconds must be a positive duration up to 10 years".into())
                } else {
                    Ok(())
                }
            }
            Timing::At { at } => {
                crate::automation::parse_rfc3339_ms(at).map(|_| ())
            }
            Timing::Every { every_seconds } => {
                if *every_seconds < MIN_EVERY_SECONDS {
                    Err(format!(
                        "invalid_rule: every_seconds must be at least {MIN_EVERY_SECONDS}"
                    ))
                } else if *every_seconds > 10 * 365 * 86_400 {
                    Err("invalid_rule: every_seconds is too large".into())
                } else {
                    Ok(())
                }
            }
            Timing::Daily { time, time_zone } => {
                parse_time_of_day(time)?;
                resolve_zone(time_zone)?;
                Ok(())
            }
            Timing::Weekly { time, time_zone, weekdays } => {
                parse_time_of_day(time)?;
                resolve_zone(time_zone)?;
                if weekdays.is_empty() {
                    return Err("invalid_rule: weekly needs at least one weekday (1=Mon..7=Sun)".into());
                }
                let mut seen = std::collections::BTreeSet::new();
                for d in weekdays {
                    if !(1..=7).contains(d) {
                        return Err(format!("invalid_rule: weekday {d} is outside 1..7"));
                    }
                    if !seen.insert(*d) {
                        return Err(format!("invalid_rule: weekday {d} is repeated"));
                    }
                }
                Ok(())
            }
            Timing::Cron { expression, time_zone } => {
                let c = CronSpec::parse(expression)?;
                let zone = resolve_zone(time_zone)?;
                c.next_after(crate::automation::now_ms(), zone.offset_secs)
                    .map(|_| ())
                    .ok_or_else(|| "invalid_rule: cron expression has no future occurrence".to_string())
            }
            Timing::Rrule { rrule } => {
                let spec = RRuleSpec::parse(rrule)?;
                spec.validate_shape()
            }
        }
    }

    /// The zone label of a wall-clock rule (\`UTC\` for instant-based rules).
    pub fn zone_label(&self) -> String {
        match self {
            Timing::Daily { time_zone, .. }
            | Timing::Weekly { time_zone, .. }
            | Timing::Cron { time_zone, .. } => time_zone.clone(),
            Timing::Rrule { rrule } => RRuleSpec::parse(rrule)
                .map(|s| s.zone_label)
                .unwrap_or_else(|_| "UTC".into()),
            Timing::At { at } => chrono::DateTime::parse_from_rfc3339(at.trim())
                .ok()
                .map(|d| d.offset().local_minus_utc())
                .map(|off| {
                    let sign = if off >= 0 { '+' } else { '-' };
                    let abs = off.abs();
                    format!("UTC{sign}{:02}:{:02}", abs / 3600, (abs % 3600) / 60)
                })
                .unwrap_or_else(|| "UTC".into()),
            Timing::After { .. } | Timing::Every { .. } => "UTC".into(),
        }
    }

    /// The zone offset used to render \`scheduledAtLocal\`.
    pub fn render_offset_secs(&self) -> i32 {
        match self {
            Timing::Daily { time_zone, .. }
            | Timing::Weekly { time_zone, .. }
            | Timing::Cron { time_zone, .. } => resolve_zone(time_zone).map(|z| z.offset_secs).unwrap_or(0),
            Timing::Rrule { rrule } => RRuleSpec::parse(rrule).map(|s| s.zone_offset()).unwrap_or(0),
            Timing::At { at } => chrono::DateTime::parse_from_rfc3339(at.trim())
                .map(|d| d.offset().local_minus_utc())
                .unwrap_or(0),
            Timing::After { .. } | Timing::Every { .. } => 0,
        }
    }

    /// First strictly-future occurrence for a task accepted at \`now_ms\`.
    /// \`anchor_ms\` is the acceptance instant (used by \`every\`).
    pub fn first_after(&self, now_ms: i64, anchor_ms: i64) -> Result<i64, String> {
        match self {
            Timing::After { after_seconds } => Ok(now_ms + (*after_seconds as i64) * 1000),
            Timing::At { at } => {
                let ms = crate::automation::parse_rfc3339_ms(at)?;
                if ms <= now_ms {
                    return Err("not_future: the target instant must be strictly in the future".into());
                }
                Ok(ms)
            }
            Timing::Every { every_seconds } => {
                Ok(anchor_ms + (*every_seconds as i64) * 1000)
            }
            Timing::Daily { time, time_zone } => {
                let zone = resolve_zone(time_zone)?;
                let tod = parse_time_of_day(time)?;
                next_daily(now_ms, zone.offset_secs, tod, &[])
                    .ok_or_else(|| "invalid_rule: no future occurrence".into())
            }
            Timing::Weekly { time, time_zone, weekdays } => {
                let zone = resolve_zone(time_zone)?;
                let tod = parse_time_of_day(time)?;
                next_daily(now_ms, zone.offset_secs, tod, weekdays)
                    .ok_or_else(|| "invalid_rule: no future occurrence".into())
            }
            Timing::Cron { expression, time_zone } => {
                let c = CronSpec::parse(expression)?;
                let zone = resolve_zone(time_zone)?;
                c.next_after(now_ms, zone.offset_secs)
                    .ok_or_else(|| "invalid_rule: cron expression has no future occurrence".into())
            }
            Timing::Rrule { rrule } => {
                let spec = RRuleSpec::parse(rrule)?;
                spec.next_after(now_ms)
                    .ok_or_else(|| "invalid_rule: rrule has no future occurrence".into())
            }
        }
    }

    /// First occurrence strictly after \`after_ms\`. \`scheduled_at_ms\` is the
    /// committed one-shot target. Returns \`None\` when the rule is exhausted.
    pub fn next_after(&self, after_ms: i64, anchor_ms: i64, scheduled_at_ms: i64) -> Option<i64> {
        match self {
            Timing::After { .. } | Timing::At { .. } => {
                if scheduled_at_ms > after_ms {
                    Some(scheduled_at_ms)
                } else {
                    None
                }
            }
            Timing::Every { every_seconds } => {
                let interval = (*every_seconds as i64) * 1000;
                if interval <= 0 {
                    return None;
                }
                if after_ms < anchor_ms + interval {
                    return Some(anchor_ms + interval);
                }
                let k = (after_ms - anchor_ms) / interval + 1;
                Some(anchor_ms + k * interval)
            }
            Timing::Daily { time, time_zone } => {
                let zone = resolve_zone(time_zone).ok()?;
                let tod = parse_time_of_day(time).ok()?;
                next_daily(after_ms, zone.offset_secs, tod, &[])
            }
            Timing::Weekly { time, time_zone, weekdays } => {
                let zone = resolve_zone(time_zone).ok()?;
                let tod = parse_time_of_day(time).ok()?;
                next_daily(after_ms, zone.offset_secs, tod, weekdays)
            }
            Timing::Cron { expression, time_zone } => {
                let c = CronSpec::parse(expression).ok()?;
                let zone = resolve_zone(time_zone).ok()?;
                c.next_after(after_ms, zone.offset_secs)
            }
            Timing::Rrule { rrule } => RRuleSpec::parse(rrule).ok()?.next_after(after_ms),
        }
    }

    /// The latest due occurrence at or before \`now_ms\` (the receipt timestamp
    /// for a coalesced catch-up delivery).
    pub fn latest_at_or_before(&self, now_ms: i64, anchor_ms: i64, scheduled_at_ms: i64) -> Option<i64> {
        match self {
            Timing::After { .. } | Timing::At { .. } => {
                if scheduled_at_ms <= now_ms {
                    Some(scheduled_at_ms)
                } else {
                    None
                }
            }
            Timing::Every { every_seconds } => {
                let interval = (*every_seconds as i64) * 1000;
                if interval <= 0 || now_ms < anchor_ms + interval {
                    return None;
                }
                let k = (now_ms - anchor_ms) / interval;
                Some(anchor_ms + k * interval)
            }
            Timing::Daily { time, time_zone } => {
                let zone = resolve_zone(time_zone).ok()?;
                let tod = parse_time_of_day(time).ok()?;
                last_daily(now_ms, zone.offset_secs, tod, &[])
            }
            Timing::Weekly { time, time_zone, weekdays } => {
                let zone = resolve_zone(time_zone).ok()?;
                let tod = parse_time_of_day(time).ok()?;
                last_daily(now_ms, zone.offset_secs, tod, weekdays)
            }
            Timing::Cron { expression, time_zone } => {
                let c = CronSpec::parse(expression).ok()?;
                let zone = resolve_zone(time_zone).ok()?;
                c.last_at_or_before(now_ms, zone.offset_secs)
            }
            Timing::Rrule { rrule } => RRuleSpec::parse(rrule).ok()?.last_at_or_before(now_ms),
        }
    }
}

fn next_daily(after_ms: i64, offset: i32, tod: NaiveTime, weekdays: &[u8]) -> Option<i64> {
    let local = local_naive_at(after_ms, offset);
    let mut date = local.date();
    let today_ms = ms_from_local_naive(date.and_time(tod), offset);
    if today_ms > after_ms && weekday_allowed(date, weekdays) {
        return Some(today_ms);
    }
    for _ in 0..3700 {
        date = date.succ_opt()?;
        if !weekday_allowed(date, weekdays) {
            continue;
        }
        let ms = ms_from_local_naive(date.and_time(tod), offset);
        if ms > after_ms {
            return Some(ms);
        }
    }
    None
}

fn last_daily(now_ms: i64, offset: i32, tod: NaiveTime, weekdays: &[u8]) -> Option<i64> {
    let local = local_naive_at(now_ms, offset);
    let mut date = local.date();
    for _ in 0..3700 {
        if weekday_allowed(date, weekdays) {
            let ms = ms_from_local_naive(date.and_time(tod), offset);
            if ms <= now_ms {
                return Some(ms);
            }
        }
        date = date.pred_opt()?;
    }
    None
}

/// ISO weekday 1=Mon..7=Sun as a Chrono weekday number.
fn weekday_allowed(date: NaiveDate, weekdays: &[u8]) -> bool {
    if weekdays.is_empty() {
        return true;
    }
    let iso = date.weekday().number_from_monday() as u8;
    weekdays.contains(&iso)
}

// ---------------------------------------------------------------------------
// Cron (five-field, Vixie day matching)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct CronSpec {
    pub expression: String,
    minutes: Vec<u32>,
    hours: Vec<u32>,
    days_of_month: Vec<u32>,
    months: Vec<u32>,
    days_of_week: Vec<u32>,
    dom_star: bool,
    dow_star: bool,
}

impl CronSpec {
    pub fn parse(expression: &str) -> Result<Self, String> {
        let fields: Vec<&str> = expression.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(format!(
                "invalid_rule: cron needs 5 fields (minute hour day-of-month month day-of-week), got {}",
                fields.len()
            ));
        }
        let minutes = parse_cron_field(fields[0], 0, 59, &[])?;
        let hours = parse_cron_field(fields[1], 0, 23, &[])?;
        let days_of_month = parse_cron_field(fields[2], 1, 31, &[])?;
        let months = parse_cron_field(fields[3], 1, 12, &[])?;
        let days_of_week = parse_cron_field(fields[4], 0, 7, &["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"])?;
        if minutes.is_empty() || hours.is_empty() || days_of_month.is_empty() || months.is_empty() || days_of_week.is_empty() {
            return Err("invalid_rule: cron field matched nothing".into());
        }
        let mut dow = days_of_week;
        for d in dow.iter_mut() {
            if *d == 7 {
                *d = 0;
            }
        }
        dow.sort_unstable();
        dow.dedup();
        Ok(Self {
            expression: expression.split_whitespace().collect::<Vec<_>>().join(" "),
            minutes,
            hours,
            days_of_month,
            months,
            days_of_week: dow,
            dom_star: fields[2].starts_with('*'),
            dow_star: fields[4].starts_with('*'),
        })
    }

    fn day_matches(&self, date: NaiveDate) -> bool {
        let month = date.month();
        if !self.months.contains(&month) {
            return false;
        }
        let dom_ok = self.days_of_month.contains(&date.day());
        let dow = date.weekday().num_days_from_sunday();
        let dow_ok = self.days_of_week.contains(&dow);
        if !self.dom_star && !self.dow_star {
            dom_ok || dow_ok
        } else {
            dom_ok && dow_ok
        }
    }

    pub fn next_after(&self, after_ms: i64, offset: i32) -> Option<i64> {
        let start = (after_ms.div_euclid(60_000) + 1) * 60_000;
        let local = local_naive_at(start, offset);
        let mut date = local.date();
        for _ in 0..MAX_CRON_DAYS {
            if self.day_matches(date) {
                let same_day = date == local.date();
                let min_hour = if same_day { local.hour() } else { 0 };
                for &h in &self.hours {
                    if h < min_hour {
                        continue;
                    }
                    for &m in &self.minutes {
                        let naive = date.and_hms_opt(h, m, 0)?;
                        let ms = ms_from_local_naive(naive, offset);
                        if ms > after_ms {
                            return Some(ms);
                        }
                    }
                }
            }
            date = date.succ_opt()?;
        }
        None
    }

    pub fn last_at_or_before(&self, now_ms: i64, offset: i32) -> Option<i64> {
        let local = local_naive_at(now_ms, offset);
        let mut date = local.date();
        for _ in 0..MAX_CRON_DAYS {
            if self.day_matches(date) {
                let same_day = date == local.date();
                let max_hour = if same_day { local.hour() } else { 23 };
                for &h in self.hours.iter().rev() {
                    if h > max_hour {
                        continue;
                    }
                    for &m in self.minutes.iter().rev() {
                        let naive = date.and_hms_opt(h, m, 0)?;
                        let ms = ms_from_local_naive(naive, offset);
                        if ms <= now_ms {
                            return Some(ms);
                        }
                    }
                }
            }
            date = date.pred_opt()?;
        }
        None
    }
}

fn parse_cron_field(field: &str, min: u32, max: u32, names: &[&str]) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    for part in field.split(',') {
        if part.is_empty() {
            return Err(format!("invalid_rule: empty cron list item in {field:?}"));
        }
        let (range_part, step) = match part.split_once('/') {
            Some((r, s)) => {
                let step: u32 = s
                    .parse()
                    .map_err(|_| format!("invalid_rule: cron step {s:?} is not a number"))?;
                if step == 0 {
                    return Err("invalid_rule: cron step must be positive".into());
                }
                (r, step)
            }
            None => (part, 1),
        };
        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            (parse_cron_atom(a, min, max, names)?, parse_cron_atom(b, min, max, names)?)
        } else {
            let v = parse_cron_atom(range_part, min, max, names)?;
            if part.contains('/') {
                (v, max)
            } else {
                (v, v)
            }
        };
        if start > end {
            return Err(format!("invalid_rule: cron range {range_part:?} is descending"));
        }
        let mut v = start;
        while v <= end {
            out.push(v);
            v += step;
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

fn parse_cron_atom(raw: &str, min: u32, max: u32, names: &[&str]) -> Result<u32, String> {
    if raw == "*" {
        return Err("invalid_rule: a bare * cannot be a range endpoint".into());
    }
    if let Ok(n) = raw.parse::<u32>() {
        if n < min || n > max {
            return Err(format!("invalid_rule: cron value {n} outside {min}..{max}"));
        }
        return Ok(n);
    }
    let upper = raw.to_ascii_uppercase();
    if let Some(pos) = names.iter().position(|n| *n == upper) {
        let v = pos as u32;
        if v >= min && v <= max {
            return Ok(v);
        }
        if upper == "SUN" && max >= 7 {
            return Ok(7);
        }
    }
    Err(format!("invalid_rule: unsupported cron atom {raw:?}"))
}

// ---------------------------------------------------------------------------
// RRULE (bounded RFC 5545 subset)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Freq {
    Minutely,
    Hourly,
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

#[derive(Debug, Clone)]
pub struct RRuleSpec {
    pub rrule: String,
    dtstart_ms: i64,
    offset: i32,
    pub zone_label: String,
    freq: Freq,
    interval: u32,
    count: Option<u32>,
    until_ms: Option<i64>,
    byday: Vec<(Option<i8>, u8)>,
    byhour: Vec<u32>,
    byminute: Vec<u32>,
    bymonthday: Vec<i32>,
    bymonth: Vec<u32>,
    bysetpos: Vec<i32>,
    wkst: u8,
}

impl RRuleSpec {
    pub fn zone_offset(&self) -> i32 {
        self.offset
    }

    pub fn parse(rrule: &str) -> Result<Self, String> {
        let lines: Vec<&str> = rrule
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect();
        if lines.len() != 2 {
            return Err("invalid_rule: rrule needs exactly two non-empty lines (DTSTART and RRULE)".into());
        }
        let start = lines[0];
        if !start.starts_with("DTSTART") {
            return Err("invalid_rule: rrule first line must be DTSTART".into());
        }
        let after_colon = start
            .split_once(':')
            .map(|(_, v)| v)
            .ok_or_else(|| "invalid_rule: DTSTART is missing ':'".to_string())?;
        let header = start.split_once(':').map(|(h, _)| h).unwrap_or("");
        let (zone_label, offset, utc_suffix) = if let Some((_, tzid)) = header.split_once(";TZID=") {
            let zone = resolve_zone(tzid)?;
            (tbody_zone_label(tzid), zone.offset_secs, false)
        } else if header.contains(";VALUE=DATE") {
            return Err("invalid_rule: DATE-only DTSTART is not supported".into());
        } else {
            ("UTC".to_string(), 0, true)
        };
        let (body, zulu) = match after_colon.strip_suffix('Z') {
            Some(b) => (b, true),
            None => (after_colon, false),
        };
        if utc_suffix && !zulu {
            return Err("invalid_rule: floating DTSTART is not supported (add Z or TZID=...)".into());
        }
        if zulu && !utc_suffix {
            return Err("invalid_rule: DTSTART with TZID must not end in Z".into());
        }
        let naive = parse_dtstart_body(body)?;
        let dtstart_ms = ms_from_local_naive(naive, offset);

        let rule_line = lines[1];
        let rule = rule_line
            .strip_prefix("RRULE:")
            .ok_or_else(|| "invalid_rule: second line must start with RRULE:".to_string())?;
        let mut freq: Option<Freq> = None;
        let mut interval = 1u32;
        let mut count = None;
        let mut until_ms = None;
        let mut byday = Vec::new();
        let mut byhour = Vec::new();
        let mut byminute = Vec::new();
        let mut bymonthday = Vec::new();
        let mut bymonth = Vec::new();
        let mut bysetpos = Vec::new();
        let mut wkst = 1u8;
        let mut has_byyearday = false;
        let mut has_byweekno = false;
        let mut has_bysecond = 0usize;
        for part in rule.split(';').filter(|p| !p.trim().is_empty()) {
            let (k, v) = part
                .split_once('=')
                .ok_or_else(|| format!("invalid_rule: malformed RRULE part {part:?}"))?;
            match k.to_ascii_uppercase().as_str() {
                "FREQ" => {
                    freq = Some(match v.to_ascii_uppercase().as_str() {
                        "MINUTELY" => Freq::Minutely,
                        "HOURLY" => Freq::Hourly,
                        "DAILY" => Freq::Daily,
                        "WEEKLY" => Freq::Weekly,
                        "MONTHLY" => Freq::Monthly,
                        "YEARLY" => Freq::Yearly,
                        "SECONDLY" => return Err("invalid_rule: SECONDLY is not supported".into()),
                        other => return Err(format!("invalid_rule: unknown FREQ {other}")),
                    });
                }
                "INTERVAL" => {
                    interval = v
                        .parse()
                        .map_err(|_| "invalid_rule: INTERVAL must be a positive integer".to_string())?;
                    if interval == 0 {
                        return Err("invalid_rule: INTERVAL must be positive".into());
                    }
                }
                "COUNT" => {
                    let c: u32 = v.parse().map_err(|_| "invalid_rule: COUNT must be an integer".to_string())?;
                    if c == 0 || c > 1000 {
                        return Err("invalid_rule: COUNT must be 1..1000".into());
                    }
                    count = Some(c);
                }
                "UNTIL" => {
                    let u = v.strip_suffix('Z').ok_or_else(|| "invalid_rule: UNTIL must end in Z".to_string())?;
                    let naive = parse_dtstart_body(u)?;
                    until_ms = Some(ms_from_local_naive(naive, 0));
                }
                "WKST" => {
                    wkst = parse_weekday(v)? as u8;
                }
                "BYDAY" => {
                    for item in v.split(',') {
                        byday.push(parse_byday(item)?);
                    }
                }
                "BYHOUR" => byhour = parse_u32_list(v, 0, 23, "BYHOUR")?,
                "BYMINUTE" => byminute = parse_u32_list(v, 0, 59, "BYMINUTE")?,
                "BYMONTHDAY" => {
                    for item in v.split(',') {
                        let d: i32 = item.parse().map_err(|_| "invalid_rule: BYMONTHDAY must be an integer".to_string())?;
                        if d == 0 || d < -31 || d > 31 {
                            return Err("invalid_rule: BYMONTHDAY must be ±1..±31".into());
                        }
                        bymonthday.push(d);
                    }
                }
                "BYMONTH" => bymonth = parse_u32_list(v, 1, 12, "BYMONTH")?,
                "BYSETPOS" => {
                    for item in v.split(',') {
                        let p: i32 = item.parse().map_err(|_| "invalid_rule: BYSETPOS must be an integer".to_string())?;
                        if p == 0 || p < -366 || p > 366 {
                            return Err("invalid_rule: BYSETPOS out of range".into());
                        }
                        bysetpos.push(p);
                    }
                }
                "BYSECOND" => {
                    has_bysecond += 1;
                    return Err("invalid_rule: BYSECOND is not supported (minute precision)".into());
                }
                "BYYEARDAY" => {
                    has_byyearday = true;
                    return Err("invalid_rule: BYYEARDAY is not supported".into());
                }
                "BYWEEKNO" => {
                    has_byweekno = true;
                    return Err("invalid_rule: BYWEEKNO is not supported".into());
                }
                other => return Err(format!("invalid_rule: unsupported RRULE part {other}")),
            }
        }
        let freq = freq.ok_or_else(|| "invalid_rule: RRULE is missing FREQ".to_string())?;
        let _ = (has_bysecond, has_byyearday, has_byweekno);
        if count.is_some() && until_ms.is_some() {
            return Err("invalid_rule: COUNT and UNTIL cannot both be set".into());
        }
        for list in [&mut byhour, &mut byminute, &mut bymonth] {
            list.sort_unstable();
            list.dedup();
        }
        // Keep the user's original two-line text as the authoritative value.
        let normalized = format!("{}\n{}", start.trim(), rule_line.trim());
        Ok(Self {
            rrule: normalized,
            dtstart_ms,
            offset,
            zone_label,
            freq,
            interval,
            count,
            until_ms,
            byday,
            byhour,
            byminute,
            bymonthday,
            bymonth,
            bysetpos,
            wkst,
        })
    }

    pub fn validate_shape(&self) -> Result<(), String> {
        match self.freq {
            Freq::Minutely | Freq::Hourly => {
                if !self.byday.is_empty()
                    || !self.bymonthday.is_empty()
                    || !self.bymonth.is_empty()
                    || !self.bysetpos.is_empty()
                {
                    return Err("invalid_rule: MINUTELY/HOURLY accept only BYMINUTE".into());
                }
            }
            Freq::Daily => {
                if !self.byday.is_empty() || !self.bymonthday.is_empty() {
                    return Err("invalid_rule: DAILY does not support BYDAY/BYMONTHDAY".into());
                }
            }
            Freq::Weekly => {
                if !self.bymonthday.is_empty() {
                    return Err("invalid_rule: WEEKLY does not support BYMONTHDAY".into());
                }
                if self.byday.iter().any(|(ord, _)| ord.is_some()) {
                    return Err("invalid_rule: ordinal BYDAY requires MONTHLY or YEARLY".into());
                }
            }
            Freq::Monthly | Freq::Yearly => {}
        }
        if self.next_after(self.dtstart_ms - 1).is_none() {
            return Err("invalid_rule: rrule has no future occurrence".into());
        }
        Ok(())
    }

    /// Generate candidate local naive date-times for period index \`p\`.
    fn period_candidates(&self, p: i64) -> Option<Vec<NaiveDateTime>> {
        let start_naive = local_naive_at(self.dtstart_ms, self.offset);
        let dt_hour = start_naive.hour();
        let dt_minute = start_naive.minute();
        let hours: Vec<u32> = if self.byhour.is_empty() { vec![dt_hour] } else { self.byhour.clone() };
        let minutes: Vec<u32> = if self.byminute.is_empty() { vec![dt_minute] } else { self.byminute.clone() };
        let mut out: Vec<NaiveDateTime> = Vec::new();
        match self.freq {
            Freq::Minutely => {
                let base = start_naive.with_second(0)?.with_nanosecond(0)?;
                let t = base + Duration::minutes(p * self.interval as i64);
                out.push(t);
            }
            Freq::Hourly => {
                let base = start_naive.with_minute(0)?.with_second(0)?.with_nanosecond(0)?;
                let h = base + Duration::hours(p * self.interval as i64);
                for &m in &minutes {
                    out.push(h.with_minute(m)?);
                }
            }
            Freq::Daily => {
                let base = start_naive.date().and_hms_opt(0, 0, 0)?;
                let d = base + Duration::days(p * self.interval as i64);
                if !self.bymonth.is_empty() && !self.bymonth.contains(&d.month()) {
                    return Some(out);
                }
                for &h in &hours {
                    for &m in &minutes {
                        out.push(d.date().and_hms_opt(h, m, 0)?);
                    }
                }
            }
            Freq::Weekly => {
                let base_date = start_naive.date();
                let wkst = self.wkst.max(1) as i64; // 1=Mon..7=Sun
                let cur = base_date.weekday().number_from_monday() as i64;
                let back = (cur - wkst).rem_euclid(7);
                let week_start = base_date - Duration::days(back) + Duration::days(p * 7 * self.interval as i64);
                let days: Vec<u8> = if self.byday.is_empty() {
                    vec![base_date.weekday().number_from_monday() as u8]
                } else {
                    self.byday.iter().map(|(_, d)| *d).collect()
                };
                for &wd in &days {
                    if !(1..=7).contains(&wd) {
                        continue;
                    }
                    let offset_days = ((wd as i64) - wkst).rem_euclid(7);
                    let date = week_start + Duration::days(offset_days);
                    if !self.bymonth.is_empty() && !self.bymonth.contains(&date.month()) {
                        continue;
                    }
                    for &h in &hours {
                        for &m in &minutes {
                            if let Some(dt) = date.and_hms_opt(h, m, 0) {
                                out.push(dt);
                            }
                        }
                    }
                }
            }
            Freq::Monthly => {
                let y = start_naive.year();
                let mo0 = start_naive.month0() as i64 + p * self.interval as i64;
                let year = y + (mo0.div_euclid(12) as i32);
                let month = (mo0.rem_euclid(12) + 1) as u32;
                if !(1..=9999).contains(&year) {
                    return None;
                }
                if !self.bymonth.is_empty() && !self.bymonth.contains(&month) {
                    return Some(out);
                }
                let dates = self.month_dates(year, month, start_naive.date())?;
                for date in dates {
                    for &h in &hours {
                        for &m in &minutes {
                            if let Some(dt) = date.and_hms_opt(h, m, 0) {
                                out.push(dt);
                            }
                        }
                    }
                }
            }
            Freq::Yearly => {
                let year = start_naive.year() + (p * self.interval as i64) as i32;
                if !(1..=9999).contains(&year) {
                    return None;
                }
                let months: Vec<u32> = if self.bymonth.is_empty() {
                    vec![start_naive.month()]
                } else {
                    self.bymonth.clone()
                };
                for month in months {
                    let dates = self.month_dates(year, month, start_naive.date())?;
                    for date in dates {
                        for &h in &hours {
                            for &m in &minutes {
                                if let Some(dt) = date.and_hms_opt(h, m, 0) {
                                    out.push(dt);
                                }
                            }
                        }
                    }
                }
            }
        }
        out.sort();
        out.dedup();
        if !self.bysetpos.is_empty() {
            let n = out.len() as i32;
            let mut picked = Vec::new();
            for &pos in &self.bysetpos {
                let idx = if pos > 0 { pos - 1 } else { n + pos };
                if idx >= 0 && idx < n {
                    picked.push(out[idx as usize]);
                }
            }
            picked.sort();
            picked.dedup();
            out = picked;
        }
        Some(out)
    }

    fn month_dates(&self, year: i32, month: u32, dtstart_date: NaiveDate) -> Option<Vec<NaiveDate>> {
        let first = NaiveDate::from_ymd_opt(year, month, 1)?;
        let days_in_month = first.with_day(1)?.with_month(month)?.with_day(1)?;
        let next_month = if month == 12 {
            NaiveDate::from_ymd_opt(year + 1, 1, 1)?
        } else {
            NaiveDate::from_ymd_opt(year, month + 1, 1)?
        };
        let last_day = (next_month - Duration::days(1)).day();
        let _ = days_in_month;
        let mut dates = Vec::new();
        if !self.bymonthday.is_empty() {
            for &d in &self.bymonthday {
                let day = if d > 0 { d as u32 } else { (last_day as i32 + 1 + d) as u32 };
                if day >= 1 && day <= last_day {
                    if let Some(date) = NaiveDate::from_ymd_opt(year, month, day) {
                        if self.byday.is_empty() || self.byday.iter().any(|(ord, wd)| self.weekday_match(date, *ord, *wd, year, month)) {
                            dates.push(date);
                        }
                    }
                }
            }
        } else if !self.byday.is_empty() {
            for (ord, wd) in &self.byday {
                let matching = weekdays_in_month(year, month, *wd)?;
                match ord {
                    None => dates.extend(matching),
                    Some(o) => {
                        let idx: i64 = if *o > 0 { (*o - 1) as i64 } else { matching.len() as i64 + *o as i64 };
                        if idx >= 0 && (idx as usize) < matching.len() {
                            dates.push(matching[idx as usize]);
                        }
                    }
                }
            }
        } else if dtstart_date.year() == year && dtstart_date.month() == month {
            dates.push(dtstart_date);
        } else if let Some(day) = dtstart_date.day().checked_sub(0) {
            if day <= last_day {
                dates.push(NaiveDate::from_ymd_opt(year, month, day)?);
            }
        }
        dates.sort();
        dates.dedup();
        Some(dates)
    }

    fn weekday_match(&self, date: NaiveDate, ord: Option<i8>, wd: u8, year: i32, month: u32) -> bool {
        if date.weekday().number_from_monday() as u8 != wd {
            return false;
        }
        match ord {
            None => true,
            Some(o) => {
                let matching = weekdays_in_month(year, month, wd).unwrap_or_default();
                if o > 0 {
                    matching.get((o - 1) as usize).copied() == Some(date)
                } else {
                    let idx = matching.len() as i32 + o as i32;
                    idx >= 0 && matching.get(idx as usize).copied() == Some(date)
                }
            }
        }
    }

    /// The first occurrence strictly after \`after_ms\`.
    pub fn next_after(&self, after_ms: i64) -> Option<i64> {
        if after_ms < self.dtstart_ms {
            return self.search_from(after_ms, 0, 0);
        }
        // Fast-forward for unbounded rules to keep next-after cheap.
        if self.count.is_none() {
            let start_p = self.estimate_period_index(after_ms);
            if let Some(found) = self.search_from(after_ms, start_p.max(0), 0) {
                return Some(found);
            }
        }
        self.search_from(after_ms, 0, 0)
    }

    fn estimate_period_index(&self, after_ms: i64) -> i64 {
        let delta_ms = (after_ms - self.dtstart_ms).max(0);
        let unit_ms = match self.freq {
            Freq::Minutely => 60_000i64,
            Freq::Hourly => 3_600_000,
            Freq::Daily => 86_400_000,
            Freq::Weekly => 7 * 86_400_000,
            Freq::Monthly => 28 * 86_400_000,
            Freq::Yearly => 365 * 86_400_000,
        };
        let p = delta_ms / (unit_ms * self.interval.max(1) as i64);
        p.saturating_sub(1).max(0)
    }

    fn search_from(&self, after_ms: i64, start_p: i64, already: u32) -> Option<i64> {
        let mut seen = already;
        let mut p = start_p;
        for _ in 0..MAX_RRULE_CANDIDATES {
            let candidates = self.period_candidates(p)?;
            if candidates.is_empty() && p > self.estimate_period_index(after_ms) + 1000 {
                return None;
            }
            for cand in candidates {
                let ms = ms_from_local_naive(cand, self.offset);
                if ms < self.dtstart_ms {
                    continue;
                }
                if let Some(until) = self.until_ms {
                    if ms > until {
                        return None;
                    }
                }
                if p == start_p && start_p > 0 {
                    // Fast-forwarded: do not count skipped candidates for COUNT
                    // (only used when count is None).
                } else {
                    seen += 1;
                    if let Some(c) = self.count {
                        if seen > c {
                            return None;
                        }
                    }
                }
                if ms > after_ms {
                    return Some(ms);
                }
            }
            p += 1;
            if p > 400_000 {
                return None;
            }
        }
        None
    }

    pub fn last_at_or_before(&self, now_ms: i64) -> Option<i64> {
        // Walk period by period from DTSTART; bounded by candidate cap and the
        // period ceiling. Recurrences in tests and practical schedules are
        // recent enough for this to be exact with respect to COUNT/UNTIL.
        let mut seen = 0u32;
        let mut last = None;
        let mut p = 0i64;
        for _ in 0..MAX_RRULE_CANDIDATES {
            let candidates = self.period_candidates(p)?;
            let mut any_ms = false;
            for cand in candidates {
                let ms = ms_from_local_naive(cand, self.offset);
                if ms < self.dtstart_ms {
                    continue;
                }
                any_ms = true;
                if let Some(until) = self.until_ms {
                    if ms > until {
                        return last;
                    }
                }
                seen += 1;
                if let Some(c) = self.count {
                    if seen > c {
                        return last;
                    }
                }
                if ms <= now_ms {
                    last = Some(ms);
                } else {
                    return last;
                }
            }
            let _ = any_ms;
            p += 1;
            if p > 400_000 {
                break;
            }
            if self.count.is_none() {
                // Stop once the period is clearly past now.
                let earliest_est = self.dtstart_ms as i128
                    + (p as i128)
                        * (self.interval as i128)
                        * match self.freq {
                            Freq::Minutely => 60_000i128,
                            Freq::Hourly => 3_600_000,
                            Freq::Daily => 86_400_000,
                            Freq::Weekly => 7 * 86_400_000,
                            Freq::Monthly => 28 * 86_400_000,
                            Freq::Yearly => 365 * 86_400_000,
                        };
                if earliest_est > now_ms as i128 + 400i128 * 86_400_000 {
                    break;
                }
            }
        }
        last
    }
}

fn tbody_zone_label(tzid: &str) -> String {
    tzid.trim().to_string()
}

fn parse_dtstart_body(body: &str) -> Result<NaiveDateTime, String> {
    // P1 C3: slice by characters only after proving ASCII, so a 15-byte body
    // containing a multibyte codepoint can never land inside a char boundary.
    if !body.is_ascii() || body.len() != 15 || body.as_bytes().get(8) != Some(&b'T') {
        return Err(format!(
            "invalid_rule: DTSTART must be YYYYMMDDTHHMMSS, got {body:?}"
        ));
    }
    let year: i32 = body[0..4].parse().map_err(|_| "invalid_rule: DTSTART year".to_string())?;
    let month: u32 = body[4..6].parse().map_err(|_| "invalid_rule: DTSTART month".to_string())?;
    let day: u32 = body[6..8].parse().map_err(|_| "invalid_rule: DTSTART day".to_string())?;
    let hour: u32 = body[9..11].parse().map_err(|_| "invalid_rule: DTSTART hour".to_string())?;
    let minute: u32 = body[11..13].parse().map_err(|_| "invalid_rule: DTSTART minute".to_string())?;
    let second: u32 = body[13..15].parse().map_err(|_| "invalid_rule: DTSTART second".to_string())?;
    if !(100..=9999).contains(&year) {
        return Err("invalid_rule: DTSTART year must be 0100..9999".into());
    }
    let date = NaiveDate::from_ymd_opt(year, month, day)
        .ok_or_else(|| "invalid_rule: DTSTART is not a real date".to_string())?;
    date.and_hms_opt(hour, minute, second)
        .ok_or_else(|| "invalid_rule: DTSTART is not a real time".to_string())
}

fn parse_weekday(raw: &str) -> Result<u8, String> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "MO" => Ok(1),
        "TU" => Ok(2),
        "WE" => Ok(3),
        "TH" => Ok(4),
        "FR" => Ok(5),
        "SA" => Ok(6),
        "SU" => Ok(7),
        other => Err(format!("invalid_rule: unknown weekday {other:?}")),
    }
}

fn parse_byday(raw: &str) -> Result<(Option<i8>, u8), String> {
    // P1 C4: refuse non-ASCII before any byte-offset slice; a token like
    // a CJK weekday name used to split inside its final multibyte character.
    if !raw.is_ascii() {
        return Err(format!("invalid_rule: malformed BYDAY {raw:?}"));
    }
    let s = raw.trim().to_ascii_uppercase();
    if !s.is_ascii() || s.len() < 2 {
        return Err(format!("invalid_rule: malformed BYDAY {raw:?}"));
    }
    let split = s.len() - 2;
    let ord_part = &s[..split];
    let day_part = &s[split..];
    let wd = parse_weekday(day_part)?;
    if ord_part.is_empty() {
        return Ok((None, wd));
    }
    let ord: i8 = ord_part
        .parse()
        .map_err(|_| format!("invalid_rule: malformed BYDAY {raw:?}"))?;
    if ord == 0 || ord < -53 || ord > 53 {
        return Err(format!("invalid_rule: BYDAY ordinal out of range in {raw:?}"));
    }
    Ok((Some(ord), wd))
}

fn parse_u32_list(raw: &str, min: u32, max: u32, label: &str) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    for item in raw.split(',') {
        let n: u32 = item
            .parse()
            .map_err(|_| format!("invalid_rule: {label} must contain integers"))?;
        if n < min || n > max {
            return Err(format!("invalid_rule: {label} value {n} outside {min}..{max}"));
        }
        out.push(n);
    }
    Ok(out)
}

fn weekdays_in_month(year: i32, month: u32, weekday: u8) -> Option<Vec<NaiveDate>> {
    let mut date = NaiveDate::from_ymd_opt(year, month, 1)?;
    let mut out = Vec::new();
    while date.month() == month {
        if date.weekday().number_from_monday() as u8 == weekday {
            out.push(date);
        }
        date = date.succ_opt()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
        NaiveDate::from_ymd_opt(y, mo, d)
            .unwrap()
            .and_hms_opt(h, mi, s)
            .unwrap()
            .and_utc()
            .timestamp_millis()
    }

    #[test]
    fn zones_resolve_explicitly_and_refuse_unknown() {
        assert_eq!(resolve_zone("UTC").unwrap().offset_secs, 0);
        assert_eq!(resolve_zone("+08:00").unwrap().offset_secs, 8 * 3600);
        assert_eq!(resolve_zone("Asia/Shanghai").unwrap().offset_secs, 8 * 3600);
        assert!(resolve_zone("Mars/Olympus").is_err());
    }

    #[test]
    fn after_and_at_are_one_shot_and_not_future_refused() {
        let now = utc(2026, 12, 15, 8, 0, 0);
        let after = Timing::After { after_seconds: 120 };
        assert_eq!(after.first_after(now, now).unwrap(), now + 120_000);
        assert_eq!(after.next_after(now + 120_000, now, now + 120_000), None);

        let at = Timing::At { at: "2026-12-15T09:00:00Z".into() };
        assert_eq!(at.first_after(now, now).unwrap(), utc(2026, 12, 15, 9, 0, 0));
        let past = Timing::At { at: "2026-12-15T07:00:00Z".into() };
        assert!(past.first_after(now, now).unwrap_err().contains("not_future"));
    }

    #[test]
    fn every_stays_aligned_to_its_anchor_and_coalesces_catch_up() {
        let now = utc(2026, 12, 15, 8, 0, 0);
        let every = Timing::Every { every_seconds: 60 };
        let first = every.first_after(now, now).unwrap();
        assert_eq!(first, now + 60_000);
        // Downtime of 190s: latest due is anchor + 180s, next future is anchor + 240s.
        let later = now + 190_000;
        assert_eq!(every.latest_at_or_before(later, now, first), Some(now + 180_000));
        assert_eq!(every.next_after(later, now, first), Some(now + 240_000));
    }

    #[test]
    fn daily_and_weekly_honour_zone_and_weekday() {
        // 2026-12-15 is a Tuesday. 08:00 +08:00 = 00:00 UTC.
        let now = utc(2026, 12, 15, 1, 0, 0);
        let daily = Timing::Daily { time: "08:00".into(), time_zone: "Asia/Shanghai".into() };
        let next = daily.first_after(now, now).unwrap();
        assert_eq!(next, utc(2026, 12, 16, 0, 0, 0));

        let weekly = Timing::Weekly {
            time: "08:00".into(),
            time_zone: "Asia/Shanghai".into(),
            weekdays: vec![1, 3], // Monday, Wednesday
        };
        let next = weekly.first_after(now, now).unwrap();
        assert_eq!(next, utc(2026, 12, 16, 0, 0, 0)); // Wednesday 08:00 +08
    }

    #[test]
    fn cron_uses_vixie_day_matching_and_steps() {
        let now = utc(2026, 12, 15, 8, 0, 30);
        let cron = Timing::Cron { expression: "*/15 9 * * *".into(), time_zone: "UTC".into() };
        let next = cron.first_after(now, now).unwrap();
        assert_eq!(next, utc(2026, 12, 15, 9, 0, 0));
        let after = cron.next_after(utc(2026, 12, 15, 9, 0, 0), 0, 0).unwrap();
        assert_eq!(after, utc(2026, 12, 15, 9, 15, 0));

        // Both DOM and DOW restricted: either may match (Vixie OR).
        let spec = CronSpec::parse("0 9 15 * 1").unwrap();
        // 2026-12-15 is Tuesday (day 15 matches DOM); 2026-12-21 is Monday.
        let from = utc(2026, 12, 15, 8, 59, 0);
        assert_eq!(spec.next_after(from, 0), Some(utc(2026, 12, 15, 9, 0, 0)));
        assert_eq!(spec.next_after(utc(2026, 12, 15, 9, 0, 0), 0), Some(utc(2026, 12, 21, 9, 0, 0)));
    }

    #[test]
    fn rrule_daily_count_until_and_weekly_byday() {
        let spec = RRuleSpec::parse(
            "DTSTART:20261215T090000Z\nRRULE:FREQ=DAILY;INTERVAL=2;COUNT=3",
        )
        .unwrap();
        let base = utc(2026, 12, 15, 9, 0, 0);
        assert_eq!(spec.next_after(base - 1), Some(base));
        assert_eq!(spec.next_after(base), Some(base + 2 * 86_400_000));
        assert_eq!(spec.next_after(base + 2 * 86_400_000), Some(base + 4 * 86_400_000));
        assert_eq!(spec.next_after(base + 4 * 86_400_000), None);

        let weekly = RRuleSpec::parse(
            "DTSTART;TZID=UTC:20261215T090000\nRRULE:FREQ=WEEKLY;BYDAY=MO,WE;UNTIL=20261231T000000Z",
        )
        .unwrap();
        let after = weekly.next_after(utc(2026, 12, 16, 9, 0, 0)).unwrap();
        assert_eq!(after, utc(2026, 12, 21, 9, 0, 0));
    }

    #[test]
    fn rrule_rejects_parts_the_engine_does_not_honour() {
        let base = "DTSTART:20261215T090000Z\nRRULE:";
        for bad in [
            "FREQ=DAILY;BYMONTHDAY=1",
            "FREQ=DAILY;BYDAY=MO",
            "FREQ=WEEKLY;BYMONTHDAY=1",
            "FREQ=WEEKLY;BYDAY=1MO",
            "FREQ=DAILY;BYSECOND=0",
            "FREQ=DAILY;BYYEARDAY=1",
            "FREQ=YEARLY;BYWEEKNO=1",
        ] {
            let rejected = match RRuleSpec::parse(&format!("{base}{bad}")) {
                Err(_) => true,
                Ok(spec) => spec.validate_shape().is_err(),
            };
            assert!(rejected, "{bad} must be rejected");
        }
    }

    #[test]
    fn rrule_non_ascii_dtstart_and_byday_are_rejected_without_panicking() {
        // P1 regression (security audit C3): 15 bytes with a 2-byte char at
        // offset 8 sliced &body[8..9] mid-codepoint.
        let body = "DTSTART:2026121\u{00e9}123456\nRRULE:FREQ=DAILY";
        let res = std::panic::catch_unwind(|| RRuleSpec::parse(body));
        assert!(res.is_ok(), "non-ASCII DTSTART panicked");
        assert!(res.unwrap().is_err(), "non-ASCII DTSTART must be rejected");

        // P1 regression (security audit C4): split_at(len - 2) landed inside
        // the last multibyte character of a BYDAY token.
        let byday = "DTSTART:20261215T090000Z\nRRULE:FREQ=WEEKLY;BYDAY=\u{661f}\u{671f}\u{4e00}";
        let res = std::panic::catch_unwind(|| RRuleSpec::parse(byday));
        assert!(res.is_ok(), "non-ASCII BYDAY panicked");
        assert!(res.unwrap().is_err(), "non-ASCII BYDAY must be rejected");

        // The same code path through UNTIL must reject safely too.
        let until = "DTSTART:20261215T090000Z\nRRULE:FREQ=DAILY;UNTIL=2026121\u{00e9}123456Z";
        let res = std::panic::catch_unwind(|| RRuleSpec::parse(until));
        assert!(res.is_ok(), "non-ASCII UNTIL panicked");
        assert!(res.unwrap().is_err(), "non-ASCII UNTIL must be rejected");
    }

    #[test]
    fn rrule_rejects_floating_and_secondly() {
        assert!(RRuleSpec::parse("DTSTART:20261215T090000\nRRULE:FREQ=DAILY").is_err());
        assert!(RRuleSpec::parse("DTSTART:20261215T090000Z\nRRULE:FREQ=SECONDLY").is_err());
        assert!(RRuleSpec::parse("DTSTART:20261215T090000Z\nRRULE:FREQ=DAILY;COUNT=3;UNTIL=20261231T000000Z").is_err());
    }
}
