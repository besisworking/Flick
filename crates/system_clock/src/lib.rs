//! Часы для программ Flick: одна реализация для интерпретатора и машинного кода.
//!
//! - **Монотонное время** (`Clock.Nanoseconds`) только растёт и не зависит от часов системы:
//!   им меряют промежутки.
//! - **Время от 1970 года** (`Clock.UnixNanoseconds`) — настоящая дата по UTC; пользователь
//!   или сеть могут перевести часы, поэтому промежутки им не меряют.
//! - **Сдвиг местного времени** (`Clock.LocalOffsetSeconds`) — на сколько секунд местное
//!   время впереди UTC сейчас, с летним временем.

use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Что читается с часов. Номер — для машинного кода (`number`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClockReading {
    /// Монотонные наносекунды от первого обращения к часам (`uint64`).
    Monotonic,
    /// Наносекунды от 1970-01-01 00:00 UTC (`int64`, до 1970 — меньше нуля).
    Unix,
    /// Сдвиг местного времени от UTC в секундах (`int32`).
    LocalOffset,
}

impl ClockReading {
    pub fn number(self) -> u8 {
        match self {
            ClockReading::Monotonic => 0,
            ClockReading::Unix => 1,
            ClockReading::LocalOffset => 2,
        }
    }

    pub fn of_number(number: u8) -> Option<ClockReading> {
        match number {
            0 => Some(ClockReading::Monotonic),
            1 => Some(ClockReading::Unix),
            2 => Some(ClockReading::LocalOffset),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ClockReading::Monotonic => "monotonic",
            ClockReading::Unix => "unix",
            ClockReading::LocalOffset => "local_offset",
        }
    }

    /// Показание часов; у `Monotonic` — биты `uint64`.
    pub fn read(self) -> i64 {
        match self {
            ClockReading::Monotonic => monotonic_nanoseconds() as i64,
            ClockReading::Unix => unix_nanoseconds(),
            ClockReading::LocalOffset => i64::from(local_offset_seconds()),
        }
    }
}

/// Монотонные наносекунды от первого обращения к часам.
pub fn monotonic_nanoseconds() -> u64 {
    static STARTED: OnceLock<Instant> = OnceLock::new();
    STARTED.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// Наносекунды от 1970-01-01 00:00 UTC; до 1970 — меньше нуля. `int64` хватает до 2262 года.
pub fn unix_nanoseconds() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_nanos()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_nanos()).map_or(i64::MIN, |value| -value),
    }
}

/// На сколько секунд местное время впереди UTC сейчас (Москва — 10800). Если система не
/// знает пояса — 0.
pub fn local_offset_seconds() -> i32 {
    platform::local_offset_seconds()
}

#[cfg(any(windows, flick_check_windows))]
mod platform {
    #[repr(C)]
    struct SystemTimeParts {
        parts: [u16; 8],
    }

    #[repr(C)]
    struct TimeZoneInformation {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SystemTimeParts,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SystemTimeParts,
        daylight_bias: i32,
    }

    const TIME_ZONE_ID_INVALID: u32 = 0xFFFF_FFFF;
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTimeZoneInformation(information: *mut TimeZoneInformation) -> u32;
    }

    pub(super) fn local_offset_seconds() -> i32 {
        let mut information = TimeZoneInformation {
            bias: 0,
            standard_name: [0; 32],
            standard_date: SystemTimeParts { parts: [0; 8] },
            standard_bias: 0,
            daylight_name: [0; 32],
            daylight_date: SystemTimeParts { parts: [0; 8] },
            daylight_bias: 0,
        };
        // SAFETY: функция заполняет переданную структуру нужного размера и больше её не
        // трогает.
        let zone = unsafe { GetTimeZoneInformation(&mut information) };
        if zone == TIME_ZONE_ID_INVALID {
            return 0;
        }
        // Windows хранит «UTC = местное + bias» в минутах.
        let extra = if zone == TIME_ZONE_ID_DAYLIGHT {
            information.daylight_bias
        } else {
            information.standard_bias
        };
        -(information.bias + extra) * 60
    }
}

#[cfg(not(any(windows, flick_check_windows)))]
mod platform {
    use std::ffi::{c_char, c_int, c_long};

    /// `struct tm` библиотеки C (glibc и musl): девять целых, затем сдвиг и имя пояса.
    #[repr(C)]
    struct CalendarTime {
        second: c_int,
        minute: c_int,
        hour: c_int,
        day: c_int,
        month: c_int,
        year: c_int,
        weekday: c_int,
        year_day: c_int,
        is_daylight: c_int,
        offset: c_long,
        zone: *const c_char,
    }

    unsafe extern "C" {
        fn tzset();
        fn time(out: *mut i64) -> i64;
        fn localtime_r(time: *const i64, result: *mut CalendarTime) -> *mut CalendarTime;
    }

    pub(super) fn local_offset_seconds() -> i32 {
        let mut calendar = CalendarTime {
            second: 0,
            minute: 0,
            hour: 0,
            day: 0,
            month: 0,
            year: 0,
            weekday: 0,
            year_day: 0,
            is_daylight: 0,
            offset: 0,
            zone: std::ptr::null(),
        };
        // SAFETY: `tzset` читает пояс системы; `time` с пустым указателем только возвращает
        // время; `localtime_r` заполняет переданную структуру и не хранит указатель.
        let filled = unsafe {
            tzset();
            let now = time(std::ptr::null_mut());
            localtime_r(&now, &mut calendar)
        };
        if filled.is_null() {
            return 0;
        }
        i32::try_from(calendar.offset).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings_have_numbers_both_ways() {
        for reading in [
            ClockReading::Monotonic,
            ClockReading::Unix,
            ClockReading::LocalOffset,
        ] {
            assert_eq!(ClockReading::of_number(reading.number()), Some(reading));
        }
        assert_eq!(ClockReading::of_number(3), None);
    }

    #[test]
    fn the_clocks_tell_plausible_times() {
        let first = monotonic_nanoseconds();
        assert!(monotonic_nanoseconds() >= first);
        // После 2026-01-01 и до 2200 года.
        let now = unix_nanoseconds();
        assert!(now > 1_767_225_600 * 1_000_000_000, "{now}");
        assert!(now < 7_258_118_400 * 1_000_000_000, "{now}");
        let offset = local_offset_seconds();
        assert!((-14 * 3600..=14 * 3600).contains(&offset), "{offset}");
    }
}
