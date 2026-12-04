//! The spec table: which spec each block's state reports and which spec executed it (D8).

use bt_domain::{BlockNumber, SpecAt, SpecVersion};
use std::collections::BTreeMap;

/// Every runtime upgrade from the base row on, keyed by upgrade block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionTable {
    first_block: BTreeMap<BlockNumber, SpecVersion>,
}

/// Why a specs file did not parse. Line numbers count from 1, the header being line 1.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SpecsError {
    /// The first line is not `spec,first_block`.
    #[error("the specs file does not start with `spec,first_block`")]
    Header,
    /// The line is not a spec and a block number.
    #[error("line {0} of the specs file is not `spec,first_block`")]
    Row(usize),
    /// The line's block or spec is not above the line before.
    #[error("line {0} of the specs file is not above the line before")]
    Order(usize),
}

const HEADER: &str = "spec,first_block";

impl VersionTable {
    /// Reads `fixtures/specs.csv`, which `chain specs` writes.
    pub fn seed() -> Result<VersionTable, SpecsError> {
        Self::parse(include_str!("../../../fixtures/specs.csv"))
    }

    /// Reads a specs file: the header, then one `spec,first_block` line per upgrade, with both
    /// the block and the spec going up line by line.
    pub fn parse(csv: &str) -> Result<VersionTable, SpecsError> {
        let mut lines = csv.lines().zip(1..);
        if lines.next().map(|(line, _)| line) != Some(HEADER) {
            return Err(SpecsError::Header);
        }

        let mut first_block = BTreeMap::new();
        let mut last: Option<(BlockNumber, SpecVersion)> = None;
        for (line, number) in lines {
            let (spec, block): (SpecVersion, BlockNumber) = line
                .split_once(',')
                .and_then(|(spec, block)| {
                    Some((SpecVersion::new(spec.parse().ok()?), block.parse().ok()?))
                })
                .ok_or(SpecsError::Row(number))?;
            if last.is_some_and(|(b, s)| block <= b || spec <= s) {
                return Err(SpecsError::Order(number));
            }
            first_block.insert(block, spec);
            last = Some((block, spec));
        }
        Ok(VersionTable { first_block })
    }

    /// Returns both specs of block `n`: `state` from the last row at or before `n`, and
    /// `executed_by` from the last row before `n`. Returns `None` at or before the base row's
    /// block, where no row gives the spec that executed it.
    pub fn spec_at(&self, n: BlockNumber) -> Option<SpecAt> {
        let (_, &executed_by) = self.first_block.range(..n).next_back()?;
        let (_, &state) = self.first_block.range(..=n).next_back()?;
        Some(SpecAt { executed_by, state })
    }

    /// Returns each row as its upgrade block and spec, in block order.
    pub fn rows(&self) -> impl Iterator<Item = (BlockNumber, SpecVersion)> + '_ {
        self.first_block.iter().map(|(&block, &spec)| (block, spec))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn specs(executed_by: u32, state: u32) -> Option<SpecAt> {
        Some(SpecAt {
            executed_by: SpecVersion::new(executed_by),
            state: SpecVersion::new(state),
        })
    }

    #[test]
    fn version_table_gives_both_specs_at_the_dtao_upgrade() {
        let table = VersionTable::seed().unwrap();
        let at = |n| table.spec_at(BlockNumber::new(n));
        assert_eq!(at(4_920_349), None);
        assert_eq!(at(4_920_350), specs(219, 233));
        assert_eq!(at(4_920_351), specs(233, 233));
    }

    #[test]
    fn version_table_seed_holds_every_spec_since_dtao() {
        let rows: Vec<_> = VersionTable::seed()
            .unwrap()
            .rows()
            .map(|(block, spec)| (block.get(), spec.get()))
            .collect();
        assert_eq!(rows.first(), Some(&(4_920_349, 219)));
        assert!(rows.contains(&(9_478_217, 490)));
        assert!(rows.len() >= 107, "{} rows", rows.len());
    }

    #[test]
    fn version_table_gives_specs_between_upgrades() {
        let table = VersionTable::parse("spec,first_block\n1,10\n2,20\n3,22\n").unwrap();
        let at = |n| table.spec_at(BlockNumber::new(n));
        assert_eq!(at(9), None);
        assert_eq!(at(10), None);
        assert_eq!(at(11), specs(1, 1));
        assert_eq!(at(20), specs(1, 2));
        assert_eq!(at(21), specs(2, 2));
        assert_eq!(at(22), specs(2, 3));
        assert_eq!(at(1_000), specs(3, 3));
    }

    #[test]
    fn version_table_with_only_a_header_is_empty() {
        let table = VersionTable::parse("spec,first_block\n").unwrap();
        assert_eq!(table.rows().count(), 0);
        assert_eq!(table.spec_at(BlockNumber::new(10)), None);
    }

    #[test]
    fn version_table_rejects_a_missing_header() {
        assert_eq!(VersionTable::parse(""), Err(SpecsError::Header));
        assert_eq!(
            VersionTable::parse("219,4920349\n"),
            Err(SpecsError::Header)
        );
    }

    #[test]
    fn version_table_rejects_a_bad_line() {
        for bad in ["219", "219,", "x,4920349", "219,4920349,1", "219,-1", ""] {
            let csv = format!("spec,first_block\n219,4920349\n{bad}\n233,4920350\n");
            assert_eq!(
                VersionTable::parse(&csv),
                Err(SpecsError::Row(3)),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn version_table_rejects_a_block_not_above_the_one_before() {
        for block in [4_920_349, 4_920_000] {
            let csv = format!("spec,first_block\n219,4920349\n233,{block}\n");
            assert_eq!(VersionTable::parse(&csv), Err(SpecsError::Order(3)));
        }
    }

    #[test]
    fn version_table_rejects_a_spec_that_goes_down() {
        for spec in [219, 218] {
            let csv = format!("spec,first_block\n219,4920349\n{spec},4920350\n");
            assert_eq!(VersionTable::parse(&csv), Err(SpecsError::Order(3)));
        }
    }
}
