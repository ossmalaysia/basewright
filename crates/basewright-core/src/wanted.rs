//! Text to look for in the database, in any case: the search, the audit log
//! and the version list.
//!
//! - SQLite's `LOWER` changes A to Z only. Every other letter of the text that
//!   has a capital gets a `REPLACE`, in the column as in the text. Without it
//!   "Đại Phát" is not found, not even by its own name.
//! - `INSTR` and not `LIKE`: Cloudflare refuses a `LIKE` pattern of more than
//!   50 bytes, so a long name found nothing there.
use crate::Connection;

/// Different letters that get a `REPLACE`. Cloudflare allows an expression to
/// be 100 levels deep. Letters after these are only found as they are written.
const LETTERS: usize = 40;

pub(crate) struct Wanted {
    /// Each capital with its small letter.
    letters: Vec<(char, char)>,
    /// What to bind for the text.
    pub(crate) term: String,
}

fn single(mut chars: impl Iterator<Item = char>) -> Option<char> {
    let first = chars.next()?;
    chars.next().is_none().then_some(first)
}

/// A letter's capital and small form, when each stands for the other.
fn pair(letter: char) -> Option<(char, char)> {
    let small = single(letter.to_lowercase())?;
    let capital = single(small.to_uppercase())?;
    let plain = capital.is_ascii() || capital == small;
    (!plain && single(capital.to_lowercase()) == Some(small)).then_some((capital, small))
}

impl Wanted {
    pub(crate) fn new(text: &str) -> Self {
        let mut letters: Vec<(char, char)> = vec![];
        for found in text.chars().filter(|c| !c.is_ascii()).filter_map(pair) {
            if letters.len() < LETTERS && !letters.contains(&found) {
                letters.push(found);
            }
        }
        let small = |c: char| letters.iter().find(|(capital, _)| *capital == c).map_or(c.to_ascii_lowercase(), |(_, small)| *small);
        let term = text.chars().map(small).collect();
        Self { letters, term }
    }

    /// SQL that is true when `expr` holds the text. `term` is bound to `?mark`.
    pub(crate) fn sql(&self, db: &Connection, expr: &str, mark: usize) -> String {
        let mut value = format!("LOWER(CAST({expr} AS TEXT))");
        for (capital, small) in &self.letters {
            value = format!("REPLACE({value}, '{capital}', '{small}')");
        }
        let find = if db.is_postgres() { "STRPOS" } else { "INSTR" };
        format!("{find}({value}, ?{mark}) > 0")
    }
}
