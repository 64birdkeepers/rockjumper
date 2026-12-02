// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the host says of its user, the default `Intl` locale and local time zone.
//!
//! Both are the host's to know, and the engine reads neither from the environment, since the
//! default locale is a fingerprinting vector. The time zone is asked of the system only where the
//! host said nothing (`crate::temporal::Zone::system`).

/// The default locale and the time zone.
impl crate::Engine {
    /// Says which locale a program gets when it asks for none, ECMA-402's `DefaultLocale`.
    ///
    /// Made canonical, `en-US` until called, for every engine on the thread. `false`, changing
    /// nothing, for a malformed tag.
    pub fn set_default_locale(&mut self, tag: &str) -> bool {
        let Some(canonical) = crate::builtins::intl::canonical_tag(tag) else {
            return false;
        };
        crate::builtins::intl::set_default_locale(Some(canonical));
        true
    }

    /// The zone local times are in, the host's or the machine's, asked once and remembered.
    ///
    /// So an engine whose host sets one never reads `TZ` or `/etc/localtime`.
    #[must_use]
    pub(crate) fn time_zone(&self) -> crate::temporal::Zone {
        if let Some(zone) = self.time_zone.get() {
            zone
        } else {
            let zone = crate::temporal::Zone::system();
            self.time_zone.set(Some(zone));
            zone
        }
    }

    /// The locale a program gets when it asks for none.
    #[must_use]
    pub fn default_locale(&self) -> String {
        crate::builtins::intl::default_locale()
    }

    /// Reads the zone local times are in again, `TZ` and then the machine's.
    ///
    /// For a host whose program changed `TZ`, as node rereads it when `process.env.TZ` is set.
    pub fn reread_time_zone(&mut self) {
        self.time_zone
            .set(Some(crate::temporal::Zone::from_environment()));
        // The last date taken apart was taken apart in the old zone.
        self.date_cache = crate::builtins::date::DateCache::default();
        self.jit.forget_date();
    }

    /// Says which zone local times are in, an IANA identifier, `UTC` or an offset.
    ///
    /// The system's until called. `false`, changing nothing, for a name the database lacks. A
    /// program is told the primary identifier, as `SystemTimeZoneIdentifier`.
    pub fn set_time_zone(&mut self, zone: &str) -> bool {
        let Some(zone) = crate::temporal::Zone::parse(zone) else {
            return false;
        };
        self.time_zone.set(Some(zone.primary()));
        // The last date taken apart was taken apart in the old zone.
        self.date_cache = crate::builtins::date::DateCache::default();
        self.jit.forget_date();
        true
    }
}
