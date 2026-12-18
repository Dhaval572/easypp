//! The local subset of Slurm's --array syntax, bounded before expanding ranges.
use std::io;

pub(super) struct Array {
    pub tasks: Vec<Option<u32>>,
    pub workers: usize,
}

impl Array {
    // Keep individual task lookups bounded even for a sparse array.
    pub fn group(index: u32) -> u32 {
        index / 256
    }

    pub fn parse(spec: Option<&str>) -> io::Result<Self> {
        let Some(spec) = spec else {
            return Ok(Self {
                tasks: vec![None],
                workers: 1,
            });
        };
        let invalid = || {
            io::Error::other(
                "invalid --array. Use indices like 0-9:2,12%3 (up to 100000 distinct tasks)",
            )
        };
        let number = |n: &str| {
            n.parse::<u32>()
                .ok()
                .filter(|_| n.bytes().all(|b| b.is_ascii_digit()))
                .ok_or_else(invalid)
        };
        let (ranges, limit) = match spec.split_once('%') {
            Some((ranges, limit)) => (ranges, number(limit)? as usize),
            None => (spec, usize::MAX),
        };
        if limit == 0 {
            return Err(invalid());
        }
        let mut tasks = Vec::new();
        for range in ranges.split(',') {
            let (start, end, step) = match range.split_once('-') {
                None => (number(range)?, number(range)?, 1),
                Some((start, rest)) => {
                    let (end, step) = rest.split_once(':').unwrap_or((rest, "1"));
                    (number(start)?, number(end)?, number(step)?)
                }
            };
            if start > end || step == 0 || (end - start) / step >= 100_000 {
                return Err(invalid());
            }
            for index in (start..=end).step_by(step as usize) {
                if tasks.len() == 100_000 {
                    return Err(invalid());
                }
                tasks.push(Some(index));
            }
        }
        // Most arrays are already ordered. Keep the same contiguous
        // storage for validation, grouping and individual lookups.
        tasks.sort_unstable();
        if tasks.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(invalid());
        }
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        Ok(Self {
            workers: limit.min(cpus).min(tasks.len()),
            tasks,
        })
    }
}

#[test]
fn bounded_ranges() {
    assert_eq!(
        Array::parse(Some("9,0-5:2%1")).unwrap().tasks,
        [Some(0), Some(2), Some(4), Some(9)]
    );
    for invalid in [
        "",
        "1%0",
        "1-3:0",
        "2-1",
        "3,3",
        "0-10:2,5-8",
        "0-4294967295",
        "1%2%3",
    ] {
        assert!(Array::parse(Some(invalid)).is_err(), "{invalid}");
    }
}
