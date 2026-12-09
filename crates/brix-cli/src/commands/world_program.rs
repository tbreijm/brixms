//! Shared filesystem resolution and diagnostics for relational source commands.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use brix_kb::world::{network::WorldNetwork, CollectOrdering};
use brix_lower::{
    module_graph::{LinkedProgram, ModuleGraph, ModuleLinkError, ModuleLoader, ModuleLoaderLimits},
    relation_dag::{admit_named_queries_v1, RelationalLowerError},
};
use brix_syntax::ast::Item;
use serde::Serialize;
use serde_json::json;

#[derive(Debug, Serialize)]
pub struct SourceError {
    pub file: PathBuf,
    pub line: usize,
    pub column: usize,
    pub code: &'static str,
    pub message: String,
}

struct FileModules<'a> {
    root: &'a Path,
    root_name: &'a str,
    package_paths: &'a [PathBuf],
    paths: RefCell<BTreeMap<String, PathBuf>>,
    io_error: RefCell<Option<(PathBuf, String)>>,
}

impl FileModules<'_> {
    fn path(&self, name: &str) -> Option<PathBuf> {
        if name == self.root_name {
            return Some(self.root.to_owned());
        }
        let nested =
            PathBuf::from(name.replace("::", "/").replace('.', "/")).with_extension("brix");
        let flat = PathBuf::from(format!("{name}.brix"));
        let parent = self.root.parent().unwrap_or_else(|| Path::new("."));
        std::iter::once(parent)
            .chain(self.package_paths.iter().map(PathBuf::as_path))
            .flat_map(|dir| [dir.join(&nested), dir.join(&flat)])
            .find(|candidate| candidate.is_file())
    }
}

impl ModuleLoader for FileModules<'_> {
    fn module_size(&self, name: &str) -> Option<usize> {
        self.path(name)?.metadata().ok()?.len().try_into().ok()
    }

    fn load_module(&self, name: &str) -> Option<String> {
        let path = self.path(name)?;
        match crate::packages::read_source_bounded(&path) {
            Ok(source) => {
                self.paths.borrow_mut().insert(name.to_string(), path);
                Some(source)
            }
            Err(error) => {
                *self.io_error.borrow_mut() = Some((path, error));
                None
            }
        }
    }
}

pub struct WorldProgram {
    pub graph: ModuleGraph,
    pub paths: BTreeMap<String, PathBuf>,
}

#[derive(serde::Serialize)]
pub struct PrunedInput {
    pub qualified_name: String,
    pub file: PathBuf,
    pub line: usize,
    pub column: usize,
}

impl WorldProgram {
    pub fn load(file: &Path, package_paths: &[PathBuf]) -> Result<Self, SourceError> {
        let root_name = file.file_stem().and_then(|s| s.to_str()).unwrap_or("root");
        let loader = FileModules {
            root: file,
            root_name,
            package_paths,
            paths: RefCell::default(),
            io_error: RefCell::default(),
        };
        let graph = ModuleGraph::load(root_name, &loader, ModuleLoaderLimits::default()).map_err(
            |error| {
                let message = error.to_string();
                let (file, line, column, code, message) = match &error {
                    ModuleLinkError::Parse {
                        module,
                        line,
                        column,
                        ..
                    } => (
                        loader.path(module).unwrap_or_else(|| file.to_owned()),
                        line.unwrap_or(1),
                        column.unwrap_or(1),
                        "parse-error",
                        message,
                    ),
                    ModuleLinkError::NotFound(module) => {
                        if let Some((path, error)) = loader.io_error.borrow_mut().take() {
                            (path, 1, 1, "source-io", error)
                        } else {
                            let (path, line, column) = loader
                                .paths
                                .borrow()
                                .values()
                                .find_map(|path| import_location(path, module))
                                .unwrap_or_else(|| (file.to_owned(), 1, 1));
                            (path, line, column, "module-not-found", message)
                        }
                    }
                    ModuleLinkError::ModuleBytesExceeded { module, .. } => (
                        loader.path(module).unwrap_or_else(|| file.to_owned()),
                        1,
                        1,
                        "module-limit",
                        message,
                    ),
                    _ => (file.to_owned(), 1, 1, "module-load", message),
                };
                SourceError {
                    file,
                    line,
                    column,
                    code,
                    message,
                }
            },
        )?;
        Ok(Self {
            graph,
            paths: loader.paths.into_inner(),
        })
    }

    pub fn link(&self) -> Result<LinkedProgram, SourceError> {
        self.graph.link_for_description().map_err(|error| {
            let message = error.to_string();
            match error {
                ModuleLinkError::InvalidHelper { module, name, .. }
                | ModuleLinkError::InvalidSchema { module, name, .. } => {
                    self.diagnostic("module-link", message, Some((&module, &name)))
                }
                ModuleLinkError::Conflict {
                    second_module,
                    name,
                    ..
                } => self.diagnostic(
                    "duplicate-declaration",
                    message,
                    Some((&second_module, &name)),
                ),
                ModuleLinkError::UnresolvedSymbol { symbol, .. }
                | ModuleLinkError::NonExportedAccess { symbol, .. } => {
                    self.reference_error("module-link", message, &symbol)
                }
                _ => self.diagnostic("module-link", message, None),
            }
        })
    }

    pub fn lower_error(
        &self,
        error: RelationalLowerError,
        declaration: Option<&str>,
    ) -> SourceError {
        let message = error.to_string();
        let qualified = match &error {
            RelationalLowerError::DuplicateRelation(name)
            | RelationalLowerError::DecideMissingEntityField { decide: name } => {
                Some(name.as_str())
            }
            RelationalLowerError::UnstratifiedNegation { relation, .. }
            | RelationalLowerError::UnsupportedNegation { relation, .. } => Some(relation.as_str()),
            RelationalLowerError::RecursiveRelationCycle { cycle } => {
                cycle.first().map(String::as_str)
            }
            RelationalLowerError::UnknownRelation(name) => {
                let name = name.rsplit("::").next().unwrap_or(name);
                if let Some((module, declared)) =
                    declaration.and_then(|qualified| qualified.rsplit_once("::"))
                {
                    if let Some(location) = self
                        .graph
                        .modules
                        .get(module)
                        .and_then(|parsed| parsed.source_map.resolve(declared, Some(name)))
                    {
                        return SourceError {
                            file: self.paths[module].clone(),
                            line: location.0,
                            column: location.1,
                            code: "unknown-relation",
                            message,
                        };
                    }
                }
                return self.reference_error("unknown-relation", message, name);
            }
            _ => None,
        };
        self.diagnostic(
            "relational-lowering",
            message,
            qualified
                .or(declaration)
                .and_then(|name| name.rsplit_once("::")),
        )
    }

    pub fn world_sources(
        &self,
        modules: &[String],
    ) -> Result<(String, BTreeMap<String, String>), SourceError> {
        let mut sources: BTreeMap<_, _> = self
            .graph
            .modules
            .iter()
            .map(|(name, module)| (name.clone(), module.source.clone()))
            .collect();
        if modules.is_empty() {
            return Ok((self.graph.root_module.clone(), sources));
        }
        let modules: std::collections::BTreeSet<_> = modules.iter().collect();
        for module in &modules {
            if !sources.contains_key(*module) {
                return Err(self.diagnostic(
                    "module-not-found",
                    format!("world module '{module}' is outside the source closure",),
                    None,
                ));
            }
        }
        let mut root = "__brix_world_scope".to_owned();
        while sources.contains_key(&root) {
            root.push('_');
        }
        let source = modules
            .into_iter()
            .map(|module| format!("use {module} for world\n"))
            .collect::<String>();
        sources.insert(root.clone(), source);
        Ok((root, sources))
    }

    pub fn pruned_inputs(
        &self,
        retained: impl IntoIterator<Item = impl ToString>,
    ) -> Vec<PrunedInput> {
        let retained: std::collections::BTreeSet<_> =
            retained.into_iter().map(|name| name.to_string()).collect();
        let mut pruned = Vec::new();
        for (module, parsed) in &self.graph.modules {
            for (item, info) in parsed.ast.items.iter().zip(&parsed.source_map.items) {
                let item = match item {
                    Item::Export(inner) => inner.as_ref(),
                    other => other,
                };
                if let Item::RelInput(input) = item {
                    let qualified_name = format!("{module}::{}", input.name);
                    if !retained.contains(&qualified_name) {
                        pruned.push(PrunedInput {
                            qualified_name,
                            file: self.paths[module].clone(),
                            line: info.span.start_line,
                            column: info.span.start_col,
                        });
                    }
                }
            }
        }
        pruned
    }

    pub fn admit(&self, program: &LinkedProgram) -> Result<(), SourceError> {
        WorldNetwork::from_program_with_collect_ordering(program, CollectOrdering::TypedKeyV1)
            .map_err(|error| {
                brix_lower::relation_dag::lower_relations_located(program)
                    .err()
                    .map(|(declaration, error)| self.lower_error(error, declaration.as_deref()))
                    .unwrap_or_else(|| self.diagnostic("world-admission", error.to_string(), None))
            })?;
        admit_named_queries_v1(program).map_err(|error| self.lower_error(error, None))?;
        Ok(())
    }

    pub fn diagnostic(
        &self,
        code: &'static str,
        message: String,
        subject: Option<(&str, &str)>,
    ) -> SourceError {
        let (module, location) = match subject {
            Some((module, name)) if self.graph.modules.contains_key(module) => (
                module,
                self.graph.modules[module].source_map.resolve(name, None),
            ),
            _ => (&*self.graph.root_module, None),
        };
        let (line, column) = location.unwrap_or((1, 1));
        SourceError {
            file: self.paths[module].clone(),
            line,
            column,
            code,
            message,
        }
    }

    fn reference_error(&self, code: &'static str, message: String, name: &str) -> SourceError {
        for (module, parsed) in &self.graph.modules {
            if let Some(found) = parsed
                .source_map
                .items
                .iter()
                .filter(|item| item.name.as_deref() != Some(name))
                .find_map(|item| item.find_ident(name))
            {
                return SourceError {
                    file: self.paths[module].clone(),
                    line: found.line,
                    column: found.col,
                    code,
                    message,
                };
            }
        }
        self.diagnostic(code, message, None)
    }
}

fn import_location(path: &Path, name: &str) -> Option<(PathBuf, usize, usize)> {
    let source = crate::packages::read_source_bounded(path).ok()?;
    let (module, map) =
        brix_syntax::parse_bounded_with_source_map(&source, brix_syntax::ParseLimits::generous())
            .ok()?;
    let span = crate::pipeline::import_span(&module, &map, name)?;
    Some((path.to_owned(), span.start_line, span.start_col))
}

pub fn is_relational_item(item: &Item) -> bool {
    match item {
        Item::UseWorld(_) | Item::RelInput(_) | Item::RelDerived(_) | Item::Query(_) => true,
        Item::Export(inner) => is_relational_item(inner),
        _ => false,
    }
}

/// Import-only entry points can live beside their modules without declaring a local relation.
pub fn is_local_import_root(file: &Path, package_paths: &[PathBuf], items: &[Item]) -> bool {
    let loader = FileModules {
        root: file,
        root_name: file
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("root"),
        package_paths,
        paths: RefCell::default(),
        io_error: RefCell::default(),
    };
    items.iter().all(|item| matches!(item, Item::Use(_)))
        && items
            .iter()
            .any(|item| matches!(item, Item::Use(name) if loader.path(name).is_some()))
}

pub(super) fn emit_error(command: &str, schema: &str, error: SourceError, json_out: bool) {
    if json_out {
        crate::json::emit_result_json(&json!({
            "schema": schema, "command": command, "ok": false, "status": "rejected",
            "diagnostics": [error.message],
            "locations": [{"file": error.file, "line": error.line, "column": error.column}],
            "errors": [error],
        }));
    } else {
        eprintln!(
            "{}:{}:{}: {}: {}",
            error.file.display(),
            error.line,
            error.column,
            error.code,
            error.message
        );
    }
}
