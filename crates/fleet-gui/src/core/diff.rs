//! The diff pane's model (ADR 0094): a [`DiffView`] from
//! `git-worktree.diff` turned into display rows once per refresh, so the
//! pane draws only the rows in its viewport.

use fleet_proto::{DiffView, FileDiff, FileStatus};

use super::session::PaneId;
use super::tabs::Tabs;

/// A line longer than this is cut, with an ellipsis (no horizontal scroll
/// in M4).
pub const MAX_LINE_CHARS: usize = 2_000;

/// What a display row is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// A file's header: status, path, +/−. Space collapses it.
    File,
    /// `@@ -a,b +c,d @@ header`.
    Hunk,
    Context,
    Added,
    Removed,
    /// `\ No newline at end of file`.
    NoNewline,
    /// A one-line note: binary, omitted hunks, mode change, no changes.
    Note,
}

/// One display row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub kind: RowKind,
    /// The file it belongs to (index into [`DiffDoc::files`]).
    pub file: usize,
    pub old: Option<u32>,
    pub new: Option<u32>,
    /// What is drawn, without the `+`/`-`/` ` marker, cut at
    /// [`MAX_LINE_CHARS`].
    pub text: String,
}

/// One entry of the file list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    /// `A`, `M`, `D`, `R`, `C`, `T`.
    pub status: char,
    /// The new path, or the old one for a deleted file; `old → new` for a
    /// rename or copy.
    pub path: String,
    /// The path to ask for with the `file` param.
    pub key: String,
    pub additions: u32,
    pub deletions: u32,
    pub binary: bool,
    /// Over the reply's cap: no hunks; expanding it asks for this file.
    pub omitted: bool,
    pub collapsed: bool,
    /// Its hunks were asked for on their own (an omitted file the user
    /// opened): a refresh asks for them again.
    pub opened: bool,
    /// Where asking for its hunks is.
    pub load: Load,
}

/// Where asking for an omitted file's hunks is (shown as a note row).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Load {
    #[default]
    Idle,
    Loading,
    Failed(String),
}

impl Load {
    /// The note row it adds under the file's header.
    fn note(&self) -> Option<String> {
        match self {
            Load::Idle => None,
            Load::Loading => Some("Loading\u{2026}".into()),
            Load::Failed(e) => Some(format!("Cannot load this file: {e}")),
        }
    }
}

/// The files whose hunks were asked for on their own and not yet
/// answered: by key, the request's id and the `against` it was asked
/// under. A reply counts only if it is the newest for its key under the
/// `against` shown (issue #231).
#[derive(Clone, Debug, Default)]
pub struct FileLoads {
    pending: std::collections::HashMap<String, (u64, usize)>,
}

impl FileLoads {
    /// Request `id` asks for `key` under `against`.
    pub fn ask(&mut self, key: &str, id: u64, against: usize) {
        self.pending.insert(key.to_owned(), (id, against));
    }

    /// `key` is being asked for under `against`.
    pub fn is_pending(&self, key: &str, against: usize) -> bool {
        self.pending.get(key).is_some_and(|&(_, a)| a == against)
    }

    /// The reply to request `id` for `key` arrived while `against` is
    /// shown: `true` when it is to be used (it is then no longer pending).
    pub fn take(&mut self, key: &str, id: u64, against: usize) -> bool {
        let fresh = self.pending.get(key) == Some(&(id, against));
        if fresh {
            self.pending.remove(key);
        }
        fresh
    }

    /// Forgets every request (another `against` is shown).
    pub fn clear(&mut self) {
        self.pending.clear();
    }
}

/// A diff laid out for display.
#[derive(Clone, Debug, Default)]
pub struct DiffDoc {
    pub title: String,
    pub from_label: String,
    pub to_label: String,
    pub files_changed: u32,
    pub additions: u64,
    pub deletions: u64,
    pub truncated: bool,
    files: Vec<FileEntry>,
    /// Every file's rows, header first, in file order.
    rows: Vec<Row>,
    /// Each file's range in `rows`.
    spans: Vec<(usize, usize)>,
    /// The rows shown (collapsed files show their header only).
    visible: Vec<u32>,
}

impl DiffDoc {
    pub fn new(view: &DiffView) -> DiffDoc {
        let mut doc = DiffDoc {
            title: view.title.clone(),
            from_label: view.from_label.clone(),
            to_label: view.to_label.clone(),
            files_changed: view.files_changed,
            additions: view.additions,
            deletions: view.deletions,
            truncated: view.truncated,
            ..DiffDoc::default()
        };
        for (i, f) in view.files.iter().enumerate() {
            doc.files.push(entry(f));
            let from = doc.rows.len();
            push_rows(&mut doc.rows, i, f);
            doc.spans.push((from, doc.rows.len()));
        }
        doc.relayout();
        doc
    }

    pub fn files(&self) -> &[FileEntry] {
        &self.files
    }

    /// How many rows are shown.
    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn is_empty(&self) -> bool {
        self.visible.is_empty()
    }

    /// The `i`th shown row.
    pub fn row(&self, i: usize) -> Option<&Row> {
        let at = *self.visible.get(i)?;
        self.rows.get(at as usize)
    }

    /// Collapses or expands file `file`. `true` when an omitted file was
    /// expanded and is not already being loaded: its hunks are to be
    /// asked for (`file` param); it shows a loading note until they come.
    pub fn toggle(&mut self, file: usize) -> bool {
        let Some(f) = self.files.get_mut(file) else {
            return false;
        };
        f.collapsed = !f.collapsed;
        let ask = !f.collapsed && f.omitted && f.load != Load::Loading;
        if ask {
            self.set_load(file, Load::Loading);
        }
        self.relayout();
        ask
    }

    /// Collapses every file, or expands every file when all are collapsed
    /// (an omitted file not asked for stays collapsed).
    pub fn toggle_all(&mut self) {
        let collapse = self.files.iter().any(|f| !f.collapsed);
        for f in &mut self.files {
            if collapse {
                f.collapsed = true;
            } else if !f.omitted || f.load != Load::Idle {
                f.collapsed = false;
            }
        }
        self.relayout();
    }

    /// The file whose `key` is `key`.
    pub fn file_of(&self, key: &str) -> Option<usize> {
        self.files.iter().position(|f| f.key == key)
    }

    /// Puts the hunks of the file `key`, asked for on its own, in place of
    /// its omitted ones. `false` when no file has that key (a refresh
    /// dropped it).
    pub fn fill_file(&mut self, key: &str, diff: &FileDiff) -> bool {
        let Some(file) = self.file_of(key) else {
            return false;
        };
        let mut rows = Vec::new();
        push_rows(&mut rows, file, diff);
        self.splice(file, rows);
        let collapsed = self.files[file].collapsed;
        let mut e = entry(diff);
        e.collapsed = collapsed;
        e.omitted = diff.hunks_omitted;
        e.opened = true;
        self.files[file] = e;
        self.relayout();
        true
    }

    /// The file `key`'s hunks could not be loaded: a note says why.
    /// `false` when no file has that key.
    pub fn fail_file(&mut self, key: &str, error: &str) -> bool {
        let Some(file) = self.file_of(key) else {
            return false;
        };
        self.set_load(file, Load::Failed(error.to_owned()));
        self.relayout();
        true
    }

    /// After a refresh, `old` being the diff shown before it: files the
    /// user collapsed stay collapsed, and omitted files the user opened
    /// open again, loading. Returns the keys to ask for.
    pub fn carry_over(&mut self, old: &DiffDoc) -> Vec<String> {
        let mut ask = Vec::new();
        for i in 0..self.files.len() {
            let Some(was) = old.file_of(&self.files[i].key).map(|o| &old.files[o]) else {
                continue;
            };
            let f = &mut self.files[i];
            if !f.omitted {
                if was.collapsed && !was.omitted {
                    f.collapsed = true;
                }
            } else if (was.opened || was.load != Load::Idle) && !was.collapsed {
                f.collapsed = false;
                f.opened = true;
                ask.push(f.key.clone());
                self.set_load(i, Load::Loading);
            }
        }
        self.relayout();
        ask
    }

    /// Sets file `file`'s load state and its note row (the last of its
    /// rows while not idle).
    fn set_load(&mut self, file: usize, load: Load) {
        let (from, to) = self.spans[file];
        let mut rows: Vec<Row> = self.rows[from..to].to_vec();
        if self.files[file].load.note().is_some() {
            rows.pop();
        }
        if let Some(text) = load.note() {
            rows.push(Row {
                kind: RowKind::Note,
                file,
                old: None,
                new: None,
                text,
            });
        }
        self.splice(file, rows);
        self.files[file].load = load;
    }

    /// Puts `rows` in place of file `file`'s.
    fn splice(&mut self, file: usize, rows: Vec<Row>) {
        let (from, to) = self.spans[file];
        let grown = rows.len() as isize - (to - from) as isize;
        self.rows.splice(from..to, rows);
        self.spans[file].1 = (to as isize + grown) as usize;
        for span in &mut self.spans[file + 1..] {
            span.0 = (span.0 as isize + grown) as usize;
            span.1 = (span.1 as isize + grown) as usize;
        }
    }

    /// The shown hunk headers' rows, in order.
    pub fn hunk_rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.visible
            .iter()
            .enumerate()
            .filter(|(_, r)| self.rows[**r as usize].kind == RowKind::Hunk)
            .map(|(i, _)| i)
    }

    /// The first shown hunk header after shown row `from`.
    pub fn next_hunk(&self, from: usize) -> Option<usize> {
        self.hunk_rows().find(|&i| i > from)
    }

    /// The last shown hunk header before shown row `from`.
    pub fn prev_hunk(&self, from: usize) -> Option<usize> {
        self.hunk_rows().take_while(|&i| i < from).last()
    }

    /// The hunk shown row `at` is in (on a file's header or note, the
    /// file's first hunk), as a unified diff writes it.
    pub fn hunk_text(&self, at: usize) -> Option<String> {
        let file = self.row(at)?.file;
        let in_file = |i: &usize| self.row(*i).is_some_and(|r| r.file == file);
        let is_hunk = |i: &usize| self.row(*i).is_some_and(|r| r.kind == RowKind::Hunk);
        let start = (0..=at)
            .rev()
            .take_while(in_file)
            .find(is_hunk)
            .or_else(|| (at..self.len()).take_while(in_file).find(is_hunk))?;
        let end = (start + 1..self.len())
            .take_while(in_file)
            .find(is_hunk)
            .unwrap_or_else(|| {
                (start..self.len())
                    .take_while(in_file)
                    .last()
                    .unwrap_or(start)
                    + 1
            });
        Some(self.copy_text(start, end - 1))
    }

    /// The shown row of `file`'s header.
    pub fn header_row(&self, file: usize) -> Option<usize> {
        let start = self.spans.get(file)?.0 as u32;
        self.visible.binary_search(&start).ok()
    }

    /// The file the shown row `i` belongs to (the sticky header's).
    pub fn file_at(&self, i: usize) -> Option<usize> {
        self.row(i).map(|r| r.file)
    }

    /// The shown rows `from..=to` (either order) as text, as a unified
    /// diff writes them.
    pub fn copy_text(&self, from: usize, to: usize) -> String {
        let (a, b) = if from <= to { (from, to) } else { (to, from) };
        let mut out = String::new();
        for i in a..=b {
            let Some(r) = self.row(i) else { break };
            match r.kind {
                RowKind::Context => out.push(' '),
                RowKind::Added => out.push('+'),
                RowKind::Removed => out.push('-'),
                RowKind::NoNewline => out.push_str("\\ "),
                _ => {}
            }
            out.push_str(&r.text);
            out.push('\n');
        }
        out
    }

    fn relayout(&mut self) {
        self.visible.clear();
        for (f, &(from, to)) in self.files.iter().zip(&self.spans) {
            let to = if f.collapsed { from + 1 } else { to };
            self.visible.extend((from..to).map(|i| i as u32));
        }
    }
}

fn entry(f: &FileDiff) -> FileEntry {
    let status = status(f.status());
    let key = if f.new_path.is_empty() {
        f.old_path.clone()
    } else {
        f.new_path.clone()
    };
    let path = if matches!(status, 'R' | 'C') && !f.old_path.is_empty() && f.old_path != key {
        format!("{} \u{2192} {key}", f.old_path)
    } else {
        key.clone()
    };
    FileEntry {
        status,
        path,
        key,
        additions: f.additions,
        deletions: f.deletions,
        binary: f.binary,
        omitted: f.hunks_omitted,
        collapsed: f.hunks_omitted,
        opened: false,
        load: Load::Idle,
    }
}

fn push_rows(rows: &mut Vec<Row>, file: usize, f: &FileDiff) {
    let e = entry(f);
    let note = |rows: &mut Vec<Row>, text: String| {
        rows.push(Row {
            kind: RowKind::Note,
            file,
            old: None,
            new: None,
            text,
        });
    };
    rows.push(Row {
        kind: RowKind::File,
        file,
        old: None,
        new: None,
        text: e.path,
    });
    if !f.old_mode.is_empty() && !f.new_mode.is_empty() && f.old_mode != f.new_mode {
        note(
            rows,
            format!("Mode changed {} \u{2192} {}", f.old_mode, f.new_mode),
        );
    }
    if f.binary {
        note(rows, "Binary file not shown".into());
        return;
    }
    if f.hunks_omitted {
        // Asked for on expand; collapsed until then.
        return;
    }
    for h in &f.hunks {
        let mut head = format!(
            "@@ -{},{} +{},{} @@",
            h.old_start, h.old_lines, h.new_start, h.new_lines
        );
        if !h.header.is_empty() {
            head.push(' ');
            head.push_str(&h.header);
        }
        rows.push(Row {
            kind: RowKind::Hunk,
            file,
            old: None,
            new: None,
            text: head,
        });
        let (mut old, mut new) = (h.old_start, h.new_start);
        let body = String::from_utf8_lossy(&h.body);
        let body = body.strip_suffix('\n').unwrap_or(&body);
        if body.is_empty() {
            continue;
        }
        for line in body.split('\n') {
            let mut chars = line.chars();
            let marker = chars.next().unwrap_or(' ');
            let rest = chars.as_str();
            let (kind, o, n, text) = match marker {
                '+' => (RowKind::Added, None, Some(new), rest),
                '-' => (RowKind::Removed, Some(old), None, rest),
                '\\' => (RowKind::NoNewline, None, None, rest.trim_start()),
                ' ' => (RowKind::Context, Some(old), Some(new), rest),
                _ => (RowKind::Context, Some(old), Some(new), line),
            };
            if o.is_some() {
                old += 1;
            }
            if n.is_some() {
                new += 1;
            }
            rows.push(Row {
                kind,
                file,
                old: o,
                new: n,
                text: cut(text),
            });
        }
    }
}

/// `text`, cut at [`MAX_LINE_CHARS`] with an ellipsis.
fn cut(text: &str) -> String {
    match text.char_indices().nth(MAX_LINE_CHARS) {
        Some((at, _)) => {
            let mut s = String::with_capacity(at + 3);
            s.push_str(&text[..at]);
            s.push('\u{2026}');
            s
        }
        None => text.to_owned(),
    }
}

/// `tabs` without `panes` (the diff panes), as saved: a diff pane is not
/// restored after a relaunch. Which tab is shown, and each tab's focus
/// where it was not a removed pane, stay.
pub fn without_panes(tabs: &Tabs, panes: &[PaneId]) -> Tabs {
    let mut t = tabs.clone();
    let active = t.active();
    for &pane in panes {
        let Some(tab) = t.tab_of(pane) else { continue };
        t.select(tab);
        let keep = t.focused();
        t.focus(pane);
        t.close_focused();
        if keep != pane {
            t.focus(keep);
        }
    }
    t.select(active);
    t
}

/// A table as aligned text lines (header first, columns two spaces
/// apart), as `fleet action run` prints one.
pub fn table_lines(t: &fleet_proto::TableView) -> Vec<String> {
    let n = t
        .columns
        .len()
        .max(t.rows.iter().map(|r| r.cells.len()).max().unwrap_or(0));
    let header: Vec<String> = t.columns.iter().map(|c| c.to_uppercase()).collect();
    let rows: Vec<Vec<&str>> = std::iter::once(&header)
        .chain(t.rows.iter().map(|r| &r.cells))
        .map(|cells| {
            (0..n)
                .map(|i| cells.get(i).map_or("", String::as_str))
                .collect()
        })
        .collect();
    let widths: Vec<usize> = (0..n)
        .map(|i| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0))
        .collect();
    rows.iter()
        .map(|r| {
            let mut line = String::new();
            for (i, cell) in r.iter().enumerate() {
                if i > 0 {
                    line.push_str("  ");
                }
                line.push_str(cell);
                let pad = widths[i] - cell.chars().count();
                line.extend(std::iter::repeat_n(' ', pad));
            }
            cut(line.trim_end())
        })
        .collect()
}

/// A text view's lines, each cut at [`MAX_LINE_CHARS`].
pub fn text_lines(text: &str) -> Vec<String> {
    text.lines().map(cut).collect()
}

/// A fixture diff of `lines` changed lines over `files` modified files,
/// in hunks of 50 (the GUI benchmarks, ADR 0094).
pub fn fixture(lines: usize, files: usize) -> DiffView {
    let files = files.max(1);
    let per_file = lines.div_ceil(files);
    let mut out = Vec::new();
    let mut left = lines;
    for f in 0..files {
        let n = per_file.min(left);
        left -= n;
        let mut hunks = Vec::new();
        let mut done = 0;
        while done < n {
            let len = 50.min(n - done);
            let start = (done * 2 + 1) as u32;
            let body: String = (0..len)
                .map(|i| match i % 5 {
                    0 => format!("-let old_{i} = compute({i}, \"before\");\n"),
                    1 => format!("+let new_{i} = compute({i}, \"after\");\n"),
                    _ => format!(" let same_{i} = keep({i});\n"),
                })
                .collect();
            let removed = (0..len).filter(|i| i % 5 == 0).count() as u32;
            let added = (0..len).filter(|i| i % 5 == 1).count() as u32;
            hunks.push(fleet_proto::Hunk {
                old_start: start,
                old_lines: len as u32 - added,
                new_start: start,
                new_lines: len as u32 - removed,
                header: format!("fn part_{done}()"),
                body: body.into_bytes(),
            });
            done += len;
        }
        out.push(FileDiff {
            old_path: format!("src/file_{f}.rs"),
            new_path: format!("src/file_{f}.rs"),
            status: FileStatus::FileModified as i32,
            additions: (n / 5) as u32,
            deletions: (n / 5) as u32,
            hunks,
            ..Default::default()
        });
    }
    DiffView {
        title: "fixture · fleet/bench".into(),
        from_label: "origin/main".into(),
        to_label: "working tree".into(),
        files_changed: out.len() as u32,
        additions: (lines / 5) as u64,
        deletions: (lines / 5) as u64,
        files: out,
        truncated: false,
    }
}

/// `+` / `-` and the counts, for headers: `+12 −3`.
pub fn stat_text(additions: u64, deletions: u64) -> String {
    format!("+{additions} \u{2212}{deletions}")
}

/// A file status as `git status --short` writes it.
pub fn status(s: FileStatus) -> char {
    match s {
        FileStatus::FileAdded => 'A',
        FileStatus::FileDeleted => 'D',
        FileStatus::FileRenamed => 'R',
        FileStatus::FileCopied => 'C',
        FileStatus::FileTypeChanged => 'T',
        FileStatus::FileModified | FileStatus::Unspecified => 'M',
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fleet_proto::Hunk;

    fn hunk(old: (u32, u32), new: (u32, u32), header: &str, body: &str) -> Hunk {
        Hunk {
            old_start: old.0,
            old_lines: old.1,
            new_start: new.0,
            new_lines: new.1,
            header: header.into(),
            body: body.as_bytes().to_vec(),
        }
    }

    fn modified(path: &str, hunks: Vec<Hunk>) -> FileDiff {
        FileDiff {
            old_path: path.into(),
            new_path: path.into(),
            status: FileStatus::FileModified as i32,
            additions: 1,
            deletions: 1,
            hunks,
            ..Default::default()
        }
    }

    fn view(files: Vec<FileDiff>) -> DiffView {
        DiffView {
            title: "wt · feat/x".into(),
            from_label: "origin/main".into(),
            to_label: "working tree".into(),
            files_changed: files.len() as u32,
            additions: 1,
            deletions: 1,
            files,
            truncated: false,
        }
    }

    fn kinds(d: &DiffDoc) -> Vec<RowKind> {
        (0..d.len()).map(|i| d.row(i).unwrap().kind).collect()
    }

    #[test]
    fn lines_get_old_and_new_numbers() {
        let body = " a\n-b\n+B\n c\n";
        let d = DiffDoc::new(&view(vec![modified(
            "src/x.rs",
            vec![hunk((10, 3), (10, 3), "fn x()", body)],
        )]));
        use RowKind::*;
        assert_eq!(kinds(&d), [File, Hunk, Context, Removed, Added, Context]);
        let nums: Vec<_> = (2..6)
            .map(|i| {
                let r = d.row(i).unwrap();
                (r.old, r.new, r.text.as_str())
            })
            .collect();
        assert_eq!(
            nums,
            [
                (Some(10), Some(10), "a"),
                (Some(11), None, "b"),
                (None, Some(11), "B"),
                (Some(12), Some(12), "c"),
            ]
        );
        assert_eq!(d.row(1).unwrap().text, "@@ -10,3 +10,3 @@ fn x()");
        assert_eq!(d.row(0).unwrap().text, "src/x.rs");
    }

    #[test]
    fn no_newline_marker_has_no_numbers() {
        let body = "-a\n\\ No newline at end of file\n+a\n";
        let d = DiffDoc::new(&view(vec![modified(
            "f",
            vec![hunk((1, 1), (1, 1), "", body)],
        )]));
        let r = d.row(3).unwrap();
        assert_eq!(r.kind, RowKind::NoNewline);
        assert_eq!((r.old, r.new), (None, None));
        assert_eq!(r.text, "No newline at end of file");
        assert_eq!(d.row(4).unwrap().new, Some(1));
    }

    #[test]
    fn long_lines_are_cut_with_an_ellipsis() {
        let long = "é".repeat(MAX_LINE_CHARS + 50);
        let body = format!("+{long}\n");
        let d = DiffDoc::new(&view(vec![modified(
            "f",
            vec![hunk((0, 0), (1, 1), "", &body)],
        )]));
        let text = &d.row(2).unwrap().text;
        assert_eq!(text.chars().count(), MAX_LINE_CHARS + 1);
        assert!(text.ends_with('\u{2026}'));
    }

    #[test]
    fn binary_omitted_and_mode_changes_get_a_note() {
        let binary = FileDiff {
            new_path: "img.png".into(),
            status: FileStatus::FileAdded as i32,
            binary: true,
            ..Default::default()
        };
        let omitted = FileDiff {
            hunks_omitted: true,
            additions: 9000,
            ..modified("big.rs", vec![])
        };
        let mode = FileDiff {
            old_mode: "100644".into(),
            new_mode: "100755".into(),
            additions: 0,
            deletions: 0,
            ..modified("run.sh", vec![])
        };
        let d = DiffDoc::new(&view(vec![binary, omitted, mode]));
        let notes: Vec<_> = (0..d.len())
            .filter_map(|i| d.row(i))
            .filter(|r| r.kind == RowKind::Note)
            .map(|r| r.text.clone())
            .collect();
        assert_eq!(
            notes,
            [
                "Binary file not shown".to_owned(),
                "Mode changed 100644 \u{2192} 100755".to_owned(),
            ]
        );
        // An omitted file starts collapsed: its hunks load on expand.
        assert!(d.files()[1].omitted && d.files()[1].collapsed);
        assert_eq!(d.files()[0].status, 'A');
        assert_eq!(d.files()[0].path, "img.png");
    }

    #[test]
    fn renames_show_both_paths_and_deletions_the_old_one() {
        let renamed = FileDiff {
            old_path: "a.rs".into(),
            new_path: "b.rs".into(),
            status: FileStatus::FileRenamed as i32,
            ..Default::default()
        };
        let deleted = FileDiff {
            old_path: "gone.rs".into(),
            status: FileStatus::FileDeleted as i32,
            ..Default::default()
        };
        let d = DiffDoc::new(&view(vec![renamed, deleted]));
        assert_eq!(d.files()[0].path, "a.rs \u{2192} b.rs");
        assert_eq!(d.files()[0].status, 'R');
        assert_eq!(d.files()[0].key, "b.rs");
        assert_eq!(d.files()[1].path, "gone.rs");
        assert_eq!(d.files()[1].key, "gone.rs");
        assert_eq!(d.files()[1].status, 'D');
    }

    #[test]
    fn collapsing_hides_a_files_rows_but_not_its_header() {
        let d0 = view(vec![
            modified("a", vec![hunk((1, 1), (1, 1), "", "-x\n+y\n")]),
            modified("b", vec![hunk((1, 1), (1, 1), "", "-x\n+y\n")]),
        ]);
        let mut d = DiffDoc::new(&d0);
        assert_eq!(d.len(), 8);
        assert!(!d.toggle(0));
        assert_eq!(d.len(), 5);
        assert!(d.files()[0].collapsed);
        assert_eq!(d.header_row(1), Some(1));
        assert_eq!(d.row(1).unwrap().text, "b");
        d.toggle(0);
        assert_eq!(d.len(), 8);
        assert_eq!(d.header_row(1), Some(4));
    }

    #[test]
    fn sticky_header_follows_the_file_of_a_row() {
        let d = DiffDoc::new(&view(vec![
            modified("a", vec![hunk((1, 1), (1, 1), "", "-x\n+y\n")]),
            modified("b", vec![hunk((1, 1), (1, 1), "", "-x\n+y\n")]),
        ]));
        assert_eq!(d.file_at(0), Some(0));
        assert_eq!(d.file_at(3), Some(0));
        assert_eq!(d.file_at(4), Some(1));
        assert_eq!(d.file_at(99), None);
    }

    #[test]
    fn expanding_an_omitted_file_asks_for_it_and_its_reply_fills_it() {
        let omitted = FileDiff {
            hunks_omitted: true,
            ..modified("big.rs", vec![])
        };
        let mut d = DiffDoc::new(&view(vec![omitted]));
        assert_eq!(d.len(), 1);
        assert!(d.toggle(0), "an omitted file is asked for");
        let full = modified("big.rs", vec![hunk((1, 1), (1, 1), "", "-x\n+y\n")]);
        assert!(d.fill_file("big.rs", &full));
        assert!(!d.files()[0].omitted && !d.files()[0].collapsed);
        assert_eq!(d.len(), 4);
        // Collapsing and expanding it again asks for nothing.
        d.toggle(0);
        assert!(!d.toggle(0));
    }

    fn omitted(path: &str) -> FileDiff {
        FileDiff {
            hunks_omitted: true,
            ..modified(path, vec![])
        }
    }

    fn texts(d: &DiffDoc) -> Vec<String> {
        (0..d.len())
            .map(|i| d.row(i).unwrap().text.clone())
            .collect()
    }

    #[test]
    fn a_files_reply_lands_on_its_key_after_a_refresh_inserted_an_earlier_file() {
        let mut old = DiffDoc::new(&view(vec![omitted("b.rs")]));
        assert!(old.toggle(0));
        // A refresh: a.rs now sorts before b.rs.
        let mut d = DiffDoc::new(&view(vec![
            modified("a.rs", vec![hunk((1, 1), (1, 1), "", "-x\n+y\n")]),
            omitted("b.rs"),
        ]));
        let ask = d.carry_over(&old);
        assert_eq!(
            ask,
            ["b.rs".to_owned()],
            "the opened file is asked for again"
        );
        let full = modified("b.rs", vec![hunk((5, 1), (5, 1), "", "-p\n+q\n")]);
        assert!(d.fill_file("b.rs", &full));
        assert_eq!(
            texts(&d),
            [
                "a.rs",
                "@@ -1,1 +1,1 @@",
                "x",
                "y",
                "b.rs",
                "@@ -5,1 +5,1 @@",
                "p",
                "q"
            ]
        );
        assert!((0..d.len()).all(|i| {
            let r = d.row(i).unwrap();
            d.files()[r.file].key == if i < 4 { "a.rs" } else { "b.rs" }
        }));
        // A file no longer in the diff: nothing changes.
        assert!(!d.fill_file("gone.rs", &full));
        assert_eq!(d.len(), 8);
    }

    #[test]
    fn a_file_being_loaded_shows_a_note_and_a_failed_load_shows_why() {
        let mut d = DiffDoc::new(&view(vec![omitted("big.rs"), omitted("c.rs")]));
        assert!(d.toggle(0));
        assert_eq!(texts(&d), ["big.rs", "Loading\u{2026}", "c.rs"]);
        assert_eq!(d.row(1).unwrap().kind, RowKind::Note);
        // Expanding it again while it loads asks for nothing more.
        d.toggle(0);
        assert!(!d.toggle(0));
        assert!(d.fail_file("big.rs", "timed out"));
        assert_eq!(
            texts(&d),
            ["big.rs", "Cannot load this file: timed out", "c.rs"]
        );
        assert_eq!(d.row(1).unwrap().kind, RowKind::Note);
        assert!(!d.files()[0].collapsed);
        // Collapsing and expanding it tries again.
        assert!(!d.toggle(0));
        assert!(d.toggle(0));
        assert_eq!(texts(&d), ["big.rs", "Loading\u{2026}", "c.rs"]);
        assert!(!d.fail_file("gone.rs", "x"));
    }

    #[test]
    fn a_refresh_keeps_collapsed_files_and_reopens_opened_omitted_ones() {
        let mut old = DiffDoc::new(&view(vec![
            modified("a.rs", vec![hunk((1, 1), (1, 1), "", "-x\n+y\n")]),
            omitted("big.rs"),
            omitted("closed.rs"),
        ]));
        old.toggle(0);
        assert!(old.toggle(1));
        let full = modified("big.rs", vec![hunk((1, 1), (1, 1), "", "-x\n+y\n")]);
        old.fill_file("big.rs", &full);
        let mut d = DiffDoc::new(&view(vec![
            modified("a.rs", vec![hunk((1, 1), (1, 1), "", "-x\n+y\n")]),
            omitted("big.rs"),
            omitted("closed.rs"),
        ]));
        assert_eq!(d.carry_over(&old), ["big.rs".to_owned()]);
        assert!(d.files()[0].collapsed, "collapsed by the user");
        assert!(!d.files()[1].collapsed, "opened by the user");
        assert!(d.files()[2].collapsed, "never opened");
        assert_eq!(
            texts(&d),
            ["a.rs", "big.rs", "Loading\u{2026}", "closed.rs"]
        );
        // An opened file the user collapsed again is not asked for.
        let mut shut = d.clone();
        shut.fill_file("big.rs", &full);
        shut.toggle(1);
        let mut e = DiffDoc::new(&view(vec![omitted("big.rs")]));
        assert!(e.carry_over(&shut).is_empty());
        assert!(e.files()[0].collapsed);
    }

    fn two_files() -> DiffDoc {
        DiffDoc::new(&view(vec![
            modified(
                "a",
                vec![
                    hunk((1, 1), (1, 1), "", "-x\n+y\n"),
                    hunk((9, 1), (9, 1), "", "-p\n+q\n"),
                ],
            ),
            modified("b", vec![hunk((1, 1), (1, 1), "", "-x\n+y\n")]),
        ]))
    }

    #[test]
    fn hunk_navigation_steps_through_shown_hunks_and_skips_collapsed_files() {
        // a: 0 header, 1 @@, 2-3, 4 @@, 5-6; b: 7 header, 8 @@, 9-10.
        let mut d = two_files();
        assert_eq!(d.next_hunk(0), Some(1));
        assert_eq!(d.next_hunk(1), Some(4));
        assert_eq!(d.next_hunk(5), Some(8));
        assert_eq!(d.next_hunk(8), None);
        assert_eq!(d.prev_hunk(8), Some(4));
        assert_eq!(d.prev_hunk(5), Some(4));
        assert_eq!(d.prev_hunk(1), None);
        d.toggle(0);
        // a collapsed: 0 header; b: 1 header, 2 @@.
        assert_eq!(d.next_hunk(0), Some(2));
        assert_eq!(d.prev_hunk(2), None);
        assert_eq!(d.hunk_rows().collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn the_hunk_under_a_row_copies_as_a_unified_diff() {
        let d = two_files();
        assert_eq!(d.hunk_text(5).unwrap(), "@@ -9,1 +9,1 @@\n-p\n+q\n");
        assert_eq!(d.hunk_text(4).unwrap(), "@@ -9,1 +9,1 @@\n-p\n+q\n");
        // On a file's header: its first hunk.
        assert_eq!(d.hunk_text(7).unwrap(), "@@ -1,1 +1,1 @@\n-x\n+y\n");
        assert_eq!(d.hunk_text(99), None);
        let empty = DiffDoc::new(&view(vec![omitted("big.rs")]));
        assert_eq!(empty.hunk_text(0), None);
    }

    #[test]
    fn only_the_newest_reply_under_the_shown_against_counts() {
        let mut loads = FileLoads::default();
        loads.ask("a.rs", 3, 0);
        assert!(loads.is_pending("a.rs", 0));
        assert!(!loads.is_pending("a.rs", 1));
        loads.ask("a.rs", 5, 0);
        assert!(!loads.take("a.rs", 3, 0), "an older request's reply");
        assert!(!loads.take("a.rs", 5, 1), "asked under another against");
        assert!(loads.take("a.rs", 5, 0));
        assert!(!loads.take("a.rs", 5, 0), "taken once");
        loads.ask("b.rs", 6, 0);
        loads.clear();
        assert!(!loads.take("b.rs", 6, 0));
    }

    #[test]
    fn collapse_all_then_expand_all() {
        let mut d = DiffDoc::new(&view(vec![
            modified("a", vec![hunk((1, 1), (1, 1), "", "-x\n+y\n")]),
            modified("b", vec![hunk((1, 1), (1, 1), "", "-x\n+y\n")]),
            omitted("big.rs"),
        ]));
        d.toggle(1);
        // Something is open: everything collapses.
        d.toggle_all();
        assert_eq!(d.len(), 3);
        assert!(d.files().iter().all(|f| f.collapsed));
        // Everything collapsed: everything expands, but an omitted file
        // is not asked for.
        d.toggle_all();
        assert_eq!(d.len(), 9);
        assert!(d.files()[2].collapsed);
    }

    #[test]
    fn copy_text_writes_lines_as_a_unified_diff() {
        let d = DiffDoc::new(&view(vec![modified(
            "f",
            vec![hunk((1, 2), (1, 2), "", " a\n-b\n+c\n")],
        )]));
        assert_eq!(d.copy_text(1, 4), "@@ -1,2 +1,2 @@\n a\n-b\n+c\n");
        assert_eq!(d.copy_text(4, 2), " a\n-b\n+c\n");
    }

    #[test]
    fn saved_tabs_leave_diff_panes_out() {
        use crate::core::layout::Dir;
        let mut tabs = Tabs::single();
        let first = tabs.focused();
        let diff = tabs.split_toward(first, Dir::Right).unwrap();
        tabs.set_agent(first, Some(7));
        let second_tab = tabs.new_tab().unwrap();
        tabs.select(0);
        tabs.focus(first);
        let saved = without_panes(&tabs, &[diff]);
        assert_eq!(saved.panes(), [first, second_tab]);
        assert_eq!(saved.active(), 0);
        assert_eq!(saved.focused(), first);
        assert_eq!(saved.agent(first), Some(7));
        // Nothing to leave out: the same tabs.
        assert_eq!(without_panes(&tabs, &[]), tabs);
    }

    #[test]
    fn tables_align_their_columns() {
        use fleet_proto::{TableRow, TableView};
        let t = TableView {
            title: "worktrees".into(),
            columns: vec!["path".into(), "branch".into()],
            rows: vec![
                TableRow {
                    cells: vec!["/wt/a".into(), "fleet/a".into()],
                    ..Default::default()
                },
                TableRow {
                    cells: vec!["/wt/long-name".into(), "b".into()],
                    ..Default::default()
                },
            ],
        };
        assert_eq!(
            table_lines(&t),
            [
                "PATH           BRANCH",
                "/wt/a          fleet/a",
                "/wt/long-name  b",
            ]
        );
        assert_eq!(text_lines("a\nb\n"), ["a", "b"]);
    }

    #[test]
    fn the_benchmark_fixture_has_its_lines() {
        let v = fixture(10_000, 20);
        assert_eq!(v.files.len(), 20);
        let d = DiffDoc::new(&v);
        // Every line, plus a header per file and per hunk of 50.
        assert_eq!(d.len(), 10_000 + 20 + 200);
    }

    #[test]
    fn empty_view_has_no_rows() {
        let d = DiffDoc::new(&view(vec![]));
        assert!(d.is_empty());
        assert_eq!(d.file_at(0), None);
    }

    #[test]
    fn a_ten_thousand_line_diff_builds_every_row() {
        let body: String = (0..10_000).map(|i| format!("+line {i}\n")).collect();
        let d = DiffDoc::new(&view(vec![modified(
            "f",
            vec![hunk((0, 0), (1, 10_000), "", &body)],
        )]));
        assert_eq!(d.len(), 10_002);
        assert_eq!(d.row(10_001).unwrap().new, Some(10_000));
    }
}
