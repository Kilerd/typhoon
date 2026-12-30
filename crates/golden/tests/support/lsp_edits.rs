//! The edits that a rename asks a client of `typhoon lsp` to make, and a client that
//! makes them.

use std::ops::Range;

use super::json::{Json, quote};
use super::lsp_client::{Files, at};

/// The parameters of a rename at `mark` in `text`, as for [`at`].
pub(super) fn renaming(uri: &str, text: &str, mark: &str, name: &str) -> String {
    at(uri, text, mark, &format!(",\"newName\":{}", quote(name)))
}

/// What follows `base` in `uri`, or all of it.
pub(super) fn name_of<'a>(uri: &'a str, base: &str) -> &'a str {
    uri.strip_prefix(base).unwrap_or(uri)
}

struct FileEdits {
    uri: String,
    /// As it was sent, if the edits have versions.
    version: Option<Json>,
    /// The range and the new text of each.
    edits: Vec<(Json, String)>,
}

pub(super) struct Edits(Vec<FileEdits>);

/// Where each line of `text` starts and ends, without what ends it.
fn lines(text: &str) -> Vec<Range<usize>> {
    let (mut lines, mut start, mut at) = (Vec::new(), 0, 0);
    while at < text.len() {
        let end = match text.as_bytes()[at..] {
            [b'\r', b'\n', ..] => 2,
            [b'\r' | b'\n', ..] => 1,
            _ => 0,
        };
        if end > 0 {
            lines.push(start..at);
            start = at + end;
        }
        at += end.max(1);
    }
    lines.push(start..text.len());
    lines
}

/// The byte of a text with these `lines` at the place `at` of a message, or why it is none. A
/// client would take another one then, and nobody would see that the server is wrong.
fn offset(text: &str, lines: &[Range<usize>], at: &Json) -> Result<usize, String> {
    let number = |name: &str| {
        let value = at.get(name).int().expect("a number");
        usize::try_from(value).map_err(|_| format!("the {name} {value}"))
    };
    let (line, character) = (number("line")?, number("character")?);
    let place = format!("{line}:{character}");
    let Some(whole) = lines.get(line) else {
        return Err(format!("{place} is after the last line"));
    };
    let mut left = character;
    for (i, c) in text[whole.clone()].char_indices() {
        if left == 0 {
            return Ok(whole.start + i);
        }
        let Some(after) = left.checked_sub(c.len_utf16()) else {
            return Err(format!("{place} is in the middle of a character"));
        };
        left = after;
    }
    if left > 0 {
        return Err(format!("{place} is after the end of its line"));
    }
    Ok(whole.end)
}

/// `text` with `edits`, each at its place in the text before, or why they are none.
pub(super) fn applied(text: &str, edits: &[(Json, String)]) -> Result<String, String> {
    let lines = lines(text);
    let mut places = Vec::new();
    for (range, new) in edits {
        let start = offset(text, &lines, range.get("start"))?;
        let end = offset(text, &lines, range.get("end"))?;
        if end < start {
            return Err(format!("an edit ends before it starts: {start} to {end}"));
        }
        places.push((start, end, new));
    }
    places.sort();
    let (mut out, mut done, mut begun) = (String::new(), 0, None);
    for (start, end, new) in places {
        if start < done || begun == Some(start) {
            return Err(format!("two edits have the same place: {start}"));
        }
        out.push_str(&text[done..start]);
        out.push_str(new);
        (done, begun) = (end, Some(start));
    }
    Ok(out + &text[done..])
}

impl Edits {
    /// The result of a rename.
    #[track_caller]
    pub(super) fn of(answer: &Json) -> Edits {
        let Some(result) = answer.find("result") else {
            panic!("there are no edits: {answer:?}");
        };
        let edits = |list: &Json| {
            let edit = |edit: &Json| {
                (
                    edit.get("range").clone(),
                    edit.get("newText").str().to_owned(),
                )
            };
            list.items().iter().map(edit).collect()
        };
        if let Some(changes) = result.find("documentChanges") {
            assert_eq!(result.find("changes"), None);
            let file = |file: &Json| FileEdits {
                uri: file.at("textDocument.uri").str().to_owned(),
                version: Some(file.at("textDocument.version").clone()),
                edits: edits(file.get("edits")),
            };
            return Edits(changes.items().iter().map(file).collect());
        }
        let Json::Object(changes) = result.get("changes") else {
            panic!("`changes` is no object: {answer:?}");
        };
        let file = |(uri, list): &(String, Json)| FileEdits {
            uri: uri.clone(),
            version: None,
            edits: edits(list),
        };
        Edits(changes.iter().map(file).collect())
    }

    /// `line:from-to` of a range that is in one line.
    pub(super) fn range(range: &Json) -> String {
        let number = |name: &str| range.at(name).int().expect("a number");
        assert_eq!(number("start.line"), number("end.line"));
        format!(
            "{}:{}-{}",
            number("start.line"),
            number("start.character"),
            number("end.character")
        )
    }

    /// Each edit as `name line:from-to`, in the order in which they were sent.
    pub(super) fn shown(&self, base: &str) -> Vec<String> {
        let mut lines = Vec::new();
        for file in &self.0 {
            let name = name_of(&file.uri, base);
            for (range, _) in &file.edits {
                lines.push(format!("{name} {}", Edits::range(range)));
            }
        }
        lines
    }

    /// The version of each file, if there are any.
    pub(super) fn versions(&self) -> Option<Vec<Json>> {
        self.0.iter().map(|file| file.version.clone()).collect()
    }

    pub(super) fn all_are(&self, name: &str) -> bool {
        let mut edits = self.0.iter().flat_map(|file| &file.edits);
        edits.all(|(_, text)| text == name)
    }

    /// Makes the edits in the files on the disk, each at its place in the text before.
    pub(super) fn apply(&self, files: &Files) {
        for file in &self.0 {
            let path = files.root.join(name_of(&file.uri, &files.base()));
            let text = std::fs::read_to_string(&path).expect("a file with edits");
            let out = applied(&text, &file.edits)
                .unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            std::fs::write(&path, out).expect("write a file with edits");
        }
    }
}

/// Edits that no client can make are a mistake of the server, also where one would make
/// something of them.
pub(super) fn only_good_edits_are_made() {
    let edit = |start: (i64, i64), end: (i64, i64), new: &str| {
        let place = |at: (i64, i64)| format!(r#"{{"line":{},"character":{}}}"#, at.0, at.1);
        let range = format!(r#"{{"start":{},"end":{}}}"#, place(start), place(end));
        (Json::parse(&range).expect("a range"), new.to_owned())
    };
    let text = "ab\r\né😀c\rd\n";
    let good = [
        edit((3, 0), (3, 0), "."),
        edit((1, 3), (1, 4), "x"),
        edit((0, 1), (0, 2), ""),
        edit((2, 0), (2, 1), "yy"),
        edit((1, 0), (1, 1), "e"),
    ];
    assert_eq!(
        applied(text, &good).as_deref(),
        Ok("a\r\ne😀x\ryy\n."),
        "each at its place"
    );
    let over = [edit((0, 1), (2, 0), "-")];
    assert_eq!(applied(text, &over).as_deref(), Ok("a-d\n"));

    for (why, edits) in [
        (
            "two edits",
            vec![edit((0, 0), (0, 2), "x"), edit((0, 1), (0, 2), "y")],
        ),
        (
            "two edits",
            vec![edit((0, 0), (0, 1), "x"), edit((0, 0), (0, 1), "x")],
        ),
        (
            "two edits",
            vec![edit((0, 0), (0, 0), "x"), edit((0, 0), (0, 1), "y")],
        ),
        ("ends before", vec![edit((0, 2), (0, 1), "x")]),
        ("ends before", vec![edit((2, 0), (1, 0), "x")]),
        ("the end of its line", vec![edit((0, 1), (0, 3), "x")]),
        ("the end of its line", vec![edit((3, 1), (3, 1), "x")]),
        ("the middle of a character", vec![edit((1, 0), (1, 2), "x")]),
        ("the last line", vec![edit((4, 0), (4, 0), "x")]),
        ("the character -1", vec![edit((0, -1), (0, 1), "x")]),
        ("the line -1", vec![edit((-1, 0), (0, 1), "x")]),
    ] {
        let said = applied(text, &edits).expect_err(why);
        assert!(said.contains(why), "{edits:?}: {said}");
    }
}
