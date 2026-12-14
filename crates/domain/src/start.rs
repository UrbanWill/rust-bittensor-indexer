use crate::schedule::first_scheduled;
use crate::{BlockNumber, Keeps, Schedule};
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

const FIRST_DTAO_BLOCK: BlockNumber = BlockNumber::new(4_920_350);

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

#[cfg(test)]
mod tests {
    use super::*;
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
}
