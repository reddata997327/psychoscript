//! O(N), O(N log N), and O(N*M) native built-ins charge work against `slice_ms` / `timeout_ms`
//! so a 100 ms `Clock::ThreadCpu` slice stops them within the slice rather than running past it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;

use psychoscript::{
    Clock, DiagnosticKind, HostFunction, HostValue, Limits, ProgramOptions, RunOutcome, Runtime,
};

const SLICE_MS: u64 = 100;

fn assert_stops_in_slice(name: &str, code: &str) {
    let rt = Runtime::make().limits(Limits {
        slice_ms: Some(SLICE_MS),
        clock: Clock::ThreadCpu,
        ..Limits::default()
    });
    let outcome = rt.execute(code);
    assert!(
        matches!(&outcome.result, Err(d) if d.kind == DiagnosticKind::SliceExceeded),
        "{name}: expected SliceExceeded, got {:?}",
        outcome.result
    );
}

/// One representative case per metering mechanism:
/// - bulk O(N) charge across short loops (< FUEL=20_000, so bytecode fuel alone never checks the clock);
/// - single-call O(N log N) default sort routed to metered merge sort;
/// - single-call O(N*M) byte search;
/// - loop-internal metering in parsers and non-Result object walks;
/// - recursive value cloning (`structuredClone`);
/// - what no built-in charges for itself: the strings an operator makes, each call of a built-in (a check every
///   64), and the strings a built-in is called on (a check a call on 8 MiB);
/// - operators that read their operands through (long strings compared, hashed as keys or parsed as numbers, large
///   BigInts, long prototype chains), which no built-in runs.
#[test]
fn native_work_mechanisms_stop_within_slice() {
    for (name, code) in [
        (
            "bulk O(N) loop (Array.fill)",
            r#"let a; for (let i = 0; i < 200; i++) a = Array(5_000_000).fill(i); return a.length"#,
        ),
        (
            "O(N log N) default sort",
            r#"const base = Array(2_000_000).fill(1); base[0] = 9; base[1_999_999] = 0;
               let n = 0; for (let i = 0; i < 50; i++) n += base.toSorted().length; return n"#,
        ),
        (
            "O(N*M) single call (Buffer.indexOf)",
            r#"const hay = Buffer.alloc(2_000_000, 97); return hay.indexOf("a".repeat(10_000) + "b")"#,
        ),
        (
            "parser internal loop (JSON.parse)",
            r#"const s = "[" + "12345,".repeat(1_000_000) + "0]";
               let v; for (let i = 0; i < 50; i++) v = JSON.parse(s); return v.length"#,
        ),
        (
            "non-Result own_keys walk (Object.keys)",
            r#"const a = Array(500_000).fill(1);
               let n = 0; for (let i = 0; i < 50; i++) n += Object.keys(a).length; return n"#,
        ),
        (
            "recursive clone (structuredClone)",
            r#"const a = Array(500_000).fill({ a: 1, b: "x" });
               let copy; for (let i = 0; i < 100; i++) copy = structuredClone(a); return copy.length"#,
        ),
        (
            "a string an operator makes (s + s)",
            r#"const s = "abcdefgh".repeat(1 << 17);
               let n = 0; for (let i = 0; i < 1000; i++) n += (s + s).length; return n"#,
        ),
        (
            "each call of a built-in that charges nothing itself (Array.shift)",
            r#"const a = Array(2_000_000).fill(1); for (let i = 0; i < 10_000; i++) { a.shift(); a.push(1) }"#,
        ),
        (
            "a call on a long string that charges nothing itself (parseFloat of 8 MiB)",
            r#"const d = "1".repeat(8 << 20); for (let i = 0; i < 10_000; i++) parseFloat(d)"#,
        ),
        // Operators whose work grows with their operands: each reads them through in fewer than FUEL=20_000 ticks.
        (
            "=== on two long equal strings",
            r#"const s = "abcdefgh".repeat(1 << 20), t = "abcdefgh".repeat(1 << 20); for (let i = 0; i < 10_000; i++) s === t"#,
        ),
        (
            "< on two long equal strings",
            r#"const s = "abcdefgh".repeat(1 << 20), t = "abcdefgh".repeat(1 << 20); for (let i = 0; i < 10_000; i++) s < t"#,
        ),
        (
            "a long string as a property key",
            r#"const s = "abcdefgh".repeat(1 << 20), o = {}; for (let i = 0; i < 10_000; i++) o[s]"#,
        ),
        (
            "a long string as a number",
            r#"const d = "1".repeat(2 << 20); for (let i = 0; i < 10_000; i++) +d"#,
        ),
        (
            "the length of long text that isn't ASCII",
            r#"const t = "é".repeat(1 << 20); for (let i = 0; i < 10_000; i++) t.length"#,
        ),
        (
            "a code unit far into long text that isn't ASCII",
            r#"const t = "é".repeat(1 << 20), end = t.length - 1; for (let i = 0; i < 10_000; i++) t[end]"#,
        ),
        (
            "a unary operator on a large BigInt",
            r#"const b = 7n ** 200000n; for (let i = 0; i < 15_000; i++) -b"#,
        ),
        (
            "a comparison of large BigInts",
            r#"const b = 7n ** 100000n, c = b + 1n; for (let i = 0; i < 15_000; i++) b < c"#,
        ),
        (
            "a large BigInt as text, a step of digits at a time",
            r#"const b = 7n ** 200000n; for (let i = 0; i < 15_000; i++) String(b)"#,
        ),
        (
            "many digits as a BigInt, a step of digits at a time",
            r#"const d = "7".repeat(150000); for (let i = 0; i < 15_000; i++) BigInt(d)"#,
        ),
        (
            "a property read through a long prototype chain",
            r#"let p = {}; for (let i = 0; i < 10000; i++) p = Object.create(p); for (let i = 0; i < 8_000; i++) p.x"#,
        ),
        (
            "in through a long prototype chain",
            r#"let p = {}; for (let i = 0; i < 10000; i++) p = Object.create(p); for (let i = 0; i < 8_000; i++) "x" in p"#,
        ),
        (
            "instanceof through a long prototype chain",
            r#"let p = {}; for (let i = 0; i < 10000; i++) p = Object.create(p); for (let i = 0; i < 8_000; i++) p instanceof Object"#,
        ),
        (
            "an array's length set far past its end",
            r#"const a = [1]; for (let i = 0; i < 15_000; i++) { a.length = 1; a.length = 2000000 }"#,
        ),
        (
            "delete on an object of many properties",
            r#"const o = {}; for (let i = 0; i < 4000; i++) o["k" + i] = i; for (let i = 0; i < 14_000; i++) { delete o.k5; o.k5 = 1 }"#,
        ),
        (
            "a constructor called on a long string",
            r#"const d = "1".repeat(1 << 15); for (let i = 0; i < 15_000; i++) new Date(d)"#,
        ),
        (
            "one call that reads a long string, a step at a time (Uint8Array.fromBase64 of 16 MiB)",
            r#"const s = "abcdefgh".repeat(1 << 21); for (let i = 0; i < 100; i++) Uint8Array.fromBase64(s)"#,
        ),
        // What a pattern, a call or a loop's head takes whole, without a back-edge of the program between its steps.
        (
            "the rest of an array taken by a pattern",
            r#"const a = Array(200000).fill(1); for (let i = 0; i < 15_000; i++) { const [x, ...rest] = a }"#,
        ),
        (
            "a long list of arguments applied",
            r#"function g() {} const a = Array(1000000).fill(1); for (let i = 0; i < 5_000; i++) g.apply(null, a)"#,
        ),
        (
            "the keys a for-in lists before it takes the first",
            r#"const o = {}; for (let i = 0; i < 4000; i++) o["k" + i] = i; for (let i = 0; i < 14_000; i++) { for (const k in o) break }"#,
        ),
        (
            "the rest of an object copied by a pattern",
            r#"const o = {}; for (let i = 0; i < 4000; i++) o["k" + i] = i; for (let i = 0; i < 14_000; i++) { const { k0, ...rest } = o }"#,
        ),
        (
            "a built-in's own loop over an iterable (new Set of 5M)",
            r#"const a = Array(5_000_000).fill(1); for (let i = 0; i < 100; i++) new Set(a)"#,
        ),
    ] {
        assert_stops_in_slice(name, code);
    }
}

#[test]
fn try_catch_cannot_swallow_native_slice_exceeded() {
    assert_stops_in_slice(
        "try/catch around native slice",
        r#"
        const a = Array(500_000).fill("abcd");
        for (let i = 0; i < 200; i++) {
            try { a.join(","); } catch (e) {}
        }
        return "escaped";
        "#,
    );
}

/// A time limit that runs out while a host call's arguments are read cuts their keys short (`Vm::own_keys`): the run
/// ends there, and the host never sees the cut value. An object with integer keys takes the metered path.
#[test]
fn a_value_the_slice_cut_short_never_reaches_the_host() {
    let wrong = Arc::new(AtomicUsize::new(0));
    let seen = wrong.clone();
    let rt = Runtime::make()
        .limits(Limits {
            slice_ms: Some(15),
            ..Limits::default()
        })
        .globals(move |_| {
            let seen = seen.clone();
            [(
                "record",
                HostFunction::new(move |args, _| {
                    if !matches!(&args[0], HostValue::Object(fields) if fields.len() == 5000) {
                        seen.fetch_add(1, Ordering::SeqCst);
                    }
                    HostValue::Undefined
                }),
            )]
        });
    let o = rt.execute("const o = {}; for (let i = 0; i < 5000; i++) o[i] = i\nfor (;;) record(o)");
    assert_eq!(o.result.unwrap_err().kind, DiagnosticKind::SliceExceeded);
    assert_eq!(wrong.load(Ordering::SeqCst), 0);
}

/// Under a time limit a built-in's own loop checks the clock; it still notes a suspend request there, as a loop of
/// the program does. (A loop over the holes of an array spends its fuel in the built-in.)
#[test]
fn a_time_limit_does_not_hold_off_a_suspend() {
    let rt = Runtime::make().limits(Limits {
        timeout_ms: Some(3_000),
        ..Limits::default()
    });
    let program = rt.program(
        "const a = Array(9999); for (;;) a.forEach(() => {})",
        &ProgramOptions::new(),
    );
    let suspender = program.suspender();
    let (started, ready) = mpsc::channel();
    let outcome = thread::scope(|s| {
        let asked = s.spawn(move || {
            let _ = started.send(());
            suspender.suspend(None)
        });
        ready.recv().unwrap();
        let _ = program.run_resumable();
        asked.join().unwrap()
    });
    assert!(matches!(outcome, Ok(RunOutcome::Suspended(_))));
}

/// Work done a step at a time, so the clock can be checked between two steps, gives what it gave whole. A long
/// BigInt's decimal text is made and read a step of digits at a time: the digits `num-bigint` gives, zeros inside a
/// step and a sign included. Base64 is read a step of text at a time: a step that ends inside a group of four, white
/// space, and the padding after the last step.
#[test]
fn work_done_in_steps_gives_the_same_result() {
    let o = Runtime::make().execute(
        r#"const zeros = "0".repeat(40000), nines = "9".repeat(30000)
        const text = "-" + nines + "1" + zeros + "7" + zeros
        const bytes = new Uint8Array(100000)
        for (let i = 0; i < bytes.length; i++) bytes[i] = i * 7 % 251
        const base64 = bytes.toBase64()
        const spaced = " " + base64.slice(0, 70000) + "\n" + base64.slice(70000)
        return [
            String(10n ** 40000n) === "1" + zeros,
            BigInt("1" + zeros) === 10n ** 40000n,
            String(BigInt(text)) === text,
            BigInt(nines) + 1n === 10n ** 30000n,
            base64.length > 2 * 65536 && base64.endsWith("=="),
            Uint8Array.fromBase64(spaced).toBase64() === base64,
            Uint8Array.fromBase64(base64.slice(0, 131073), { lastChunkHandling: "stop-before-partial" }).length,
        ]"#,
    );
    assert_eq!(
        o.json().unwrap(),
        serde_json::json!([true, true, true, true, true, true, 98304])
    );
}
