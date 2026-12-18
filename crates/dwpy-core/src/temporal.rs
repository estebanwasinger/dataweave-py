//! Parsed temporal values. Text and tagged JSON are boundary representations.
use crate::{DwError, DwMap, DwValue};
use chrono::format::{parse, Parsed, StrftimeItems};
use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Timelike};

#[derive(Debug, Clone)]
pub struct DwDate {
    pub value: NaiveDate,
    pub metadata: DwMap,
}

impl From<NaiveDate> for DwDate {
    fn from(value: NaiveDate) -> Self {
        Self {
            value,
            metadata: DwMap::new(),
        }
    }
}

impl std::ops::Deref for DwDate {
    type Target = NaiveDate;

    fn deref(&self) -> &Self::Target {
        &self.value
    }
}

impl PartialEq for DwDate {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl DwDate {
    pub(crate) fn writer_text(&self) -> String {
        if let Some(format) = self.metadata.get("format") {
            if let Ok(DwValue::String(text)) = crate::builtins::to_string_with_options(
                &DwValue::Date(self.clone()),
                Some(format),
                self.metadata.get("locale"),
                None,
            ) {
                return text;
            }
        }
        self.value.format("%Y-%m-%d").to_string()
    }
}

/// Convert common Java DateTimeFormatter calendar patterns into Chrono's
/// format syntax. Quoted literals are preserved, including escaped apostrophes.
struct CalendarPattern {
    format: String,
    validation: String,
    year_of_era: bool,
}

fn calendar_pattern(pattern: &str) -> Option<CalendarPattern> {
    let mut result = String::new();
    let mut validation = String::from("^");
    let mut year_of_era = false;
    let mut chars = pattern.chars().peekable();
    let mut literal = false;
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            if chars.peek() == Some(&'\'') {
                chars.next();
                result.push('\'');
                validation.push('\'');
            } else {
                literal = !literal;
            }
        } else if literal || !ch.is_ascii_alphabetic() {
            if ch == '%' {
                result.push('%');
            }
            result.push(ch);
            validation.push_str(&regex::escape(&ch.to_string()));
        } else {
            let mut count = 1;
            while chars.peek() == Some(&ch) {
                chars.next();
                count += 1;
            }
            year_of_era |= ch == 'y';
            let (format, field_pattern) = match (ch, count) {
                ('y' | 'u', 1) => ("%-Y", r"(?P<year>[0-9]{1,4})"),
                ('y' | 'u', 2) => ("%y", r"(?P<year>[0-9]{2})"),
                ('y' | 'u', 4) => ("%Y", r"(?P<year>[0-9]{4})"),
                ('M' | 'L', 1) => ("%-m", r"(?P<month>[0-9]{1,2})"),
                ('M' | 'L', 2) => ("%m", r"(?P<month>[0-9]{2})"),
                ('M' | 'L', 3) => ("%b", r"[A-Za-z]{3}"),
                ('M' | 'L', 4) => ("%B", r"[A-Za-z]+"),
                ('d', 1) => ("%-d", r"(?P<day>[0-9]{1,2})"),
                ('d', 2) => ("%d", r"(?P<day>[0-9]{2})"),
                ('D', 1) => ("%-j", r"(?P<ordinal>[0-9]{1,3})"),
                ('D', 3) => ("%j", r"(?P<ordinal>[0-9]{3})"),
                ('E' | 'e' | 'c', 3) | ('E', 1 | 2) => ("%a", r"[A-Za-z]{3}"),
                ('E' | 'e' | 'c', 4) => ("%A", r"[A-Za-z]+"),
                _ => return None,
            };
            result.push_str(format);
            validation.push_str(field_pattern);
        }
    }
    validation.push('$');
    (!literal && !result.is_empty()).then_some(CalendarPattern {
        format: result,
        validation,
        year_of_era,
    })
}

pub(crate) fn format_calendar_date(date: NaiveDate, pattern: &str) -> Option<String> {
    Some(date.format(&calendar_pattern(pattern)?.format).to_string())
}

pub(crate) fn parse_calendar_date(text: &str, pattern: &str, mode: &str) -> Option<NaiveDate> {
    let pattern = calendar_pattern(pattern)?;
    let mode = mode.to_ascii_uppercase();
    if !matches!(mode.as_str(), "SMART" | "STRICT" | "LENIENT")
        || (mode == "STRICT" && pattern.year_of_era)
    {
        return None;
    }
    let regex = regex::Regex::new(&pattern.validation).ok()?;
    let matched = regex.captures(text)?;
    if mode == "LENIENT" {
        let year_text = matched.name("year")?.as_str();
        let mut year: i32 = year_text.parse().ok()?;
        if pattern.format.contains("%y") {
            year += 2000;
        }
        if let (Some(month), Some(day)) = (matched.name("month"), matched.name("day")) {
            let month = month.as_str().parse::<i32>().ok()? - 1;
            let day = day.as_str().parse::<i64>().ok()? - 1;
            return NaiveDate::from_ymd_opt(
                year.checked_add(month.div_euclid(12))?,
                (month.rem_euclid(12) + 1) as u32,
                1,
            )?
            .checked_add_signed(TimeDelta::days(day));
        }
        if let Some(ordinal) = matched.name("ordinal") {
            let days = ordinal.as_str().parse::<i64>().ok()? - 1;
            return NaiveDate::from_ymd_opt(year, 1, 1)?.checked_add_signed(TimeDelta::days(days));
        }
    }
    let mut parsed = Parsed::new();
    parse(&mut parsed, text, StrftimeItems::new(&pattern.format)).ok()?;
    // Java's reduced year uses 2000 as its base.
    if parsed.year().is_none() && parsed.year_div_100().is_none() {
        if let Some(year) = parsed.year_mod_100() {
            parsed.set_year(2000 + i64::from(year)).ok()?;
        }
    }
    if let Ok(date) = parsed.to_naive_date() {
        return Some(date);
    }
    if mode == "SMART" {
        let (year, month, day) = (parsed.year()?, parsed.month()?, parsed.day()?);
        // SMART resolves a day within 1..31 to the last day of a shorter month.
        if day <= 31 && NaiveDate::from_ymd_opt(year, month, day).is_none() {
            for candidate in (1..day).rev() {
                parsed.day = Some(candidate);
                if let Ok(date) = parsed.to_naive_date() {
                    return Some(date);
                }
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct DwLocalDateTime {
    pub value: NaiveDateTime,
    pub fractional_digits: usize,
}

#[derive(Debug, Clone)]
pub struct DwDateTime {
    pub value: DateTime<FixedOffset>,
    pub zone: Option<chrono_tz::Tz>,
    pub fractional_digits: usize,
    pub use_z: bool,
}

#[derive(Debug, Clone)]
pub struct DwLocalTime {
    pub value: NaiveTime,
    pub fractional_digits: usize,
}

#[derive(Debug, Clone)]
pub struct DwTime {
    pub value: NaiveTime,
    pub offset: FixedOffset,
    pub fractional_digits: usize,
    pub use_z: bool,
}

fn precision(text: &str) -> usize {
    text.split_once('.').map_or(0, |(_, tail)| {
        tail.chars().take_while(char::is_ascii_digit).count().min(9)
    })
}

fn time_text(value: NaiveTime, digits: usize) -> String {
    let mut text = value.format("%H:%M:%S").to_string();
    if digits > 0 {
        let fraction = format!("{:09}", value.nanosecond() % 1_000_000_000);
        text.push('.');
        text.push_str(&fraction[..digits.min(9)]);
    }
    text
}

fn offset_text(offset: FixedOffset, use_z: bool) -> String {
    if use_z && offset.local_minus_utc() == 0 {
        "Z".into()
    } else {
        offset.to_string()
    }
}

impl DwValue {
    pub fn parse_temporal(text: &str) -> Result<Self, DwError> {
        let invalid = || DwError::Parse(format!("invalid temporal value '{text}'"));
        if text == "Z" || ((text.starts_with('+') || text.starts_with('-')) && text.len() == 6) {
            let offset = if text == "Z" {
                FixedOffset::east_opt(0).unwrap()
            } else {
                text.parse::<FixedOffset>().map_err(|_| invalid())?
            };
            return Ok(Self::TimeZone(offset));
        }
        if text.contains('T') {
            if let Ok(value) = DateTime::parse_from_rfc3339(text) {
                return Ok(Self::DateTime(DwDateTime {
                    value,
                    zone: None,
                    fractional_digits: precision(text),
                    use_z: text.ends_with('Z'),
                }));
            }
            let value = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
                .map_err(|_| invalid())?;
            return Ok(Self::LocalDateTime(DwLocalDateTime {
                value,
                fractional_digits: precision(text),
            }));
        }
        if text.contains(':') {
            let split = text
                .char_indices()
                .skip(1)
                .find(|(_, ch)| matches!(ch, '+' | '-' | 'Z'))
                .map(|(index, _)| index);
            let (clock, zone) =
                split.map_or((text, None), |index| (&text[..index], Some(&text[index..])));
            let value = NaiveTime::parse_from_str(clock, "%H:%M:%S%.f")
                .or_else(|_| NaiveTime::parse_from_str(clock, "%H:%M"))
                .map_err(|_| invalid())?;
            let fractional_digits = precision(clock);
            if let Some(zone) = zone {
                let offset = if zone == "Z" {
                    FixedOffset::east_opt(0).unwrap()
                } else {
                    zone.parse::<FixedOffset>().map_err(|_| invalid())?
                };
                return Ok(Self::Time(DwTime {
                    value,
                    offset,
                    fractional_digits,
                    use_z: zone == "Z",
                }));
            }
            return Ok(Self::LocalTime(DwLocalTime {
                value,
                fractional_digits,
            }));
        }
        NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .map(|date| Self::Date(date.into()))
            .map_err(|_| invalid())
    }

    pub fn temporal_text(&self) -> Option<String> {
        Some(match self {
            Self::TimeZone(offset) => offset_text(*offset, true),
            Self::Date(date) => date.format("%Y-%m-%d").to_string(),
            Self::LocalDateTime(value) => format!(
                "{}T{}",
                value.value.date().format("%Y-%m-%d"),
                time_text(value.value.time(), value.fractional_digits)
            ),
            Self::DateTime(value) => format!(
                "{}T{}{}",
                value.value.date_naive().format("%Y-%m-%d"),
                time_text(value.value.time(), value.fractional_digits),
                offset_text(*value.value.offset(), value.use_z)
            ),
            Self::LocalTime(value) => time_text(value.value, value.fractional_digits),
            Self::Time(value) => format!(
                "{}{}",
                time_text(value.value, value.fractional_digits),
                offset_text(value.offset, value.use_z)
            ),
            _ => return None,
        })
    }

    pub fn temporal_type_name(&self) -> Option<&'static str> {
        match self {
            Self::TimeZone(_) => Some("TimeZone"),
            Self::Date(_) => Some("Date"),
            Self::LocalDateTime(_) => Some("LocalDateTime"),
            Self::DateTime(_) => Some("DateTime"),
            Self::LocalTime(_) => Some("LocalTime"),
            Self::Time(_) => Some("Time"),
            Self::Period(_) => Some("Period"),
            _ => None,
        }
    }
}

impl PartialEq for DwLocalDateTime {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}
impl PartialEq for DwDateTime {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}
impl PartialEq for DwLocalTime {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}
impl PartialEq for DwTime {
    fn eq(&self, other: &Self) -> bool {
        (
            self.value.num_seconds_from_midnight() as i64 - self.offset.local_minus_utc() as i64,
            self.value.nanosecond(),
        ) == (
            other.value.num_seconds_from_midnight() as i64 - other.offset.local_minus_utc() as i64,
            other.value.nanosecond(),
        )
    }
}
