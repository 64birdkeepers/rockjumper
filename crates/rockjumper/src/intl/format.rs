// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Laying a number out, CLDR's patterns, and the parts `formatToParts` reports.
//!
//! A [`Pattern`] is one of a locale's patterns parsed, as `#,##0.###` or `¤#,##0.00;(¤#,##0.00)`.
//! The formatter produces the parts, and the string is the parts joined, so `formatToParts` loses
//! nothing.

use super::number::{self, Decimal, Rounded};
use super::plural;
use crate::generated::cldr::NumberLocale;

/// What a piece of formatted output is.
///
/// The names are the ones `formatToParts` reports, because that is what they are for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Literal,
    Integer,
    Group,
    Decimal,
    Fraction,
    MinusSign,
    PlusSign,
    PercentSign,
    Currency,
    Unit,
    Compact,
    ExponentSeparator,
    ExponentMinusSign,
    ExponentInteger,
    Nan,
    Infinity,
    ApproximatelySign,
    /// A range's two halves, and what they have in common.
    StartRange,
    EndRange,
    Shared,
}

impl Kind {
    /// The name `formatToParts` gives this.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Literal => "literal",
            Self::Integer => "integer",
            Self::Group => "group",
            Self::Decimal => "decimal",
            Self::Fraction => "fraction",
            Self::MinusSign => "minusSign",
            Self::PlusSign => "plusSign",
            Self::PercentSign => "percentSign",
            Self::Currency => "currency",
            Self::Unit => "unit",
            Self::Compact => "compact",
            Self::ExponentSeparator => "exponentSeparator",
            Self::ExponentMinusSign => "exponentMinusSign",
            Self::ExponentInteger => "exponentInteger",
            Self::Nan => "nan",
            Self::Infinity => "infinity",
            Self::ApproximatelySign => "approximatelySign",
            Self::StartRange => "startRange",
            Self::EndRange => "endRange",
            Self::Shared => "shared",
        }
    }
}

/// One piece of output.
#[derive(Clone, Debug)]
pub(crate) struct Part {
    pub(crate) kind: Kind,
    pub(crate) text: String,
    /// Which half of a range this came from, for `formatRangeToParts`.
    pub(crate) source: Kind,
}

impl Part {
    fn new(kind: Kind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            source: Kind::Shared,
        }
    }
}

/// A CLDR number pattern, parsed.
#[derive(Clone, Debug, Default)]
pub(crate) struct Pattern {
    /// The text before and after the number, with `¤` and `%` still in it.
    pub(crate) prefix: String,
    pub(crate) suffix: String,
    /// The negative subpattern, when the locale writes one, `(¤#,##0.00)` for accounting.
    pub(crate) negative: Option<(String, String)>,
    /// How many digits in the last group, and in the ones before it. Zero means no grouping.
    pub(crate) primary_group: usize,
    pub(crate) secondary_group: usize,
    pub(crate) min_integer: usize,
    pub(crate) min_fraction: usize,
    pub(crate) max_fraction: usize,
    /// Whether the digits are written at all.
    ///
    /// Only a unit's pattern says no, in languages that count in the word, as Arabic's `ساعتان` for
    /// two hours. CLDR writes those forms without a `{0}`.
    pub(crate) digits: bool,
}

/// Parses one CLDR pattern, which may carry a negative subpattern after a `;`.
pub(crate) fn parse_pattern(text: &str) -> Pattern {
    let (positive, negative) = match split_unquoted(text, ';') {
        Some((left, right)) => (left, Some(right)),
        None => (text, None),
    };
    let (prefix, body, suffix) = split_affixes(positive);
    let mut pattern = Pattern {
        prefix,
        suffix,
        digits: true,
        ..Pattern::default()
    };
    describe(&body, &mut pattern);
    if let Some(negative) = negative {
        let (prefix, _, suffix) = split_affixes(negative);
        pattern.negative = Some((prefix, suffix));
    }
    pattern
}

/// Splits on a character that is not inside quotes.
fn split_unquoted(text: &str, wanted: char) -> Option<(&str, &str)> {
    let mut quoted = false;
    for (at, c) in text.char_indices() {
        if c == '\'' {
            quoted = !quoted;
        } else if c == wanted && !quoted {
            return Some((&text[..at], &text[at + c.len_utf8()..]));
        }
    }
    None
}

/// The text before the digits, the digits, and the text after.
///
/// The numeric part is the run of `#`, `0`, `.` and `,`, the rest literal but `¤` and `%`. Quotes
/// are removed here.
fn split_affixes(text: &str) -> (String, String, String) {
    let mut prefix = String::new();
    let mut body = String::new();
    let mut suffix = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    let mut seen_body = false;
    while let Some(c) = chars.next() {
        if c == '\'' {
            if chars.peek() == Some(&'\'') {
                chars.next();
                if seen_body { &mut suffix } else { &mut prefix }.push('\'');
                continue;
            }
            quoted = !quoted;
            continue;
        }
        if !quoted && matches!(c, '#' | '0' | '.' | ',') {
            seen_body = true;
            body.push(c);
            continue;
        }
        if seen_body { &mut suffix } else { &mut prefix }.push(c);
    }
    (prefix, body, suffix)
}

/// Reads the grouping and the digit counts out of a pattern's numeric part.
fn describe(body: &str, pattern: &mut Pattern) {
    let (integer, fraction) = match body.split_once('.') {
        Some((left, right)) => (left, right),
        None => (body, ""),
    };
    let commas: Vec<usize> = integer.match_indices(',').map(|(at, _)| at).collect();
    let digits = integer.len();
    if let Some(&last) = commas.last() {
        pattern.primary_group = digits - last - 1;
        pattern.secondary_group = match commas.len() {
            1 => pattern.primary_group,
            _ => last - commas[commas.len() - 2] - 1,
        };
    }
    pattern.min_integer = integer.bytes().filter(|byte| *byte == b'0').count();
    pattern.min_fraction = fraction.bytes().filter(|byte| *byte == b'0').count();
    pattern.max_fraction = fraction.len();
}

// What the formatter was asked for

/// Which of the three ways of saying how much precision to keep is in force.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RoundingType {
    SignificantDigits,
    FractionDigits,
    MorePrecision,
    LessPrecision,
}

/// The resolved options of one `Intl.NumberFormat`, as the formatter needs them.
#[derive(Clone, Debug)]
pub(crate) struct Settings {
    pub(crate) locale: &'static NumberLocale,
    /// The separators to write with, the numbering system's where it is not the locale's default.
    ///
    /// So `en-u-nu-arab` writes an Arabic decimal mark.
    pub(crate) symbols: &'static crate::generated::cldr::Symbols,
    pub(crate) numbering: String,
    pub(crate) style: &'static str,
    pub(crate) currency: Option<String>,
    pub(crate) currency_display: &'static str,
    pub(crate) currency_sign: &'static str,
    pub(crate) unit: Option<String>,
    pub(crate) unit_display: &'static str,
    pub(crate) notation: &'static str,
    pub(crate) compact_display: &'static str,
    pub(crate) sign_display: &'static str,
    pub(crate) use_grouping: &'static str,
    pub(crate) min_integer: usize,
    pub(crate) min_fraction: usize,
    pub(crate) max_fraction: usize,
    pub(crate) min_significant: usize,
    pub(crate) max_significant: usize,
    pub(crate) rounding_type: RoundingType,
    pub(crate) rounding_increment: u32,
    pub(crate) rounding_mode: &'static str,
    pub(crate) trailing_zero_display: &'static str,
}

/// An Intl mathematical value, a decimal, or one of the four non-decimal values.
#[derive(Clone, Debug)]
pub(crate) enum Mv {
    Nan,
    /// Positive or negative infinity.
    Infinity(bool),
    /// A value and its sign, where a zero can still be negative.
    Number(bool, Decimal),
}

/// `FormatNumericToString`, the rounded value, and the digits it is written as.
pub(crate) fn to_string(settings: &Settings, negative: bool, value: &Decimal) -> Rounded {
    let mode = number::unsigned_rounding_mode(settings.rounding_mode, negative);
    let mut result = match settings.rounding_type {
        RoundingType::SignificantDigits => number::to_raw_precision(
            value,
            settings.min_significant,
            settings.max_significant,
            mode,
        ),
        RoundingType::FractionDigits => number::to_raw_fixed(
            value,
            settings.min_fraction,
            settings.max_fraction,
            settings.rounding_increment,
            mode,
        ),
        _ => {
            let precise = number::to_raw_precision(
                value,
                settings.min_significant,
                settings.max_significant,
                mode,
            );
            let fixed = number::to_raw_fixed(
                value,
                settings.min_fraction,
                settings.max_fraction,
                settings.rounding_increment,
                mode,
            );
            // The one that rounded to a smaller power of ten kept more of the number.
            let fixed_is_finer = fixed.magnitude < precise.magnitude;
            let wants_fixed =
                (settings.rounding_type == RoundingType::MorePrecision) == fixed_is_finer;
            if wants_fixed { fixed } else { precise }
        }
    };
    if settings.trailing_zero_display == "stripIfInteger"
        && result.value.is_integer()
        && let Some(at) = result.formatted.find('.')
    {
        result.formatted.truncate(at);
    }
    if result.integer_digits < settings.min_integer {
        let zeros = settings.min_integer - result.integer_digits;
        result.formatted.insert_str(0, &"0".repeat(zeros));
        result.integer_digits = settings.min_integer;
    }
    result
}

/// `ComputeExponent`, the power of ten a compact or scientific form scales by.
pub(crate) fn exponent_of(settings: &Settings, value: &Decimal) -> i32 {
    if value.is_zero() {
        return 0;
    }
    let magnitude = value.magnitude();
    let exponent = exponent_for_magnitude(settings, magnitude);
    let scaled = value.scaled(-exponent);
    let rounded = to_string(settings, false, &scaled);
    if rounded.value.is_zero() {
        return exponent;
    }
    if rounded.value.magnitude() == magnitude - exponent {
        return exponent;
    }
    // Rounding carried, `999` became `1000`, which belongs one magnitude further up.
    exponent_for_magnitude(settings, magnitude + 1)
}

/// `ComputeExponentForMagnitude`.
fn exponent_for_magnitude(settings: &Settings, magnitude: i32) -> i32 {
    match settings.notation {
        "scientific" => magnitude,
        "engineering" => magnitude.div_euclid(3) * 3,
        "compact" => compact_for(settings, magnitude)
            .map_or(0, |(entry, zeros)| entry.magnitude - (zeros as i32 - 1)),
        _ => 0,
    }
}

/// The compact pattern for a magnitude, and how many digits it keeps.
///
/// [`None`] when the locale writes that magnitude out in full, which CLDR says with a pattern that
/// is nothing but zeros, German writes `9876` and not `10 Tsd.`.
fn compact_for(
    settings: &Settings,
    magnitude: i32,
) -> Option<(&'static crate::generated::cldr::Compact, usize)> {
    let entry = compact_table(settings)
        .iter()
        .rfind(|entry| entry.magnitude <= magnitude)?;
    let (_, pattern) = entry.patterns.get().first()?;
    if pattern.bytes().all(|byte| byte == b'0') {
        return None;
    }
    Some((entry, pattern.bytes().filter(|byte| *byte == b'0').count()))
}

fn compact_table(settings: &Settings) -> &'static [crate::generated::cldr::Compact] {
    if settings.compact_display == "long" {
        settings.locale.compact_long.rows()
    } else {
        settings.locale.compact_short.rows()
    }
}

// Putting the parts together

/// `PartitionNumberPattern`.
pub(crate) fn partition(settings: &Settings, value: &Mv) -> Vec<Part> {
    let mut exponent = 0;
    let (formatted, rounded) = match value {
        Mv::Nan => (settings.symbols.nan.get().to_string(), None),
        Mv::Infinity(_) => (settings.symbols.infinity.get().to_string(), None),
        Mv::Number(negative, decimal) => {
            let scaled = if settings.style == "percent" {
                decimal.scaled(2)
            } else {
                decimal.clone()
            };
            exponent = exponent_of(settings, &scaled);
            let shifted = scaled.scaled(-exponent);
            let result = to_string(settings, *negative, &shifted);
            (result.formatted.clone(), Some(result))
        }
    };
    let zero = rounded.as_ref().is_none_or(|result| result.value.is_zero());
    let category = match value {
        Mv::Nan => Sign::PositiveZero,
        Mv::Infinity(true) => Sign::NegativeNonZero,
        Mv::Infinity(false) => Sign::PositiveNonZero,
        Mv::Number(negative, _) => match (negative, zero) {
            (true, true) => Sign::NegativeZero,
            (true, false) => Sign::NegativeNonZero,
            (false, true) => Sign::PositiveZero,
            (false, false) => Sign::PositiveNonZero,
        },
    };

    let pattern = pattern_for(settings, &formatted, exponent);
    let mut parts = Vec::new();
    affix(
        settings, &pattern, category, true, &formatted, exponent, &mut parts,
    );
    if matches!(value, Mv::Nan) {
        parts.push(Part::new(Kind::Nan, formatted.clone()));
    } else if matches!(value, Mv::Infinity(_)) {
        parts.push(Part::new(Kind::Infinity, formatted.clone()));
    } else if pattern.digits {
        let which = which_pattern(settings.sign_display, category);
        number_parts(settings, &pattern, &formatted, exponent, which, &mut parts);
    }
    affix(
        settings, &pattern, category, false, &formatted, exponent, &mut parts,
    );
    split_direction_marks(parts)
}

/// The bidi marks a symbol is written with, literal text beside it.
///
/// As Arabic's minus `؜-` and its currency `ج.م.‏`.
fn split_direction_marks(parts: Vec<Part>) -> Vec<Part> {
    const MARKS: [char; 3] = ['\u{200e}', '\u{200f}', '\u{61c}'];
    if !parts.iter().any(|part| part.text.contains(MARKS)) {
        return parts;
    }
    let mut out: Vec<Part> = Vec::with_capacity(parts.len() + 2);
    let mut push = |kind: Kind, text: &str, source: Kind| {
        if text.is_empty() {
            return;
        }
        match out.last_mut() {
            Some(last)
                if kind == Kind::Literal && last.kind == Kind::Literal && last.source == source =>
            {
                last.text.push_str(text);
            }
            _ => out.push(Part {
                kind,
                text: text.to_string(),
                source,
            }),
        }
    };
    for part in parts {
        let symbol = !matches!(
            part.kind,
            Kind::Literal
                | Kind::Integer
                | Kind::Group
                | Kind::Decimal
                | Kind::Fraction
                | Kind::ExponentInteger
        );
        if !symbol || !part.text.contains(MARKS) {
            push(part.kind, &part.text, part.source);
            continue;
        }
        let core = part.text.trim_matches(MARKS);
        let before = &part.text[..part.text.len() - part.text.trim_start_matches(MARKS).len()];
        let after = &part.text[part.text.trim_end_matches(MARKS).len()..];
        push(Kind::Literal, before, part.source);
        push(part.kind, core, part.source);
        push(Kind::Literal, after, part.source);
    }
    out
}

/// The sign category `GetNumberFormatPattern` sorts a value into.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[expect(
    clippy::enum_variant_names,
    reason = "the four categories `GetNumberFormatPattern` sorts a value into, by the specification's names"
)]
enum Sign {
    NegativeNonZero,
    NegativeZero,
    PositiveZero,
    PositiveNonZero,
}

/// Which of a locale's three sign patterns a value gets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Which {
    /// No sign at all.
    Zero,
    /// A plus in front.
    Positive,
    /// A minus, or whatever the locale writes a negative amount as.
    Negative,
}

/// `GetNumberFormatPattern`'s choice, which is `signDisplay` applied to the sign of the result.
fn which_pattern(sign_display: &str, category: Sign) -> Which {
    let positive = matches!(category, Sign::PositiveNonZero | Sign::PositiveZero);
    let zero = matches!(category, Sign::PositiveZero | Sign::NegativeZero);
    match sign_display {
        "never" => Which::Zero,
        "always" => {
            if positive {
                Which::Positive
            } else {
                Which::Negative
            }
        }
        "exceptZero" => {
            if zero {
                Which::Zero
            } else if positive {
                Which::Positive
            } else {
                Which::Negative
            }
        }
        "negative" => {
            if category == Sign::NegativeNonZero {
                Which::Negative
            } else {
                Which::Zero
            }
        }
        // "auto"
        _ => {
            if positive {
                Which::Zero
            } else {
                Which::Negative
            }
        }
    }
}

/// The pattern a style uses, parsed.
fn pattern_for(settings: &Settings, formatted: &str, exponent: i32) -> Pattern {
    match settings.style {
        "percent" => parse_pattern(settings.locale.percent.get()),
        // A currency written in words goes where CLDR's `unitPattern` puts it, after the number as
        // in `9.50 US dollars`, wherever the pattern puts `$`.
        "currency" if settings.currency_display == "name" => {
            let mut pattern = parse_pattern(settings.locale.decimal.get());
            let category = plural_category(settings, formatted, exponent);
            let text = pick(settings.locale.currency_unit.get(), category)
                .replace("{1}", "\u{a4}\u{a4}\u{a4}");
            if let Some((before, after)) = text.split_once("{0}") {
                pattern.prefix = before.to_string();
                pattern.suffix = after.to_string();
            }
            pattern
        }
        "currency" => {
            let text = if settings.currency_sign == "accounting" {
                settings.locale.accounting.get()
            } else {
                settings.locale.currency.get()
            };
            parse_pattern(text)
        }
        "unit" => unit_pattern(settings, formatted, exponent),
        _ => parse_pattern(settings.locale.decimal.get()),
    }
}

/// A unit's pattern, which CLDR states as `{0} km/h` rather than as a number pattern.
fn unit_pattern(settings: &Settings, formatted: &str, exponent: i32) -> Pattern {
    let mut pattern = parse_pattern(settings.locale.decimal.get());
    let Some(unit) = &settings.unit else {
        return pattern;
    };
    let text = unit_text(settings, unit, formatted, exponent);
    if let Some((before, after)) = text.split_once("{0}") {
        pattern.prefix = before.to_string();
        pattern.suffix = after.to_string();
    } else {
        pattern.prefix = String::new();
        pattern.suffix = text;
        pattern.digits = false;
    }
    pattern
}

/// How this locale writes one unit, at a width and in a plural form.
fn unit_text(settings: &Settings, unit: &str, formatted: &str, exponent: i32) -> String {
    // A compound the locale names outright is that name, `kilometer-per-hour` is `km/h` in Japanese
    // too, which composing it from `km` and `時間` would not have said.
    if settings.locale.units.iter().any(|entry| entry.name == unit) {
        return simple_unit(settings, unit, formatted, exponent);
    }
    // Otherwise a compound unit is two simple ones joined by the locale's own `per` pattern.
    if let Some((left, right)) = unit.split_once("-per-") {
        let numerator = simple_unit(settings, left, formatted, exponent);
        let width = width_index(settings.unit_display);
        // A locale usually says how a unit reads as a denominator, `{0}/h`, and that is the form to
        // use, `km/h`, not `km per hour`.
        let denominator = settings
            .locale
            .units
            .iter()
            .find(|entry| entry.name == right);
        if let Some(per) = denominator
            .map(|entry| entry.per[width].get())
            .filter(|per| !per.is_empty())
        {
            return per.replace("{0}", &numerator);
        }
        // Otherwise the general pattern, with the denominator named in the singular and without a
        // number of its own, `kilometers per hour`, not `per 987 hours`.
        let named = named_unit(settings, right, "one").replace("{0}", "");
        let per = settings.locale.per[width];
        return per.replace("{0}", &numerator).replace("{1}", named.trim());
    }
    simple_unit(settings, unit, formatted, exponent)
}

/// Which of the three widths a display name asks for.
fn width_index(display: &str) -> usize {
    match display {
        "long" => 0,
        "narrow" => 2,
        _ => 1,
    }
}

/// One unit's pattern, in the plural form the number takes.
fn simple_unit(settings: &Settings, unit: &str, formatted: &str, exponent: i32) -> String {
    let category = plural_category(settings, formatted, exponent);
    named_unit(settings, unit, category)
}

/// One unit's pattern in a named plural form, else the identifier.
fn named_unit(settings: &Settings, unit: &str, category: &str) -> String {
    let Some(found) = settings
        .locale
        .units
        .iter()
        .find(|entry| entry.name == unit)
    else {
        return format!("{{0}} {unit}");
    };
    let forms = match settings.unit_display {
        "long" => found.long.get(),
        "narrow" => found.narrow.get(),
        _ => found.short.get(),
    };
    pick(forms, category).to_string()
}

/// The plural category this number takes in this locale.
fn plural_category(settings: &Settings, formatted: &str, exponent: i32) -> &'static str {
    let rules = crate::generated::cldr::PLURAL_RULES[settings.locale.plural].get();
    plural::select(rules, &plural::Operands::of(formatted, exponent))
}

/// The form for a category, falling back to `other`, which every list has.
fn pick(
    forms: &[(crate::generated::cldr::Str, crate::generated::cldr::Str)],
    category: &str,
) -> &'static str {
    forms
        .iter()
        .find(|(name, _)| **name == *category)
        .or_else(|| forms.iter().find(|(name, _)| **name == *"other"))
        .map_or("{0}", |(_, pattern)| pattern.get())
}

/// The prefix or the suffix, as parts.
///
/// A locale that writes a negative amount its own way, accounting brackets, has both affixes
/// replaced. Every other case writes the positive affixes with a sign in front.
fn affix(
    settings: &Settings,
    pattern: &Pattern,
    category: Sign,
    leading: bool,
    formatted: &str,
    exponent: i32,
    out: &mut Vec<Part>,
) {
    let which = which_pattern(settings.sign_display, category);
    // A compact form that writes the sign itself, Swahili's `elfu -0`, is a negative pattern like
    // any other, one magnitude at a time, and the sign must not be written twice.
    let own_compact = which != Which::Zero
        && settings.notation == "compact"
        && exponent != 0
        && compact_word(settings, formatted, exponent, which).is_some_and(|(_, signed)| signed);
    let own_negative = (which == Which::Negative && pattern.negative.is_some()) || own_compact;
    let text = match (&pattern.negative, own_negative && !own_compact, leading) {
        (Some((prefix, _)), true, true) => prefix.clone(),
        (Some((_, suffix)), true, false) => suffix.clone(),
        _ if leading => pattern.prefix.clone(),
        _ => pattern.suffix.clone(),
    };
    // A unit's pattern wraps a number that already has its sign, as `每小時 -987 公里`, where a
    // currency's sign goes in front of its pattern.
    let sign_inside = settings.style == "unit"
        || (settings.style == "currency" && settings.currency_display == "name");
    if leading && !own_negative && !sign_inside {
        push_sign(settings, which, out);
    }
    push_affix(settings, &text, formatted, exponent, leading, out);
    if leading && !own_negative && sign_inside {
        push_sign(settings, which, out);
    }
}

/// The `+` or `-` a `signDisplay` calls for, if it calls for one.
fn push_sign(settings: &Settings, which: Which, out: &mut Vec<Part>) {
    match which {
        Which::Negative => out.push(Part::new(Kind::MinusSign, settings.symbols.minus.get())),
        Which::Positive => out.push(Part::new(Kind::PlusSign, settings.symbols.plus.get())),
        Which::Zero => {}
    }
}

/// One affix's text, split into the parts the specification names.
fn push_affix(
    settings: &Settings,
    text: &str,
    formatted: &str,
    exponent: i32,
    leading: bool,
    out: &mut Vec<Part>,
) {
    let start = out.len();
    let mut literal = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '¤' => {
                let mut width = 1;
                while chars.peek() == Some(&'¤') {
                    chars.next();
                    width += 1;
                }
                // Whether the symbol ends up against the digits, which is where a space may have to
                // go, at the end of a prefix, or at the start of a suffix.
                let touching = if leading {
                    chars.peek().is_none() && ends_in_digit(formatted, true)
                } else {
                    out.len() == start && literal.is_empty() && ends_in_digit(formatted, false)
                };
                flush(&mut literal, out);
                let (before, symbol, wanted) = currency_text(settings, width, formatted, exponent);
                push_literal(before, out);
                if touching && !leading && wanted.0 {
                    out.push(Part::new(Kind::Literal, "\u{a0}"));
                }
                out.push(Part::new(Kind::Currency, symbol));
                if touching && leading && wanted.1 {
                    out.push(Part::new(Kind::Literal, "\u{a0}"));
                }
            }
            // A `%` in a *unit* pattern is the unit, `style: "unit", unit: "percent"` reports a
            // `unit` part where `style: "percent"` reports a `percentSign`.
            '%' if settings.style != "unit" => {
                flush(&mut literal, out);
                out.push(Part::new(Kind::PercentSign, settings.symbols.percent.get()));
            }
            '-' if settings.style != "unit" => {
                flush(&mut literal, out);
                out.push(Part::new(Kind::MinusSign, settings.symbols.minus.get()));
            }
            '+' if settings.style != "unit" => {
                flush(&mut literal, out);
                out.push(Part::new(Kind::PlusSign, settings.symbols.plus.get()));
            }
            _ => literal.push(c),
        }
    }
    flush(&mut literal, out);
    if settings.style == "unit" {
        // A unit's affix is the whole of what CLDR wrote around `{0}`, so the space belongs to the
        // literal and the rest is the unit.
        retype_unit(out);
    }
}

/// Turns the literal parts of a unit's affix into a literal and a unit.
fn retype_unit(out: &mut Vec<Part>) {
    let Some(last) = out.last_mut() else { return };
    if last.kind != Kind::Literal {
        return;
    }
    let text = std::mem::take(&mut last.text);
    let leading: String = text.chars().take_while(|c| is_space(*c)).collect();
    let trailing: String = text
        .chars()
        .rev()
        .take_while(|c| is_space(*c))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let core = &text[leading.len()..text.len() - trailing.len()];
    if core.is_empty() {
        last.text = text;
        return;
    }
    out.pop();
    if !leading.is_empty() {
        out.push(Part::new(Kind::Literal, leading));
    }
    out.push(Part::new(Kind::Unit, core));
    if !trailing.is_empty() {
        out.push(Part::new(Kind::Literal, trailing));
    }
}

/// Removes CLDR's quoting, as `Mio'.'` keeps a full stop out of the grammar.
fn unquote(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\'' {
            out.push(c);
        } else if chars.peek() == Some(&'\'') {
            chars.next();
            out.push('\'');
        }
    }
    out
}

/// Whether a character is one of the spaces CLDR separates a unit with.
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\u{a0}' | '\u{202f}' | '\u{2009}')
}

fn flush(literal: &mut String, out: &mut Vec<Part>) {
    if !literal.is_empty() {
        out.push(Part::new(Kind::Literal, std::mem::take(literal)));
    }
}

fn push_literal(text: &str, out: &mut Vec<Part>) {
    if !text.is_empty() {
        out.push(Part::new(Kind::Literal, text));
    }
}

/// How this locale writes the currency, at the width the `¤` count asks for.
///
/// Returns any literal text that belongs beside it, because `currencyDisplay: "name"` is written
/// with a space that is not part of the name.
fn currency_text(
    settings: &Settings,
    width: usize,
    formatted: &str,
    exponent: i32,
) -> (&'static str, String, (bool, bool)) {
    let Some(code) = &settings.currency else {
        return ("", String::new(), (false, false));
    };
    let found = settings
        .locale
        .currencies
        .iter()
        .find(|entry| *entry.code == **code);
    // The pattern's own `¤¤` and `¤¤¤` say what to write. The `currencyDisplay` option says the
    // same thing, and where a locale's pattern insists the pattern wins.
    let display = match width {
        2 => "code",
        3 => "name",
        5 => "narrowSymbol",
        _ => settings.currency_display,
    };
    // A code is a word, as is an unknown currency's fallback code, and only a symbol can be a sign,
    // see `Currency::spacing`.
    let mut wanted = (display != "name", display != "name");
    let text = match display {
        "code" => code.clone(),
        "name" => {
            let category = plural_category(settings, formatted, exponent);
            // A currency this locale has no name for is written as its code, which is what the
            // specification says to do, and an empty list of names is exactly that case.
            found
                .filter(|entry| !entry.names.is_empty())
                .map(|entry| pick(entry.names.get(), category))
                .filter(|name| !name.is_empty())
                .map_or_else(|| code.clone(), str::to_string)
        }
        "narrowSymbol" => found.map_or_else(
            || code.clone(),
            |entry| {
                wanted = (entry.spacing & 4 != 0, entry.spacing & 8 != 0);
                entry.narrow.to_string()
            },
        ),
        _ => found.map_or_else(
            || code.clone(),
            |entry| {
                wanted = (entry.spacing & 1 != 0, entry.spacing & 2 != 0);
                entry.symbol.to_string()
            },
        ),
    };
    ("", text, wanted)
}

/// Whether what was written begins or ends with a digit, as `currencySpacing` asks.
///
/// `NaN` and `∞` are neither, and take no space.
fn ends_in_digit(formatted: &str, first: bool) -> bool {
    let found = if first {
        formatted.chars().next()
    } else {
        formatted.chars().last()
    };
    found.is_some_and(|c| c.is_ascii_digit())
}

/// `PartitionNotationSubPattern`, the digits, the groups, and whatever the notation adds.
fn number_parts(
    settings: &Settings,
    pattern: &Pattern,
    formatted: &str,
    exponent: i32,
    which: Which,
    out: &mut Vec<Part>,
) {
    // Where the number itself begins, because a compact pattern may have something to say in front
    // of it, `‏0 מיליון` puts the right-to-left mark before the digits.
    let start = out.len();
    let digits = transliterate(settings, formatted);
    let (whole, fraction) = match digits.split_once('.') {
        Some((left, right)) => (left, Some(right)),
        None => (digits.as_str(), None),
    };
    if settings.use_grouping == "false" || pattern.primary_group == 0 {
        out.push(Part::new(Kind::Integer, whole));
    } else {
        push_groups(settings, pattern, whole, out);
    }
    if let Some(fraction) = fraction {
        out.push(Part::new(Kind::Decimal, settings.symbols.decimal.get()));
        out.push(Part::new(Kind::Fraction, fraction));
    }
    match settings.notation {
        "scientific" | "engineering" => {
            out.push(Part::new(
                Kind::ExponentSeparator,
                settings.symbols.exponential.get(),
            ));
            if exponent < 0 {
                out.push(Part::new(
                    Kind::ExponentMinusSign,
                    settings.symbols.minus.get(),
                ));
            }
            let magnitude = exponent.abs().to_string();
            out.push(Part::new(
                Kind::ExponentInteger,
                transliterate(settings, &magnitude),
            ));
        }
        "compact" if exponent != 0 => {
            if let Some((word, signed)) = compact_word(settings, formatted, exponent, which) {
                let word = unquote(word);
                let (before, after) = around_digits(&word);
                let sign = signed.then_some(which);
                let leading = compact_parts(settings, before, sign);
                out.splice(start..start, leading);
                out.extend(compact_parts(settings, after, sign));
            }
        }
        _ => {}
    }
}

/// The word a compact form puts beside the number, and whether it signs itself.
///
/// The word follows the number as written, not a unit beside it. Only Swahili writes the sign
/// itself, as `elfu -0`.
fn compact_word(
    settings: &Settings,
    formatted: &str,
    exponent: i32,
    which: Which,
) -> Option<(&'static str, bool)> {
    // The magnitude the pattern was chosen for, recovered from what was written, the exponent plus
    // the digits in front of the point.
    let whole = formatted
        .split_once('.')
        .map_or(formatted, |(left, _)| left);
    let integers = whole.chars().filter(char::is_ascii_digit).count().max(1);
    let (entry, _) = compact_for(settings, exponent + integers as i32 - 1)?;
    let rules = crate::generated::cldr::PLURAL_RULES[settings.locale.plural].get();
    let category = plural::select(rules, &plural::Operands::compact(formatted, exponent));
    // A sign takes the negative subpattern's place, a `signDisplay` plus where the minus would go,
    // and a magnitude without one takes the ordinary place.
    if which != Which::Zero
        && let Some((_, word)) = entry
            .negatives
            .get()
            .iter()
            .find(|(name, _)| **name == *category)
    {
        return Some((word.get(), true));
    }
    Some((pick(entry.patterns.get(), category), false))
}

/// A compact pattern split at the run of zeros that stands for the number.
fn around_digits(pattern: &str) -> (&str, &str) {
    let Some(at) = pattern.find('0') else {
        return ("", pattern);
    };
    let end = pattern[at..]
        .find(|c: char| c != '0')
        .map_or(pattern.len(), |n| at + n);
    (&pattern[..at], &pattern[end..])
}

/// One side of a compact pattern, as the parts it becomes.
///
/// The word is the `compact` part. A space or a right-to-left locale's bidi mark beside it is a
/// literal.
fn compact_parts(settings: &Settings, text: &str, sign: Option<Which>) -> Vec<Part> {
    // The `-` of a negative subpattern is the sign and not a letter, and it is written the way
    // this locale writes a sign rather than the way the pattern spells it.
    if let Some(which) = sign
        && let Some((left, right)) = text.split_once('-')
    {
        let mut out = compact_parts(settings, left, None);
        push_sign(settings, which, &mut out);
        out.extend(compact_parts(settings, right, None));
        return out;
    }
    if text.is_empty() {
        return Vec::new();
    }
    let core = text.trim_matches(is_beside);
    if core.is_empty() {
        return vec![Part::new(Kind::Literal, text)];
    }
    let head = &text[..text.len() - text.trim_start_matches(is_beside).len()];
    let tail = &text[text.trim_end_matches(is_beside).len()..];
    let mut out = Vec::with_capacity(3);
    if !head.is_empty() {
        out.push(Part::new(Kind::Literal, head));
    }
    out.push(Part::new(Kind::Compact, core));
    if !tail.is_empty() {
        out.push(Part::new(Kind::Literal, tail));
    }
    out
}

/// Whether a character stands beside a word rather than being part of it.
fn is_beside(c: char) -> bool {
    is_space(c)
        || matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Writes the integer digits with the locale's separators between its groups.
fn push_groups(settings: &Settings, pattern: &Pattern, whole: &str, out: &mut Vec<Part>) {
    let count = whole.chars().count();
    // "min2" writes a separator only from two leading-group digits, as German writes `1000` and
    // `10.000`, and "always" wherever a group is.
    let least = match settings.use_grouping {
        "min2" => pattern.primary_group + 2,
        "always" => pattern.primary_group + 1,
        _ => pattern.primary_group + settings.locale.minimum_grouping as usize,
    };
    if count < least {
        out.push(Part::new(Kind::Integer, whole));
        return;
    }
    let chars: Vec<char> = whole.chars().collect();
    let mut boundaries = Vec::new();
    let mut at = count;
    let mut size = pattern.primary_group;
    while at > size {
        at -= size;
        boundaries.push(at);
        size = if pattern.secondary_group > 0 {
            pattern.secondary_group
        } else {
            size
        };
    }
    boundaries.reverse();
    let mut start = 0;
    for boundary in boundaries {
        out.push(Part::new(
            Kind::Integer,
            chars[start..boundary].iter().collect::<String>(),
        ));
        out.push(Part::new(Kind::Group, settings.symbols.group.get()));
        start = boundary;
    }
    out.push(Part::new(
        Kind::Integer,
        chars[start..].iter().collect::<String>(),
    ));
}

/// The digits of the numbering system the format resolved to.
///
/// The number is laid out in ASCII and the digits replaced at the end, which is what the
/// specification describes and what keeps every other step of the formatting free of the question.
fn transliterate(settings: &Settings, digits: &str) -> String {
    // Nearly every locale writes Latin digits, and finding that out should not be a walk of the
    // table per number.
    if settings.numbering == "latn" {
        return digits.to_string();
    }
    let Some((_, into)) = crate::generated::cldr::NUMBERING_SYSTEMS
        .iter()
        .find(|(name, _)| **name == *settings.numbering)
    else {
        return digits.to_string();
    };
    if *into == "0123456789" {
        return digits.to_string();
    }
    let into: Vec<char> = into.chars().collect();
    digits
        .chars()
        .map(|c| match c.to_digit(10) {
            Some(digit) => into[digit as usize],
            None => c,
        })
        .collect()
}

/// The parts joined, which is what `format` returns.
pub(crate) fn join(parts: &[Part]) -> String {
    parts.iter().map(|part| part.text.as_str()).collect()
}

/// `PartitionNumberRangePattern`, two numbers with a dash between them.
///
/// Two ends formatting alike become one with an approximately sign, as `~3`. Equal affixes longer
/// than one character are written once, as the reference implementation collapses them.
pub(crate) fn partition_range(settings: &Settings, start: &Mv, end: &Mv) -> Vec<Part> {
    let left = partition(settings, start);
    let right = partition(settings, end);
    if join(&left) == join(&right) {
        // The locale's own marker, which is the whole of the pattern that is not the number, `~{0}`
        // in English and `≈{0}` in German.
        let (before, after) = split_pattern(settings.locale.approximately.get());
        let mut out = Vec::with_capacity(left.len() + 2);
        if !before.is_empty() {
            out.push(Part::new(Kind::ApproximatelySign, before));
        }
        out.extend(left);
        if !after.is_empty() {
            out.push(Part::new(Kind::ApproximatelySign, after));
        }
        return out;
    }
    let (before, first, second) = split_range(settings.locale.range.get());
    let (left_prefix, left_body, left_suffix) = split_affixes_of(&left);
    let (right_prefix, right_body, right_suffix) = split_affixes_of(&right);
    let same = same_parts(left_prefix, right_prefix) && same_parts(left_suffix, right_suffix);
    let width: usize = left_prefix
        .iter()
        .chain(left_suffix)
        .map(|part| part.text.chars().count())
        .sum();
    let collapse = same && width > 1;
    let repeated = !collapse && width > 0;

    let mut out = Vec::new();
    push_literal(&before, &mut out);
    if collapse {
        out.extend(left_prefix.iter().cloned());
    }
    // The spacing heuristic, something is written on both ends, so the separator needs room.
    let separator = if repeated && !first.starts_with(char::is_whitespace) {
        format!(" {first}")
    } else {
        first
    };
    let separator = if repeated && !separator.ends_with(char::is_whitespace) {
        format!("{separator} ")
    } else {
        separator
    };
    let push = |parts: &[Part], source: Kind, out: &mut Vec<Part>| {
        for part in parts {
            let mut part = part.clone();
            part.source = source;
            out.push(part);
        }
    };
    if !collapse {
        push(left_prefix, Kind::StartRange, &mut out);
    }
    push(left_body, Kind::StartRange, &mut out);
    if !collapse {
        push(left_suffix, Kind::StartRange, &mut out);
    }
    out.push(Part::new(Kind::Literal, separator));
    if !collapse {
        push(right_prefix, Kind::EndRange, &mut out);
    }
    push(right_body, Kind::EndRange, &mut out);
    if !collapse {
        push(right_suffix, Kind::EndRange, &mut out);
    }
    if collapse {
        out.extend(left_suffix.iter().cloned());
    }
    push_literal(&second, &mut out);
    out
}

/// A one-argument pattern, as the text on either side of its `{0}`.
fn split_pattern(pattern: &str) -> (String, String) {
    match pattern.split_once("{0}") {
        Some((before, after)) => (before.to_string(), after.to_string()),
        None => (String::new(), pattern.to_string()),
    }
}

/// A two-argument pattern, as the text before, between and after its two placeholders.
fn split_range(pattern: &str) -> (String, String, String) {
    let Some((before, rest)) = pattern.split_once("{0}") else {
        return (String::new(), "–".to_string(), String::new());
    };
    match rest.split_once("{1}") {
        Some((middle, after)) => (before.to_string(), middle.to_string(), after.to_string()),
        None => (before.to_string(), rest.to_string(), String::new()),
    }
}

/// One formatted number, as its leading affix, its digits, and its trailing affix.
fn split_affixes_of(parts: &[Part]) -> (&[Part], &[Part], &[Part]) {
    let is_number = |part: &Part| {
        matches!(
            part.kind,
            Kind::Integer
                | Kind::Group
                | Kind::Decimal
                | Kind::Fraction
                | Kind::Nan
                | Kind::Infinity
                | Kind::Compact
                | Kind::ExponentSeparator
                | Kind::ExponentMinusSign
                | Kind::ExponentInteger
        )
    };
    let start = parts.iter().position(is_number).unwrap_or(parts.len());
    let end = parts.iter().rposition(is_number).map_or(start, |at| at + 1);
    (&parts[..start], &parts[start..end], &parts[end..])
}

/// Whether two affixes say the same thing.
fn same_parts(left: &[Part], right: &[Part]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(a, b)| a.kind == b.kind && a.text == b.text)
}
