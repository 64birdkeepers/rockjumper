// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The names `\p{…}` accepts.
//!
//! ECMAScript fixes the list, and any other name is a syntax error. `General_Category` and
//! `Script` values come from the generated table, as the specification defers to the UCD.

use super::ast::{BinaryProperty, Property, StringProperty};
use crate::generated::property_names::{GENERAL_CATEGORY_VALUES, SCRIPT_VALUES};

/// The binary properties as `(canonical, alias)`, the alias empty if there is none.
static BINARY: &[(&str, &str, BinaryProperty)] = &[
    ("ASCII", "", BinaryProperty::ASCII),
    ("ASCII_Hex_Digit", "AHex", BinaryProperty::ASCII_Hex_Digit),
    ("Alphabetic", "Alpha", BinaryProperty::Alphabetic),
    ("Any", "", BinaryProperty::Any),
    ("Assigned", "", BinaryProperty::Assigned),
    ("Bidi_Control", "Bidi_C", BinaryProperty::Bidi_Control),
    ("Bidi_Mirrored", "Bidi_M", BinaryProperty::Bidi_Mirrored),
    ("Case_Ignorable", "CI", BinaryProperty::Case_Ignorable),
    ("Cased", "", BinaryProperty::Cased),
    (
        "Changes_When_Casefolded",
        "CWCF",
        BinaryProperty::Changes_When_Casefolded,
    ),
    (
        "Changes_When_Casemapped",
        "CWCM",
        BinaryProperty::Changes_When_Casemapped,
    ),
    (
        "Changes_When_Lowercased",
        "CWL",
        BinaryProperty::Changes_When_Lowercased,
    ),
    (
        "Changes_When_NFKC_Casefolded",
        "CWKCF",
        BinaryProperty::Changes_When_NFKC_Casefolded,
    ),
    (
        "Changes_When_Titlecased",
        "CWT",
        BinaryProperty::Changes_When_Titlecased,
    ),
    (
        "Changes_When_Uppercased",
        "CWU",
        BinaryProperty::Changes_When_Uppercased,
    ),
    ("Dash", "", BinaryProperty::Dash),
    (
        "Default_Ignorable_Code_Point",
        "DI",
        BinaryProperty::Default_Ignorable_Code_Point,
    ),
    ("Deprecated", "Dep", BinaryProperty::Deprecated),
    ("Diacritic", "Dia", BinaryProperty::Diacritic),
    ("Emoji", "", BinaryProperty::Emoji),
    ("Emoji_Component", "EComp", BinaryProperty::Emoji_Component),
    ("Emoji_Modifier", "EMod", BinaryProperty::Emoji_Modifier),
    (
        "Emoji_Modifier_Base",
        "EBase",
        BinaryProperty::Emoji_Modifier_Base,
    ),
    (
        "Emoji_Presentation",
        "EPres",
        BinaryProperty::Emoji_Presentation,
    ),
    (
        "Extended_Pictographic",
        "ExtPict",
        BinaryProperty::Extended_Pictographic,
    ),
    ("Extender", "Ext", BinaryProperty::Extender),
    ("Grapheme_Base", "Gr_Base", BinaryProperty::Grapheme_Base),
    ("Grapheme_Extend", "Gr_Ext", BinaryProperty::Grapheme_Extend),
    ("Hex_Digit", "Hex", BinaryProperty::Hex_Digit),
    (
        "IDS_Binary_Operator",
        "IDSB",
        BinaryProperty::IDS_Binary_Operator,
    ),
    (
        "IDS_Trinary_Operator",
        "IDST",
        BinaryProperty::IDS_Trinary_Operator,
    ),
    ("ID_Continue", "IDC", BinaryProperty::ID_Continue),
    ("ID_Start", "IDS", BinaryProperty::ID_Start),
    ("Ideographic", "Ideo", BinaryProperty::Ideographic),
    ("Join_Control", "Join_C", BinaryProperty::Join_Control),
    (
        "Logical_Order_Exception",
        "LOE",
        BinaryProperty::Logical_Order_Exception,
    ),
    ("Lowercase", "Lower", BinaryProperty::Lowercase),
    ("Math", "", BinaryProperty::Math),
    (
        "Noncharacter_Code_Point",
        "NChar",
        BinaryProperty::Noncharacter_Code_Point,
    ),
    ("Pattern_Syntax", "Pat_Syn", BinaryProperty::Pattern_Syntax),
    (
        "Pattern_White_Space",
        "Pat_WS",
        BinaryProperty::Pattern_White_Space,
    ),
    ("Quotation_Mark", "QMark", BinaryProperty::Quotation_Mark),
    ("Radical", "", BinaryProperty::Radical),
    (
        "Regional_Indicator",
        "RI",
        BinaryProperty::Regional_Indicator,
    ),
    (
        "Sentence_Terminal",
        "STerm",
        BinaryProperty::Sentence_Terminal,
    ),
    ("Soft_Dotted", "SD", BinaryProperty::Soft_Dotted),
    (
        "Terminal_Punctuation",
        "Term",
        BinaryProperty::Terminal_Punctuation,
    ),
    (
        "Unified_Ideograph",
        "UIdeo",
        BinaryProperty::Unified_Ideograph,
    ),
    ("Uppercase", "Upper", BinaryProperty::Uppercase),
    (
        "Variation_Selector",
        "VS",
        BinaryProperty::Variation_Selector,
    ),
    ("White_Space", "space", BinaryProperty::White_Space),
    ("XID_Continue", "XIDC", BinaryProperty::XID_Continue),
    ("XID_Start", "XIDS", BinaryProperty::XID_Start),
];

/// The properties that match sequences, not single code points. `v` only.
static STRING_SETS: &[(&str, StringProperty)] = &[
    ("Basic_Emoji", StringProperty::Basic_Emoji),
    (
        "Emoji_Keycap_Sequence",
        StringProperty::Emoji_Keycap_Sequence,
    ),
    (
        "RGI_Emoji_Flag_Sequence",
        StringProperty::RGI_Emoji_Flag_Sequence,
    ),
    (
        "RGI_Emoji_Modifier_Sequence",
        StringProperty::RGI_Emoji_Modifier_Sequence,
    ),
    (
        "RGI_Emoji_Tag_Sequence",
        StringProperty::RGI_Emoji_Tag_Sequence,
    ),
    (
        "RGI_Emoji_ZWJ_Sequence",
        StringProperty::RGI_Emoji_ZWJ_Sequence,
    ),
    ("RGI_Emoji", StringProperty::RGI_Emoji),
];

/// Looks up `\p{name}`, a binary property or a lone `General_Category` value.
///
/// String properties need `unicode_sets`, the `v` flag.
#[must_use]
pub(super) fn lone_name(name: &str, unicode_sets: bool) -> Option<Property> {
    for &(canonical, alias, property) in BINARY {
        if name == canonical || (!alias.is_empty() && name == alias) {
            return Some(Property::Binary(property));
        }
    }
    if unicode_sets {
        for &(canonical, property) in STRING_SETS {
            if name == canonical {
                return Some(Property::StringSet(property));
            }
        }
    }
    // `\p{Lu}` is short for `\p{General_Category=Lu}`. Only that property may omit its name.
    general_category_value(name).map(Property::GeneralCategory)
}

/// Looks up `\p{name=value}`.
#[must_use]
pub(super) fn named_value(name: &str, value: &str) -> Option<Property> {
    match name {
        "General_Category" | "gc" => general_category_value(value).map(Property::GeneralCategory),
        "Script" | "sc" => script_value(value).map(Property::Script),
        "Script_Extensions" | "scx" => script_value(value).map(Property::ScriptExtensions),
        // Every other property is binary and takes no value.
        _ => None,
    }
}

fn general_category_value(value: &str) -> Option<u16> {
    GENERAL_CATEGORY_VALUES
        .binary_search(&value)
        .ok()
        .map(|n| n as u16)
}

fn script_value(value: &str) -> Option<u16> {
    SCRIPT_VALUES.binary_search(&value).ok().map(|n| n as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_binary_list_is_sorted_the_way_a_reader_expects() {
        // The lookup is linear, but sorted names can be checked against the specification.
        let names: Vec<&str> = BINARY.iter().map(|&(n, _, _)| n).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
    }

    #[test]
    fn the_generated_tables_are_sorted_because_the_lookup_is_binary() {
        assert!(GENERAL_CATEGORY_VALUES.windows(2).all(|w| w[0] < w[1]));
        assert!(SCRIPT_VALUES.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn lone_names() {
        assert!(matches!(
            lone_name("Alphabetic", false),
            Some(Property::Binary(_))
        ));
        assert!(matches!(
            lone_name("Alpha", false),
            Some(Property::Binary(_))
        ));
        assert!(matches!(
            lone_name("Lu", false),
            Some(Property::GeneralCategory(_))
        ));
        assert!(matches!(
            lone_name("Letter", false),
            Some(Property::GeneralCategory(_))
        ));
        // Case matters, and so does the exact spelling.
        assert_eq!(lone_name("alphabetic", false), None);
        assert_eq!(lone_name("Not_A_Property", false), None);
        // A string set needs the `v` flag.
        assert_eq!(lone_name("RGI_Emoji", false), None);
        assert!(matches!(
            lone_name("RGI_Emoji", true),
            Some(Property::StringSet(_))
        ));
    }

    #[test]
    fn named_values() {
        assert!(matches!(
            named_value("General_Category", "Letter"),
            Some(Property::GeneralCategory(_))
        ));
        assert!(matches!(
            named_value("gc", "Lu"),
            Some(Property::GeneralCategory(_))
        ));
        assert!(matches!(
            named_value("Script", "Greek"),
            Some(Property::Script(_))
        ));
        assert!(matches!(
            named_value("sc", "Grek"),
            Some(Property::Script(_))
        ));
        assert!(matches!(
            named_value("scx", "Greek"),
            Some(Property::ScriptExtensions(_))
        ));
        // A binary property does not take a value.
        assert_eq!(named_value("Alphabetic", "Yes"), None);
        assert_eq!(named_value("Script", "Nonesuch"), None);
    }
}
