//! Typed document values, record identifiers, total ordering keys, and validation.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

use crate::error::{Result, VartaError};
use crate::field_map::FieldMap;
use crate::limits::Limits;

/// A finite 64-bit IEEE-754 floating-point number (`NaN` and `±Infinity` are forbidden).
/// `-0.0` is normalized to `+0.0` so equality, hashing, and total ordering are consistent.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FiniteF64(f64);

impl FiniteF64 {
    /// Constructs a [`FiniteF64`], rejecting `NaN` and infinite values.
    pub fn new(val: f64) -> Result<Self> {
        if !val.is_finite() {
            return Err(VartaError::type_error(
                "float value must be finite (NaN and Infinity are forbidden)",
            ));
        }
        let normalized = if val == 0.0 { 0.0 } else { val };
        Ok(Self(normalized))
    }

    /// Returns the underlying `f64`.
    pub fn get(self) -> f64 {
        self.0
    }
}

impl PartialEq for FiniteF64 {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for FiniteF64 {}

impl Hash for FiniteF64 {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}

impl PartialOrd for FiniteF64 {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for FiniteF64 {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// Explicit rounding mode for `Decimal` division and scaling (`LS04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundingMode {
    HalfEven,
    HalfUp,
    Floor,
}

impl RoundingMode {
    /// Parses a canonical VartaQL rounding mode string (`"half_even"`, `"half_up"`, `"floor"`).
    pub fn parse(input: &str) -> Result<Self> {
        match input {
            "half_even" => Ok(Self::HalfEven),
            "half_up" => Ok(Self::HalfUp),
            "floor" => Ok(Self::Floor),
            other => Err(VartaError::invalid_query(format!(
                "unsupported rounding mode '{other}' (expected half_even, half_up, floor)"
            ))),
        }
    }
}

/// Fixed-point base-10 decimal value (`mantissa * 10^(-scale)`), normalized so trailing
/// fractional zeros are stripped (`1.50 == 1.5`). Maximum total precision and scale is 38 digits.
///
/// Stored as little-endian bytes (`align = 1`, `size = 17`) so [`Value`] and [`IndexKey`]
/// remain 32 bytes (`align = 8`) instead of 48 bytes (`align = 16`).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Decimal {
    mantissa_le: [u8; 16],
    scale: u8,
}

#[derive(Serialize, Deserialize)]
struct DecimalSerde {
    mantissa: i128,
    scale: u8,
}

impl fmt::Debug for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decimal")
            .field("mantissa", &self.mantissa())
            .field("scale", &self.scale)
            .finish()
    }
}

impl Serialize for Decimal {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        DecimalSerde {
            mantissa: self.mantissa(),
            scale: self.scale,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Decimal {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = DecimalSerde::deserialize(deserializer)?;
        Ok(Self::from_raw(raw.mantissa, raw.scale))
    }
}

impl Decimal {
    /// Maximum supported decimal scale (`LS04`).
    pub const MAX_SCALE: u8 = 38;
    /// Maximum supported decimal precision (total base-10 digits, `LS04` / `ADR-0013`).
    pub const MAX_PRECISION: u8 = 38;
    /// Maximum absolute unscaled mantissa (`10^38 - 1`, 38 nines).
    pub const MAX_ABS_MANTISSA: u128 = 99_999_999_999_999_999_999_999_999_999_999_999_999;

    #[inline]
    fn from_raw(mantissa: i128, scale: u8) -> Self {
        Self {
            mantissa_le: mantissa.to_le_bytes(),
            scale,
        }
    }

    /// Constructs a normalized [`Decimal`] from `mantissa` and `scale`.
    pub fn new(mut mantissa: i128, mut scale: u8) -> Result<Self> {
        if mantissa == 0 {
            if scale > Self::MAX_SCALE {
                return Err(VartaError::numeric_overflow(format!(
                    "decimal scale {scale} exceeds max scale {}",
                    Self::MAX_SCALE
                )));
            }
            return Ok(Self::from_raw(0, 0));
        }
        while scale > 0 && mantissa % 10 == 0 {
            mantissa /= 10;
            scale -= 1;
        }
        if scale > Self::MAX_SCALE {
            return Err(VartaError::numeric_overflow(format!(
                "decimal scale {scale} exceeds max scale {}",
                Self::MAX_SCALE
            )));
        }
        if mantissa.unsigned_abs() > Self::MAX_ABS_MANTISSA {
            return Err(VartaError::numeric_overflow(format!(
                "decimal precision exceeds {}-digit maximum",
                Self::MAX_PRECISION
            )));
        }
        Ok(Self::from_raw(mantissa, scale))
    }

    /// Parses a base-10 decimal string (e.g., `"123.45"`, `"-0.50"`, `"42"`).
    pub fn parse(input: &str) -> Result<Self> {
        let s = input.trim();
        if s.is_empty() {
            return Err(VartaError::type_error("decimal string must not be empty"));
        }
        let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
            (true, r)
        } else if let Some(r) = s.strip_prefix('+') {
            (false, r)
        } else {
            (false, s)
        };
        let (int_part, frac_part) = match rest.split_once('.') {
            Some((a, b)) => (a, b),
            None => (rest, ""),
        };
        if (int_part.is_empty() && frac_part.is_empty())
            || !int_part.bytes().all(|b| b.is_ascii_digit())
            || !frac_part.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(VartaError::type_error(format!("invalid decimal '{input}'")));
        }
        let trimmed_frac = frac_part.trim_end_matches('0');
        let scale = u8::try_from(trimmed_frac.len())
            .map_err(|_| VartaError::numeric_overflow("decimal scale overflows u8"))?;
        if scale > Self::MAX_SCALE {
            return Err(VartaError::numeric_overflow(format!(
                "decimal scale {scale} exceeds max scale {}",
                Self::MAX_SCALE
            )));
        }
        let trimmed_int = int_part.trim_start_matches('0');
        if trimmed_int.is_empty() && trimmed_frac.is_empty() {
            return Ok(Self::from_raw(0, 0));
        }
        let mut combined = String::with_capacity(trimmed_int.len() + trimmed_frac.len());
        combined.push_str(trimmed_int);
        combined.push_str(trimmed_frac);
        if combined.trim_start_matches('0').len() > usize::from(Self::MAX_PRECISION) {
            return Err(VartaError::numeric_overflow(format!(
                "decimal '{input}' exceeds {}-digit precision limit",
                Self::MAX_PRECISION
            )));
        }
        let mag: i128 = combined.parse().map_err(|_| {
            VartaError::numeric_overflow(format!("decimal '{input}' overflows 38-digit range"))
        })?;
        let mantissa = if neg {
            mag.checked_neg().ok_or_else(|| {
                VartaError::numeric_overflow(format!("decimal '{input}' overflows i128"))
            })?
        } else {
            mag
        };
        Self::new(mantissa, scale)
    }

    /// Returns the normalized mantissa.
    #[inline]
    pub fn mantissa(self) -> i128 {
        i128::from_le_bytes(self.mantissa_le)
    }

    /// Returns the normalized scale (`0..=38`).
    #[inline]
    pub fn scale(self) -> u8 {
        self.scale
    }

    /// Exact checked decimal addition (`NUMERIC_OVERFLOW` if result exceeds 38 digits).
    pub fn checked_add(self, rhs: Self) -> Result<Self> {
        let target_scale = self.scale.max(rhs.scale);
        let a = scale_i128(self.mantissa(), target_scale - self.scale)?;
        let b = scale_i128(rhs.mantissa(), target_scale - rhs.scale)?;
        let sum = a
            .checked_add(b)
            .ok_or_else(|| VartaError::numeric_overflow("decimal addition overflow"))?;
        Self::new(sum, target_scale)
    }

    /// Exact checked decimal subtraction (`NUMERIC_OVERFLOW` if result exceeds 38 digits).
    pub fn checked_sub(self, rhs: Self) -> Result<Self> {
        let neg_rhs = Self::new(
            rhs.mantissa()
                .checked_neg()
                .ok_or_else(|| VartaError::numeric_overflow("decimal negation overflow"))?,
            rhs.scale,
        )?;
        self.checked_add(neg_rhs)
    }

    /// Exact checked decimal multiplication (`NUMERIC_OVERFLOW` if result exceeds 38 digits).
    pub fn checked_mul(self, rhs: Self) -> Result<Self> {
        let lhs_m = self.mantissa();
        let rhs_m = rhs.mantissa();
        if lhs_m == 0 || rhs_m == 0 {
            return Ok(Self::from_raw(0, 0));
        }
        let neg = (lhs_m < 0) ^ (rhs_m < 0);
        let prod = lhs_m.unsigned_abs().checked_mul(rhs_m.unsigned_abs());
        let Some(mut abs_mant) = prod else {
            return Err(VartaError::numeric_overflow(
                "decimal multiplication overflow",
            ));
        };
        let mut scale = u16::from(self.scale) + u16::from(rhs.scale);
        while scale > u16::from(Self::MAX_SCALE) && abs_mant % 10 == 0 {
            abs_mant /= 10;
            scale -= 1;
        }
        if scale > u16::from(Self::MAX_SCALE) || abs_mant > Self::MAX_ABS_MANTISSA {
            return Err(VartaError::numeric_overflow(
                "decimal multiplication exceeds 38-digit precision/scale limit",
            ));
        }
        let signed = i128::try_from(abs_mant)
            .ok()
            .and_then(|v| if neg { v.checked_neg() } else { Some(v) })
            .ok_or_else(|| VartaError::numeric_overflow("decimal multiplication overflow"))?;
        Self::new(signed, scale as u8)
    }

    /// Exact checked decimal division to `target_scale` under explicit [`RoundingMode`].
    pub fn checked_div(self, rhs: Self, target_scale: u8, mode: RoundingMode) -> Result<Self> {
        let lhs_m = self.mantissa();
        let rhs_m = rhs.mantissa();
        if rhs_m == 0 {
            return Err(VartaError::numeric_overflow("decimal division by zero"));
        }
        if target_scale > Self::MAX_SCALE {
            return Err(VartaError::numeric_overflow(format!(
                "target scale {target_scale} exceeds max scale {}",
                Self::MAX_SCALE
            )));
        }
        if lhs_m == 0 {
            return Ok(Self::from_raw(0, 0));
        }
        let neg = (lhs_m < 0) ^ (rhs_m < 0);
        let mut num = u384_from_u128(lhs_m.unsigned_abs());
        let mut den = u384_from_u128(rhs_m.unsigned_abs());
        let scale_shift = i32::from(target_scale) + i32::from(rhs.scale) - i32::from(self.scale);
        if scale_shift >= 0 {
            num = u384_mul_pow10(num, scale_shift as u32)?;
        } else {
            den = u384_mul_pow10(den, (-scale_shift) as u32)?;
        }
        let (q_words, rem_words) = u384_div_rem(num, den);
        let q = u384_to_u128(q_words).ok_or_else(|| {
            VartaError::numeric_overflow("decimal division quotient exceeds 38-digit range")
        })?;
        let inc = round_increment_words(q, rem_words, den, neg, mode);
        let rounded = q
            .checked_add(u128::from(inc))
            .ok_or_else(|| VartaError::numeric_overflow("decimal division rounding overflow"))?;
        if rounded > Self::MAX_ABS_MANTISSA {
            return Err(VartaError::numeric_overflow(
                "decimal division result exceeds 38-digit maximum",
            ));
        }
        let signed = if neg {
            i128::try_from(rounded)
                .ok()
                .and_then(i128::checked_neg)
                .ok_or_else(|| VartaError::numeric_overflow("decimal division overflow"))?
        } else {
            i128::try_from(rounded)
                .map_err(|_| VartaError::numeric_overflow("decimal division overflow"))?
        };
        Self::new(signed, target_scale)
    }

    /// Rounds this [`Decimal`] to `target_scale` under an explicit [`RoundingMode`].
    pub fn round(self, target_scale: u8, mode: RoundingMode) -> Result<Self> {
        if target_scale > Self::MAX_SCALE {
            return Err(VartaError::numeric_overflow(format!(
                "target scale {target_scale} exceeds max scale {}",
                Self::MAX_SCALE
            )));
        }
        if target_scale >= self.scale {
            return Ok(self);
        }
        let drop_digits = u32::from(self.scale - target_scale);
        let div = 10u128
            .checked_pow(drop_digits)
            .ok_or_else(|| VartaError::numeric_overflow("decimal scale power overflow"))?;
        let m = self.mantissa();
        let neg = m < 0;
        let abs = m.unsigned_abs();
        let q = abs / div;
        let rem = abs % div;
        let inc = round_increment_words(q, u384_from_u128(rem), u384_from_u128(div), neg, mode);
        let rounded = q
            .checked_add(u128::from(inc))
            .ok_or_else(|| VartaError::numeric_overflow("decimal rounding overflow"))?;
        let signed = if neg {
            i128::try_from(rounded)
                .ok()
                .and_then(i128::checked_neg)
                .ok_or_else(|| VartaError::numeric_overflow("decimal rounding overflow"))?
        } else {
            i128::try_from(rounded)
                .map_err(|_| VartaError::numeric_overflow("decimal rounding overflow"))?
        };
        Self::new(signed, target_scale)
    }
}

fn scale_i128(mantissa: i128, exp: u8) -> Result<i128> {
    if exp == 0 || mantissa == 0 {
        return Ok(mantissa);
    }
    let pow = 10i128
        .checked_pow(u32::from(exp))
        .ok_or_else(|| VartaError::numeric_overflow("decimal alignment scale overflow"))?;
    mantissa
        .checked_mul(pow)
        .ok_or_else(|| VartaError::numeric_overflow("decimal alignment overflow"))
}

fn round_increment_words(
    q: u128,
    rem: [u64; 6],
    den: [u64; 6],
    neg: bool,
    mode: RoundingMode,
) -> bool {
    if rem == [0; 6] {
        return false;
    }
    match mode {
        RoundingMode::Floor => neg,
        RoundingMode::HalfUp => {
            let twice_rem = u384_shl1(rem);
            twice_rem.unwrap_or([u64::MAX; 6]) >= den
        }
        RoundingMode::HalfEven => {
            let twice_rem = u384_shl1(rem);
            match twice_rem {
                None => true,
                Some(tr) => match cmp_u384(tr, den) {
                    Ordering::Greater => true,
                    Ordering::Less => false,
                    Ordering::Equal => (q & 1) == 1,
                },
            }
        }
    }
}

fn u384_from_u128(v: u128) -> [u64; 6] {
    [v as u64, (v >> 64) as u64, 0, 0, 0, 0]
}

fn u384_to_u128(w: [u64; 6]) -> Option<u128> {
    if w[2] != 0 || w[3] != 0 || w[4] != 0 || w[5] != 0 {
        return None;
    }
    Some(u128::from(w[0]) | (u128::from(w[1]) << 64))
}

fn u384_shl1(w: [u64; 6]) -> Option<[u64; 6]> {
    let mut out = [0u64; 6];
    let mut carry = 0u64;
    for i in 0..6 {
        out[i] = (w[i] << 1) | carry;
        carry = w[i] >> 63;
    }
    if carry != 0 {
        None
    } else {
        Some(out)
    }
}

fn u384_mul_pow10(mut w: [u64; 6], exp: u32) -> Result<[u64; 6]> {
    for _ in 0..exp {
        let mut carry = 0u128;
        for slot in &mut w {
            let prod = u128::from(*slot) * 10 + carry;
            *slot = prod as u64;
            carry = prod >> 64;
        }
        if carry != 0 {
            return Err(VartaError::numeric_overflow(
                "decimal intermediate exceeds 384-bit scaling capacity",
            ));
        }
    }
    Ok(w)
}

fn cmp_u384(a: [u64; 6], b: [u64; 6]) -> Ordering {
    for i in (0..6).rev() {
        match a[i].cmp(&b[i]) {
            Ordering::Equal => continue,
            non_eq => return non_eq,
        }
    }
    Ordering::Equal
}

fn u384_sub(a: [u64; 6], b: [u64; 6]) -> [u64; 6] {
    let mut out = [0u64; 6];
    let mut borrow = 0u64;
    for i in 0..6 {
        let (d1, b1) = a[i].overflowing_sub(b[i]);
        let (d2, b2) = d1.overflowing_sub(borrow);
        out[i] = d2;
        borrow = u64::from(b1) + u64::from(b2);
    }
    out
}

fn u384_div_rem(num: [u64; 6], den: [u64; 6]) -> ([u64; 6], [u64; 6]) {
    let mut q = [0u64; 6];
    let mut rem = [0u64; 6];
    for word_idx in (0..6).rev() {
        for bit_idx in (0..64).rev() {
            let mut carry = (num[word_idx] >> bit_idx) & 1;
            for slot in &mut rem {
                let next_carry = *slot >> 63;
                *slot = (*slot << 1) | carry;
                carry = next_carry;
            }
            if cmp_u384(rem, den) != Ordering::Less {
                rem = u384_sub(rem, den);
                q[word_idx] |= 1u64 << bit_idx;
            }
        }
    }
    (q, rem)
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let m = self.mantissa();
        if self.scale == 0 {
            return write!(f, "{m}");
        }
        let neg = m < 0;
        let abs_str = m.unsigned_abs().to_string();
        let scale = usize::from(self.scale);
        if neg {
            f.write_str("-")?;
        }
        if abs_str.len() <= scale {
            f.write_str("0.")?;
            for _ in 0..(scale - abs_str.len()) {
                f.write_str("0")?;
            }
            f.write_str(&abs_str)
        } else {
            let split = abs_str.len() - scale;
            write!(f, "{}.{}", &abs_str[..split], &abs_str[split..])
        }
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        let sm = self.mantissa();
        let om = other.mantissa();
        if self.scale == other.scale {
            return sm.cmp(&om);
        }
        let max_scale = self.scale.max(other.scale);
        let a_shift = u32::from(max_scale - self.scale);
        let b_shift = u32::from(max_scale - other.scale);
        if let (Some(a_pow), Some(b_pow)) =
            (10i128.checked_pow(a_shift), 10i128.checked_pow(b_shift))
        {
            if let (Some(a_scaled), Some(b_scaled)) = (sm.checked_mul(a_pow), om.checked_mul(b_pow))
            {
                return a_scaled.cmp(&b_scaled);
            }
        }
        // Fallback when scaling overflows i128: compare sign, then integer part, then fraction.
        self.to_string().cmp(&other.to_string())
    }
}

/// UTC timestamp stored as signed nanoseconds since the Unix epoch (`1970-01-01T00:00:00Z`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Timestamp(i64);

impl Timestamp {
    /// Constructs a [`Timestamp`] from nanoseconds since Unix epoch.
    pub fn from_nanos(nanos: i64) -> Self {
        Self(nanos)
    }

    /// Constructs a [`Timestamp`] from milliseconds since Unix epoch (checked).
    pub fn from_millis(millis: i64) -> Result<Self> {
        millis.checked_mul(1_000_000).map(Self).ok_or_else(|| {
            VartaError::type_error("timestamp milliseconds overflow i64 nanoseconds")
        })
    }

    /// Returns nanoseconds since Unix epoch.
    pub fn as_nanos(self) -> i64 {
        self.0
    }

    /// Parses an RFC-3339 timestamp string (e.g. `"2026-12-10T10:00:00+07:00"` or `"Z"`),
    /// validating calendar date, time, and UTC offset and normalizing to UTC nanoseconds.
    pub fn parse_rfc3339(input: &str) -> Result<Self> {
        let s = input.trim();
        let bytes = s.as_bytes();
        if bytes.len() < 20 || (bytes[10] != b'T' && bytes[10] != b't') {
            return Err(VartaError::type_error(format!(
                "invalid RFC-3339 timestamp '{input}'"
            )));
        }
        let date = Date::parse_iso(&s[..10])?;
        if bytes[13] != b':' || bytes[16] != b':' {
            return Err(VartaError::type_error(format!(
                "invalid RFC-3339 time separator in '{input}'"
            )));
        }
        let hour = parse_2digits(&s[11..13], "hour")?;
        let minute = parse_2digits(&s[14..16], "minute")?;
        let second = parse_2digits(&s[17..19], "second")?;
        if hour > 23 || minute > 59 || second > 59 {
            return Err(VartaError::type_error(format!(
                "invalid time component in timestamp '{input}'"
            )));
        }

        let mut rest = &s[19..];
        let mut frac_nanos: i64 = 0;
        if let Some(after_dot) = rest.strip_prefix('.') {
            let digits_end = after_dot
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(after_dot.len());
            if digits_end == 0 || digits_end > 9 {
                return Err(VartaError::type_error(format!(
                    "invalid fractional seconds in timestamp '{input}'"
                )));
            }
            let frac_str = &after_dot[..digits_end];
            let raw: i64 = frac_str
                .parse()
                .map_err(|_| VartaError::type_error("invalid fractional seconds"))?;
            let mult = 10i64.pow((9 - digits_end) as u32);
            frac_nanos = raw * mult;
            rest = &after_dot[digits_end..];
        }

        let offset_secs: i64 = match rest {
            "Z" | "z" => 0,
            _ => {
                let (sign, hm) = if let Some(h) = rest.strip_prefix('+') {
                    (1i64, h)
                } else if let Some(h) = rest.strip_prefix('-') {
                    (-1i64, h)
                } else {
                    return Err(VartaError::type_error(format!(
                        "missing or invalid UTC offset in timestamp '{input}'"
                    )));
                };
                if hm.len() != 5 || hm.as_bytes()[2] != b':' {
                    return Err(VartaError::type_error(format!(
                        "invalid UTC offset '{rest}' in timestamp '{input}'"
                    )));
                }
                let oh = parse_2digits(&hm[..2], "offset hour")?;
                let om = parse_2digits(&hm[3..5], "offset minute")?;
                if oh > 23 || om > 59 {
                    return Err(VartaError::type_error(format!(
                        "out-of-range UTC offset '{rest}' in timestamp '{input}'"
                    )));
                }
                sign * (i64::from(oh) * 3600 + i64::from(om) * 60)
            }
        };

        let day_secs = i64::from(date.days_since_epoch()) * 86_400;
        let sec_of_day = i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second);
        let utc_secs = day_secs + sec_of_day - offset_secs;
        let nanos = utc_secs
            .checked_mul(1_000_000_000)
            .and_then(|ns| ns.checked_add(frac_nanos))
            .ok_or_else(|| VartaError::numeric_overflow("timestamp overflows i64 nanoseconds"))?;
        Ok(Self(nanos))
    }

    /// Parses an RFC-3339 or PostgreSQL ISO timestamp string (accepting `' '` separator,
    /// short timezone offsets `±HH` / `±HHMM`, and naive timestamps normalized to UTC).
    pub fn parse_pg_timestamp(input: &str) -> Result<Self> {
        let trimmed = input.trim();
        if trimmed.len() == 10 {
            return Self::parse_rfc3339(&format!("{trimmed}T00:00:00Z"));
        }
        let mut normalized = if trimmed.len() >= 19 && trimmed.as_bytes().get(10) == Some(&b' ') {
            let mut s = String::with_capacity(trimmed.len() + 6);
            s.push_str(&trimmed[..10]);
            s.push('T');
            s.push_str(&trimmed[11..]);
            s
        } else {
            trimmed.to_string()
        };
        if normalized.len() < 19 || !matches!(normalized.as_bytes().get(10), Some(b'T' | b't')) {
            return Self::parse_rfc3339(input);
        }
        let tail = &normalized[19..];
        let tz_pos = tail.find(['+', '-']).map(|idx| 19 + idx);
        if let Some(pos) = tz_pos {
            let tz = &normalized[pos..];
            if tz.len() == 3
                && tz.as_bytes()[1].is_ascii_digit()
                && tz.as_bytes()[2].is_ascii_digit()
            {
                normalized.push_str(":00");
            } else if tz.len() == 5 && tz.as_bytes()[1..].iter().all(u8::is_ascii_digit) {
                let mut expanded = String::with_capacity(normalized.len() + 1);
                expanded.push_str(&normalized[..pos + 3]);
                expanded.push(':');
                expanded.push_str(&normalized[pos + 3..]);
                normalized = expanded;
            }
        } else if !tail.ends_with('Z')
            && !tail.ends_with('z')
            && tail.bytes().all(|b| b == b'.' || b.is_ascii_digit())
        {
            normalized.push('Z');
        }
        Self::parse_rfc3339(&normalized)
    }
}

/// Validates and normalizes a UUID string into canonical lowercase hyphenated RFC-4122/9562 form.
pub fn normalize_uuid(input: &str) -> Result<String> {
    Uuid::parse_str(input.trim())
        .map(|u| u.hyphenated().to_string())
        .map_err(|_| {
            VartaError::type_error(format!("invalid input syntax for type uuid: '{input}'"))
        })
}

/// Formats a 16-byte big-endian PostgreSQL binary UUID into canonical lowercase hyphenated form.
pub fn format_uuid_bytes(bytes: &[u8]) -> Result<String> {
    let arr: [u8; 16] = bytes
        .try_into()
        .map_err(|_| VartaError::type_error("invalid binary uuid length (expected 16 bytes)"))?;
    Ok(Uuid::from_bytes(arr).hyphenated().to_string())
}

/// Generates a new random UUID v4 formatted in canonical lowercase hyphenated form.
pub fn generate_uuid_v4() -> String {
    Uuid::new_v4().hyphenated().to_string()
}

/// Proleptic Gregorian calendar date (`YYYY-MM-DD`) stored as days since `1970-01-01`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Date(i32);

impl Date {
    /// Parses an ISO-8601 calendar date (`YYYY-MM-DD`), rejecting invalid month/day/leap dates.
    pub fn parse_iso(input: &str) -> Result<Self> {
        let s = input.trim();
        let bytes = s.as_bytes();
        if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
            return Err(VartaError::type_error(format!(
                "invalid ISO date '{input}' (expected YYYY-MM-DD)"
            )));
        }
        if !bytes[..4].iter().all(u8::is_ascii_digit) {
            return Err(VartaError::type_error(format!(
                "invalid year in date '{input}'"
            )));
        }
        let year: i32 = s[..4]
            .parse()
            .map_err(|_| VartaError::type_error("invalid date year"))?;
        let month = parse_2digits(&s[5..7], "month")?;
        let day = parse_2digits(&s[8..10], "day")?;
        if year < 1 || !(1..=12).contains(&month) {
            return Err(VartaError::type_error(format!(
                "invalid calendar date '{input}'"
            )));
        }
        let max_day = days_in_month(year, month);
        if day < 1 || day > max_day {
            return Err(VartaError::type_error(format!(
                "invalid calendar date '{input}'"
            )));
        }
        Ok(Self(days_from_civil(year, month, day)))
    }

    /// Returns signed days since `1970-01-01`.
    pub fn days_since_epoch(self) -> i32 {
        self.0
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (y, m, d) = civil_from_days(self.0);
        write!(f, "{y:04}-{m:02}-{d:02}")
    }
}

/// Phase-aware feature gates for P2 scalar types (`LS04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypeFeatureGates {
    pub decimal: bool,
    pub temporal: bool,
}

impl Default for TypeFeatureGates {
    fn default() -> Self {
        Self {
            decimal: true,
            temporal: true,
        }
    }
}

impl TypeFeatureGates {
    /// Returns gates with P2 `Decimal` and `Timestamp` disabled (strict P1 profile).
    pub fn p1_only() -> Self {
        Self {
            decimal: false,
            temporal: false,
        }
    }
}

/// Verifies whether `field_type` is enabled under the active [`TypeFeatureGates`].
pub fn check_type_gate(field_type: FieldType, gates: TypeFeatureGates) -> Result<()> {
    match field_type {
        FieldType::Decimal if !gates.decimal => Err(VartaError::unsupported_feature(
            "decimal type requires P2 'decimal' feature gate",
        )),
        FieldType::Timestamp if !gates.temporal => Err(VartaError::unsupported_feature(
            "timestamp/date type requires P2 'temporal' feature gate",
        )),
        _ => Ok(()),
    }
}

/// Exact mathematical ordering between an `i64` integer and a finite `f64` (`LS05`).
pub fn cmp_i64_f64(i: i64, f: FiniteF64) -> Ordering {
    const MIN_I64_F64: f64 = -9_223_372_036_854_775_808.0; // -2^63 (exact)
    const TWO_POW_63_F64: f64 = 9_223_372_036_854_775_808.0; // +2^63 (exact)

    let fv = f.get();
    if fv < MIN_I64_F64 {
        return Ordering::Greater;
    }
    if fv >= TWO_POW_63_F64 {
        return Ordering::Less;
    }
    let f_int = fv.trunc() as i64;
    match i.cmp(&f_int) {
        Ordering::Less => Ordering::Less,
        Ordering::Greater => Ordering::Greater,
        Ordering::Equal => {
            let frac = fv.fract();
            if frac > 0.0 {
                Ordering::Less
            } else if frac < 0.0 {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        }
    }
}

/// Exact mathematical ordering across finite `Int`, `Float`, and `Decimal` values (`LS05`).
pub fn cmp_numeric(a: &Value, b: &Value) -> Result<Ordering> {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Ok(x.cmp(y)),
        (Value::Float(x), Value::Float(y)) => Ok(x.cmp(y)),
        (Value::Decimal(x), Value::Decimal(y)) => Ok(x.cmp(y)),
        (Value::Int(x), Value::Float(y)) => Ok(cmp_i64_f64(*x, *y)),
        (Value::Float(x), Value::Int(y)) => Ok(cmp_i64_f64(*y, *x).reverse()),
        (Value::Int(x), Value::Decimal(y)) => {
            let dx = Decimal::new(i128::from(*x), 0)?;
            Ok(dx.cmp(y))
        }
        (Value::Decimal(x), Value::Int(y)) => {
            let dy = Decimal::new(i128::from(*y), 0)?;
            Ok(x.cmp(&dy))
        }
        (Value::Decimal(x), Value::Float(y)) => Ok(cmp_decimal_f64(*x, *y)),
        (Value::Float(x), Value::Decimal(y)) => Ok(cmp_decimal_f64(*y, *x).reverse()),
        _ => Err(VartaError::type_error(format!(
            "cannot perform numeric comparison between {:?} and {:?}",
            a.field_type(),
            b.field_type()
        ))),
    }
}

fn cmp_decimal_f64(d: Decimal, f: FiniteF64) -> Ordering {
    let fv = f.get();
    let dm = d.mantissa();
    if dm == 0 {
        return if fv > 0.0 {
            Ordering::Less
        } else if fv < 0.0 {
            Ordering::Greater
        } else {
            Ordering::Equal
        };
    }
    let d_neg = dm < 0;
    let f_neg = fv < 0.0;
    if d_neg != f_neg {
        return if d_neg {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }

    // Same sign: compare absolute magnitudes then invert if both negative.
    let mag_ord = cmp_decimal_f64_abs(d, fv.abs());
    if d_neg {
        mag_ord.reverse()
    } else {
        mag_ord
    }
}

fn cmp_decimal_f64_abs(d: Decimal, abs_f: f64) -> Ordering {
    if abs_f == 0.0 {
        return Ordering::Greater;
    }
    // 10^38 == 1e38; any Decimal has |d| < 10^38.
    if abs_f >= 1e38 {
        return Ordering::Less;
    }
    let pow_scale = 10u128.pow(u32::from(d.scale));
    let d_abs = d.mantissa().unsigned_abs();
    let d_int = d_abs / pow_scale;
    let d_frac = d_abs % pow_scale;

    let f_trunc = abs_f.trunc();
    let f_int = f_trunc as u128;
    match d_int.cmp(&f_int) {
        Ordering::Less => return Ordering::Less,
        Ordering::Greater => return Ordering::Greater,
        Ordering::Equal => {}
    }

    let frac = abs_f - f_trunc;
    if frac == 0.0 {
        return if d_frac == 0 {
            Ordering::Equal
        } else {
            Ordering::Greater
        };
    }

    let bits = frac.to_bits();
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let mant_bits = bits & ((1u64 << 52) - 1);
    let (exp2, sig) = if exp_bits == 0 {
        (-1022, mant_bits)
    } else {
        (exp_bits - 1023, (1u64 << 52) | mant_bits)
    };
    let effective_exp = exp2 - 52;
    // Any positive fraction < 2^-127 is strictly smaller than 10^-38 (minimum positive Decimal delta).
    if exp2 < -127 {
        return if d_frac == 0 {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let shift = (-effective_exp) as u32; // <= 179
    let word_idx = (shift / 64) as usize;
    let bit_in_word = shift % 64;
    let mut denom = [0u64; 4];
    denom[word_idx] = 1u64 << bit_in_word;

    let mut rem = [sig, 0u64, 0u64, 0u64];
    let mut rem_d = d_frac;
    let mut div_d = pow_scale;
    for _ in 0..d.scale {
        div_d /= 10;
        let d_digit = rem_d / div_d;
        rem_d %= div_d;

        // Multiply rem by 10 then extract integer digit `rem >> shift`.
        let mut carry = 0u128;
        for slot in &mut rem {
            let p = u128::from(*slot) * 10 + carry;
            *slot = p as u64;
            carry = p >> 64;
        }
        let f_digit_lo = rem[word_idx] >> bit_in_word;
        let f_digit_hi = if bit_in_word > 60 {
            rem[word_idx + 1] << (64 - bit_in_word)
        } else {
            0
        };
        let f_digit = u128::from((f_digit_lo | f_digit_hi) & 0xf);
        rem[word_idx] &= (1u64 << bit_in_word) - 1;
        for slot in rem.iter_mut().skip(word_idx + 1) {
            *slot = 0;
        }

        match d_digit.cmp(&f_digit) {
            Ordering::Less => return Ordering::Less,
            Ordering::Greater => return Ordering::Greater,
            Ordering::Equal => {}
        }
    }
    let _ = denom;
    if rem == [0; 4] {
        Ordering::Equal
    } else {
        Ordering::Less
    }
}

fn parse_2digits(s: &str, label: &str) -> Result<u8> {
    if s.len() != 2 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(VartaError::type_error(format!(
            "invalid {label} '{s}' in date/timestamp"
        )));
    }
    s.parse::<u8>()
        .map_err(|_| VartaError::type_error(format!("invalid {label} '{s}'")))
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u8) -> u8 {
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
        _ => 0,
    }
}

fn days_from_civil(y: i32, m: u8, d: u8) -> i32 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m64 = i64::from(m);
    let doy = (153 * (m64 + if m64 > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe - 719_468) as i32
}

fn civil_from_days(z: i32) -> (i32, u8, u8) {
    let z = i64::from(z) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    ((y + i64::from(m <= 2)) as i32, m as u8, d as u8)
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Scalar and composite value types supported by VartaDB documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Null,
    JsonNull,
    Bool(bool),
    Int(i64),
    Float(FiniteF64),
    Decimal(Decimal),
    Timestamp(Timestamp),
    String(String),
    Bytes(Vec<u8>),
    Array(Vec<Value>),
    Object(BTreeMap<String, Value>),
}

/// Logical field types used in optional collection schemas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    Null,
    JsonNull,
    Bool,
    Int,
    Float,
    Decimal,
    Timestamp,
    String,
    Bytes,
    Array,
    Object,
}

impl Value {
    /// Returns the runtime [`FieldType`] of this value.
    pub fn field_type(&self) -> FieldType {
        match self {
            Value::Null => FieldType::Null,
            Value::JsonNull => FieldType::JsonNull,
            Value::Bool(_) => FieldType::Bool,
            Value::Int(_) => FieldType::Int,
            Value::Float(_) => FieldType::Float,
            Value::Decimal(_) => FieldType::Decimal,
            Value::Timestamp(_) => FieldType::Timestamp,
            Value::String(_) => FieldType::String,
            Value::Bytes(_) => FieldType::Bytes,
            Value::Array(_) => FieldType::Array,
            Value::Object(_) => FieldType::Object,
        }
    }

    /// Attempts to convert a scalar [`Value`] into an [`IndexKey`].
    /// Arrays and objects cannot be indexed as scalar secondary keys.
    pub fn to_index_key(&self) -> Result<IndexKey> {
        match self {
            Value::Null => Ok(IndexKey::Null),
            Value::JsonNull => Err(VartaError::type_error(
                "JSON null values cannot be used as scalar index keys",
            )),
            Value::Bool(b) => Ok(IndexKey::Bool(*b)),
            Value::Int(i) => Ok(IndexKey::Int(*i)),
            Value::Float(f) => Ok(IndexKey::Float(*f)),
            Value::Decimal(d) => Ok(IndexKey::Decimal(*d)),
            Value::Timestamp(t) => Ok(IndexKey::Timestamp(*t)),
            Value::String(s) => Ok(IndexKey::String(s.clone())),
            Value::Bytes(b) => Ok(IndexKey::Bytes(b.clone())),
            Value::Array(_) | Value::Object(_) => Err(VartaError::type_error(
                "composite array/object values cannot be used as scalar index keys",
            )),
        }
    }

    /// Validates structural bounds (nesting depth, field/element counts, estimated byte size).
    pub fn validate(&self, limits: &Limits) -> Result<()> {
        let mut estimated_bytes = 0usize;
        self.validate_inner(limits, 1, &mut estimated_bytes)
    }

    fn validate_inner(
        &self,
        limits: &Limits,
        depth: usize,
        estimated_bytes: &mut usize,
    ) -> Result<()> {
        if depth > limits.max_nesting_depth {
            return Err(VartaError::resource_limit(format!(
                "document nesting depth exceeds limit of {}",
                limits.max_nesting_depth
            )));
        }

        let added = match self {
            Value::Null | Value::JsonNull => 1,
            Value::Bool(_) => 1,
            Value::Int(_) => 8,
            Value::Float(_) => 8,
            Value::Decimal(_) => 17,
            Value::Timestamp(_) => 8,
            Value::String(s) => s.len(),
            Value::Bytes(b) => b.len(),
            Value::Array(items) => {
                if items.len() > limits.max_array_elements {
                    return Err(VartaError::resource_limit(format!(
                        "array length {} exceeds limit of {}",
                        items.len(),
                        limits.max_array_elements
                    )));
                }
                for item in items {
                    item.validate_inner(limits, depth + 1, estimated_bytes)?;
                }
                0
            }
            Value::Object(map) => {
                if map.len() > limits.max_object_fields {
                    return Err(VartaError::resource_limit(format!(
                        "object field count {} exceeds limit of {}",
                        map.len(),
                        limits.max_object_fields
                    )));
                }
                for (k, v) in map {
                    if k.len() > limits.max_identifier_bytes {
                        return Err(VartaError::resource_limit(format!(
                            "field name length {} exceeds limit of {}",
                            k.len(),
                            limits.max_identifier_bytes
                        )));
                    }
                    *estimated_bytes = estimated_bytes.saturating_add(k.len());
                    if *estimated_bytes > limits.max_document_bytes {
                        return Err(VartaError::resource_limit(format!(
                            "document size exceeds limit of {} bytes",
                            limits.max_document_bytes
                        )));
                    }
                    v.validate_inner(limits, depth + 1, estimated_bytes)?;
                }
                0
            }
        };

        *estimated_bytes = estimated_bytes.saturating_add(added);
        if *estimated_bytes > limits.max_document_bytes {
            return Err(VartaError::resource_limit(format!(
                "document size exceeds limit of {} bytes",
                limits.max_document_bytes
            )));
        }
        Ok(())
    }
}

/// Total-ordered scalar key representation for primary/secondary indexes and sorting.
///
/// Ordering across variants is deterministic:
/// `Missing < Null < Bool < Int < Float < Decimal < Timestamp < String < Bytes`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IndexKey {
    Missing,
    Null,
    Bool(bool),
    Int(i64),
    Float(FiniteF64),
    Decimal(Decimal),
    Timestamp(Timestamp),
    String(String),
    Bytes(Vec<u8>),
}

/// Immutable unique string identifier (`_id`) for a document record.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RecordId(String);

impl RecordId {
    /// Creates and validates a client-supplied [`RecordId`].
    pub fn new(id: impl Into<String>, limits: &Limits) -> Result<Self> {
        let s = id.into();
        if s.is_empty() {
            return Err(VartaError::invalid_query("_id must not be empty"));
        }
        if s.len() > limits.max_id_bytes {
            return Err(VartaError::resource_limit(format!(
                "_id length {} exceeds limit of {} bytes",
                s.len(),
                limits.max_id_bytes
            )));
        }
        Ok(Self(s))
    }

    /// Generates a new UUID v4 [`RecordId`].
    pub fn generate() -> Self {
        Self(Uuid::new_v4().to_string())
    }

    /// Returns the string slice of this ID.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A validated VartaDB document record with an immutable `_id` and user fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// Immutable unique primary key (`_id`).
    pub id: RecordId,
    /// User-defined fields (never includes `_id` or reserved `_`-prefixed system keys).
    pub fields: FieldMap,
}

impl Document {
    /// Builds a [`Document`] from a raw object map, extracting or generating `_id`
    /// and rejecting reserved system fields (other `_`-prefixed keys).
    pub fn from_object(mut map: BTreeMap<String, Value>, limits: &Limits) -> Result<Self> {
        let id = match map.remove("_id") {
            Some(Value::String(s)) => RecordId::new(s, limits)?,
            Some(_) => {
                return Err(VartaError::type_error("_id must be a UTF-8 string"));
            }
            None => RecordId::generate(),
        };

        for key in map.keys() {
            if key.starts_with('_') {
                return Err(VartaError::invalid_query(format!(
                    "field '{key}' uses reserved '_' prefix"
                )));
            }
        }

        let doc = Self {
            id,
            fields: FieldMap::from_btree_map(map),
        };
        doc.validate(limits)?;
        Ok(doc)
    }

    /// Validates all fields of the document against [`Limits`].
    pub fn validate(&self, limits: &Limits) -> Result<()> {
        if self.fields.len() > limits.max_object_fields {
            return Err(VartaError::resource_limit(format!(
                "document field count {} exceeds limit of {}",
                self.fields.len(),
                limits.max_object_fields
            )));
        }
        let mut estimated_bytes = self.id.as_str().len();
        for (k, v) in &self.fields {
            if k.len() > limits.max_identifier_bytes {
                return Err(VartaError::resource_limit(format!(
                    "field name length {} exceeds limit of {}",
                    k.len(),
                    limits.max_identifier_bytes
                )));
            }
            estimated_bytes = estimated_bytes.saturating_add(k.len());
            v.validate_inner(limits, 1, &mut estimated_bytes)?;
        }
        Ok(())
    }

    /// Looks up a field by name, including `_id`.
    pub fn get_field(&self, name: &str) -> Option<Value> {
        if name == "_id" {
            return Some(Value::String(self.id.as_str().to_string()));
        }
        self.fields.get(name).cloned()
    }

    /// Converts the document back into a full object map including `_id`.
    pub fn to_object(&self) -> BTreeMap<String, Value> {
        let mut out = self.fields.to_btree_map();
        out.insert(
            "_id".to_string(),
            Value::String(self.id.as_str().to_string()),
        );
        out
    }
}
