# codegen

Regenerates the checked-in code in `crates/*/src/generated/` and
`crates/rockjumper_cli/src/generated.rs`.

The data generators download the releases `versions.py` names into a cache directory on the
first run. Run a generator from the repository root, then format the result:

```sh
python3 codegen/gen_unicode.py && cargo fmt
```

`cargo xtask codegen` runs every generator and formats what they wrote, and those it names alone,
as `cargo xtask codegen unicode zones`. `--check` writes everything again, puts the files back and
fails where one differs from its generator's output. `gen_d8_flags.py` reads the help of a binary
given to it and is run by hand.

| Generator | Reads | Writes |
|---|---|---|
| `gen_case_folding.py` | UCD `CaseFolding.txt` | `crates/rockjumper_syntax/src/generated/case_folding.rs` |
| `gen_case_mapping.py` | UCD `UnicodeData.txt`, `SpecialCasing.txt` | `crates/rockjumper_syntax/src/generated/case_mapping.rs` |
| `gen_cldr.py` | CLDR JSON (`cldr-json`) | `crates/rockjumper_intl_data/src/generated/cldr.rs`, `crates/rockjumper/src/generated/cldr_core.rs` |
| `gen_collation.py` | DUCET `allkeys.txt`, CLDR `FractionalUCA.txt` | `crates/rockjumper/src/generated/ducet.rs` |
| `gen_d8_flags.py` | the help output of a `d8` binary | `crates/rockjumper_cli/src/generated.rs` (on stdout) |
| `gen_display.py` | CLDR JSON locale names | `crates/rockjumper_intl_data/src/generated/display.rs`, `crates/rockjumper/src/generated/display_core.rs` |
| `gen_locale.py` | CLDR JSON supplemental data | `crates/rockjumper/src/generated/locale.rs` |
| `gen_normalization.py` | UCD `UnicodeData.txt`, `DerivedNormalizationProps.txt` | `crates/rockjumper_syntax/src/generated/normalization.rs` |
| `gen_prefs.py` | CLDR JSON supplemental data | `crates/rockjumper/src/generated/prefs.rs` |
| `gen_segment.py` | UCD break properties, emoji data | `crates/rockjumper/src/generated/breaks.rs` |
| `gen_tailoring.py` | CLDR collation rules, DUCET, UCD | `crates/rockjumper_intl_data/src/generated/tailor.rs`, `crates/rockjumper/src/generated/tailor_core.rs` |
| `gen_umalqura.py` | ICU `islamcal.cpp` | `crates/rockjumper/src/generated/umalqura.rs` |
| `gen_unicode.py` | UCD, Unicode emoji data | `crates/rockjumper_syntax/src/generated/unicode.rs`, `property_names.rs`, `emoji_sequences.rs` |
| `gen_windows_zones.py` | CLDR `windowsZones.json` | `crates/rockjumper/src/generated/windows_zones.rs` |
| `gen_words.py` | ICU break-iterator dictionaries, UCD | `crates/rockjumper_intl_data/src/generated/words.rs`, `crates/rockjumper/src/generated/words_core.rs` |
| `gen_zones.py` | IANA tzdata, CLDR time zone names | `crates/rockjumper/src/generated/zones.rs` |
| `x64_clean_ops.py` | the lowering's source in `crates/rockjumper_jit/src/backend/` | `crates/rockjumper_jit/src/generated/x64_untouched.rs` (with `--write`) |

The generators share `versions.py`, `ucd.py`, `readable.py` and `download.py`, and
`gen_tailoring.py` imports `gen_collation.py`. `download.py` asks again when a connection fails, up
to five times, and writes a file only once it is whole. The generators are formatted with
`ruff format codegen`. Commit the regenerated files together with the change that caused them.
