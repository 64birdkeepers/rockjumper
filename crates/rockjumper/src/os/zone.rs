// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The zone the machine is set to, by its IANA name.
//!
//! `TZ` is read first, by [`Zone::system`]. On macOS and Linux the
//! `/etc/localtime` link names the zone, and on Windows the registry's zone is mapped by CLDR
//! (`crate::generated::windows_zones`). A machine saying none of this is in UTC.
//!
//! [`Zone::system`]: crate::temporal::Zone::system

/// The IANA name of the system's zone, where it says one that `valid` accepts.
pub(crate) fn local(valid: &dyn Fn(&str) -> bool) -> Option<String> {
    system::local(valid)
}

/// The IANA zone a Windows zone is in `territory`, an ISO 3166 code.
///
/// Or in the world at large where the territory is unknown or has no row.
#[cfg(any(windows, test))]
fn windows_zone(key: &str, territory: Option<&str>) -> Option<&'static str> {
    use crate::generated::windows_zones::WINDOWS_ZONES;
    let find = |territory: &str| {
        let at = WINDOWS_ZONES
            .binary_search_by(|&(name, held, _)| (name, held).cmp(&(key, territory)))
            .ok()?;
        Some(WINDOWS_ZONES[at].2)
    };
    territory.and_then(find).or_else(|| find("001"))
}

#[cfg(all(unix, not(miri)))]
mod system {
    use std::path::Path;

    /// The link, or the copy, that says which zone the machine is in.
    const LOCALTIME: &str = "/etc/localtime";
    /// The name, where a distribution keeps it in a file of its own.
    const NAMED: &str = "/etc/timezone";
    /// The compiled database a copy is looked for in.
    const DATABASE: &str = "/usr/share/zoneinfo";

    pub(super) fn local(valid: &dyn Fn(&str) -> bool) -> Option<String> {
        let accepted = |name: &str| valid(name).then(|| name.to_string());
        if let Ok(link) = std::fs::read_link(LOCALTIME)
            && let Some(path) = link.to_str()
            && let Some((_, name)) = path.rsplit_once("zoneinfo/")
            && let Some(found) = accepted(name)
        {
            return Some(found);
        }
        if let Ok(text) = std::fs::read_to_string(NAMED)
            && let Some(found) = accepted(text.trim())
        {
            return Some(found);
        }
        copied_from(valid)
    }

    /// The database file `/etc/localtime` copies.
    ///
    /// Symbolic links and the `posix/` and `right/` copies are passed over.
    fn copied_from(valid: &dyn Fn(&str) -> bool) -> Option<String> {
        let copy = std::fs::read(LOCALTIME).ok()?;
        let mut found = Vec::new();
        walk(Path::new(DATABASE), "", &copy, valid, &mut found);
        let source =
            std::fs::read_to_string(Path::new(DATABASE).join("tzdata.zi")).unwrap_or_default();
        chosen(found, &source)
    }

    /// Which of several identical files is the zone.
    ///
    /// A hard-linked database, as macOS's, has each name as a file, so the zone is chosen rather
    /// than whichever the directory lists first.
    pub(super) fn chosen(mut found: Vec<String>, source: &str) -> Option<String> {
        let own = |name: &str| {
            source.lines().any(|line| {
                line.strip_prefix("Z ")
                    .and_then(|rest| rest.split(' ').next())
                    == Some(name)
            })
        };
        let at = found.iter().position(|name| own(name)).unwrap_or(0);
        (at < found.len()).then(|| found.swap_remove(at))
    }

    /// Every file under `directory` with `copy`'s bytes and a `valid` name, in name order.
    pub(super) fn walk(
        directory: &Path,
        prefix: &str,
        copy: &[u8],
        valid: &dyn Fn(&str) -> bool,
        found: &mut Vec<String>,
    ) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let (Ok(kind), Some(file)) = (
                entry.file_type(),
                entry.file_name().to_str().map(str::to_string),
            ) else {
                continue;
            };
            let name = format!("{prefix}{file}");
            if kind.is_dir() && !matches!(file.as_str(), "posix" | "right") {
                walk(&entry.path(), &format!("{name}/"), copy, valid, found);
            } else if kind.is_file()
                && entry
                    .metadata()
                    .is_ok_and(|held| held.len() == copy.len() as u64)
                && std::fs::read(entry.path()).is_ok_and(|bytes| bytes == copy)
                && valid(&name)
            {
                found.push(name);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        #[cfg_attr(miri, ignore = "Miri has no file system to ask")]
        fn a_copy_is_the_zone_it_was_made_from() {
            let root =
                std::env::temp_dir().join(format!("rockjumper-zoneinfo-{}", std::process::id()));
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a directory left behind only takes space"
            )]
            let _ = std::fs::remove_dir_all(&root);
            for directory in ["Arctic", "Europe", "posix/Europe"] {
                std::fs::create_dir_all(root.join(directory)).expect("a directory");
            }
            for (name, bytes) in [
                ("Europe/Berlin", b"TZif berlin"),
                ("Europe/Oslo", b"TZif berlin"),
                ("Europe/Paris", b"TZif paris!"),
                ("posix/Europe/Berlin", b"TZif berlin"),
            ] {
                std::fs::write(root.join(name), bytes).expect("a zone");
            }
            std::os::unix::fs::symlink("../Europe/Berlin", root.join("Arctic/Longyearbyen"))
                .expect("a link");
            let mut found = Vec::new();
            super::walk(
                &root,
                "",
                b"TZif berlin",
                &|name| !name.starts_with("posix/"),
                &mut found,
            );
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a directory left behind only takes space"
            )]
            let _ = std::fs::remove_dir_all(&root);
            assert_eq!(found, ["Europe/Berlin", "Europe/Oslo"]);

            let source = "Z Europe/Oslo 0:43 - LMT 1895\nZ Europe/Berlin 0:53:28 - LMT 1893 Ap\nL Europe/Berlin Arctic/Longyearbyen";
            let mut copies = vec![
                "Arctic/Longyearbyen".to_string(),
                "Europe/Berlin".to_string(),
            ];
            assert_eq!(
                super::chosen(copies.clone(), source).as_deref(),
                Some("Europe/Berlin")
            );
            assert_eq!(
                super::chosen(copies.clone(), "").as_deref(),
                Some("Arctic/Longyearbyen"),
                "the first by name"
            );
            copies.clear();
            assert_eq!(super::chosen(copies, source), None);
        }
    }
}

#[cfg(all(windows, not(miri)))]
mod system {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::Globalization::{GEO_ISO2, GEOCLASS_NATION, GetGeoInfoW, GetUserGeoID};
    use windows_sys::Win32::System::Time::{
        DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation, TIME_ZONE_ID_INVALID,
    };

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn local(valid: &dyn Fn(&str) -> bool) -> Option<String> {
        let mut record = std::mem::MaybeUninit::<DYNAMIC_TIME_ZONE_INFORMATION>::zeroed();
        let at = record.as_mut_ptr();
        // SAFETY: fills a record this call owns, of plain integers and one byte.
        if unsafe { GetDynamicTimeZoneInformation(at) } == TIME_ZONE_ID_INVALID {
            return None;
        }
        // SAFETY: the record is initialized, zeroed, then filled, and each field is read by its own
        // type, except the flag, the system writes a byte there that is not promised to be a
        // `bool`'s zero or one, so it is read as the byte it is.
        let (bias, key, standard, daylight, disabled) = unsafe {
            (
                (*at).Bias,
                text(&(*at).TimeZoneKeyName),
                words(&(*at).StandardDate),
                words(&(*at).DaylightDate),
                (&raw const (*at).DynamicDaylightTimeDisabled)
                    .cast::<u8>()
                    .read()
                    != 0,
            )
        };
        // Daylight saving turned off keeps the standard offset all year, and `Etc/GMT-1` is an hour
        // ahead, by POSIX's sign.
        let unset = standard == [0; 8];
        if disabled && standard == daylight && key.is_empty() != unset {
            if bias == 0 {
                return valid("Etc/UTC").then(|| "Etc/UTC".to_string());
            }
            if bias % 60 == 0 {
                let fixed = format!("Etc/GMT{:+}", bias / 60);
                return valid(&fixed).then_some(fixed);
            }
        }
        let zone = super::windows_zone(&key, territory().as_deref())?;
        valid(zone).then(|| zone.to_string())
    }

    /// The user's home territory, ISO 3166's two letters.
    ///
    /// How CLDR's table tells Zurich from Berlin on one Windows zone.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn territory() -> Option<String> {
        let mut code = [0u16; 3];
        // SAFETY: asks for the user's home location, then writes at most `code.len()` units of
        // its code, the terminating nul included, into an array this call owns.
        let written = unsafe {
            GetGeoInfoW(
                GetUserGeoID(GEOCLASS_NATION),
                GEO_ISO2,
                code.as_mut_ptr(),
                3,
                0,
            )
        };
        (written == 3).then(|| text(&code))
    }

    /// A nul-terminated wide string, as text.
    fn text(units: &[u16]) -> String {
        let end = units
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(units.len());
        String::from_utf16_lossy(&units[..end])
    }

    const fn words(time: &SYSTEMTIME) -> [u16; 8] {
        [
            time.wYear,
            time.wMonth,
            time.wDayOfWeek,
            time.wDay,
            time.wHour,
            time.wMinute,
            time.wSecond,
            time.wMilliseconds,
        ]
    }
}

/// Elsewhere and under Miri, which has no file system, nothing, so the caller uses UTC.
#[cfg(any(miri, not(any(unix, windows))))]
mod system {
    pub(super) const fn local(_: &dyn Fn(&str) -> bool) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::windows_zone;

    #[test]
    fn a_windows_zone_is_the_territorys() {
        assert_eq!(
            windows_zone("W. Europe Standard Time", Some("CH")),
            Some("Europe/Zurich")
        );
        assert_eq!(
            windows_zone("W. Europe Standard Time", Some("DE")),
            Some("Europe/Berlin")
        );
        assert_eq!(
            windows_zone("W. Europe Standard Time", None),
            Some("Europe/Berlin")
        );
        assert_eq!(
            windows_zone("British Columbia Standard Time", Some("CA")),
            Some("America/Vancouver")
        );
        assert_eq!(
            windows_zone("Pacific Standard Time", Some("CA")),
            Some("America/Los_Angeles")
        );
        assert_eq!(
            windows_zone("AUS Eastern Standard Time", Some("AU")),
            Some("Australia/Sydney")
        );
        assert_eq!(windows_zone("No Such Standard Time", None), None);
    }

    #[test]
    fn every_windows_zone_is_in_the_database() {
        for &(windows, territory, zone) in crate::generated::windows_zones::WINDOWS_ZONES {
            assert!(
                crate::temporal::Zone::parse(zone).is_some(),
                "{windows} in {territory}: {zone}"
            );
        }
        assert!(
            crate::generated::windows_zones::WINDOWS_ZONES
                .is_sorted_by_key(|&(name, territory, _)| (name, territory))
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri has no file system to ask")]
    fn the_machines_zone_is_one_the_database_has() {
        let found = super::local(&|name| crate::temporal::Zone::parse(name).is_some());
        assert!(
            found.is_some() || !cfg!(target_os = "macos"),
            "a Mac says its zone"
        );
        if let Some(name) = found {
            assert!(crate::temporal::Zone::parse(&name).is_some(), "{name}");
        }
    }
}
