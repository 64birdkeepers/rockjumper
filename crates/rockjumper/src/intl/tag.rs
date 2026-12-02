// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Locale identifiers, their parts and how one is written canonically.

use std::fmt::Write as _;

use smallvec::SmallVec;

use crate::generated::locale::{ALIAS_INDEX, ALIASES, Alias, Bucket, LIKELY, LIKELY_RECORD};

/// One subtag, at most eight ASCII bytes, held inline.
///
/// The grammar's longest subtag is eight characters, so nothing needs the heap. An empty subtag is
/// a field the tag does not have.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(crate) struct Subtag {
    pub(super) bytes: [u8; 8],
    pub(super) len: u8,
}

impl Subtag {
    /// The subtag a string is, lowercased, or [`None`] if it exceeds eight bytes.
    pub(crate) fn new(text: &str) -> Option<Self> {
        if text.len() > 8 {
            return None;
        }
        let mut bytes = [0u8; 8];
        for (slot, byte) in bytes.iter_mut().zip(text.bytes()) {
            *slot = byte.to_ascii_lowercase();
        }
        Some(Self {
            bytes,
            len: text.len() as u8,
        })
    }

    /// The same, for a string already known to fit, a literal, or a table entry.
    pub(super) fn from_ascii(text: &str) -> Self {
        Self::new(text).expect("a subtag is at most eight bytes")
    }

    pub(crate) fn as_str(&self) -> &str {
        // The bytes only ever come from `str`s, and lowercasing ASCII keeps them ASCII.
        std::str::from_utf8(&self.bytes[..self.len as usize]).unwrap_or_default()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl std::fmt::Debug for Subtag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PartialEq<str> for Subtag {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

pub(super) fn is_alpha(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_alphabetic())
}

pub(super) fn is_digit(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_digit())
}

pub(super) fn is_alphanum(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// `unicode_language_subtag`, two or three letters, or five to eight.
///
/// Four is missing on purpose, since a four-letter first subtag is a script under UTS #35.
pub(crate) fn is_language(text: &str) -> bool {
    matches!(text.len(), 2..=3 | 5..=8) && is_alpha(text)
}

/// `unicode_script_subtag`, four letters.
pub(crate) fn is_script(text: &str) -> bool {
    text.len() == 4 && is_alpha(text)
}

/// `unicode_region_subtag`, two letters or three digits.
pub(crate) fn is_region(text: &str) -> bool {
    (text.len() == 2 && is_alpha(text)) || (text.len() == 3 && is_digit(text))
}

/// `unicode_variant_subtag`, five to eight alphanumerics, or a digit and three more.
pub(crate) fn is_variant(text: &str) -> bool {
    match text.len() {
        5..=8 => is_alphanum(text),
        4 => text.as_bytes()[0].is_ascii_digit() && is_alphanum(text),
        _ => false,
    }
}

/// `uattribute`, and the shape of one part of a `uvalue`.
pub(super) fn is_attribute(text: &str) -> bool {
    (3..=8).contains(&text.len()) && is_alphanum(text)
}

/// `ukey`, an alphanumeric and then a *letter*.
///
/// The second character being a letter is what keeps `ukey` disjoint from `tkey`, and it is why
/// `en-u-0c` is a tag and `en-u-c0` is not.
pub(super) fn is_unicode_key(text: &str) -> bool {
    text.len() == 2
        && text.as_bytes()[0].is_ascii_alphanumeric()
        && text.as_bytes()[1].is_ascii_alphabetic()
}

/// `tkey`, a letter and then a digit.
pub(super) fn is_transform_key(text: &str) -> bool {
    text.len() == 2
        && text.as_bytes()[0].is_ascii_alphabetic()
        && text.as_bytes()[1].is_ascii_digit()
}

/// `uvalue`, one or more `alphanum{3,8}`, joined by `-`.
pub(crate) fn is_unicode_value(text: &str) -> bool {
    !text.is_empty() && text.split('-').all(is_attribute)
}

/// A `unicode_language_id`, the part of a tag that names a language rather than a preference.
///
/// This is what alias rules rewrite and what likely subtags fill in. A `tlang` is one of these
/// too, which is why it is its own type.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LanguageId {
    /// Empty for `und`, because that is what the alias rules mean by it.
    pub(crate) language: Subtag,
    pub(crate) script: Subtag,
    pub(crate) region: Subtag,
    /// Sorted and unique once canonicalized. In source order before that.
    pub(crate) variants: SmallVec<[Subtag; 2]>,
}

/// One extension sequence, by its singleton.
#[derive(Clone, Debug)]
pub(crate) enum Extension {
    /// `-u-`, attributes and keywords, where every `Intl` option travelling in a tag lives.
    Unicode {
        attributes: SmallVec<[Subtag; 1]>,
        keywords: Vec<(Subtag, String)>,
    },
    /// `-t-`, the tag content was transformed from, and how.
    Transform {
        source: Option<LanguageId>,
        fields: Vec<(Subtag, String)>,
    },
    /// Any other singleton. Nothing defines one. A tag carrying one keeps it unchanged.
    Other { singleton: u8, payload: String },
}

impl Extension {
    pub(super) fn singleton(&self) -> u8 {
        match self {
            Self::Unicode { .. } => b'u',
            Self::Transform { .. } => b't',
            Self::Other { singleton, .. } => *singleton,
        }
    }
}

/// A `unicode_locale_id`.
#[derive(Clone, Debug, Default)]
pub(crate) struct LanguageTag {
    pub(crate) id: LanguageId,
    /// Sorted by singleton once canonicalized.
    pub(crate) extensions: Vec<Extension>,
    /// The `x-` payload, without its singleton, if the tag has one.
    pub(crate) private: Option<String>,
}

impl LanguageId {
    /// Whether every field this rule constrains is satisfied.
    pub(super) fn matches(&self, rule: &Alias) -> bool {
        let (language, script, region, variants) = rule.from;
        if !language.is_empty() && self.language != *language {
            return false;
        }
        if !script.is_empty() && self.script != *script {
            return false;
        }
        if !region.is_empty() && self.region != *region {
            return false;
        }
        variants.is_empty()
            || variants
                .split('-')
                .all(|wanted| self.variants.iter().any(|have| *have == *wanted))
    }

    pub(crate) fn write(&self, out: &mut String) {
        if self.language.is_empty() {
            out.push_str("und");
        } else {
            out.push_str(self.language.as_str());
        }
        if !self.script.is_empty() {
            out.push('-');
            let text = self.script.as_str();
            out.push(text.as_bytes()[0].to_ascii_uppercase() as char);
            out.push_str(&text[1..]);
        }
        if !self.region.is_empty() {
            out.push('-');
            for byte in self.region.as_str().bytes() {
                out.push(byte.to_ascii_uppercase() as char);
            }
        }
        for variant in &self.variants {
            out.push('-');
            out.push_str(variant.as_str());
        }
    }
}

impl LanguageTag {
    /// The canonical spelling of this tag.
    pub(crate) fn write(&self) -> String {
        let mut out = String::with_capacity(16);
        self.id.write(&mut out);
        for extension in &self.extensions {
            match extension {
                Extension::Unicode {
                    attributes,
                    keywords,
                } => {
                    out.push_str("-u");
                    for attribute in attributes {
                        out.push('-');
                        out.push_str(attribute.as_str());
                    }
                    for (key, value) in keywords {
                        out.push('-');
                        out.push_str(key.as_str());
                        if !value.is_empty() {
                            out.push('-');
                            out.push_str(value);
                        }
                    }
                }
                Extension::Transform { source, fields } => {
                    out.push_str("-t");
                    if let Some(source) = source {
                        out.push('-');
                        // A `tlang` is not inside `unicode_language_id`, so it keeps the lowercase
                        // it was parsed into, `ja-Kana-t-it-latn-it`, not `-t-it-Latn-IT`.
                        let mut written = String::new();
                        source.write(&mut written);
                        out.push_str(&written.to_ascii_lowercase());
                    }
                    for (key, value) in fields {
                        out.push('-');
                        out.push_str(key.as_str());
                        out.push('-');
                        out.push_str(value);
                    }
                }
                Extension::Other { singleton, payload } => {
                    write!(out, "-{}-{payload}", *singleton as char)
                        .expect("a String takes every write");
                }
            }
        }
        if let Some(private) = &self.private {
            write!(out, "-x-{private}").expect("a String takes every write");
        }
        out
    }

    /// What a `-u-` keyword says, if anything.
    ///
    /// An empty string is a keyword without a value, meaning `true`. [`None`] is one the tag lacks.
    pub(crate) fn keyword(&self, key: &str) -> Option<&str> {
        self.extensions
            .iter()
            .find_map(|extension| match extension {
                Extension::Unicode { keywords, .. } => keywords
                    .iter()
                    .find(|(name, _)| *name == *key)
                    .map(|(_, value)| value.as_str()),
                _ => None,
            })
    }

    /// Sets a `-u-` keyword, adding the extension if there is not one, or removes it.
    ///
    /// Keeps the keywords sorted, which is the order a canonical tag has them in.
    pub(crate) fn set_keyword(&mut self, key: &str, value: Option<&str>) {
        let key = Subtag::from_ascii(key);
        let position = self
            .extensions
            .iter()
            .position(|e| matches!(e, Extension::Unicode { .. }));
        let index = match position {
            Some(index) => index,
            None if value.is_none() => return,
            None => {
                let fresh = Extension::Unicode {
                    attributes: SmallVec::new(),
                    keywords: Vec::new(),
                };
                self.extensions.push(fresh);
                self.extensions.sort_by_key(Extension::singleton);
                self.extensions
                    .iter()
                    .position(|e| matches!(e, Extension::Unicode { .. }))
                    .unwrap_or(0)
            }
        };
        let Extension::Unicode {
            attributes,
            keywords,
        } = &mut self.extensions[index]
        else {
            return;
        };
        if let Some(value) = value {
            match keywords.binary_search_by_key(&key, |(name, _)| *name) {
                Ok(at) => keywords[at].1 = value.to_string(),
                Err(at) => keywords.insert(at, (key, value.to_string())),
            }
        } else {
            keywords.retain(|(name, _)| *name != key);
            if keywords.is_empty() && attributes.is_empty() {
                self.extensions.remove(index);
            }
        }
    }
}

/// Parses a `unicode_locale_id`, [`None`] for anything that is not one.
///
/// `IsStructurallyValidLanguageTag` and the parse in one walk. Duplicate variants and singletons
/// and an empty separation are refused.
pub(crate) fn parse(text: &str) -> Option<LanguageTag> {
    if !text.is_ascii() {
        return None;
    }
    let mut parts = text.split('-').peekable();
    let mut tag = LanguageTag::default();

    let first = parts.next()?;
    if !is_language(first) {
        return None;
    }
    if !first.eq_ignore_ascii_case("und") {
        tag.id.language = Subtag::new(first)?;
    }
    if parts.peek().is_some_and(|part| is_script(part)) {
        tag.id.script = Subtag::new(parts.next()?)?;
    }
    if parts.peek().is_some_and(|part| is_region(part)) {
        tag.id.region = Subtag::new(parts.next()?)?;
    }
    while parts.peek().is_some_and(|part| is_variant(part)) {
        let variant = Subtag::new(parts.next()?)?;
        if tag.id.variants.contains(&variant) {
            return None;
        }
        tag.id.variants.push(variant);
    }

    // Extensions, in whatever order the source had them. A repeated singleton is refused. `x` ends
    // the tag.
    let mut seen: SmallVec<[u8; 4]> = SmallVec::new();
    while let Some(part) = parts.next() {
        if part.len() != 1 || !part.as_bytes()[0].is_ascii_alphanumeric() {
            return None;
        }
        let singleton = part.as_bytes()[0].to_ascii_lowercase();
        if seen.contains(&singleton) {
            return None;
        }
        seen.push(singleton);
        match singleton {
            b'u' => tag.extensions.push(parse_unicode(&mut parts)?),
            b't' => tag.extensions.push(parse_transform(&mut parts)?),
            b'x' => {
                let mut payload = String::new();
                while let Some(part) =
                    parts.next_if(|part| (1..=8).contains(&part.len()) && is_alphanum(part))
                {
                    if !payload.is_empty() {
                        payload.push('-');
                    }
                    payload.push_str(&part.to_ascii_lowercase());
                }
                if payload.is_empty() || parts.next().is_some() {
                    return None;
                }
                tag.private = Some(payload);
            }
            _ => {
                let mut payload = String::new();
                while let Some(part) =
                    parts.next_if(|part| (2..=8).contains(&part.len()) && is_alphanum(part))
                {
                    if !payload.is_empty() {
                        payload.push('-');
                    }
                    payload.push_str(&part.to_ascii_lowercase());
                }
                if payload.is_empty() {
                    return None;
                }
                tag.extensions.push(Extension::Other { singleton, payload });
            }
        }
    }
    Some(tag)
}

/// `unicode_locale_extensions`, attributes, then keywords, at least one of something.
pub(super) fn parse_unicode<'a>(
    parts: &mut std::iter::Peekable<impl Iterator<Item = &'a str>>,
) -> Option<Extension> {
    let mut attributes: SmallVec<[Subtag; 1]> = SmallVec::new();
    // An attribute and a key are told apart by length, a key is two characters, an attribute is
    // three or more, and nothing in between exists.
    while let Some(part) = parts.next_if(|part| is_attribute(part)) {
        let attribute = Subtag::new(part)?;
        if !attributes.contains(&attribute) {
            attributes.push(attribute);
        }
    }
    let mut keywords: Vec<(Subtag, String)> = Vec::new();
    while let Some(part) = parts.next_if(|part| is_unicode_key(part)) {
        let key = Subtag::new(part)?;
        let mut value = String::new();
        while let Some(part) = parts.next_if(|part| is_attribute(part)) {
            if !value.is_empty() {
                value.push('-');
            }
            value.push_str(&part.to_ascii_lowercase());
        }
        // A repeated key is no error, as `UnicodeExtensionComponents` keeps the first appearance,
        // so this is not the variants' duplicate check.
        if !keywords.iter().any(|(name, _)| *name == key) {
            keywords.push((key, value));
        }
    }
    if attributes.is_empty() && keywords.is_empty() {
        return None;
    }
    Some(Extension::Unicode {
        attributes,
        keywords,
    })
}

/// `transformed_extensions`, a language the content came from, then fields, one of them at least.
pub(super) fn parse_transform<'a>(
    parts: &mut std::iter::Peekable<impl Iterator<Item = &'a str>>,
) -> Option<Extension> {
    let source = if parts.peek().is_some_and(|part| is_language(part)) {
        let mut id = LanguageId {
            language: Subtag::new(parts.next()?)?,
            ..LanguageId::default()
        };
        if parts.peek().is_some_and(|part| is_script(part)) {
            id.script = Subtag::new(parts.next()?)?;
        }
        if parts.peek().is_some_and(|part| is_region(part)) {
            id.region = Subtag::new(parts.next()?)?;
        }
        while parts.peek().is_some_and(|part| is_variant(part)) {
            let variant = Subtag::new(parts.next()?)?;
            if id.variants.contains(&variant) {
                return None;
            }
            id.variants.push(variant);
        }
        Some(id)
    } else {
        None
    };
    let mut fields: Vec<(Subtag, String)> = Vec::new();
    while let Some(part) = parts.next_if(|part| is_transform_key(part)) {
        let key = Subtag::new(part)?;
        let mut value = String::new();
        while let Some(part) = parts.next_if(|part| is_attribute(part)) {
            if !value.is_empty() {
                value.push('-');
            }
            value.push_str(&part.to_ascii_lowercase());
        }
        // Unlike a `uvalue`, a `tvalue` is not optional, `en-t-k0` is not a tag.
        if value.is_empty() {
            return None;
        }
        if !fields.iter().any(|(name, _)| *name == key) {
            fields.push((key, value));
        }
    }
    if source.is_none() && fields.is_empty() {
        return None;
    }
    Some(Extension::Transform { source, fields })
}

/// How often an alias may apply to one tag before the loop is a cycle.
///
/// Two rules undoing each other would spin for ever, and each pass rewrites at least one field.
pub(super) const ALIAS_PASSES: usize = 16;

/// `CanonicalizeUnicodeLocaleId`, in place.
pub(crate) fn canonicalize(tag: &mut LanguageTag) {
    canonicalize_id(&mut tag.id);
    for extension in &mut tag.extensions {
        match extension {
            Extension::Unicode {
                attributes,
                keywords,
            } => {
                attributes.sort_unstable();
                attributes.dedup();
                keywords.sort_by_key(|(key, _)| *key);
                for (key, value) in keywords.iter_mut() {
                    canonicalize_keyword(key.as_str(), value);
                }
            }
            Extension::Transform { source, fields } => {
                if let Some(source) = source {
                    canonicalize_id(source);
                }
                fields.sort_by_key(|(key, _)| *key);
                for (key, value) in fields.iter_mut() {
                    let wanted = (key.as_str(), value.as_str());
                    if let Ok(at) = crate::generated::locale::TRANSFORM_ALIAS
                        .binary_search_by(|(k, from, _)| (*k, *from).cmp(&wanted))
                    {
                        *value = crate::generated::locale::TRANSFORM_ALIAS[at].2.to_string();
                    }
                }
            }
            Extension::Other { .. } => {}
        }
    }
    tag.extensions.sort_by_key(Extension::singleton);
}

/// The alias rules, applied until none matches.
pub(super) fn canonicalize_id(id: &mut LanguageId) {
    id.variants.sort_unstable();
    for _ in 0..ALIAS_PASSES {
        let Some(rule) = best_rule(id) else { break };
        if !apply(id, &ALIASES[rule]) {
            break;
        }
    }
}

/// The lowest-ranked rule that matches, or none.
///
/// [`ALIASES`] is in rank order and each bucket run in rule order, so the smallest first match
/// across buckets is the answer.
pub(super) fn best_rule(id: &LanguageId) -> Option<usize> {
    let mut best = usize::MAX;
    let mut consider = |bucket: Bucket, key: &str| {
        let Ok(at) = bucket.binary_search_by_key(&key, |(name, _, _)| name) else {
            return;
        };
        let (_, start, count) = bucket[at];
        for &rule in &ALIAS_INDEX[start as usize..(start + count) as usize] {
            let rule = rule as usize;
            if rule >= best {
                break;
            }
            if id.matches(&ALIASES[rule]) {
                best = rule;
                break;
            }
        }
    };
    if !id.language.is_empty() {
        consider(
            crate::generated::locale::ALIAS_BY_LANGUAGE,
            id.language.as_str(),
        );
    }
    if !id.script.is_empty() {
        consider(
            crate::generated::locale::ALIAS_BY_SCRIPT,
            id.script.as_str(),
        );
    }
    if !id.region.is_empty() {
        consider(
            crate::generated::locale::ALIAS_BY_REGION,
            id.region.as_str(),
        );
    }
    for variant in &id.variants {
        consider(crate::generated::locale::ALIAS_BY_VARIANT, variant.as_str());
    }
    (best != usize::MAX).then_some(best)
}

/// Rewrites the fields a rule names, answering whether anything changed.
///
/// UTS #35's rule, a constrained field becoming the replacement's and an unconstrained one filled
/// only where empty.
pub(super) fn apply(id: &mut LanguageId, rule: &Alias) -> bool {
    let before = id.clone();
    let (from_language, from_script, from_region, from_variants) = rule.from;
    let (to_language, to_script, to_region, to_variants) = rule.to;

    replace(&mut id.language, from_language, to_language);
    replace(&mut id.script, from_script, to_script);
    if !from_region.is_empty() || (id.region.is_empty() && !to_region.is_empty()) {
        id.region = choose_region(id, to_region);
    }
    if !from_variants.is_empty() {
        id.variants
            .retain(|have| !from_variants.split('-').any(|gone| *have == *gone));
        for variant in to_variants.split('-').filter(|v| !v.is_empty()) {
            let variant = Subtag::from_ascii(variant);
            if !id.variants.contains(&variant) {
                id.variants.push(variant);
            }
        }
        id.variants.sort_unstable();
    } else if id.variants.is_empty() && !to_variants.is_empty() {
        id.variants = to_variants.split('-').map(Subtag::from_ascii).collect();
        id.variants.sort_unstable();
    }
    *id != before
}

/// One scalar field, by the same rule.
pub(super) fn replace(field: &mut Subtag, from: &str, to: &str) {
    if !from.is_empty() {
        *field = if to.is_empty() {
            Subtag::default()
        } else {
            Subtag::from_ascii(to)
        };
    } else if field.is_empty() && !to.is_empty() {
        *field = Subtag::from_ascii(to);
    }
}

/// The Territory Exception, which of several replacement regions a tag gets.
///
/// `hy-SU` is `hy-AM` and `ru-SU` is `ru-RU`, by where the language and script are most likely
/// spoken.
pub(super) fn choose_region(id: &LanguageId, replacement: &str) -> Subtag {
    let Some(first) = replacement
        .split(' ')
        .next()
        .filter(|part| !part.is_empty())
    else {
        return Subtag::default();
    };
    if replacement.as_bytes().contains(&b' ')
        && let Some(likely) = likely_region(id.language, id.script)
        && replacement.split(' ').any(|part| likely == *part)
    {
        return likely;
    }
    Subtag::from_ascii(first)
}

/// The region a language and script are most likely to be used in.
///
/// A bare table lookup, not a maximize, canonicalization is what asked, and asking it back would be
/// a loop.
pub(super) fn likely_region(language: Subtag, script: Subtag) -> Option<Subtag> {
    let (language, script) = (language.as_str(), script.as_str());
    likely_lookup(language, script, "")
        .or_else(|| likely_lookup(language, "", ""))
        .map(|found| found.region)
        .filter(|region| !region.is_empty())
}

/// `CanonicalizeUValue`, what a `-u-` keyword's value is called when it has more than one name.
pub(crate) fn canonicalize_uvalue(key: &str, value: &str) -> String {
    let mut value = value.to_ascii_lowercase();
    canonicalize_keyword(key, &mut value);
    value
}

/// A `-u-` keyword's value, in the spelling CLDR calls canonical.
pub(super) fn canonicalize_keyword(key: &str, value: &mut String) {
    if let Ok(at) = crate::generated::locale::KEYWORD_ALIAS
        .binary_search_by(|(k, from, _)| (*k, *from).cmp(&(key, value.as_str())))
    {
        *value = crate::generated::locale::KEYWORD_ALIAS[at].2.to_string();
    }
    // `sd` names a subdivision and `rg` a region override, which are the same kind of code and
    // are aliased by the same data.
    if (key == "sd" || key == "rg")
        && let Ok(at) = crate::generated::locale::SUBDIVISION_ALIAS
            .binary_search_by_key(&value.as_str(), |(from, _)| from)
    {
        *value = crate::generated::locale::SUBDIVISION_ALIAS[at]
            .1
            .to_string();
    }
    // "A ufield value 'true' is removed", `en-u-kb-true` is `en-u-kb`.
    if value == "true" {
        value.clear();
    }
}

/// One record's key, as the table stores it.
pub(super) fn likely_key(language: &str, script: &str, region: &str) -> [u8; 10] {
    let mut key = [b'.'; 10];
    key[..language.len()].copy_from_slice(language.as_bytes());
    key[3..3 + script.len()].copy_from_slice(script.as_bytes());
    key[7..7 + region.len()].copy_from_slice(region.as_bytes());
    key
}

/// The record for a key, if the table has one.
///
/// A hand-written binary search rather than `slice::binary_search_by`, because what is being
/// searched is not a slice of records but one flat array, the comparison has to index into it.
pub(super) fn likely_lookup(language: &str, script: &str, region: &str) -> Option<LanguageId> {
    let key = likely_key(language, script, region);
    let (mut low, mut high) = (0usize, LIKELY.len() / LIKELY_RECORD);
    while low < high {
        let middle = low + (high - low) / 2;
        let at = middle * LIKELY_RECORD;
        match LIKELY[at..at + 10].cmp(&key[..]) {
            std::cmp::Ordering::Less => low = middle + 1,
            std::cmp::Ordering::Greater => high = middle,
            std::cmp::Ordering::Equal => {
                let value = &LIKELY[at + 10..at + LIKELY_RECORD];
                return Some(LanguageId {
                    language: field(&value[0..3]),
                    script: field(&value[3..7]),
                    region: field(&value[7..10]),
                    variants: SmallVec::new(),
                });
            }
        }
    }
    None
}

/// One padded field of a record.
pub(super) fn field(bytes: &[u8]) -> Subtag {
    let end = bytes
        .iter()
        .position(|byte| *byte == b'.')
        .unwrap_or(bytes.len());
    Subtag::new(std::str::from_utf8(&bytes[..end]).unwrap_or_default()).unwrap_or_default()
}

/// `AddLikelySubtags`, filling in a language's most likely script and region.
///
/// Answers whether the table said anything. A tag unknown to CLDR comes back untouched and `false`.
pub(crate) fn add_likely_subtags(id: &mut LanguageId) -> bool {
    canonicalize_id(id);
    if !id.language.is_empty() && !id.script.is_empty() && !id.region.is_empty() {
        return true;
    }
    let (language, script, region) = (id.language.as_str(), id.script.as_str(), id.region.as_str());
    let found = likely_lookup(language, script, region)
        .or_else(|| {
            (!script.is_empty())
                .then(|| likely_lookup(language, script, ""))
                .flatten()
        })
        .or_else(|| {
            (!region.is_empty())
                .then(|| likely_lookup(language, "", region))
                .flatten()
        })
        .or_else(|| likely_lookup(language, "", ""));
    let Some(found) = found else { return false };
    if id.language.is_empty() {
        id.language = found.language;
    }
    if id.script.is_empty() {
        id.script = found.script;
    }
    if id.region.is_empty() {
        id.region = found.region;
    }
    true
}

/// `RemoveLikelySubtags`, the shortest tag that maximizes to the same thing.
pub(crate) fn remove_likely_subtags(id: &mut LanguageId) -> bool {
    let mut max = id.clone();
    if !add_likely_subtags(&mut max) {
        return false;
    }
    let variants = std::mem::take(&mut max.variants);
    for trial in [
        LanguageId {
            language: max.language,
            ..LanguageId::default()
        },
        LanguageId {
            language: max.language,
            region: max.region,
            ..LanguageId::default()
        },
        LanguageId {
            language: max.language,
            script: max.script,
            ..LanguageId::default()
        },
    ] {
        let mut probe = trial.clone();
        if add_likely_subtags(&mut probe) && probe == max {
            *id = trial;
            id.variants = variants;
            return true;
        }
    }
    *id = max;
    id.variants = variants;
    true
}
