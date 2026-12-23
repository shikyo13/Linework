//! Open files that other programs change. A tab without unsaved edits takes the new text over by
//! itself and keeps its caret and view. A tab with unsaved edits is left as it is, and Linework
//! says that the file changed.
use super::*;
use crate::reread::{Change, Reread};
use linework_storage::DiskState;

/// The tests wait a fifth as long.
const SPEED: u64 = if cfg!(test) { 5 } else { 1 };
/// How often the open files are looked at.
const EVERY: Duration = Duration::from_millis(750 / SPEED);
/// A changed file is read once it has looked the same for this long, so not while it is being written.
const SETTLED: Duration = Duration::from_millis(200 / SPEED);
/// A file that is empty or gone may be about to be written again, so it gets this long. A file
/// that never stops changing is read this long after its first change.
const PATIENCE: Duration = Duration::from_millis(3000 / SPEED);
/// The lines of a very large file are counted after it is read, which keeps the processors busy.
/// It is read again only after this many times as long.
const REST: u32 = 10;
/// Undo can take a reload back until the reloads of a tab have come to this many bytes. A file that
/// another program writes all day would fill the memory otherwise.
const UNDO_KEPT: u64 = 64 * 1024 * 1024;
/// More differences than this are taken over as one change from the first to the last.
const SINGLE_CHANGES: usize = 2_000;

/// When the open files were last looked at.
#[derive(Default)]
pub(super) struct Checks {
    last: Option<Instant>,
    running: bool,
    /// A file changed and is not read yet.
    waiting: bool,
}
/// What is known of a buffer's file on disk.
#[derive(Default)]
pub(super) struct OnDisk {
    change: Option<Seen>,
    reading: bool,
    /// When the file was last read again, and how long counting its lines took.
    counted: Option<(Instant, Duration)>,
    /// How many bytes the reloads take up in the undo history.
    undo: u64,
}
/// A file that is not what the buffer was read from or saved as.
struct Seen {
    state: DiskState,
    /// Since when it looks like this, and since when it differs at all.
    since: Instant,
    first: Instant,
    told: bool,
}
impl Seen {
    fn ready(&self) -> bool {
        let wait = if self.state.has_text() { SETTLED } else { PATIENCE };
        self.since.elapsed() >= wait || (self.state.has_text() && self.first.elapsed() >= PATIENCE)
    }
}
impl OnDisk {
    fn see(&mut self, state: DiskState) -> &mut Seen {
        let now = Instant::now();
        let seen = self.change.get_or_insert_with(|| Seen { state: state.clone(), since: now, first: now, told: false });
        if seen.state != state {
            seen.state = state;
            seen.since = now;
        }
        seen
    }
    /// Whether the lines of the text read last are still being counted, or were until just now.
    fn resting(&mut self, doc: &Document) -> bool {
        let Some((read, took)) = &mut self.counted else { return false };
        if !doc.indexing_complete() && doc.index_error().is_none() {
            *took = read.elapsed();
            return true;
        }
        read.elapsed() < *took * REST
    }
}
impl Buffer {
    /// For the status bar, while the buffer and its file stay different.
    pub(super) fn disk_status(&self) -> Option<&'static str> {
        let seen = self.on_disk.change.as_ref().filter(|seen| seen.told)?;
        Some(match (seen.state.exists(), self.dirty) {
            (false, _) => "No longer on disk · text kept",
            (true, true) => "Changed on disk · unsaved edits kept",
            (true, false) => "Changed on disk · cannot be read",
        })
    }
    fn watched(&self) -> bool {
        self.path.is_some() && !self.saving && !self.follow && !self.editing() && !self.on_disk.reading
    }
    /// Text was typed that a very large file does not hold yet, so the buffer does not count as edited.
    fn editing(&self) -> bool {
        self.preparing.is_some() || global_edit::pending(self.id)
    }
}
impl App {
    /// Called at every tick of the window's timer.
    pub(super) fn disk_tick(&mut self) {
        let wait = if self.disk_checks.waiting { SETTLED } else { EVERY };
        let minimized = unsafe { IsIconic(hwnd(self.h)) } != 0;
        if !minimized && !self.playing && self.disk_checks.last.is_none_or(|at| at.elapsed() >= wait) {
            self.check_disk();
        }
    }
    /// Look at the files of all tabs, away from the window's thread: a network drive can take long.
    pub(super) fn check_disk(&mut self) {
        if self.disk_checks.running {
            return;
        }
        self.disk_checks.last = Some(Instant::now());
        let files: Vec<_> = self
            .buffers
            .iter()
            .filter(|b| b.watched())
            .filter_map(|b| Some((b.id, b.path.clone()?)))
            .collect();
        if files.is_empty() {
            return;
        }
        self.disk_checks.running = true;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let look = |(id, path): (u64, PathBuf)| Some((id, DiskState::of(&path).ok()?));
            let _ = tx.send(Worker::OnDisk(files.into_iter().filter_map(look).collect()));
        });
    }
    pub(super) fn disk_seen(&mut self, files: Vec<(u64, DiskState)>) {
        self.disk_checks.running = false;
        self.disk_checks.waiting = false;
        // What was typed in the meantime makes a tab unsaved.
        self.drain_edits();
        let (mut kept, mut gone, mut read) = (vec![], vec![], vec![]);
        for (id, state) in files {
            let Some(i) = self.idx(id) else { continue };
            let b = &mut self.buffers[i];
            if !b.watched() {
                continue;
            }
            if b.doc.is_current(&state) {
                b.on_disk.change = None;
                continue;
            }
            let resting = b.on_disk.resting(&b.doc);
            let seen = b.on_disk.see(state);
            if !seen.ready() {
                self.disk_checks.waiting = true;
            } else if b.dirty || !seen.state.exists() {
                if !std::mem::replace(&mut seen.told, true) {
                    if seen.state.exists() { &mut kept } else { &mut gone }.push(b.name.clone());
                }
            } else if !resting {
                read.push(i);
            }
        }
        if !gone.is_empty() {
            self.notice(format!("No longer on disk: {} · text kept", gone.join(", ")));
        }
        if !kept.is_empty() {
            self.notice(format!("Changed on disk: {} · unsaved edits kept", kept.join(", ")));
        }
        for i in read {
            self.read_again(i, false);
        }
    }
    /// File, Reload from disk.
    pub(super) fn reload_disk(&mut self, i: usize) {
        self.read_again(i, true);
    }
    fn read_again(&mut self, i: usize, asked: bool) {
        if let Err(e) = self.sync_buffer(i) {
            self.notice(e);
            return;
        }
        let b = &mut self.buffers[i];
        let Some(path) = b.path.clone() else { return };
        b.on_disk.reading = true;
        let (id, rev, old, tx) = (b.id, b.rev, b.doc.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let new = Reread::read(old, &path, LARGE).map_err(|e| e.to_string());
            let _ = tx.send(Worker::Reread(id, rev, asked, new));
        });
    }
    pub(super) fn was_reread(&mut self, id: u64, rev: u64, asked: bool, new: Result<Reread, String>) {
        self.drain_edits();
        let Some(i) = self.idx(id) else { return };
        let b = &mut self.buffers[i];
        b.on_disk.reading = false;
        if b.rev != rev || b.saving || b.follow || (!asked && (b.dirty || self.playing)) {
            return;
        }
        if b.editing() {
            if asked {
                self.notice("An edit is still being made. Reload again once it is done.");
            }
            return;
        }
        let shown = self.assigned.contains(&Some(id));
        let name = b.name.clone();
        match new.and_then(|new| {
            let same = new.same_text();
            self.take_over(i, new).map_err(|e| e.to_string()).map(|_| same)
        }) {
            Ok(same) => {
                if asked || (shown && !same) {
                    self.notice(format!("Reloaded from disk: {name}"));
                }
            }
            Err(e) => {
                // It is tried again with the next check, but said once.
                let told = self.buffers[i].on_disk.change.as_mut().is_some_and(|seen| std::mem::replace(&mut seen.told, true));
                if asked || !told {
                    self.notice(e);
                }
            }
        }
    }
    /// Make a buffer what its file is now.
    pub(super) fn take_over(&mut self, i: usize, new: Reread) -> io::Result<()> {
        let id = self.buffers[i].id;
        if self.buffers[i].path.as_ref() != Some(&new.path) {
            return Err(io::Error::other("The tab has another file now. Reload it again."));
        }
        let sample = new.new.read(0, new.new.len().min(8192) as usize)?;
        let language = if self.buffers[i].manual {
            self.buffers[i].lang.clone()
        } else {
            language_for(&self.prefs, self.buffers[i].path.as_deref(), &String::from_utf8_lossy(&sample))
        };
        let large = new.new.len() > LARGE;
        let old_native = self.buffers[i].native;
        let rev = self.buffers[i].rev + 1;
        let panes = [0, 1].map(|p| {
            (self.assigned[p] == Some(id)).then(|| {
                let editor = &self.editors[p];
                let view = TabView::capture(editor, p, rev);
                let top = events::point(p, editor.send(POSITIONFROMLINE, view.top_line, 0).max(0) as u64);
                (view, top, editor.selections())
            })
        });
        let undo = self.buffers[i].on_disk.undo + new.size();
        let edited = self.edit_in_place(old_native, &new, undo <= UNDO_KEPT);
        let native = if edited {
            old_native
        } else if large {
            0
        } else {
            self.load_text(old_native, &new.new)?
        };
        self.forget_view(id);
        if edited {
            for c in new.changes.iter().flatten().rev() {
                self.document_preview.track_change(id, c.at, c.del, c.text.len() as u64, crate::preview::Arrival::Nothing);
            }
        }
        let b = &mut self.buffers[i];
        b.recovery_cancel.store(true, Ordering::Relaxed);
        b.recovery_cancel = Arc::default();
        b.rev = rev;
        b.synced = rev;
        b.save_epoch = Some(rev);
        b.dirty = false;
        b.forced_dirty = false;
        b.lang = language;
        b.last = new.position(b.last);
        if edited {
            b.marks = b.marks.iter().map(|m| new.position(*m)).collect();
        } else {
            b.marks.retain(|m| *m <= new.new.len());
        }
        for view in b.tab_views.iter_mut().flatten() {
            view.carry(rev, &new);
        }
        b.on_disk = OnDisk {
            counted: large.then(|| (Instant::now(), Duration::ZERO)),
            undo: if edited && undo <= UNDO_KEPT { undo } else { 0 },
            ..Default::default()
        };
        b.doc = new.new.clone();
        b.native = native;
        b.large = large;
        for (p, pane) in panes.into_iter().enumerate() {
            let Some((mut view, top, selections)) = pane else { continue };
            let places = selections.first().map(|&(a, b)| [a, b].map(|at| events::point(p, at as u64)));
            view.carry(rev, &new);
            self.editors[p].document_changed_outside_view(0);
            if edited {
                self.show_edited(p, i, &selections, &new);
            } else if let Some(places) = places.filter(|_| large && view.binding.large) {
                self.show_page(p, i, &mut view, new.position(top), places.map(|at| new.position(at)));
            } else {
                self.bind(p, i, view.caret);
            }
            view.restore(&self.editors[p], p);
        }
        if old_native != 0 && old_native != native {
            msg(self.bridge.hwnd(), RELEASEDOCUMENT, 0, old_native);
        }
        self.track_edit();
        if edited {
            self.refresh();
        } else {
            self.layout();
        }
        Ok(())
    }
    /// Change only what differs, as one step that Undo can take back if `undo` is set. False if that
    /// is not possible; the text is then loaded whole.
    fn edit_in_place(&self, native: isize, new: &Reread, undo: bool) -> bool {
        let Some(changes) = new.changes.as_ref().filter(|_| native != 0) else { return false };
        let joined = if changes.len() > SINGLE_CHANGES { new.in_one().ok() } else { None };
        let changes = joined.as_ref().map_or(&changes[..], std::slice::from_ref);
        quiet(|| {
            let text = &self.bridge;
            msg(text.hwnd(), SETDOCPOINTER, 0, native);
            if text.len() as u64 != new.old.len() {
                return false;
            }
            text.send(SETREADONLY, 0, 0);
            text.send(sn::SCI_BEGINUNDOACTION, 0, 0);
            for Change { at, del, text: with, .. } in changes.iter().rev() {
                text.replace_bytes(*at as usize, (at + del) as usize, with);
            }
            text.send(sn::SCI_ENDUNDOACTION, 0, 0);
            if !undo {
                text.send(EMPTYUNDOBUFFER, 0, 0);
            }
            text.send(SETSAVEPOINT, 0, 0);
            text.len() as u64 == new.new.len()
        })
    }
    /// Load the whole text into the editor's document `native`, or into a new one. Undo starts anew.
    fn load_text(&self, native: isize, doc: &Document) -> io::Result<isize> {
        let bytes = doc.read(0, doc.len() as usize)?;
        let handle = if native != 0 { native } else { msg(self.bridge.hwnd(), CREATEDOCUMENT, 0, 0) };
        if handle == 0 {
            return Err(io::Error::other("Could not create the reloaded document"));
        }
        quiet(|| {
            msg(self.bridge.hwnd(), SETDOCPOINTER, 0, handle);
            self.bridge.send(SETREADONLY, 0, 0);
            self.bridge.set_bytes(&bytes);
            self.bridge.send(EMPTYUNDOBUFFER, 0, 0);
            self.bridge.send(SETSAVEPOINT, 0, 0);
        });
        Ok(handle)
    }
    /// Show the part of a very large document that starts at `top`, with the selection if the same part
    /// of the document can hold both.
    fn show_page(&mut self, p: usize, i: usize, view: &mut TabView, top: u64, [anchor, caret]: [u64; 2]) {
        for at in [top, view.binding.base + PAGE as u64 / 3] {
            self.bind(p, i, at.min(self.buffers[i].doc.len()));
            let e = &self.editors[p];
            let page = events::point(p, 0)..=events::point(p, e.len() as u64);
            if [top, anchor, caret].iter().all(|at| page.contains(at)) {
                let [top, anchor, caret] = [top, anchor, caret].map(|at| events::offset(p, at) as usize);
                quiet(|| e.set_selection(anchor, caret));
                view.binding = events::binding(p);
                view.top_line = e.send(LINEFROMPOSITION, top, 0).max(0) as usize;
                return;
            }
        }
        self.bind(p, i, view.caret);
    }
    /// Bring a pane in line with a document that was changed in place beneath it.
    fn show_edited(&self, p: usize, i: usize, selections: &[(usize, usize)], new: &Reread) {
        let b = &self.buffers[i];
        let e = &self.editors[p];
        quiet(|| {
            e.send(sn::SCI_AUTOCCANCEL, 0, 0);
            if e.language() != b.lang {
                e.set_language(&b.lang);
                self.indentation(p, &b.lang);
            }
            e.send(SETEOLMODE, eol_mode(&b.doc), 0);
            e.refresh_margins();
            // The editor moves its selections with the text. It cannot know where in a replaced part they belong.
            if let [(anchor, caret)] = selections {
                let place = |at: usize| new.position(at as u64) as isize;
                e.send(sn::SCI_SETSELECTIONNANCHOR, 0, place(*anchor));
                e.send(sn::SCI_SETSELECTIONNCARET, 0, place(*caret));
            }
        });
        self.sync_marks(p);
        self.paint_bookmarks(i, p);
    }
}
