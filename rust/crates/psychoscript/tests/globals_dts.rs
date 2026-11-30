//! Bidirectional drift check between the live Rust runtime and `psychoscript::GLOBALS_DTS`.

use std::collections::{BTreeMap, BTreeSet};

use oxc_allocator::Allocator;
use oxc_ast::ast::{Expression, PropertyKey, Statement, TSSignature, TSType, TSTypeName};
use oxc_parser::Parser;
use oxc_span::SourceType;
use psychoscript::{GLOBALS_DTS, Json, Runtime, global_names};

#[derive(Default)]
struct ParsedDts {
    globals: BTreeSet<String>,
    var_types: BTreeMap<String, String>,
    direct_members: BTreeMap<String, BTreeSet<String>>,
    bases: BTreeMap<String, Vec<String>>,
}

impl ParsedDts {
    fn all_members(&self, name: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut seen = BTreeSet::new();
        self.collect(name, &mut seen, &mut out);
        if name != "Object"
            && let Some(obj) = self.direct_members.get("Object")
        {
            out.extend(obj.iter().cloned());
        }
        out
    }

    fn collect(&self, name: &str, seen: &mut BTreeSet<String>, out: &mut BTreeSet<String>) {
        if !seen.insert(name.to_owned()) {
            return;
        }
        if let Some(direct) = self.direct_members.get(name) {
            out.extend(direct.iter().cloned());
        }
        if let Some(parents) = self.bases.get(name) {
            for parent in parents {
                self.collect(parent, seen, out);
            }
        }
    }
}

fn property_key(key: &PropertyKey<'_>, computed: bool) -> Option<String> {
    match key {
        PropertyKey::StaticIdentifier(id) if !computed => Some(id.name.as_str().to_owned()),
        PropertyKey::StringLiteral(s) => s.value.as_str().map(str::to_owned),
        PropertyKey::StaticMemberExpression(m) if computed => {
            if let Expression::Identifier(obj) = &m.object {
                return Some(format!("[{}.{}]", obj.name, m.property.name));
            }
            None
        }
        _ => None,
    }
}

fn parse_dts(src: &str) -> ParsedDts {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, src, SourceType::d_ts()).parse();
    assert!(
        parsed.diagnostics.errors().next().is_none(),
        "GLOBALS_DTS failed to parse: {:?}",
        parsed.diagnostics.errors().collect::<Vec<_>>()
    );

    let mut out = ParsedDts::default();
    for stmt in &parsed.program.body {
        match stmt {
            Statement::TSInterfaceDeclaration(it) => {
                let name = it.id.name.as_str().to_owned();
                for h in &it.extends {
                    if let TSTypeName::IdentifierReference(id) = &h.type_name {
                        out.bases
                            .entry(name.clone())
                            .or_default()
                            .push(id.name.as_str().to_owned());
                    }
                }
                let entry = out.direct_members.entry(name).or_default();
                for sig in &it.body.body {
                    let key = match sig {
                        TSSignature::TSCallSignatureDeclaration(_) => Some("()".to_owned()),
                        TSSignature::TSConstructSignatureDeclaration(_) => Some("new".to_owned()),
                        TSSignature::TSIndexSignature(idx) => Some(
                            if matches!(
                                idx.parameter.type_annotation.type_annotation,
                                TSType::TSNumberKeyword(_)
                            ) {
                                "[index]".to_owned()
                            } else {
                                "[string]".to_owned()
                            },
                        ),
                        TSSignature::TSPropertySignature(p) => property_key(&p.key, p.computed),
                        TSSignature::TSMethodSignature(m) => property_key(&m.key, m.computed),
                    };
                    if let Some(k) = key {
                        entry.insert(k);
                    }
                }
            }
            Statement::VariableDeclaration(v) => {
                for decl in &v.declarations {
                    if let Some(id) = decl.id.get_binding_identifier() {
                        let name = id.name.as_str().to_owned();
                        out.globals.insert(name.clone());
                        if let Some(ann) = &decl.type_annotation
                            && let TSType::TSTypeReference(r) = &ann.type_annotation
                            && let TSTypeName::IdentifierReference(t) = &r.type_name
                        {
                            out.var_types.insert(name, t.name.as_str().to_owned());
                        }
                    }
                }
            }
            Statement::FunctionDeclaration(f) => {
                if let Some(id) = &f.id {
                    out.globals.insert(id.name.as_str().to_owned());
                }
            }
            _ => {}
        }
    }
    out
}

#[test]
fn globals_dts_matches_rust_runtime_bidirectionally() {
    let parsed = parse_dts(GLOBALS_DTS);

    let runtime_globals: BTreeSet<String> = global_names()
        .iter()
        .copied()
        .filter(|n| *n != "undefined")
        .map(str::to_owned)
        .collect();
    assert_eq!(parsed.globals, runtime_globals, "global name drift");

    let entries = global_names()
        .iter()
        .map(|n| format!(r#""{n}": typeof {n} === "undefined" ? undefined : {n}"#))
        .collect::<Vec<_>>()
        .join(", ");

    let code = format!(
        r#"
        const g = {{ {entries} }};
        const symName = (s) =>
          s === Symbol.iterator ? "[Symbol.iterator]"
          : s === Symbol.asyncIterator ? "[Symbol.asyncIterator]"
          : s === Symbol.toPrimitive ? "[Symbol.toPrimitive]"
          : s === Symbol.toStringTag ? "[Symbol.toStringTag]"
          : String(s);
        const ownKeys = (obj) => {{
          if (obj === null || (typeof obj !== "object" && typeof obj !== "function")) return [];
          const out = [...Object.getOwnPropertyNames(obj)];
          for (const s of Object.getOwnPropertySymbols(obj)) out.push(symName(s));
          return out;
        }};
        const out = {{}};
        for (const [name, val] of Object.entries(g)) {{
          const kind = typeof val;
          const entry = {{ typeof: kind, props: ownKeys(val) }};
          if (val && (kind === "function" || kind === "object") && Object.hasOwn(val, "prototype")) {{
            const p = val.prototype;
            if (p && (typeof p === "object" || typeof p === "function")) entry.proto = ownKeys(p);
          }}
          out[name] = entry;
        }}
        return out;
        "#
    );

    let Json::Object(map) = Runtime::make().execute(&code).result.unwrap().to_json() else {
        panic!("expected object from introspection");
    };

    let dts_only_proto: BTreeSet<&str> = [
        "[index]",
        "constructor",
        "length",
        "prototype",
        "stack",
        "cause",
        "errors",
    ]
    .into_iter()
    .collect();

    for (name, val) in &map {
        let kind = val.get("typeof").and_then(Json::as_str).unwrap_or("");
        if name == "undefined" || (kind != "function" && kind != "object") {
            continue;
        }
        let Some(ctor_type) = parsed.var_types.get(name) else {
            continue;
        };

        let dts_static = parsed
            .direct_members
            .get(ctor_type)
            .cloned()
            .unwrap_or_default();
        let mut rt_static: BTreeSet<String> = val
            .get("props")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(Json::as_str)
            .filter(|p| !matches!(*p, "length" | "name" | "prototype"))
            .map(str::to_owned)
            .collect();
        if name == "Buffer" {
            for k in ["BYTES_PER_ELEMENT", "fromBase64", "fromHex"] {
                rt_static.insert(k.to_owned());
            }
        }

        let missing_static: Vec<_> = rt_static.difference(&dts_static).collect();
        let extra_static: Vec<_> = dts_static
            .difference(&rt_static)
            .filter(|k| !matches!(k.as_str(), "()" | "new" | "prototype"))
            .collect();
        assert!(
            missing_static.is_empty() && extra_static.is_empty(),
            "static drift on {name}: missing={missing_static:?}, extra={extra_static:?}"
        );

        if let Some(proto_arr) = val.get("proto").and_then(Json::as_array) {
            let proto_type = if name == "Iterator" {
                "IteratorObject"
            } else {
                name.as_str()
            };
            let dts_direct = parsed
                .direct_members
                .get(proto_type)
                .cloned()
                .unwrap_or_default();
            let dts_all = parsed.all_members(proto_type);
            let rt_proto: BTreeSet<String> = proto_arr
                .iter()
                .filter_map(Json::as_str)
                .filter(|p| *p != "constructor")
                .filter(|p| !(name == "Function" && matches!(*p, "caller" | "arguments")))
                .map(str::to_owned)
                .collect();

            let missing_proto: Vec<_> = rt_proto.difference(&dts_all).collect();
            let extra_proto: Vec<_> = dts_direct
                .difference(&rt_proto)
                .filter(|k| !dts_only_proto.contains(k.as_str()))
                .collect();
            assert!(
                missing_proto.is_empty() && extra_proto.is_empty(),
                "prototype drift on {name}: missing={missing_proto:?}, extra={extra_proto:?}"
            );
        }
    }
}
