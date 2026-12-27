//! Local wall-clock time for the menu's clock and the "last played" dates, written the way the
//! system (or the browser) writes them: its 12 or 24 hours, and its order of day and month.

use rune::{Cx, DateFieldFormat, HourCycle};
use std::cell::Cell;

#[derive(Clone, Copy)]
struct Style {
    full: bool,
    date: DateFieldFormat,
}

thread_local! {
    static STYLE: Cell<Option<Style>> = const { Cell::new(None) };
}

/// Each view says how the system writes times, so a change there shows at once.
pub(crate) fn follow<S>(cx: &Cx<S>) {
    let full = hours(cx) == HourCycle::H24;
    let date = match STYLE.get() {
        // The region is asked for once: it changes with a new login.
        Some(style) => style.date,
        None => DateFieldFormat::from_locale(
            &region().unwrap_or_else(|| cx.locale().unwrap_or("en-US").to_owned()),
        ),
    };
    STYLE.set(Some(Style { full, date }));
}

#[cfg(not(test))]
fn hours<S>(cx: &Cx<S>) -> HourCycle {
    cx.system_hour_cycle()
}

#[cfg(test)]
fn hours<S>(_: &Cx<S>) -> HourCycle {
    if FULL.get() {
        HourCycle::H24
    } else {
        HourCycle::H12
    }
}

fn style() -> Style {
    STYLE.get().unwrap_or(Style {
        full: false,
        date: DateFieldFormat::from_locale("en-US"),
    })
}

/// The system's region, which macOS keeps apart from its languages.
#[cfg(all(target_os = "macos", not(test)))]
fn region() -> Option<String> {
    use std::ffi::{CStr, c_char, c_void};
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFLocaleCopyCurrent() -> *const c_void;
        fn CFLocaleGetIdentifier(locale: *const c_void) -> *const c_void;
        fn CFStringGetCString(s: *const c_void, to: *mut c_char, len: isize, code: u32) -> u8;
        fn CFRelease(object: *const c_void);
    }
    const UTF8: u32 = 0x0800_0100;
    let mut name = [0 as c_char; 64];
    // SAFETY: the identifier belongs to the locale, which is released after the copy; the
    // buffer's length is passed along, and a success leaves it terminated.
    unsafe {
        let locale = CFLocaleCopyCurrent();
        if locale.is_null() {
            return None;
        }
        let copied = CFStringGetCString(
            CFLocaleGetIdentifier(locale),
            name.as_mut_ptr(),
            name.len() as isize,
            UTF8,
        );
        CFRelease(locale);
        if copied == 0 {
            return None;
        }
        let name = CStr::from_ptr(name.as_ptr()).to_str().ok()?;
        // "en_GB@calendar=…"
        Some(name.split('@').next()?.replace('_', "-"))
    }
}

/// Tests write dates the same way on every computer.
#[cfg(test)]
fn region() -> Option<String> {
    Some("en-US".into())
}

#[cfg(not(any(target_os = "macos", test)))]
fn region() -> Option<String> {
    None
}

pub(crate) struct Now {
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    weekday: u32,
    year: u32,
    month: u32,
    day: u32,
}

impl Now {
    pub fn day_label(&self) -> String {
        let name = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][self.weekday as usize % 7];
        format!("{name} {}", self.numbers(style().date))
    }

    /// "12/21" or "21.12": the system's short date without its year.
    fn numbers(&self, format: DateFieldFormat) -> String {
        let all = format.format_ymd(2000, self.month as u8, self.day as u8);
        all.replacen("2000", "", 1)
            .trim_matches(|c: char| !c.is_ascii_digit())
            .to_owned()
    }

    /// "2:05 PM", or "14:05" where the system shows 24 hours.
    pub fn time(&self) -> String {
        if style().full {
            return format!("{}:{:02}", self.hour, self.minute);
        }
        let half = if self.hour < 12 { "AM" } else { "PM" };
        format!("{}:{:02} {half}", (self.hour + 11) % 12 + 1, self.minute)
    }
}

pub(crate) fn now() -> Now {
    #[cfg(test)]
    if let Some(seconds) = FIXED.get() {
        return utc(seconds);
    }
    // Rune's clock: the system's natively, the page's `Date.now()` in a browser.
    let seconds = rune::time::SystemTime::now()
        .duration_since(rune::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_secs());
    local(seconds)
}

/// "2026-12-19 14-05-09", now and local: a file name that sorts by time.
pub fn file_stamp() -> String {
    let now = now();
    format!(
        "{}-{:02}-{:02} {:02}-{:02}-{:02}",
        now.year, now.month, now.day, now.hour, now.minute, now.second
    )
}

/// "Dec 19", or "19 Dec" where the day comes first, for a Unix time.
pub(crate) fn date(seconds: u64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let time = local(seconds);
    let month = MONTHS[(time.month as usize + 11) % 12];
    if style().date.order() == rune::DateOrder::Dmy {
        format!("{} {month}", time.day)
    } else {
        format!("{month} {}", time.day)
    }
}

/// "Dec 19, 2:05 PM", or as the system writes it, for a Unix time, local.
pub(crate) fn stamp(seconds: u64) -> String {
    format!("{}, {}", date(seconds), local(seconds).time())
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
fn local(seconds: u64) -> Now {
    let time = libc::time_t::try_from(seconds).unwrap_or_default();
    // SAFETY: `localtime_r` writes only into `tm`, which outlives the call.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the call.
    if unsafe { libc::localtime_r(&time, &mut tm) }.is_null() {
        return utc(seconds);
    }
    let field = |value: libc::c_int| u32::try_from(value).unwrap_or_default();
    Now {
        hour: field(tm.tm_hour),
        minute: field(tm.tm_min),
        second: field(tm.tm_sec),
        weekday: field(tm.tm_wday),
        year: field(tm.tm_year) + 1900,
        month: field(tm.tm_mon) + 1,
        day: field(tm.tm_mday),
    }
}

/// The browser's time zone (Rune reads the page's offset at that instant).
#[cfg(target_arch = "wasm32")]
fn local(seconds: u64) -> Now {
    let ms = i64::try_from(seconds)
        .unwrap_or_default()
        .saturating_mul(1000);
    let offset = i64::from(rune::LocalTime::at(ms).offset);
    utc(u64::try_from(i64::try_from(seconds).unwrap_or_default() + offset).unwrap_or_default())
}

#[cfg(not(any(unix, target_arch = "wasm32")))]
fn local(seconds: u64) -> Now {
    utc(seconds)
}

/// UTC from days since the epoch (the civil-from-days algorithm).
fn utc(seconds: u64) -> Now {
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    Now {
        hour: (rest / 3600) as u32,
        minute: (rest / 60 % 60) as u32,
        second: (rest % 60) as u32,
        weekday: ((days + 4).rem_euclid(7)) as u32,
        year: (yoe + era * 400 + i64::from(month <= 2)) as u32,
        month,
        day,
    }
}

#[cfg(test)]
thread_local! {
    /// The clock of a test's computer.
    pub(crate) static FULL: Cell<bool> = const { Cell::new(false) };
    /// The time a test's clock shows (UTC).
    pub(crate) static FIXED: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Whether the system shows 24 hours.
pub(crate) fn full() -> bool {
    style().full
}

#[cfg(test)]
mod tests {
    use rune::DateFieldFormat;

    #[test]
    fn dates_follow_the_region() {
        let day = super::utc(1_797_724_800 + 86_400);
        for (region, shown) in [
            ("en-US", "12/21"),
            ("en-GB", "21/12"),
            ("de-DE", "21.12"),
            ("ja-JP", "12/21"),
        ] {
            let format = DateFieldFormat::from_locale(region);
            assert_eq!(day.numbers(format), shown, "{region}");
        }
    }

    #[test]
    fn utc_dates() {
        // 2026-12-20 is a Sunday.
        let time = super::utc(1_797_724_800 + 3_600 * 13 + 60 * 5);
        assert_eq!((time.month, time.day, time.weekday), (12, 20, 0));
        assert_eq!((time.hour, time.minute), (13, 5));
        super::FIXED.set(Some(1_797_724_800 + 3_600 * 13 + 60 * 5 + 9));
        assert_eq!(super::file_stamp(), "2026-12-20 13-05-09");
        super::FIXED.set(None);
    }
}
