//! The runtime a host makes, the counterpart of the reference's `Runtime.make`: the host globals every run gets, its
//! modules, limits and translation, and the outcome of a run.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use std::borrow::Cow;

use crate::host::RunId;
use crate::{
    Code, Compiled, Data, Diagnostic, HostString, HostValue, Interrupted, Json, Limits, Program,
    ProgramSource, Snapshot, SnapshotError, from_bytes,
};

/// A module registered with [`Runtime::modules`]: a global alias (such as `("bun", "Bun")`) or a source module linked
/// into multi-module programs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Module {
    /// Loads a host or built-in global by name.
    Global { name: String, internal: bool },
    /// A JavaScript or TypeScript module linked at compile time into multi-module programs that import it.
    Source {
        code: String,
        host: bool,
        internal: bool,
        typescript: Option<bool>,
    },
}

impl Module {
    /// A module that loads the global `name`.
    pub fn global(name: impl Into<String>) -> Self {
        Module::Global {
            name: name.into(),
            internal: false,
        }
    }

    /// A non-host source module (defaults to TypeScript when its registered name ends in `.ts` or `.mts`, or via
    /// [`Module::typescript`]).
    pub fn source(code: impl Into<String>) -> Self {
        Module::Source {
            code: code.into(),
            host: false,
            internal: false,
            typescript: None,
        }
    }

    /// A host-marked source module: errors inside it locate at the nearest non-host frame and it can see internal host
    /// globals and internal modules.
    pub fn host_source(code: impl Into<String>) -> Self {
        Module::Source {
            code: code.into(),
            host: true,
            internal: false,
            typescript: None,
        }
    }

    /// Restricts this module so only host-marked sources may import it.
    pub fn internal(mut self) -> Self {
        match &mut self {
            Module::Global { internal, .. } | Module::Source { internal, .. } => *internal = true,
        }
        self
    }

    /// Enables or disables erasable TypeScript mode for a source module.
    pub fn typescript(mut self, enabled: bool) -> Self {
        if let Module::Source { typescript, .. } = &mut self {
            *typescript = Some(enabled);
        }
        self
    }
}

impl From<&str> for Module {
    fn from(name: &str) -> Self {
        Module::global(name)
    }
}

impl From<String> for Module {
    fn from(name: String) -> Self {
        Module::global(name)
    }
}

impl From<Cow<'_, str>> for Module {
    fn from(name: Cow<'_, str>) -> Self {
        Module::global(name.into_owned())
    }
}

/// How a run ended: its value or failure, with what it logged and its metadata.
#[derive(Clone, Debug)]
pub struct Outcome {
    /// `Ok(value)`: the program's value as JSON data, `undefined` as `null`. Its strings keep unpaired surrogates;
    /// [`Outcome::json`] gives it as a `serde_json::Value`.
    pub result: Result<Data, Diagnostic>,
    /// Non-fatal diagnostics.
    pub warnings: Vec<Diagnostic>,
    /// What the program logged, a line each, with unpaired surrogates kept; [`Outcome::log_lines`] gives `String`s.
    pub logs: Vec<HostString>,
    /// Whether `max_output_bytes` cut the retained result or logs.
    pub truncated: bool,
    /// The run's metadata as its host functions left it (see [`Run::set_metadata`]); `null` when none was set.
    pub metadata: Data,
}

impl Outcome {
    /// The result with its value as a `serde_json::Value`, U+FFFD for each unpaired surrogate.
    pub fn json(&self) -> Result<Json, Diagnostic> {
        self.result
            .as_ref()
            .map(Data::to_json)
            .map_err(Clone::clone)
    }

    /// The logs as `String`s, U+FFFD for each unpaired surrogate.
    pub fn log_lines(&self) -> Vec<String> {
        self.logs
            .iter()
            .map(|l| l.to_string_lossy().into_owned())
            .collect()
    }
}

/// The run a runtime's globals are made for, the reference's `Run`: its id, and metadata its host functions may keep
/// across a suspend. A clone is the same run.
const UNMEASURED: u64 = u64::MAX;

#[derive(Clone)]
pub struct Run {
    pub(crate) id: RunId,
    metadata: Arc<Mutex<Data>>,
    heap_bytes: Arc<AtomicU64>,
    #[cfg(feature = "gc-stats")]
    stats: Arc<Mutex<crate::HeapStats>>,
}

impl Run {
    pub(crate) fn new(id: Option<String>, metadata: Data) -> Self {
        Self {
            id: Arc::new(id.map(std::sync::OnceLock::from).unwrap_or_default()),
            metadata: Arc::new(Mutex::new(metadata)),
            heap_bytes: Arc::new(AtomicU64::new(UNMEASURED)),
            #[cfg(feature = "gc-stats")]
            stats: Arc::default(),
        }
    }

    /// The last measured reachable bytes of the run's heap, in the size model of
    /// [`Limits::max_heap_bytes`](crate::Limits::max_heap_bytes): updated whenever the heap meter measures (at
    /// allocation milestones, on the first wait for the host, as the body returns, and when the run ends). `None`
    /// before the first measurement or when the run has no `max_heap_bytes`.
    pub fn heap_bytes(&self) -> Option<u64> {
        match self.heap_bytes.load(Ordering::Relaxed) {
            UNMEASURED => None,
            bytes => Some(bytes),
        }
    }

    pub(crate) fn set_heap_bytes(&self, bytes: u64) {
        self.heap_bytes
            .store(bytes.min(UNMEASURED - 1), Ordering::Relaxed);
    }

    /// The run's heap as of its last stop for the host (`gc-stats` builds only).
    #[cfg(feature = "gc-stats")]
    #[doc(hidden)]
    pub fn heap_stats(&self) -> crate::HeapStats {
        self.stats().clone()
    }

    #[cfg(feature = "gc-stats")]
    pub(crate) fn stats(&self) -> std::sync::MutexGuard<'_, crate::HeapStats> {
        self.stats.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The run's id, the first part of its calls' keys: the one [`ProgramOptions::run_id`] gave, or a random UUID.
    pub fn id(&self) -> &str {
        self.id.get_or_init(crate::host::random_run_id)
    }

    /// The run's metadata: JSON data its host functions keep, which a saved run keeps in its state and the outcome
    /// reports. `null` until set.
    pub fn metadata(&self) -> Data {
        self.lock().clone()
    }

    pub fn set_metadata(&self, metadata: impl Into<Data>) {
        *self.lock() = metadata.into();
    }

    /// Changes the metadata in place.
    pub fn update_metadata<T>(&self, f: impl FnOnce(&mut Data) -> T) -> T {
        f(&mut self.lock())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Data> {
        self.metadata.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl std::fmt::Debug for Run {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Run")
            .field("id", &self.id.get())
            .field("metadata", &*self.lock())
            .finish()
    }
}

/// How a host call's arguments carry program values the host can't hold, the reference's `Translate`. Every host
/// function in the runtime gets its arguments this way; the run's result only takes [`TranslateFunctions::Mark`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Translate {
    pub functions: TranslateFunctions,
    pub promises: TranslatePromises,
}

/// A program function inside an argument.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TranslateFunctions {
    /// Fails the call.
    #[default]
    Error,
    /// Leaves it out, as `JSON.stringify` does: an object's key is left out, an array's item is `null`, and an
    /// argument is `undefined`.
    Drop,
    /// Puts [`HostValue::FunctionMarker`](crate::HostValue::FunctionMarker) in its place, and
    /// [`Data::FunctionMarker`] in the run's result where a function would vanish too.
    Mark,
}

/// A program promise inside an argument.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TranslatePromises {
    /// Fails the call.
    #[default]
    Error,
    /// Makes the call wait for it to settle and use its value. A rejection fails the call with its reason.
    Await,
}

/// Options for [`Runtime::compile_with`], the reference's `CompileOptions`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompileOptions {
    pub(crate) typescript: bool,
}

impl CompileOptions {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse the source as TypeScript and erase type-only syntax (annotations, `interface`, `type`, `as`,
    /// `satisfies`, `!`, generics, `import type`/`export type`, `declare`, and class member modifiers).
    /// Non-erasable syntax (`enum`, `namespace` with values, parameter properties, decorators,
    /// `import x = require`) fails with [`DiagnosticKind::UnsupportedSyntax`](crate::DiagnosticKind::UnsupportedSyntax).
    /// Defaults to `false` (plain JavaScript).
    pub fn typescript(mut self, enabled: bool) -> Self {
        self.typescript = enabled;
        self
    }
}

/// Options for one program: [`Runtime::program`], [`Runtime::execute_with`], the reference's `ProgramOptions`.
#[derive(Clone, Debug, Default)]
pub struct ProgramOptions {
    pub(crate) bindings: Vec<(HostString, Data)>,
    pub(crate) run_id: Option<String>,
    pub(crate) typescript: bool,
}

impl ProgramOptions {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read-only JSON values bound in the program's outer scope, shadowable by top-level declarations. A host
    /// global of the same name wins.
    /// They take a `serde_json::Map`, or names and [`Data`] when a string must keep an unpaired surrogate.
    pub fn bindings<K: Into<HostString>, V: Into<Data>>(
        mut self,
        bindings: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        self.bindings = bindings
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        self
    }

    /// Names this run's host calls (`<run_id>:<callId>`); a random UUID by default.
    pub fn run_id(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = Some(run_id.into());
        self
    }

    /// Parse the source as TypeScript and erase type-only syntax; see [`CompileOptions::typescript`].
    /// Ignored when running an already-[compiled](Runtime::compile_with) program.
    pub fn typescript(mut self, enabled: bool) -> Self {
        self.typescript = enabled;
        self
    }
}

type GlobalsFn = dyn Fn(&Run) -> Vec<(String, HostValue)> + Send + Sync;

/// What a runtime shares with every run it starts.
#[derive(Clone)]
pub(crate) struct Setup {
    pub globals: Option<Arc<GlobalsFn>>,
    pub internal_globals: Option<Arc<GlobalsFn>>,
    pub modules: Arc<[(String, Module)]>,
    pub limits: Limits,
    pub translate: Translate,
    pub program_lines: Option<(u32, u32)>,
    pub offload: bool,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            globals: None,
            internal_globals: None,
            modules: Arc::from([]),
            limits: Limits::default(),
            translate: Translate::default(),
            program_lines: None,
            offload: true,
        }
    }
}

impl Setup {
    /// The host globals for a run, made when it starts or resumes.
    pub(crate) fn globals_for(&self, run: &Run) -> crate::host::Globals {
        match &self.globals {
            Some(globals) => globals(run).into(),
            None => std::sync::Arc::from([]),
        }
    }

    /// The host-internal globals for a run, visible only to host-marked sources.
    pub(crate) fn internal_globals_for(&self, run: &Run) -> crate::host::Globals {
        match &self.internal_globals {
            Some(globals) => globals(run).into(),
            None => std::sync::Arc::from([]),
        }
    }
}

/// A reusable confined runtime over host globals: each run of a program is independent. Cheap to clone, and shared
/// across threads.
#[derive(Clone, Default)]
pub struct Runtime {
    setup: Arc<Setup>,
}

impl Runtime {
    /// A runtime with no host globals, no limits, and the default translation; the reference's `Runtime.make()`.
    pub fn make() -> Self {
        Self::default()
    }

    /// The globals a program reaches, made for each run when it starts and again when it resumes, so they can keep
    /// the run's own state in its metadata: [`HostFunction`](crate::HostFunction)s,
    /// [`DurableFunction`](crate::DurableFunction)s, [`Namespace`](crate::Namespace)s, and plain values of them. A
    /// host global wins over a built-in of the same name.
    pub fn globals<F, I, K, V>(mut self, globals: F) -> Self
    where
        F: Fn(&Run) -> I + Send + Sync + 'static,
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<HostValue>,
    {
        Arc::make_mut(&mut self.setup).globals = Some(Arc::new(move |run| {
            globals(run)
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect()
        }));
        self
    }

    /// Host globals visible only to host-marked sources (`Source::host`, `Module::host_source`), made for each run
    /// when it starts and again when it resumes. Non-host sources cannot see or import them.
    pub fn internal_globals<F, I, K, V>(mut self, globals: F) -> Self
    where
        F: Fn(&Run) -> I + Send + Sync + 'static,
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<HostValue>,
    {
        Arc::make_mut(&mut self.setup).internal_globals = Some(Arc::new(move |run| {
            globals(run)
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect()
        }));
        self
    }

    /// Modules provided by the runtime: global aliases (`("bun", "Bun")`, `("opencode:host", Module::global("__host").internal())`)
    /// or source modules (`("opencode:plugin", Module::host_source(code))`).
    pub fn modules<K: Into<String>, V: Into<Module>>(
        mut self,
        modules: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        Arc::make_mut(&mut self.setup).modules = modules
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect::<Vec<_>>()
            .into();
        self
    }

    /// Budgets enforced on each run. Time counts active time only, across every resume of a run.
    ///
    /// # Panics
    ///
    /// When `timeout_ms`, `max_heap_bytes`, `max_value_nodes`, `max_value_string_bytes` or `max_source_bytes` is
    /// `Some(0)`, or `max_value_depth` is `Some(0)` or more than
    /// [`MAX_VALUE_DEPTH_LIMIT`](crate::MAX_VALUE_DEPTH_LIMIT), which the reference refuses with a `RangeError`.
    pub fn limits(mut self, limits: Limits) -> Self {
        assert!(
            limits.timeout_ms != Some(0),
            "timeoutMs must be a safe integer greater than or equal to 1."
        );
        assert!(
            limits.max_heap_bytes != Some(0),
            "maxHeapBytes must be a safe integer greater than or equal to 1."
        );
        assert!(
            limits
                .max_value_depth
                .is_none_or(|d| (1..=crate::MAX_VALUE_DEPTH_LIMIT).contains(&d)),
            "maxValueDepth must be an integer from 1 to {}.",
            crate::MAX_VALUE_DEPTH_LIMIT
        );
        assert!(
            limits.max_value_nodes != Some(0),
            "maxValueNodes must be a safe integer greater than or equal to 1."
        );
        assert!(
            limits.max_value_string_bytes != Some(0),
            "maxValueStringBytes must be a safe integer greater than or equal to 1."
        );
        assert!(
            limits.max_source_bytes != Some(0),
            "maxSourceBytes must be a safe integer greater than or equal to 1."
        );
        Arc::make_mut(&mut self.setup).limits = limits;
        self
    }

    /// How host calls' arguments carry functions and promises; see [`Translate`].
    pub fn translate(mut self, translate: Translate) -> Self {
        Arc::make_mut(&mut self.setup).translate = translate;
        self
    }

    /// The lines of the source that are the program's own, `first` to `last` (1-based, inclusive); the rest is the
    /// host's code around it (a prelude, an entry call). An error raised in the host's code, or by a host function
    /// called from it, is located at the nearest frame of the program on the stack (for an asynchronous host function,
    /// as the call was made), when there is one; so is [`Call::location`](crate::Call::location). Without it every
    /// line is the program's.
    pub fn program_lines(mut self, first: u32, last: u32) -> Self {
        Arc::make_mut(&mut self.setup).program_lines = Some((first, last));
        self
    }

    /// Whether a run driven as a future ([`Runtime::execute_async`], [`Program::run_async`],
    /// [`Program::run_resumable_async`]) moves stretches of compute past 1 ms to a worker thread (`true` by default;
    /// on wasm32, yields to its executor). Set to `false` to keep the run on the thread that polls it, so its CPU time
    /// counts on that thread and no worker thread is started.
    pub fn offload(mut self, offload: bool) -> Self {
        Arc::make_mut(&mut self.setup).offload = offload;
        self
    }

    /// Parses, compiles and runs `code` on the calling thread, blocking on asynchronous host work. An interrupted
    /// run ends with an `ExecutionFailure` saying so; [`Program::run`] tells the two apart.
    pub fn execute<'c>(&self, code: impl Into<Code<'c>>) -> Outcome {
        crate::run::execute(self, code.into(), &ProgramOptions::default())
    }

    /// [`Runtime::execute`] with [`ProgramOptions`]: bindings, a run id.
    pub fn execute_with<'c>(&self, code: impl Into<Code<'c>>, options: &ProgramOptions) -> Outcome {
        crate::run::execute(self, code.into(), options)
    }

    /// Runs `code` as a future on any executor. Dropping it interrupts the run and every host call in flight; a host
    /// call can interrupt it too, and then it ends with [`Interrupted`].
    pub async fn execute_async<'c>(
        &self,
        code: impl Into<Code<'c>>,
        options: &ProgramOptions,
    ) -> Result<Outcome, Interrupted> {
        self.program(code, options).run_async().await
    }

    /// A program, from its source or [compiled](Runtime::compile), ready to run once; nothing runs until
    /// [`Program::run`] or [`Program::run_async`]. Holds a clone of this runtime, so it is `'static`.
    pub fn program<'c>(&self, code: impl Into<Code<'c>>, options: &ProgramOptions) -> Program {
        Program::new(self, code.into(), options)
    }

    /// Parses and compiles a program once (a single source string, or named [`Sources`](crate::Sources) linked at
    /// compile time), for [`Runtime::program`] and the `execute` methods to run many times without doing it again; or
    /// the diagnostic a run of it would fail with first (an empty program, a syntax error, unsupported syntax, an
    /// unknown specifier, or a cycle).
    pub fn compile<'c>(&self, code: impl Into<ProgramSource<'c>>) -> Result<Compiled, Diagnostic> {
        self.compile_with(code, &CompileOptions::default())
    }

    /// [`Runtime::compile`] with [`CompileOptions`], such as TypeScript mode.
    pub fn compile_with<'c>(
        &self,
        code: impl Into<ProgramSource<'c>>,
        options: &CompileOptions,
    ) -> Result<Compiled, Diagnostic> {
        crate::run::compile_input(
            code.into(),
            options.typescript,
            &self.setup.modules,
            self.setup.limits.source_limit(),
        )
    }

    /// A program continuing a suspended run, from its state. It keeps the limits it was saved with, and its globals
    /// are made again for the run with its saved id and metadata. Fails with a [`SnapshotError`] when the state was
    /// saved by another build, with other host globals, from a source that no longer compiles the same, or is
    /// malformed or changed since it was saved.
    pub fn resume(&self, state: &Snapshot) -> Result<Program, SnapshotError> {
        Program::resume(self, state)
    }

    /// [`Runtime::resume`] from [`to_bytes`](crate::to_bytes).
    pub fn resume_bytes(&self, bytes: &[u8]) -> Result<Program, SnapshotError> {
        let state = from_bytes(bytes)?;
        Program::resume(self, &state)
    }

    pub(crate) fn setup(&self) -> &Setup {
        &self.setup
    }
}

// A runtime is shared across threads and cheap to clone.
const _: () = {
    const fn shared<T: Clone + Send + Sync + 'static>() {}
    shared::<Runtime>()
};
