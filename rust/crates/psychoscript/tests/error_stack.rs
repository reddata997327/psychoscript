//! Uncaught errors carry their callers' frames in `Diagnostic::stack`, and budget stops (`SliceExceeded`,
//! `TimeoutExceeded`, `MemoryLimitExceeded`) carry the line and caller frames where the run stopped.

use psychoscript::{Clock, DiagnosticKind, HostFunction, HostValue, Limits, Runtime};

#[test]
fn uncaught_errors_carry_callers_frames_before_and_after_stack_read() {
    let rt = Runtime::make();
    let expected =
        "    at inner (<program>:2:10)\n    at outer (<program>:5:10)\n    at <program>:7:1";
    let direct = rt
        .execute("function inner() {\n  return null.x\n}\nfunction outer() {\n  return inner()\n}\nouter()")
        .result
        .unwrap_err();
    assert_eq!(direct.location, Some((2, 10)));
    assert_eq!(direct.stack_lossy().as_deref(), Some(expected));

    // Reading `e.stack` materializes the header before rethrowing; `Diagnostic::stack` still holds only frame lines.
    let reread = rt
        .execute(
            "function inner() {\n  return null.x\n}\nfunction outer() {\n  return inner()\n}\ntry { outer() } catch (e) { void e.stack; throw e }",
        )
        .result
        .unwrap_err();
    assert_eq!(
        reread.stack_lossy().as_deref(),
        Some("    at inner (<program>:2:10)\n    at outer (<program>:5:10)\n    at <program>:7:7")
    );
}

#[test]
fn budget_stops_carry_the_stop_line_and_callers() {
    let cases = [
        (
            Limits {
                slice_ms: Some(30),
                clock: Clock::Wall,
                ..Limits::default()
            },
            DiagnosticKind::SliceExceeded,
            "let n = 0\n  while (true) {\n    n++\n  }",
        ),
        (
            Limits {
                timeout_ms: Some(30),
                clock: Clock::Wall,
                ..Limits::default()
            },
            DiagnosticKind::TimeoutExceeded,
            "let n = 0\n  while (true) {\n    n++\n  }",
        ),
        (
            Limits {
                max_heap_bytes: Some(256_000),
                ..Limits::default()
            },
            DiagnosticKind::MemoryLimitExceeded,
            "const a = []\n  while (true) {\n    a.push({ n: a.length })\n  }",
        ),
    ];
    for (limits, kind, body) in cases {
        let code =
            format!("function work() {{\n  {body}\n}}\nfunction outer() {{\n  work()\n}}\nouter()");
        let err = Runtime::make()
            .limits(limits)
            .execute(code.as_str())
            .result
            .unwrap_err();
        assert_eq!(err.kind, kind);
        let (line, _) = err.location.expect("budget stop carries a location");
        assert!((3..=5).contains(&line), "{kind:?}: got line {line}");
        let stack = err.stack_lossy().expect("budget stop carries callers");
        assert!(stack.contains("at work (<program>:"), "{kind:?}: {stack}");
        assert!(
            stack.contains("at outer (<program>:8:3)"),
            "{kind:?}: {stack}"
        );
        assert!(stack.contains("at <program>:10:1"), "{kind:?}: {stack}");
    }
}

#[test]
fn budget_stop_and_engine_error_in_prelude_point_to_program_lines() {
    let code = r#"const preSpin = () => { while (true) {} }
const preNull = (x) => x.y
function runSpin() {
  preSpin()
}
function runNull() {
  preNull(null)
}
return mode === "spin" ? runSpin() : runNull()"#;

    for (mode, line, func, hidden) in [
        ("spin", 4, "runSpin", "preSpin"),
        ("null", 7, "runNull", "preNull"),
    ] {
        let rt = Runtime::make()
            .limits(Limits {
                slice_ms: Some(30),
                clock: Clock::Wall,
                ..Limits::default()
            })
            .program_lines(3, 8)
            .globals(move |_| [("mode", HostValue::from(mode))]);
        let err = rt.execute(code).result.unwrap_err();
        assert_eq!(err.location, Some((line, 3)));
        let stack = err.stack_lossy().expect("stack");
        assert!(
            stack.contains(&format!("at {func} (<program>:{line}:3)")),
            "{stack}"
        );
        assert!(!stack.contains(hidden), "{stack}");
    }
}

#[test]
fn timeout_while_waiting_on_host_has_no_frames() {
    let rt = Runtime::make()
        .limits(Limits {
            timeout_ms: Some(30),
            ..Limits::default()
        })
        .globals(|_| {
            [(
                "hang",
                HostFunction::new_async(|_, _| std::future::pending()),
            )]
        });
    let err = rt.execute("await hang()").result.unwrap_err();
    assert_eq!(err.kind, DiagnosticKind::TimeoutExceeded);
    assert_eq!(err.location, None);
    assert_eq!(err.stack, None);
}
