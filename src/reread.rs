//! Reading a changed file again as edits to the text already shown, so that the caret, the view,
//! bookmarks, folds and Undo stay with the text they belong to.
use crate::compare;
use linework_storage::Document;
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

/// One place where the new text differs from the old one.
#[derive(Debug, PartialEq)]
pub struct Change {
    /// Where it starts in the old text, and how many bytes go.
    pub at: u64,
    pub del: u64,
    /// Where it starts in the new text, and what comes.
    pub new_at: u64,
    pub text: Vec<u8>,
}
/// A document and what its file holds now.
pub struct Reread {
    /// The file as the tab names it. The document has the name behind links and network drives.
    pub path: PathBuf,
    pub old: Document,
    pub new: Document,
    /// In order. Only for texts of up to `limit` bytes in the same encoding; others are replaced whole.
    pub changes: Option<Vec<Change>>,
}
impl Reread {
    pub fn read(old: Document, path: &Path, limit: u64) -> io::Result<Self> {
        let new = old.reread(path)?;
        let changes = (old.len().max(new.len()) <= limit && old.encoding_name() == new.encoding_name())
            .then(|| changes(&old, &new).ok())
            .flatten();
        Ok(Self { path: path.into(), old, new, changes })
    }
    /// Nothing but the file's time or name on disk is new.
    pub fn same_text(&self) -> bool {
        self.changes.as_ref().is_some_and(Vec::is_empty)
    }
    /// How many bytes the changes take out and put in.
    pub fn size(&self) -> u64 {
        self.changes.iter().flatten().map(|c| c.del + c.text.len() as u64).sum()
    }
    /// All changes as one, from the first to the last.
    pub fn in_one(&self) -> io::Result<Change> {
        let (first, last) = match self.changes.as_deref() {
            Some([first, .., last]) => (first, last),
            _ => return Err(io::Error::other("There is nothing to join")),
        };
        let (end, new_end) = (last.at + last.del, last.new_at + last.text.len() as u64);
        Ok(Change {
            at: first.at,
            del: end - first.at,
            new_at: first.new_at,
            text: self.new.read(first.new_at, (new_end - first.new_at) as usize)?,
        })
    }
    /// Where a place in the old text is now. It stays with the text around it. In a replaced part
    /// it keeps its line of the part and its column, as far as the new part has them.
    pub fn position(&self, pos: u64) -> u64 {
        let Some(changes) = &self.changes else {
            return self.new.char_boundary(pos);
        };
        let Some(c) = changes.partition_point(|c| c.at <= pos).checked_sub(1).map(|n| &changes[n]) else {
            return pos;
        };
        let (end, new_end) = (c.at + c.del, c.new_at + c.text.len() as u64);
        // What was at the end of the text stays there when more is added after it.
        if pos == c.at && (c.del > 0 || pos == self.old.len()) {
            return c.new_at;
        }
        let line = self.old.line_of(pos);
        // The start of a line belongs to that line, not to what is put in before it.
        if pos > end || (pos == end && pos == self.old.line_start(line)) {
            return new_end + (pos - end);
        }
        let new_line = self.new.line_of(c.new_at) + line - self.old.line_of(c.at);
        let at = self.new.line_start(new_line) + pos - self.old.line_start(line);
        let line_end = end_of_line(&self.new, new_line);
        self.new.char_boundary(at.min(line_end).clamp(c.new_at, new_end))
    }
    /// Where a line of the old text is now. The first line stays the first.
    pub fn line(&self, line: u64) -> u64 {
        if line == 0 || self.changes.is_none() {
            return line;
        }
        self.new.line_of(self.position(self.old.line_start(line)))
    }
}
/// Before the line's own ending.
fn end_of_line(doc: &Document, line: u64) -> u64 {
    if line + 1 >= doc.line_count() {
        return doc.len();
    }
    let next = doc.line_start(line + 1);
    let from = next.saturating_sub(2).max(doc.line_start(line));
    match doc.read(from, (next - from) as usize) {
        Ok(bytes) if bytes.ends_with(b"\r\n") => next - 2,
        _ => next.saturating_sub(1),
    }
}
fn changes(old: &Document, new: &Document) -> io::Result<Vec<Change>> {
    let mut found = compare::run([old.clone(), new.clone()], Default::default(), &AtomicBool::new(false))?;
    (0..found.count)
        .map(|n| {
            let [a, b] = found.hunk(n)?.sides;
            let (a, b) = (compare::byte_range(old, &a), compare::byte_range(new, &b));
            let before = old.read(a.start, (a.end - a.start) as usize)?;
            let after = new.read(b.start, (b.end - b.start) as usize)?;
            let (head, tail) = same_ends(&before, &after);
            Ok(Change {
                at: a.start + head as u64,
                del: (before.len() - head - tail) as u64,
                new_at: b.start + head as u64,
                text: after[head..after.len() - tail].to_vec(),
            })
        })
        .collect()
}
/// How many bytes two texts have in common at the start, and after that at the end, in whole characters.
pub fn same_ends(old: &[u8], new: &[u8]) -> (usize, usize) {
    let inside_character = |at: usize| new.get(at).is_some_and(|x| x & 0xc0 == 0x80);
    let mut head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    while head > 0 && inside_character(head) {
        head -= 1;
    }
    let mut tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while tail > 0 && inside_character(new.len() - tail) {
        tail -= 1;
    }
    (head, tail)
}
#[cfg(test)]
mod tests {
    use super::*;

    fn reread(old: &str, new: &str) -> Reread {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, old).unwrap();
        let doc = Document::open(&path).unwrap();
        std::fs::write(&path, new).unwrap();
        let r = Reread::read(doc, &path, 1 << 20).unwrap();
        // The changes turn the one text into the other.
        let mut text = old.as_bytes().to_vec();
        for c in r.changes.as_ref().unwrap().iter().rev() {
            text.splice(c.at as usize..(c.at + c.del) as usize, c.text.iter().copied());
        }
        assert_eq!(String::from_utf8(text).unwrap(), new);
        r
    }
    /// What follows the old place `mark` in the new text.
    fn after(r: &Reread, old: &str, new: &str, mark: &str) -> String {
        new[r.position(old.find(mark).unwrap() as u64) as usize..].chars().take(mark.len()).collect()
    }
    #[test]
    fn places_stay_with_their_text() {
        let old = "one\ntwo\nthree\nfour\nfive\n";
        let new = "zero\none\ntwo and a half\nfour\nfive\nsix\n";
        let r = reread(old, new);
        for word in ["one", "four", "five", "our", "ve"] {
            assert_eq!(after(&r, old, new, word), word);
        }
        assert_eq!((r.line(0), r.line(3), r.line(4)), (0, 3, 4));
        // The end of the text does not follow what is added after it.
        assert_eq!(r.position(old.len() as u64), (new.len() - 4) as u64);
    }
    #[test]
    fn inside_a_replaced_part_line_and_column_are_kept() {
        let old = "a\nabcdef\nuvwxyz\nb\n";
        let new = "a\n123456\n789\nb\n";
        let r = reread(old, new);
        assert_eq!(r.position(old.find("def").unwrap() as u64), new.find("456").unwrap() as u64);
        // The new line is shorter: its end.
        assert_eq!(r.position(old.find("yz").unwrap() as u64), new.find("\nb").unwrap() as u64);
        // Text put in at the place itself comes after it, whole lines before it.
        let (old, new) = ("one two\nthree\n", "one and two\nnew\nthree\n");
        let r = reread(old, new);
        assert_eq!((r.position(4), r.position(8)), (4, 16));
        // Not inside a character.
        let (old, new) = ("abcd\n", "éüöä\n");
        let r = reread(old, new);
        for at in 0..=5 {
            assert!(new.is_char_boundary(r.position(at) as usize), "{at}");
        }
    }
    #[test]
    fn files_that_grow_shrink_empty_and_do_not_change() {
        for (old, new) in [
            ("", "a\n"), ("a", "a\nb"), ("a\r\nb\r\n", "a\nb\n"), ("a\nb\n", ""), ("a\n\n\nb", "a\nb\n\n"),
            ("same\n", "same\n"), ("ä\n", "ö\n"), ("x\ny\nx\ny\n", "y\nx\ny\nx\n"),
        ] {
            let r = reread(old, new);
            assert_eq!(r.same_text(), old == new);
            for at in 0..=old.len() as u64 {
                assert!(new.is_char_boundary(r.position(at) as usize), "{old:?} {new:?} {at}");
            }
        }
    }
}
