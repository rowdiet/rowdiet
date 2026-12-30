//! The versions of migrations, which are the numbers that their file names start with.

use crate::Error;
use std::cmp::Ordering;

const SEPARATORS: [char; 4] = ['_', '.', '-', ':'];

/// The version of a migration. It prints as the file name has it, and compares by its numbers.
#[derive(Debug, Clone)]
pub struct Version {
    text: String,
    numbers: Vec<u64>,
}

impl Version {
    /// The version in the file name, or in the name of the folder around it when the file has
    /// none (`20240101_init/migration.sql`).
    pub fn of_path(path: &str) -> Option<Self> {
        Self::in_folder(path).1
    }

    /// The same, behind the folder in which such versions count.
    pub(crate) fn in_folder(path: &str) -> (&str, Option<Self>) {
        let (folder, file) = split_name(path);
        let (outer, name) = split_name(folder);
        match (Self::of_name(file), Self::of_name(name)) {
            (None, Some((version, _))) => (outer, Some(version)),
            (found, _) => (folder, found.map(|(version, _)| version)),
        }
    }

    /// The number behind an optional `V`, `U` or `B` with the parts that follow it, and the rest of the name.
    pub(crate) fn of_name(name: &str) -> Option<(Self, &str)> {
        let start = name.strip_prefix(['V', 'v', 'U', 'u', 'B', 'b']).unwrap_or(name);
        let mut parts = Vec::new();
        let mut end = 0;
        let mut rest = start;
        let mut in_time = false;
        loop {
            let (part, mut behind) = rest.split_at(rest.bytes().take_while(u8::is_ascii_digit).count());
            if in_time {
                behind = behind.strip_prefix(['Z', 'z']).unwrap_or(behind);
            }
            // `2024-01-31T23-59-59Z`, with any separators or none.
            let is_date = parts.len() == 2 || part.len() == "20240131".len();
            let time = behind
                .strip_prefix(['T', 't'])
                .filter(|time| is_date && time.starts_with(is_digit));
            in_time |= time.is_some();
            // `0012_2fa_codes.sql` is version 12, and `b2b_orders.sql` has none.
            let in_a_word = time.is_none() && behind.starts_with(char::is_alphabetic) && rest.len() < name.len();
            if part.is_empty() || in_a_word {
                break;
            }
            parts.push(part);
            end = start.len() - behind.len();
            match time.or_else(|| behind.strip_prefix(SEPARATORS)) {
                Some(next) => rest = next,
                None => break,
            }
        }
        let (text, rest) = start.split_at(end);
        let version = Self {
            text: text.to_string(),
            numbers: numbers(text, &parts)?,
        };
        Some((version, rest))
    }

    /// Whether the version is a point in time, at least the ten digits of a Unix time. Those of two folders
    /// can be compared.
    pub(crate) fn is_time(&self) -> bool {
        self.numbers[0] >= 1_000_000_000
    }
}

fn is_digit(c: char) -> bool {
    c.is_ascii_digit()
}

/// The folder and the name of a file.
pub(crate) fn split_name(path: &str) -> (&str, &str) {
    path.rsplit_once(['/', '\\']).unwrap_or(("", path))
}

/// `20240131235959999`
const DATE_DIGITS: usize = 17;

/// A date becomes one number with [`DATE_DIGITS`], because projects change the way they write it:
/// `2018-03-17-045712` has to come after `20170820180453` and before `20190101`.
fn numbers(text: &str, parts: &[&str]) -> Option<Vec<u64>> {
    let dashed = text.starts_with("20") && text.get(4..5) == Some("-") && text.get(7..8) == Some("-");
    let first = match parts {
        [_, _, day, time, ..] if dashed && day.len() == 2 && time.len() == 6 => 4,
        [_, _, day, ..] if dashed && day.len() == 2 => 3,
        _ => 1,
    };
    let (first, others) = parts.split_at_checked(first)?;
    let mut first = first.concat();
    if first.starts_with("20") && first.len() >= "20240131".len() {
        first = format!("{first:0<DATE_DIGITS$}")[..DATE_DIGITS].to_string();
    }
    let numbers = std::iter::once(first.as_str()).chain(others.iter().copied());
    let mut numbers: Vec<u64> = numbers.map(|number| number.parse().ok()).collect::<Option<_>>()?;
    // Flyway takes 2.0 for 2.
    while numbers.len() > 1 && numbers.ends_with(&[0]) {
        numbers.pop();
    }
    Some(numbers)
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.numbers == other.numbers
    }
}

impl Eq for Version {}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers.cmp(&other.numbers)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// Accepts what [`Version::of_path`] does: `133`, `V133`, or a whole file name.
impl std::str::FromStr for Version {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        let problem = || format!("\"{text}\" is no migration version such as 133 or V133__x.sql");
        Self::of_path(text).ok_or_else(|| Error(problem()))
    }
}

/// Written as its [`Display`](std::fmt::Display) text.
#[cfg(feature = "serde")]
impl serde::Serialize for Version {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[cfg(test)]
mod tests;
