//! A source nested past what the parser is given stack for (`MAX_COMPILE_LEVELS`) is refused before it is parsed,
//! whichever way it reaches the compiler, and a regular expression literal is checked when its program compiles, not
//! compiled.

use psychoscript::{
    CompileOptions, Diagnostic, DiagnosticKind, Limits, Module, Runtime, Source, Sources,
};

/// Megabytes of source, as a host that loads whole programs may allow.
fn runtime() -> Runtime {
    Runtime::make().limits(Limits {
        max_source_bytes: Some(4 << 20),
        ..Limits::default()
    })
}

/// Compiles a source each way one reaches the parser: as a program of its own, as a linked program's entry, as a
/// module the entry imports, and as a source module of the runtime. With each, the module its diagnostic names.
fn each_way(code: &str, typescript: bool) -> [(Result<(), Diagnostic>, Option<&'static str>); 4] {
    let name = if typescript { "deep.ts" } else { "deep.js" };
    let importing = |from: &str, sources: Vec<Source>| {
        let entry = Source::new("init.js", format!("import {from:?}"));
        Sources::new("init.js", [entry].into_iter().chain(sources))
    };
    let options = CompileOptions::new().typescript(typescript);
    let host = Module::host_source(code).typescript(typescript);
    let alone = Sources::new(name, [Source::new(name, code)]);
    let imported = importing(&format!("./{name}"), vec![Source::new(name, code)]);
    let hosted = runtime().modules([("host:deep", host)]);
    [
        (runtime().compile_with(code, &options).map(drop), None),
        (runtime().compile(&alone).map(drop), Some(name)),
        (runtime().compile(&imported).map(drop), Some(name)),
        (
            hosted.compile(&importing("host:deep", vec![])).map(drop),
            Some("host:deep"),
        ),
    ]
}

/// The parser recurses once a level and has no guard, so each of these took stack and time by its depth to parse,
/// and in a linked program, or as TypeScript, overflowed the stack. Wide is not deep: as many tokens side by side
/// compile as before, and so does a regular expression literal, in time by its length.
#[test]
fn a_program_nested_past_the_bound_is_refused_unparsed() {
    // What is repeated before and after a `1`, how many times, and whether the source is TypeScript.
    let forms: &[(&str, &str, usize, bool)] = &[
        ("[", "", 80_000, false),
        ("(", ")", 80_000, false),
        ("!", "", 80_000, false),
        ("{", "}", 80_000, false),
        ("`${", "", 80_000, false),
        ("() => ", "", 80_000, false),
        // What a plugin's 40 KB `init.ts` aborted its host with.
        ("[", "]", 20_000, true),
        ("type X = A<0, ", ">", 5_000, true),
        ("x = <T,>(a: T) => ", "", 5_000, true),
        ("type X = keyof\n", "", 5_000, true),
        // The TypeScript parser reads the rest again after each `<`: 4,000 of these took it 1.8 s and 1 GiB.
        ("x = a < ", "", 4_000, true),
    ];
    for &(open, close, n, typescript) in forms {
        let code = format!("{}1{}", open.repeat(n), close.repeat(n));
        for (compiled, module) in each_way(&code, typescript) {
            let err = compiled.unwrap_err();
            let message = err.message_lossy();
            assert_eq!(err.kind, DiagnosticKind::ParseError, "{open}: {message}");
            assert!(message.contains("nested too deeply"), "{open}: {message}");
            assert_eq!(err.module.as_deref(), module, "{open}: {message}");
            // It has no line to give: a linked program's refusal names the module.
            assert!(
                module.is_none_or(|m| message.contains(m)),
                "{open}: {message}"
            );
        }
    }
    // The literal has names, which each group after them copied (minutes for these), and more loops than the regex
    // compiler takes: its program compiles all the same, since no run has yet set a limit to what a compile costs.
    let n = 80_000;
    let names: String = (0..3_000).map(|i| format!("(?<n{i}>.)")).collect();
    let literal = format!("/{names}{}{}/", "()".repeat(15_000), "a*".repeat(n));
    for code in [format!("[{}]", "1,".repeat(n)), "x;".repeat(n), literal] {
        assert!(runtime().compile(&code).is_ok());
    }
}

/// What the TypeScript parser may cost is bounded over a program's sources together: each of these is under the
/// bound, and the program is refused at the module that takes it past.
#[test]
fn typescript_sources_are_bounded_together() {
    let program = |n: usize| {
        let module = |i| Source::new(format!("m{i}.ts"), format!("x = a{}", " < b".repeat(300)));
        let imports: String = (0..n).map(|i| format!("import \"./m{i}.ts\"\n")).collect();
        let sources = [Source::new("init.js", imports)]
            .into_iter()
            .chain((0..n).map(module));
        runtime()
            .compile(&Sources::new("init.js", sources))
            .map(drop)
    };
    assert!(program(4).is_ok());
    let err = program(60).unwrap_err();
    assert!(err.message_lossy().contains("nested too deeply"));
    assert!(err.module.is_some_and(|m| m.ends_with(".ts")));
}
