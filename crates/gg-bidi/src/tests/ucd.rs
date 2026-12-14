//! Unicode's files in `ucd/`, decompressed, and the fields of their lines.

use std::fs;
use std::ops::RangeInclusive;
use std::path::Path;

use crate::Class;

/// The text of `name`, from `ucd/<name>.zst`.
pub(crate) fn read(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("ucd")
        .join(format!("{name}.zst"));
    let compressed =
        fs::read(&path).unwrap_or_else(|error| panic!("can't read {}: {error}", path.display()));
    let bytes = zstd::decode_all(compressed.as_slice()).expect("it decompresses");
    String::from_utf8(bytes).expect("it's UTF-8")
}

/// The Unicode version a file's first line names, as `# Scripts-17.0.0.txt` does.
pub(crate) fn version(text: &str) -> &str {
    let first = text.lines().next().unwrap_or_default();
    let name = first.trim_start_matches('#').trim();
    let name = name.strip_suffix(".txt").unwrap_or(name);
    name.rsplit('-').next().unwrap_or_default()
}

/// The fields of each line of data in `text`: split at semicolons and trimmed, comments cut.
pub(crate) fn records(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines().filter_map(|line| {
        let data = line.split('#').next().unwrap_or_default().trim();
        (!data.is_empty()).then(|| data.split(';').map(str::trim).collect())
    })
}

/// The code points a field names, as `0041` or `0041..005A` do.
pub(crate) fn code_points(field: &str) -> RangeInclusive<u32> {
    let (first, last) = field.split_once("..").unwrap_or((field, field));
    let parse = |hex: &str| u32::from_str_radix(hex.trim(), 16).expect("a code point in hex");
    parse(first)..=parse(last)
}

/// The class with the short name `name`, such as `AL`.
pub(crate) fn class_named(name: &str) -> Class {
    match name {
        "L" => Class::L,
        "R" => Class::R,
        "AL" => Class::AL,
        "EN" => Class::EN,
        "ES" => Class::ES,
        "ET" => Class::ET,
        "AN" => Class::AN,
        "CS" => Class::CS,
        "NSM" => Class::NSM,
        "BN" => Class::BN,
        "B" => Class::B,
        "S" => Class::S,
        "WS" => Class::WS,
        "ON" => Class::ON,
        "LRE" => Class::LRE,
        "LRO" => Class::LRO,
        "RLE" => Class::RLE,
        "RLO" => Class::RLO,
        "PDF" => Class::PDF,
        "LRI" => Class::LRI,
        "RLI" => Class::RLI,
        "FSI" => Class::FSI,
        "PDI" => Class::PDI,
        _ => panic!("no class is named {name}"),
    }
}
