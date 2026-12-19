//! The supported subset of Slurm's --array syntax, bounded before expanding ranges.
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
        let mut tasks = Vec::new();
        let limit = Self::ranges(spec, |start, end, step| {
            tasks.extend((start..=end).step_by(step as usize).map(Some));
        })?;
        // Most arrays are already ordered. Keep the same contiguous
        // storage for validation, grouping and individual lookups.
        tasks.sort_unstable();
        if tasks.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(Self::invalid());
        }
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        Ok(Self {
            workers: limit.min(cpus).min(tasks.len()),
            tasks,
        })
    }

    pub fn worker_index(spec: &str) -> io::Result<u32> {
        let invalid = || io::Error::other("SLURM_ARRAY_TASK_ID does not match the submitted array");
        let value = std::env::var("SLURM_ARRAY_TASK_ID").map_err(|_| invalid())?;
        let index = value.parse::<u32>().map_err(|_| invalid())?;
        if value != index.to_string() || !Self::contains(spec, index)? {
            return Err(invalid());
        }
        Ok(index)
    }

    // Recorded arrays have already been checked for duplicates. Looking
    // up one task should not require expanding the entire array.
    pub(super) fn first_index(spec: &str) -> io::Result<u32> {
        let mut first = u32::MAX;
        Self::ranges(spec, |start, _, _| first = first.min(start))?;
        Ok(first)
    }

    pub(super) fn contains(spec: &str, index: u32) -> io::Result<bool> {
        let mut found = false;
        Self::ranges(spec, |start, end, step| {
            found |= (start..=end).contains(&index) && (index - start).is_multiple_of(step);
        })?;
        Ok(found)
    }

    fn invalid() -> io::Error {
        io::Error::other(
            "invalid --array. Use indices like 0-9:2,12%3 (up to 100000 distinct tasks)",
        )
    }

    fn ranges(spec: &str, mut visit: impl FnMut(u32, u32, u32)) -> io::Result<usize> {
        let invalid = Self::invalid;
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
        let mut remaining = 100_000;
        for range in ranges.split(',') {
            let (start, end, step) = match range.split_once('-') {
                None => (number(range)?, number(range)?, 1),
                Some((start, rest)) => {
                    let (end, step) = rest.split_once(':').unwrap_or((rest, "1"));
                    (number(start)?, number(end)?, number(step)?)
                }
            };
            if start > end || step == 0 || (end - start) / step >= remaining {
                return Err(invalid());
            }
            remaining -= 1 + (end - start) / step;
            visit(start, end, step);
        }
        Ok(limit)
    }
}

#[test]
fn bounded_ranges() {
    assert_eq!(Array::first_index("9,2-6:2%1").unwrap(), 2);
    assert_eq!(
        Array::parse(Some("9,0-5:2%1")).unwrap().tasks,
        [Some(0), Some(2), Some(4), Some(9)]
    );
    for i in 0..=10 {
        assert_eq!(
            Array::contains("9,0-5:2%1", i).unwrap(),
            [0, 2, 4, 9].contains(&i)
        );
    }
    assert!(Array::contains("1-4294967295:4294967294", u32::MAX).unwrap());
    assert!(Array::contains("0-99999,100000", 0).is_err());
    for invalid in [
        "",
        "1%0",
        "1-3:0",
        "2-1",
        "3,3",
        "0-10:2,5-8",
        "0-4294967295",
        "0-99999,100000",
        "1%2%3",
    ] {
        assert!(Array::parse(Some(invalid)).is_err(), "{invalid}");
    }
}
