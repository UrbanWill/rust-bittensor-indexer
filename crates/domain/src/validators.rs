//! What the `validators` job reads from the chain at one block, and the snapshot it computes.

use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU64, NonZeroU128};

use crate::{Alpha, Coldkey, Hotkey, NetUid, RaoSum, Take};

/// Every chain value the validator snapshot is computed from, at one block. Each list is sorted
/// by its key, so the same block always gives the same value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatorInputs {
    /// Each delegate with its take, from `Delegates`.
    pub delegates: Vec<(Hotkey, Take)>,
    /// Each hotkey's total alpha on each subnet, from `TotalHotkeyAlpha`.
    pub alpha: Vec<(Hotkey, NetUid, Alpha)>,
    /// Each coldkey with the hotkeys it stakes to, from `StakingHotkeys`. Each hotkey list keeps
    /// the chain's order.
    pub staking: Vec<(Coldkey, Vec<Hotkey>)>,
    /// The owner of each delegate, from `Owner`.
    pub owners: Vec<(Hotkey, Coldkey)>,
    /// The identity name of each owner in `owners`, from `IdentitiesV2`. `None` when the owner has
    /// no identity or its name is empty.
    pub names: Vec<(Coldkey, Option<String>)>,
    /// The raw bits of each subnet's `I96F32` `SubnetMovingPrice`, for every subnet but root.
    pub moving_price_bits: Vec<(NetUid, i128)>,
    /// `TaoWeight`, out of `u64::MAX`.
    pub tao_weight: u64,
    /// Every `AlphaDividendsPerSubnet` entry, zeros included.
    pub dividends: Vec<(NetUid, Hotkey, Alpha)>,
}

/// One `validator` row: a delegate with stake, and three figures computed from the chain at the
/// snapshot block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatorRow {
    /// The delegate's hotkey.
    pub hotkey: Hotkey,
    /// The coldkey that owns the hotkey, from `Owner`.
    pub owner: Option<Coldkey>,
    /// The owner's identity name.
    pub name: Option<String>,
    /// The `Delegates` take.
    pub take: Take,
    /// The sum over the hotkey's subnets of each stake's TAO value in rao, each term floored: the
    /// alpha times `SubnetMovingPrice` on a subnet, and the stake times `TaoWeight` at root.
    pub weighted_stake: RaoSum,
    /// The number of coldkeys whose `StakingHotkeys` list holds the hotkey.
    pub nominators: u32,
    /// The number of added subnets, root included, where the hotkey's dividends are nonzero.
    pub active_subnets: u32,
}

/// One `validator_subnet` row: a delegate's nonzero alpha on one subnet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatorSubnetRow {
    /// The delegate's hotkey.
    pub hotkey: Hotkey,
    /// The subnet.
    pub netuid: NetUid,
    /// `TotalHotkeyAlpha` of the hotkey on the subnet. At root it is TAO in rao.
    pub alpha_stake: Alpha,
}

/// The `validator` and `validator_subnet` rows of one block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatorSnapshot {
    /// One row per delegate with nonzero alpha on some subnet, sorted by hotkey.
    pub rows: Vec<ValidatorRow>,
    /// One row per nonzero alpha of a delegate, sorted by hotkey, then by netuid.
    pub subnets: Vec<ValidatorSubnetRow>,
}

/// Why a snapshot figure cannot be computed exactly.
#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub enum MathError {
    /// The named quantity does not fit its integer type.
    #[error("{what} overflowed")]
    Overflow {
        /// The quantity that overflowed.
        what: &'static str,
    },
    /// The named chain value is below zero, where the snapshot needs a value of zero or more.
    #[error("{what} is negative")]
    Negative {
        /// The value that is negative.
        what: &'static str,
    },
}

/// Computes the snapshot rows from one block's inputs.
///
/// A hotkey gets a row only when it is a key of `Delegates` and has nonzero alpha on some subnet.
/// A subnet counts toward `active_subnets` when it is root or has a `SubnetMovingPrice` entry,
/// because the inputs hold a moving price for every added subnet but root.
pub fn validator_snapshot(i: &ValidatorInputs) -> Result<ValidatorSnapshot, MathError> {
    let takes: BTreeMap<Hotkey, Take> = i.delegates.iter().copied().collect();
    let owners: BTreeMap<Hotkey, Coldkey> = i.owners.iter().copied().collect();
    let names: BTreeMap<Coldkey, &Option<String>> = i
        .names
        .iter()
        .map(|(coldkey, name)| (*coldkey, name))
        .collect();
    let prices: BTreeMap<NetUid, i128> = i.moving_price_bits.iter().copied().collect();

    let mut stakes: BTreeMap<Hotkey, (Take, RaoSum)> = BTreeMap::new();
    let mut subnets = Vec::new();
    for &(hotkey, netuid, alpha) in &i.alpha {
        let Some(&take) = takes.get(&hotkey) else {
            continue;
        };
        if alpha == Alpha::ZERO {
            continue;
        }
        let term = weighted_term(alpha, netuid, prices.get(&netuid).copied(), i.tao_weight)?;
        let (_, sum) = stakes.entry(hotkey).or_insert((take, RaoSum::ZERO));
        *sum = sum.checked_add(term).ok_or(MathError::Overflow {
            what: "weighted_stake",
        })?;
        subnets.push(ValidatorSubnetRow {
            hotkey,
            netuid,
            alpha_stake: alpha,
        });
    }
    subnets.sort_unstable_by_key(|row| (row.hotkey, row.netuid));

    let nominated: BTreeSet<(Hotkey, Coldkey)> = i
        .staking
        .iter()
        .flat_map(|(coldkey, hotkeys)| hotkeys.iter().map(|hotkey| (*hotkey, *coldkey)))
        .collect();
    let nominators = count_per_hotkey(nominated.iter().map(|&(h, _)| h), "nominators")?;

    let paid: BTreeSet<(Hotkey, NetUid)> = i
        .dividends
        .iter()
        .filter(|&&(netuid, _, dividend)| {
            dividend != Alpha::ZERO && (netuid == NetUid::ROOT || prices.contains_key(&netuid))
        })
        .map(|&(netuid, hotkey, _)| (hotkey, netuid))
        .collect();
    let active = count_per_hotkey(paid.iter().map(|&(h, _)| h), "active_subnets")?;

    let rows = stakes
        .into_iter()
        .map(|(hotkey, (take, weighted_stake))| {
            let owner = owners.get(&hotkey).copied();
            ValidatorRow {
                hotkey,
                owner,
                name: owner
                    .and_then(|coldkey| names.get(&coldkey))
                    .and_then(|name| (*name).clone()),
                take,
                weighted_stake,
                nominators: nominators.get(&hotkey).copied().unwrap_or(0),
                active_subnets: active.get(&hotkey).copied().unwrap_or(0),
            }
        })
        .collect();

    Ok(ValidatorSnapshot { rows, subnets })
}

/// One stake's TAO value in rao, floored.
///
/// At root it is `alpha × tao_weight / (2^64 − 1)`. On any other subnet it is
/// `alpha × moving_price_bits / 2^32`, and 0 when the subnet has no moving price. A product
/// that does not fit `u128` is an error.
fn weighted_term(
    alpha: Alpha,
    netuid: NetUid,
    moving_price_bits: Option<i128>,
    tao_weight: u64,
) -> Result<RaoSum, MathError> {
    let alpha = u128::from(alpha.get());
    if netuid == NetUid::ROOT {
        let product = alpha
            .checked_mul(u128::from(tao_weight))
            .ok_or(MathError::Overflow {
                what: "root alpha times TaoWeight",
            })?;
        return Ok(RaoSum::new(product / NonZeroU128::from(NonZeroU64::MAX)));
    }
    let Some(bits) = moving_price_bits else {
        return Ok(RaoSum::ZERO);
    };
    let bits = u128::try_from(bits).map_err(|_| MathError::Negative {
        what: "SubnetMovingPrice",
    })?;
    let product = alpha.checked_mul(bits).ok_or(MathError::Overflow {
        what: "alpha times SubnetMovingPrice",
    })?;
    Ok(RaoSum::new(
        product / const { NonZeroU128::new(1 << 32).unwrap() },
    ))
}

fn count_per_hotkey(
    hotkeys: impl Iterator<Item = Hotkey>,
    what: &'static str,
) -> Result<BTreeMap<Hotkey, u32>, MathError> {
    let mut counts: BTreeMap<Hotkey, u32> = BTreeMap::new();
    for hotkey in hotkeys {
        let n = counts.entry(hotkey).or_insert(0);
        *n = n.checked_add(1).ok_or(MathError::Overflow { what })?;
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn hk(n: u8) -> Hotkey {
        Hotkey::new([n; 32])
    }

    fn ck(n: u8) -> Coldkey {
        Coldkey::new([n; 32])
    }

    fn net(n: u16) -> NetUid {
        NetUid::new(n)
    }

    fn inputs() -> ValidatorInputs {
        ValidatorInputs {
            delegates: Vec::new(),
            alpha: Vec::new(),
            staking: Vec::new(),
            owners: Vec::new(),
            names: Vec::new(),
            moving_price_bits: Vec::new(),
            tao_weight: 0,
            dividends: Vec::new(),
        }
    }

    fn row(snapshot: &ValidatorSnapshot, hotkey: Hotkey) -> &ValidatorRow {
        snapshot.rows.iter().find(|r| r.hotkey == hotkey).unwrap()
    }

    #[test]
    fn weighted_stake_matches_a_hand_computed_case() {
        let i = ValidatorInputs {
            delegates: vec![(hk(1), Take::new(11_796))],
            alpha: vec![
                (hk(1), net(0), Alpha::new(1_000_000_005)),
                (hk(1), net(1), Alpha::new(1_000_000_003)),
                (hk(1), net(2), Alpha::new(5_000_000_000)),
                (hk(1), net(3), Alpha::new(1_000_000_001)),
            ],
            moving_price_bits: vec![(net(1), 5 << 31), (net(3), 3 << 30)],
            tao_weight: u64::MAX / 5,
            ..inputs()
        };

        let snapshot = validator_snapshot(&i).unwrap();

        let root = 1_000_000_005 / 5;
        let at_2_5_tao = 1_000_000_003 * 5 / 2;
        let no_moving_price = 0;
        let at_0_75_tao = 1_000_000_001 * 3 / 4;
        assert_eq!(
            row(&snapshot, hk(1)).weighted_stake,
            RaoSum::new(root + at_2_5_tao + no_moving_price + at_0_75_tao),
        );
    }

    #[test]
    fn weighted_stake_is_an_error_for_a_negative_moving_price() {
        let i = ValidatorInputs {
            delegates: vec![(hk(1), Take::new(0))],
            alpha: vec![(hk(1), net(1), Alpha::new(1))],
            moving_price_bits: vec![(net(1), -1)],
            ..inputs()
        };

        assert_eq!(
            validator_snapshot(&i),
            Err(MathError::Negative {
                what: "SubnetMovingPrice"
            }),
        );
    }

    #[test]
    fn weighted_stake_names_an_overflowing_product() {
        let i = ValidatorInputs {
            delegates: vec![(hk(1), Take::new(0))],
            alpha: vec![(hk(1), net(1), Alpha::new(u64::MAX))],
            moving_price_bits: vec![(net(1), i128::MAX)],
            ..inputs()
        };

        assert_eq!(
            validator_snapshot(&i),
            Err(MathError::Overflow {
                what: "alpha times SubnetMovingPrice"
            }),
        );
    }

    #[test]
    fn a_row_exists_only_for_a_delegate_with_nonzero_alpha() {
        let i = ValidatorInputs {
            delegates: vec![
                (hk(1), Take::new(0)),
                (hk(2), Take::new(0)),
                (hk(3), Take::new(0)),
            ],
            alpha: vec![
                (hk(1), net(0), Alpha::new(0)),
                (hk(1), net(1), Alpha::new(0)),
                (hk(3), net(1), Alpha::new(7)),
                (hk(4), net(1), Alpha::new(9)),
            ],
            moving_price_bits: vec![(net(1), 1 << 32)],
            ..inputs()
        };

        let snapshot = validator_snapshot(&i).unwrap();

        let hotkeys: Vec<_> = snapshot.rows.iter().map(|r| r.hotkey).collect();
        assert_eq!(hotkeys, [hk(3)]);
        assert_eq!(
            snapshot.subnets,
            [ValidatorSubnetRow {
                hotkey: hk(3),
                netuid: net(1),
                alpha_stake: Alpha::new(7)
            }],
        );
    }

    #[test]
    fn nominators_counts_each_coldkey_once() {
        let i = ValidatorInputs {
            delegates: vec![(hk(1), Take::new(0)), (hk(2), Take::new(0))],
            alpha: vec![
                (hk(1), net(0), Alpha::new(1)),
                (hk(2), net(0), Alpha::new(1)),
            ],
            staking: vec![
                (ck(1), vec![hk(1), hk(2), hk(1)]),
                (ck(2), vec![hk(1)]),
                (ck(3), vec![hk(9)]),
                (ck(4), Vec::new()),
            ],
            owners: vec![(hk(1), ck(2))],
            ..inputs()
        };

        let snapshot = validator_snapshot(&i).unwrap();

        assert_eq!(row(&snapshot, hk(1)).nominators, 2);
        assert_eq!(row(&snapshot, hk(2)).nominators, 1);
    }

    #[test]
    fn active_subnets_counts_added_subnets_with_nonzero_dividends() {
        let i = ValidatorInputs {
            delegates: vec![(hk(1), Take::new(0))],
            alpha: vec![(hk(1), net(1), Alpha::new(1))],
            moving_price_bits: vec![(net(1), 0), (net(2), 0), (net(3), 0)],
            dividends: vec![
                (net(0), hk(1), Alpha::new(4)),
                (net(1), hk(1), Alpha::new(1)),
                (net(2), hk(1), Alpha::new(0)),
                (net(3), hk(2), Alpha::new(5)),
                (net(9), hk(1), Alpha::new(6)),
            ],
            ..inputs()
        };

        let snapshot = validator_snapshot(&i).unwrap();

        assert_eq!(row(&snapshot, hk(1)).active_subnets, 2);
    }

    #[test]
    fn a_row_carries_the_take_owner_and_owner_name() {
        let i = ValidatorInputs {
            delegates: vec![(hk(1), Take::new(11_796)), (hk(2), Take::new(0))],
            alpha: vec![
                (hk(1), net(0), Alpha::new(1)),
                (hk(2), net(0), Alpha::new(1)),
            ],
            owners: vec![(hk(1), ck(7))],
            names: vec![(ck(7), Some("Seven".to_owned()))],
            ..inputs()
        };

        let snapshot = validator_snapshot(&i).unwrap();

        let one = row(&snapshot, hk(1));
        assert_eq!(
            (one.take, one.owner, one.name.as_deref()),
            (Take::new(11_796), Some(ck(7)), Some("Seven")),
        );
        let two = row(&snapshot, hk(2));
        assert_eq!((two.owner, two.name.as_deref()), (None, None));
    }

    #[test]
    fn rows_sort_by_hotkey_and_subnets_by_hotkey_then_netuid() {
        let i = ValidatorInputs {
            delegates: vec![
                (hk(1), Take::new(0)),
                (hk(2), Take::new(0)),
                (hk(3), Take::new(0)),
            ],
            alpha: vec![
                (hk(3), net(2), Alpha::new(1)),
                (hk(1), net(5), Alpha::new(1)),
                (hk(2), net(0), Alpha::new(1)),
                (hk(1), net(0), Alpha::new(1)),
                (hk(3), net(1), Alpha::new(1)),
            ],
            ..inputs()
        };

        let snapshot = validator_snapshot(&i).unwrap();

        let rows: Vec<_> = snapshot.rows.iter().map(|r| r.hotkey).collect();
        assert_eq!(rows, [hk(1), hk(2), hk(3)]);
        let subnets: Vec<_> = snapshot
            .subnets
            .iter()
            .map(|s| (s.hotkey, s.netuid))
            .collect();
        assert_eq!(
            subnets,
            [
                (hk(1), net(0)),
                (hk(1), net(5)),
                (hk(2), net(0)),
                (hk(3), net(1)),
                (hk(3), net(2)),
            ],
        );
    }

    type Wide = (u128, u128);

    fn wide_mul(a: u64, b: u128) -> Wide {
        let a = u128::from(a);
        let low = a.wrapping_mul(b & u128::from(u64::MAX));
        let high = a.wrapping_mul(b.wrapping_shr(64));
        let (lo, carry) = low.overflowing_add(high.wrapping_shl(64));
        (high.wrapping_shr(64).wrapping_add(u128::from(carry)), lo)
    }

    fn wide_shr_32((hi, lo): Wide) -> Wide {
        (
            hi.wrapping_shr(32),
            lo.wrapping_shr(32) | hi.wrapping_shl(96),
        )
    }

    fn wide_add((ahi, alo): Wide, (bhi, blo): Wide) -> Wide {
        let (lo, carry) = alo.overflowing_add(blo);
        (ahi.wrapping_add(bhi).wrapping_add(u128::from(carry)), lo)
    }

    enum Expected {
        Stake(u128),
        Negative,
        ProductOverflow,
        SumOverflow,
    }

    /// The exact sum in 256 bits, which holds every product of a `u64` and an `i128`.
    fn wide_sum(stakes: &BTreeMap<u16, (u64, Option<i128>)>, tao_weight: u64) -> Expected {
        let mut sum: Wide = (0, 0);
        for (&netuid, &(alpha, bits)) in stakes {
            let term = if netuid == 0 {
                let (_, product) = wide_mul(alpha, u128::from(tao_weight));
                (0, product.checked_div(u128::from(u64::MAX)).unwrap())
            } else {
                match bits.map(u128::try_from) {
                    None => (0, 0),
                    Some(Err(_)) => return Expected::Negative,
                    Some(Ok(bits)) => {
                        let product = wide_mul(alpha, bits);
                        if product.0 != 0 {
                            return Expected::ProductOverflow;
                        }
                        wide_shr_32(product)
                    }
                }
            };
            sum = wide_add(sum, term);
        }
        match sum {
            (0, stake) => Expected::Stake(stake),
            _ => Expected::SumOverflow,
        }
    }

    fn moving_price() -> impl Strategy<Value = Option<i128>> {
        prop_oneof![
            any::<i128>().prop_map(Some),
            (0..=i128::from(u64::MAX)).prop_map(Some),
            Just(None),
        ]
    }

    proptest! {
        #[test]
        fn weighted_stake_never_wraps(
            stakes in prop::collection::btree_map(
                0u16..6,
                (prop_oneof![1..=u64::MAX, 1..=21_000_000_000_000_000u64], moving_price()),
                1..6,
            ),
            tao_weight in any::<u64>(),
        ) {
            let i = ValidatorInputs {
                delegates: vec![(hk(1), Take::new(0))],
                alpha: stakes.iter().map(|(&n, &(alpha, _))| (hk(1), net(n), Alpha::new(alpha))).collect(),
                moving_price_bits: stakes
                    .iter()
                    .filter_map(|(&n, &(_, bits))| Some((net(n), bits?)))
                    .collect(),
                tao_weight,
                ..inputs()
            };

            let got = validator_snapshot(&i).map(|s| s.rows[0].weighted_stake);

            match wide_sum(&stakes, tao_weight) {
                Expected::Stake(stake) => prop_assert_eq!(got, Ok(RaoSum::new(stake))),
                Expected::Negative => prop_assert_eq!(
                    got,
                    Err(MathError::Negative { what: "SubnetMovingPrice" })
                ),
                Expected::ProductOverflow => prop_assert_eq!(
                    got,
                    Err(MathError::Overflow { what: "alpha times SubnetMovingPrice" })
                ),
                Expected::SumOverflow => prop_assert_eq!(
                    got,
                    Err(MathError::Overflow { what: "weighted_stake" })
                ),
            }
        }
    }
}
