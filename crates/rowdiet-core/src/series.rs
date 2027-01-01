//! The migrations of one run, in the order in which a database gets them.

use crate::version::{Version, split_name};
use crate::{Error, SqlSource};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) struct Migration<'a> {
    pub source: &'a SqlSource,
    pub version: Option<Version>,
    /// The folder in which the version counts.
    folder: &'a str,
}

pub(crate) struct Series<'a> {
    pub migrations: Vec<Migration<'a>>,
    /// Two files in different folders with the same version. Then each folder counts on its own.
    clash: Option<[&'a str; 2]>,
}

impl<'a> Series<'a> {
    pub fn of(sources: &'a [SqlSource]) -> Self {
        let mut migrations: Vec<Migration> = forward(sources).map(Migration::of).collect();
        let clash = clash(&migrations);
        migrations.sort_by(|a, b| {
            let folders = match clash {
                Some(_) => a.folder.cmp(b.folder),
                None => Ordering::Equal,
            };
            let unversioned = a.version.is_none().cmp(&b.version.is_none());
            folders.then(unversioned).then_with(|| a.version.cmp(&b.version))
        });
        Self { migrations, clash }
    }

    /// Whether versions can be compared across all migrations.
    pub fn has_one_sequence(&self) -> bool {
        self.clash.is_none()
    }

    /// The newest version that is older than this one.
    pub fn version_before(&self, version: &Version) -> Option<Version> {
        let versions = self.migrations.iter().filter_map(|m| m.version.as_ref());
        versions.filter(|other| *other < version).max().cloned()
    }

    /// An error when a check of the migrations after this version would pass forever.
    pub fn can_start_after(&self, after: &Version) -> Result<(), Error> {
        let versions = self.migrations.iter().filter_map(|m| m.version.as_ref());
        let problem = match (self.clash, versions.max()) {
            (Some([one, other]), _) => format!(
                "{one} and {other} have the same version. Check their folders one at a time, each with its own `after`"
            ),
            (None, Some(newest)) if newest >= after => return Ok(()),
            (None, Some(newest)) => format!("nothing to check after {after}, the newest migration is {newest}"),
            (None, None) => format!("nothing to check after {after}, no migration has a version in its name"),
        };
        Err(Error(problem))
    }
}

impl<'a> Migration<'a> {
    fn of(source: &'a SqlSource) -> Self {
        let (folder, version) = Version::in_folder(&source.name);
        Self {
            source,
            version,
            folder,
        }
    }
}

/// The files that run. The others only undo a migration, and a word such as `down` says so: as the name of
/// their folder, or in their own name next to a file with the same version. Flyway has `U1__x.sql` next to
/// `V1__x.sql` for it, while a `U` alone runs forward in refinery.
fn forward(sources: &[SqlSource]) -> impl Iterator<Item = &SqlSource> {
    let names: Vec<Name> = sources.iter().map(|source| Name::of(&source.name)).collect();
    let mut twins: BTreeMap<&Twin, Vec<&Name>> = BTreeMap::new();
    for name in &names {
        twins.entry(&name.twin).or_default().push(name);
    }
    let undone = |name: &Name| twins[&name.twin].iter().any(|other| name.undoes(other));
    let undone: Vec<bool> = names.iter().map(undone).collect();
    let outside = sources.iter().map(|source| undo_folders(&source.name)).min();
    let flyway: BTreeSet<Version> = sources
        .iter()
        .filter_map(|source| flyway_version('V', &source.name))
        .collect();
    let is_flyway_undo = move |path: &str| flyway_version('U', path).is_some_and(|version| flyway.contains(&version));
    sources.iter().zip(undone).filter_map(move |(source, undone)| {
        let undoes = undone || Some(undo_folders(&source.name)) > outside || is_flyway_undo(&source.name);
        (!undoes).then_some(source)
    })
}

/// What a migration has in common with the file that undoes it.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Twin {
    /// The folder, or the whole path of a file without a version.
    place: String,
    version: Option<Version>,
}

/// The path of a file, without the words in its own name that say `up` or `down`.
struct Name {
    twin: Twin,
    /// What stands behind the version.
    title: String,
    /// How many of these words say that the file goes back.
    back: usize,
}

impl Name {
    fn of(path: &str) -> Self {
        let (_, file) = split_name(path);
        let mut back = 0;
        let mut place = path[..path.len() - file.len()].to_string();
        for part in file.split_inclusive('.') {
            let name = part.trim_end_matches('.');
            let (rest, goes_back) = without_direction(name);
            back += usize::from(goes_back);
            if !rest.is_empty() {
                place.push_str(rest);
                place.push_str(&part[name.len()..]);
            }
        }
        let (folder, version) = Version::in_folder(&place);
        let title = behind_version(split_name(&place).1).to_string();
        back += usize::from(first_word(&title).0.eq_ignore_ascii_case("rollback"));
        let place = match version {
            Some(_) => folder.to_string(),
            None => place,
        };
        let twin = Twin { place, version };
        Self { twin, title, back }
    }

    /// Whether this file undoes the other one, which has the same folder and version. Behind the version
    /// the word can also belong to the name of a migration, as in `1_down_payment.sql`.
    fn undoes(&self, other: &Self) -> bool {
        let (word, name) = first_word(&self.title);
        let (first, rest) = first_word(&other.title);
        let back = match word.to_ascii_lowercase().as_str() {
            "undo" | "revert" => !says_back(first) && (name == other.title || name == rest),
            "down" => first.eq_ignore_ascii_case("up") && name == rest,
            _ => false,
        };
        self.back > other.back || (back && self.back == other.back)
    }
}

const GAPS: [char; 4] = ['_', '-', ' ', '.'];

fn says_back(word: &str) -> bool {
    const BACK: [&str; 6] = ["down", "downgrade", "undo", "revert", "reverse", "rollback"];
    BACK.iter().any(|back| back.eq_ignore_ascii_case(word))
}

fn behind_version(name: &str) -> &str {
    let title = Version::of_name(name).map_or(name, |(_, title)| title);
    title.trim_start_matches(GAPS)
}

fn first_word(title: &str) -> (&str, &str) {
    let (first, rest) = title.split_once(GAPS).unwrap_or((title, ""));
    (first, rest.trim_start_matches(GAPS))
}

/// `1_x_down` and `down_1_x` without the word for the direction, and whether that word says back.
fn without_direction(name: &str) -> (&str, bool) {
    const FORWARD: [&str; 3] = ["up", "do", "deploy"];
    let (first, behind) = name.split_once(GAPS).unwrap_or_default();
    if says_back(first) && Version::of_name(behind).is_some() {
        return (behind, true);
    }
    let start = name.rfind(GAPS).map_or(0, |gap| gap + 1);
    let last = &name[start..];
    let back = says_back(last);
    match back || FORWARD.iter().any(|word| word.eq_ignore_ascii_case(last)) {
        true => (name[..start].trim_end_matches(GAPS), back),
        false => (name, false),
    }
}

/// How many folders of a path are called only by such a word, as in `rollbacks/1_x.sql` and `_down/1_x.sql`.
fn undo_folders(path: &str) -> usize {
    let (folder, _) = split_name(path);
    let names = folder.split(['/', '\\']).map(|name| name.trim_matches(GAPS));
    names
        .filter(|name| says_back(name.trim_end_matches(['s', 'S'])))
        .count()
}

/// The version of a file such as `V1__x.sql`, with this letter in front.
fn flyway_version(letter: char, path: &str) -> Option<Version> {
    let (_, file) = split_name(path);
    let behind = file.strip_prefix([letter, letter.to_ascii_lowercase()])?;
    let named = behind.starts_with(|c: char| c.is_ascii_digit()) && behind.contains("__");
    named.then(|| Version::of_path(path)).flatten()
}

fn clash<'a>(migrations: &[Migration<'a>]) -> Option<[&'a str; 2]> {
    let mut seen: BTreeMap<&Version, &Migration<'a>> = BTreeMap::new();
    migrations.iter().find_map(|migration| {
        let number = migration.version.as_ref().filter(|version| !version.is_time())?;
        let first = seen.entry(number).or_insert(migration);
        (first.folder != migration.folder).then(|| [first, migration].map(|m| m.source.name.as_str()))
    })
}

#[cfg(test)]
mod tests;
