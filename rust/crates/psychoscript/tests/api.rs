//! Host-facing behavior the conformance cases do not cover: limits, diagnostics and the data boundary.

use std::sync::{Arc, Mutex};

use psychoscript::{
    Data, DiagnosticKind, HostFunction, HostString, HostValue, Json, Limits, ProgramOptions,
    Runtime, Translate, TranslateFunctions,
};
use serde_json::json;

fn run(rt: &Runtime, code: &str) -> psychoscript::Outcome {
    rt.execute(code)
}

/// A runtime whose `echo(value)` gives its argument back and keeps what it received; functions in arguments are
/// left out, as `JSON.stringify` does.
fn echo() -> (Runtime, Arc<Mutex<Vec<HostValue>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    let rt = Runtime::make()
        .translate(Translate {
            functions: TranslateFunctions::Drop,
            ..Translate::default()
        })
        .globals(move |_| {
            let kept = kept.clone();
            [(
                "echo",
                HostFunction::new(move |args, _| {
                    let v = args.into_iter().next().unwrap_or_default();
                    kept.lock().unwrap().push(v.clone());
                    v
                }),
            )]
        });
    (rt, seen)
}

#[test]
fn timeout_interrupts_busy_loops() {
    let rt = Runtime::make().limits(Limits {
        timeout_ms: Some(50),
        ..Limits::default()
    });
    let outcome = run(&rt, "try { while (true) {} } catch (e) { return 'caught' }");
    assert_eq!(
        outcome.result.unwrap_err().kind,
        DiagnosticKind::TimeoutExceeded
    );
}

#[test]
fn output_limit_truncates_result_and_logs() {
    let rt = Runtime::make().limits(Limits {
        max_output_bytes: Some(40),
        ..Limits::default()
    });
    let outcome = run(
        &rt,
        "for (let i = 0; i < 10; i++) console.log('line ' + i); return 'x'.repeat(100)",
    );
    assert!(outcome.truncated);
    let value = outcome.result.unwrap();
    assert!(
        value
            .as_string()
            .and_then(|s| s.as_str())
            .unwrap()
            .contains("[result truncated: 102 bytes")
    );
    assert_eq!(
        outcome.logs,
        vec!["[logs truncated: showing 0 of 10 lines]"]
    );
}

#[test]
fn host_arguments_and_results_are_copies() {
    let (rt, seen) = echo();
    let outcome = run(
        &rt,
        "const o = { a: 1, f() {}, u: undefined, n: [NaN] }; const r = echo(o); r.a = 2; return [o.a, r, 'u' in r]",
    );
    assert_eq!(
        outcome.result.unwrap(),
        json!([1, { "a": 2, "n": [null] }, true])
    );
    let seen = seen.lock().unwrap()[0].clone();
    assert!(matches!(seen.get("u"), Some(HostValue::Undefined)));
    assert!(seen.get("f").is_none());
    assert!(
        matches!(seen.get("n"), Some(HostValue::Array(n)) if matches!(n[..], [Some(HostValue::Number(x))] if x.is_nan()))
    );
}

#[test]
fn marked_functions_cross_as_markers_and_leave_json() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    let rt = Runtime::make()
        .translate(Translate {
            functions: TranslateFunctions::Mark,
            ..Translate::default()
        })
        .globals(move |_| {
            let kept = kept.clone();
            [(
                "view",
                HostFunction::new(move |args, _| {
                    kept.lock().unwrap().extend(args);
                    HostValue::Undefined
                }),
            )]
        });
    let outcome = run(
        &rt,
        "view({ type: 'button', onPress() {}, children: [{ onPress: () => 1 }, 2] })",
    );
    assert!(outcome.result.is_ok());
    let seen = seen.lock().unwrap()[0].clone();
    assert!(matches!(
        seen.get("onPress"),
        Some(HostValue::FunctionMarker)
    ));
    assert!(
        matches!(seen.get("children"), Some(HostValue::Array(c)) if matches!(&c[0], Some(o) if matches!(o.get("onPress"), Some(HostValue::FunctionMarker))))
    );
    assert_eq!(
        seen.to_json().unwrap(),
        json!({ "type": "button", "children": [{}, 2] })
    );
    assert_eq!(
        HostValue::array([HostValue::FunctionMarker])
            .to_json()
            .unwrap(),
        json!([null])
    );
    // The result marks its functions too.
    let result = run(
        &rt,
        "return { type: 'button', onPress() {}, children: [() => 1, 2] }",
    )
    .result
    .unwrap();
    assert_eq!(
        result,
        Data::Object(vec![
            ("type".into(), Data::from("button")),
            ("onPress".into(), Data::FunctionMarker),
            (
                "children".into(),
                Data::Array(vec![Data::FunctionMarker, Data::from(json!(2))])
            ),
        ])
    );
    assert_eq!(
        result.to_json(),
        json!({ "type": "button", "children": [null, 2] })
    );
    assert_eq!(
        result.to_json_string(),
        r#"{"type":"button","children":[null,2]}"#
    );
    assert_eq!(
        run(&rt, "return () => 1").result.unwrap(),
        Data::FunctionMarker
    );
}

#[test]
fn unsupported_syntax_has_a_location_at_compile_time() {
    let rt = Runtime::make();
    let code = "const a = 1\nconst B = class { static {} }";
    let d = rt.compile(code).expect_err("compile rejects static block");
    assert_eq!(d.kind, DiagnosticKind::UnsupportedSyntax);
    assert_eq!(d.location, Some((2, 19)));
    assert_eq!(d.suggestions.len(), 1);
    assert_eq!(
        d.message,
        "SyntaxError: Class static blocks are not supported. Assign static fields instead. (line 2, col 19)"
    );
    let exec_err = run(&rt, code).result.unwrap_err();
    assert_eq!(exec_err.kind, d.kind);
    assert_eq!(exec_err.location, d.location);
    assert_eq!(exec_err.message, d.message);
    assert_eq!(exec_err.suggestions, d.suggestions);

    // Unreached unsupported syntax fails at compile time too.
    let unreached = rt
        .compile("const f = () => { if (false) debugger }")
        .expect_err("compile rejects unreached debugger");
    assert_eq!(unreached.kind, DiagnosticKind::UnsupportedSyntax);
    assert_eq!(unreached.location, Some((1, 30)));
    assert_eq!(unreached.suggestions, d.suggestions);
}

#[test]
fn runtime_errors_report_their_location() {
    let d = run(&Runtime::make(), "const x = null\nreturn x.y")
        .result
        .unwrap_err();
    assert_eq!(d.kind, DiagnosticKind::ExecutionFailure);
    assert_eq!(d.location, Some((2, 8)));
    assert!(
        d.message_lossy()
            .starts_with("TypeError: Cannot read properties of null (reading 'y')")
    );
}

#[test]
fn deep_input_does_not_overflow() {
    let rt = Runtime::make();
    let nested = format!("return {}1{}", "(".repeat(1_000), ")".repeat(1_000));
    assert!(run(&rt, &nested).result.is_ok());
    let chain = format!("return {}1", "1+".repeat(100_000));
    assert_eq!(
        run(&rt, &chain).result.unwrap_err().kind,
        DiagnosticKind::ParseError
    );
    let recursion = run(&rt, "const f = (n) => [n].map((x) => f(x + 1)); f(0)")
        .result
        .unwrap_err();
    assert!(
        recursion
            .message_lossy()
            .contains("Maximum call stack size exceeded")
    );
}

#[test]
fn every_deep_form_compiles_without_overflow() {
    let rt = Runtime::make();
    let forms = [
        ("return ", "!", "1"),
        ("return ", "`${", "1}`"),
        ("return ", "() => ", "1"),
        ("let a = 1; ", "if (a) a = 1; else ", "a = 2; return a"),
        ("let a = 1;\n", "if (a)\n", "a = 2; return a"),
    ];
    for (head, form, tail) in forms {
        let code = format!("{head}{}{tail}", form.repeat(900));
        let code = code.replace("1}`", &format!("1{}", "}`".repeat(900)));
        assert!(run(&rt, &code).result.is_ok(), "{form:?}");
    }
}

#[test]
fn deep_programs_compile_off_a_small_caller_stack() {
    let code = format!("return {}1", "!".repeat(1_500));
    let result = std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(move || {
            let rt = Runtime::make();
            let program = rt.program(&code, &ProgramOptions::new());
            program.run().unwrap().json()
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(result.unwrap(), json!(true));
}

/// Programs nested far past the limit, some disguised from a cheap scan by `/`s that may be regexes or divisions, end
/// with a diagnostic or an outcome. A native stack overflow would abort this test process instead.
#[test]
fn deliberately_deep_programs_end_cleanly() {
    let n = 20_000;
    let parens = format!("{}1{}", "(".repeat(n), ")".repeat(n));
    let programs = [
        format!("return {parens}"),
        format!("return {}1", "!".repeat(n)),
        format!("return {}1", "typeof ".repeat(n)),
        format!("return {}1{}", "[".repeat(n), "]".repeat(n)),
        format!("return {}1{}", "`${".repeat(n), "}`".repeat(n)),
        format!("return {}1", "() => ".repeat(n)),
        format!("{}{}return 1", "{".repeat(n), "}".repeat(n)),
        format!("let a = 1; {}a = 2", "if (a) a = 1; else ".repeat(n / 2)),
        format!("let a = 1, g = 1; a++ / {parens} / g"),
        format!("let await = 1, g = 1; await / {parens} / g"),
        format!("function f(s) {{ if (s) {{}} /}}/.test(s); return {parens} }}"),
        format!("// note\u{2028}{parens}"),
        format!("return typeof\u{a0}{}1", "typeof\u{a0}".repeat(n)),
    ];
    std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(move || {
            let rt = Runtime::make();
            for code in &programs {
                let outcome = run(&rt, code);
                let ended = match &outcome.result {
                    Ok(_) => true,
                    Err(d) => d.kind == DiagnosticKind::ParseError,
                };
                assert!(ended, "{}: {:?}", &code[..40], outcome.result);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn bindings_are_globals_programs_can_shadow() {
    let mut bindings = serde_json::Map::new();
    bindings.insert("n".into(), Json::from(4));
    let outcome = Runtime::make().execute_with(
        "const m = n * 2; { const n = 1; return [m, n] }",
        &ProgramOptions::new().bindings(bindings),
    );
    assert_eq!(outcome.result.unwrap(), json!([8, 1]));
}

#[test]
fn string_building_does_not_alias() {
    let code = "let s = ''; const parts = []; for (let i = 0; i < 3; i++) { s += i; parts.push(s) } return parts";
    assert_eq!(
        run(&Runtime::make(), code).result.unwrap(),
        json!(["0", "01", "012"])
    );
}

/// Rust text can't hold a lone surrogate, so where the reference hands the host and the outcome the surrogate
/// itself, these get U+FFFD; inside the program it stays a surrogate.
#[test]
fn lone_surrogates_reach_the_host_unchanged() {
    let (rt, seen) = echo();
    let outcome = run(
        &rt,
        r#"const h = "\ud83d"
        const back = echo({ [h]: h + "x" })
        return [Object.keys(back)[0] === h, back[h] === h + "x", back[h].length, (h + "\ude00").isWellFormed()]"#,
    );
    assert_eq!(outcome.result.unwrap(), json!([true, true, 2, true]));
    let seen = seen.lock().unwrap()[0].clone();
    let HostValue::Object(fields) = seen else {
        panic!("not an object");
    };
    assert_eq!(fields[0].0, HostString::from_utf16(&[0xd83d]));
    assert!(!fields[0].0.is_well_formed());
    assert_eq!(fields[0].0.to_string_lossy(), "\u{fffd}");
    assert!(
        matches!(&fields[0].1, HostValue::String(s) if s.to_utf16().as_ref() == [0xd83d, u16::from(b'x')])
    );
}

#[test]
fn host_text_keeps_the_last_code_point() {
    let rt = Runtime::make().globals(|_| {
        [(
            "max",
            HostFunction::new_async(|_, _| async { Ok(HostValue::from("a\u{10ffff}b")) }),
        )]
    });
    let outcome = run(
        &rt,
        r#"const s = await max()
        return [s, s.length, s.codePointAt(1), s.isWellFormed(), s === "a\u{10ffff}b", JSON.stringify(s).length]"#,
    );
    assert_eq!(
        outcome.result.unwrap(),
        json!(["a\u{10ffff}b", 4, 0x10ffff, true, true, 6])
    );
}

#[test]
fn uncaught_lone_surrogates_are_kept_in_diagnostics() {
    let outcome = run(&Runtime::make(), r#"throw new TypeError("bad \udc00")"#);
    let d = outcome.result.unwrap_err();
    let expected: Vec<u16> = "TypeError: bad ".encode_utf16().chain([0xdc00]).collect();
    assert_eq!(d.message, HostString::from_utf16(&expected));
    assert_eq!(d.message_lossy(), "TypeError: bad \u{fffd}");
}

#[test]
fn sparse_arrays_visit_only_their_elements() {
    // The reference gives these results after walking all 30 million indexes, too slowly for a conformance case.
    let outcome = run(
        &Runtime::make(),
        r#"const a = []; a[30000000] = 2; a[1] = 1
        const b = []; b[30000000] = "z"; b[0] = "a"
        return [a.reduce((s, x) => s + x, 0), a.reduceRight((s, x, i) => s + "," + i, ""), a.some((x) => x === 2), a.every((x) => x > 0), [b].flat(), [0].flatMap(() => b)]"#,
    );
    assert_eq!(
        outcome.result.unwrap(),
        json!([3, ",30000000,1", true, true, ["a", "z"], ["a", "z"]])
    );
}

#[test]
fn built_ins_that_recurse_on_deep_values_throw_a_range_error_instead_of_overflowing() {
    // On the mobile wrapper's live-run thread, 1 MiB, in a debug build too: they stop at the run's stack budget.
    let deep = || {
        let rt = Runtime::make();
        [
            "let m = new Map(); for (let i = 0; i < 100000; i++) m = new Map([[m, m]]); return structuredClone(m)",
            "let a = []; for (let i = 0; i < 100000; i++) a = [{ a }]; return structuredClone(a)",
            "return JSON.parse('['.repeat(100000) + ']'.repeat(100000))",
            r#"return JSON.parse('{"a":'.repeat(100000) + '1' + '}'.repeat(100000))"#,
        ]
        .map(|code| run(&rt, code).result.unwrap_err().message_lossy())
    };
    let messages = std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(deep)
        .unwrap()
        .join()
        .unwrap();
    for m in messages {
        assert!(
            m.starts_with("RangeError: Maximum call stack size exceeded"),
            "{m}"
        );
    }
    // JSON 256 deep still parses within the budget, in a debug build too, nested in calls.
    let outcome = run(
        &Runtime::make(),
        r#"const parse = (n) => [JSON.parse("[".repeat(n) + "]".repeat(n)).length, typeof JSON.parse('{"a":'.repeat(n) + "1" + "}".repeat(n)).a]
        return [1].map(() => parse(256))[0]"#,
    );
    assert_eq!(outcome.result.unwrap(), json!([1, "object"]));
    // A structured clone of many objects copies each once, keeping what they share.
    let outcome = run(
        &Runtime::make(),
        "const shared = {}; const a = Array.from({ length: 200000 }, (_, i) => ({ i, shared }))
        const b = structuredClone(a); return [b.length, b[7].i, b[0].shared === b[199999].shared, b[0].shared !== shared]",
    );
    assert_eq!(outcome.result.unwrap(), json!([200000, 7, true, true]));
}

// A `HostString` keeps a short string inline and a longer one on the heap: the same text is one string, with one
// hash, however it was made and on either side of that length.
#[test]
fn host_strings_compare_and_hash_by_their_text() {
    let texts = [
        "",
        "a",
        "0123456789012345678901",
        "01234567890123456789012",
        "01234567890123456789\u{e9}",
        "012345678901234567890\u{e9}",
        "\u{1F600}\u{1F600}\u{1F600}\u{1F600}\u{1F600}\u{1F600}",
    ];
    for text in texts {
        let units: Vec<u16> = text.encode_utf16().collect();
        let forms = [
            HostString::from(text),
            HostString::from(text.to_owned()),
            HostString::from(&text.to_owned()),
            HostString::from_utf16(&units),
        ];
        for form in &forms {
            assert_eq!(form.as_str(), Some(text));
            assert_eq!(form, &forms[0]);
            assert_eq!(*form, text);
            assert_eq!(form.to_utf16().as_ref(), &units[..]);
            assert_eq!(form.clone().into_string().as_deref(), Ok(text));
        }
        let distinct: std::collections::HashSet<HostString> = forms.into_iter().collect();
        assert_eq!(distinct.len(), 1, "{text:?}");
    }
    let lone = HostString::from_utf16(&[0xd800]);
    assert_eq!(lone.as_str(), None);
    assert_ne!(lone, HostString::from(""));
    assert_eq!(lone.to_string_lossy(), "\u{fffd}");
    assert!(lone.into_string().is_err());
}

// The cycle check skips its walk for an object nothing holds, so whatever puts a value inside an array, an arguments
// object, a plain object or an error has to say so: storing that container back into the value is still refused,
// as the reference refuses it. Each value below reaches its container without having been inside one before.
#[test]
fn a_cycle_is_refused_however_the_value_got_inside_its_container() {
    let rt = Runtime::make().globals(|_| {
        [(
            "give",
            HostFunction::new(|_, _| {
                let inner = HostValue::object([("n", HostValue::Number(1.0))]);
                HostValue::object([
                    ("inner", inner),
                    ("list", HostValue::array([HostValue::array([])])),
                ])
            }),
        )]
    });
    let outcome = run(
        &rt,
        r#"const from = (x) => { const s = new Set(); s.add(x); return s }
        const makers = {
            "literal field": (x) => ({ x }),
            "computed field": (x) => ({ ["k" + 1]: x }),
            "class field": (x) => new (class { f = x })(),
            "member write": (x) => { const o = {}; o.x = x; return o },
            "array literal": (x) => [x],
            "array literal after a spread": (x) => [...[], x],
            "index write": (x) => { const a = []; a[0] = x; return a },
            "index write past the end": (x) => { const a = []; a[3] = x; return a },
            "sparse index write": (x) => { const a = []; a[4000000000] = x; return a },
            "push": (x) => { const a = []; a.push(x); return a },
            "unshift": (x) => { const a = []; a.unshift(x); return a },
            "splice": (x) => { const a = [0]; a.splice(0, 1, x); return a },
            "fill": (x) => [0].fill(x),
            "with": (x) => [0].with(0, x),
            "toSpliced": (x) => [0].toSpliced(0, 1, x),
            "concat": (x) => [].concat(x),
            "Array.of": (x) => Array.of(x),
            "map": (x) => [0].map(() => x),
            "flatMap": (x) => [0].flatMap(() => x),
            "Array.from an iterable": (x) => Array.from(from(x)),
            "Array.from with a mapper": (x) => Array.from([0], () => x),
            "Array.from an array-like": (x) => Array.from({ length: 1 }, () => x),
            "array spread": (x) => [...from(x)],
            "array rest pattern": (x) => { const [...r] = from(x); return r },
            "iterator toArray": (x) => from(x).values().toArray(),
            "iterator result": (x) => from(x).values().next(),
            "generator result": (x) => (function* () { yield x })().next(),
            "arguments": (x) => (function () { return arguments })(x),
            "arguments write": (x) => (function () { arguments[0] = x; return arguments })(0),
            "rest parameter": (x) => ((...r) => r)(x),
            "Object.groupBy": (x) => Object.groupBy(from(x), () => "k"),
            "Map.groupBy": (x) => Map.groupBy(from(x), () => "k").get("k"),
            "AggregateError": (x) => new AggregateError(from(x)),
            "JSON.parse reviver": (x) => JSON.parse('{"a":1}', (k, v) => (k === "a" ? x : v)),
            "Promise.all": (x) => Promise.all(from(x)),
            "Promise.allSettled": (x) => Promise.allSettled(from(x)),
        }
        const accepted = []
        const refused = (name, store) => {
            try { store(); accepted.push(name) } catch (e) { if (!e.message.includes("circular")) accepted.push(name + ": " + e.message) }
        }
        for (const [name, make] of Object.entries(makers)) {
            const x = {}
            const made = await make(x)
            refused(name, () => (x.back = made))
        }
        const object = give(), array = give()
        refused("a host object's field", () => (object.inner.back = object))
        refused("a host array's item", () => array.list[0].push(array))
        ;((strings) => refused("a template's raw strings", () => strings.raw.push(strings)))`a`
        refused("a lazy built-in's method", () => (Symbol.prototype[Symbol.toPrimitive].self = Symbol.prototype))
        return accepted"#,
    );
    assert_eq!(outcome.result.unwrap(), json!([]));
}

// What the inline property read leaves to the full read (an accessor a built-in serves, a getter, a sparse array's
// length), and what a small spread copies as any spread does (a symbol key, more than 8 properties, over an accessor).
#[test]
fn small_object_fast_paths_preserve_edge_cases() {
    let outcome = run(
        &Runtime::make(),
        r#"const t = (f) => { try { return f() } catch (e) { return e.name } }
        const proto = { get v() { return "getter" } }
        const own = Object.create(proto, { v: { value: "own" } })
        const sparse = []
        sparse[4000000000] = 1
        const sym = Symbol.iterator
        const spreadSym = { ...{ a: 1, [sym]: 99, 2: "two", 0: "zero" } }
        const spreadBig = { x: 0, ...{ a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8, i: 9 } }
        const overAccessor = { get y() { return 10 }, ...{ y: 20, z: 30 } }
        return [
            t(() => Map.prototype.size), t(() => Symbol.prototype.description),
            own.v, Object.create(proto).v, { get g() { return this.k }, k: 7 }.g,
            [1, 2, 3].length, sparse.length,
            overAccessor.y, overAccessor.z, Object.keys(spreadSym), spreadSym[sym], Object.keys(spreadBig).length,
        ]"#,
    );
    assert_eq!(
        outcome.result.unwrap(),
        json!([
            "TypeError",
            "TypeError",
            "own",
            "getter",
            7,
            3,
            4000000001u64,
            20,
            30,
            ["0", "2", "a"],
            99,
            10
        ])
    );
}

// What the inline paths for an element read, a method read, a literal's field, a push of one value and a bitwise
// operator leave to the full path, with the answers the full path gives: a hole and a key that is no index, a getter
// and an inherited method, a field over an accessor (with and without the index of a wide object), an array that
// can't grow or would hold itself, and operands that aren't two int32s.
#[test]
fn inline_reads_fields_pushes_and_bitwise_operators_preserve_edge_cases() {
    let outcome = run(
        &Runtime::make(),
        r#"const t = (f) => { try { return f() } catch (e) { return e.name + ": " + e.message } }
        const at = (a, i) => a[i]
        const hole = [1, , 3]
        const inherited = t(() => {
            Array.prototype[1] = "inherited"
            const r = at([0, , 2], 1)
            delete Array.prototype[1]
            return r
        })
        const sparse = []
        sparse[4000000000] = "far"
        const bytes = new Uint8Array([5, 6])
        const args = (function () { return at(arguments, 1) })(7, 8)
        const elems = [
            at(hole, 0), at(hole, 1) === undefined, at(hole, 2), at(hole, 3) === undefined,
            at(hole, -1) === undefined, at(hole, 0.5) === undefined, at(hole, -0), at(hole, "2"),
            at(hole, NaN) === undefined, at(hole, 4294967295) === undefined, inherited, at(sparse, 4000000000),
            at(sparse, 0) === undefined, at(Object.freeze([9]), 0), at(bytes, 1), at(bytes, 2) === undefined, args,
            at("str", 1), t(() => at(null, 0)),
        ]
        const getter = { get m() { return () => "getter" } }
        const base = { get v() { return () => "inherited getter" } }
        const own = Object.create(base, { v: { value: () => "own" } })
        const self = { k: 7, m() { return this.k } }
        const methods = [
            getter.m(), own.v(), Object.create(base).v(), self.m(), Math.max(1, 2), JSON.stringify([1]),
            t(() => ({ m: 1 }).m()), t(() => ({}).m()), [3, 1, 2].slice(1).length, new Map([[1, 2]]).get(1),
            t(() => Map.prototype.size()), t(() => Symbol.prototype.description()),
        ]
        const over = { get x() { return 1 }, x: 2 }
        const wide = {
            a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8, i: 9, j: 10, k: 11, l: 12,
            get m() { return 13 }, n: 14, m: 15, a: 16,
        }
        const fields = [
            over.x, Object.getOwnPropertyDescriptor(over, "x"), Object.keys({ a: 1, b: 2, a: 3 }),
            ({ a: 1, b: 2, a: 3 }).a, wide.m, wide.a, Object.getOwnPropertyDescriptor(wide, "m"),
            Object.keys(wide).join(""), ({ 1: "one", b: 2, 0: "zero" })[1], Object.keys({ 1: "one", b: 2, 0: "zero" }),
        ]
        const cyc = []
        const holder = { cyc }
        const far = []
        far[4000000000] = 1
        const pushes = [
            [].push(1), [1, 2].push(3), [].push(), [].push(1, 2), t(() => Object.freeze([1]).push(2)),
            t(() => Object.seal([1]).push(2)), t(() => Object.preventExtensions([]).push(2)),
            t(() => Array.prototype.push.call({}, 1)), t(() => cyc.push(holder)), t(() => cyc.push(cyc)), cyc.length,
            t(() => far.push(2)), far.length,
            t(() => { const a = [1, , 3]; a.push(4); return a.length + ":" + (1 in a) }),
        ]
        const and = (a, b) => a & b, or = (a, b) => a | b, xor = (a, b) => a ^ b
        const shl = (a, b) => a << b, shr = (a, b) => a >> b, ushr = (a, b) => a >>> b
        const bits = [
            and(15, 7), or(4, 2), xor(5, 3), shl(1, 3), shr(-8, 1), ushr(-1, 28), shl(1, 31), shl(1, 32), shl(1, -1),
            ushr(-1, 0), ushr(-1, 32), or(2 ** 32 + 5, 0), or(NaN, 0), or(5.9, 0), or(-5.9, 0), and("6", 3),
            or(Infinity, 1), shr(2 ** 31, 1), ushr(2 ** 31, 1), xor(-0, 0), shr(-1, 33), t(() => and(1n, 1)),
            or(true, 2), or(null, 4), or(undefined, 8), String(and(3n, 5n)),
        ]
        return [elems, methods, fields, pushes, bits]"#,
    );
    let expected = r#"[
        [1, true, 3, true, true, true, 1, 3, true, true, "inherited", "far", true, 9, 6, true, 8, "t",
            "TypeError: Cannot read properties of null (reading '0')."],
        ["getter", "own", "inherited getter", 7, 2, "[1]", "TypeError: The called value is not a function.",
            "TypeError: The called value is not a function.", 2, 2,
            "TypeError: Map.prototype.size called on incompatible receiver a data object.",
            "TypeError: Symbol.prototype.description requires that 'this' be a Symbol."],
        [2, {"value": 2, "writable": true, "enumerable": true, "configurable": true}, ["a", "b"], 3, 15, 16,
            {"value": 15, "writable": true, "enumerable": true, "configurable": true}, "abcdefghijklmn", "one",
            ["0", "1", "b"]],
        [1, 3, 0, 2, "TypeError: Cannot add property 1, object is not extensible.",
            "TypeError: Cannot add property 1, object is not extensible.",
            "TypeError: Cannot add property 0, object is not extensible.",
            "TypeError: Array.prototype.push called on incompatible receiver a data object.",
            "TypeError: Array.push result contains a circular value.",
            "TypeError: Array.push result contains a circular value.", 0, 4000000002, 4000000002, "4:false"],
        [7, 6, 6, 8, -4, 15, -2147483648, 1, -2147483648, 4294967295, 4294967295, 5, 0, 5, -5, 2, 1, -1073741824,
            1073741824, 0, -1, "TypeError: Cannot mix BigInt and other types, use explicit conversions.", 3, 4, 8,
            "1"]
    ]"#;
    let expected: serde_json::Value = serde_json::from_str(expected).unwrap();
    assert_eq!(outcome.result.unwrap(), expected);
}

#[test]
fn sort_fast_path_preserves_bound_comparators() {
    let rt = Runtime::make();
    let outcome = run(
        &rt,
        r#"function cmp(sign, a, b) { return sign * (a - b) }
        return [
            [3, 1, 4, 2].sort(cmp.bind(null, 1)),
            [3, 1, 4, 2].sort(cmp.bind(null, -1)),
        ]"#,
    );
    assert_eq!(outcome.result.unwrap(), json!([[1, 2, 3, 4], [4, 3, 2, 1]]));
}

// A comparator the sort calls directly returns numbers in place (`Op::Return`); one that takes rest arguments never
// does. Both see the same pairs in the same order, whatever the comparator answers, and sort alike.
#[test]
fn sort_fast_path_compares_the_pairs_the_slow_path_does() {
    let outcome = run(
        &Runtime::make(),
        r#"const out = []
        for (const n of [2, 3, 8, 33, 100]) {
            const data = Array.from({ length: n }, (_, i) => (i * 7919) % 101)
            // Inconsistent on purpose, with zeros, NaN, -0 and non-numbers among its answers.
            const answer = (a, b) => {
                const k = (a * 7 + b * 13) % 9
                return k === 0 ? NaN : k === 1 ? -0 : k === 2 ? a > b : k === 3 ? "1" : k - 6
            }
            const fast = [], slow = []
            const x = data.slice().sort((a, b) => { fast.push(a, b); return answer(a, b) })
            const y = data.slice().sort((...r) => { slow.push(r[0], r[1]); return answer(r[0], r[1]) })
            out.push(fast.length > 0 && fast.join() === slow.join() && x.join() === y.join())
        }
        return [out, [1, 2, 3, 4, 5].sort(() => 1), [1, 2, 3, 4, 5].sort(() => NaN), [3, 1, 2].sort((a, b) => a - b)]"#,
    );
    assert_eq!(
        outcome.result.unwrap(),
        json!([
            [true, true, true, true, true],
            [5, 4, 3, 2, 1],
            [1, 2, 3, 4, 5],
            [1, 2, 3]
        ])
    );
}

// The comparator's frame is entered anew for every pair: its locals and a parameter past the two arguments start
// undefined, a closure keeps the pair of its own call, and a `finally` runs each time.
#[test]
fn sort_fast_path_starts_each_comparison_in_a_fresh_frame() {
    let outcome = run(
        &Runtime::make(),
        r#"const stale = [], kept = []
        let finals = 0
        const sorted = [5, 3, 8, 1, 9, 2, 7, 4, 6, 0].sort(function (a, b, extra) {
            var seen
            if (seen !== undefined || extra !== undefined) stale.push([a, b])
            seen = extra = a
            kept.push([() => a - b, a - b])
            try { return a - b } finally { finals++ }
        })
        return [sorted, stale, kept.length === finals, kept.every(([f, want]) => f() === want)]"#,
    );
    assert_eq!(
        outcome.result.unwrap(),
        json!([[0, 1, 2, 3, 4, 5, 6, 7, 8, 9], [], true, true])
    );
}

// `<`, `>`, `<=` and `>=` on two strings, as values and as branch conditions: ASCII compares bytes, anything else
// UTF-16 code units, where U+FFFF sorts after an astral character, whose UTF-8 sorts last.
#[test]
fn string_comparisons_order_by_utf16_code_unit() {
    let outcome = run(
        &Runtime::make(),
        r#"const pairs = [["a", "b"], ["b", "a"], ["a", "a"], ["", "a"], ["Z", "a"], ["a", "ab"], ["\u{1F600}", "\uFFFF"], ["\uFFFF", "\u{1F600}"], ["a", "\u00e9"], ["\u00e9", "z"]]
        return pairs.map(([x, y]) => {
            let branch = ""
            if (x < y) branch += "<"
            if (x > y) branch += ">"
            if (x <= y) branch += "l"
            if (x >= y) branch += "g"
            const v = [x < y, x > y, x <= y, x >= y]
            const value = (v[0] ? "<" : "") + (v[1] ? ">" : "") + (v[2] ? "l" : "") + (v[3] ? "g" : "")
            return branch === value ? branch : [branch, value]
        })"#,
    );
    assert_eq!(
        outcome.result.unwrap(),
        json!(["<l", ">g", "lg", "<l", "<l", "<l", "<l", ">g", "<l", ">g"])
    );
}
