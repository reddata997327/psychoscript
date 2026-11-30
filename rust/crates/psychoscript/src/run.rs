//! Compiling a program, setting up its heap, built-ins and host globals, and copying its outcome out.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use crate::bytecode::Program;
use crate::compiler::{self, CompileError};
use crate::convert;
use crate::host::{self, RunHost};
use crate::link::{Source, Sources};
use crate::nesting;
use crate::object::{Closure, Kind, Obj, SYM_TO_STRING_TAG};
use crate::program::Running;
use crate::runtime::{Module, ProgramOptions, Run};
use crate::strings::Strings;
use crate::value::Value;
use crate::vm::Vm;
use crate::{Data, Diagnostic, DiagnosticKind, HostString, Outcome, Runtime};

/// Native stack that parsing and compiling may use per unit of [`nesting::bound`], measured with
/// `bench/examples/stack_probe.rs`, with headroom. The costliest form per unit is a chain of prefix operators: 819 B a
/// level in release builds and 12.9 KB in debug builds.
pub const COMPILE_STACK_PER_LEVEL: usize = if cfg!(debug_assertions) {
    16 << 10
} else {
    1 << 10
};
/// The native stack a run may use from where it is driven, wherever it runs: past it a call fails with a RangeError, so
/// where a program runs never changes what it can do. A run on the caller's thread assumes this much is free there.
pub const RUN_STACK_BUDGET: usize = 512 << 10;
/// Room on a thread beyond what its work is measured to need.
pub(crate) const THREAD_STACK_BASE: usize = 256 << 10;
/// The most levels, by [`nesting::bound`], a program is parsed with: a deeper one is refused unparsed. The parser
/// has no guard of its own and recurses once a level, so it takes stack, memory and time by a program's depth (1 MiB
/// of `{` took 961 MiB and 0.6 s in a release build), for a program the compiler then refuses past 2,000 levels.
/// The bound counts a level for each token of the longest item at each depth, so this is far above what a program
/// that compiles needs: of 35 minified bundles, up to 1.1 MB, the deepest was bounded at 591.
pub const MAX_COMPILE_LEVELS: usize = 1 << 16;
/// The same for TypeScript, over the TypeScript sources of a program together: the sum of the squares of their
/// levels is at most the square of this. Where a `<` may open type arguments, or a `(` after `?` an arrow function,
/// the TypeScript parser tries that reading and, when it fails, reads what follows a second time, so a chain of
/// them costs time and memory by the square of its length, which is what the bound counts: 4,000 comparisons
/// `a < b < b` (16 KB, bounded at 8,000) took 1.8 s and 1 GiB in a release build, and at this bound take 0.6 s and
/// 265 MiB. Of 4,187 TypeScript sources (48 MB), the deepest was bounded at 551.
pub const MAX_TYPESCRIPT_LEVELS: usize = 1 << 12;

/// A program compiled once to run many times: its bytecode and the strings it interned, which every run starts from
/// a copy of, so a run of it is the same as a run of its source. Cheap to clone, and shared across threads.
/// Owned source form of a running or compiled program, kept for snapshots.
#[derive(Clone)]
pub(crate) enum CompiledSource {
    Single(Arc<str>, bool),
    Linked { entry: String, sources: Vec<Source> },
}

impl CompiledSource {
    pub(crate) fn entry_code(&self) -> Arc<str> {
        match self {
            CompiledSource::Single(c, _) => c.clone(),
            CompiledSource::Linked { entry, sources } => sources
                .iter()
                .find(|s| s.name == *entry)
                .map(|s| Arc::from(s.code.as_str()))
                .unwrap_or_else(|| Arc::from("")),
        }
    }
}

#[derive(Clone)]
pub struct Compiled(Arc<CompiledProgram>);

struct CompiledProgram {
    code: Arc<str>,
    source: CompiledSource,
    program: Program,
    atoms: Strings,
}

impl Compiled {
    /// The program's entry source.
    pub fn code(&self) -> &str {
        &self.0.code
    }
}

impl std::fmt::Debug for Compiled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Compiled")
            .field("bytes", &self.0.code.len())
            .finish()
    }
}

/// Input to [`Runtime::compile`]: a single source string, or named [`Sources`](crate::Sources) linked at compile time.
#[derive(Clone, Copy, Debug)]
pub enum ProgramSource<'a> {
    Single(&'a str),
    Linked(&'a Sources),
}

impl<'a> From<&'a str> for ProgramSource<'a> {
    fn from(code: &'a str) -> Self {
        ProgramSource::Single(code)
    }
}

impl<'a> From<&'a String> for ProgramSource<'a> {
    fn from(code: &'a String) -> Self {
        ProgramSource::Single(code)
    }
}

impl<'a> From<&'a Sources> for ProgramSource<'a> {
    fn from(sources: &'a Sources) -> Self {
        ProgramSource::Linked(sources)
    }
}

/// A program to run: its source, linked sources, or the program [`Runtime::compile`] made of it.
#[derive(Clone, Copy, Debug)]
pub enum Code<'a> {
    Source(&'a str),
    Sources(&'a Sources),
    Compiled(&'a Compiled),
}

impl<'a> From<&'a str> for Code<'a> {
    fn from(code: &'a str) -> Self {
        Code::Source(code)
    }
}

impl<'a> From<&'a String> for Code<'a> {
    fn from(code: &'a String) -> Self {
        Code::Source(code)
    }
}

impl<'a> From<&'a Sources> for Code<'a> {
    fn from(sources: &'a Sources) -> Self {
        Code::Sources(sources)
    }
}

impl<'a> From<&'a Compiled> for Code<'a> {
    fn from(code: &'a Compiled) -> Self {
        Code::Compiled(code)
    }
}

/// Parses and compiles a program (single source or linked sources), or the diagnostic a run of it would fail with.
pub fn compile_input(
    input: ProgramSource<'_>,
    typescript: bool,
    modules: &[(String, Module)],
    max_source_bytes: usize,
) -> Result<Compiled, Diagnostic> {
    let mut atoms = Strings::fresh();
    match input {
        ProgramSource::Single(code) => {
            let program = compile(code, typescript, &mut atoms, max_source_bytes)
                .map_err(|e| compile_diagnostic(code, e))?;
            let code_arc: Arc<str> = Arc::from(code);
            Ok(Compiled(Arc::new(CompiledProgram {
                code: code_arc.clone(),
                source: CompiledSource::Single(code_arc, typescript),
                program,
                atoms,
            })))
        }
        ProgramSource::Linked(sources) => {
            let (program, used) = crate::link::compile_linked(
                sources,
                typescript,
                modules,
                &mut atoms,
                max_source_bytes,
            )?;
            let compiled_source = CompiledSource::Linked {
                entry: sources.entry.clone(),
                sources: used,
            };
            let code_arc = compiled_source.entry_code();
            Ok(Compiled(Arc::new(CompiledProgram {
                code: code_arc,
                source: compiled_source,
                program,
                atoms,
            })))
        }
    }
}

fn compile_diagnostic(code: &str, e: CompileError) -> Diagnostic {
    let location = e.offset.map(|o| line_col(code, o));
    let message = format!("{}{}", e.message, suffix(None, location));
    let suggestions = if e.kind == DiagnosticKind::UnsupportedSyntax {
        vec![crate::compiler::SUPPORTED_SYNTAX.into()]
    } else {
        Vec::new()
    };
    Diagnostic {
        kind: e.kind,
        message: message.into(),
        module: None,
        location,
        suggestions,
        stack: None,
    }
}

pub fn execute(rt: &Runtime, code: Code<'_>, options: &ProgramOptions) -> Outcome {
    let run = AssertUnwindSafe(|| settled(rt.program(code, options).run()));
    std::panic::catch_unwind(run).unwrap_or_else(|_| internal_error())
}

/// Compiles on the caller's thread when the program's syntax is shallow enough to compile within the run's stack
/// budget, whatever its length; a deeper one compiles on a thread with the stack its nesting needs. Running needs no
/// more native stack for deep syntax, so only compiling moves.
pub fn compile(
    code: &str,
    typescript: bool,
    atoms: &mut Strings,
    max_source_bytes: usize,
) -> Result<Program, CompileError> {
    if code.len() > max_source_bytes {
        return Err(CompileError {
            kind: DiagnosticKind::ParseError,
            message: format!("Program is larger than {max_source_bytes} bytes."),
            offset: None,
        });
    }
    // A program nests no deeper than it has bytes, so a short one needs no scan to know it fits.
    let short = code.len().saturating_mul(COMPILE_STACK_PER_LEVEL) <= RUN_STACK_BUDGET;
    let levels = match short {
        true => code.len(),
        false => compile_levels(code, typescript).ok_or_else(|| CompileError {
            kind: DiagnosticKind::ParseError,
            message: "SyntaxError: Program is nested too deeply to compile.".into(),
            offset: None,
        })?,
    };
    on_compile_stack(levels, || compiler::compile(code, typescript, atoms))?
}

/// The levels of nesting a source is parsed and compiled with, by [`nesting::bound`], or `None` for one bounded
/// past [`MAX_COMPILE_LEVELS`] ([`MAX_TYPESCRIPT_LEVELS`] as TypeScript), which is refused unparsed. Every source
/// goes through here before it is parsed: a program's own, each source of a linked program, and the source modules
/// of its runtime.
pub(crate) fn compile_levels(code: &str, typescript: bool) -> Option<usize> {
    let most = match typescript {
        true => MAX_TYPESCRIPT_LEVELS,
        false => MAX_COMPILE_LEVELS,
    };
    Some(nesting::bound(code, typescript)).filter(|&levels| levels <= most)
}

/// Runs a compile of sources nested no deeper than `levels`: on the caller's thread when that fits in the run's
/// stack budget, else on a thread with the stack it needs.
pub(crate) fn on_compile_stack<T: Send>(
    levels: usize,
    compile: impl FnOnce() -> T + Send,
) -> Result<T, CompileError> {
    let need = levels.saturating_mul(COMPILE_STACK_PER_LEVEL);
    if need <= RUN_STACK_BUDGET {
        return Ok(compile());
    }
    std::thread::scope(|s| {
        let thread = std::thread::Builder::new()
            .stack_size(need.saturating_add(THREAD_STACK_BASE))
            .spawn_scoped(s, compile)
            .map_err(|_| CompileError {
                kind: DiagnosticKind::ExecutionFailure,
                message:
                    "The program is nested too deeply to compile: no thread with enough stack."
                        .into(),
                offset: None,
            })?;
        Ok(thread
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
    })
}

/// The outcome of a run, or for an interrupted one, an `ExecutionFailure` that says so.
fn settled(run: Result<Outcome, crate::Interrupted>) -> Outcome {
    run.unwrap_or_else(|i| failed(diagnostic(DiagnosticKind::ExecutionFailure, i.to_string())))
}

/// A defect in the interpreter, reported instead of unwinding into the host.
fn internal_error() -> Outcome {
    failed(Diagnostic {
        kind: DiagnosticKind::ExecutionFailure,
        message: "Internal interpreter error.".into(),
        module: None,
        location: None,
        suggestions: Vec::new(),
        stack: None,
    })
}

fn failed(error: Diagnostic) -> Outcome {
    Outcome {
        result: Err(error),
        warnings: Vec::new(),
        logs: Vec::new(),
        truncated: false,
        metadata: Data::Null,
    }
}

/// Compiles a program and sets up its run, or the outcome when it does not compile.
pub fn start(
    rt: &Runtime,
    code: Code<'_>,
    options: &ProgramOptions,
) -> Result<Box<Running>, Box<Outcome>> {
    let setup = rt.setup();
    let (code, compiled_source, mut program, atoms) = match code {
        Code::Compiled(c) => (
            c.0.code.clone(),
            c.0.source.clone(),
            c.0.program.clone(),
            c.0.atoms.clone(),
        ),
        Code::Source(code) => {
            let mut atoms = Strings::fresh();
            match compile(
                code,
                options.typescript,
                &mut atoms,
                setup.limits.source_limit(),
            ) {
                Ok(p) => {
                    let arc: Arc<str> = Arc::from(code);
                    (
                        arc.clone(),
                        CompiledSource::Single(arc, options.typescript),
                        p,
                        atoms,
                    )
                }
                Err(e) => return Err(Box::new(failed(compile_diagnostic(code, e)))),
            }
        }
        Code::Sources(sources) => {
            let mut atoms = Strings::fresh();
            match crate::link::compile_linked(
                sources,
                options.typescript,
                &setup.modules,
                &mut atoms,
                setup.limits.source_limit(),
            ) {
                Ok((p, used)) => {
                    let cs = CompiledSource::Linked {
                        entry: sources.entry.clone(),
                        sources: used,
                    };
                    (cs.entry_code(), cs, p, atoms)
                }
                Err(e) => return Err(Box::new(failed(e))),
            }
        }
    };
    let run = Run::new(options.run_id.clone(), Data::Null);
    let globals = setup.globals_for(&run);
    let internal_globals = setup.internal_globals_for(&run);
    let host = RunHost::new(
        globals,
        internal_globals,
        setup.modules.clone(),
        setup.translate,
        run,
    );
    let mut vm = Vm::new(host, setup.limits, atoms);
    vm.start_cpu_meter();
    vm.setup();
    crate::builtins::ensure_program(&mut vm, &program);
    host::install(
        &mut vm,
        &program.globals,
        program.sources.iter().any(|s| s.host),
    );
    vm.load_bigints(&mut program);
    vm.snapshot_base = crate::snapshot::Base::of(&vm);
    vm.start_heap_meter(false);
    for (k, v) in &options.bindings {
        // Host globals of the same name win, as in the reference.
        if k.as_str().is_some_and(|k| host::has_host_global(&vm, k)) {
            continue;
        }
        let val = convert::from_data(&mut vm, v);
        let a = vm.atoms.intern(&k.to_run_text());
        vm.global_map.insert(a, val);
    }
    vm.code = code.clone();
    vm.program = setup.program_lines.map(|lines| program_range(&code, lines));
    vm.load(program);
    Ok(Box::new(Running::new(vm, compiled_source)))
}

/// A fresh run for a saved program: compiled and set up with the saved limits and no bindings, ready to be filled in.
pub struct Resumed {
    pub running: Box<Running>,
    pub bytecode: String,
}

pub fn start_for_resume(
    rt: &Runtime,
    restored: crate::snapshot::Restored,
) -> Result<Resumed, crate::snapshot::SnapshotError> {
    let setup = rt.setup();
    let mut atoms = Strings::fresh();
    // The run that saved the state accepted its source: it compiles again whatever its size.
    let (code, compiled_source, mut program) = match restored.source {
        crate::snapshot::RestoredSource::Single(code, typescript) => {
            let program = compile(&code, typescript, &mut atoms, code.len()).map_err(|_| {
                crate::snapshot::SnapshotError::new(
                    "Source main does not compile in this build, so it can't resume.",
                )
            })?;
            let arc: Arc<str> = Arc::from(code);
            (
                arc.clone(),
                CompiledSource::Single(arc, typescript),
                program,
            )
        }
        crate::snapshot::RestoredSource::Linked { entry, sources } => {
            let input = Sources {
                entry: entry.clone(),
                sources,
            };
            let (program, used) =
                crate::link::compile_linked(&input, false, &setup.modules, &mut atoms, usize::MAX)
                    .map_err(|e| {
                        crate::snapshot::SnapshotError::new(format!(
                            "A saved module no longer compiles in this build: {}",
                            e.message_lossy()
                        ))
                    })?;
            let cs = CompiledSource::Linked {
                entry,
                sources: used,
            };
            (cs.entry_code(), cs, program)
        }
    };
    let bytecode = crate::snapshot::bytecode_hash(&program);
    let run = Run::new(restored.run_id, restored.metadata);
    let globals = setup.globals_for(&run);
    let internal_globals = setup.internal_globals_for(&run);
    if crate::snapshot::hosts_id(&globals, &internal_globals) != restored.hosts {
        return Err(crate::snapshot::SnapshotError::new(
            "This state was saved by a runtime with other host globals; resume it with the same ones.",
        ));
    }
    let host = RunHost::new(
        globals,
        internal_globals,
        setup.modules.clone(),
        setup.translate,
        run,
    );
    let mut vm = Vm::new(host, restored.limits, atoms);
    vm.start_cpu_meter();
    vm.setup();
    crate::builtins::ensure_program(&mut vm, &program);
    host::install(
        &mut vm,
        &program.globals,
        program.sources.iter().any(|s| s.host),
    );
    vm.load_bigints(&mut program);
    vm.snapshot_base = crate::snapshot::Base::of(&vm);
    vm.start_heap_meter(true);
    vm.code = code.clone();
    vm.program = setup.program_lines.map(|lines| program_range(&code, lines));
    vm.load(program);
    Ok(Resumed {
        running: Box::new(Running::new(vm, compiled_source)),
        bytecode,
    })
}

/// The outcome reported for an interrupted run, to a suspend that asks after it.
pub fn failed_interrupted() -> Outcome {
    failed(diagnostic(
        DiagnosticKind::ExecutionFailure,
        crate::Interrupted.to_string(),
    ))
}

/// What `Program::run` reports for a run a suspender stopped.
pub fn failed_suspended() -> Outcome {
    failed(diagnostic(
        DiagnosticKind::ExecutionFailure,
        "The run was suspended; run it with run_resumable to get its state.".into(),
    ))
}

/// Runs the program's body to its first suspension.
pub fn call_main(vm: &mut Vm) {
    let proto = vm.protos[0].clone();
    let fp = vm.realm.function_proto;
    let main = Value::Obj(vm.alloc(Obj::new(
        Some(fp),
        Kind::Closure(Box::new(Closure {
            proto,
            upvals: Arc::from(Vec::new()),
            this: Value::Undef,
            home: Value::Undef,
            fields: Value::Undef,
        })),
    )));
    let args: Vec<Value> = if vm.module_count > 0 {
        let count = vm.module_count as usize;
        let tag = vm.static_str("Module");
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            let ns = vm.alloc(Obj::new(None, Kind::Ordinary));
            vm.heap[ns as usize]
                .props
                .push_new(SYM_TO_STRING_TAG, tag, 0);
            items.push(Value::Obj(ns));
        }
        let ap = vm.realm.array_proto;
        let arr = vm.alloc(Obj::new(Some(ap), Kind::Array(items)));
        vec![Value::Obj(arr)]
    } else {
        Vec::new()
    };
    vm.resumable_run = true;
    vm.start_handover_fuel();
    let r = vm.call(&main, Value::Undef, &args);
    vm.resumable_run = false;
    if let Err(e) = r
        && vm.outcome.is_none()
    {
        vm.outcome = Some(Err(e));
    }
}

/// The outcome of a run that ended: host work it left running is interrupted, then the result is copied out.
pub fn finish(r: Running) -> Outcome {
    let Running { mut vm, .. } = r;
    vm.host.tasks.clear();
    let vm = &mut vm;
    if vm.outcome.is_some() {
        vm.heap_final();
    }
    let result = match (vm.fatal.clone(), vm.outcome.take()) {
        (Some(f), _) => Err(fatal_diagnostic(vm, &f)),
        (None, Some(Ok(v))) => match vm.result_json.take() {
            Some(j) => Ok(Data::from_run_json(j)),
            None => match convert::to_json(vm, &v) {
                Ok(j) => Ok(Data::from_run_json(j)),
                Err(e) => Err(diagnose(vm, &e)),
            },
        },
        (None, Some(Err(e))) => Err(diagnose(vm, &e)),
        (None, None) => Err(diagnostic(
            DiagnosticKind::ExecutionFailure,
            "The program did not finish.".into(),
        )),
    };
    let result = match (vm.fatal.clone(), result) {
        (Some(f), Ok(_)) => Err(fatal_diagnostic(vm, &f)),
        (_, r) => r,
    };
    let warnings = if result.is_ok() {
        warnings(vm)
    } else {
        Vec::new()
    };
    let logs = std::mem::take(&mut vm.logs)
        .iter()
        .map(|l| HostString::from_run_text(l))
        .collect();
    let metadata = vm.host.run.metadata();
    bound_output(
        Outcome {
            result,
            warnings,
            logs,
            truncated: false,
            metadata,
        },
        vm.limits.max_output_bytes,
    )
}

/// Rejections nothing handled, in promise creation order, once completed host calls have settled their promises.
fn warnings(vm: &mut Vm) -> Vec<Diagnostic> {
    while let Some((p, s)) = vm.inbox.pop_front() {
        if !matches!(s, host::Settlement::Interrupted) {
            host::settle(vm, p, s);
        }
    }
    let mut unhandled = std::mem::take(&mut vm.host.unhandled);
    unhandled.sort_by_key(|(p, _)| *p);
    unhandled
        .into_iter()
        .map(|(_, reason)| {
            diagnose_with(
                vm,
                &reason,
                "Unhandled rejection from an un-awaited promise: ",
            )
        })
        .collect()
}

/// The JSON text a diagnostic crosses the reference's boundary as, for the output budget.
fn diagnostic_json(d: &Diagnostic) -> String {
    let mut fields = vec![
        (HostString::from("kind"), Data::String(d.kind.name().into())),
        (HostString::from("message"), Data::String(d.message.clone())),
    ];
    if let Some((line, column)) = d.location {
        let loc = match &d.module {
            Some(m) => serde_json::json!({ "module": m, "line": line, "column": column }),
            None => serde_json::json!({ "line": line, "column": column }),
        };
        fields.push(("location".into(), Data::from(loc)));
    }
    if !d.suggestions.is_empty() {
        fields.push((
            "suggestions".into(),
            Data::Array(d.suggestions.iter().cloned().map(Data::String).collect()),
        ));
    }
    Data::Object(fields).to_json_string()
}

/// A diagnostic whose message is a run's text (see `strings`), which keeps unpaired surrogates.
fn diagnostic(kind: DiagnosticKind, message: String) -> Diagnostic {
    Diagnostic {
        kind,
        message: HostString::from_run_text(&message),
        module: None,
        location: None,
        suggestions: Vec::new(),
        stack: None,
    }
}

/// A diagnostic for an uncatchable stop (timeout, slice, heap cap, or interruption).
fn fatal_diagnostic(vm: &Vm, f: &crate::vm::Fatal) -> Diagnostic {
    let (module, location) = match f.site {
        Some((source, offset)) => (
            vm.source_name(source).map(str::to_owned),
            Some(line_col(vm.source_code(source), offset)),
        ),
        None => (None, None),
    };
    Diagnostic {
        kind: f.kind.clone(),
        message: HostString::from_run_text(&f.message),
        module,
        location,
        suggestions: Vec::new(),
        stack: f
            .stack
            .as_deref()
            .map(|s| Box::new(HostString::from_run_text(s))),
    }
}

/// The diagnostic for an uncaught value.
fn diagnose(vm: &mut Vm, e: &Value) -> Diagnostic {
    diagnose_with(vm, e, "")
}

/// The diagnostic for an uncaught value, its message after `prefix`.
fn diagnose_with(vm: &mut Vm, e: &Value, prefix: &str) -> Diagnostic {
    let (kind, message, module, location, suggestions) = diagnose_text(vm, e);
    let stack = error_stack(vm, e).map(Box::new);
    Diagnostic {
        kind,
        message: HostString::from_run_text(&format!("{prefix}{message}")),
        module,
        location,
        suggestions,
        stack,
    }
}

/// The `    at ...` lines of an uncaught `Error`'s `stack`, when it has any.
fn error_stack(vm: &mut Vm, e: &Value) -> Option<HostString> {
    let Value::Obj(id) = *e else { return None };
    if !matches!(vm.heap[id as usize].kind, Kind::Error(_)) {
        return None;
    }
    let sk = vm.names.stack;
    let i = vm.heap[id as usize].props.find(sk)?;
    let p = &vm.heap[id as usize].props.items[i];
    let Value::Str(s) = p.value() else {
        return None;
    };
    let raw = vm.text(s);
    let text = if p.flags & crate::object::PENDING_STACK != 0 {
        raw.trim_start_matches('\n')
    } else if let Some(at) = raw.find("\n    at ") {
        &raw[at + 1..]
    } else {
        ""
    };
    (!text.is_empty()).then(|| HostString::from_run_text(text))
}

/// An uncaught value's kind, message as a run's text, module, location and suggestions.
type Diagnosed = (
    DiagnosticKind,
    String,
    Option<String>,
    Option<(u32, u32)>,
    Vec<HostString>,
);

fn diagnose_text(vm: &mut Vm, e: &Value) -> Diagnosed {
    if let Value::Obj(id) = e
        && let Kind::Error(failure) = &vm.heap[*id as usize].kind
    {
        let id = *id;
        if let Some(f) = failure.clone() {
            let (module, location) = match f.offset {
                Some(o) => {
                    let code = vm.source_code(f.source);
                    let module = vm.source_name(f.source).map(str::to_owned);
                    (module, Some(line_col(code, o)))
                }
                None => (None, None),
            };
            let message = match f.kind {
                _ if f.host => f.message.clone(),
                DiagnosticKind::ExecutionFailure
                | DiagnosticKind::InvalidDataValue
                | DiagnosticKind::UnsupportedSyntax => {
                    let (name, _) = convert::error_parts(vm, id);
                    format!(
                        "{name}: {}{}",
                        f.message,
                        suffix(module.as_deref(), location)
                    )
                }
                _ => f.message.clone(),
            };
            let suggestions = vm.host.suggestions.get(&id).cloned().unwrap_or_default();
            return (f.kind, message, module, location, suggestions);
        }
        let message = convert::error_to_string(vm, id);
        return (
            DiagnosticKind::ExecutionFailure,
            message,
            None,
            None,
            Vec::new(),
        );
    }
    // As the reference does, a thrown value's internals never show through a failure.
    let text = if convert::holds_runtime_reference(vm, e) {
        "a non-data value".to_owned()
    } else {
        convert::format_value(vm, e)
    };
    (
        DiagnosticKind::ExecutionFailure,
        format!("Uncaught: {text}"),
        None,
        None,
        Vec::new(),
    )
}

fn suffix(module: Option<&str>, location: Option<(u32, u32)>) -> String {
    match (module, location) {
        (Some(m), Some((line, col))) => format!(" ({m}:{line}:{col})"),
        (None, Some((line, col))) => format!(" (line {line}, col {col})"),
        _ => String::new(),
    }
}

/// The byte offsets `[start, end)` of 1-based lines `first` to `last` (inclusive) of `code`.
fn program_range(code: &str, (first, last): (u32, u32)) -> (u32, u32) {
    let start_of = |line: u32| -> usize {
        if line <= 1 {
            return 0;
        }
        code.match_indices('\n')
            .nth(line as usize - 2)
            .map_or(code.len(), |(i, _)| i + 1)
    };
    (
        start_of(first) as u32,
        start_of(last.saturating_add(1)) as u32,
    )
}

/// 1-based line and column (in UTF-16 units) of a byte offset.
pub(crate) fn line_col(code: &str, offset: u32) -> (u32, u32) {
    let offset = (offset as usize).min(code.len());
    let before = code.get(..offset).unwrap_or(code);
    let line = before.matches('\n').count() as u32 + 1;
    let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let col = before[line_start..].encode_utf16().count() as u32 + 1;
    (line, col)
}

/// `line_col` of each of `offsets`, in one pass over the source.
pub(crate) fn line_cols(code: &str, offsets: &[u32]) -> Vec<(u32, u32)> {
    let mut order: Vec<usize> = (0..offsets.len()).collect();
    order.sort_unstable_by_key(|&i| offsets[i]);
    let mut out = vec![(1, 1); offsets.len()];
    let (mut at, mut line, mut line_start) = (0, 1, 0);
    for i in order {
        let offset = (offsets[i] as usize).min(code.len());
        let Some(part) = code.get(at..offset) else {
            out[i] = line_col(code, offsets[i]);
            continue;
        };
        line += part.matches('\n').count() as u32;
        if let Some(newline) = part.rfind('\n') {
            line_start = at + newline + 1;
        }
        at = offset;
        out[i] = (
            line,
            code[line_start..offset].encode_utf16().count() as u32 + 1,
        );
    }
    out
}

/// Keeps the result and logs within `max_output_bytes`, the way the reference does.
fn bound_output(mut outcome: Outcome, max: Option<usize>) -> Outcome {
    let Some(max) = max else { return outcome };
    let mut value_bytes = 0;
    if let Ok(v) = &outcome.result {
        let text = v.to_json_string();
        value_bytes = text.len();
        if value_bytes > max {
            let mut cut = max;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            outcome.result = Ok(Data::String(HostString::from(format!(
                "{} [result truncated: {value_bytes} bytes exceeds the {max}-byte output limit; return a smaller value]",
                &text[..cut]
            ))));
            outcome.truncated = true;
        }
    }
    // Warnings have a budget of their own, so result data cannot starve them.
    let mut used = 0;
    let fit = outcome
        .warnings
        .iter()
        .take_while(|w| {
            used += diagnostic_json(w).len() + 1;
            used <= max
        })
        .count();
    if fit < outcome.warnings.len() {
        let omitted = outcome.warnings.len() - fit;
        outcome.warnings.truncate(fit);
        outcome.warnings.push(diagnostic(
            DiagnosticKind::Truncated,
            format!("{omitted} additional warnings omitted by the output limit."),
        ));
        outcome.truncated = true;
    }
    let budget = max.saturating_sub(value_bytes.min(max));
    let mut used = 0;
    let mut kept = 0;
    for line in &outcome.logs {
        // As UTF-8, an unpaired surrogate takes U+FFFD's three bytes.
        used += line.to_string_lossy().len() + 1;
        if used > budget {
            break;
        }
        kept += 1;
    }
    if kept < outcome.logs.len() {
        let total = outcome.logs.len();
        outcome.logs.truncate(kept);
        outcome
            .logs
            .push(format!("[logs truncated: showing {kept} of {total} lines]").into());
        outcome.truncated = true;
    }
    outcome
}

// A compiled program is shared by runs on any thread.
const _: () = {
    const fn shared<T: Send + Sync>() {}
    shared::<Compiled>()
};
