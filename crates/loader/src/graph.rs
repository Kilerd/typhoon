//! The import graph: a depth-first walk from the entry module (RFC-0005
//! §4.2 #6, #7) and the one-meaning-per-path check (§4.2 #5).

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use typhoon_ast::{ImportKind, ParsedModule};
use typhoon_diag::{Diagnostic, Diagnostics, SourceMap, Span};

use crate::provider::{DirEntry, EntryKind, SourceProvider};
use crate::resolve::Target;

/// Whether the loader is walking files on disk/provider or a single in-memory
/// source string (RFC-0012 §4.2 #2, §4.7 #2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoadMode {
    Path,
    SingleSource,
}

/// The state of one walk over a program's modules.
pub(crate) struct Loader<'l> {
    pub(crate) provider: &'l dyn SourceProvider,
    pub(crate) mode: LoadMode,
    /// The directory of the entry file; empty for the current directory.
    pub(crate) root: PathBuf,
    /// The module path of the entry module, the stem of its file.
    entry: String,
    entry_file: String,
    sources: &'l mut SourceMap,
    pub(crate) diags: &'l mut Diagnostics,
    /// Directory listings read so far, by path relative to the root; `None`
    /// for a directory that cannot be listed.
    listings: HashMap<String, Option<Vec<DirEntry>>>,
    /// Every module read so far, by module path.
    seen: HashSet<String>,
    /// The modules being visited, outermost first, each with the import
    /// that led into it.
    stack: Vec<(String, Option<Span>)>,
    /// The finished modules, in load order.
    order: Vec<ParsedModule>,
}

impl<'l> Loader<'l> {
    pub(crate) fn new(
        provider: &'l dyn SourceProvider,
        entry: &Path,
        sources: &'l mut SourceMap,
        diags: &'l mut Diagnostics,
    ) -> Loader<'l> {
        let root = entry.parent().map(Path::to_path_buf).unwrap_or_default();
        let entry_file = entry
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let stem = entry
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        Loader {
            provider,
            mode: LoadMode::Path,
            root,
            entry: stem,
            entry_file,
            sources,
            diags,
            listings: HashMap::new(),
            seen: HashSet::new(),
            stack: Vec::new(),
            order: Vec::new(),
        }
    }

    pub(crate) fn new_single_source(
        provider: &'l dyn SourceProvider,
        name: &str,
        sources: &'l mut SourceMap,
        diags: &'l mut Diagnostics,
    ) -> Loader<'l> {
        let stem = Path::new(name)
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        Loader {
            provider,
            mode: LoadMode::SingleSource,
            root: PathBuf::new(),
            entry: stem,
            entry_file: name.to_string(),
            sources,
            diags,
            listings: HashMap::new(),
            seen: HashSet::new(),
            stack: Vec::new(),
            order: Vec::new(),
        }
    }

    /// Loads every module reachable from the entry module.
    pub(crate) fn run(mut self) -> io::Result<Vec<ParsedModule>> {
        let text = self.provider.read_file(&self.root.join(&self.entry_file))?;
        let entry = self.entry.clone();
        let display_name = self
            .root
            .join(&self.entry_file)
            .to_string_lossy()
            .into_owned();
        self.visit(entry, display_name, text, true, None);
        self.check_paths();
        Ok(self.order)
    }

    /// Loads a single in-memory source registered verbatim under `name`.
    pub(crate) fn run_single_source(mut self, name: &str, source: &str) -> Vec<ParsedModule> {
        let entry = self.entry.clone();
        self.visit(entry, name.to_string(), source.to_string(), true, None);
        self.check_paths();
        self.order
    }

    /// Parses the module `path` from `text` (registered in `SourceMap` under
    /// `display_name`), then loads what it imports before adding it to the
    /// load order.
    fn visit(
        &mut self,
        path: String,
        display_name: String,
        text: String,
        is_entry: bool,
        via: Option<Span>,
    ) {
        let file = self.sources.add(display_name, text);
        let mut module = typhoon_parser::parse_module(file, self.sources.text(file), self.diags);
        self.seen.insert(path.clone());
        self.stack.push((path.clone(), via));
        for import in &mut module.imports {
            let Some(target) = self.resolve(&import.path) else {
                continue;
            };
            let (kind, module) = match target {
                Target::Module(module) => (ImportKind::Module, module),
                Target::Item(module) => (ImportKind::Item, module),
                Target::Std => {
                    import.kind = ImportKind::Std;
                    continue;
                }
            };
            if let Some(at) = self.stack.iter().position(|(m, _)| *m == module) {
                self.cycle(at, &module, import.span);
                continue;
            }
            import.kind = kind;
            if self.seen.contains(&module) {
                continue;
            }
            let rel = module.replace('.', "/") + ".ty";
            match self.provider.read_file(&self.root.join(&rel)) {
                Ok(text) => {
                    let display = self.root.join(&rel).to_string_lossy().into_owned();
                    self.visit(module, display, text, false, Some(import.span));
                }
                Err(err) => {
                    self.diags.push(
                        Diagnostic::error(format!("cannot read module `{module}`: {err}"))
                            .with_label(import.path.span(), format!("`{rel}` could not be read")),
                    );
                    import.kind = ImportKind::Unresolved;
                }
            }
        }
        self.stack.pop();
        let submodules = if self.mode == LoadMode::SingleSource {
            Vec::new()
        } else {
            self.submodules(&path)
        };
        self.order.push(ParsedModule {
            path,
            is_entry,
            file,
            module,
            submodules,
        });
    }

    /// Reports the import at `closing` of the module on top of the stack,
    /// which leads back to the module `stack[at]`.
    fn cycle(&mut self, at: usize, target: &str, closing: Span) {
        let mut names: Vec<&str> = self.stack.iter().map(|(m, _)| m.as_str()).collect();
        names.push(target);
        let mut diag = Diagnostic::error(format!("import cycle: {}", names.join(" -> ")))
            .with_label(closing, "this import closes the cycle");
        for window in self.stack[at..].windows(2) {
            let [(from, _), (to, Some(span))] = window else {
                continue;
            };
            diag = diag.with_secondary(*span, format!("`{from}` imports `{to}` here"));
        }
        diag = diag.with_help(
            "move the declarations that both modules need into a third module that both can \
             import",
        );
        if target == self.entry {
            diag = diag.with_note("the entry module cannot be imported");
        }
        self.diags.push(diag);
    }

    /// The listing of the directory `rel` below the root, or `None` unless
    /// every segment of `rel` names a directory byte for byte in its
    /// parent's listing (§4.2 #3): a case-insensitive file system would
    /// otherwise list `geo/` for `Geo/`.
    pub(crate) fn listing(&mut self, rel: &str) -> Option<&[DirEntry]> {
        if !rel.is_empty() {
            let (parent, name) = rel.rsplit_once('/').unwrap_or(("", rel));
            let exact = self
                .listing(parent)?
                .iter()
                .any(|e| e.kind == EntryKind::Dir && e.name == name);
            if !exact {
                return None;
            }
        }
        self.read_listing(rel)
    }

    /// The listing of the directory `rel` below the root, read once.
    fn read_listing(&mut self, rel: &str) -> Option<&[DirEntry]> {
        if !self.listings.contains_key(rel) {
            let listed = self.provider.list_dir(&self.root.join(rel)).ok();
            self.listings.insert(rel.to_string(), listed);
        }
        self.listings.get(rel).and_then(|l| l.as_deref())
    }

    /// Whether the file `rel` below the root exists, by exact name.
    pub(crate) fn has_file(&mut self, rel: &str) -> bool {
        let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        self.listing(dir).is_some_and(|entries| {
            entries
                .iter()
                .any(|e| e.kind == EntryKind::File && e.name == name)
        })
    }

    /// The stems of the module files directly below the module `path`.
    fn submodules(&mut self, path: &str) -> Vec<String> {
        let dir = path.replace('.', "/");
        let mut stems: Vec<String> = self
            .listing(&dir)
            .unwrap_or_default()
            .iter()
            .filter(|e| e.kind == EntryKind::File)
            .filter_map(|e| e.name.strip_suffix(".ty").map(str::to_string))
            .collect();
        stems.sort();
        stems
    }

    /// Reports every top-level item `c` of a loaded module `F` while a file
    /// `F/c.ty` exists (§4.2 #5).
    fn check_paths(&mut self) {
        let mut found = Vec::new();
        for module in &self.order {
            let stems: Vec<&String> = module.submodules.iter().collect();
            for item in &module.module.items {
                if matches!(item, typhoon_ast::Item::Impl(_)) {
                    continue;
                }
                let name = item.name();
                if stems.iter().any(|s| **s == name.name) {
                    found.push((module.path.clone(), name.clone()));
                }
            }
        }
        for (path, name) in found {
            let file = format!("{}/{}.ty", path.replace('.', "/"), name.as_str());
            let item = name.as_str();
            self.diags.push(
                Diagnostic::error(format!(
                    "item `{item}` of module `{path}` has the same path as the module file `{file}`"
                ))
                .with_label(
                    name.span,
                    format!("`{path}.{item}` would also name `{file}`"),
                )
                .with_help("rename the item or the file"),
            );
        }
    }
}
