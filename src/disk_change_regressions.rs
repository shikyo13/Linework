//! Files that another program changes while they are open, in a real window.
use super::*;

/// Let the window's timer run until `done`.
fn until(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(app) {
        assert!(Instant::now() < deadline, "waiting until {what}, status {:?}", app.status);
        app.event(Event::Timer);
        while let Ok(w) = app.rx.try_recv() {
            app.worker(w);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
/// Let several checks pass, in which nothing may happen.
fn settle(app: &mut App) {
    let start = Instant::now();
    until(app, "time has passed", |_| start.elapsed() > Duration::from_millis(500));
}
fn shows(id: u64, text: &str) -> impl Fn(&App) -> bool {
    move |app| app.buffer_text(app.idx(id).unwrap()) == text
}
fn numbered(lines: Range<usize>) -> String {
    lines.map(|n| format!("line {n}\n")).collect()
}
fn top(app: &App, pane: usize) -> String {
    let e = &app.editors[pane];
    let first = e.send(GETFIRSTVISIBLELINE, 0, 0) as usize;
    let line = e.send(DOCLINEFROMVISIBLE, first, 0) as usize;
    let at = |line| e.send(POSITIONFROMLINE, line, 0) as usize;
    e.text_range(at(line), at(line + 1)).trim_end().to_owned()
}
fn put(app: &App, pane: usize, text: &str, marked: &str) {
    let at = text.find(marked).unwrap();
    app.editors[pane].set_selection(at, at + marked.len());
}
fn selected(app: &App, pane: usize) -> String {
    let (a, b) = app.editors[pane].selection();
    app.editors[pane].text_range(a, b)
}

pub(super) fn changed_files(app: &mut App, dir: &Path) {
    for check in [
        clean_tab_keeps_its_place,
        unsaved_edits_stay,
        replaced_deleted_and_growing,
        both_panes_and_hidden_tabs,
        encodings_and_very_large_files,
    ] {
        check(app, dir);
    }
}
fn clean_tab_keeps_its_place(app: &mut App, dir: &Path) {
    let path = dir.join("watched.txt");
    let old = numbered(0..900);
    let i = fixture(app, &path, &old);
    let id = app.buffers[i].id;
    put(app, app.active, &old, "line 500\n");
    app.buffers[i].marks.insert(old.find("line 700").unwrap() as u64);
    app.edit().send(SETFIRSTVISIBLELINE, 490, 0);
    let above = top(app, app.active);
    // Lines come before, after and inside the part shown; one far away goes.
    let new = old
        .replacen("line 3\n", "line 3\nnew a\nnew b\n", 1)
        .replacen("line 495\n", "", 1)
        .replacen("line 800\n", "line eight hundred\n", 1);
    fs::write(&path, &new).unwrap();
    until(app, "the new text is shown", shows(id, &new));
    assert_eq!(selected(app, app.active), "line 500\n");
    assert_eq!(top(app, app.active), above);
    let mark = *app.buffers[i].marks.first().unwrap() as usize;
    assert!(new[mark..].starts_with("line 700\n"));
    let b = &app.buffers[i];
    assert!(!b.dirty && !b.doc.dirty() && b.disk_status().is_none());
    assert_eq!(b.doc.read(0, b.doc.len() as usize).unwrap(), new.as_bytes());
    // Undo brings the old text back as an unsaved edit, which then stays.
    app.apply_history(i, app.active, false);
    app.drain_edits();
    assert!(app.buffers[i].dirty);
    settle(app);
    assert!(shows(id, &old)(app));
    app.apply_history(i, app.active, true);
    app.drain_edits();
    assert!(!app.buffers[i].dirty);
    // Enter puts in the line ending that the file has now.
    fs::write(&path, new.replace('\n', "\r\n")).unwrap();
    until(app, "the line endings are changed", shows(id, &new.replace('\n', "\r\n")));
    assert_eq!(app.edit().send(sn::SCI_GETEOLMODE, 0, 0), 0);
    fs::write(&path, &new).unwrap();
    until(app, "they are changed back", shows(id, &new));
    assert_eq!(app.edit().send(sn::SCI_GETEOLMODE, 0, 0), 2);
    // The line with the caret changed itself: same line, same column.
    put(app, app.active, &new, "500");
    let changed = new.replacen("line 500\n", "LINE 500 is longer now\n", 1);
    fs::write(&path, &changed).unwrap();
    until(app, "the changed line is shown", shows(id, &changed));
    assert_eq!(selected(app, app.active), "500");
    app.remove(i);
}
fn unsaved_edits_stay(app: &mut App, dir: &Path) {
    let path = dir.join("edited.txt");
    let i = fixture(app, &path, "mine\n");
    let id = app.buffers[i].id;
    append(app, i, "typed");
    assert!(app.buffers[i].dirty);
    fs::write(&path, "theirs\n").unwrap();
    until(app, "it is said", |app| app.buffers[app.idx(id).unwrap()].disk_status().is_some());
    assert_eq!(app.buffers[i].disk_status(), Some("Changed on disk · unsaved edits kept"));
    assert!(app.status.contains("edited.txt"), "{}", app.status);
    settle(app);
    assert!(shows(id, "mine\ntyped")(app));
    assert_eq!(fs::read_to_string(&path).unwrap(), "theirs\n");
    // Without the edits the tab takes the file's text over.
    app.apply_history(i, app.active, false);
    app.drain_edits();
    until(app, "the file's text is shown", shows(id, "theirs\n"));
    assert_eq!(app.buffers[i].disk_status(), None);
    // An edit made between the check and the reading stays as well.
    fs::write(&path, "theirs again\n").unwrap();
    app.disk_seen(vec![(id, DiskState::of(&path).unwrap())]);
    std::thread::sleep(Duration::from_millis(50));
    app.disk_seen(vec![(id, DiskState::of(&path).unwrap())]);
    append(app, i, "quick");
    wait_worker(app, |w| matches!(w, Worker::Reread(..)));
    settle(app);
    assert!(shows(id, "theirs\nquick")(app));
    assert!(app.buffers[i].dirty && app.buffers[i].disk_status().is_some());
    // Reload from disk discards them, and Undo brings them back.
    app.reload_disk(i);
    until(app, "the file is reloaded", shows(id, "theirs again\n"));
    assert!(!app.buffers[i].dirty);
    app.apply_history(i, app.active, false);
    app.drain_edits();
    assert!(shows(id, "theirs\nquick")(app));
    app.remove(i);
}
fn replaced_deleted_and_growing(app: &mut App, dir: &Path) {
    let path = dir.join("replaced.txt");
    let i = fixture(app, &path, "first\n");
    let id = app.buffers[i].id;
    // Many programs write a new file and put it in the old one's place.
    let other = dir.join("replaced.tmp");
    fs::write(&other, "second\n").unwrap();
    fs::rename(&other, &path).unwrap();
    until(app, "the replacement is shown", shows(id, "second\n"));
    let rev = app.buffers[i].rev;
    fs::write(&other, "second\n").unwrap();
    fs::rename(&other, &path).unwrap();
    until(app, "the same text is taken over", |app| app.buffers[i].rev > rev);
    assert!(app.buffers[i].doc.is_current(&DiskState::of(&path).unwrap()));
    // A deleted file leaves its text; one that comes back is read.
    fs::remove_file(&path).unwrap();
    until(app, "it is said", |app| app.buffers[i].disk_status() == Some("No longer on disk · text kept"));
    assert!(shows(id, "second\n")(app));
    fs::write(&path, "third\n").unwrap();
    until(app, "the file that came back is shown", shows(id, "third\n"));
    assert_eq!(app.buffers[i].disk_status(), None);
    // A file that is being written all the time is still shown.
    let writing = Arc::new(AtomicBool::new(true));
    let (going, target) = (writing.clone(), path.clone());
    let writer = std::thread::spawn(move || {
        let mut f = OpenOptions::new().append(true).open(target).unwrap();
        while going.load(Ordering::Relaxed) {
            std::io::Write::write_all(&mut f, b"more\n").unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    until(app, "the growing file is shown", |app| app.buffer_text(i).len() > 60);
    writing.store(false, Ordering::Relaxed);
    writer.join().unwrap();
    let all = fs::read_to_string(&path).unwrap();
    until(app, "the finished file is shown", shows(id, &all));
    // The name of a file in a linked folder is not the one that Windows finds behind it.
    let link = dir.join("linked");
    let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(dir).output().unwrap();
    assert!(made.status.success());
    let linked = fixture(app, &link.join("behind.txt"), "one\n");
    fs::write(dir.join("behind.txt"), "two\n").unwrap();
    until(app, "the linked file is shown", |app| app.buffer_text(linked) == "two\n");
    app.remove(linked);
    fs::remove_dir(&link).unwrap();
    // Saving is no change from outside.
    append(app, i, "saved");
    app.command("save");
    wait_worker(app, |w| matches!(w, Worker::Saved(..)));
    let rev = app.buffers[i].rev;
    settle(app);
    assert_eq!((app.buffers[i].rev, app.buffers[i].disk_status()), (rev, None));
    app.remove(i);
}
fn both_panes_and_hidden_tabs(app: &mut App, dir: &Path) {
    let (path, other) = (dir.join("both.txt"), dir.join("front.txt"));
    let old = numbered(0..600);
    let i = fixture(app, &path, &old);
    let id = app.buffers[i].id;
    app.command("split");
    assert_eq!(app.assigned, [Some(id); 2]);
    put(app, 0, &old, "line 200\n");
    put(app, 1, &old, "line 400\n");
    app.editors[0].send(SETFIRSTVISIBLELINE, 190, 0);
    app.editors[1].send(SETFIRSTVISIBLELINE, 390, 0);
    let above = [0, 1].map(|p| top(app, p));
    let new = format!("a\nb\nc\n{old}").replacen("line 300\n", "", 1);
    fs::write(&path, &new).unwrap();
    until(app, "both panes show the new text", shows(id, &new));
    assert_eq!([0, 1].map(|p| selected(app, p)), ["line 200\n", "line 400\n"]);
    assert_eq!([0, 1].map(|p| top(app, p)), above);
    app.command("split");
    // Behind another tab.
    put(app, app.active, &new, "line 250\n");
    app.edit().send(SETFIRSTVISIBLELINE, 243, 0);
    let above = top(app, app.active);
    let front = fixture(app, &other, "front\n");
    let newer = format!("more\n{new}");
    fs::write(&path, &newer).unwrap();
    until(app, "the hidden tab has the new text", shows(id, &newer));
    app.select(app.idx(id).unwrap(), app.active, None);
    assert_eq!(top(app, app.active), above);
    let caret = app.edit().caret();
    assert!(newer[..caret].ends_with("line 250\n"));
    app.remove(front);
    app.remove(app.idx(id).unwrap());
}
fn encodings_and_very_large_files(app: &mut App, dir: &Path) {
    // Latin letters say nothing about which encoding was chosen for the file.
    let path = dir.join("chosen.txt");
    let i = fixture(app, &path, "x");
    let id = app.buffers[i].id;
    fs::write(&path, b"caf\x82\n").unwrap();
    let (rev, old) = (app.buffers[i].rev, app.buffers[i].doc.clone());
    let new = Document::open_as(&path, "cp437").unwrap();
    app.worker(Worker::Recoded(id, rev, Ok(Reread { path: path.clone(), old, new, changes: None })));
    assert!(shows(id, "café\n")(app));
    fs::write(&path, b"caf\x82 cr\x8ame\n").unwrap();
    until(app, "the chosen encoding is kept", shows(id, "café crème\n"));
    app.remove(i);
    // Beyond the size that is kept in memory, and back.
    let path = dir.join("large.txt");
    let i = fixture(app, &path, "small\n");
    let id = app.buffers[i].id;
    let line = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde\n";
    let big = line.repeat((LARGE as usize / line.len()) + 1000);
    fs::write(&path, &big).unwrap();
    until(app, "the file is paged", |app| app.buffers[i].large);
    assert_eq!(app.buffers[i].doc.len(), big.len() as u64);
    // Reading near the caret or away from it, in the middle and at the end.
    let mut grown = big.len();
    for (at, down) in [(big.len() / 2, 0), (big.len() / 2, 900), (big.len(), 0)] {
        app.go(at as u64 / 64 * 64, 0);
        let e = &app.editors[app.active];
        let caret = e.caret();
        e.set_selection(caret - 20, caret);
        let line = e.send(LINEFROMPOSITION, caret, 0) + down;
        e.send(SETFIRSTVISIBLELINE, line as usize, 0);
        let place = |app: &App| {
            let (p, e) = (app.active, app.edit());
            let first = e.send(DOCLINEFROMVISIBLE, e.send(GETFIRSTVISIBLELINE, 0, 0) as usize, 0);
            let (a, b) = e.selection();
            [e.send(POSITIONFROMLINE, first as usize, 0) as usize, a, b].map(|at| events::point(p, at as u64))
        };
        let before = place(app);
        std::io::Write::write_all(&mut OpenOptions::new().append(true).open(&path).unwrap(), b"end\n").unwrap();
        grown += 4;
        until(app, "the new end is there", |app| app.buffers[i].doc.len() == grown as u64);
        assert_eq!(place(app), before);
    }
    fs::write(&path, "small again\n").unwrap();
    until(app, "the file is small", |app| !app.buffers[i].large);
    assert!(shows(id, "small again\n")(app));
    app.remove(i);
}
