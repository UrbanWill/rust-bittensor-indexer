//! The search for the first block of a window of chain time.

use crate::plan::BLOCK_SECS;
use crate::{BlockNumber, Head, Timestamp};
use chrono::{DateTime, TimeDelta, Utc};
use std::time::Duration;

/// What a `WindowSearch` needs next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The chain time of this block. Give it to `WindowSearch::record`.
    Probe(BlockNumber),
    /// Nothing. This is the first block of the window.
    Found(BlockNumber),
}

const GUESSED_PROBES: u32 = 6;

/// The search for the first block of a window: the lowest block, not below a floor, whose chain
/// time is at or after the time of the head minus the window.
///
/// It holds no connection. `step` names the block whose time it needs, and `record` takes that
/// time. Block times rise with the block number, so each probe leaves fewer blocks.
///
/// The first probes guess where the target time falls. The first one assumes 12 s a block, and
/// each later one takes the block time between the last two blocks it read. On a chain that
/// keeps its block time the search ends in 2 to 4 probes, and it reads no block far below the
/// window. After `GUESSED_PROBES` probes it halves what is left, so it never takes more than
/// `GUESSED_PROBES + ⌈log2(head − floor + 1)⌉` probes, which is 29 between the first dTAO block
/// and block 9,700,000.
#[derive(Clone, Debug)]
pub struct WindowSearch {
    target: Timestamp,
    floor: BlockNumber,
    before: Option<BlockNumber>,
    at_or_after: BlockNumber,
    last: (BlockNumber, Timestamp),
    previous: Option<(BlockNumber, Timestamp)>,
    probes: u32,
}

impl WindowSearch {
    /// The search for the first block at or above `floor` whose time is at most `window` before
    /// the time of `head`.
    pub fn new(head: Head, window: Duration, floor: BlockNumber) -> WindowSearch {
        let target = TimeDelta::from_std(window)
            .ok()
            .and_then(|window| head.ts.0.checked_sub_signed(window))
            .unwrap_or(DateTime::<Utc>::MIN_UTC);

        WindowSearch {
            target: Timestamp(target),
            floor,
            before: None,
            at_or_after: head.number,
            last: (head.number, head.ts),
            previous: None,
            probes: 0,
        }
    }

    /// The block to read the time of next, or the block the search found.
    pub fn step(&self) -> Step {
        let lowest = self
            .before
            .and_then(BlockNumber::next)
            .unwrap_or(self.floor);
        let found = self.at_or_after;
        let Some(highest) = found.prev().filter(|below| *below >= lowest) else {
            return Step::Found(found);
        };
        let guess = if self.probes < GUESSED_PROBES {
            self.guess()
        } else {
            let half = highest.get().saturating_sub(lowest.get()) / 2;
            BlockNumber::new(lowest.get().saturating_add(half))
        };

        Step::Probe(guess.clamp(lowest, highest))
    }

    /// Takes the chain time `ts` of `block`, the block `step` asked for.
    pub fn record(&mut self, block: BlockNumber, ts: Timestamp) {
        if ts >= self.target {
            self.at_or_after = block;
        } else {
            self.before = Some(block);
        }
        self.previous = Some(self.last);
        self.last = (block, ts);
        self.probes = self.probes.saturating_add(1);
    }

    fn guess(&self) -> BlockNumber {
        let (block, ts) = self.last;
        let ahead_ms = self.target.0.signed_duration_since(ts.0).num_milliseconds();
        let blocks = self.blocks_in(ahead_ms.unsigned_abs()).max(1);
        let guess = if ahead_ms > 0 {
            block.get().saturating_add(blocks)
        } else {
            block.get().saturating_sub(blocks)
        };

        BlockNumber::new(guess)
    }

    fn blocks_in(&self, ms: u64) -> u32 {
        let nominal = (1, BLOCK_SECS.saturating_mul(1_000));
        let (span_blocks, span_ms) = self
            .previous
            .map(|(previous, previous_ts)| {
                let (last, last_ts) = self.last;
                let ms = last_ts.0.signed_duration_since(previous_ts.0);
                (
                    u64::from(last.get().abs_diff(previous.get())),
                    ms.num_milliseconds().unsigned_abs(),
                )
            })
            .filter(|&(blocks, ms)| blocks > 0 && ms > 0)
            .unwrap_or(nominal);
        let blocks = u128::from(ms)
            .saturating_mul(u128::from(span_blocks))
            .div_ceil(u128::from(span_ms));

        u32::try_from(blocks).unwrap_or(u32::MAX)
    }
}

#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "the tests build chains of block times with plain arithmetic on small numbers"
)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const DAY: Duration = Duration::from_secs(86_400);

    fn block(n: u32) -> BlockNumber {
        BlockNumber::new(n)
    }

    const HEAD: u32 = 9_490_862;
    const HEAD_MS: i64 = 1_762_963_812_000;

    fn at_ms(ms: i64) -> Timestamp {
        Timestamp(DateTime::from_timestamp_millis(ms).unwrap())
    }

    fn search(window: Duration, floor: u32, ms_at: impl Fn(u32) -> i64) -> (BlockNumber, Vec<u32>) {
        let head = Head {
            number: block(HEAD),
            ts: at_ms(ms_at(HEAD)),
        };
        let mut search = WindowSearch::new(head, window, block(floor));
        let mut probed = Vec::new();
        loop {
            match search.step() {
                Step::Found(found) => return (found, probed),
                Step::Probe(n) => {
                    probed.push(n.get());
                    search.record(n, at_ms(ms_at(n.get())));
                }
            }
        }
    }

    fn steady(n: u32) -> i64 {
        HEAD_MS - 12_000 * i64::from(HEAD - n)
    }

    #[test]
    fn a_chain_at_12_seconds_a_block_takes_two_probes() {
        let (prices, prices_probes) = search(DAY * 2, 4_920_350, steady);
        let (epochs, epochs_probes) = search(DAY * 31, 4_920_350, steady);

        assert_eq!(prices, block(9_476_462));
        assert_eq!(prices_probes, [9_476_462, 9_476_461]);
        assert_eq!(epochs, block(9_267_662));
        assert_eq!(epochs_probes, [9_267_662, 9_267_661]);
    }

    fn with_missed_slots(n: u32) -> i64 {
        let back = i64::from(HEAD - n);
        HEAD_MS - 12_000 * (back + back / 200)
    }

    #[test]
    fn a_chain_that_misses_slots_takes_a_few_probes_and_none_far_below_the_window() {
        let (found, probes) = search(DAY * 31, 4_920_350, with_missed_slots);

        let target = HEAD_MS - 31 * 86_400_000;
        assert!(with_missed_slots(found.get()) >= target);
        assert!(with_missed_slots(found.get() - 1) < target);
        assert_eq!(found, block(9_268_772));
        assert_eq!(probes, [9_267_662, 9_268_773, 9_268_772, 9_268_771]);
    }

    fn with_a_halt(n: u32) -> i64 {
        let halted_at = HEAD - 72_000;
        let halt = if n < halted_at { 3 * 86_400_000 } else { 0 };
        steady(n) - halt
    }

    #[test]
    fn a_halt_inside_the_window_takes_four_probes() {
        let (found, probes) = search(DAY * 31, 4_920_350, with_a_halt);

        let target = HEAD_MS - 31 * 86_400_000;
        assert!(with_a_halt(found.get()) >= target);
        assert!(with_a_halt(found.get() - 1) < target);
        assert_eq!(found, block(9_289_262));
        assert_eq!(probes, [9_267_662, 9_287_357, 9_289_262, 9_289_261]);
    }

    #[test]
    fn a_window_that_reaches_below_the_floor_starts_at_the_floor() {
        let (found, probes) = search(DAY * 31, 9_400_000, steady);

        assert_eq!(found, block(9_400_000));
        assert_eq!(probes, [9_400_000]);
    }

    #[test]
    fn a_head_at_or_below_the_floor_is_found_with_no_probe() {
        assert_eq!(search(DAY, HEAD, steady), (block(HEAD), vec![]));
        assert_eq!(search(DAY, HEAD + 10, steady), (block(HEAD), vec![]));
    }

    proptest! {
        #[test]
        fn the_search_finds_the_first_block_of_the_window_within_its_bound(
            gaps in proptest::collection::vec(
                prop_oneof![9 => Just(12_000_i64), 1 => 1_i64..3_000_000],
                1..400,
            ),
            window_ms in 0_u64..40_000_000,
            floor_back in 0_usize..400,
        ) {
            let first = HEAD - u32::try_from(gaps.len()).unwrap();
            let mut times = vec![HEAD_MS];
            for gap in &gaps {
                times.push(times.last().unwrap() - gap);
            }
            times.reverse();
            let ms_at = |n: u32| times[usize::try_from(n - first).unwrap()];
            let floor = HEAD - u32::try_from(floor_back.min(gaps.len())).unwrap();

            let (found, probes) = search(Duration::from_millis(window_ms), floor, ms_at);

            let target = HEAD_MS - i64::try_from(window_ms).unwrap();
            let expected = (floor..=HEAD).find(|&n| ms_at(n) >= target).unwrap();
            prop_assert_eq!(found, block(expected));
            let blocks = u64::from(HEAD - floor) + 1;
            let bound = 6 + blocks.next_power_of_two().trailing_zeros();
            prop_assert!(probes.len() <= usize::try_from(bound).unwrap(), "{:?}", probes);
        }
    }
}
