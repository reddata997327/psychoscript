//! `Limits::max_value_nodes` and `Limits::max_value_string_bytes`: crossing values are bounded before copying past
//! the limit, failing with a `RangeError` at the call, and crossing time counts against `slice_ms`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use psychoscript::{
    Clock, DiagnosticKind, HostFunction, HostValue, Limits, ProgramOptions, RunOutcome, Runtime,
    from_bytes, to_bytes,
};
use serde_json::json;

/// The design's motivating case: `a = [a, a]` 22 times is 23 arrays on the VM heap and depth 23, yet expands to
/// ~8.4M values at the boundary. With `max_value_nodes`, it fails with a catchable `RangeError` before invoking the
/// host, locates uncaught errors at the call line, and also bounds return values.
#[test]
fn shared_dag_22_times_fails_with_range_error_before_host_call() {
    let called = Arc::new(AtomicUsize::new(0));
    let seen = called.clone();
    let rt = Runtime::make()
        .limits(Limits {
            max_heap_bytes: Some(32 << 20),
            slice_ms: Some(100),
            clock: Clock::ThreadCpu,
            max_value_nodes: Some(10_000),
            ..Limits::default()
        })
        .globals(move |_| {
            let seen = seen.clone();
            [(
                "sink",
                HostValue::from(HostFunction::new(move |_, _| {
                    seen.fetch_add(1, Ordering::SeqCst);
                    HostValue::Undefined
                })),
            )]
        });

    let dag = "let a = [1]
for (let i = 0; i < 22; i++) a = [a, a]
";
    let caught = rt.execute(&format!(
        "{dag}try {{ sink(a); return 'crossed' }} catch (e) {{ return [e instanceof RangeError, e.message] }}"
    ));
    assert_eq!(called.load(Ordering::SeqCst), 0, "host must not be called");
    let v = caught.json().unwrap();
    assert_eq!(v[0], json!(true));
    assert!(v[1].as_str().unwrap().contains("10000"), "{v}");

    let err = rt.execute(&format!("{dag}sink(a)")).result.unwrap_err();
    assert_eq!(err.kind, DiagnosticKind::ExecutionFailure);
    assert_eq!(err.location, Some((3, 1)), "{}", err.message_lossy());
    assert!(err.message_lossy().starts_with("RangeError: "));
    assert_eq!(called.load(Ordering::SeqCst), 0);

    let err = rt.execute(&format!("{dag}return a")).result.unwrap_err();
    assert!(err.message_lossy().starts_with("RangeError: "));
}

/// Without `max_value_nodes`, a copy charges its time to `slice_ms` and stops mid-copy: `a = [a, a]` 22 times (many
/// nodes), and one `Uint8Array` of 4 MiB held 400 times (1.6 GB to copy in 401 nodes, past neither bound).
#[test]
fn copy_time_counts_in_the_slice() {
    let called = Arc::new(AtomicUsize::new(0));
    let seen = called.clone();
    let rt = Runtime::make()
        .limits(Limits {
            slice_ms: Some(40),
            clock: Clock::Wall,
            ..Limits::default()
        })
        .globals(move |_| {
            let seen = seen.clone();
            [(
                "sink",
                HostValue::from(HostFunction::new(move |_, _| {
                    seen.fetch_add(1, Ordering::SeqCst);
                    HostValue::Undefined
                })),
            )]
        });
    for code in [
        "let a = [1]; for (let i = 0; i < 22; i++) a = [a, a]; sink(a)",
        "const b = new Uint8Array(4 << 20); sink(Array(400).fill(b))",
    ] {
        let o = rt.execute(code);
        assert_eq!(
            o.result.unwrap_err().kind,
            DiagnosticKind::SliceExceeded,
            "{code}"
        );
        assert_eq!(called.load(Ordering::SeqCst), 0, "{code}");
    }
}

#[test]
fn node_and_string_byte_bounds_both_ways_and_result() {
    let called = Arc::new(AtomicUsize::new(0));
    let seen = called.clone();
    let rt = Runtime::make()
        .limits(Limits {
            max_heap_bytes: Some(32 << 20),
            max_value_nodes: Some(5),
            max_value_string_bytes: Some(10),
            ..Limits::default()
        })
        .globals(move |_| {
            let seen = seen.clone();
            [
                (
                    "echo",
                    HostValue::from(HostFunction::new(move |args, _| {
                        seen.fetch_add(1, Ordering::SeqCst);
                        args.into_iter().next().unwrap_or_default()
                    })),
                ),
                (
                    "echoAsync",
                    HostValue::from(HostFunction::new_async(|args, _| async move {
                        Ok(args.into_iter().next().unwrap_or_default())
                    })),
                ),
                (
                    "give",
                    HostValue::from(HostFunction::new(|args, _| {
                        let n = args[0].as_f64().unwrap_or(0.0) as usize;
                        HostValue::array((0..n).map(|i| HostValue::from(i as f64)))
                    })),
                ),
                (
                    "giveAsync",
                    HostValue::from(HostFunction::new_async(|args, _| async move {
                        let n = args[0].as_f64().unwrap_or(0.0) as usize;
                        Ok(HostValue::array((0..n).map(|i| HostValue::from(i as f64))))
                    })),
                ),
                (
                    "giveStr",
                    HostValue::from(HostFunction::new(|args, _| {
                        let n = args[0].as_f64().unwrap_or(0.0) as usize;
                        HostValue::from("a".repeat(n))
                    })),
                ),
                (
                    "giveObj",
                    HostValue::from(HostFunction::new(|_, _| {
                        HostValue::object([("abcdef", HostValue::from("12345"))])
                    })),
                ),
                (
                    "giveBytes",
                    HostValue::from(HostFunction::new(|args, _| {
                        HostValue::Bytes(vec![7; args[0].as_f64().unwrap_or(0.0) as usize])
                    })),
                ),
            ]
        });

    // Exact bounds fit: 4-item array (5 nodes), 10-byte string, 10-byte array, both sync/async and return value.
    assert_eq!(
        rt.execute("return [echo(new Uint8Array(10)).length, giveBytes(10).length]")
            .json()
            .unwrap(),
        json!([10, 10])
    );
    assert_eq!(
        rt.execute("return echo([1, 2, 3, 4])").json().unwrap(),
        json!([1, 2, 3, 4])
    );
    assert_eq!(
        rt.execute("return await echoAsync([1, 2, 3, 4])")
            .json()
            .unwrap(),
        json!([1, 2, 3, 4])
    );
    assert_eq!(
        rt.execute("return give(4).length").json().unwrap(),
        json!(4)
    );
    assert_eq!(
        rt.execute("return (await giveAsync(4)).length")
            .json()
            .unwrap(),
        json!(4)
    );
    assert_eq!(
        rt.execute("return echo('0123456789')").json().unwrap(),
        json!("0123456789")
    );
    assert_eq!(
        rt.execute("return giveStr(10)").json().unwrap(),
        json!("aaaaaaaaaa")
    );
    let before = called.load(Ordering::SeqCst);

    // One past either bound fails with a catchable RangeError (never invoking echo).
    for expr in [
        "echo([1, 2, 3, 4, 5])",
        "await echoAsync([1, 2, 3, 4, 5])",
        "echo([1, 2], [3, 4])",
        "(() => { const a = []; a[10_000_000] = 1; return echo(a) })()",
        "give(5)",
        "await giveAsync(5)",
        "echo(Object.assign(new Error('x'), { big: [1, 2, 3, 4, 5] }))",
        "echo('01234567890')",
        "echo({ abcdef: '12345' })",
        // A byte array's bytes count like a string's, in the same count, at each place the value holds it.
        "echo(new Uint8Array(11))",
        "(() => { const b = Buffer.alloc(6); return echo([b, b]) })()",
        "echo(['012345', new Uint8Array(5)])",
        "giveBytes(11)",
        "giveStr(11)",
        "giveObj()",
    ] {
        let code = format!(
            "try {{ {expr}; return false }} catch (e) {{ return e instanceof RangeError }}"
        );
        assert_eq!(rt.execute(&code).json().unwrap(), json!(true), "{expr}");
    }
    assert_eq!(
        called.load(Ordering::SeqCst),
        before,
        "refused args must not call host"
    );

    // Return values: fast path, sparse array pre-check (before densify), promise walk, Set pre-check, string bytes,
    // and the strings of a Headers, a URLSearchParams and a URL on both paths.
    for code in [
        "return [1, 2, 3, 4, 5]",
        "const a = []; a[10_000_000] = 1; return a",
        "return [Promise.resolve(1), 2, 3, 4, 5]",
        "return new Set([1, 2, 3, 4, 5])",
        "return [Promise.resolve(1), new Set([1, 2, 3, 4, 5])]",
        "return '01234567890'",
        "return new Headers({ a: '0123456789' })",
        "return [Promise.resolve(1), new URLSearchParams({ a: '0123456789' })]",
        "return new URL('https://example.com/')",
    ] {
        let err = rt.execute(code).result.unwrap_err();
        let msg = err.message_lossy();
        assert!(
            msg.starts_with("RangeError: ") && msg.contains("exceeds the maximum"),
            "{code}: {msg}"
        );
    }
}

#[test]
fn crossing_bounds_survive_suspend_and_resume() {
    let (started, ready) = mpsc::channel();
    let rt1 = Runtime::make()
        .limits(Limits {
            max_value_nodes: Some(4),
            max_value_string_bytes: Some(8),
            ..Limits::default()
        })
        .globals(move |_| {
            let started = started.clone();
            [
                (
                    "wait",
                    HostFunction::new_async(move |_, _| {
                        let _ = started.send(());
                        std::future::pending()
                    })
                    .idempotent(),
                ),
                ("sink", HostFunction::new(|_, _| HostValue::Undefined)),
            ]
        });
    let code = r#"
await wait()
const results = []
try { sink([1, 2, 3, 4]); results.push(false) } catch (e) { results.push(e instanceof RangeError) }
try { sink("123456789"); results.push(false) } catch (e) { results.push(e instanceof RangeError) }
return results
"#;
    let program = rt1.program(code, &ProgramOptions::new());
    let suspender = program.suspender();
    let state = std::thread::scope(|s| {
        let h = s.spawn(move || {
            ready.recv().unwrap();
            suspender.suspend(None).unwrap()
        });
        let _ = program.run_resumable().unwrap();
        let RunOutcome::Suspended(suspended) = h.join().unwrap() else {
            panic!("expected suspended")
        };
        suspended.state
    });
    let state = from_bytes(&to_bytes(&state)).unwrap();

    let rt2 = Runtime::make().globals(|_| {
        [
            (
                "wait",
                HostFunction::new_async(|_, _| async { Ok(HostValue::Undefined) }).idempotent(),
            ),
            ("sink", HostFunction::new(|_, _| HostValue::Undefined)),
        ]
    });
    let RunOutcome::Done(outcome) = rt2.resume(&state).unwrap().run_resumable().unwrap() else {
        panic!("expected done")
    };
    assert_eq!(outcome.json().unwrap(), json!([true, true]));
}
