//! Keywords (`dc:subject`) and hierarchical keywords (`lr:hierarchicalSubject`): what a user types, what a document
//! lists and what one change does to the lists. Rust-only, no C# counterpart. Pure: nothing is read or written here.

use std::collections::HashSet;
use std::sync::Arc;

use crate::text::ignore_case_key;

/// The longest typed keyword, in characters. A file may hold longer ones.
pub const MAX_KEYWORD_CHARS: usize = 64;
/// The most keywords of one typed entry. A file may hold more.
pub const MAX_KEYWORDS_PER_ENTRY: usize = 32;
/// The most keywords of one photo that are shown.
pub(super) const MAX_SHOWN_KEYWORDS: usize = 256;

/// Why a typed entry is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeywordError {
    Empty,
    TooLong,
    /// `|` separates the levels of a hierarchical keyword, which the app never creates.
    Hierarchy,
    TooMany,
    BadCharacter,
}

/// The keywords of a typed entry, split at `,` and `;`, with single spaces. Words that differ only in case are one
/// word and keep the first spelling.
pub fn parse_keywords(typed: &str) -> Result<Vec<String>, KeywordError> {
    let mut words = Vec::new();
    let mut seen = HashSet::new();
    for part in typed.split([',', ';']) {
        let word = part.split_whitespace().collect::<Vec<_>>().join(" ");
        if word.is_empty() {
            continue;
        }
        if word.contains('|') {
            return Err(KeywordError::Hierarchy);
        }
        if word.chars().count() > MAX_KEYWORD_CHARS {
            return Err(KeywordError::TooLong);
        }
        if word
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}'))
        {
            return Err(KeywordError::BadCharacter);
        }
        if seen.insert(ignore_case_key(&word)) {
            words.push(word);
        }
    }
    if words.is_empty() {
        return Err(KeywordError::Empty);
    }
    if words.len() > MAX_KEYWORDS_PER_ENTRY {
        return Err(KeywordError::TooMany);
    }
    Ok(words)
}

/// The words a photo shows: repeats ignoring case dropped, at most [`MAX_SHOWN_KEYWORDS`].
pub(super) fn shown(words: Vec<String>) -> Arc<[String]> {
    let mut seen = HashSet::new();
    words
        .into_iter()
        .filter(|word| seen.insert(ignore_case_key(word)))
        .take(MAX_SHOWN_KEYWORDS)
        .collect::<Vec<_>>()
        .into()
}

/// Both lists in file order, trimmed, empty items left out, repeats kept.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeywordLists {
    pub words: Vec<String>,
    pub paths: Vec<String>,
}

/// One change. `exact: false`: asked by the user, removing a word also removes every path whose last part is that word.
/// `exact: true`: what was really done, or its Undo: only the listed entries are touched.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeywordEdit {
    pub add: Vec<String>,
    pub remove: Vec<String>,
    pub add_paths: Vec<String>,
    pub remove_paths: Vec<String>,
    pub exact: bool,
}

impl KeywordEdit {
    pub fn adding(words: Vec<String>) -> Self {
        Self {
            add: words,
            ..Self::default()
        }
    }

    pub fn removing(words: Vec<String>) -> Self {
        Self {
            remove: words,
            ..Self::default()
        }
    }

    /// What this change really does to `lists`, as an exact edit.
    pub fn resolved(&self, lists: &KeywordLists) -> Self {
        let present = keys(&lists.words);
        let mut added = HashSet::new();
        let add = self
            .add
            .iter()
            .filter(|word| {
                let key = ignore_case_key(word);
                // An exact edit keeps repeats: an Undo may give back `Dog` and `dog`.
                !present.contains(&key) && (self.exact || added.insert(key))
            })
            .cloned()
            .collect();
        let unwanted = keys(&self.remove);
        let remove = lists
            .words
            .iter()
            .filter(|word| unwanted.contains(&ignore_case_key(word)))
            .cloned()
            .collect();
        let remove_paths = if self.exact {
            listed(&lists.paths, &self.remove_paths)
        } else {
            lists
                .paths
                .iter()
                .filter(|path| unwanted.contains(&ignore_case_key(leaf(path))))
                .cloned()
                .collect()
        };
        let known: HashSet<&str> = lists.paths.iter().map(String::as_str).collect();
        let add_paths = self
            .add_paths
            .iter()
            .filter(|path| !known.contains(path.as_str()))
            .cloned()
            .collect();
        Self {
            add,
            remove,
            add_paths,
            remove_paths,
            exact: true,
        }
    }

    /// The edit that takes a resolved edit back.
    pub fn inverse(&self) -> Self {
        Self {
            add: self.remove.clone(),
            remove: self.add.clone(),
            add_paths: self.remove_paths.clone(),
            remove_paths: self.add_paths.clone(),
            exact: self.exact,
        }
    }

    /// The lists after a resolved edit: the old order without the removed entries, then the added ones.
    pub fn applied(&self, lists: &KeywordLists) -> KeywordLists {
        let change = |old: &[String], remove: &[String], add: &[String]| -> Vec<String> {
            let remove: HashSet<&str> = remove.iter().map(String::as_str).collect();
            old.iter()
                .filter(|entry| !remove.contains(entry.as_str()))
                .chain(add)
                .cloned()
                .collect()
        };
        KeywordLists {
            words: change(&lists.words, &self.remove, &self.add),
            paths: change(&lists.paths, &self.remove_paths, &self.add_paths),
        }
    }

    pub fn is_nothing(&self) -> bool {
        self.add.is_empty() && self.remove.is_empty() && self.add_paths.is_empty() && self.remove_paths.is_empty()
    }

    /// True when `lists` shows this edit as done. Entries the edit does not name do not matter.
    pub fn holds(&self, lists: &KeywordLists) -> bool {
        // Sets: a resolved edit can name as many entries as the file holds.
        let words = keys(&lists.words);
        let has_word = |word: &String| words.contains(&ignore_case_key(word));
        let paths: HashSet<&str> = lists.paths.iter().map(String::as_str).collect();
        let has_path = |path: &String| paths.contains(path.as_str());
        self.add.iter().all(has_word)
            && !self.remove.iter().any(has_word)
            && self.add_paths.iter().all(has_path)
            && !self.remove_paths.iter().any(has_path)
    }
}

fn keys(words: &[String]) -> HashSet<String> {
    words.iter().map(|word| ignore_case_key(word)).collect()
}

/// The entries of `list` that are ordinally in `wanted`.
fn listed(list: &[String], wanted: &[String]) -> Vec<String> {
    let wanted: HashSet<&str> = wanted.iter().map(String::as_str).collect();
    list.iter()
        .filter(|entry| wanted.contains(entry.as_str()))
        .cloned()
        .collect()
}

/// The last level of a hierarchical keyword.
fn leaf(path: &str) -> &str {
    path.rsplit('|').next().unwrap_or(path).trim()
}
