//! Where a job starts on its first run: the `jobs.<name>.start` setting, the block it resolves
//! to, and the search for the first block of a window of chain time.

use crate::plan::{BLOCK_SECS, FIRST_DTAO_BLOCK, first_scheduled};
use crate::{BlockNumber, Head, Keeps, Schedule, Timestamp};
use chrono::{DateTime, TimeDelta, Utc};
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

/// Where a job starts on its first run, the value of `jobs.<name>.start`.
///
/// Its text is `head`, `block:<number>`, `window:<duration>`, or `full`. A duration is a whole
/// number and one unit of `s`, `m`, `h`, or `d`, such as `31d`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// The newest block the job's schedule selects at or below the finalized head.
    Head,
    /// This block, or the first block after it that the job's schedule selects.
    Block(BlockNumber),
    /// The first block whose chain time is at most this long before the time of the head.
    Window(Duration),
    /// The first block the job can read: the first dTAO block, or the job's spec floor.
    Full,
}

const UNITS: [(char, u64); 4] = [('d', 86_400), ('h', 3_600), ('m', 60), ('s', 1)];

impl fmt::Display for Start {
    /// Prints the text that `FromStr` reads, with a window in the largest unit that holds it
    /// in a whole number, such as `window:31d` or `window:36h`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Head => f.write_str("head"),
            Self::Full => f.write_str("full"),
            Self::Block(n) => write!(f, "block:{n}"),
            Self::Window(window) => {
                let secs = window.as_secs();
                let (unit, count) = UNITS
                    .iter()
                    .find_map(|&(unit, size)| {
                        let whole = secs.checked_rem(size)? == 0;
                        whole.then_some((unit, secs.checked_div(size)?))
                    })
                    .unwrap_or(('s', secs));
                write!(f, "window:{count}{unit}")
            }
        }
    }
}

/// Text that is no start setting.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum InvalidStart {
    /// The text is none of the four forms.
    #[error("`{0}` is not `head`, `block:<number>`, `window:<duration>`, or `full`")]
    Unknown(String),
    /// The text after `block:` is not a block number.
    #[error("`{0}` is not a block number, as in `block:9490000`")]
    Block(String),
    /// The text after `window:` is not a whole number and a unit.
    #[error("`{0}` is not a duration such as `31d`, `36h`, `90m`, or `45s`")]
    Window(String),
    /// The window is zero.
    #[error("a window of no time is the start `head`")]
    ZeroWindow,
}

impl FromStr for Start {
    type Err = InvalidStart;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.split_once(':') {
            None if text == "head" => Ok(Self::Head),
            None if text == "full" => Ok(Self::Full),
            Some(("block", number)) => number
                .parse()
                .map(Self::Block)
                .map_err(|_| InvalidStart::Block(number.to_owned())),
            Some(("window", duration)) => window(duration).map(Self::Window),
            _ => Err(InvalidStart::Unknown(text.to_owned())),
        }
    }
}

fn window(text: &str) -> Result<Duration, InvalidStart> {
    let invalid = || InvalidStart::Window(text.to_owned());
    let unit = text.chars().next_back().ok_or_else(invalid)?;
    let size = UNITS
        .iter()
        .find_map(|&(u, size)| (u == unit).then_some(size))
        .ok_or_else(invalid)?;
    let digits = text.strip_suffix(unit).ok_or_else(invalid)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let secs = digits
        .parse::<u64>()
        .ok()
        .and_then(|count| count.checked_mul(size))
        .ok_or_else(invalid)?;
    if secs == 0 {
        return Err(InvalidStart::ZeroWindow);
    }

    Ok(Duration::from_secs(secs))
}

/// Why a start setting does not fit a job.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum UnfitStart {
    /// The job keeps only its newest snapshot, and the setting asks for older blocks.
    #[error("the job keeps only its newest snapshot, so its start is always `head`")]
    Snapshot,
    /// The block is below the first dTAO block.
    #[error("no job reads below block {FIRST_DTAO_BLOCK}, the first dTAO block. Use `full`")]
    BelowFirstDtaoBlock,
}

impl Start {
    /// Whether a job that keeps `keeps` can start here. A snapshot job reads only the newest
    /// scheduled block, so it takes `head` alone. No job reads below the first dTAO block.
    pub fn fits(self, keeps: Keeps) -> Result<(), UnfitStart> {
        match (self, keeps) {
            (Self::Head, _) => Ok(()),
            (_, Keeps::Snapshot) => Err(UnfitStart::Snapshot),
            (Self::Block(n), Keeps::History) if n < FIRST_DTAO_BLOCK => {
                Err(UnfitStart::BelowFirstDtaoBlock)
            }
            (Self::Block(_) | Self::Window(_) | Self::Full, Keeps::History) => Ok(()),
        }
    }
}

/// The first block a job can read: the first dTAO block, or `spec_floor`, the first block of a
/// job whose reads start at a spec.
pub fn first_readable(spec_floor: Option<BlockNumber>) -> BlockNumber {
    FIRST_DTAO_BLOCK.max(spec_floor.unwrap_or(FIRST_DTAO_BLOCK))
}

/// The block a job starts at when its start setting gives block `from`: the first block
/// `schedule` selects that is not below `from` or `first_readable(spec_floor)`.
pub fn start_block(
    from: BlockNumber,
    schedule: Schedule,
    spec_floor: Option<BlockNumber>,
) -> BlockNumber {
    first_scheduled(schedule, from.max(first_readable(spec_floor)))
}

/// Whether a table keeps every block that `start` asks for. `kept` is the age past which the
/// table's retention policy drops a row, and `None` is a table with no policy. A `Block` start
/// has no age until the time of its block is read, so the caller compares that time itself.
pub fn retention_covers(start: Start, kept: Option<Duration>) -> bool {
    match (start, kept) {
        (_, None) | (Start::Head | Start::Block(_), _) => true,
        (Start::Window(window), Some(kept)) => kept >= window,
        (Start::Full, Some(_)) => false,
    }
}

/// What a `WindowSearch` needs next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The chain time of this block. Give it to `WindowSearch::record`.
    Probe(BlockNumber),
    /// Nothing. This is the first block of the window.
    Found(BlockNumber),
}

/// The probes that guess the block from the block time, before the search halves what is left.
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
    /// The highest probed block whose time is before the target.
    before: Option<BlockNumber>,
    /// The lowest probed block whose time is at or after the target. The head at first.
    at_or_after: BlockNumber,
    /// The last block read, and the one read before it. The head is the first.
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

    /// The block where the target time falls, counted from the last block read at the block
    /// time between the last two. It is never the last block itself.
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

    /// The blocks that `ms` of chain time hold, rounded up, at the block time between the last
    /// two blocks read, or at 12 s a block before the second one.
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
    use std::num::NonZeroU32;

    const DAY: Duration = Duration::from_secs(86_400);

    fn block(n: u32) -> BlockNumber {
        BlockNumber::new(n)
    }

    fn every(k: u32) -> Schedule {
        Schedule::Every(NonZeroU32::new(k).unwrap())
    }

    #[test]
    fn each_form_parses_and_prints_as_it_was_written() {
        for (text, start) in [
            ("head", Start::Head),
            ("full", Start::Full),
            ("block:9490000", Start::Block(block(9_490_000))),
            ("block:0", Start::Block(block(0))),
            ("window:31d", Start::Window(DAY * 31)),
            ("window:36h", Start::Window(Duration::from_secs(36 * 3_600))),
            ("window:90m", Start::Window(Duration::from_secs(90 * 60))),
            ("window:45s", Start::Window(Duration::from_secs(45))),
        ] {
            assert_eq!(text.parse(), Ok(start), "{text}");
            assert_eq!(start.to_string(), text);
        }
    }

    #[test]
    fn a_window_prints_in_the_largest_unit_that_holds_it() {
        for (text, printed) in [
            ("window:48h", "window:2d"),
            ("window:1440m", "window:1d"),
            ("window:3600s", "window:1h"),
            ("window:61s", "window:61s"),
        ] {
            let start: Start = text.parse().unwrap();
            assert_eq!(start.to_string(), printed);
            assert_eq!(printed.parse(), Ok(start));
        }
    }

    #[test]
    fn text_that_is_no_start_names_what_is_wrong() {
        let message = |text: &str| text.parse::<Start>().unwrap_err().to_string();

        assert_eq!(
            message("latest"),
            "`latest` is not `head`, `block:<number>`, `window:<duration>`, or `full`"
        );
        assert_eq!(
            message("block:head"),
            "`head` is not a block number, as in `block:9490000`"
        );
        assert_eq!(
            message("window:2 days"),
            "`2 days` is not a duration such as `31d`, `36h`, `90m`, or `45s`"
        );
        assert_eq!(
            message("window:0d"),
            "a window of no time is the start `head`"
        );
        for text in [
            "",
            "Head",
            "head:",
            "full:1",
            "block:",
            "block:-1",
            "block:4294967296",
            "window:",
            "window:d",
            "window:1.5d",
            "window:+1d",
            "window:1w",
            "window:18446744073709551615d",
            "2d",
        ] {
            assert!(text.parse::<Start>().is_err(), "{text:?}");
        }
    }

    #[test]
    fn a_snapshot_job_takes_only_head() {
        assert_eq!(Start::Head.fits(Keeps::Snapshot), Ok(()));
        for start in [
            Start::Full,
            Start::Window(DAY),
            Start::Block(block(9_490_000)),
        ] {
            assert_eq!(start.fits(Keeps::Snapshot), Err(UnfitStart::Snapshot));
            assert_eq!(start.fits(Keeps::History), Ok(()));
        }
        assert_eq!(Start::Head.fits(Keeps::History), Ok(()));
    }

    #[test]
    fn no_job_starts_at_a_block_below_the_first_dtao_block() {
        let below = Start::Block(block(4_920_349));
        let first = Start::Block(block(4_920_350));

        assert_eq!(
            below.fits(Keeps::History),
            Err(UnfitStart::BelowFirstDtaoBlock)
        );
        assert_eq!(
            below.fits(Keeps::History).unwrap_err().to_string(),
            "no job reads below block 4920350, the first dTAO block. Use `full`"
        );
        assert_eq!(first.fits(Keeps::History), Ok(()));
    }

    const BASKET_FLOOR: BlockNumber = BlockNumber::new(8_765_684);

    #[test]
    fn the_start_is_the_first_scheduled_block_at_or_after_the_given_block() {
        assert_eq!(
            start_block(block(9_469_262), Schedule::EveryBlock, None),
            block(9_469_262)
        );
        assert_eq!(
            start_block(block(9_260_462), every(500), Some(BASKET_FLOOR)),
            block(9_260_500)
        );
        assert_eq!(
            start_block(block(9_490_800), every(100), None),
            block(9_490_800)
        );
    }

    #[test]
    fn a_start_below_the_first_readable_block_moves_up_to_it() {
        assert_eq!(
            start_block(block(0), Schedule::EveryBlock, None),
            block(4_920_350)
        );
        assert_eq!(start_block(block(0), every(100), None), block(4_920_400));
        assert_eq!(
            start_block(block(8_000_000), Schedule::EveryBlock, Some(BASKET_FLOOR)),
            BASKET_FLOOR
        );
        assert_eq!(
            start_block(block(8_000_000), every(500), Some(BASKET_FLOOR)),
            block(8_766_000)
        );
        assert_eq!(first_readable(Some(block(7))), block(4_920_350));
    }

    #[test]
    fn the_start_is_a_block_the_schedule_selects() {
        for schedule in [Schedule::EveryBlock, every(100), every(500)] {
            for from in [0, 4_920_350, 9_490_862, u32::MAX] {
                for floor in [None, Some(BASKET_FLOOR), Some(block(u32::MAX))] {
                    let start = start_block(block(from), schedule, floor);
                    assert!(schedule.selects(start), "{schedule:?} {from} {floor:?}");
                }
            }
        }
    }

    #[test]
    fn a_retention_policy_covers_a_window_no_longer_than_it() {
        let window = |n| Start::Window(DAY * n);

        assert!(retention_covers(window(2), Some(DAY * 4)));
        assert!(retention_covers(window(4), Some(DAY * 4)));
        assert!(!retention_covers(window(7), Some(DAY * 4)));
        assert!(!retention_covers(Start::Full, Some(DAY * 4)));
        assert!(retention_covers(Start::Full, None));
        assert!(retention_covers(window(7), None));
        assert!(retention_covers(Start::Head, Some(DAY)));
        assert!(retention_covers(Start::Block(block(1)), Some(DAY)));
    }

    const HEAD: u32 = 9_490_862;
    const HEAD_MS: i64 = 1_762_963_812_000;

    fn at_ms(ms: i64) -> Timestamp {
        Timestamp(DateTime::from_timestamp_millis(ms).unwrap())
    }

    /// Runs the search over a chain whose block `n` has the time `ms_at(n)`, and returns the
    /// block it found with the blocks it probed.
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

    /// A chain with a block every 12 s.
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

    /// A chain that misses one slot in 200, so that 201 slots hold 200 blocks.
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

    /// A chain that stood still for 3 days, 10 days before the head.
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
        /// Over any chain whose times rise, the search finds the first block at or after the
        /// target, within its bound on probes.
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
