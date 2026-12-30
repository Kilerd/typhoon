//! The edits that a rename asks a client of `typhoon lsp` to make, and a client that
//! makes them.

use std::collections::BTreeMap;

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

/// The byte of `text` at the place `at` of a message.
fn offset(text: &str, at: &Json) -> usize {
    let number = |name: &str| {
        let value = at.get(name).int().expect("a number");
        usize::try_from(value).expect("a place in a text")
    };
    let line = number("line");
    let start: usize = text.split_inclusive('\n').take(line).map(str::len).sum();
    let mut left = number("character");
    for (i, c) in text[start..].char_indices() {
        if left == 0 {
            return start + i;
        }
        left -= c.len_utf16();
    }
    text.len()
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
            let mut places = BTreeMap::new();
            for (range, new) in &file.edits {
                let start = offset(&text, range.get("start"));
                places.insert(start, (offset(&text, range.get("end")), new));
            }
            let (mut out, mut done) = (String::new(), 0);
            for (start, (end, new)) in places {
                out.push_str(&text[done..start]);
                out.push_str(new);
                done = end;
            }
            out.push_str(&text[done..]);
            std::fs::write(&path, out).expect("write a file with edits");
        }
    }
}
