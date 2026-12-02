// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! CLDR's plural rules, parsed and asked of a number.

/// The operands a rule can ask about, taken off a formatted number.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Operands {
    /// The absolute value.
    pub(crate) n: f64,
    /// The integer part.
    pub(crate) i: u64,
    /// How many places after the point are written, trailing zeros included.
    pub(crate) v: u32,
    /// The same, trailing zeros dropped.
    pub(crate) w: u32,
    /// The written fraction digits as an integer, trailing zeros included.
    pub(crate) f: u64,
    /// The same, trailing zeros dropped.
    pub(crate) t: u64,
    /// The compact or scientific exponent, which is zero for an ordinary number.
    pub(crate) e: i32,
}

impl Operands {
    /// The operands of a number, from the string it was formatted as.
    ///
    /// From the string, since `v` and `w` are about what was written. `exponent` is the compact
    /// power of ten, the operands being those of the number it stands for.
    pub(crate) fn of(formatted: &str, exponent: i32) -> Self {
        let digits = shifted(formatted.trim_start_matches('-'), exponent);
        let (whole, fraction) = match digits.find('.') {
            Some(at) => (&digits[..at], &digits[at + 1..]),
            None => (digits.as_str(), ""),
        };
        let trimmed = fraction.trim_end_matches('0');
        Self {
            n: digits.parse().unwrap_or(f64::MAX),
            i: whole.parse().unwrap_or(u64::MAX),
            v: fraction.len() as u32,
            w: trimmed.len() as u32,
            f: fraction.parse().unwrap_or(0),
            t: trimmed.parse().unwrap_or(0),
            e: exponent,
        }
    }

    /// The same, for a number written in compact notation.
    ///
    /// The rule asks about the digits on the page, so the exponent is kept as `c`, not multiplied
    /// in.
    pub(crate) fn compact(formatted: &str, exponent: i32) -> Self {
        Self {
            e: exponent,
            ..Self::of(formatted, 0)
        }
    }
}

/// The category a number takes under one rule set.
///
/// The rules are tried in order and the first that holds wins. A number that matches none is
/// `other`, which every language has and no rule set states.
pub(crate) fn select(
    rules: &'static [(crate::generated::cldr::Str, crate::generated::cldr::Str)],
    operands: &Operands,
) -> &'static str {
    for (category, condition) in &parsed(rules).rules {
        if condition
            .iter()
            .any(|clause| clause.iter().all(|relation| relation.holds(operands)))
        {
            return category;
        }
    }
    "other"
}

/// The digits a compact mantissa stands for, its point moved right by the exponent.
///
/// Missing places become zeros, extra ones stay in the fraction, as `1.0001` scaled by three is
/// `1000.1`.
pub(super) fn shifted(digits: &str, exponent: i32) -> String {
    if exponent <= 0 {
        return digits.to_string();
    }
    let (whole, fraction) = match digits.find('.') {
        Some(at) => (&digits[..at], &digits[at + 1..]),
        None => (digits, ""),
    };
    let moved = (exponent as usize).min(fraction.len());
    let mut out = String::with_capacity(digits.len() + exponent as usize);
    out.push_str(whole);
    out.push_str(&fraction[..moved]);
    out.push_str(&"0".repeat(exponent as usize - moved));
    if moved < fraction.len() {
        out.push('.');
        out.push_str(&fraction[moved..]);
    }
    out
}

/// One rule set, parsed, its categories in trial order.
///
/// Each with its condition as an or-list of and-lists of relations.
pub(super) struct Rules {
    pub(super) rules: Vec<(&'static str, Vec<Vec<Relation>>)>,
}

/// `relation = expr ('=' | '!=') range_list`, with `expr = operand (('mod' | '%') value)?`.
///
/// A relation the text did not parse is one that never holds, as it never held when the text
/// was read at every call.
pub(super) struct Relation {
    pub(super) operand: char,
    pub(super) modulus: Option<u64>,
    pub(super) negated: bool,
    /// `range = value '..' value`, or a single value as a range of one.
    pub(super) ranges: Vec<(f64, f64)>,
    pub(super) parsed: bool,
}

/// The rule sets parsed once each, as every formatted number asks for its category.
///
/// Found by their table entry. A slice from nowhere in the tables, a test's, is parsed and kept.
pub(super) fn parsed(
    rules: &'static [(crate::generated::cldr::Str, crate::generated::cldr::Str)],
) -> &'static Rules {
    use crate::generated::cldr::{ORDINAL_RULES, PLURAL_RULES};
    use std::sync::OnceLock;
    static PARSED: OnceLock<Box<[OnceLock<Rules>]>> = OnceLock::new();
    let table = PARSED.get_or_init(|| {
        (0..PLURAL_RULES.len() + ORDINAL_RULES.len())
            .map(|_| OnceLock::new())
            .collect()
    });
    let index = PLURAL_RULES
        .iter()
        .position(|set| std::ptr::eq(set.get(), rules))
        .or_else(|| {
            ORDINAL_RULES
                .iter()
                .position(|set| std::ptr::eq(set.get(), rules))
                .map(|at| at + PLURAL_RULES.len())
        });
    match index {
        Some(index) => table[index].get_or_init(|| Rules::parse(rules)),
        None => Box::leak(Box::new(Rules::parse(rules))),
    }
}

impl Rules {
    pub(super) fn parse(
        rules: &[(crate::generated::cldr::Str, crate::generated::cldr::Str)],
    ) -> Self {
        let rules = rules
            .iter()
            .map(|(category, condition)| {
                let category = match category.get() {
                    "zero" => "zero",
                    "one" => "one",
                    "two" => "two",
                    "few" => "few",
                    "many" => "many",
                    _ => "other",
                };
                // `condition = and_condition ('or' and_condition)*`, and
                // `and_condition = relation ('and' relation)*`.
                let clauses = condition
                    .get()
                    .split(" or ")
                    .map(|clause| clause.split(" and ").map(Relation::parse).collect())
                    .collect();
                (category, clauses)
            })
            .collect();
        Self { rules }
    }
}

impl Relation {
    pub(super) fn parse(text: &str) -> Self {
        let never = Self {
            operand: ' ',
            modulus: None,
            negated: false,
            ranges: Vec::new(),
            parsed: false,
        };
        let (expression, wanted, negated) = match text.split_once("!=") {
            Some((left, right)) => (left, right, true),
            None => match text.split_once('=') {
                Some((left, right)) => (left, right, false),
                None => return never,
            },
        };
        let expression = expression.trim();
        let (name, modulus) = match expression.split_once('%') {
            Some((left, right)) => (left.trim(), right.trim().parse::<f64>().ok()),
            None => match expression.split_once(" mod ") {
                Some((left, right)) => (left.trim(), right.trim().parse::<f64>().ok()),
                None => (expression, None),
            },
        };
        // A modulus is a whole number in every rule CLDR publishes. One that is not, or is zero, is
        // no modulus at all.
        let modulus = modulus
            .filter(|value| {
                value.fract() == 0.0 && *value >= 1.0 && *value < 9_007_199_254_740_992.0
            })
            .map(|value| value as u64);
        let ranges = wanted
            .split(',')
            .filter_map(|part| {
                let part = part.trim();
                match part.split_once("..") {
                    Some((low, high)) => Some((
                        low.trim().parse::<f64>().ok()?,
                        high.trim().parse::<f64>().ok()?,
                    )),
                    None => part.parse::<f64>().ok().map(|value| (value, value)),
                }
            })
            .collect();
        Self {
            operand: name.chars().next().unwrap_or(' '),
            modulus,
            negated,
            ranges,
            parsed: true,
        }
    }

    pub(super) fn holds(&self, operands: &Operands) -> bool {
        if !self.parsed {
            return false;
        }
        let value = self.value(operands);
        // A range holds only integers, `n = 2..4` is false for `2.5`, which is what makes Polish's
        // `few` category exclude it. A single value is exact.
        let matched = self.ranges.iter().any(|&(low, high)| {
            if low == high {
                value == low
            } else {
                value.fract() == 0.0 && value >= low && value <= high
            }
        });
        matched != self.negated
    }

    /// The expression's value as the rule language sees it, a number.
    ///
    /// Only `n` may have a fraction. Remainders are taken in integers wherever the operand is one.
    pub(super) fn value(&self, operands: &Operands) -> f64 {
        let whole: u64 = match self.operand {
            'n' => {
                let n = operands.n;
                return match self.modulus {
                    None => n,
                    Some(modulus) if n.fract() == 0.0 && n < 9_007_199_254_740_992.0 => {
                        ((n as u64) % modulus) as f64
                    }
                    Some(modulus) => fractional_remainder(n, modulus),
                };
            }
            'i' => operands.i,
            'v' => u64::from(operands.v),
            'w' => u64::from(operands.w),
            'f' => operands.f,
            't' => operands.t,
            'c' | 'e' => {
                let exponent = i64::from(operands.e);
                return match self.modulus {
                    Some(modulus) => (exponent % modulus as i64) as f64,
                    None => exponent as f64,
                };
            }
            _ => 0,
        };
        match self.modulus {
            Some(modulus) => (whole % modulus) as f64,
            None => whole as f64,
        }
    }
}

/// `n % 10` for a fractional or very large `n`, the library's remainder.
///
/// Out of line, so it runs only for such an `n`.
#[cold]
#[inline(never)]
pub(super) fn fractional_remainder(n: f64, modulus: u64) -> f64 {
    n % modulus as f64
}
