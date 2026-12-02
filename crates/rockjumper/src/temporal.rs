// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Temporal's value types, as arithmetic rather than as objects.
//!
//! None of it needs an engine, so it is tested as ordinary Rust, and [`builtins::temporal`]
//! makes the objects. Duration fields are `f64`, which holds every valid duration's integers.
//!
//! [`builtins::temporal`]: crate::builtins::temporal

mod calendar;
pub(crate) mod lunisolar;
mod parse;
mod zone;

pub(crate) use calendar::{CALENDARS, Calendar};
pub(crate) use parse::{Goal, Parsed, parse, parse_offset, parse_offset_precision, parse_zone};
pub(crate) use zone::{Disambiguation, Zone};

mod arithmetic;
pub(crate) use arithmetic::{
    DATE_LIMIT_DAYS, Date, DateUnit, Duration, NANOS_PER_DAY, REFERENCE_YEAR, Time, add_to_date,
    civil_from_days, days_from_civil, days_in_month, difference_dates, is_leap_year, is_valid_date,
    parse_duration,
};
