//! The user-locale services the secondary windows need and no earlier unit provides (D-W8B6-9; unit W8-17c, contract `contracts/W8-17c.md`).
//!
//! C# gets all of these from the CLR (`CurrentCulture`, `DateTime.ToLocalTime`, `ToString("N0")`, `ToString("P1")`, `ToString("g")`, `ToString("T")`); Rust has no
//! culture, so the three consumers (`DiagnosticsPresenter::build`, `ListDialogContent::for_batch_review`, the Recovery window) take the traits of `pr_app` and this file
//! implements them over the Windows user locale (`GetLocaleInfoEx`, `GetNumberFormatEx`, `GetDateFormatEx`, `GetTimeFormatEx`, `SystemTimeToTzSpecificLocalTime`; every
//! `unsafe` call lives here with a `// SAFETY:` comment). Nothing here is used on a hot path.
use pr_app::presenters::recovery_presentation::RecoveryTimeFormatter;
use pr_app::presenters::secondary::NumberFormatting;
use pr_core::time::DateTimeUtc;
use pr_l10n::template::NumberCulture;
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Globalization::*;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::core::PCWSTR;

/// .NET ticks between 0001-01-01 and 1601-01-01 (the FILETIME epoch).
const FILETIME_EPOCH_TICKS: i64 = 504_911_232_000_000_000;
const LOCALE_CAPACITY: usize = 85;
fn locale_name() -> [u16; LOCALE_CAPACITY] {
    let mut locale = [0u16; LOCALE_CAPACITY];
    // SAFETY: locale is a live 85-u16 output buffer, the documented maximum size for a locale name.
    let length = unsafe { GetUserDefaultLocaleName(&mut locale) };
    if length > 1 { locale } else { [0; LOCALE_CAPACITY] }
}
fn query_locale(kind: u32) -> Option<String> {
    query_locale_of(&locale_name(), kind)
}
/// A NUL-terminated UTF-16 locale name (`"fr-FR"`), for the `*_of` helpers that take an explicit locale instead of the user default.
fn locale_of(name: &str) -> [u16; LOCALE_CAPACITY] {
    let mut locale = [0u16; LOCALE_CAPACITY];
    for (slot, unit) in locale.iter_mut().take(LOCALE_CAPACITY - 1).zip(name.encode_utf16()) {
        *slot = unit;
    }
    locale
}
fn query_locale_of(locale: &[u16; LOCALE_CAPACITY], kind: u32) -> Option<String> {
    let mut buf = [0u16; 128];
    if locale[0] == 0 {
        return None;
    }
    // SAFETY: locale is NUL-terminated and live; buf is a writable 128-u16 buffer and the returned length bounds the read.
    let n = unsafe { GetLocaleInfoEx(PCWSTR(locale.as_ptr()), kind, Some(&mut buf)) };
    (n > 1).then(|| String::from_utf16_lossy(&buf[..(n - 1) as usize]))
}
fn format_number(value: &str, digits: u32) -> String {
    format_number_of(&locale_name(), value, digits)
}
fn format_number_of(locale: &[u16; LOCALE_CAPACITY], value: &str, digits: u32) -> String {
    let dec = query_locale_of(locale, LOCALE_SDECIMAL).unwrap_or_else(|| ".".into());
    let sep = query_locale_of(locale, LOCALE_STHOUSAND).unwrap_or_default();
    let leading = query_locale_of(locale, LOCALE_ILZERO)
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1);
    let grouping = match query_locale_of(locale, LOCALE_SGROUPING).as_deref() {
        Some("3;2;0") => 32,
        Some("0") => 0,
        _ => 3,
    };
    let dec16: Vec<u16> = dec.encode_utf16().chain(std::iter::once(0)).collect();
    let sep16: Vec<u16> = sep.encode_utf16().chain(std::iter::once(0)).collect();
    let input: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let fmt = NUMBERFMTW {
        NumDigits: digits,
        LeadingZero: leading,
        Grouping: grouping,
        lpDecimalSep: windows::core::PWSTR(dec16.as_ptr() as *mut u16),
        lpThousandSep: windows::core::PWSTR(sep16.as_ptr() as *mut u16),
        NegativeOrder: 1,
    };
    let mut out = [0u16; 128];
    if locale[0] == 0 {
        return value.to_owned();
    }
    // SAFETY: input, separators and locale are live NUL-terminated buffers; out has 128 writable UTF-16 units and API return bounds output.
    let n = unsafe {
        GetNumberFormatEx(
            PCWSTR(locale.as_ptr()),
            0,
            PCWSTR(input.as_ptr()),
            Some(&fmt),
            Some(&mut out),
        )
    };
    if n > 1 {
        String::from_utf16_lossy(&out[..(n - 1) as usize])
    } else {
        value.to_owned()
    }
}

/// C# `CultureInfo.CurrentCulture.NumberFormat` of the user locale: what `ShellStartup::run` publishes with `pr_l10n::localizer::set_number_culture` (P-489). The values the
/// user changed in the Windows regional settings are honoured, as .NET does.
pub fn user_number_culture() -> NumberCulture {
    number_culture_of(&locale_name(), 0)
}

/// The number format of the locale `name` (BCP-47, e.g. `"de-DE"`) without the user's overrides (`LOCALE_NOUSEROVERRIDE`), so the answer does not depend on the machine
/// settings. A name Windows refuses gives the invariant culture.
pub fn number_culture_for_locale(name: &str) -> NumberCulture {
    number_culture_of(&locale_of(name), LOCALE_NOUSEROVERRIDE)
}

/// A field the OS does not answer, or answers empty (`LOCALE_SPOSITIVESIGN` in most locales), keeps its invariant value.
fn number_culture_of(locale: &[u16; LOCALE_CAPACITY], flags: u32) -> NumberCulture {
    let invariant = NumberCulture::invariant();
    let value = |kind: u32, fallback: String| query_locale_of(locale, kind | flags).unwrap_or(fallback);
    NumberCulture {
        negative_sign: value(LOCALE_SNEGATIVESIGN, invariant.negative_sign),
        positive_sign: value(LOCALE_SPOSITIVESIGN, invariant.positive_sign),
        decimal_separator: value(LOCALE_SDECIMAL, invariant.decimal_separator),
        nan_symbol: value(LOCALE_SNAN, invariant.nan_symbol),
        positive_infinity_symbol: value(LOCALE_SPOSINFINITY, invariant.positive_infinity_symbol),
        negative_infinity_symbol: value(LOCALE_SNEGINFINITY, invariant.negative_infinity_symbol),
    }
}

/// `NumberFormatting` over the user locale (`LOCALE_NAME_USER_DEFAULT`): `grouped_i64` = .NET `value.ToString("N0", culture)`, `grouped_f64` = `value.ToString("N1"...)`-style
/// with the rounding rule of the trait, `percent_one_decimal` = `string.Format(culture, "{0:P1}", ratio)`.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsNumberFormatting;

impl NumberFormatting for WindowsNumberFormatting {
    fn grouped_i64(&self, value: i64) -> String {
        format_number(&value.to_string(), 0)
    }

    fn grouped_f64(&self, value: f64) -> String {
        if !value.is_finite() {
            return value.to_string();
        }
        let rounded = if value >= 0.0 {
            (value + 0.5).floor()
        } else {
            (value - 0.5).ceil()
        };
        if rounded < i64::MIN as f64 || rounded > i64::MAX as f64 {
            value.to_string()
        } else {
            self.grouped_i64(rounded as i64)
        }
    }

    fn percent_one_decimal(&self, ratio: f64) -> String {
        percent_one_decimal_of(&locale_name(), ratio)
    }
}

/// `{ratio:P1}` for the locale `name` (a BCP-47 name such as `"fr-FR"`); the user-default locale is used by [`WindowsNumberFormatting`], tests pass explicit names.
pub fn percent_one_decimal_for_locale(name: &str, ratio: f64) -> String {
    percent_one_decimal_of(&locale_of(name), ratio)
}

/// The percent pattern comes from the OS (`LOCALE_IPOSITIVEPERCENT`: 0 `n %`, 1 `n%`, 2 `%n`, 3 `% n`), like .NET `NumberFormatInfo.PercentPositivePattern`; patterns
/// 0 and 3 use a plain U+0020 as .NET does (P-92 option A).
fn percent_one_decimal_of(locale: &[u16; LOCALE_CAPACITY], ratio: f64) -> String {
    let scaled = ratio * 100.0;
    if !scaled.is_finite() {
        return format!("{scaled}%");
    }
    let text = format!("{scaled:.1}");
    // `GetNumberFormatEx` drops the sign of "-0.0"; .NET keeps it (`-0.0%`), so format the magnitude and put the minus back.
    let number = match text.strip_prefix('-') {
        Some(magnitude) if magnitude == "0.0" => format!("-{}", format_number_of(locale, magnitude, 1)),
        _ => format_number_of(locale, &text, 1),
    };
    let symbol = query_locale_of(locale, LOCALE_SPERCENT).unwrap_or_else(|| "%".into());
    let pattern = query_locale_of(locale, LOCALE_IPOSITIVEPERCENT)
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1);
    match pattern {
        0 => format!("{number} {symbol}"),
        2 => format!("{symbol}{number}"),
        3 => format!("{symbol} {number}"),
        _ => format!("{number}{symbol}"),
    }
}

/// `RecoveryTimeFormatter` over the machine time zone and the user locale: C# `DateTime.SpecifyKind(utc, Utc).ToLocalTime().ToString("g", CurrentCulture)` (short date and
/// short time).
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsRecoveryTimeFormatter;

impl RecoveryTimeFormatter for WindowsRecoveryTimeFormatter {
    fn format_local_general(&self, utc: DateTimeUtc) -> String {
        // `DateTimeUtc` counts .NET ticks since 0001-01-01; a FILETIME counts 100 ns since 1601-01-01 (exe walkthrough 3: the Recovery window showed year 3626).
        let Some(filetime) = utc
            .ticks()
            .checked_sub(FILETIME_EPOCH_TICKS)
            .and_then(|ticks| u64::try_from(ticks).ok())
        else {
            return String::new();
        };
        let mut utc_time = SYSTEMTIME::default();
        // SAFETY: utc_time is a live writable SYSTEMTIME; filetime is a valid local scalar and the Win32 API validates its range.
        if unsafe { FileTimeToSystemTime((&filetime as *const u64).cast(), &mut utc_time) }.is_err() {
            return String::new();
        }
        let mut local = SYSTEMTIME::default();
        // SAFETY: both SYSTEMTIME values are live local structs; null time-zone selects the current machine zone.
        if unsafe { SystemTimeToTzSpecificLocalTime(None, &utc_time, &mut local) }.is_err() {
            return String::new();
        }
        let date = format_system_time(&local, true, false);
        let time = format_system_time(&local, false, false);
        if date.is_empty() || time.is_empty() {
            String::new()
        } else {
            format!("{date} {time}")
        }
    }
}

/// The digit-group separator of the .NET `N0` format for the user locale (`LOCALE_STHOUSAND`; an empty value for a locale without grouping).
pub fn group_separator() -> String {
    query_locale(LOCALE_STHOUSAND).unwrap_or_default()
}

/// C# `DateTime.Now.ToString("T", CurrentCulture)`: the current local time with the long time pattern of the user locale.
pub fn local_long_time_text() -> String {
    // SAFETY: the no-argument wrapper returns a fully initialized SYSTEMTIME by value.
    let now = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format_system_time(&now, false, true)
}

/// `seconds`: the long time pattern ("T"); otherwise the short one ("g" time, `TIME_NOSECONDS`). Ignored for dates.
fn format_system_time(value: &SYSTEMTIME, date: bool, seconds: bool) -> String {
    let locale = locale_name();
    let mut out = [0u16; 128];
    if locale[0] == 0 {
        return String::new();
    }
    // SAFETY: locale is NUL-terminated and live; value and out are live local buffers, and the returned length bounds the read.
    let n = unsafe {
        if date {
            GetDateFormatEx(
                PCWSTR(locale.as_ptr()),
                DATE_SHORTDATE,
                Some(value),
                None,
                Some(&mut out),
                None,
            )
        } else {
            GetTimeFormatEx(
                PCWSTR(locale.as_ptr()),
                if seconds { TIME_FORMAT_FLAGS(0) } else { TIME_NOSECONDS },
                Some(value),
                None,
                Some(&mut out),
            )
        }
    };
    if n > 1 {
        String::from_utf16_lossy(&out[..(n - 1) as usize])
    } else {
        String::new()
    }
}
