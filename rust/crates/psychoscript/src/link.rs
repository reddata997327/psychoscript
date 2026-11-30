//! Compile-time linking of named ES modules: relative specifier resolution, runtime modules, cycle detection,
//! evaluation ordering, and static export/import binding validation (mirroring `src/compiler/link.ts`).

use std::sync::Arc;

use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_semantic::SemanticBuilder;
use oxc_span::GetSpan;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::bytecode::{Program, SourceMeta};
use crate::compiler::{self, SharedCompile};
use crate::run::MAX_TYPESCRIPT_LEVELS;
use crate::runtime::Module;
use crate::strings::Strings;
use crate::{Diagnostic, DiagnosticKind};

/// One named source file of a linked-module program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// The module's name, used in imports, diagnostics, and stack traces (for example `"init.js"` or `"opencode:plugin"`).
    pub name: String,
    /// The module's source code.
    pub code: String,
    /// Marks this source as the host's: errors raised in it (and host calls made from it) are located at the nearest
    /// non-host frame on the stack, and it can read internal host globals and import internal host modules.
    pub host: bool,
    /// Only host sources may import this module.
    pub internal: bool,
    /// Parse this source as erasable TypeScript. [`Source::new`] and [`Source::host`] default this to `true` for
    /// `.ts` / `.mts` names and `false` otherwise; override with [`Source::typescript`].
    pub typescript: bool,
}

/// Whether a module name defaults to TypeScript mode (`.ts` or `.mts`).
pub(crate) fn is_ts_name(name: &str) -> bool {
    name.ends_with(".ts") || name.ends_with(".mts")
}

impl Source {
    /// A regular (non-host) module source. Defaults `typescript` to `true` for `.ts` / `.mts` names.
    pub fn new(name: impl Into<String>, code: impl Into<String>) -> Self {
        let name = name.into();
        let typescript = is_ts_name(&name);
        Self {
            name,
            code: code.into(),
            host: false,
            internal: false,
            typescript,
        }
    }

    /// A host-marked module source: errors inside it locate at the nearest non-host frame and it can see internal host
    /// globals and internal modules. Defaults `typescript` to `true` for `.ts` / `.mts` names.
    pub fn host(name: impl Into<String>, code: impl Into<String>) -> Self {
        let name = name.into();
        let typescript = is_ts_name(&name);
        Self {
            name,
            code: code.into(),
            host: true,
            internal: false,
            typescript,
        }
    }

    /// Restricts this module so only host-marked sources may import it.
    pub fn internal(mut self) -> Self {
        self.internal = true;
        self
    }

    /// Enables or disables erasable TypeScript mode for this source.
    pub fn typescript(mut self, enabled: bool) -> Self {
        self.typescript = enabled;
        self
    }
}

/// A multi-module program: its entry module name and its named sources.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sources {
    pub entry: String,
    pub sources: Vec<Source>,
}

impl Sources {
    pub fn new(entry: impl Into<String>, sources: impl IntoIterator<Item = Source>) -> Self {
        Self {
            entry: entry.into(),
            sources: sources.into_iter().collect(),
        }
    }
}

/// Whether `specifier` is a relative module path (`./...`, `../...`, `.`, `..`).
pub(crate) fn is_relative_specifier(specifier: &str) -> bool {
    specifier == "."
        || specifier == ".."
        || specifier.starts_with("./")
        || specifier.starts_with("../")
}

/// Resolves a relative specifier against `from`, refusing paths that climb above the root.
pub(crate) fn resolve_relative(from: &str, specifier: &str) -> Option<String> {
    let leading_slash = from.starts_with('/');
    let mut parts: Vec<&str> = from.split('/').filter(|p| !p.is_empty()).collect();
    parts.pop();
    for seg in specifier.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            parts.pop()?;
        } else {
            parts.push(seg);
        }
    }
    if parts.is_empty() {
        return None;
    }
    let joined = parts.join("/");
    Some(if leading_slash {
        format!("/{joined}")
    } else {
        joined
    })
}

/// Looks up a `Module` entry by exact specifier or `node:`-stripped name, with the name it is registered by.
pub(crate) fn lookup_module<'a>(
    specifier: &str,
    modules: &'a [(String, Module)],
) -> Option<(&'a str, &'a Module)> {
    let named = |name: &str| {
        modules
            .iter()
            .find(|(k, _)| k == name)
            .map(|(k, m)| (k.as_str(), m))
    };
    named(specifier).or_else(|| named(specifier.strip_prefix("node:")?))
}

pub(crate) enum ExportOrigin<'a> {
    Local(&'a str),
    Reexport {
        target_index: usize,
        target_name: &'a str,
    },
    HostReexport {
        specifier: &'a str,
        target_name: &'a str,
        /// Where the specifier is, for a name the host module does not have.
        offset: u32,
    },
}

pub(crate) struct LinkedModuleInfo<'a> {
    pub index: usize,
    pub name: &'a str,
    pub host: bool,
    pub is_entry: bool,
    pub typescript: bool,
    /// Source-module target index for each linked `ImportDeclaration`, keyed by `span.start`.
    pub source_imports: FxHashMap<u32, usize>,
    /// Resolved exports in deterministic order.
    pub exports: Vec<(&'a str, ExportOrigin<'a>)>,
}

#[derive(Clone, Copy)]
struct SourceEntry<'a> {
    name: &'a str,
    code: &'a str,
    host: bool,
    internal: bool,
    typescript: bool,
}

#[derive(Clone, Copy)]
enum DepTarget<'a> {
    Source(SourceEntry<'a>),
    Host(&'a str),
}

struct ParsedModule<'a> {
    entry: SourceEntry<'a>,
    is_entry: bool,
    program: oxc_ast::ast::Program<'a>,
    dep_targets: FxHashMap<u32, DepTarget<'a>>,
}

fn diag(
    kind: DiagnosticKind,
    message: String,
    module: Option<&str>,
    code: Option<&str>,
    offset: Option<u32>,
) -> Diagnostic {
    let location = match (code, offset) {
        (Some(c), Some(o)) => Some(crate::run::line_col(c, o)),
        _ => None,
    };
    let suffix = match (module, location) {
        (Some(m), Some((l, col))) => format!(" ({m}:{l}:{col})"),
        (None, Some((l, col))) => format!(" (line {l}, col {col})"),
        _ => String::new(),
    };
    Diagnostic {
        kind,
        message: format!("{message}{suffix}").into(),
        module: module.map(str::to_owned),
        location,
        suggestions: Vec::new(),
        stack: None,
    }
}

/// What a module's compile refuses, as a diagnostic: unsupported syntax with the suggestion a single source's has
/// (`run::compile_diagnostic`). What its parse, the TypeScript erasure or the linker itself (`export *`) refuses
/// has none, as in the reference.
fn compile_diag(e: compiler::CompileError, entry: &SourceEntry<'_>) -> Diagnostic {
    let unsupported = e.kind == DiagnosticKind::UnsupportedSyntax;
    let mut d = diag(
        e.kind,
        e.message,
        Some(entry.name),
        Some(entry.code),
        e.offset,
    );
    if unsupported {
        d.suggestions.push(crate::compiler::SUPPORTED_SYNTAX.into());
    }
    d
}

/// Parses, links, and compiles a multi-module program into one `Program`.
pub(crate) fn compile_linked(
    input: &Sources,
    program_typescript: bool,
    runtime_modules: &[(String, Module)],
    atoms: &mut Strings,
    max_source_bytes: usize,
) -> Result<(Program, Vec<Source>), Diagnostic> {
    // The limit of a single source (`run::compile`), on the sources of the program together.
    let bytes = input
        .sources
        .iter()
        .fold(0usize, |n, s| n.saturating_add(s.code.len()));
    if bytes > max_source_bytes {
        return Err(diag(
            DiagnosticKind::ParseError,
            format!("Program is larger than {max_source_bytes} bytes."),
            None,
            None,
            None,
        ));
    }
    // And its bound on nesting, on each source the program may be linked from, its own and the runtime's, imported
    // or not: one thread parses and compiles them all, so it has the stack the deepest of them needs.
    let own = input
        .sources
        .iter()
        .map(|s| (s.name.as_str(), s.code.as_str(), s.typescript));
    let runtime = runtime_modules.iter().filter_map(|(name, m)| match m {
        Module::Source {
            code, typescript, ..
        } => Some((
            name.as_str(),
            code.as_str(),
            typescript.unwrap_or_else(|| is_ts_name(name)),
        )),
        Module::Global { .. } => None,
    });
    let mut levels = 0;
    let mut typescript_squares = 0usize;
    for (name, code, typescript) in own.chain(runtime) {
        let typescript = typescript || program_typescript;
        let deep = crate::run::compile_levels(code, typescript).filter(|&deep| {
            if typescript {
                typescript_squares = typescript_squares.saturating_add(deep.saturating_mul(deep));
            }
            typescript_squares <= MAX_TYPESCRIPT_LEVELS * MAX_TYPESCRIPT_LEVELS
        });
        let Some(deep) = deep else {
            return Err(diag(
                DiagnosticKind::ParseError,
                format!("SyntaxError: Module \"{name}\" is nested too deeply to compile."),
                Some(name),
                None,
                None,
            ));
        };
        levels = levels.max(deep);
    }
    crate::run::on_compile_stack(levels, || {
        link(input, program_typescript, runtime_modules, atoms)
    })
    .unwrap_or_else(|e| Err(diag(e.kind, e.message, None, None, None)))
}

fn parse<'a>(
    allocator: &'a Allocator,
    entry: SourceEntry<'a>,
    is_entry: bool,
) -> Result<ParsedModule<'a>, Diagnostic> {
    compiler::parse_module(allocator, entry.code, is_entry, entry.typescript)
        .map(|program| ParsedModule {
            entry,
            is_entry,
            program,
            dep_targets: FxHashMap::default(),
        })
        .map_err(|e| {
            diag(
                e.kind,
                e.message,
                Some(entry.name),
                Some(entry.code),
                e.offset,
            )
        })
}

/// [`compile_linked`] on the stack its sources need.
fn link(
    input: &Sources,
    program_typescript: bool,
    runtime_modules: &[(String, Module)],
    atoms: &mut Strings,
) -> Result<(Program, Vec<Source>), Diagnostic> {
    let mut input_map: FxHashMap<&str, SourceEntry<'_>> = FxHashMap::default();
    for file in &input.sources {
        if input_map.contains_key(file.name.as_str()) {
            return Err(diag(
                DiagnosticKind::ParseError,
                format!("Duplicate module \"{}\".", file.name),
                None,
                None,
                None,
            ));
        }
        input_map.insert(
            file.name.as_str(),
            SourceEntry {
                name: file.name.as_str(),
                code: file.code.as_str(),
                host: file.host,
                internal: file.internal,
                typescript: file.typescript || program_typescript,
            },
        );
    }
    let Some(&entry_file) = input_map.get(input.entry.as_str()) else {
        return Err(diag(
            DiagnosticKind::ParseError,
            format!("Entry module \"{}\" not found.", input.entry),
            None,
            None,
            None,
        ));
    };

    let allocator = Allocator::default();
    // The modules being visited, the entry first, each with the statement its visit goes on from: a list, so that a
    // chain of imports takes no native stack by its length. `depth` holds where each one is in it.
    let mut visiting: Vec<(ParsedModule<'_>, usize)> =
        vec![(parse(&allocator, entry_file, true)?, 0)];
    let mut depth: FxHashMap<&str, usize> = FxHashMap::default();
    depth.insert(entry_file.name, 0);
    let mut visited: FxHashSet<&str> = FxHashSet::default();
    let mut order: Vec<ParsedModule<'_>> = Vec::new();

    while let Some((module, next)) = visiting.last_mut() {
        let entry = module.entry;
        let mut import = None;
        while let Some(stmt) = module.program.body.get(*next) {
            *next += 1;
            if entry.typescript && compiler::is_erased_stmt(stmt) {
                continue;
            }
            if let Statement::ExportAllDeclaration(d) = stmt {
                return Err(diag(
                    DiagnosticKind::UnsupportedSyntax,
                    "'export *' is not supported.".into(),
                    Some(entry.name),
                    Some(entry.code),
                    Some(d.span.start),
                ));
            }
            let (stmt_start, spec_lit) = match stmt {
                Statement::ImportDeclaration(d) => (d.span.start, &d.source),
                Statement::ExportFromDeclaration(d) => (d.span.start, &d.source),
                _ => continue,
            };
            let specifier = spec_lit.value.as_str().unwrap_or_default();
            let target = resolve_target(
                entry,
                specifier,
                spec_lit.span.start,
                program_typescript,
                &input_map,
                runtime_modules,
            )?;
            module.dep_targets.insert(stmt_start, target);
            if let DepTarget::Source(target_entry) = target
                && !visited.contains(target_entry.name)
            {
                import = Some((target_entry, spec_lit.span.start));
                break;
            }
        }
        let Some((target, offset)) = import else {
            depth.remove(entry.name);
            visited.insert(entry.name);
            order.extend(visiting.pop().map(|(module, _)| module));
            continue;
        };
        if let Some(&cycle_at) = depth.get(target.name) {
            let mut chain: Vec<&str> = visiting[cycle_at..]
                .iter()
                .map(|(m, _)| m.entry.name)
                .collect();
            chain.push(target.name);
            return Err(diag(
                DiagnosticKind::ParseError,
                format!("Circular dependency: {}.", chain.join(" -> ")),
                Some(entry.name),
                Some(entry.code),
                Some(offset),
            ));
        }
        depth.insert(target.name, visiting.len());
        visiting.push((parse(&allocator, target, false)?, 0));
    }

    let index_by_name: FxHashMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(i, m)| (m.entry.name, i))
        .collect();

    let mut shared = SharedCompile::new(atoms);
    let mut mod_protos: Vec<u32> = Vec::with_capacity(order.len());
    let mut sources_meta: Vec<SourceMeta> = Vec::with_capacity(order.len());
    let mut used_sources: Vec<Source> = Vec::with_capacity(order.len());
    let mut exported_names: Vec<FxHashSet<&str>> = Vec::with_capacity(order.len());

    for (index, parsed) in order.iter().enumerate() {
        let entry = parsed.entry;
        let semantic = SemanticBuilder::new()
            .with_check_syntax_error(true)
            .with_build_nodes(true)
            .build(&parsed.program);
        if let Some(d) = semantic.diagnostics.errors().next() {
            let e = compiler::semantic_error(entry.code, &parsed.program, d);
            return Err(diag(
                e.kind,
                e.message,
                Some(entry.name),
                Some(entry.code),
                e.offset,
            ));
        }

        let scoping = semantic.semantic.scoping();
        let root_bindings = parsed
            .program
            .scope_id
            .get()
            .map(|scope| scoping.get_bindings(scope));

        let mut source_imports: FxHashMap<u32, usize> = FxHashMap::default();
        let mut exports: Vec<(&str, ExportOrigin<'_>)> = Vec::new();
        let mut seen_exports: FxHashSet<&str> = FxHashSet::default();

        fn add_export<'a>(
            entry: SourceEntry<'_>,
            name: &'a str,
            origin: ExportOrigin<'a>,
            offset: u32,
            exports: &mut Vec<(&'a str, ExportOrigin<'a>)>,
            seen: &mut FxHashSet<&'a str>,
        ) -> Result<(), Diagnostic> {
            if !seen.insert(name) {
                return Err(diag(
                    DiagnosticKind::ParseError,
                    format!("Duplicate export \"{name}\"."),
                    Some(entry.name),
                    Some(entry.code),
                    Some(offset),
                ));
            }
            exports.push((name, origin));
            Ok(())
        }

        for stmt in &parsed.program.body {
            if entry.typescript && compiler::is_erased_stmt(stmt) {
                continue;
            }
            match stmt {
                Statement::ImportDeclaration(d) => {
                    let Some(&DepTarget::Source(target_entry)) =
                        parsed.dep_targets.get(&d.span.start)
                    else {
                        continue;
                    };
                    let target_idx = index_by_name[target_entry.name];
                    source_imports.insert(d.span.start, target_idx);
                    if let Some(specs) = &d.specifiers {
                        for spec in specs {
                            let (imported, offset) = match spec {
                                ImportDeclarationSpecifier::ImportNamespaceSpecifier(_) => {
                                    continue;
                                }
                                ImportDeclarationSpecifier::ImportDefaultSpecifier(x) => {
                                    ("default", x.span.start)
                                }
                                ImportDeclarationSpecifier::ImportSpecifier(x) => {
                                    if entry.typescript && x.import_kind.is_type() {
                                        continue;
                                    }
                                    (x.imported.name().as_str(), x.span.start)
                                }
                            };
                            if !exported_names[target_idx].contains(imported) {
                                return Err(diag(
                                    DiagnosticKind::ParseError,
                                    format!(
                                        "Module \"{}\" has no export named \"{imported}\".",
                                        target_entry.name
                                    ),
                                    Some(entry.name),
                                    Some(entry.code),
                                    Some(offset),
                                ));
                            }
                        }
                    }
                }
                Statement::ExportFromDeclaration(d) => match parsed.dep_targets[&d.span.start] {
                    DepTarget::Source(target_entry) => {
                        let target_idx = index_by_name[target_entry.name];
                        for spec in &d.specifiers {
                            if entry.typescript && spec.export_kind.is_type() {
                                continue;
                            }
                            let local = spec.local.name().as_str();
                            let exported = spec.exported.name().as_str();
                            if !exported_names[target_idx].contains(local) {
                                return Err(diag(
                                    DiagnosticKind::ParseError,
                                    format!(
                                        "Module \"{}\" has no export named \"{local}\".",
                                        target_entry.name
                                    ),
                                    Some(entry.name),
                                    Some(entry.code),
                                    Some(spec.span.start),
                                ));
                            }
                            add_export(
                                entry,
                                exported,
                                ExportOrigin::Reexport {
                                    target_index: target_idx,
                                    target_name: local,
                                },
                                spec.span.start,
                                &mut exports,
                                &mut seen_exports,
                            )?;
                        }
                    }
                    DepTarget::Host(specifier) => {
                        for spec in &d.specifiers {
                            if entry.typescript && spec.export_kind.is_type() {
                                continue;
                            }
                            add_export(
                                entry,
                                spec.exported.name().as_str(),
                                ExportOrigin::HostReexport {
                                    specifier,
                                    target_name: spec.local.name().as_str(),
                                    offset: spec.span.start,
                                },
                                spec.span.start,
                                &mut exports,
                                &mut seen_exports,
                            )?;
                        }
                    }
                },
                Statement::ExportDeclaration(d) => match &d.declaration {
                    Declaration::VariableDeclaration(v) => {
                        for dec in &v.declarations {
                            let mut names = Vec::new();
                            collect_binding_names(&dec.id, &mut names);
                            for n in names {
                                add_export(
                                    entry,
                                    n,
                                    ExportOrigin::Local(n),
                                    dec.span.start,
                                    &mut exports,
                                    &mut seen_exports,
                                )?;
                            }
                        }
                    }
                    Declaration::FunctionDeclaration(f) => {
                        if let Some(id) = &f.id {
                            let n = id.name.as_str();
                            add_export(
                                entry,
                                n,
                                ExportOrigin::Local(n),
                                f.span.start,
                                &mut exports,
                                &mut seen_exports,
                            )?;
                        }
                    }
                    Declaration::ClassDeclaration(c) => {
                        if let Some(id) = &c.id {
                            let n = id.name.as_str();
                            add_export(
                                entry,
                                n,
                                ExportOrigin::Local(n),
                                c.span.start,
                                &mut exports,
                                &mut seen_exports,
                            )?;
                        }
                    }
                    _ => {}
                },
                Statement::ExportNamedDeclaration(d) => {
                    for spec in &d.specifiers {
                        if entry.typescript && spec.export_kind.is_type() {
                            continue;
                        }
                        let local = spec.local.name().as_str();
                        let defined =
                            root_bindings
                                .and_then(|b| b.get(local))
                                .is_some_and(|&sym| {
                                    if !entry.typescript {
                                        return true;
                                    }
                                    let flags = scoping.symbol_flags(sym);
                                    !flags.contains(oxc_syntax::symbol::SymbolFlags::TypeImport)
                                        && (!flags.is_type() || flags.is_value())
                                });
                        if !defined {
                            return Err(diag(
                                DiagnosticKind::ParseError,
                                format!(
                                    "SyntaxError: Export '{local}' is not defined. Code must be plain JavaScript written as a program body."
                                ),
                                Some(entry.name),
                                Some(entry.code),
                                Some(spec.local.span().start),
                            ));
                        }
                        add_export(
                            entry,
                            spec.exported.name().as_str(),
                            ExportOrigin::Local(local),
                            spec.span.start,
                            &mut exports,
                            &mut seen_exports,
                        )?;
                    }
                }
                Statement::ExportDefaultDeclaration(d) => {
                    let local = match &d.declaration {
                        ExportDefaultDeclarationKind::FunctionDeclaration(f) => {
                            f.id.as_ref().map_or("%default", |id| id.name.as_str())
                        }
                        ExportDefaultDeclarationKind::ClassDeclaration(c) => {
                            c.id.as_ref().map_or("%default", |id| id.name.as_str())
                        }
                        _ => "%default",
                    };
                    add_export(
                        entry,
                        "default",
                        ExportOrigin::Local(local),
                        d.span.start,
                        &mut exports,
                        &mut seen_exports,
                    )?;
                }
                _ => {}
            }
        }

        let info = LinkedModuleInfo {
            index,
            name: entry.name,
            host: entry.host,
            is_entry: parsed.is_entry,
            typescript: entry.typescript,
            source_imports,
            exports,
        };
        let body_proto = compiler::compile_linked_module(
            &mut shared,
            &parsed.program,
            scoping,
            semantic.semantic.nodes(),
            &info,
        )
        .map_err(|e| compile_diag(e, &entry))?;
        mod_protos.push(body_proto);
        sources_meta.push(SourceMeta {
            name: Some(Arc::from(entry.name)),
            code: Arc::from(entry.code),
            host: entry.host,
        });
        used_sources.push(Source {
            name: entry.name.to_owned(),
            code: entry.code.to_owned(),
            host: entry.host,
            internal: false,
            typescript: entry.typescript,
        });
        exported_names.push(seen_exports);
    }

    let program = shared.finish_linked(&mod_protos, sources_meta);
    Ok((program, used_sources))
}

fn resolve_target<'a>(
    from: SourceEntry<'a>,
    specifier: &'a str,
    offset: u32,
    program_typescript: bool,
    input_map: &FxHashMap<&'a str, SourceEntry<'a>>,
    runtime_modules: &'a [(String, Module)],
) -> Result<DepTarget<'a>, Diagnostic> {
    let check_internal = |internal: bool| -> Result<(), Diagnostic> {
        if internal && !from.host {
            return Err(diag(
                DiagnosticKind::ParseError,
                format!(
                    "Cannot import internal module \"{specifier}\" from \"{}\".",
                    from.name
                ),
                Some(from.name),
                Some(from.code),
                Some(offset),
            ));
        }
        Ok(())
    };

    if is_relative_specifier(specifier) {
        // A module is known by its name, so a file named as one of the runtime's source modules is not a second
        // module of that name: a path never reaches it, or it would stand in for the runtime's module, or be it.
        let runtime_source = |name: &str| {
            runtime_modules
                .iter()
                .any(|(k, m)| k == name && matches!(m, Module::Source { .. }))
        };
        let target = resolve_relative(from.name, specifier)
            .filter(|resolved| !runtime_source(resolved))
            .and_then(|resolved| input_map.get(resolved.as_str()).copied())
            .ok_or_else(|| {
                diag(
                    DiagnosticKind::ParseError,
                    format!(
                        "Cannot resolve module \"{specifier}\" from \"{}\".",
                        from.name
                    ),
                    Some(from.name),
                    Some(from.code),
                    Some(offset),
                )
            })?;
        check_internal(target.internal)?;
        return Ok(DepTarget::Source(target));
    }

    if let Some((name, m)) = lookup_module(specifier, runtime_modules) {
        return match m {
            Module::Global { internal, .. } => {
                check_internal(*internal)?;
                Ok(DepTarget::Host(specifier))
            }
            Module::Source {
                code,
                host,
                internal,
                typescript,
            } => {
                check_internal(*internal)?;
                // The name it is registered by: `node:x` and `x` are one module, which runs once.
                Ok(DepTarget::Source(SourceEntry {
                    name,
                    code: code.as_str(),
                    host: *host,
                    internal: *internal,
                    typescript: typescript.unwrap_or_else(|| is_ts_name(specifier))
                        || program_typescript,
                }))
            }
        };
    }

    if let Some(&named) = input_map.get(specifier) {
        check_internal(named.internal)?;
        return Ok(DepTarget::Source(named));
    }

    Err(diag(
        DiagnosticKind::ParseError,
        format!(
            "Cannot resolve module \"{specifier}\" from \"{}\".",
            from.name
        ),
        Some(from.name),
        Some(from.code),
        Some(offset),
    ))
}

fn collect_binding_names<'a>(pat: &BindingPattern<'a>, out: &mut Vec<&'a str>) {
    match pat {
        BindingPattern::BindingIdentifier(id) => out.push(id.name.as_str()),
        BindingPattern::AssignmentPattern(p) => collect_binding_names(&p.left, out),
        BindingPattern::ArrayPattern(a) => {
            for el in a.elements.iter().flatten() {
                collect_binding_names(el, out);
            }
            if let Some(rest) = &a.rest {
                collect_binding_names(&rest.argument, out);
            }
        }
        BindingPattern::ObjectPattern(o) => {
            for prop in &o.properties {
                collect_binding_names(&prop.value, out);
            }
            if let Some(rest) = &o.rest {
                collect_binding_names(&rest.argument, out);
            }
        }
    }
}
