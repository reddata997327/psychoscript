//! What a run ends with besides its value: diagnostics and their kinds, the limits it runs under, and its
//! interruption.

use std::fmt;

#[derive(Clone, Copy, Debug, Default)]
pub struct Limits {
    pub timeout_ms: Option<u64>,
    pub max_output_bytes: Option<usize>,
    /// The most UTF-16 code units (a string's `length`) the pattern of a regular expression may have: a longer one is
    /// refused with a `SyntaxError` where the program makes it. `None` (the default) is
    /// [`DEFAULT_MAX_REGEX_PATTERN_LENGTH`](crate::DEFAULT_MAX_REGEX_PATTERN_LENGTH) (64 KiB) for a run with
    /// `timeout_ms` or `slice_ms`, and no cap of this kind for a run without. A pattern is parsed under the time
    /// limits, but what follows the parse can't be interrupted and takes time by the pattern's length: 26 ms at
    /// 64 KiB, 0.7 s at the 1 MiB every pattern is held to.
    pub max_regex_pattern_length: Option<usize>,
    /// The most bytes the run's heap may hold: everything it can still reach, in the size model the reference
    /// shares (see `heap.rs`), not the process's memory. A run over it stops with `MemoryLimitExceeded`.
    pub max_heap_bytes: Option<u64>,
    /// The deepest nesting a value may have where it crosses between the program and the host: the result, a host
    /// call's arguments and what it returns. `JSON.stringify` copies to the same depth. `None` is 32; at most
    /// [`MAX_VALUE_DEPTH_LIMIT`](crate::MAX_VALUE_DEPTH_LIMIT), as the copies recurse on the native stack once a
    /// level. A value nested deeper fails with a `TypeError` (a `RangeError` for the result and `JSON.stringify`).
    pub max_value_depth: Option<usize>,
    /// The most values (primitives, containers, and each element, property value or collection entry) that may cross
    /// between the program and the host in one host call's arguments, one host call's result, or the program's result.
    /// Over it, the call fails with a `RangeError` before copying past the bound. `None` (the default) is no limit.
    pub max_value_nodes: Option<usize>,
    /// The most bytes of strings (UTF-8 for well-formed strings, UTF-16 bytes for lone surrogates; keys and values
    /// alike) and of `Uint8Array` and `Buffer` contents, counted together, that may cross between the program and the
    /// host in one host call's arguments, one host call's result, or the program's result. Over it, the call fails
    /// with a `RangeError` before copying the string or the bytes. A byte array counts at each place the value holds
    /// it, as it is copied; the other typed arrays are lent to the host, not copied, and count nothing. `None` (the
    /// default) is no limit.
    pub max_value_string_bytes: Option<usize>,
    /// The most bytes of source code [`Runtime::compile`](crate::Runtime::compile) and
    /// [`Runtime::execute`](crate::Runtime::execute) accept, counted over all of a linked program's
    /// [`Sources`](crate::Sources) together; `None` (the default) is
    /// [`DEFAULT_MAX_SOURCE_BYTES`](crate::DEFAULT_MAX_SOURCE_BYTES) (256 KiB). It bounds what compiling can cost:
    /// the parser recurses once a level of syntax, a source nests no deeper than it has bytes, and the stack for it is
    /// made to fit. A source nested past 65,536 levels (4,096 as TypeScript) is refused before it is parsed, whatever
    /// this is.
    pub max_source_bytes: Option<usize>,
    /// What `timeout_ms` and `slice_ms` count; [`Clock::Wall`] by default.
    pub clock: Clock,
    /// The longest a run may compute without awaiting the host: from its start or resume, or from when a host call it
    /// awaited delivers its outcome, to the next. Promise jobs don't end it, and synchronous host calls in between don't
    /// count. A run past it stops with [`DiagnosticKind::SliceExceeded`]. Under [`Clock::ThreadCpu`] a stretch's CPU
    /// time is measured once it has run a sixteenth of the slice, so it may run up to that much past it, and its host
    /// calls are left out as for the timeout: with them, it may use ten times the slice. `None` (the default) is no
    /// limit.
    pub slice_ms: Option<u64>,
}

impl Limits {
    pub(crate) fn source_limit(&self) -> usize {
        self.max_source_bytes
            .unwrap_or(crate::DEFAULT_MAX_SOURCE_BYTES)
    }
}

/// What a run's `timeout_ms` and `slice_ms` count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Clock {
    /// Wall-clock time while the run is active, across resumes.
    #[default]
    Wall,
    /// The CPU time of the threads while they run the program, across resumes: a loaded machine, which keeps a thread
    /// waiting for a core, never times a program out. Host work isn't counted. Synchronous host calls are left out by
    /// their wall-clock duration, which can only count too little: one that sleeps or waits for a core is left out in
    /// full, and can take the program's CPU time around it along. So the CPU time with host calls may reach ten times
    /// the timeout. Waiting on host calls uses no CPU time, so waits count on the wall clock, up to ten times the
    /// timeout. Either also ends the run. Where a platform has no thread CPU clock (wasm), it is the wall clock.
    ThreadCpu,
}

/// A diagnostic's kind: the language's own, or one a host function's failure names ([`Failure`](crate::Failure)),
/// the reference's `DiagnosticKind` string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiagnosticKind {
    ParseError,
    UnsupportedSyntax,
    InvalidDataValue,
    TimeoutExceeded,
    /// The run computed longer than `slice_ms` without awaiting the host.
    SliceExceeded,
    /// The run's reachable heap went over `max_heap_bytes`.
    MemoryLimitExceeded,
    ExecutionFailure,
    /// Warning only: additional warnings were omitted by `max_output_bytes`.
    Truncated,
    /// A kind a host failure names.
    Host(Box<str>),
}

impl DiagnosticKind {
    /// The reference's name for the kind, such as `"ExecutionFailure"`.
    pub fn name(&self) -> &str {
        match self {
            DiagnosticKind::ParseError => "ParseError",
            DiagnosticKind::UnsupportedSyntax => "UnsupportedSyntax",
            DiagnosticKind::InvalidDataValue => "InvalidDataValue",
            DiagnosticKind::TimeoutExceeded => "TimeoutExceeded",
            DiagnosticKind::SliceExceeded => "SliceExceeded",
            DiagnosticKind::MemoryLimitExceeded => "MemoryLimitExceeded",
            DiagnosticKind::ExecutionFailure => "ExecutionFailure",
            DiagnosticKind::Truncated => "Truncated",
            DiagnosticKind::Host(name) => name,
        }
    }

    /// The kind a name gives: the language's own kind by that name, or a host kind.
    pub fn named(name: &str) -> Self {
        match name {
            "ParseError" => DiagnosticKind::ParseError,
            "UnsupportedSyntax" => DiagnosticKind::UnsupportedSyntax,
            "InvalidDataValue" => DiagnosticKind::InvalidDataValue,
            "TimeoutExceeded" => DiagnosticKind::TimeoutExceeded,
            "SliceExceeded" => DiagnosticKind::SliceExceeded,
            "MemoryLimitExceeded" => DiagnosticKind::MemoryLimitExceeded,
            "ExecutionFailure" => DiagnosticKind::ExecutionFailure,
            "Truncated" => DiagnosticKind::Truncated,
            other => DiagnosticKind::Host(other.into()),
        }
    }
}

impl fmt::Display for DiagnosticKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A program's failure or warning. Its message and suggestions keep the program's text exactly, unpaired surrogates
/// included ([`HostString`](crate::HostString)); [`Diagnostic::message_lossy`] gives a Rust `String`.
#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub kind: DiagnosticKind,
    pub message: crate::HostString,
    /// The module name for a linked-module diagnostic, or `None` for a single-source program.
    pub module: Option<String>,
    /// 1-based line and column in the program source, when known.
    pub location: Option<(u32, u32)>,
    /// What the model could do about it, as a host failure gives them.
    pub suggestions: Vec<crate::HostString>,
    /// Call frames where the failure or budget stop occurred (V8-style `    at ...` lines), when available.
    pub stack: Option<Box<crate::HostString>>,
}

impl Diagnostic {
    /// The message as a Rust `String`, with U+FFFD for each unpaired surrogate.
    pub fn message_lossy(&self) -> String {
        self.message.to_string_lossy().into_owned()
    }

    /// The suggestions as Rust `String`s, with U+FFFD for each unpaired surrogate.
    pub fn suggestions_lossy(&self) -> Vec<String> {
        self.suggestions
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    /// The call frames as a Rust `String`, with U+FFFD for each unpaired surrogate, when known.
    pub fn stack_lossy(&self) -> Option<String> {
        self.stack
            .as_ref()
            .map(|s| s.to_string_lossy().into_owned())
    }
}

/// A run that was interrupted, by a host call, instead of ending with an outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interrupted;

impl fmt::Display for Interrupted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("The run was interrupted.")
    }
}

impl std::error::Error for Interrupted {}
