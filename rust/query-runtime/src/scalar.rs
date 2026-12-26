use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta};
use num_bigint::{BigInt, BigUint, Sign};
use num_integer::Integer;
use num_traits::{One, Signed, ToPrimitive, Zero};
use serde::ser::{self, Serialize, SerializeMap, SerializeSeq, Serializer};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::cell::Cell;
use std::cmp::Ordering;
use std::hash::Hash;

pub const MAX_SCALAR_BYTES: usize = 1_048_576;
pub const MAX_DECIMAL_DIGITS: usize = 128;
pub const MAX_DECIMAL_EXPONENT: i32 = 512;
pub const MAX_BIGINT_DIGITS: usize = 1024;
pub const DEFAULT_DECIMAL_PREC: usize = 28;

#[derive(Clone, Debug, PartialEq)]
pub struct DecimalValue {
    pub sign: bool,
    pub coeff: BigUint,
    pub exp: i32,
}

const POW10_U128: [u128; 39] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
    10_000_000_000,
    100_000_000_000,
    1_000_000_000_000,
    10_000_000_000_000,
    100_000_000_000_000,
    1_000_000_000_000_000,
    10_000_000_000_000_000,
    100_000_000_000_000_000,
    1_000_000_000_000_000_000,
    10_000_000_000_000_000_000,
    100_000_000_000_000_000_000,
    1_000_000_000_000_000_000_000,
    10_000_000_000_000_000_000_000,
    100_000_000_000_000_000_000_000,
    1_000_000_000_000_000_000_000_000,
    10_000_000_000_000_000_000_000_000,
    100_000_000_000_000_000_000_000_000,
    1_000_000_000_000_000_000_000_000_000,
    10_000_000_000_000_000_000_000_000_000,
    100_000_000_000_000_000_000_000_000_000,
    1_000_000_000_000_000_000_000_000_000_000,
    10_000_000_000_000_000_000_000_000_000_000,
    100_000_000_000_000_000_000_000_000_000_000,
    1_000_000_000_000_000_000_000_000_000_000_000,
    10_000_000_000_000_000_000_000_000_000_000_000,
    100_000_000_000_000_000_000_000_000_000_000_000,
    1_000_000_000_000_000_000_000_000_000_000_000_000,
    10_000_000_000_000_000_000_000_000_000_000_000_000,
    100_000_000_000_000_000_000_000_000_000_000_000_000,
];

fn decimal_digits_len(v: &BigUint) -> usize {
    if let Some(n) = v.to_u128() {
        if n == 0 { 1 } else { (n.ilog10() + 1) as usize }
    } else {
        v.to_str_radix(10).len()
    }
}

fn pow10(n: usize) -> BigUint {
    if let Some(&value) = POW10_U128.get(n) {
        BigUint::from(value)
    } else {
        BigUint::from(10u32).pow(n as u32)
    }
}

fn round_half_even_digits(
    sign: bool,
    coeff: BigUint,
    exp: i32,
    prec: usize,
) -> Result<DecimalValue, &'static str> {
    if prec == 0 {
        return Err("bounds");
    }
    if coeff.is_zero() {
        return Ok(DecimalValue { sign, coeff, exp });
    }
    let d_len = decimal_digits_len(&coeff);
    if d_len <= prec {
        return Ok(DecimalValue { sign, coeff, exp });
    }
    let drop = d_len - prec;
    let factor = pow10(drop);
    let (mut q, rem) = coeff.div_rem(&factor);
    let half = BigUint::from(5u32) * pow10(drop - 1);
    let round_up = match rem.cmp(&half) {
        Ordering::Greater => true,
        Ordering::Equal => q.is_odd(),
        Ordering::Less => false,
    };
    if round_up {
        q += 1u32;
    }
    let mut new_exp = exp.checked_add(drop as i32).ok_or("bounds")?;
    if decimal_digits_len(&q) > prec {
        q /= 10u32;
        new_exp = new_exp.checked_add(1).ok_or("bounds")?;
    }
    Ok(DecimalValue {
        sign,
        coeff: q,
        exp: new_exp,
    })
}

impl DecimalValue {
    pub fn zero_with_exp(sign: bool, exp: i32) -> Self {
        Self {
            sign,
            coeff: BigUint::zero(),
            exp,
        }
    }

    pub fn from_bigint(v: &BigInt) -> Result<Self, &'static str> {
        let sign = v.is_negative();
        let coeff = v.magnitude().clone();
        if decimal_digits_len(&coeff) > MAX_BIGINT_DIGITS {
            return Err("bounds");
        }
        Ok(Self {
            sign,
            coeff,
            exp: 0,
        })
    }

    pub fn parse(raw: &str) -> Result<Self, &'static str> {
        if raw.is_empty() || raw.len() > 512 {
            return Err("invalid");
        }
        let bytes = raw.as_bytes();
        let mut idx = 0;
        let mut sign = false;
        if bytes[idx] == b'+' {
            idx += 1;
        } else if bytes[idx] == b'-' {
            sign = true;
            idx += 1;
        }
        if idx >= bytes.len() {
            return Err("invalid");
        }
        let body = &raw[idx..];
        let (mantissa, exp_part) = match body.find(['e', 'E']) {
            Some(pos) => (&body[..pos], Some(&body[pos + 1..])),
            None => (body, None),
        };
        if mantissa.is_empty() {
            return Err("invalid");
        }
        let (int_part, frac_part) = match mantissa.find('.') {
            Some(pos) => {
                if mantissa[pos + 1..].contains('.') {
                    return Err("invalid");
                }
                (&mantissa[..pos], Some(&mantissa[pos + 1..]))
            }
            None => (mantissa, None),
        };
        if !int_part.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid");
        }
        if let Some(frac) = frac_part
            && !frac.bytes().all(|b| b.is_ascii_digit())
        {
            return Err("invalid");
        }
        let total_digits = int_part.len() + frac_part.map_or(0, str::len);
        if total_digits == 0 || total_digits > MAX_DECIMAL_DIGITS {
            return Err("bounds");
        }
        let mut digits = String::with_capacity(total_digits);
        digits.push_str(int_part);
        if let Some(frac) = frac_part {
            digits.push_str(frac);
        }
        let exp_offset: i32 = match exp_part {
            Some(ep) => {
                if ep.is_empty()
                    || !ep
                        .trim_start_matches(['+', '-'])
                        .bytes()
                        .all(|b| b.is_ascii_digit())
                    || ep.trim_start_matches(['+', '-']).is_empty()
                {
                    return Err("invalid");
                }
                ep.parse::<i32>().map_err(|_| "bounds")?
            }
            None => 0,
        };
        let frac_len = i32::try_from(frac_part.map_or(0, str::len)).map_err(|_| "bounds")?;
        let exp = exp_offset.checked_sub(frac_len).ok_or("bounds")?;
        if exp.abs() > MAX_DECIMAL_EXPONENT {
            return Err("bounds");
        }
        let coeff = BigUint::parse_bytes(digits.as_bytes(), 10).ok_or("invalid")?;
        Ok(Self { sign, coeff, exp })
    }

    pub fn is_zero(&self) -> bool {
        self.coeff.is_zero()
    }

    pub fn adjusted(&self) -> i32 {
        self.exp + decimal_digits_len(&self.coeff) as i32 - 1
    }

    pub fn neg(&self) -> Self {
        Self {
            sign: !self.sign,
            coeff: self.coeff.clone(),
            exp: self.exp,
        }
    }

    pub fn abs(&self) -> Self {
        Self {
            sign: false,
            coeff: self.coeff.clone(),
            exp: self.exp,
        }
    }

    pub fn to_python_string(&self) -> String {
        let digits = if self.coeff.is_zero() {
            "0".to_owned()
        } else {
            self.coeff.to_str_radix(10)
        };
        let d_len = digits.len() as i32;
        let adjusted = self.exp + d_len - 1;
        let mut out = String::new();
        if self.sign {
            out.push('-');
        }
        if self.exp <= 0 && adjusted >= -6 {
            let left = self.exp + d_len;
            if self.exp == 0 {
                out.push_str(&digits);
            } else if left <= 0 {
                out.push_str("0.");
                for _ in 0..(-left) {
                    out.push('0');
                }
                out.push_str(&digits);
            } else {
                let split = left as usize;
                out.push_str(&digits[..split]);
                out.push('.');
                out.push_str(&digits[split..]);
            }
        } else {
            out.push(digits.as_bytes()[0] as char);
            if digits.len() > 1 {
                out.push('.');
                out.push_str(&digits[1..]);
            }
            out.push('E');
            if adjusted >= 0 {
                out.push('+');
                out.push_str(&adjusted.to_string());
            } else {
                out.push('-');
                out.push_str(&(-adjusted).to_string());
            }
        }
        out
    }

    pub fn to_bigint_exact(&self) -> Option<BigInt> {
        if self.is_zero() {
            return Some(BigInt::zero());
        }
        if self.exp >= 0 {
            let mag = &self.coeff * pow10(self.exp as usize);
            return Some(BigInt::from_biguint(
                if self.sign { Sign::Minus } else { Sign::Plus },
                mag,
            ));
        }
        let factor = pow10((-self.exp) as usize);
        let (q, rem) = self.coeff.div_rem(&factor);
        if rem.is_zero() {
            Some(BigInt::from_biguint(
                if self.sign { Sign::Minus } else { Sign::Plus },
                q,
            ))
        } else {
            None
        }
    }

    pub fn floor_bigint(&self) -> BigInt {
        if self.is_zero() {
            return BigInt::zero();
        }
        if self.exp >= 0 {
            let mag = &self.coeff * pow10(self.exp as usize);
            return BigInt::from_biguint(if self.sign { Sign::Minus } else { Sign::Plus }, mag);
        }
        let factor = pow10((-self.exp) as usize);
        let (q, rem) = self.coeff.div_rem(&factor);
        if !self.sign {
            BigInt::from_biguint(Sign::Plus, q)
        } else if rem.is_zero() {
            BigInt::from_biguint(Sign::Minus, q)
        } else {
            BigInt::from_biguint(Sign::Minus, q + 1u32)
        }
    }

    pub fn ceil_bigint(&self) -> BigInt {
        if self.is_zero() {
            return BigInt::zero();
        }
        if self.exp >= 0 {
            let mag = &self.coeff * pow10(self.exp as usize);
            return BigInt::from_biguint(if self.sign { Sign::Minus } else { Sign::Plus }, mag);
        }
        let factor = pow10((-self.exp) as usize);
        let (q, rem) = self.coeff.div_rem(&factor);
        if !self.sign {
            if rem.is_zero() {
                BigInt::from_biguint(Sign::Plus, q)
            } else {
                BigInt::from_biguint(Sign::Plus, q + 1u32)
            }
        } else {
            BigInt::from_biguint(Sign::Minus, q)
        }
    }

    pub fn context_rounded(&self, sign: bool) -> Result<Self, &'static str> {
        let sign = sign && !self.is_zero();
        round_half_even_digits(sign, self.coeff.clone(), self.exp, DEFAULT_DECIMAL_PREC)
    }

    pub fn round_ndigits(&self, ndigits: i32) -> Result<Self, &'static str> {
        let target_exp = ndigits.checked_neg().ok_or("unsupported")?;
        if target_exp.abs() > MAX_DECIMAL_EXPONENT {
            return Err("unsupported");
        }
        let rounded = if self.is_zero() || self.exp == target_exp {
            Self::zero_with_exp(self.sign, target_exp).with_coeff(self.coeff.clone())
        } else if self.exp > target_exp {
            let diff = (self.exp - target_exp) as usize;
            if diff > DEFAULT_DECIMAL_PREC {
                return Err("invalid");
            }
            Self::zero_with_exp(self.sign, target_exp).with_coeff(&self.coeff * pow10(diff))
        } else {
            let diff = (target_exp - self.exp) as usize;
            if diff > MAX_DECIMAL_DIGITS * 2 {
                Self::zero_with_exp(self.sign, target_exp)
            } else {
                let factor = pow10(diff);
                let (mut q, rem) = self.coeff.div_rem(&factor);
                let half = BigUint::from(5u32) * pow10(diff - 1);
                let round_up = match rem.cmp(&half) {
                    Ordering::Greater => true,
                    Ordering::Equal => q.is_odd(),
                    Ordering::Less => false,
                };
                if round_up {
                    q += 1u32;
                }
                Self::zero_with_exp(self.sign, target_exp).with_coeff(q)
            }
        };
        if decimal_digits_len(&rounded.coeff) > DEFAULT_DECIMAL_PREC {
            return Err("invalid");
        }
        Ok(rounded)
    }

    fn with_coeff(mut self, coeff: BigUint) -> Self {
        self.coeff = coeff;
        self
    }

    pub fn add_with_prec(&self, other: &Self, prec: usize) -> Result<Self, &'static str> {
        let min_exp = self.exp.min(other.exp);
        let diff_a = (self.exp - min_exp) as usize;
        let diff_b = (other.exp - min_exp) as usize;
        if diff_a.max(diff_b) > 512 {
            return Err("unsupported");
        }
        let mag_a = &self.coeff * pow10(diff_a);
        let mag_b = &other.coeff * pow10(diff_b);
        let sa = BigInt::from_biguint(if self.sign { Sign::Minus } else { Sign::Plus }, mag_a);
        let sb = BigInt::from_biguint(if other.sign { Sign::Minus } else { Sign::Plus }, mag_b);
        let sum = sa + sb;
        let sign = if sum.is_zero() {
            self.sign && other.sign
        } else {
            sum.is_negative()
        };
        round_half_even_digits(sign, sum.magnitude().clone(), min_exp, prec)
    }

    pub fn sub_with_prec(&self, other: &Self, prec: usize) -> Result<Self, &'static str> {
        self.add_with_prec(&other.neg(), prec)
    }

    pub fn mul_with_prec(&self, other: &Self, prec: usize) -> Result<Self, &'static str> {
        let sign = self.sign ^ other.sign;
        let exp = self.exp.checked_add(other.exp).ok_or("bounds")?;
        if self.is_zero() || other.is_zero() {
            return Ok(Self {
                sign,
                coeff: BigUint::zero(),
                exp,
            });
        }
        let coeff = &self.coeff * &other.coeff;
        round_half_even_digits(sign, coeff, exp, prec)
    }

    pub fn div_with_prec(&self, other: &Self, prec: usize) -> Result<Self, &'static str> {
        if other.is_zero() {
            return Err("division_by_zero");
        }
        let sign = self.sign ^ other.sign;
        let ideal_exp = self.exp.checked_sub(other.exp).ok_or("bounds")?;
        if self.is_zero() {
            return Ok(Self {
                sign,
                coeff: BigUint::zero(),
                exp: ideal_exp,
            });
        }
        let d_a = decimal_digits_len(&self.coeff) as i32;
        let d_b = decimal_digits_len(&other.coeff) as i32;
        let mut s = (prec as i32) + d_b - d_a - 1;
        let lower_bound = pow10(prec - 1);
        let upper_bound = pow10(prec);
        loop {
            let (num, den) = if s >= 0 {
                (&self.coeff * pow10(s as usize), other.coeff.clone())
            } else {
                (self.coeff.clone(), &other.coeff * pow10((-s) as usize))
            };
            let (q, rem) = num.div_rem(&den);
            if q < lower_bound {
                s += 1;
                continue;
            }
            if q >= upper_bound {
                s -= 1;
                continue;
            }
            let mut final_q = q;
            let mut res_exp = ideal_exp.checked_sub(s).ok_or("bounds")?;
            if rem.is_zero() {
                while res_exp < ideal_exp && (&final_q % 10u32).is_zero() {
                    final_q /= 10u32;
                    res_exp = res_exp.checked_add(1).ok_or("bounds")?;
                }
                return Ok(Self {
                    sign,
                    coeff: final_q,
                    exp: res_exp,
                });
            }
            let twice_rem = &rem * 2u32;
            let round_up = match twice_rem.cmp(&den) {
                Ordering::Greater => true,
                Ordering::Equal => final_q.is_odd(),
                Ordering::Less => false,
            };
            if round_up {
                final_q += 1u32;
                if final_q >= upper_bound {
                    final_q /= 10u32;
                    res_exp = res_exp.checked_add(1).ok_or("bounds")?;
                }
            }
            return Ok(Self {
                sign,
                coeff: final_q,
                exp: res_exp,
            });
        }
    }

    pub fn cmp_numeric(&self, other: &Self) -> Ordering {
        if self.is_zero() && other.is_zero() {
            return Ordering::Equal;
        }
        match (self.sign, other.sign) {
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            _ => {}
        }
        if self.is_zero() {
            return if other.sign {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        if other.is_zero() {
            return if self.sign {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let mag_cmp = match self.adjusted().cmp(&other.adjusted()) {
            Ordering::Equal => {
                let min_exp = self.exp.min(other.exp);
                let la = &self.coeff * pow10((self.exp - min_exp) as usize);
                let lb = &other.coeff * pow10((other.exp - min_exp) as usize);
                la.cmp(&lb)
            }
            ord => ord,
        };
        if self.sign {
            mag_cmp.reverse()
        } else {
            mag_cmp
        }
    }

    pub fn to_f64(&self) -> Result<f64, &'static str> {
        let f = self
            .to_python_string()
            .parse::<f64>()
            .map_err(|_| "invalid")?;
        if !f.is_finite() {
            return Err("bounds");
        }
        Ok(f)
    }
}

pub fn bigint_true_div_f64(num: &BigInt, den: &BigInt) -> Result<f64, &'static str> {
    if den.is_zero() {
        return Err("division_by_zero");
    }
    let sign = num.is_negative() ^ den.is_negative();
    if num.is_zero() {
        return Ok(if sign { -0.0 } else { 0.0 });
    }
    let a = num.magnitude();
    let b = den.magnitude();
    let mut e = a.bits() as i32 - b.bits() as i32;
    let cmp = if e >= 0 {
        a.cmp(&(b << (e as usize)))
    } else {
        (a << ((-e) as usize)).cmp(b)
    };
    if cmp == Ordering::Less {
        e -= 1;
    }
    if e > 1023 {
        return Err("bounds");
    }
    if e < -1075 {
        return Ok(if sign { -0.0 } else { 0.0 });
    }
    let shift = if e >= -1022 { 52 - e } else { 1074 };
    let (lhs, rhs) = if shift >= 0 {
        (a << (shift as usize), b.clone())
    } else {
        (a.clone(), b << ((-shift) as usize))
    };
    let (mut q, rem) = lhs.div_rem(&rhs);
    let twice_rem: BigUint = &rem << 1usize;
    let round_up = match twice_rem.cmp(&rhs) {
        Ordering::Greater => true,
        Ordering::Equal => q.is_odd(),
        Ordering::Less => false,
    };
    if round_up {
        q += 1u32;
    }
    let mut mant = q.to_u64().ok_or("bounds")?;
    let mut exp_unbiased = e;
    if exp_unbiased >= -1022 {
        if mant >= (1u64 << 53) {
            mant >>= 1;
            exp_unbiased += 1;
            if exp_unbiased > 1023 {
                return Err("bounds");
            }
        }
        let exp_bits = ((exp_unbiased + 1023) as u64) << 52;
        let frac_bits = mant & ((1u64 << 52) - 1);
        let sign_bit = if sign { 1u64 << 63 } else { 0 };
        Ok(f64::from_bits(sign_bit | exp_bits | frac_bits))
    } else {
        let sign_bit = if sign { 1u64 << 63 } else { 0 };
        if mant >= (1u64 << 52) {
            let exp_bits = 1u64 << 52;
            let frac_bits = mant & ((1u64 << 52) - 1);
            Ok(f64::from_bits(sign_bit | exp_bits | frac_bits))
        } else {
            Ok(f64::from_bits(sign_bit | mant))
        }
    }
}

pub fn bigint_to_f64(n: &BigInt) -> Result<f64, &'static str> {
    bigint_true_div_f64(n, &BigInt::one())
}

fn decompose_f64(f: f64) -> Option<(bool, u64, i32)> {
    if !f.is_finite() {
        return None;
    }
    let bits = f.to_bits();
    let sign = (bits >> 63) != 0;
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    if exp_bits == 0 && frac == 0 {
        Some((sign, 0, 0))
    } else if exp_bits == 0 {
        Some((sign, frac, -1074))
    } else {
        Some((sign, (1u64 << 52) | frac, exp_bits - 1075))
    }
}

pub fn cmp_f64_bigint(f: f64, i: &BigInt) -> Ordering {
    let (_, mant, e2) = decompose_f64(f).expect("finite f64");
    if mant == 0 && i.is_zero() {
        return Ordering::Equal;
    }
    let f_neg = f.is_sign_negative() && mant != 0;
    let i_neg = i.is_negative();
    match (f_neg, i_neg) {
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        _ => {}
    }
    if mant == 0 {
        return if i_neg {
            Ordering::Greater
        } else {
            Ordering::Less
        };
    }
    if i.is_zero() {
        return if f_neg {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let m = BigUint::from(mant);
    let imag = i.magnitude();
    let mag_cmp = if e2 >= 0 {
        (m << (e2 as usize)).cmp(imag)
    } else {
        m.cmp(&(imag << ((-e2) as usize)))
    };
    if f_neg { mag_cmp.reverse() } else { mag_cmp }
}

pub fn cmp_f64_decimal(f: f64, d: &DecimalValue) -> Ordering {
    let (_, mant, e2) = decompose_f64(f).expect("finite f64");
    if mant == 0 && d.is_zero() {
        return Ordering::Equal;
    }
    let f_neg = f.is_sign_negative() && mant != 0;
    let d_neg = d.sign && !d.is_zero();
    match (f_neg, d_neg) {
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        _ => {}
    }
    if mant == 0 {
        return if d_neg {
            Ordering::Greater
        } else {
            Ordering::Less
        };
    }
    if d.is_zero() {
        return if f_neg {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let mut lhs = BigUint::from(mant);
    let mut rhs = d.coeff.clone();
    if e2 >= 0 {
        lhs <<= e2 as usize;
    } else {
        rhs <<= (-e2) as usize;
    }
    if d.exp >= 0 {
        rhs *= pow10(d.exp as usize);
    } else {
        lhs *= pow10((-d.exp) as usize);
    }
    let mag_cmp = lhs.cmp(&rhs);
    if f_neg { mag_cmp.reverse() } else { mag_cmp }
}

pub fn cmp_bigint_decimal(i: &BigInt, d: &DecimalValue) -> Ordering {
    if i.is_zero() && d.is_zero() {
        return Ordering::Equal;
    }
    let i_neg = i.is_negative();
    let d_neg = d.sign && !d.is_zero();
    match (i_neg, d_neg) {
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        _ => {}
    }
    if i.is_zero() {
        return if d_neg {
            Ordering::Greater
        } else {
            Ordering::Less
        };
    }
    if d.is_zero() {
        return if i_neg {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let mag_cmp = if d.exp >= 0 {
        i.magnitude().cmp(&(&d.coeff * pow10(d.exp as usize)))
    } else {
        (i.magnitude() * pow10((-d.exp) as usize)).cmp(&d.coeff)
    };
    if i_neg { mag_cmp.reverse() } else { mag_cmp }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DateTimeKind {
    Naive(NaiveDateTime),
    Fixed(DateTime<FixedOffset>),
}

impl DateTimeKind {
    pub fn days_until(&self, end: &Self) -> Option<i64> {
        let delta = match (self, end) {
            (Self::Naive(s), Self::Naive(e)) => *e - *s,
            (Self::Fixed(s), Self::Fixed(e)) => *e - *s,
            _ => return None,
        };
        Some(timedelta_floor_days(delta))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Scalar {
    Null,
    Bool(bool),
    Int(BigInt),
    Float(f64),
    Decimal(DecimalValue),
    String(String),
    Date(NaiveDate),
    DateTime(DateTimeKind),
    Time(NaiveTime),
    List(Vec<Scalar>),
    Tuple(Vec<Scalar>),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CanonicalKey {
    Null,
    Int(BigInt),
    Rational { num: BigInt, pow2: u32, pow5: u32 },
    String(String),
    Date(NaiveDate),
    DateTimeNaive(NaiveDateTime),
    DateTimeUtc(i64, u32),
    Time(NaiveTime),
    List(Vec<CanonicalKey>),
    Tuple(Vec<CanonicalKey>),
}

fn canonical_num_key(num: BigInt, mut pow2: i32, mut pow5: i32) -> CanonicalKey {
    if num.is_zero() {
        return CanonicalKey::Int(BigInt::zero());
    }
    let sign = num.is_negative();
    let mut mag = num.magnitude().clone();
    while pow2 > 0 && mag.is_even() {
        mag >>= 1usize;
        pow2 -= 1;
    }
    while pow5 > 0 && (&mag % 5u32).is_zero() {
        mag /= 5u32;
        pow5 -= 1;
    }
    if pow2 < 0 {
        mag <<= (-pow2) as usize;
        pow2 = 0;
    }
    if pow5 < 0 {
        mag *= BigUint::from(5u32).pow((-pow5) as u32);
        pow5 = 0;
    }
    let signed = BigInt::from_biguint(if sign { Sign::Minus } else { Sign::Plus }, mag);
    if pow2 == 0 && pow5 == 0 {
        CanonicalKey::Int(signed)
    } else {
        CanonicalKey::Rational {
            num: signed,
            pow2: pow2 as u32,
            pow5: pow5 as u32,
        }
    }
}

impl Scalar {
    pub fn timestamp(raw: &str) -> Result<Self, &'static str> {
        if raw
            .split_once('.')
            .is_some_and(|(_, tail)| tail.bytes().take_while(u8::is_ascii_digit).count() > 9)
        {
            return Err("invalid");
        }
        parse_iso_datetime(raw).map(Self::DateTime).ok_or("invalid")
    }

    pub fn canonical_key(&self) -> CanonicalKey {
        match self {
            Scalar::Null => CanonicalKey::Null,
            Scalar::Bool(b) => CanonicalKey::Int(BigInt::from(if *b { 1 } else { 0 })),
            Scalar::Int(i) => CanonicalKey::Int(i.clone()),
            Scalar::Float(f) => {
                let (sign, mant, e2) = decompose_f64(*f).expect("finite f64");
                if mant == 0 {
                    CanonicalKey::Int(BigInt::zero())
                } else {
                    let signed = BigInt::from_biguint(
                        if sign { Sign::Minus } else { Sign::Plus },
                        BigUint::from(mant),
                    );
                    canonical_num_key(signed, -e2, 0)
                }
            }
            Scalar::Decimal(d) => {
                if d.is_zero() {
                    CanonicalKey::Int(BigInt::zero())
                } else {
                    let signed = BigInt::from_biguint(
                        if d.sign { Sign::Minus } else { Sign::Plus },
                        d.coeff.clone(),
                    );
                    canonical_num_key(signed, -d.exp, -d.exp)
                }
            }
            Scalar::String(s) => CanonicalKey::String(s.clone()),
            Scalar::Date(d) => CanonicalKey::Date(*d),
            Scalar::DateTime(DateTimeKind::Naive(dt)) => CanonicalKey::DateTimeNaive(*dt),
            Scalar::DateTime(DateTimeKind::Fixed(dt)) => {
                let utc = dt.naive_utc();
                CanonicalKey::DateTimeUtc(
                    utc.and_utc().timestamp(),
                    utc.and_utc().timestamp_subsec_nanos(),
                )
            }
            Scalar::Time(t) => CanonicalKey::Time(*t),
            Scalar::List(items) => {
                CanonicalKey::List(items.iter().map(Scalar::canonical_key).collect())
            }
            Scalar::Tuple(items) => {
                CanonicalKey::Tuple(items.iter().map(Scalar::canonical_key).collect())
            }
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Scalar::Null)
    }

    pub fn is_bool(&self) -> bool {
        matches!(self, Scalar::Bool(_))
    }

    pub fn to_bool(&self) -> bool {
        match self {
            Scalar::Null => false,
            Scalar::Bool(b) => *b,
            Scalar::Int(i) => !i.is_zero(),
            Scalar::Float(f) => *f != 0.0,
            Scalar::Decimal(d) => !d.is_zero(),
            Scalar::String(s) => !s.is_empty(),
            Scalar::Date(_) | Scalar::DateTime(_) | Scalar::Time(_) => true,
            Scalar::List(v) | Scalar::Tuple(v) => !v.is_empty(),
        }
    }

    pub fn to_python_string(&self) -> Result<String, &'static str> {
        Ok(match self {
            Scalar::Null => "None".to_owned(),
            Scalar::Bool(true) => "True".to_owned(),
            Scalar::Bool(false) => "False".to_owned(),
            Scalar::Int(i) => i.to_string(),
            Scalar::Float(f) => format_python_float(*f),
            Scalar::Decimal(d) => d.to_python_string(),
            Scalar::String(s) => s.clone(),
            Scalar::Date(d) => d.format("%Y-%m-%d").to_string(),
            Scalar::DateTime(DateTimeKind::Naive(dt)) => {
                if !dt.and_utc().timestamp_subsec_nanos().is_multiple_of(1000) {
                    dt.format("%Y-%m-%d %H:%M:%S%.9f").to_string()
                } else if dt.and_utc().timestamp_subsec_micros() == 0 {
                    dt.format("%Y-%m-%d %H:%M:%S").to_string()
                } else {
                    dt.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
                }
            }
            Scalar::DateTime(DateTimeKind::Fixed(dt)) => {
                let off = dt.offset().local_minus_utc();
                let sign = if off < 0 { '-' } else { '+' };
                let abs_off = off.abs();
                let oh = abs_off / 3600;
                let om = (abs_off % 3600) / 60;
                let base = if !dt.timestamp_subsec_nanos().is_multiple_of(1000) {
                    dt.format("%Y-%m-%d %H:%M:%S%.9f").to_string()
                } else if dt.timestamp_subsec_micros() == 0 {
                    dt.format("%Y-%m-%d %H:%M:%S").to_string()
                } else {
                    dt.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
                };
                format!("{base}{sign}{oh:02}:{om:02}")
            }
            Scalar::Time(t) => {
                if t.and_utc_micros_zero() {
                    t.format("%H:%M:%S").to_string()
                } else {
                    t.format("%H:%M:%S%.6f").to_string()
                }
            }
            Scalar::List(_) | Scalar::Tuple(_) => return Err("unsupported"),
        })
    }

    pub fn memory_bytes(&self) -> usize {
        std::mem::size_of::<Scalar>()
            + match self {
                Scalar::Int(i) => (i.bits() as usize).div_ceil(8),
                Scalar::Decimal(d) => (d.coeff.bits() as usize).div_ceil(8),
                Scalar::String(s) => s.len(),
                Scalar::List(items) | Scalar::Tuple(items) => {
                    items.iter().map(Scalar::memory_bytes).sum::<usize>()
                }
                _ => 0,
            }
    }
}

trait TimeMicroCheck {
    fn and_utc_micros_zero(&self) -> bool;
}

impl TimeMicroCheck for NaiveTime {
    fn and_utc_micros_zero(&self) -> bool {
        use chrono::Timelike;
        self.nanosecond() == 0
    }
}

pub fn format_python_float(f: f64) -> String {
    let abs = f.abs();
    if abs != 0.0 && !(1e-4..1e16).contains(&abs) {
        let sign = if f.is_sign_negative() { "-" } else { "" };
        let s_abs = format!("{abs:?}");
        if let Some((mant, e_str)) = s_abs.split_once('e')
            && let Ok(exp_val) = e_str.parse::<i32>()
        {
            return format!("{sign}{mant}e{exp_val:+03}");
        }
        let digits_only: String = s_abs.chars().filter(|c| c.is_ascii_digit()).collect();
        let trimmed = digits_only.trim_start_matches('0').trim_end_matches('0');
        let exp_val = if let Some(dot) = s_abs.find('.') {
            if let Some(first_nz) = s_abs.find(|c: char| c.is_ascii_digit() && c != '0') {
                if first_nz < dot {
                    (dot - first_nz - 1) as i32
                } else {
                    -((first_nz - dot) as i32)
                }
            } else {
                0
            }
        } else {
            0
        };
        if !trimmed.is_empty() {
            return if trimmed.len() == 1 {
                format!("{sign}{trimmed}e{exp_val:+03}")
            } else {
                format!("{sign}{}.{}e{exp_val:+03}", &trimmed[..1], &trimmed[1..])
            };
        }
    }
    format!("{f:?}")
}

#[derive(Clone, Debug)]
pub enum NumOperand<'a> {
    Int(BigInt),
    Float(f64),
    Decimal(&'a DecimalValue),
}

pub fn as_numeric(scalar: &Scalar) -> Option<NumOperand<'_>> {
    match scalar {
        Scalar::Bool(b) => Some(NumOperand::Int(BigInt::from(if *b { 1 } else { 0 }))),
        Scalar::Int(i) => Some(NumOperand::Int(i.clone())),
        Scalar::Float(f) => Some(NumOperand::Float(*f)),
        Scalar::Decimal(d) => Some(NumOperand::Decimal(d)),
        _ => None,
    }
}

enum NumRef<'a> {
    Bool(bool),
    Int(&'a BigInt),
    Float(f64),
    Decimal(&'a DecimalValue),
}

fn as_num_ref(scalar: &Scalar) -> Option<NumRef<'_>> {
    match scalar {
        Scalar::Bool(b) => Some(NumRef::Bool(*b)),
        Scalar::Int(i) => Some(NumRef::Int(i)),
        Scalar::Float(f) => Some(NumRef::Float(*f)),
        Scalar::Decimal(d) => Some(NumRef::Decimal(d)),
        _ => None,
    }
}

fn cmp_bool_bigint(b: bool, i: &BigInt) -> Ordering {
    match i.sign() {
        Sign::Minus => Ordering::Greater,
        Sign::NoSign => {
            if b {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        }
        Sign::Plus => {
            if !b {
                Ordering::Less
            } else if i.bits() == 1 {
                Ordering::Equal
            } else {
                Ordering::Less
            }
        }
    }
}

fn cmp_bool_decimal(b: bool, d: &DecimalValue) -> Ordering {
    if b {
        cmp_bigint_decimal(&BigInt::one(), d)
    } else if d.is_zero() {
        Ordering::Equal
    } else if d.sign {
        Ordering::Greater
    } else {
        Ordering::Less
    }
}

pub fn cmp_scalars(left: &Scalar, right: &Scalar) -> Result<Ordering, &'static str> {
    if let (Some(nl), Some(nr)) = (as_num_ref(left), as_num_ref(right)) {
        return Ok(match (nl, nr) {
            (NumRef::Bool(a), NumRef::Bool(b)) => a.cmp(&b),
            (NumRef::Bool(a), NumRef::Int(b)) => cmp_bool_bigint(a, b),
            (NumRef::Int(a), NumRef::Bool(b)) => cmp_bool_bigint(b, a).reverse(),
            (NumRef::Bool(a), NumRef::Float(b)) => {
                cmp_f64_bigint(b, &BigInt::from(u8::from(a))).reverse()
            }
            (NumRef::Float(a), NumRef::Bool(b)) => cmp_f64_bigint(a, &BigInt::from(u8::from(b))),
            (NumRef::Bool(a), NumRef::Decimal(b)) => cmp_bool_decimal(a, b),
            (NumRef::Decimal(a), NumRef::Bool(b)) => cmp_bool_decimal(b, a).reverse(),
            (NumRef::Int(a), NumRef::Int(b)) => a.cmp(b),
            (NumRef::Float(a), NumRef::Float(b)) => a.partial_cmp(&b).ok_or("invalid")?,
            (NumRef::Decimal(a), NumRef::Decimal(b)) => a.cmp_numeric(b),
            (NumRef::Float(a), NumRef::Int(b)) => cmp_f64_bigint(a, b),
            (NumRef::Int(a), NumRef::Float(b)) => cmp_f64_bigint(b, a).reverse(),
            (NumRef::Float(a), NumRef::Decimal(b)) => cmp_f64_decimal(a, b),
            (NumRef::Decimal(a), NumRef::Float(b)) => cmp_f64_decimal(b, a).reverse(),
            (NumRef::Int(a), NumRef::Decimal(b)) => cmp_bigint_decimal(a, b),
            (NumRef::Decimal(a), NumRef::Int(b)) => cmp_bigint_decimal(b, a).reverse(),
        });
    }
    match (left, right) {
        (Scalar::String(a), Scalar::String(b)) => Ok(a.cmp(b)),
        (Scalar::Date(a), Scalar::Date(b)) => Ok(a.cmp(b)),
        (Scalar::Time(a), Scalar::Time(b)) => Ok(a.cmp(b)),
        (Scalar::DateTime(DateTimeKind::Naive(a)), Scalar::DateTime(DateTimeKind::Naive(b))) => {
            Ok(a.cmp(b))
        }
        (Scalar::DateTime(DateTimeKind::Fixed(a)), Scalar::DateTime(DateTimeKind::Fixed(b))) => {
            Ok(a.cmp(b))
        }
        _ => Err("type_mismatch"),
    }
}

pub fn eq_scalars(left: &Scalar, right: &Scalar) -> bool {
    match (left, right) {
        (Scalar::Null, Scalar::Null) => true,
        (Scalar::Null, _) | (_, Scalar::Null) => false,
        (Scalar::List(a), Scalar::List(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| eq_scalars(x, y))
        }
        (Scalar::Tuple(a), Scalar::Tuple(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| eq_scalars(x, y))
        }
        _ => cmp_scalars(left, right).is_ok_and(|o| o == Ordering::Equal),
    }
}

fn ascii_digits(bytes: &[u8], start: usize, count: usize) -> Option<u32> {
    let slice = bytes.get(start..start + count)?;
    slice.iter().try_fold(0u32, |acc, b| {
        b.is_ascii_digit().then(|| acc * 10 + u32::from(b - b'0'))
    })
}

pub fn in_python_date_range(date: NaiveDate) -> bool {
    (1..=9999).contains(&date.year())
}

pub fn python_date_fromisoformat(raw: &str) -> Option<NaiveDate> {
    let bytes = raw.as_bytes();
    if !matches!(bytes.len(), 7 | 8 | 10) {
        return None;
    }
    let year = i32::try_from(ascii_digits(bytes, 0, 4)?).ok()?;
    let separated = bytes.get(4) == Some(&b'-');
    let mut pos = 4 + usize::from(separated);
    let date = if bytes.get(pos) == Some(&b'W') {
        let week = ascii_digits(bytes, pos + 1, 2)?;
        pos += 3;
        let day = if pos < bytes.len() {
            if separated {
                if bytes[pos] != b'-' {
                    return None;
                }
                pos += 1;
            }
            ascii_digits(bytes, pos, 1)?
        } else {
            1
        };
        let weekday = chrono::Weekday::try_from(u8::try_from(day.checked_sub(1)?).ok()?).ok()?;
        NaiveDate::from_isoywd_opt(year, week, weekday)?
    } else {
        let month = ascii_digits(bytes, pos, 2)?;
        pos += 2;
        if separated {
            if bytes.get(pos) != Some(&b'-') {
                return None;
            }
            pos += 1;
        }
        let day = ascii_digits(bytes, pos, 2)?;
        NaiveDate::from_ymd_opt(year, month, day)?
    };
    in_python_date_range(date).then_some(date)
}

pub fn parse_wire_date(raw: &str) -> Option<NaiveDate> {
    if raw.len() == 10 && raw.as_bytes()[4] == b'-' && raw.as_bytes()[7] == b'-' {
        python_date_fromisoformat(raw)
    } else {
        None
    }
}

fn parse_naive_datetime_19(raw: &str) -> Option<NaiveDateTime> {
    let bytes = raw.as_bytes();
    if bytes.len() != 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year = i32::try_from(ascii_digits(bytes, 0, 4)?).ok()?;
    let month = ascii_digits(bytes, 5, 2)?;
    let day = ascii_digits(bytes, 8, 2)?;
    let date = NaiveDate::from_ymd_opt(year, month, day)?;
    if !in_python_date_range(date) {
        return None;
    }
    date.and_hms_opt(
        ascii_digits(bytes, 11, 2)?,
        ascii_digits(bytes, 14, 2)?,
        ascii_digits(bytes, 17, 2)?,
    )
}

pub fn parse_iso_datetime(raw: &str) -> Option<DateTimeKind> {
    if let Some(dt) = parse_naive_datetime_19(raw) {
        return Some(DateTimeKind::Naive(dt));
    }
    let normalized: Cow<'_, str> = if raw.contains(' ') {
        Cow::Owned(raw.replace(' ', "T"))
    } else {
        Cow::Borrowed(raw)
    };
    if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
        return Some(DateTimeKind::Fixed(dt));
    }
    if let Ok(dt) = DateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S%.f%:z") {
        return Some(DateTimeKind::Fixed(dt));
    }
    if let Ok(dt) = DateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S%:z") {
        return Some(DateTimeKind::Fixed(dt));
    }
    if let Ok(dt) = NaiveDateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S%.f") {
        return Some(DateTimeKind::Naive(dt));
    }
    if let Ok(dt) = NaiveDateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S") {
        return Some(DateTimeKind::Naive(dt));
    }
    None
}

pub fn parse_iso_time(raw: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(raw, "%H:%M:%S%.f")
        .or_else(|_| NaiveTime::parse_from_str(raw, "%H:%M:%S"))
        .ok()
}

pub fn parse_date_diff_operand(raw: &str) -> Option<DateTimeKind> {
    if let Some(date) = python_date_fromisoformat(raw) {
        return Some(DateTimeKind::Naive(date.and_time(NaiveTime::MIN)));
    }
    let date = parse_wire_date(raw.get(..10)?)?;
    let time = raw.get(11..)?;
    if !matches!(raw.as_bytes()[10], b'T' | b' ') {
        return None;
    }
    if time.len() == 8 && time.as_bytes()[2] == b':' && time.as_bytes()[5] == b':' {
        let clock = time.as_bytes();
        return date
            .and_hms_opt(
                ascii_digits(clock, 0, 2)?,
                ascii_digits(clock, 3, 2)?,
                ascii_digits(clock, 6, 2)?,
            )
            .map(DateTimeKind::Naive);
    }
    parse_iso_datetime(raw)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScalarTag {
    Null,
    Bool,
    Int,
    Float,
    Decimal,
    String,
    Date,
    DateTime,
    Time,
    Unknown,
}

impl ScalarTag {
    pub fn from_tag(tag: &str) -> Self {
        match tag {
            "null" => Self::Null,
            "bool" => Self::Bool,
            "int" => Self::Int,
            "float" => Self::Float,
            "decimal" => Self::Decimal,
            "string" => Self::String,
            "date" => Self::Date,
            "datetime" | "timestamp" => Self::DateTime,
            "time" => Self::Time,
            _ => Self::Unknown,
        }
    }
}

pub fn parse_tagged_scalar_cow(
    tag: ScalarTag,
    raw: Cow<'_, str>,
    max_cell_bytes: usize,
) -> Result<Scalar, &'static str> {
    if raw.len() > max_cell_bytes.min(MAX_SCALAR_BYTES) {
        return Err("bounds");
    }
    match tag {
        ScalarTag::Int => {
            let digits_count = raw.trim_start_matches(['+', '-']).len();
            if digits_count == 0 || digits_count > MAX_BIGINT_DIGITS {
                return Err("bounds");
            }
            let parsed = raw.parse::<BigInt>().map_err(|_| "invalid")?;
            Ok(Scalar::Int(parsed))
        }
        ScalarTag::Float => {
            let parsed = raw.parse::<f64>().map_err(|_| "invalid")?;
            if !parsed.is_finite() {
                return Err("invalid");
            }
            Ok(Scalar::Float(parsed))
        }
        ScalarTag::Decimal => Ok(Scalar::Decimal(DecimalValue::parse(&raw)?)),
        ScalarTag::String => Ok(Scalar::String(raw.into_owned())),
        ScalarTag::Date => parse_wire_date(&raw).map(Scalar::Date).ok_or("invalid"),
        ScalarTag::DateTime => Scalar::timestamp(&raw),
        ScalarTag::Time => parse_iso_time(&raw).map(Scalar::Time).ok_or("invalid"),
        ScalarTag::Null | ScalarTag::Bool | ScalarTag::Unknown => Err("invalid"),
    }
}

pub fn parse_tagged_scalar(
    value: &Value,
    max_cell_bytes: usize,
    allow_seq: bool,
) -> Result<Scalar, &'static str> {
    let map = value.as_object().ok_or("invalid")?;
    let kind = map.get("type").and_then(Value::as_str).ok_or("invalid")?;
    if kind == "null" {
        return if map.len() == 1 {
            Ok(Scalar::Null)
        } else {
            Err("invalid")
        };
    }
    if map.len() != 2 || !map.contains_key("value") {
        return Err("invalid");
    }
    let inner = &map["value"];
    if kind == "bool" {
        return inner.as_bool().map(Scalar::Bool).ok_or("invalid");
    }
    if allow_seq && (kind == "list" || kind == "tuple") {
        let items = inner.as_array().ok_or("invalid")?;
        if items.len() > 4096 {
            return Err("bounds");
        }
        let mut parsed = Vec::with_capacity(items.len());
        for item in items {
            parsed.push(parse_tagged_scalar(item, max_cell_bytes, false)?);
        }
        return Ok(if kind == "list" {
            Scalar::List(parsed)
        } else {
            Scalar::Tuple(parsed)
        });
    }
    let raw = inner.as_str().ok_or("invalid")?;
    parse_tagged_scalar_cow(
        ScalarTag::from_tag(kind),
        Cow::Borrowed(raw),
        max_cell_bytes,
    )
}

fn format_date(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

fn format_datetime_naive(dt: &NaiveDateTime) -> String {
    if !dt.and_utc().timestamp_subsec_nanos().is_multiple_of(1000) {
        dt.format("%Y-%m-%dT%H:%M:%S%.9f").to_string()
    } else if dt.and_utc().timestamp_subsec_micros() == 0 {
        dt.format("%Y-%m-%dT%H:%M:%S").to_string()
    } else {
        dt.format("%Y-%m-%dT%H:%M:%S%.6f").to_string()
    }
}

fn format_datetime_fixed(dt: &DateTime<FixedOffset>) -> String {
    if !dt.timestamp_subsec_nanos().is_multiple_of(1000) {
        dt.format("%Y-%m-%dT%H:%M:%S%.9f%:z").to_string()
    } else if dt.timestamp_subsec_micros() == 0 {
        dt.format("%Y-%m-%dT%H:%M:%S%:z").to_string()
    } else {
        dt.format("%Y-%m-%dT%H:%M:%S%.6f%:z").to_string()
    }
}

fn format_time(t: NaiveTime) -> String {
    if t.and_utc_micros_zero() {
        t.format("%H:%M:%S").to_string()
    } else {
        t.format("%H:%M:%S%.6f").to_string()
    }
}

pub struct TaggedScalar<'a> {
    scalar: &'a Scalar,
    failure: &'a Cell<Option<&'static str>>,
}

impl<'a> TaggedScalar<'a> {
    pub fn new(scalar: &'a Scalar, failure: &'a Cell<Option<&'static str>>) -> Self {
        Self { scalar, failure }
    }
}

struct TaggedScalarSeq<'a> {
    items: &'a [Scalar],
    failure: &'a Cell<Option<&'static str>>,
}

impl Serialize for TaggedScalarSeq<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.items.len()))?;
        for item in self.items {
            seq.serialize_element(&TaggedScalar::new(item, self.failure))?;
        }
        seq.end()
    }
}

fn serialize_tagged_pair<S: Serializer>(
    serializer: S,
    tag: &str,
    value: &str,
) -> Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(Some(2))?;
    map.serialize_entry("type", tag)?;
    map.serialize_entry("value", value)?;
    map.end()
}

fn ser_fail<E: ser::Error>(failure: &Cell<Option<&'static str>>, code: &'static str) -> E {
    failure.set(Some(code));
    E::custom(code)
}

impl Serialize for TaggedScalar<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.scalar {
            Scalar::Null => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("type", "null")?;
                map.end()
            }
            Scalar::Bool(b) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("type", "bool")?;
                map.serialize_entry("value", b)?;
                map.end()
            }
            Scalar::Int(i) => {
                let s = i.to_string();
                if s.trim_start_matches('-').len() > MAX_BIGINT_DIGITS {
                    return Err(ser_fail(self.failure, "bounds"));
                }
                serialize_tagged_pair(serializer, "int", &s)
            }
            Scalar::Float(f) => {
                if !f.is_finite() {
                    return Err(ser_fail(self.failure, "invalid"));
                }
                serialize_tagged_pair(serializer, "float", &format_python_float(*f))
            }
            Scalar::Decimal(d) => {
                serialize_tagged_pair(serializer, "decimal", &d.to_python_string())
            }
            Scalar::String(s) => {
                if s.len() > MAX_SCALAR_BYTES {
                    return Err(ser_fail(self.failure, "bounds"));
                }
                serialize_tagged_pair(serializer, "string", s.as_str())
            }
            Scalar::Date(d) => serialize_tagged_pair(serializer, "date", &format_date(*d)),
            Scalar::DateTime(DateTimeKind::Naive(dt)) => {
                serialize_tagged_pair(serializer, "datetime", &format_datetime_naive(dt))
            }
            Scalar::DateTime(DateTimeKind::Fixed(dt)) => {
                serialize_tagged_pair(serializer, "datetime", &format_datetime_fixed(dt))
            }
            Scalar::Time(t) => serialize_tagged_pair(serializer, "time", &format_time(*t)),
            Scalar::List(items) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("type", "list")?;
                map.serialize_entry(
                    "value",
                    &TaggedScalarSeq {
                        items,
                        failure: self.failure,
                    },
                )?;
                map.end()
            }
            Scalar::Tuple(items) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("type", "tuple")?;
                map.serialize_entry(
                    "value",
                    &TaggedScalarSeq {
                        items,
                        failure: self.failure,
                    },
                )?;
                map.end()
            }
        }
    }
}

pub fn encode_tagged_scalar(scalar: &Scalar) -> Result<Value, &'static str> {
    let mut map = Map::new();
    match scalar {
        Scalar::Null => {
            map.insert("type".to_owned(), Value::String("null".to_owned()));
        }
        Scalar::Bool(b) => {
            map.insert("type".to_owned(), Value::String("bool".to_owned()));
            map.insert("value".to_owned(), Value::Bool(*b));
        }
        Scalar::Int(i) => {
            let s = i.to_string();
            if s.trim_start_matches('-').len() > MAX_BIGINT_DIGITS {
                return Err("bounds");
            }
            map.insert("type".to_owned(), Value::String("int".to_owned()));
            map.insert("value".to_owned(), Value::String(s));
        }
        Scalar::Float(f) => {
            if !f.is_finite() {
                return Err("invalid");
            }
            map.insert("type".to_owned(), Value::String("float".to_owned()));
            map.insert("value".to_owned(), Value::String(format_python_float(*f)));
        }
        Scalar::Decimal(d) => {
            map.insert("type".to_owned(), Value::String("decimal".to_owned()));
            map.insert("value".to_owned(), Value::String(d.to_python_string()));
        }
        Scalar::String(s) => {
            if s.len() > MAX_SCALAR_BYTES {
                return Err("bounds");
            }
            map.insert("type".to_owned(), Value::String("string".to_owned()));
            map.insert("value".to_owned(), Value::String(s.clone()));
        }
        Scalar::Date(d) => {
            map.insert("type".to_owned(), Value::String("date".to_owned()));
            map.insert("value".to_owned(), Value::String(format_date(*d)));
        }
        Scalar::DateTime(DateTimeKind::Naive(dt)) => {
            map.insert("type".to_owned(), Value::String("datetime".to_owned()));
            map.insert("value".to_owned(), Value::String(format_datetime_naive(dt)));
        }
        Scalar::DateTime(DateTimeKind::Fixed(dt)) => {
            map.insert("type".to_owned(), Value::String("datetime".to_owned()));
            map.insert("value".to_owned(), Value::String(format_datetime_fixed(dt)));
        }
        Scalar::Time(t) => {
            map.insert("type".to_owned(), Value::String("time".to_owned()));
            map.insert("value".to_owned(), Value::String(format_time(*t)));
        }
        Scalar::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(encode_tagged_scalar(item)?);
            }
            return Ok(json!({"type": "list", "value": out}));
        }
        Scalar::Tuple(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(encode_tagged_scalar(item)?);
            }
            return Ok(json!({"type": "tuple", "value": out}));
        }
    }
    Ok(Value::Object(map))
}

pub fn timedelta_floor_days(delta: TimeDelta) -> i64 {
    let secs = delta.num_seconds();
    let floor_secs = if delta.subsec_nanos() < 0 {
        secs - 1
    } else {
        secs
    };
    floor_secs.div_euclid(86_400)
}

fn python_timedelta(unit: &str, count: i64) -> Result<TimeDelta, &'static str> {
    let delta = match unit {
        "days" => TimeDelta::try_days(count),
        "weeks" => TimeDelta::try_weeks(count),
        "hours" => TimeDelta::try_hours(count),
        "minutes" => TimeDelta::try_minutes(count),
        "seconds" => TimeDelta::try_seconds(count),
        "milliseconds" => TimeDelta::try_milliseconds(count),
        "microseconds" => Some(TimeDelta::microseconds(count)),
        _ => return Err("invalid"),
    }
    .ok_or("bounds")?;
    if timedelta_floor_days(delta).abs() > 999_999_999 {
        return Err("bounds");
    }
    Ok(delta)
}

pub fn add_timedelta_to_date(
    d: NaiveDate,
    unit: &str,
    count: i64,
) -> Result<NaiveDate, &'static str> {
    let days = timedelta_floor_days(python_timedelta(unit, count)?);
    let out = d
        .checked_add_signed(TimeDelta::try_days(days).ok_or("bounds")?)
        .ok_or("bounds")?;
    if in_python_date_range(out) {
        Ok(out)
    } else {
        Err("bounds")
    }
}

pub fn add_timedelta_to_datetime(
    dt: &DateTimeKind,
    unit: &str,
    count: i64,
) -> Result<DateTimeKind, &'static str> {
    let delta = python_timedelta(unit, count)?;
    let out = match dt {
        DateTimeKind::Naive(naive) => naive.checked_add_signed(delta).map(DateTimeKind::Naive),
        DateTimeKind::Fixed(fixed) => fixed.checked_add_signed(delta).map(DateTimeKind::Fixed),
    }
    .ok_or("bounds")?;
    let local_date = match &out {
        DateTimeKind::Naive(naive) => naive.date(),
        DateTimeKind::Fixed(fixed) => fixed.naive_local().date(),
    };
    if in_python_date_range(local_date) {
        Ok(out)
    } else {
        Err("bounds")
    }
}
