//! Regular expression backtracking and global match loops are bounded by `timeout_ms` and `slice_ms`.

use psychoscript::{Clock, DiagnosticKind, Limits, Runtime};
use serde_json::json;

/// The three searches of `regress` (ASCII, UTF-16, UCS-2), a large subject, and `try/catch` (the stop can't be
/// caught). Then searches that backtrack little and work long between two backtracks, which a count of backtracks
/// doesn't stop: a lookahead that scans ahead at every position, an exact repeat tried at every start, and a long
/// backreference compared at every length.
const CATASTROPHIC: &[&str] = &[
    r#"return /(a|a)*b/.test("a".repeat(28))"#,
    r#"return /(a+)+$/u.test("é" + "a".repeat(40) + "!")"#,
    r#"return /(a+)+$/.test("é" + "a".repeat(40) + "!")"#,
    r#"return /(a+)+$/.test(" ".repeat(500_000) + "a".repeat(40) + "!")"#,
    r#"try { return /(a+)+$/.test("a".repeat(40) + "!") } catch (e) { return String(e) }"#,
    r#"return /(?:(?=a*$)a)*b/.test("a".repeat(1 << 18))"#,
    r#"return /(?:a{1000}){1000}b/.test("a".repeat(1 << 20))"#,
    r#"return /(a+)\1b/.test("a".repeat(1 << 22))"#,
];

fn timeout(ms: u64, clock: Clock) -> Limits {
    Limits {
        timeout_ms: Some(ms),
        clock,
        ..Limits::default()
    }
}

fn slice(ms: u64, clock: Clock) -> Limits {
    Limits {
        slice_ms: Some(ms),
        clock,
        ..Limits::default()
    }
}

fn stops(code: &str, limits: Limits, kind: DiagnosticKind) {
    let o = Runtime::make().limits(limits).execute(code);
    assert!(
        matches!(&o.result, Err(d) if d.kind == kind),
        "{code}: {:?}",
        o.result
    );
}

#[test]
fn catastrophic_backtracking_stops_at_timeout_and_slice() {
    for code in CATASTROPHIC {
        stops(
            code,
            timeout(100, Clock::Wall),
            DiagnosticKind::TimeoutExceeded,
        );
    }
    // The other clock and limit: each has its own reading of the time left.
    for (limits, kind) in [
        (
            timeout(100, Clock::ThreadCpu),
            DiagnosticKind::TimeoutExceeded,
        ),
        (slice(50, Clock::Wall), DiagnosticKind::SliceExceeded),
        (slice(50, Clock::ThreadCpu), DiagnosticKind::SliceExceeded),
    ] {
        stops(CATASTROPHIC[1], limits, kind);
    }
}

/// Loops of matches, and compiles: the limits are looked at before each compile (as a constructor's argument, and
/// as the pattern a string method compiles), so a loop shorter than bytecode `FUEL` stops, and during the parse of
/// one, which takes long by what the pattern holds (a class folded for case at each of 10,000 places, in either
/// reading of a pattern).
#[test]
fn matches_and_compiles_stop_at_the_limit() {
    for code in [
        r#"return "a".repeat(5_000_000).match(/a/g).length"#,
        r#"return [..."a".repeat(5_000_000).matchAll(/a/g)].length"#,
        r#"return "a".repeat(5_000_000).replace(/a/g, "b").length"#,
        r#"return "a".repeat(5_000_000).split(/a/).length"#,
        r#"const p = "(?:ab|cd)".repeat(500); for (let i = 0; i < 10_000; i++) new RegExp(p)"#,
        r#"const p = "(?:ab|cd)".repeat(500); for (let i = 0; i < 10_000; i++) "x".search(p)"#,
        r#"return new RegExp("[\\S\\W]".repeat(10000), "iv")"#,
        r#"return new RegExp("\\S".repeat(32000), "iu")"#,
    ] {
        stops(
            code,
            slice(50, Clock::ThreadCpu),
            DiagnosticKind::SliceExceeded,
        );
    }
}

#[test]
fn finite_backtracking_past_the_first_check_finishes() {
    // About 2^16 backtracks, past the first check (after 2^14 steps): the search goes on until done.
    let code = r#"const s = "a".repeat(16) + "!"
        const t = "a".repeat(16) + "c" + "aaab"
        return [/(a+)+$/.test(s), /(a+)+$/u.test("é" + s), s.search(/(a+)+$/), /(a+)+b/.exec(t), s.replace(/(a+)+$/, "-")]"#;
    let expected = json!([false, false, -1, ["aaab", "aaa"], "a".repeat(16) + "!"]);
    for limits in [
        Limits::default(),
        timeout(60_000, Clock::Wall),
        slice(60_000, Clock::ThreadCpu),
    ] {
        let o = Runtime::make().limits(limits).execute(code);
        assert_eq!(o.result.unwrap(), expected);
    }
}

/// What a pattern may not be. The pinned `regress` bounds two things no limit of a run can: a pattern of very many
/// alternatives compiles, and tries them in their order (the tree of an alternation was nested one alternative deep
/// at a time, and about ten thousand overflowed a 2 MiB stack, which aborts the host's process); and a pattern whose
/// classes hold too much is refused (10,000 of `\p{RGI_Emoji}`, 130 KB, took 5 GiB to compile). And a run with a time
/// limit refuses a pattern longer than 64 KiB (`Limits::max_regex_pattern_length`), where one without takes the 188 KB
/// of alternatives as `dev` does: what follows a pattern's parse can't be interrupted.
#[test]
fn a_pattern_neither_overflows_the_stack_nor_fills_memory() {
    let o = Runtime::make().execute(
        r#"const re = new RegExp(Array.from({ length: 30000 }, (_, i) => "n" + (i + 1)).join("|"))
        let refused
        try { new RegExp("\\p{RGI_Emoji}".repeat(10000), "v") } catch (e) { refused = String(e.message) }
        return [re.exec("--n12345")[0], re.test("n30000"), re.test("m"), /class size/.test(refused), new RegExp("^\\p{RGI_Emoji}+$", "v").test("👍🏽")]"#,
    );
    assert_eq!(o.json().unwrap(), json!(["n1", true, false, true, true]));
    let o = Runtime::make().limits(timeout(60_000, Clock::Wall)).execute(
        r#"const refused = (make) => { try { make(); return false } catch (e) { return e instanceof SyntaxError && /longer than the 65536 /.test(e.message) } }
        return [new RegExp("a".repeat(65536)).source.length, refused(() => new RegExp("a".repeat(65537))), refused(() => "x".search("a".repeat(65537)))]"#,
    );
    assert_eq!(o.json().unwrap(), json!([65536, true, true]));
}
