//! CMOS / MC146818 Real-Time Clock (RTC) wall-clock reader with BCD/24h decoding
//! and UTC / KST (+9h) Gregorian timezone conversion.

use core::sync::atomic::{AtomicI16, AtomicU8, Ordering};
use astralis_abi::SystemTime;

#[cfg(all(target_arch = "x86_64", target_os = "none"))]
use crate::io;

/// CMOS index/NMI register I/O port.
pub const CMOS_ADDRESS_PORT: u16 = 0x70;
/// CMOS data register I/O port.
pub const CMOS_DATA_PORT: u16 = 0x71;

/// UTC timezone offset in minutes (`+00:00`).
pub const TZ_UTC: i16 = 0;
/// Korea Standard Time (KST) offset in minutes (`+09:00` = `+540`).
pub const TZ_KST: i16 = 540;

pub const CMOS_REG_SECONDS: u8 = 0x00;
pub const CMOS_REG_MINUTES: u8 = 0x02;
pub const CMOS_REG_HOURS: u8 = 0x04;
pub const CMOS_REG_DAY: u8 = 0x07;
pub const CMOS_REG_MONTH: u8 = 0x08;
pub const CMOS_REG_YEAR: u8 = 0x09;
pub const CMOS_REG_STATUS_A: u8 = 0x0A;
pub const CMOS_REG_STATUS_B: u8 = 0x0B;
pub const DEFAULT_CENTURY_REG: u8 = 0x32;

static ACTIVE_TZ_MINUTES: AtomicI16 = AtomicI16::new(TZ_KST);
static CENTURY_REGISTER: AtomicU8 = AtomicU8::new(DEFAULT_CENTURY_REG);

/// Raw register snapshot read atomically from the CMOS RTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawRtcSnapshot {
    pub second: u8,
    pub minute: u8,
    pub hour: u8,
    pub day: u8,
    pub month: u8,
    pub year: u8,
    pub century: u8,
    pub status_b: u8,
}

/// Sets the global timezone offset in minutes used by [`read_system_time`] (default: KST `+540`).
pub fn set_timezone_offset(offset_minutes: i16) {
    ACTIVE_TZ_MINUTES.store(offset_minutes, Ordering::Relaxed);
}

/// Returns the currently configured timezone offset in minutes.
pub fn timezone_offset() -> i16 {
    ACTIVE_TZ_MINUTES.load(Ordering::Relaxed)
}

/// Configures the CMOS century register index (for example from ACPI FADT `century_register`).
pub fn set_century_register(reg: u8) {
    if reg != 0 {
        CENTURY_REGISTER.store(reg & 0x7F, Ordering::Relaxed);
    }
}

/// Converts a packed Binary-Coded Decimal (BCD) byte (e.g. `0x59`) into binary (`59`).
#[inline]
pub const fn bcd_to_bin(bcd: u8) -> u8 {
    (bcd & 0x0F) + ((bcd >> 4) * 10)
}

/// Converts a binary value (`0..=99`) into packed BCD.
#[inline]
pub const fn bin_to_bcd(bin: u8) -> u8 {
    ((bin / 10) << 4) | (bin % 10)
}

/// Returns `true` if `year` is a Gregorian leap year.
#[inline]
pub const fn is_leap_year(year: u16) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

/// Returns the number of calendar days in `(year, month)` (`month` in `1..=12`).
#[inline]
pub const fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Computes the Gregorian day of week (`0` = Sunday .. `6` = Saturday) via Sakamoto's algorithm.
#[inline]
pub const fn day_of_week(year: u16, month: u8, day: u8) -> u8 {
    const OFFSETS: [u16; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    if month < 1 || month > 12 {
        return 0;
    }
    let y = if month < 3 {
        year.saturating_sub(1)
    } else {
        year
    };
    let dow = (y + y / 4 - y / 100 + y / 400 + OFFSETS[(month - 1) as usize] + (day as u16)) % 7;
    dow as u8
}

/// Decodes a [`RawRtcSnapshot`] (assumed UTC in CMOS hardware) and applies `tz_offset_minutes`.
pub fn decode_raw_rtc(raw: RawRtcSnapshot, tz_offset_minutes: i16) -> SystemTime {
    let is_binary = (raw.status_b & 0x04) != 0;
    let is_24h = (raw.status_b & 0x02) != 0;

    let is_pm = (raw.hour & 0x80) != 0;
    let hour_raw = raw.hour & 0x7F;

    let decode = |v: u8| if is_binary { v } else { bcd_to_bin(v) };

    let second = decode(raw.second).min(59);
    let minute = decode(raw.minute).min(59);
    let mut hour = decode(hour_raw);

    if !is_24h {
        // 12-hour clock: 12 AM -> 0, 1..11 AM -> 1..11, 12 PM -> 12, 1..11 PM -> 13..23
        hour %= 12;
        if is_pm {
            hour += 12;
        }
    }
    hour = hour.min(23);

    let month = decode(raw.month).clamp(1, 12);
    let year_low = decode(raw.year) as u16;
    let century_dec = decode(raw.century) as u16;

    let year = if (19..=21).contains(&century_dec) {
        century_dec * 100 + year_low
    } else if year_low >= 70 {
        1900 + year_low
    } else {
        2000 + year_low
    };

    let max_day = days_in_month(year, month);
    let day = decode(raw.day).clamp(1, max_day);

    let utc = SystemTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
        weekday: day_of_week(year, month, day),
        tz_offset_minutes: TZ_UTC,
    };

    apply_tz_offset(utc, tz_offset_minutes)
}

/// Applies a signed timezone offset in minutes (e.g. `+540` for KST, `-480` for PST) to a UTC time.
pub fn apply_tz_offset(mut time: SystemTime, tz_offset_minutes: i16) -> SystemTime {
    let total_minutes = (time.hour as i32) * 60 + (time.minute as i32) + (tz_offset_minutes as i32);
    let day_delta = total_minutes.div_euclid(1440);
    let rem_minutes = total_minutes.rem_euclid(1440);

    time.hour = (rem_minutes / 60) as u8;
    time.minute = (rem_minutes % 60) as u8;

    let mut days_to_shift = day_delta;
    while days_to_shift > 0 {
        let dim = days_in_month(time.year, time.month);
        if time.day < dim {
            time.day += 1;
        } else {
            time.day = 1;
            if time.month < 12 {
                time.month += 1;
            } else {
                time.month = 1;
                time.year = time.year.saturating_add(1);
            }
        }
        days_to_shift -= 1;
    }

    while days_to_shift < 0 {
        if time.day > 1 {
            time.day -= 1;
        } else {
            if time.month > 1 {
                time.month -= 1;
            } else {
                time.month = 12;
                time.year = time.year.saturating_sub(1);
            }
            time.day = days_in_month(time.year, time.month);
        }
        days_to_shift += 1;
    }

    time.weekday = day_of_week(time.year, time.month, time.day);
    time.tz_offset_minutes = tz_offset_minutes;
    time
}

/// Reads a single CMOS register while keeping NMI enabled (bit 7 clear).
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
#[inline]
unsafe fn read_cmos_register(reg: u8) -> u8 {
    io::outb(CMOS_ADDRESS_PORT, reg & 0x7F);
    io::io_wait();
    io::inb(CMOS_DATA_PORT)
}

#[cfg(all(target_arch = "x86_64", target_os = "none"))]
#[inline]
unsafe fn rtc_update_in_progress() -> bool {
    (read_cmos_register(CMOS_REG_STATUS_A) & 0x80) != 0
}

#[cfg(all(target_arch = "x86_64", target_os = "none"))]
unsafe fn sample_raw_rtc(century_reg: u8) -> RawRtcSnapshot {
    RawRtcSnapshot {
        second: read_cmos_register(CMOS_REG_SECONDS),
        minute: read_cmos_register(CMOS_REG_MINUTES),
        hour: read_cmos_register(CMOS_REG_HOURS),
        day: read_cmos_register(CMOS_REG_DAY),
        month: read_cmos_register(CMOS_REG_MONTH),
        year: read_cmos_register(CMOS_REG_YEAR),
        century: if century_reg != 0 {
            read_cmos_register(century_reg)
        } else {
            0
        },
        status_b: read_cmos_register(CMOS_REG_STATUS_B),
    }
}

/// Reads the live hardware CMOS/RTC wall-clock time using the active timezone (default KST `+9h`).
pub fn read_system_time() -> SystemTime {
    read_system_time_with_tz(timezone_offset())
}

/// Reads the live hardware CMOS/RTC wall-clock time in UTC (`+00:00`).
pub fn read_utc_time() -> SystemTime {
    read_system_time_with_tz(TZ_UTC)
}

/// Reads the live hardware CMOS/RTC wall-clock time with an explicit timezone offset in minutes.
pub fn read_system_time_with_tz(tz_offset_minutes: i16) -> SystemTime {
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let mut fallback = SystemTime::default();
        fallback.tz_offset_minutes = TZ_UTC;
        return apply_tz_offset(fallback, tz_offset_minutes);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        let century_reg = CENTURY_REGISTER.load(Ordering::Relaxed);
        unsafe {
            // Wait for any ongoing RTC update cycle to finish (bounded so we never hang).
            for _ in 0..100_000 {
                if !rtc_update_in_progress() {
                    break;
                }
                io::cpu_pause();
            }

            let mut first = sample_raw_rtc(century_reg);
            // Double-read until two consecutive samples match (lock-free rollover protection).
            for _ in 0..16 {
                for _ in 0..100_000 {
                    if !rtc_update_in_progress() {
                        break;
                    }
                    io::cpu_pause();
                }
                let second = sample_raw_rtc(century_reg);
                if first == second {
                    break;
                }
                first = second;
            }

            // Guard against absent/floating CMOS hardware returning all 0xFF.
            if first.month == 0xFF && first.day == 0xFF && first.year == 0xFF {
                let mut fallback = SystemTime::default();
                fallback.tz_offset_minutes = TZ_UTC;
                return apply_tz_offset(fallback, tz_offset_minutes);
            }

            decode_raw_rtc(first, tz_offset_minutes)
        }
    }
}
