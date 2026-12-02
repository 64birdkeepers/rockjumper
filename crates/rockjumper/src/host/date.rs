// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A `Date` a host makes or reads.

use crate::value::Value;

/// `Date`s.
impl crate::Engine {
    /// A `Date` of a time value in milliseconds since the epoch, clipped as `new Date(time)` is.
    ///
    /// A fresh, unrooted value, held by the host before it allocates again
    /// ([`Engine::persist`]).
    ///
    /// [`Engine::persist`]: crate::Engine::persist
    #[must_use]
    pub fn new_date(&mut self, time: f64) -> Value {
        crate::builtins::date::new_host_date(self, time)
    }

    /// A `Date`'s time value, `NaN` where invalid and `None` for anything else.
    ///
    /// Read from the object's slot, so a program that replaced `Date.prototype.getTime` changes
    /// nothing.
    #[must_use]
    pub fn date_value(&self, value: Value) -> Option<f64> {
        self.door(value);
        crate::builtins::date::host_time_value(self, value)
    }
}
