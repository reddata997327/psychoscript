# psychoscript (Rust)

A Rust implementation of psychoscript: the same confined, JavaScript-like language as the TypeScript package in `src/`,
which is its reference. Programs run in a bytecode VM written in pure Rust, with no Bun, Node or other JavaScript
engine at build or run time, and reach only the host functions the embedder gives them.

Against `dev`'s TypeScript: 34x faster to start, 4.3x faster per program on a 429-program corpus, 2.0x on the bench
programs ([`bench/TYPESCRIPT.md`](https://github.com/anomalyco/psychoscript/blob/dev/rust/bench/TYPESCRIPT.md)).

## Use

```rust
use psychoscript::{HostFunction, HostValue, Limits, Runtime};

let runtime = Runtime::make()
    .globals(|_run| [("double", HostFunction::new(|args, _| HostValue::from(args[0].as_f64().unwrap_or(0.0) * 2.0)))])
    .limits(Limits { timeout_ms: Some(5_000), ..Default::default() });
let outcome = runtime.execute("return double(21)");
```

The API is the Rust form of `src/index.ts`; host work is a `Future` instead of an Effect, and values cross the
boundary as copies (`HostValue`, with strings as lossless `HostString`s), except typed arrays.

Programs always have `ArrayBuffer`, `Uint16Array`, `Uint32Array`, `Int32Array`, `Float32Array` and `Float64Array`
besides Uint8Array (Rust only), set up only when a program uses them. An `ArrayBuffer` or a typed array other than
Uint8Array crosses as `HostValue::TypedArray(TypedArray)`. A synchronous
host function borrows the program's own bytes for the duration of the call, with no copy: read them in place with
`with_bytes(|bytes: &[u8]| ..)` (for instance to upload them to a GPU) or write them with `with_bytes_mut`; `kind()`,
`len()` and `byte_len()` describe the view. Once the call returns the handle is empty. An async or durable host
function gets a copy, as the program runs on meanwhile. Return `TypedArray::new(TypedKind::F32, bytes)`, which takes
the `Vec<u8>` without copying and gives it to the program, or a handle the same call got, which is the program's buffer
again. Elements are little-endian. Inside the run, a typed array's bytes are a heap object its views reference by id,
so element access takes no lock.

```rust
use psychoscript::{HostFunction, HostValue, TypedArray, TypedKind};

let upload = HostFunction::new(|args, _| {
    if let Some(HostValue::TypedArray(t)) = args.first() {
        t.with_bytes(|bytes| queue_write_buffer(bytes)); // no copy
    }
    HostValue::Undefined
});
let mesh = HostFunction::new(|_, _| HostValue::TypedArray(TypedArray::from_f32(&[0.0, 1.0, 0.5])));
```

| Reference (`src/index.ts`) | Rust (`crates/psychoscript/src/lib.rs`) |
|---|---|
| `Runtime.make({ globals, internalGlobals, modules, limits, translate })` | `Runtime::make().globals(..).internal_globals(..).modules(..).limits(..).translate(..)` |
| `{ entry, sources }` (`ProgramSources`, `SourceFile`, `ModuleSpec`) | `Sources`, `Source`, `Module` |
| `Host.fn`, `Host.durableFn`, `Host.namespace` | `HostFunction`, `DurableFunction`, `Namespace` |
| `Host.fail`, `Host.missing` | `Failure::new`, `Failure::missing` |
| `runtime.execute`, `runtime.program`, `runtime.compile`, `runtime.resume` | `execute`/`execute_with`/`execute_async`, `program`, `compile`/`compile_with`, `resume`/`resume_bytes` |
| `CompileOptions { typescript }`, `ProgramOptions { typescript }` | `CompileOptions::typescript`, `ProgramOptions::typescript` |
| `toBytes`, `fromBytes` | `to_bytes`, `from_bytes` |
| `limits.timeoutMs`, `limits.maxOutputBytes` | `Limits::timeout_ms`, `Limits::max_output_bytes` |
| `translate: { functions, promises }` | `Translate { functions, promises }` |
| an `AbortSignal` | dropping the future or the `Program` |
| `psychoscript/globals.d.ts` | `psychoscript::GLOBALS_DTS` (includes the Rust-only typed arrays) |

## Differences from the TypeScript implementation

Only Rust has:

- A heap cap and live heap size: [`Limits::max_heap_bytes`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/diagnostic.rs), measured in the size model of [`heap.rs`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/heap.rs); over it, `MemoryLimitExceeded`. [`Run::heap_bytes`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/runtime.rs) returns the last measured reachable bytes of a live run without the `gc-stats` feature.
- CPU-time budgets: [`Limits::clock`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/diagnostic.rs) `Clock::ThreadCpu` for `timeout_ms` (also [`thread_clock`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/thread_clock.rs) for hosts).
- The interpreter slice: [`Limits::slice_ms`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/diagnostic.rs), the longest stretch between awaits of the host; past it, `SliceExceeded`.
- The function marker: [`TranslateFunctions::Mark`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/runtime.rs), giving `HostValue::FunctionMarker` and `Data::FunctionMarker`.
- A value depth limit: [`Limits::max_value_depth`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/diagnostic.rs), at most [`MAX_VALUE_DEPTH_LIMIT`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/convert.rs).
- Crossing size bounds: [`Limits::max_value_nodes`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/diagnostic.rs) and [`Limits::max_value_string_bytes`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/diagnostic.rs) cap the values, and the bytes of strings and of `Uint8Array` and `Buffer` contents, crossing between the program and the host (in either direction and on the program's result), failing with a `RangeError` at the call before copying past the bound; crossing time also checks and counts against `slice_ms` and `timeout_ms`.
- A configurable source size limit: [`Limits::max_source_bytes`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/diagnostic.rs), defaulting to [`DEFAULT_MAX_SOURCE_BYTES`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/compiler.rs) (256 KiB).
- Located host errors: [`HostError::located`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/host_function.rs) (`HostValue::Located`), caught as a standard error at the call, with the host error's own fields.
- The program's own lines: [`Runtime::program_lines`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/runtime.rs); an error raised in the host's code around them (a prelude), or by a host function called from there, is located at the nearest frame of the program, as is [`Call::location`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/host_function.rs).
- Always-on typed arrays: `ArrayBuffer`, `Uint16Array`, `Uint32Array`, `Int32Array`, `Float32Array`, `Float64Array`, as [`HostValue::TypedArray`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/host_function.rs): lent without a copy to sync host functions, copied for async and durable ones.
- Regular expressions the run's limits stop: a search stops at `timeout_ms` or `slice_ms`, whatever it spends its time on, and so does the parse of a pattern (see Design, and Known issues for the rest of a compile); the reference's, its host engine's, can't be interrupted.
- A cap on a regular expression's pattern: [`Limits::max_regex_pattern_length`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/diagnostic.rs), in UTF-16 code units; a longer pattern is a `SyntaxError` where the program makes it. By default 64 KiB for a run with `timeout_ms` or `slice_ms`, and none for a run without.
- Lazy built-in groups: [`LAZY`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/builtins/mod.rs) sets up `RegExp`, `Date`, the typed arrays and the other groups only when a program uses them.
- Owned runs that stay on the calling thread: [`Runtime`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/runtime.rs) clones cheaply, [`Program`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/program.rs) holds a clone so it is `'static`, and `Runtime::offload(false)` keeps a run driven as a future on the thread that polls it, without starting a worker thread, so CPU time counts there.
- Locations and call stacks on budget stops and diagnostics: [`Diagnostic::location`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/diagnostic.rs) and [`Diagnostic::stack`](https://github.com/anomalyco/psychoscript/blob/dev/rust/crates/psychoscript/src/diagnostic.rs) carry the line and caller frames where `SliceExceeded`, `TimeoutExceeded`, `MemoryLimitExceeded`, and uncaught errors stopped (respecting `Runtime::program_lines`).
- Optional `intl` feature (on by default): gates the ICU4X crates (`icu_calendar`, `icu_collator`, `icu_datetime`, `icu_decimal`, `fixed_decimal`, `icu_locale_core`, `icu_time`, `writeable`). Building with `default-features = false` drops the ICU4X code and compiled CLDR data; `Date`/`Number`/`BigInt` `toLocale*String` then ignore locale and options and format as `en-US`, and `String.prototype.localeCompare` compares UTF-16 code units.
- Native work metering: with `timeout_ms` or `slice_ms` set, built-ins charge the work they do (elements, bytes, comparisons) and the clock is checked every 8,192 units: inside the O(N), O(N log N) and O(N*M) ones (`String`, `Array`, `JSON`, typed arrays, `Buffer`, `Object`, `structuredClone`, URI, `BigInt`, `Set`, spread/concat), for each string and byte array made, and for each call of any built-in (128 units, and a 1024th of the bytes of the strings it is called on and with, so a check at least every 64 calls and every 8 MiB of them). An operator charges the work that grows with its operands: long strings compared, used as property keys or read as numbers, the `length` and an index of text that isn't ASCII, large BigInts (their decimal text is made and read a step of digits at a time), a long prototype chain, `array.length = n` and `delete`. One call that can't be cut overruns by its own length, a few milliseconds on 8 MiB; a regular expression's search is not checked here (53 ms for 8 MiB).

Only TypeScript has:

- [`parseProgram`](https://github.com/anomalyco/psychoscript/blob/dev/src/runtime/execute.ts), the program's ESTree AST; Rust's `Runtime::compile` only reports its errors.
- [`formatLocation`](https://github.com/anomalyco/psychoscript/blob/dev/src/runtime/model.ts) and [`moduleName`](https://github.com/anomalyco/psychoscript/blob/dev/src/runtime/modules.ts), two small exported helpers.
- Date's locale formatting through the host's ICU4C: Rust uses ICU4X, with [recorded differences](https://github.com/anomalyco/psychoscript/blob/dev/rust/conformance/date-locale.differences.json) (see Parity).
- Number and BigInt `toLocaleString` through the host's `Intl.NumberFormat`: Rust formats the decimal style with ICU4X,
  with [recorded differences](https://github.com/anomalyco/psychoscript/blob/dev/rust/conformance/number-locale.differences.json),
  and refuses with a RangeError what it doesn't format: `style` `"percent"`, `"currency"` or `"unit"`, and `notation`
  `"scientific"`, `"engineering"` or `"compact"` (so `currency`, `currencyDisplay`, `currencySign`, `unit`,
  `unitDisplay` and `compactDisplay` only take effect in TypeScript; Rust validates them and leaves the decimal style as
  it is).
- A host failure thrown inside a built-in the reference writes as bytecode with handlers (`Map.prototype.forEach`, the
  iterator helpers) becomes an ordinary error there; Rust's native built-ins keep its host kind.

## Commands

Run from `rust/`, after `bun install` at the repository root:

```sh
cargo fmt --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p psychoscript --no-default-features --all-targets -- -D warnings
cargo test --locked --workspace                                         # includes every conformance recording
cargo test --locked -p psychoscript --no-default-features               # without ICU4X (en-US / code-unit fallback)
                                            # on a Mac: --features psychoscript-gpu/metal (its GPU tests, else Vulkan)
PSYCHOSCRIPT_ROUNDTRIP=1 cargo test --locked -p psychoscript-bench --test conformance
bash test262/run.sh                                                     # test262, both ways
bash bench/compare.sh                                                   # against the reference, writes bench/RESULTS.md
```

After a change to the TypeScript reference, regenerate the recordings and commit them with the Rust change that makes
them pass:

```sh
bun conformance/generate.ts && bun conformance/host.ts && bun conformance/boundary.ts && bun conformance/streaming.ts && bun conformance/typescript.ts && bun conformance/modules.ts
bun conformance/date-locale.ts # the Date locale matrix, its expected output and its differences from ICU4X
bun conformance/number-locale.ts # the same for Number and BigInt toLocaleString
```

## Parity

Apart from the differences above, Rust matches `dev`'s TypeScript. The expectations for that come only from the
reference, never from hand:

- `conformance/cases/*.js` → `.json` (`generate.ts`), replayed by `bench/tests/conformance.rs`, also in round-trip mode,
  which saves and restores every run at each host stop and loop slice.
- `conformance/host.json` (`host.ts`), `boundary.json` (`boundary.ts`), `streaming.json` (`streaming.ts`),
  `typescript.json` (`typescript.ts`) and `modules.json` (`modules.ts`), replayed by `crates/psychoscript/tests/`.
- Rust-only features have no reference: their expected results are written in Rust's own tests
  (`crates/psychoscript/tests/heap.rs`, `clock.rs`, `typed.rs`, `host_recording.rs`, `value_depth.rs`; the programs
  of `tests/cases/*.js` also run in round-trip mode).
- test262, both ways: `test262/rust-skipped.txt` (fails here, passes in the reference) and `test262/reference-gaps.txt`
  (passes here, fails in the reference) are empty and may only stay so.

There is no Rust CI job: run the commands above, and the generators with no diff, before pushing. The cases marked
`@platform "linux"` depend on the system libm and are recorded only on Linux.

The collector has two stress modes, for a change to the VM, the collector or a built-in that keeps values
(`bench/GC.md`). Neither is part of a default run:

```sh
PSYCHOSCRIPT_GC_STRESS=1 cargo test --locked --workspace              # a cycle all the time, in tiny steps: barriers
PSYCHOSCRIPT_GC_STRESS=1 PSYCHOSCRIPT_ROUNDTRIP=1 cargo test --locked -p psychoscript-bench --test conformance
PSYCHOSCRIPT_GC_STRESS=whole bash test262/run.sh                      # a whole collection at every safe point: roots
PSYCHOSCRIPT_GC_STRESS=whole:61 cargo test --release --locked --workspace   # at every 61st, where every one is too slow
```

Known differences:

- A saved state resumes only in the implementation and build that saved it: the snapshot formats differ.
- In TypeScript mode, Rust also refuses what oxc's own TypeScript checks refuse, as a `ParseError`: a class member
  declared twice, a required parameter after an optional one, `abstract` in a class that isn't, a second declaration
  of a `declare`d name or a type alias. The reference skips types without checking them and runs these; `tsc`
  reports them all.
- Date's `toLocaleString`, `toLocaleDateString` and `toLocaleTimeString` format any locale and `Intl.DateTimeFormat`
  options through ICU4X rather than the host ICU4C: the common cases — and every error kind and message — match, and
  the rest render ICU4X's closest output. The differences are recorded by `conformance/date-locale.ts` in
  `conformance/date-locale.differences.json` and pinned by `bench/tests/date_locale.rs`; among them: a two-digit year
  inside a date, numeric dates where a locale's `yMd` pattern differs from its short style, a standalone minute or
  second (ICU4X prefixes the hour), flexible day periods (`b`/`B`), and the CJK separators and zone names whose data
  differs from ICU's.
- Number and BigInt `toLocaleString` likewise, in the decimal style: every option the reference honours there (integer,
  fraction and significant digits, the rounding modes, increments and priority, `trailingZeroDisplay`, `useGrouping`,
  `signDisplay`, `numberingSystem`), and every error kind and message, match. `conformance/number-locale.ts` records
  the differences in `conformance/number-locale.differences.json`, pinned by `bench/tests/date_locale.rs`: NaN is
  `NaN` in every locale (ICU4X has no localized name for it), a numbering system other than the locale's keeps the
  locale's separators, and a few regions whose CLDR data is newer in ICU4X (`de-AT`, `fr-CH`, `bn-BD`).

## Known issues

- A regular expression's compile is checked against `timeout_ms` and `slice_ms` while the pattern is parsed, not
  after: what was parsed is optimized and emitted for a time that goes by the pattern's length. A run with a time
  limit holds a pattern to 64 KiB by default (`Limits::max_regex_pattern_length`), where that part takes 26 ms for
  alternatives; raised to the 1 MiB every pattern is held to, it takes 0.7 s. The memory a compile takes and a
  compiled pattern holds is not in `max_heap_bytes`.
- A saved state changed since it was saved is refused (its header holds a hash of it), but resuming doesn't validate a
  forged one in full and may panic (in safe Rust): store saved states as you would code.
- On wasm32, a run driven as a future that waits on a host call notices its timeout only when it is next polled.
- The round-trip conformance run (`PSYCHOSCRIPT_ROUNDTRIP=1`) failed once on a heavily loaded machine and didn't
  reproduce in 52 runs since; its quiet panic hook doesn't name the failing case.

## Design

- **Threading:** a run stays on the thread that drives it; as a future, compute past 1 ms moves to a worker of the
  run's own (unless `Runtime::offload(false)` keeps it on the calling thread) while host code is always handed back to
  the executor, in the same order. On wasm32, without threads, the
  run yields to its executor there instead, and a thread can't wait: a synchronous run waiting on host work that
  isn't ready, or a sync host function's `Returned::Block` work, ends in an `ExecutionFailure` saying so.
- **Regular expressions:** when `timeout_ms` or `slice_ms` is set, a search counts its steps (`regress` counts
  each instruction and each backtrack, and a run of characters by its length) and asks the run every 2^14 of them
  whether its limits (including `Clock::ThreadCpu`) let it go on. That stops a search with `TimeoutExceeded` or
  `SliceExceeded` whatever it spends its time on: backtracking without end (`/(a+)+$/` or `/(a|a)*b/` on a long run
  of `a`s), or long work between two backtracks (a lookahead that scans ahead at every position, a long
  backreference). A search that finishes gives the answer it gives without limits, and an ordinary one reads no
  clock. Without a time limit, searches run unchecked. A compile is checked before it starts and while its
  pattern is parsed: the parser reads the pattern through an iterator that ends once the limits are spent.
  `regress` refuses a pattern whose classes hold too much (65,536 intervals and code points of strings in all),
  which is what a compile's memory goes by. What follows the parse can't be stopped, so a run with a time limit
  refuses a pattern longer than `Limits::max_regex_pattern_length` before it reads it.
- **Memory:** an incremental, non-moving mark-sweep collector (`collector.rs`) frees what a run can no longer reach,
  at safe points only (`bench/GC.md`): a loop's back-edge, between frames (so between the calls a built-in makes
  of its callback too), after an instruction that may have allocated without bound, and between jobs.
  `Limits::max_heap_bytes` caps the most a run can reach at one time, in the size model of `heap.rs`: garbage
  never counts, since a measurement walks what the run can reach, and a value counts with the one made to replace
  it while both exist. The collector paces itself by slots, and a large array, string or byte array is one slot: so
  under a heap cap an allocation that makes a measurement due has the heap measured at the safe point after its
  instruction, where a run over its cap ends, and a measurement that finds half the cap allocated since the
  collector's last cycle has it collect, whole, there. What a run holds then stays within about twice its cap while
  it makes large garbage. Without a cap nothing counts bytes.
- **Time:** `Limits::timeout_ms` counts wall-clock time by default. With `Limits::clock: Clock::ThreadCpu` it counts
  the CPU time of the threads while they run the program (`cpu.rs`), so a loaded machine never times out a program
  that is only waiting for a core. Host work isn't counted. Synchronous host calls are left out by their wall-clock
  duration (two `Instant` reads, not the thread's clock), which can only count too little, never too much; the
  thread's CPU time with host calls ends the run at ten times the timeout, so what that misses stays bounded. Waits
  on host calls count on the wall clock, up to ten times the timeout. The check reads the thread's clock only when the
  wall time since its last reading could have used up the budget. `Limits::slice_ms` bounds each stretch between
  awaits of the host the same way, also leaving out host calls, and stops the run with `SliceExceeded`, so a host
  needn't watch the run from outside. Under `ThreadCpu` a stretch's CPU time is measured from when it has run a
  sixteenth of the slice, so it may run up to that much past it. On wasm32 the clocks are `performance.now()` and
  `Date.now()` (`web-time`), and `ThreadCpu` counts wall-clock time.
- **Compiling:** the parser recurses once a level of syntax and has no guard of its own, so a program is parsed on a
  thread with the stack its nesting needs, by a bound read from its bytes (`nesting.rs`). A program bounded past
  `MAX_COMPILE_LEVELS` (65,536; the bound takes each token of the longest item at each depth for a level, so it is
  far above the 2,000 levels the compiler takes) is refused before it is parsed: what a hostile source costs to
  refuse doesn't grow with its depth. Every source is bounded so before it is parsed: a program's own, each source
  of a linked program, imported or not, and the source modules of its runtime, which one thread then parses and
  compiles with the stack the deepest of them needs. The refusal of a linked program names the module. The linker
  walks a chain of imports in a loop, so its length takes no stack. A TypeScript source is bounded as one: a `<`
  may open a list of types, in which neither a comma nor a line break ends what the bound counts together, and a
  type may follow `keyof`, `as` or `extends` on the next line. The TypeScript parser also tries a reading and
  gives it up (type arguments after a `<`, an arrow function after `? (`), and then reads what follows a second
  time, so a chain of those costs time and memory by the square of what the bound counts: 4,000 comparisons
  `a < b < b`, 16 KB, took 1.8 s and 1 GiB. So TypeScript is refused past `MAX_TYPESCRIPT_LEVELS` (4,096), counted
  over a program's TypeScript sources together as the sum of the squares of their levels; at that bound the
  comparisons take 0.6 s and 265 MiB. JavaScript has one such form that is known, which only `MAX_COMPILE_LEVELS`
  bounds: `({a = ` nested 4,000 deep, 24 KB, takes 3.3 s and 1.3 GiB, and is then refused as a syntax error. A
  regular expression literal has its flags and its syntax checked, in time by its length, and is compiled where the
  program evaluates it, within that run's limits: a compile takes time by what a pattern holds, and nothing limits
  a program's compile. So a literal that is valid syntax and that the regex compiler refuses (more than 65,535
  loops) throws its `SyntaxError` when it is evaluated.
- Layout: `crates/psychoscript` (compiler on `oxc_parser`, VM, standard library, host functions, snapshots, and
  `thread_clock`: a thread's CPU time, read on it or from another thread, for hosts too), `crates/psychoscript-gpu`
  (GPU canvases: a program's WebGPU batches checked and replayed on a host's `wgpu` device, its `README.md`),
  `crates/psychoscript-mobile` (UniFFI bindings for iOS and Android, its `README.md`), `conformance/` (generators and
  recordings), `bench/`, `test262/`.

Rules: pure Rust and few dependencies, no `unsafe` (outside the `thread_clock` module, whose blocks are each one
documented OS call; psychoscript-mobile's FFI, JNI and surfaces are its only other `unsafe`, each with its `SAFETY`
comment), never panic on user input, and unsupported syntax fails at compile time with `UnsupportedSyntax` and its
source location.
