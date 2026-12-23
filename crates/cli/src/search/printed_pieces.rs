//! What a folder search does with each piece of a large text file: it goes
//! through the same searcher and printer as a file searched whole, up to the
//! file's first zero byte, which ends the search of a file found in a folder.
use crate::{chunks::count_byte, printer::FileOut};
use linework_search::{
    account::{self, Step},
    pieces::{Lines, Next, Search},
    plan::Plan,
};

pub struct PrintedPieces<'s, 'a> {
    pub plan: &'s Plan,
    /// Whether a zero byte ends the search of its file.
    pub zero_ends: bool,
    /// What is left to search once a file has given all that is asked of it.
    pub when_satisfied: Next,
    /// The output each file's pieces are to be added to.
    pub files: &'s [FileOut<'a>],
}

/// What lies before a place in the file, or in a piece.
#[derive(Clone, Copy, Default)]
pub struct Held {
    lines: u64,
    /// Where the first zero byte is.
    pub zero: Option<u64>,
}

impl<'a> Search for PrintedPieces<'_, 'a> {
    type Held = Held;
    type Found = FileOut<'a>;

    fn held(&self, lines: &Lines) -> Option<Held> {
        let checking = account::begin();
        let zero = if self.zero_ends { memchr::memchr(0, lines.own()) } else { None };
        account::end(Step::Binary, checking);
        let counting = account::begin();
        let held = Held { lines: count_byte(lines.own(), b'\n'), zero: zero.map(|at| lines.start() + at as u64) };
        account::end(Step::Match, counting);
        Some(held)
    }

    fn joined(&self, before: Held, held: Held) -> Held {
        Held { lines: before.lines + held.lines, zero: before.zero.or(held.zero) }
    }

    fn found(&self, file: usize, lines: &Lines, before: Held, held: Held) -> (Option<FileOut<'a>>, Next) {
        if before.zero.is_some() {
            return (None, Next::RestOfFile);
        }
        // The line with the zero byte is not searched.
        let to = held.zero.map_or(lines.text.len(), |at| {
            let own = &lines.own()[..(at - lines.start()) as usize];
            lines.from + memchr::memrchr(b'\n', own).map_or(0, |end| end + 1)
        });
        let mut found = self.files[file].piece();
        let mut searcher = self.plan.searcher(None).starting_at(lines.start(), before.lines);
        searcher.piece(lines.text, lines.base, lines.from, to, true, &mut found);
        let next = if found.satisfied() { self.when_satisfied } else { Next::RestOfFile };
        (Some(found), next)
    }
}
