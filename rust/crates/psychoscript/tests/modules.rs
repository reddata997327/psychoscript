//! Linked ES modules against the reference's recording (`conformance/modules.json` from `bun conformance/modules.ts`),
//! plus Rust-only checks (`Call::location`, `Call::module`, `HostError::located` in host-marked sources, and snapshot
//! validation with linked modules and internal globals).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use psychoscript::{
    CompileOptions, Diagnostic, Failure, HostError, HostFunction, HostValue, Json, Module,
    Namespace, Outcome, ProgramOptions, Resolved, RunOutcome, Runtime, Source, Sources, to_bytes,
};
use serde_json::json;

#[derive(Default)]
struct WaitState {
    resumed: bool,
    started: bool,
    wakers: Vec<Waker>,
}

#[derive(Clone, Default)]
struct State {
    log: Arc<Mutex<Vec<Json>>>,
    wait: Arc<(Mutex<WaitState>, Condvar)>,
}

impl State {
    fn push(&self, entry: Json) {
        self.log.lock().unwrap().push(entry);
    }

    fn wait_started(&self) {
        let (m, c) = &*self.wait;
        let mut s = m.lock().unwrap();
        while !s.started {
            s = c.wait_timeout(s, Duration::from_millis(10)).unwrap().0;
        }
    }

    fn mark_resumed(&self) {
        let (m, c) = &*self.wait;
        let mut s = m.lock().unwrap();
        s.resumed = true;
        for w in s.wakers.drain(..) {
            w.wake();
        }
        c.notify_all();
    }

    fn pending(&self, value: f64) -> Pending {
        let (m, c) = &*self.wait;
        let mut s = m.lock().unwrap();
        if !s.resumed {
            s.started = true;
            c.notify_all();
        }
        Pending {
            wait: self.wait.clone(),
            value,
        }
    }
}

struct Pending {
    wait: Arc<(Mutex<WaitState>, Condvar)>,
    value: f64,
}

impl Future for Pending {
    type Output = psychoscript::HostResult;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut s = self.wait.0.lock().unwrap();
        if s.resumed {
            return Poll::Ready(Ok(HostValue::Number(self.value)));
        }
        s.wakers.push(cx.waker().clone());
        Poll::Pending
    }
}

fn fixture() -> Json {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../conformance/modules.json"
    ))
    .expect("conformance/modules.json");
    serde_json::from_str(&text).expect("valid modules.json")
}

fn build_modules(spec: &Json) -> Vec<(String, Module)> {
    let Some(obj) = spec.as_object() else {
        return Vec::new();
    };
    obj.iter()
        .map(|(key, val)| {
            let internal = val["internal"].as_bool().unwrap_or(false);
            let m = match val["kind"].as_str().unwrap_or("") {
                "global" => Module::global(val["name"].as_str().unwrap_or("")),
                "source" => {
                    let code = val["code"].as_str().unwrap_or("");
                    let m = if val["host"].as_bool().unwrap_or(false) {
                        Module::host_source(code)
                    } else {
                        Module::source(code)
                    };
                    match val["typescript"].as_bool() {
                        Some(ts) => m.typescript(ts),
                        None => m,
                    }
                }
                other => panic!("unknown module kind {other}"),
            };
            (key.clone(), if internal { m.internal() } else { m })
        })
        .collect()
}

fn build_sources(entry: &Json) -> Sources {
    Sources {
        entry: entry["entry"].as_str().unwrap().to_owned(),
        sources: entry["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                let mut src = Source::new(s["name"].as_str().unwrap(), s["code"].as_str().unwrap());
                src.host = s["host"].as_bool().unwrap_or(false);
                src.internal = s["internal"].as_bool().unwrap_or(false);
                if let Some(ts) = s["typescript"].as_bool() {
                    src.typescript = ts;
                }
                src
            })
            .collect(),
    }
}

fn str_arg(args: &[HostValue]) -> String {
    args.first()
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned()
}

fn make_runtime(state: &State, modules: Vec<(String, Module)>) -> Runtime {
    let s1 = state.clone();
    let s2 = state.clone();
    Runtime::make()
        .modules(modules)
        .globals(move |_| {
            let s_rec = s1.clone();
            let record = HostFunction::new(move |args, _| {
                s_rec.push(json!(str_arg(&args)));
                HostValue::Undefined
            });
            let pub_fn = HostFunction::new(|_, _| HostValue::from("public"));
            let load = HostFunction::new_async(|args, _| {
                let n = args.first().and_then(HostValue::as_f64).unwrap_or(0.0);
                async move { Ok(HostValue::Number(n)) }
            })
            .idempotent();
            let bun = HostValue::object([(
                "file",
                HostValue::from(HostFunction::new(|args, _| {
                    HostValue::object([("name", HostValue::from(str_arg(&args)))])
                })),
            )]);
            let api = Namespace::new(
                |path| {
                    Ok(if path.is_empty() {
                        vec!["ping".into()]
                    } else {
                        vec![]
                    })
                },
                |path| {
                    if path.len() == 1 && path[0] == "ping" {
                        Resolved::Function(HostFunction::new(|_, _| HostValue::from("ns-pong")))
                    } else {
                        let joined: Vec<String> = path
                            .iter()
                            .map(|p| p.to_string_lossy().into_owned())
                            .collect();
                        Resolved::Missing(Failure::new(
                            "NotFound",
                            format!("No api.{}", joined.join(".")),
                        ))
                    }
                },
            );
            [
                ("record", HostValue::from(record)),
                ("pub", HostValue::from(pub_fn)),
                ("load", HostValue::from(load)),
                ("Bun", bun),
                ("api", HostValue::from(api)),
            ]
        })
        .internal_globals(move |_| {
            let (s_reg, s_emit, s_wait) = (s2.clone(), s2.clone(), s2.clone());
            let secret =
                HostFunction::new(|args, _| HostValue::from(format!("secret:{}", str_arg(&args))));
            let host_api = HostValue::object([
                (
                    "ping",
                    HostValue::from(HostFunction::new(|_, _| HostValue::from("pong"))),
                ),
                (
                    "register",
                    HostValue::from(HostFunction::new(move |args, _| {
                        s_reg.push(json!(["register", str_arg(&args)]));
                        HostValue::Undefined
                    })),
                ),
                (
                    "emit",
                    HostValue::from(HostFunction::new(move |args, _| {
                        s_emit.push(json!(["emit", str_arg(&args)]));
                        HostValue::Undefined
                    })),
                ),
            ]);
            let wait = HostFunction::new_async(move |args, _| {
                let n = args.first().and_then(HostValue::as_f64).unwrap_or(0.0);
                s_wait.pending(n * 10.0)
            })
            .idempotent();
            [
                ("__secret", HostValue::from(secret)),
                ("__hostApi", host_api),
                ("__wait", HostValue::from(wait)),
            ]
        })
}

fn diag_json(d: &Diagnostic) -> Json {
    let mut map = serde_json::Map::new();
    map.insert("kind".into(), json!(d.kind.name()));
    map.insert("message".into(), json!(d.message_lossy()));
    if let Some((line, column)) = d.location {
        let mut loc = serde_json::Map::new();
        if let Some(m) = &d.module {
            loc.insert("module".into(), json!(m));
        }
        loc.insert("line".into(), json!(line));
        loc.insert("column".into(), json!(column));
        map.insert("location".into(), Json::Object(loc));
    }
    if !d.suggestions.is_empty() {
        map.insert("suggestions".into(), json!(d.suggestions_lossy()));
    }
    Json::Object(map)
}

fn outcome_json(o: &Outcome) -> Json {
    let mut map = serde_json::Map::new();
    match &o.result {
        Ok(v) => {
            map.insert("ok".into(), json!(true));
            map.insert("value".into(), v.to_json());
        }
        Err(d) => {
            map.insert("ok".into(), json!(false));
            map.insert("error".into(), diag_json(d));
        }
    }
    if !o.warnings.is_empty() {
        map.insert(
            "warnings".into(),
            Json::Array(o.warnings.iter().map(diag_json).collect()),
        );
    }
    if !o.logs.is_empty() {
        map.insert("logs".into(), json!(o.log_lines()));
    }
    if o.truncated {
        map.insert("truncated".into(), json!(true));
    }
    map.insert("metadata".into(), o.metadata.to_json());
    Json::Object(map)
}

#[test]
fn linked_modules_match_reference_executes() {
    let fixture = fixture();
    let cases = fixture["executes"].as_array().unwrap();
    assert!(cases.len() >= 18);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let state = State::default();
        let rt = make_runtime(&state, build_modules(&case["modules"]));
        let sources = build_sources(case);
        let ts = case["typescript"].as_bool().unwrap_or(false);
        if case["compiled"] == json!(true) {
            let compiled = if ts {
                rt.compile_with(&sources, &CompileOptions::new().typescript(true))
            } else {
                rt.compile(&sources)
            };
            if case["compile"]["ok"] == json!(true) {
                let compiled = compiled.unwrap_or_else(|e| panic!("{name}: compile failed: {e:?}"));
                assert_eq!(
                    outcome_json(&rt.execute(&compiled)),
                    case["outcome"],
                    "{name} (first)"
                );
                assert_eq!(
                    outcome_json(&rt.execute(&compiled)),
                    case["again"],
                    "{name} (again)"
                );
            } else {
                assert_eq!(
                    diag_json(&compiled.expect_err(name)),
                    case["compile"]["error"],
                    "{name}"
                );
            }
        } else {
            let outcome = if ts {
                rt.execute_with(&sources, &ProgramOptions::new().typescript(true))
            } else {
                rt.execute(&sources)
            };
            assert_eq!(outcome_json(&outcome), case["outcome"], "{name}");
        }
        assert_eq!(
            Json::Array(state.log.lock().unwrap().clone()),
            case["log"],
            "{name} log"
        );
    }
}

#[test]
fn linked_modules_match_reference_suspensions() {
    let fixture = fixture();
    for case in fixture["suspensions"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let state = State::default();
        let rt = make_runtime(&state, build_modules(&case["modules"]));
        let sources = build_sources(case);

        let (rt_ref, sources_ref) = (&rt, &sources);
        let (reply, ran) = std::thread::scope(|s| {
            let (tx, rx) = std::sync::mpsc::channel();
            let running = s.spawn(move || {
                let program = rt_ref.program(sources_ref, &ProgramOptions::default());
                tx.send(program.suspender()).unwrap();
                program.run_resumable().expect("not interrupted")
            });
            let suspender = rx.recv().unwrap();
            state.wait_started();
            (
                suspender.suspend(None).expect("suspend ok"),
                running.join().unwrap(),
            )
        });
        let RunOutcome::Suspended(saved) = reply else {
            panic!("{name}: expected Suspended");
        };
        assert!(matches!(ran, RunOutcome::Suspended(_)));

        let bytes = to_bytes(&saved.state);
        state.mark_resumed();
        let resumed = rt
            .resume_bytes(&bytes)
            .expect("resume ok")
            .run()
            .expect("not interrupted");
        assert_eq!(outcome_json(&resumed), case["resume"], "{name} resume");
        assert_eq!(
            Json::Array(state.log.lock().unwrap().clone()),
            case["log"],
            "{name} log"
        );

        // Mismatched internal_globals, tampered code, and forged host flags are refused.
        let wrong = Runtime::make().modules(build_modules(&case["modules"]));
        assert!(wrong.resume_bytes(&bytes).is_err());

        let mut tampered_code = saved.state.clone();
        let first_code = tampered_code.0["header"]["source"]["sources"][0]["code"]
            .as_str()
            .unwrap()
            .to_owned();
        tampered_code.0["header"]["source"]["sources"][0]["code"] = json!(format!("{first_code} "));
        assert!(rt.resume(&tampered_code).is_err());

        let mut forged_host = saved.state.clone();
        forged_host.0["header"]["source"]["sources"][1]["host"] = json!(true);
        assert!(rt.resume(&forged_host).is_err());
    }
}

#[test]
fn host_sources_redirect_call_location_module_and_located_host_errors() {
    let rt = Runtime::make()
        .internal_globals(|_| {
            let site = HostFunction::new(|_, call| {
                let (line, col) = call.location().unwrap_or((0, 0));
                HostValue::Array(vec![
                    Some(HostValue::from(call.module().unwrap_or("<none>"))),
                    Some(HostValue::from(line as f64)),
                    Some(HostValue::from(col as f64)),
                ])
            });
            let sync_fail = HostFunction::new(|_, _| -> psychoscript::HostResult {
                Err(HostError::located("Error", "denied"))
            });
            let async_fail = HostFunction::new_async(|_, _| async move {
                let HostValue::Located(mut e) = HostError::located("Error", "denied-async") else {
                    unreachable!()
                };
                e.fields.push(("kind".into(), HostValue::from("CapabilityDenied")));
                Err(HostValue::Located(e))
            });
            [
                ("__site", HostValue::from(site)),
                ("__syncFail", HostValue::from(sync_fail)),
                ("__asyncFail", HostValue::from(async_fail)),
            ]
        })
        .modules([(
            "opencode:plugin",
            Module::host_source(
                "export const here = () => __site()\nexport const failSync = () => __syncFail()\nexport const failAsync = async () => await __asyncFail()\n",
            ),
        )]);

    let v = rt
        .execute(&Sources::new(
            "init.js",
            [
                Source::new(
                    "helper.js",
                    r#"import { here } from "opencode:plugin"
export function ask() {
  return here()
}
"#,
                ),
                Source::new(
                    "init.js",
                    r#"import { ask } from "./helper.js"
return ask()
"#,
                ),
            ],
        ))
        .result
        .unwrap();
    assert_eq!(v.to_json(), json!(["helper.js", 3, 10]));

    for (code, expected_loc, expected_msg) in [
        (
            r#"import { failSync } from "opencode:plugin"
failSync()
"#,
            (2, 1),
            "Error: denied (init.js:2:1)",
        ),
        (
            r#"import { failAsync } from "opencode:plugin"
await failAsync()
"#,
            (2, 7),
            "Error: denied-async (init.js:2:7)",
        ),
    ] {
        let err = rt
            .execute(&Sources::new("init.js", [Source::new("init.js", code)]))
            .result
            .unwrap_err();
        assert_eq!(err.module.as_deref(), Some("init.js"));
        assert_eq!(err.location, Some(expected_loc));
        assert_eq!(err.message_lossy(), expected_msg);
    }
}

/// A module is parsed and compiled on a thread with the stack its nesting needs, as a single source is, and a chain
/// of imports is walked in a loop. Each of these overflowed the stack: the nesting forms 3,000 deep (500 as
/// TypeScript), the 40 KB of brackets a plugin's entry aborted its host with, and the chain.
#[test]
fn deep_modules_and_long_import_chains_do_not_overflow_the_stack() {
    let importing = |from: &str, sources: Vec<Source>| {
        let entry = Source::new("init.js", format!("import {from:?}"));
        Sources::new("init.js", [entry].into_iter().chain(sources))
    };
    // What is repeated before and after a `1`, after a head, and whether the module is TypeScript.
    let forms: &[(&str, &str, &str, bool)] = &[
        ("x = ", "[", "]", false),
        ("x = ", "{a:", "}", false),
        ("x = ", "(", ")", false),
        ("x = ", "f(", ")", false),
        ("", "{", "}", false),
        ("x = ", "`${", "}`", false),
        ("x = ", "() => ", "", false),
        ("x = ", "function () { return ", " }", false),
        ("x = ", "!", "", false),
        ("x = ", "a ? 1 : ", "", false),
        ("type X = ", "A<0, ", ">", true),
        ("type X = ", "{ a: ", " }", true),
        ("type X = ", "keyof\n", "", true),
        ("x = ", "<T,>(a: T) => ", "", true),
        ("x = ", "(a: A): B => ", "", true),
        ("x = ", "f<A>(", ")", true),
    ];
    for &(head, open, close, typescript) in forms {
        let (name, n) = if typescript {
            ("deep.ts", 500)
        } else {
            ("deep.js", 3_000)
        };
        let code = format!("{head}{}1{}", open.repeat(n), close.repeat(n));
        let module = || vec![Source::new(name, &code)];
        let host = Module::host_source(&code).typescript(typescript);
        // The entry, a module it imports, a source module of the runtime. It may compile or not: it returns.
        let _ = Runtime::make().compile(&Sources::new(name, module()));
        let _ = Runtime::make().compile(&importing(&format!("./{name}"), module()));
        let _ = Runtime::make()
            .modules([("host:deep", host)])
            .compile(&importing("host:deep", vec![]));
    }
    let brackets = format!("x = {}{}", "[".repeat(20_000), "]".repeat(20_000));
    let err = Runtime::make()
        .compile(&importing(
            "./deep.js",
            vec![Source::new("deep.js", brackets)],
        ))
        .unwrap_err();
    assert_eq!(
        err.message_lossy(),
        "SyntaxError: Program is nested more than 2000 levels deep. (deep.js:1:2003)"
    );
    let n = 10_000;
    let chain = (0..n).map(|i| match i + 1 < n {
        true => Source::new(format!("m{i}.js"), format!("import \"./m{}.js\"", i + 1)),
        false => Source::new(format!("m{i}.js"), "export {}"),
    });
    assert!(
        Runtime::make()
            .compile(&Sources::new("m0.js", chain))
            .is_ok()
    );
}
