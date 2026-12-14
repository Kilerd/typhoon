//! The import graph: a depth-first walk from the entry module (RFC-0005
//! §4.2 #6, #7) and the one-meaning-per-path check (§4.2 #5).

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use typhoon_ast::{ImportKind, ParsedModule};
use typhoon_diag::{Diagnostic, Diagnostics, FileId, Label, SourceMap, Span};
use typhoon_std_sources::{StdSources, Targets};

use crate::provider::{DirEntry, EntryKind, SourceProvider};
use crate::resolve::Target;

/// Note attached to diagnostics whose primary span lies inside `<std>/...`
/// (RFC-0012 §4.5 #4).
const STD_BUG_NOTE: &str = "this error occurred inside the built-in standard library; this is a bug in the Typhoon compiler";

/// Whether the loader is walking files on disk/provider or a single in-memory
/// source string (RFC-0012 §4.2 #2, §4.7 #2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoadMode {
    Path,
    SingleSource,
}

/// Inputs to [`Loader::visit`] for one module.
struct VisitSpec {
    path: String,
    display_name: String,
    text: String,
    is_entry: bool,
    is_std: bool,
    native_only: bool,
    via: Option<Span>,
}

/// The state of one walk over a program's modules.
pub(crate) struct Loader<'l> {
    pub(crate) provider: &'l dyn SourceProvider,
    pub(crate) mode: LoadMode,
    pub(crate) std_sources: StdSources,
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
    /// Embedded source `std` files visited so far, mapped to the entry
    /// module's `import` span through which each was first reached.
    std_files: HashMap<FileId, Option<Span>>,
    /// The finished modules, in load order.
    order: Vec<ParsedModule>,
}

impl<'l> Loader<'l> {
    pub(crate) fn new(
        provider: &'l dyn SourceProvider,
        entry: &Path,
        std_sources: StdSources,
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
            std_sources,
            root,
            entry: stem,
            entry_file,
            sources,
            diags,
            listings: HashMap::new(),
            seen: HashSet::new(),
            stack: Vec::new(),
            std_files: HashMap::new(),
            order: Vec::new(),
        }
    }

    pub(crate) fn new_single_source(
        provider: &'l dyn SourceProvider,
        name: &str,
        std_sources: StdSources,
        sources: &'l mut SourceMap,
        diags: &'l mut Diagnostics,
    ) -> Loader<'l> {
        let mut loader = Loader::new(provider, Path::new(name), std_sources, sources, diags);
        loader.mode = LoadMode::SingleSource;
        loader.root = PathBuf::new();
        loader.entry_file = name.to_string();
        loader
    }

    /// Loads every module reachable from the entry module.
    pub(crate) fn run(mut self) -> io::Result<Vec<ParsedModule>> {
        let text = self.provider.read_file(&self.root.join(&self.entry_file))?;
        let diags_start = self.diags.len();
        let display_name = self
            .root
            .join(&self.entry_file)
            .to_string_lossy()
            .into_owned();
        self.visit(VisitSpec {
            path: self.entry.clone(),
            display_name,
            text,
            is_entry: true,
            is_std: false,
            native_only: false,
            via: None,
        });
        self.check_paths();
        self.annotate_std_diags(diags_start);
        Ok(self.order)
    }

    /// Loads a single in-memory source registered verbatim under `self.entry_file`.
    pub(crate) fn run_single_source(mut self, source: &str) -> Vec<ParsedModule> {
        let diags_start = self.diags.len();
        self.visit(VisitSpec {
            path: self.entry.clone(),
            display_name: self.entry_file.clone(),
            text: source.to_string(),
            is_entry: true,
            is_std: false,
            native_only: false,
            via: None,
        });
        self.check_paths();
        self.annotate_std_diags(diags_start);
        self.order
    }

    /// Parses one module, then loads what it imports before adding it to the
    /// load order.
    fn visit(&mut self, spec: VisitSpec) {
        let file = self.sources.add(spec.display_name, spec.text);
        if spec.is_std {
            let entry_import = if self.stack.len() >= 2 {
                self.stack[1].1
            } else {
                spec.via
            };
            self.std_files.entry(file).or_insert(entry_import);
        }
        let mut module = typhoon_parser::parse_module(file, self.sources.text(file), self.diags);
        self.seen.insert(spec.path.clone());
        self.stack.push((spec.path.clone(), spec.via));
        for import in &mut module.imports {
            let Some(target) = self.resolve(&import.path, &spec.path, spec.is_std) else {
                continue;
            };
            match target {
                Target::Std => {
                    import.kind = ImportKind::Std;
                }
                Target::Module(target_mod) => {
                    self.follow_user_import(import, ImportKind::Module, target_mod);
                }
                Target::Item(target_mod) => {
                    self.follow_user_import(import, ImportKind::Item, target_mod);
                }
                Target::StdSourceModule(entry) => {
                    self.follow_std_source_import(import, ImportKind::Module, entry);
                }
                Target::StdSourceItem(entry) => {
                    self.follow_std_source_import(import, ImportKind::Item, entry);
                }
            }
        }
        self.stack.pop();
        let submodules = if spec.is_std {
            self.std_sources.direct_submodules(&spec.path)
        } else if self.mode == LoadMode::SingleSource {
            Vec::new()
        } else {
            self.submodules(&spec.path)
        };
        self.order.push(ParsedModule {
            path: spec.path,
            is_entry: spec.is_entry,
            is_std: spec.is_std,
            native_only: spec.native_only,
            file,
            module,
            submodules,
        });
    }

    /// Follows a resolved user module or item import via `SourceProvider`.
    fn follow_user_import(
        &mut self,
        import: &mut typhoon_ast::ImportDecl,
        kind: ImportKind,
        module: String,
    ) {
        if let Some(at) = self.stack.iter().position(|(m, _)| *m == module) {
            self.cycle(at, &module, import.span);
            return;
        }
        import.kind = kind;
        if self.seen.contains(&module) {
            return;
        }
        let rel = module.replace('.', "/") + ".ty";
        match self.provider.read_file(&self.root.join(&rel)) {
            Ok(text) => {
                let display_name = self.root.join(&rel).to_string_lossy().into_owned();
                self.visit(VisitSpec {
                    path: module,
                    display_name,
                    text,
                    is_entry: false,
                    is_std: false,
                    native_only: false,
                    via: Some(import.span),
                });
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

    /// Follows a resolved source `std` module or item import from `StdSources`.
    fn follow_std_source_import(
        &mut self,
        import: &mut typhoon_ast::ImportDecl,
        kind: ImportKind,
        entry: &'static typhoon_std_sources::StdSourceModule,
    ) {
        if let Some(at) = self.stack.iter().position(|(m, _)| m == entry.path) {
            self.cycle(at, entry.path, import.span);
            return;
        }
        import.kind = kind;
        if self.seen.contains(entry.path) {
            return;
        }
        self.visit(VisitSpec {
            path: entry.path.to_string(),
            display_name: entry.display_name.to_string(),
            text: entry.source.to_string(),
            is_entry: false,
            is_std: true,
            native_only: entry.targets == Targets::NativeOnly,
            via: Some(import.span),
        });
    }

    /// Annotates any diagnostic added during this load whose primary span falls
    /// inside an embedded `<std>/...` source file (RFC-0012 §4.5 #4).
    fn annotate_std_diags(&mut self, start: usize) {
        if self.std_files.is_empty() {
            return;
        }
        for diag in &mut self.diags.as_mut_slice()[start..] {
            let Some(span) = diag.span() else {
                continue;
            };
            let Some(&entry_import) = self.std_files.get(&span.file) else {
                continue;
            };
            if let Some(import_span) = entry_import
                && !diag.labels.iter().any(|l| l.span == import_span)
            {
                diag.labels
                    .push(Label::secondary(import_span, "reached through this import"));
            }
            if !diag.notes.iter().any(|n| n == STD_BUG_NOTE) {
                diag.notes.push(STD_BUG_NOTE.to_string());
            }
        }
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
    /// `F/c.ty` exists (§4.2 #5, RFC-0012 §4.2 #4).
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
                    found.push((module.path.clone(), module.is_std, name.clone()));
                }
            }
        }
        for (path, is_std, name) in found {
            let item = name.as_str();
            let file = if is_std {
                let rel = path.strip_prefix("std.").unwrap_or(&path).replace('.', "/");
                format!("<std>/{rel}/{item}.ty")
            } else {
                format!("{}/{item}.ty", path.replace('.', "/"))
            };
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
