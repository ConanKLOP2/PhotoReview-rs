//! Comparing names as cameras write them with names of the database.
//!
//! A lens name is cut into words (letters), numbers (digits with a decimal point) and generations (Roman numerals).
//! Case, spaces, punctuation and the order of the words do not count. The rules:
//! * `f`, `mm`, `mk`, `mark`, the Sigma line names `art`, `contemporary`, `sports` and `[A]`, `[C]`, `[S]` are left
//!   out, and so is the lens maker's first word; `1:2.8` counts as `2.8`; `MkII` counts as `II`.
//! * `4.0` is `4`. A number of three or more digits with a leading zero is a year code (`013`) and is left out.
//! * `+` and `*` are words: a converter and a star lens are other lenses.
//! * A name without a Roman numeral is of generation I, so `I/II` in the database covers both.

/// Words that make another lens when the camera writes them and the database entry does not.
const TELLING: [&str; 15] = [
    "+", "*", "dc", "dg", "di", "ez", "is", "macro", "ois", "os", "oss", "pz", "stm", "vc", "vr",
];

/// A lens name in comparable form. Every list is sorted and without repeats.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Signature {
    numbers: Vec<String>,
    words: Vec<String>,
    generations: Vec<u8>,
}

impl Signature {
    /// Of `name`, without the word `maker` (see [`first_word`]).
    pub(super) fn of(name: &str, maker: &str) -> Self {
        let mut lower = name.to_lowercase();
        for line in ["[a]", "[c]", "[s]"] {
            lower = lower.replace(line, " ");
        }
        let mut signature = Self::default();
        let mut chars = lower.chars().peekable();
        while let Some(c) = chars.next() {
            if c.is_ascii_digit() {
                let mut number = String::from(c);
                loop {
                    let Some(&next) = chars.peek() else { break };
                    let decimal = next == '.' && {
                        let mut ahead = chars.clone();
                        ahead.next();
                        ahead.peek().is_some_and(char::is_ascii_digit)
                    };
                    if !next.is_ascii_digit() && !decimal {
                        break;
                    }
                    number.push(next);
                    chars.next();
                }
                // The "1:" of "1:2.8".
                if number == "1" && chars.peek() == Some(&':') {
                    continue;
                }
                signature.add_number(number);
            } else if c.is_alphabetic() {
                let mut word = String::from(c);
                while let Some(next) = chars.next_if(|next| next.is_alphabetic()) {
                    word.push(next);
                }
                signature.add_word(word, maker);
            } else if c == '+' || c == '*' {
                signature.words.push(String::from(c));
            }
        }
        if signature.generations.is_empty() {
            signature.generations.push(1);
        }
        signature.numbers.sort();
        signature.numbers.dedup();
        signature.words.sort();
        signature.words.dedup();
        signature.generations.sort_unstable();
        signature.generations.dedup();
        signature
    }

    fn add_number(&mut self, mut number: String) {
        if number.contains('.') {
            let length = number.trim_end_matches('0').trim_end_matches('.').len();
            number.truncate(length);
        } else if number.len() >= 3 && number.starts_with('0') {
            return;
        }
        self.numbers.push(number);
    }

    fn add_word(&mut self, word: String, maker: &str) {
        let numeral = word.strip_prefix("mk").unwrap_or(&word);
        if let Some(generation) = generation(numeral) {
            self.generations.push(generation);
            return;
        }
        let left_out = matches!(
            word.as_str(),
            "f" | "mm" | "mk" | "mark" | "art" | "contemporary" | "sports"
        );
        if !left_out && word != maker {
            self.words.push(word);
        }
    }

    /// How many words the name `self`, as the camera writes it, shares with the database name `entry` when both can be
    /// the same lens: all numbers agree, a generation agrees, and the words of one are all in the other.
    pub(super) fn agreement(&self, entry: &Self) -> Option<usize> {
        if self.numbers.is_empty() || self.numbers != entry.numbers {
            return None;
        }
        if !self.generations.iter().any(|one| entry.generations.contains(one)) {
            return None;
        }
        let shared = self.words.iter().filter(|word| entry.words.contains(word)).count();
        let extra = || self.words.iter().filter(|word| !entry.words.contains(word));
        let entry_has_more = entry.words.iter().any(|word| !self.words.contains(word));
        if extra().next().is_some() && (entry_has_more || extra().any(|word| TELLING.contains(&word.as_str()))) {
            return None;
        }
        Some(shared)
    }
}

fn generation(word: &str) -> Option<u8> {
    Some(match word {
        "i" => 1,
        "ii" => 2,
        "iii" => 3,
        "iv" => 4,
        "vi" => 6,
        "vii" => 7,
        "viii" => 8,
        _ => return None,
    })
}

/// The first word of a maker name, lower case: "NIKON CORPORATION" and "Nikon" are both "nikon".
pub(super) fn first_word(maker: &str) -> String {
    maker
        .split(|c: char| !c.is_alphanumeric())
        .find(|word| !word.is_empty())
        .unwrap_or_default()
        .to_lowercase()
}

/// A camera model: letters, digits, `+` and `*`, lower case. `without` leaves out a leading maker word.
pub(super) fn model_key(model: &str, without: Option<&str>) -> String {
    let key: String = model
        .chars()
        .filter(|&c| c.is_alphanumeric() || c == '+' || c == '*')
        .flat_map(char::to_lowercase)
        .collect();
    match without.and_then(|maker| key.strip_prefix(maker)) {
        Some(rest) => rest.to_owned(),
        None => key,
    }
}
