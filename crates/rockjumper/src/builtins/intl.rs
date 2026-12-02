// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Intl`, ECMA-402.
//!
//! The namespace, the locale list every constructor canonicalizes, and `Intl.Locale`.
//! [`intl`] is the value half, grammar, aliases and CLDR's tables. This is the object half,
//! the option bags and the observable order of the `ToString` calls they make.
//!
//! [`intl`]: crate::intl
pub(crate) mod datetime;
pub(crate) mod display;
pub(crate) mod duration;
pub(crate) mod info;
pub(crate) mod list;
pub(crate) mod number;
pub(crate) mod plural;
pub(crate) mod relative;
pub(crate) mod segmenter;

mod namespace;
pub(crate) use namespace::{
    Collator, Locale, Service, ascii_collation_cell, canonical_tag, canonicalize_locale_list,
    case_language, chain_legacy, data_property, default_compare, default_locale, greek_upper,
    locale_compare, lookup_data_tag, parsed_locale, part_object, part_object_of, parts_array,
    require_locale, resolve_locale, service_name, set_default_locale, slot_of, string_option,
    supported_locales_of, unicode_type_option, unwrap_legacy, value_out_of_range, wrong_receiver,
};
pub(super) use namespace::{ensure_built, install};
