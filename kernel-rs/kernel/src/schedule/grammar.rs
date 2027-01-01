pub const MIN_MINUTES: u64 = 5;
pub const MAX_MINUTES: u64 = 24 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schedule {
    Every { minutes: u64 },
    Daily { minute_of_day: u64 },
}

pub(crate) enum ScheduleError {
    Invalid,
    TooOften,
    TooRare,
    DailyInvalid,
}

impl ScheduleError {
    pub(crate) fn diagnostic(self, name: &str, text: &str) -> (&'static str, String) {
        match self {
            Self::Invalid => (
                "schedule.invalid",
                format!(
                    r#"Action {name} has an invalid schedule. Declare "every" with minutes or hours, such as "15m" or "6h", or "daily" with a UTC time, such as "02:00"."#
                ),
            ),
            Self::TooOften => (
                "schedule.too-often",
                format!(r#"Action {name} runs every {text}, more often than every 5 minutes. Use "5m" or longer."#),
            ),
            Self::TooRare => (
                "schedule.too-rare",
                format!(
                    r#"Action {name} runs every {text}, less often than once a day. Use "daily" or a period of 24 hours or less."#
                ),
            ),
            Self::DailyInvalid => (
                "schedule.daily-invalid",
                format!("Action {name} has an invalid daily time. Use HH:MM in UTC, from 00:00 to 23:59."),
            ),
        }
    }
}

pub(crate) fn schedule(key: &str, text: &str) -> Result<Schedule, ScheduleError> {
    use ScheduleError::*;
    match key {
        "every" => {
            let (digits, multiplier) = match text.as_bytes().last() {
                Some(b'm') => (&text[..text.len() - 1], 1),
                Some(b'h') => (&text[..text.len() - 1], 60),
                _ => return Err(Invalid),
            };
            if !(1..=5).contains(&digits.len())
                || digits.starts_with('0')
                || !digits.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(Invalid);
            }
            let minutes = digits.parse::<u64>().map_err(|_| Invalid)? * multiplier;
            match minutes {
                ..MIN_MINUTES => Err(TooOften),
                MIN_MINUTES..=MAX_MINUTES => Ok(Schedule::Every { minutes }),
                _ => Err(TooRare),
            }
        }
        "daily" => {
            let (hours, minutes) = text.split_once(':').ok_or(DailyInvalid)?;
            if hours.len() != 2 || minutes.len() != 2 {
                return Err(DailyInvalid);
            }
            let hour = number(hours).filter(|hour| *hour < 24).ok_or(DailyInvalid)?;
            let minute = number(minutes).filter(|minute| *minute < 60).ok_or(DailyInvalid)?;
            Ok(Schedule::Daily { minute_of_day: u64::from(hour) * 60 + u64::from(minute) })
        }
        _ => Err(Invalid),
    }
}

const FIELDS: [(u8, u8); 5] = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 7)];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CronFields {
    pub(crate) text: String,
    pub(crate) masks: [u64; 5],
    pub(crate) both_days_restricted: bool,
}

impl CronFields {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        if text.len() > 128 || !text.is_ascii() {
            return None;
        }
        let fields: Vec<_> = text.split_ascii_whitespace().collect();
        if fields.len() != FIELDS.len() {
            return None;
        }
        let mut masks = [0; 5];
        for (index, (field, (min, max))) in fields.iter().zip(FIELDS).enumerate() {
            masks[index] = field_mask(field, min, max)?;
        }
        if masks[4] & (1 << 7) != 0 {
            masks[4] |= 1;
        }
        Some(Self {
            text: fields.join(" "),
            masks,
            both_days_restricted: !fields[2].starts_with('*') && !fields[4].starts_with('*'),
        })
    }
}

fn number(value: &str) -> Option<u8> {
    if !(1..=2).contains(&value.len()) || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn field_mask(field: &str, min: u8, max: u8) -> Option<u64> {
    let mut mask = 0;
    for item in field.split(',') {
        let (base, step) = match item.split_once('/') {
            Some((base, step)) if base == "*" || base.contains('-') => (base, number(step)?),
            Some(_) => return None,
            None => (item, 1),
        };
        let (first, last) = match base {
            "*" => (min, max),
            _ => match base.split_once('-') {
                Some((first, last)) => (number(first)?, number(last)?),
                None => {
                    let value = number(base)?;
                    (value, value)
                }
            },
        };
        if first < min || last > max || first > last || step == 0 || step > max - min + 1 {
            return None;
        }
        for value in (first..=last).step_by(usize::from(step)) {
            mask |= 1 << value;
        }
    }
    Some(mask)
}
