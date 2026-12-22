//! LuaTeX's category-code tables as seen by the `tex` library.
//!
//! LuaTeX keeps one sparse `sa_tree` per table id (`textcodes.c`), with table
//! `0` created by INITEX and others allocated by `\initcatcodetable` /
//! `\savecatcodetable`.  The public Lua accessors are
//! `tex.getcatcode([table,] char)` and `tex.setcatcode([global,] [table,]
//! char, code)`; a table id is valid only when it was initialised, and
//! `tex.print(table, ...)` falls back to the active table for an invalid id.
//!
//! This module is the bounded, deterministic in-crate store for those tables.
//! It holds at most [`MAX_CATCODE_TABLES`] materialised tables and
//! [`MAX_CATCODE_ABOVE_ENTRIES`] entries above the 256-character hot array;
//! going past either limit is a deterministic Lua error, never an allocation
//! failure.  A host that owns the engine's tables can answer through the
//! [`crate::Host`] catcode-table hooks instead.

use std::collections::{BTreeMap, BTreeSet};

/// LuaTeX's largest catcode table id (`CATCODE_MAX` in `textcodes.c`).
pub(crate) const CATCODE_TABLE_MAX: i64 = 0x7FFF;
/// LuaTeX's largest character code (`biggest_char`, `0x10FFFF`).
pub(crate) const MAX_CHARACTER: i64 = 0x10FFFF;
/// Largest valid category code.
pub(crate) const MAX_CATCODE: i64 = 15;

/// How many distinct tables the local store may materialise.
pub(crate) const MAX_CATCODE_TABLES: usize = 256;
/// How many sparse entries above character 255 all tables together may hold.
pub(crate) const MAX_CATCODE_ABOVE_ENTRIES: usize = 65_536;

/// The catcode INITEX gives a character (`initex_cat_codes`, `textcodes.c`).
#[must_use]
pub(crate) fn initex_catcode(ch: i64) -> u8 {
    if !(0..=MAX_CHARACTER).contains(&ch) {
        return 12;
    }
    match ch {
        0 | 0xFEFF => 9,
        13 => 5,
        32 => 10,
        37 => 14,
        92 => 0,
        127 => 15,
        65..=90 | 97..=122 => 11,
        _ => 12,
    }
}

#[derive(Clone)]
struct Table {
    /// Characters 0..=255: the array every tokenizer lookup hits first.
    codes: Box<[u8; 256]>,
    /// The sparse part, stored only where it differs from `Other` (12).
    above: BTreeMap<i64, u8>,
}

impl Table {
    fn initex() -> Table {
        let mut codes = Box::new([12u8; 256]);
        for (index, slot) in codes.iter_mut().enumerate() {
            *slot = initex_catcode(index as i64);
        }
        Table {
            codes,
            above: BTreeMap::new(),
        }
    }

    fn get(&self, ch: i64) -> u8 {
        if (0..256).contains(&ch) {
            return self.codes[ch as usize];
        }
        if let Some(&value) = self.above.get(&ch) {
            return value;
        }
        if ch == 0xFEFF {
            return 9;
        }
        12
    }

    /// Set a character's catcode.  Returns whether the sparse entry count
    /// grew.
    fn set(&mut self, ch: i64, value: u8) -> bool {
        if (0..256).contains(&ch) {
            self.codes[ch as usize] = value;
            return false;
        }
        // `0xFEFF` has an explicit non-Other default, so an `Other` override
        // must stay in the sparse map instead of being pruned.
        if value == 12 && ch != 0xFEFF {
            self.above.remove(&ch);
            false
        } else {
            self.above.insert(ch, value).is_none()
        }
    }

    fn above_len(&self) -> usize {
        self.above.len()
    }
}

/// The bounded local store of positive user catcode tables.
#[derive(Default)]
pub(crate) struct CatcodeTables {
    tables: BTreeMap<u16, Table>,
    valid: BTreeSet<u16>,
    above_entries: usize,
}

impl CatcodeTables {
    #[must_use]
    pub(crate) fn new() -> CatcodeTables {
        CatcodeTables::default()
    }

    /// Table 0 always exists in LuaTeX (`initializecatcodes`); other ids are
    /// valid only after an initialising primitive or a materialising local
    /// write.
    #[must_use]
    pub(crate) fn is_valid(&self, table: i64) -> bool {
        if table == 0 {
            return true;
        }
        u16::try_from(table)
            .ok()
            .is_some_and(|table| self.valid.contains(&table))
    }

    /// Mark a positive table as initialised.
    pub(crate) fn mark_valid(&mut self, table: u16) {
        self.valid.insert(table);
    }

    /// Look a character up in a table the local store has materialised.
    /// `None` means no local data exists, so the host must answer.
    #[must_use]
    pub(crate) fn get(&self, table: u16, ch: i64) -> Option<u8> {
        self.tables.get(&table).map(|table| table.get(ch))
    }

    /// Set one character in a table, materialising the table from INITEX
    /// defaults when it is new.  Range checks are the caller's job; this
    /// enforces the store bounds deterministically.
    pub(crate) fn set(&mut self, table: u16, ch: i64, value: u8) -> Result<(), String> {
        if !self.tables.contains_key(&table)
            && self.tables.len() >= MAX_CATCODE_TABLES
        {
            return Err(format!(
                "prelum-lua: catcode table store limit exceeded ({MAX_CATCODE_TABLES} tables)"
            ));
        }
        if !(0..256).contains(&ch) && value != 12 {
            let existing = self
                .tables
                .get(&table)
                .is_some_and(|data| data.above.contains_key(&ch));
            if !existing && self.above_entries >= MAX_CATCODE_ABOVE_ENTRIES {
                return Err(format!(
                    "prelum-lua: catcode table store limit exceeded ({MAX_CATCODE_ABOVE_ENTRIES} sparse entries)"
                ));
            }
        }
        let data = self.tables.entry(table).or_insert_with(Table::initex);
        let before = data.above_len();
        let inserted = data.set(ch, value);
        let after = data.above_len();
        if inserted && after > before {
            self.above_entries += after - before;
        } else if after < before {
            self.above_entries -= before - after;
        }
        Ok(())
    }

    /// The number of materialised tables, for tests and diagnostics.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn table_count(&self) -> usize {
        self.tables.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initex_defaults_match_luatex() {
        assert_eq!(initex_catcode(32), 10);
        assert_eq!(initex_catcode(b'%' as i64), 14);
        assert_eq!(initex_catcode(b'@' as i64), 12);
        assert_eq!(initex_catcode(b'A' as i64), 11);
        assert_eq!(initex_catcode(13), 5);
        assert_eq!(initex_catcode(0xFEFF), 9);
        assert_eq!(initex_catcode(0x1F600), 12);
    }

    #[test]
    fn store_materialises_tables_and_keeps_sparse_entries_bounded() {
        let mut tables = CatcodeTables::new();
        assert!(tables.get(1, 65).is_none());
        tables.set(1, 65, 12).expect("first table fits");
        assert_eq!(tables.get(1, 65), Some(12));
        assert_eq!(tables.get(1, 97), Some(11));
        assert!(!tables.is_valid(1));
        tables.mark_valid(1);
        assert!(tables.is_valid(1));
        assert_eq!(tables.table_count(), 1);

        for ch in 0..MAX_CATCODE_ABOVE_ENTRIES as i64 + 300 {
            let ch = 256 + ch;
            if let Err(error) = tables.set(1, ch, 11) {
                assert!(error.contains("sparse entries"));
                return;
            }
        }
        panic!("the sparse entry limit was never reached");
    }

    #[test]
    fn store_rejects_the_first_table_past_its_bound() {
        let mut tables = CatcodeTables::new();
        for table in 1..=MAX_CATCODE_TABLES as u16 {
            tables.set(table, 65, 12).expect("within the table bound");
        }
        let error = tables
            .set(MAX_CATCODE_TABLES as u16 + 1, 65, 12)
            .expect_err("past the bound must be deterministic");
        assert!(error.contains("tables"), "{error}");
    }
}
