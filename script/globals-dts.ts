#!/usr/bin/env bun

// Generates psychoscript's TypeScript global library files from:
// - live introspection of the TypeScript reference runtime (`globalNames` and every built-in's own & prototype members),
// - the Rust crate's `GLOBAL_NAMES` table (`rust/crates/psychoscript/src/host.rs`) and Rust-only typed arrays
//   (`rust/crates/psychoscript/src/builtins/typed.rs`),
// - TypeScript's own `lib.es*.d.ts` and `lib.dom.d.ts` (plus `@types/node` for `Buffer`), keeping only the members
//   psychoscript implements and leaving out the rest,
// - psychoscript-specific doc notes aligned with `interpreter-support.md`.
//
// Outputs:
// - `psychoscript.d.ts` (shipped by the TS package as `psychoscript/globals.d.ts`)
// - `rust/crates/psychoscript/src/typed-arrays.d.ts` (merged with `psychoscript.d.ts` by Rust's `build.rs`)
//
// Run `bun run script/globals-dts.ts` after changing globals or built-in methods; `test/globals-dts.test.ts` and
// `rust/crates/psychoscript/tests/globals_dts.rs` fail on any drift.

import fs from "node:fs"
import path from "node:path"
import { fileURLToPath } from "node:url"
import { Runtime, globalNames } from "../src/index.js"

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..")

export interface RuntimeMemberInfo {
  readonly typeof: string
  readonly callable: boolean
  readonly constructible: boolean
  readonly props: ReadonlyArray<string>
  readonly proto?: ReadonlyArray<string>
}

export type RuntimeSurface = Record<string, RuntimeMemberInfo>

export const RUST_ONLY_TYPED_ARRAYS = [
  "Uint16Array",
  "Uint32Array",
  "Int32Array",
  "Float32Array",
  "Float64Array",
] as const

// Restricted strict-mode poison-pill properties on Function.prototype that always throw TypeError.
export const IGNORED_RUNTIME_PROPS: Readonly<Record<string, ReadonlySet<string>>> = {
  "Function.prototype": new Set(["caller", "arguments"]),
}

/** Introspects the live TypeScript psychoscript runtime for all globals and their own/prototype properties. */
export async function introspectTsRuntime(): Promise<RuntimeSurface> {
  const names = [...globalNames]
  const entries = names
    .map((n) => `${JSON.stringify(n)}: typeof ${n} === "undefined" ? undefined : ${n}`)
    .join(", ")

  const code = `
    const g = { ${entries} };
    const symName = (s) =>
      s === Symbol.iterator ? "[Symbol.iterator]"
      : s === Symbol.asyncIterator ? "[Symbol.asyncIterator]"
      : s === Symbol.toPrimitive ? "[Symbol.toPrimitive]"
      : s === Symbol.toStringTag ? "[Symbol.toStringTag]"
      : String(s);
    const ownKeys = (obj) => {
      if (obj === null || (typeof obj !== "object" && typeof obj !== "function")) return [];
      const out = [...Object.getOwnPropertyNames(obj)];
      for (const s of Object.getOwnPropertySymbols(obj)) out.push(symName(s));
      return out;
    };
    const isRejected = (err, re) => err && typeof err.message === "string" && re.test(err.message);
    const callSamples = {
      Object: [() => Object(), () => new Object()],
      Function: [() => Function("return 1"), () => new Function("return 1")],
      Array: [() => Array(), () => new Array()],
      Promise: [() => Promise(() => {}), () => new Promise(() => {})],
      Symbol: [() => Symbol(), () => new Symbol()],
      Iterator: [() => Iterator(), () => new Iterator()],
      Number: [() => Number(1), () => new Number(1)],
      BigInt: [() => BigInt(1), () => new BigInt(1)],
      String: [() => String("a"), () => new String("a")],
      Boolean: [() => Boolean(1), () => new Boolean(1)],
      Date: [() => Date(), () => new Date()],
      RegExp: [() => RegExp("a"), () => new RegExp("a")],
      Map: [() => Map(), () => new Map()],
      Set: [() => Set(), () => new Set()],
      WeakMap: [() => WeakMap(), () => new WeakMap()],
      WeakSet: [() => WeakSet(), () => new WeakSet()],
      URL: [() => URL("https://a.test"), () => new URL("https://a.test")],
      URLSearchParams: [() => URLSearchParams(), () => new URLSearchParams()],
      Headers: [() => Headers(), () => new Headers()],
      ArrayBuffer: [() => ArrayBuffer(4), () => new ArrayBuffer(4)],
      Uint8Array: [() => Uint8Array(4), () => new Uint8Array(4)],
      Buffer: [() => Buffer("a"), () => new Buffer("a")],
      TextEncoder: [() => TextEncoder(), () => new TextEncoder()],
      TextDecoder: [() => TextDecoder(), () => new TextDecoder()],
      Error: [() => Error("x"), () => new Error("x")],
      TypeError: [() => TypeError("x"), () => new TypeError("x")],
      RangeError: [() => RangeError("x"), () => new RangeError("x")],
      SyntaxError: [() => SyntaxError("x"), () => new SyntaxError("x")],
      ReferenceError: [() => ReferenceError("x"), () => new ReferenceError("x")],
      EvalError: [() => EvalError("x"), () => new EvalError("x")],
      URIError: [() => URIError("x"), () => new URIError("x")],
      AggregateError: [() => AggregateError([]), () => new AggregateError([])],
    };
    const out = {};
    for (const [name, val] of Object.entries(g)) {
      const kind = typeof val;
      let callable = kind === "function";
      let constructible = false;
      if (name in callSamples) {
        const [callFn, newFn] = callSamples[name];
        callable = true;
        try { callFn(); } catch (e) {
          if (isRejected(e, /requires 'new'|not callable|not supported|cannot be called|abstract|constructor/i)) callable = false;
        }
        constructible = true;
        try { newFn(); } catch (e) {
          if (isRejected(e, /not a constructor|not supported|cannot be constructed|abstract|without new/i)) constructible = false;
        }
      }
      const entry = { typeof: kind, callable, constructible, props: ownKeys(val) };
      if (val && (kind === "function" || kind === "object") && Object.hasOwn(val, "prototype")) {
        const p = val.prototype;
        if (p && (typeof p === "object" || typeof p === "function")) {
          entry.proto = ownKeys(p);
        }
      }
      out[name] = entry;
    }
    return out;
  `

  const rt = Runtime.make()
  const result = await rt.execute(code)
  if (!result.ok) {
    throw new Error(`Failed to introspect TS runtime: ${result.error.kind}: ${result.error.message}`)
  }
  return result.value as unknown as RuntimeSurface
}

/** Reads Rust's `host::GLOBAL_NAMES` and Rust-only typed array member lists from source. */
export function readRustTables(): {
  globalNames: ReadonlyArray<string>
  typedStatic: ReadonlyArray<string>
  typedProto: ReadonlyArray<string>
} {
  const hostRs = fs.readFileSync(path.join(ROOT, "rust/crates/psychoscript/src/host.rs"), "utf8")
  const globalMatch = hostRs.match(/pub const GLOBAL_NAMES: &\[&str\] = &\[([\s\S]*?)\];/)
  if (!globalMatch) throw new Error("Could not find GLOBAL_NAMES in rust/crates/psychoscript/src/host.rs")
  const names = [...globalMatch[1]!.matchAll(/"([^"]+)"/g)].map((m) => m[1]!)

  const typedRs = fs.readFileSync(path.join(ROOT, "rust/crates/psychoscript/src/builtins/typed.rs"), "utf8")
  const accMatch = typedRs.match(/super::accessors\(vm,\s*proto,\s*&\[([\s\S]*?)\]\);/)
  const methodsMatch = typedRs.match(/let methods:[^=]*=\s*\[([\s\S]*?)\];/)
  if (!accMatch || !methodsMatch) {
    throw new Error("Could not parse typed array members from rust/crates/psychoscript/src/builtins/typed.rs")
  }
  const accessors = [...accMatch[1]!.matchAll(/"([^"]+)"/g)].map((m) => m[1]!)
  const methods = [...methodsMatch[1]!.matchAll(/\("([^"]+)",/g)].map((m) => m[1]!)
  const hasSymIter = typedRs.includes("vm.define_hidden(proto, SYM_ITERATOR, values)")

  return {
    globalNames: names,
    typedStatic: ["from", "of", "BYTES_PER_ELEMENT"],
    typedProto: [
      "constructor",
      "BYTES_PER_ELEMENT",
      ...accessors,
      ...methods,
      ...(hasSymIter ? ["[Symbol.iterator]"] : []),
    ],
  }
}

// ---------- Minimal, comment-preserving .d.ts parser ----------

export interface MemberDecl {
  readonly key: string
  readonly jsdoc: string
  readonly text: string
}

export interface ParsedDecl {
  readonly kind: "interface" | "type" | "var" | "function" | "namespace"
  readonly name: string
  readonly header: string
  readonly jsdoc: string
  readonly raw: string
  readonly members?: ReadonlyArray<MemberDecl>
}

function skipWsAndComments(src: string, pos: number): { pos: number; jsdoc: string } {
  let i = pos
  let jsdoc = ""
  while (i < src.length) {
    const ch = src[i]!
    if (ch === " " || ch === "\t" || ch === "\r" || ch === "\n") {
      i++
      continue
    }
    if (ch === "/" && src[i + 1] === "/") {
      const nl = src.indexOf("\n", i)
      i = nl === -1 ? src.length : nl + 1
      continue
    }
    if (ch === "/" && src[i + 1] === "*") {
      const end = src.indexOf("*/", i + 2)
      const close = end === -1 ? src.length : end + 2
      const comment = src.slice(i, close)
      if (comment.startsWith("/**") && !comment.startsWith("/***")) {
        jsdoc = comment
      }
      i = close
      continue
    }
    break
  }
  return { pos: i, jsdoc }
}

function skipCommentOrString(src: string, i: number): number {
  const ch = src[i]!
  if (ch === "/" && src[i + 1] === "/") {
    const nl = src.indexOf("\n", i)
    return nl === -1 ? src.length : nl + 1
  }
  if (ch === "/" && src[i + 1] === "*") {
    const end = src.indexOf("*/", i + 2)
    return end === -1 ? src.length : end + 2
  }
  if (ch === '"' || ch === "'" || ch === "`") {
    let j = i + 1
    while (j < src.length && src[j] !== ch) {
      if (src[j] === "\\") j++
      j++
    }
    return j + 1
  }
  return i
}

function findMatchingBrace(src: string, openPos: number): number {
  let depth = 0
  for (let i = openPos; i < src.length; ) {
    const skipped = skipCommentOrString(src, i)
    if (skipped > i) {
      i = skipped
      continue
    }
    if (src[i] === "{") depth++
    else if (src[i] === "}" && --depth === 0) return i
    i++
  }
  return src.length - 1
}

function findStatementEnd(src: string, startPos: number): number {
  let brace = 0
  let paren = 0
  let bracket = 0
  for (let i = startPos; i < src.length; ) {
    const skipped = skipCommentOrString(src, i)
    if (skipped > i) {
      i = skipped
      continue
    }
    const ch = src[i]!
    if (ch === "{") brace++
    else if (ch === "}") brace--
    else if (ch === "(") paren++
    else if (ch === ")") paren--
    else if (ch === "[") bracket++
    else if (ch === "]") bracket--
    else if (ch === ";" && brace === 0 && paren === 0 && bracket === 0) return i
    i++
  }
  return src.length - 1
}

function extractMemberKey(raw: string): string {
  const s = raw.trim()
  if (s.startsWith("(") || s.startsWith("<")) return "()"
  if (/^new\s*[<(]/.test(s)) return "new"
  const symMatch = s.match(/^(?:readonly\s+)?\[(Symbol\.[A-Za-z0-9_]+)\]/)
  if (symMatch) return `[${symMatch[1]}]`
  if (/^(?:readonly\s+)?\[\s*[A-Za-z0-9_]+\s*:\s*number\s*\]/.test(s)) return "[index]"
  if (/^(?:readonly\s+)?\[\s*[A-Za-z0-9_]+\s*:\s*string\s*\]/.test(s)) return "[string]"
  const named = s.match(/^(?:readonly\s+|get\s+|set\s+)?([A-Za-z0-9_$]+)\s*[?(<:]/)
  if (named) return named[1]!
  const quoted = s.match(/^(?:readonly\s+)?["']([^"']+)["']\s*[?:]/)
  if (quoted) return quoted[1]!
  return s.slice(0, 32)
}

export function parseMembers(body: string): Array<MemberDecl> {
  const members: Array<MemberDecl> = []
  let i = 0
  while (i < body.length) {
    const next = skipWsAndComments(body, i)
    i = next.pos
    if (i >= body.length) break
    const end = findStatementEnd(body, i)
    const text = body.slice(i, end + 1).trim()
    if (text.length > 0 && text !== ";") {
      members.push({ key: extractMemberKey(text), jsdoc: next.jsdoc, text })
    }
    i = end + 1
  }
  return members
}

export function parseDts(src: string, insideGlobal = false): Array<ParsedDecl> {
  const isModuleAugmentation = !insideGlobal && /^\s*export\s*\{\s*\}\s*;/m.test(src)
  const decls: Array<ParsedDecl> = []
  let i = 0
  while (i < src.length) {
    const next = skipWsAndComments(src, i)
    i = next.pos
    if (i >= src.length) break
    const rest = src.slice(i)

    // Unwrap `declare global { ... }` or `global { ... }`
    const globalMatch = rest.match(/^(?:declare\s+)?global\s*\{/)
    if (globalMatch) {
      const open = i + globalMatch[0].length - 1
      const close = findMatchingBrace(src, open)
      decls.push(...parseDts(src.slice(open + 1, close), true))
      i = close + 1
      continue
    }

    // Skip `export {};` or `import ...;`
    if (/^(?:export\s*\{|import\s)/.test(rest)) {
      const end = findStatementEnd(src, i)
      i = end + 1
      continue
    }

    // `declare module "..." { ... }`
    const modMatch = rest.match(/^declare\s+module\s+["'][^"']+["']\s*\{/)
    if (modMatch) {
      const open = i + modMatch[0].length - 1
      const close = findMatchingBrace(src, open)
      decls.push(...parseDts(src.slice(open + 1, close)))
      i = close + 1
      continue
    }

    // `declare namespace Name { ... }` or `namespace Name { ... }`
    const nsMatch = rest.match(/^(?:export\s+)?(?:declare\s+)?namespace\s+([A-Za-z0-9_$]+)\s*\{/)
    if (nsMatch) {
      const open = i + nsMatch[0].length - 1
      const close = findMatchingBrace(src, open)
      decls.push({
        kind: "namespace",
        name: nsMatch[1]!,
        header: src.slice(i, open).trim(),
        jsdoc: next.jsdoc,
        raw: src.slice(i, close + 1),
      })
      i = close + 1
      continue
    }

    // `interface Name... { ... }`
    const ifaceMatch = rest.match(/^(?:export\s+)?(?:declare\s+)?interface\s+([A-Za-z0-9_$]+)[^{]*\{/)
    if (ifaceMatch) {
      const open = i + ifaceMatch[0].length - 1
      const close = findMatchingBrace(src, open)
      const header = src
        .slice(i, open)
        .replace(/^export\s+/, "")
        .replace(/^declare\s+/, "")
        .trim()
      if (!isModuleAugmentation) {
        decls.push({
          kind: "interface",
          name: ifaceMatch[1]!,
          header,
          jsdoc: next.jsdoc,
          raw: src.slice(i, close + 1),
          members: parseMembers(src.slice(open + 1, close)),
        })
      }
      i = close + 1
      continue
    }

    // `type Name... = ...;`
    const typeMatch = rest.match(/^(?:export\s+)?(?:declare\s+)?type\s+([A-Za-z0-9_$]+)/)
    if (typeMatch) {
      const end = findStatementEnd(src, i)
      const raw = src
        .slice(i, end + 1)
        .replace(/^export\s+/, "")
        .replace(/^declare\s+/, "")
        .trim()
      if (!isModuleAugmentation) {
        decls.push({
          kind: "type",
          name: typeMatch[1]!,
          header: `type ${typeMatch[1]}`,
          jsdoc: next.jsdoc,
          raw,
        })
      }
      i = end + 1
      continue
    }

    // `declare function name...;`
    const fnMatch = rest.match(/^(?:export\s+)?(?:declare\s+)?function\s+([A-Za-z0-9_$]+)/)
    if (fnMatch) {
      const end = findStatementEnd(src, i)
      const raw = src
        .slice(i, end + 1)
        .replace(/^export\s+/, "")
        .trim()
      decls.push({
        kind: "function",
        name: fnMatch[1]!,
        header: `function ${fnMatch[1]}`,
        jsdoc: next.jsdoc,
        raw: raw.startsWith("declare ") ? raw : `declare ${raw}`,
      })
      i = end + 1
      continue
    }

    // `declare var/const/let name: ...;`
    const varMatch = rest.match(/^(?:export\s+)?(?:declare\s+)?(?:var|const|let)\s+([A-Za-z0-9_$]+)\s*:/)
    if (varMatch) {
      const end = findStatementEnd(src, i)
      const raw = src
        .slice(i, end + 1)
        .replace(/^export\s+/, "")
        .trim()
      const afterColon = src.slice(i + varMatch[0].length, end).trim()
      let members: Array<MemberDecl> | undefined
      if (afterColon.startsWith("{") && afterColon.endsWith("}")) {
        members = parseMembers(afterColon.slice(1, -1))
      }
      decls.push({
        kind: "var",
        name: varMatch[1]!,
        header: `declare var ${varMatch[1]}`,
        jsdoc: next.jsdoc,
        raw: raw.startsWith("declare ") ? raw : `declare ${raw}`,
        members,
      })
      i = end + 1
      continue
    }

    // `declare abstract class ...` or anything else: skip block/statement
    const classMatch = rest.match(/^(?:export\s+)?(?:declare\s+)?(?:abstract\s+)?class\s+[A-Za-z0-9_$]+[^{]*\{/)
    if (classMatch) {
      const open = i + classMatch[0].length - 1
      const close = findMatchingBrace(src, open)
      i = close + 1
      continue
    }

    const end = findStatementEnd(src, i)
    i = end + 1
  }
  return decls
}

// ---------- Source TypeScript lib loading ----------

function resolveTsLibDir(): string {
  const pkg = `@typescript/typescript-${process.platform}-${process.arch}/package.json`
  const pkgPath = fileURLToPath(import.meta.resolve(pkg))
  return path.join(path.dirname(pkgPath), "lib")
}

const ES_LIB_FILES = [
  "lib.es5.d.ts",
  "lib.es2015.core.d.ts",
  "lib.es2015.collection.d.ts",
  "lib.es2015.generator.d.ts",
  "lib.es2015.iterable.d.ts",
  "lib.es2015.promise.d.ts",
  "lib.es2015.symbol.d.ts",
  "lib.es2015.symbol.wellknown.d.ts",
  "lib.es2016.array.include.d.ts",
  "lib.es2017.arraybuffer.d.ts",
  "lib.es2017.date.d.ts",
  "lib.es2017.object.d.ts",
  "lib.es2017.string.d.ts",
  "lib.es2017.typedarrays.d.ts",
  "lib.es2018.asyncgenerator.d.ts",
  "lib.es2018.asynciterable.d.ts",
  "lib.es2018.promise.d.ts",
  "lib.es2018.regexp.d.ts",
  "lib.es2019.array.d.ts",
  "lib.es2019.object.d.ts",
  "lib.es2019.string.d.ts",
  "lib.es2019.symbol.d.ts",
  "lib.es2020.bigint.d.ts",
  "lib.es2020.date.d.ts",
  "lib.es2020.number.d.ts",
  "lib.es2020.promise.d.ts",
  "lib.es2020.string.d.ts",
  "lib.es2020.symbol.wellknown.d.ts",
  "lib.es2021.promise.d.ts",
  "lib.es2021.string.d.ts",
  "lib.es2022.array.d.ts",
  "lib.es2022.error.d.ts",
  "lib.es2022.object.d.ts",
  "lib.es2022.regexp.d.ts",
  "lib.es2022.string.d.ts",
  "lib.es2023.array.d.ts",
  "lib.es2024.arraybuffer.d.ts",
  "lib.es2024.collection.d.ts",
  "lib.es2024.object.d.ts",
  "lib.es2024.promise.d.ts",
  "lib.es2024.regexp.d.ts",
  "lib.es2024.string.d.ts",
  "lib.es2025.collection.d.ts",
  "lib.es2025.float16.d.ts",
  "lib.es2025.iterator.d.ts",
  "lib.es2025.promise.d.ts",
  "lib.es2025.regexp.d.ts",
  "lib.es2026.array.d.ts",
  "lib.es2026.collection.d.ts",
  "lib.es2026.error.d.ts",
  "lib.es2026.json.d.ts",
  "lib.es2026.math.d.ts",
  "lib.es2026.typedarrays.d.ts",
]

const INTL_OPTION_FILES = [
  "lib.es5.d.ts",
  "lib.es2020.intl.d.ts",
  "lib.es2021.intl.d.ts",
  "lib.es2023.intl.d.ts",
]

interface InterfaceGroup {
  header: string
  jsdoc: string
  members: Array<MemberDecl>
}

function collectInterfaces(decls: ReadonlyArray<ParsedDecl>): Map<string, InterfaceGroup> {
  const map = new Map<string, InterfaceGroup>()
  for (const d of decls) {
    if (d.kind !== "interface" || !d.members) continue
    const existing = map.get(d.name)
    if (!existing) {
      map.set(d.name, { header: d.header, jsdoc: d.jsdoc, members: [...d.members] })
    } else {
      if (d.header.length > existing.header.length) existing.header = d.header
      if (!existing.jsdoc && d.jsdoc) existing.jsdoc = d.jsdoc
      existing.members.push(...d.members)
    }
  }
  return map
}

function collectByKind(decls: ReadonlyArray<ParsedDecl>, kind: "type" | "var" | "function"): Map<string, Array<ParsedDecl>> {
  const map = new Map<string, Array<ParsedDecl>>()
  for (const d of decls) {
    if (d.kind !== kind) continue
    const arr = map.get(d.name)
    if (arr) arr.push(d)
    else map.set(d.name, [d])
  }
  return map
}

// ---------- Psychoscript doc-comment notes (from interpreter-support.md) ----------

const MEMBER_NOTES: Readonly<Record<string, Readonly<Record<string, string>>>> = {
  Array: {
    sort:
      "Psychoscript difference: without a comparator, an array of numbers sorts numerically ascending (`[10, 9, 1].sort()` is `[1, 9, 10]`) and comparing plain objects throws a `TypeError` (the TypeScript runtime also sorts BigInts numerically and sorts arrays, Dates, RegExps, URLs, URLSearchParams, Uint8Arrays, Buffers, and Errors by their strings; the Rust runtime compares BigInts as strings and throws on any object).",
    toSorted:
      "Psychoscript difference: without a comparator, an array of numbers sorts numerically ascending (`[10, 9, 1].toSorted()` is `[1, 9, 10]`) and comparing plain objects throws a `TypeError` (the TypeScript runtime also sorts BigInts numerically and sorts arrays, Dates, RegExps, URLs, URLSearchParams, Uint8Arrays, Buffers, and Errors by their strings; the Rust runtime compares BigInts as strings and throws on any object).",
  },
  ReadonlyArray: {
    toSorted:
      "Psychoscript difference: without a comparator, an array of numbers sorts numerically ascending and comparing plain objects throws a `TypeError` (the TypeScript runtime also sorts BigInts numerically and sorts arrays, Dates, RegExps, URLs, URLSearchParams, Uint8Arrays, Buffers, and Errors by their strings; the Rust runtime compares BigInts as strings and throws on any object).",
  },
  DateConstructor: {
    "()": "Psychoscript difference: returns the current time in deterministic ISO format rather than the host locale string.",
  },
  Date: {
    toString: "Psychoscript difference: returns a deterministic ISO string rather than a host locale/timezone string.",
  },
  String: {
    toLocaleLowerCase: "Psychoscript note: ignores the locale argument and applies default Unicode casing.",
    toLocaleUpperCase: "Psychoscript note: ignores the locale argument and applies default Unicode casing.",
  },
  JSON: {
    stringify:
      "Psychoscript note: throws a `TypeError` on a Promise (with an await hint) and serializes `Error` values as `{ name, message, ...ownEnumerable }`.",
  },
  ObjectConstructor: {
    "()": "Psychoscript note: returns `{}` for nullish arguments and passes objects through unchanged; primitive wrapper objects are rejected.",
    new: "Psychoscript note: returns `{}` for nullish arguments and passes objects through unchanged; primitive wrapper objects are rejected.",
  },
  TextDecoderConstructor: {
    new: "Psychoscript note: supports UTF-8 only; any other encoding label throws a `RangeError`.",
  },
  ArrayBufferConstructor: {
    new: "Psychoscript note: creates a fixed-length buffer; resizable buffers (`maxByteLength`) are not supported.",
  },
}

function appendNote(jsdoc: string, note: string): string {
  if (!jsdoc) return `/** ${note} */`
  const trimmed = jsdoc.trimEnd()
  if (trimmed.includes("\n")) {
    return trimmed.replace(/\s*\*\/$/, `\n * \n * ${note}\n */`)
  }
  return trimmed.replace(/\*\/$/, `— ${note} */`)
}

function indentBlock(text: string, spaces: number): string {
  const pad = " ".repeat(spaces)
  return text
    .split("\n")
    .map((line) => (line.trim().length === 0 ? "" : pad + line.trimEnd()))
    .join("\n")
}

function formatJsdoc(jsdoc: string, indent: number): string {
  if (!jsdoc) return ""
  const pad = " ".repeat(indent)
  const lines = jsdoc.split("\n").map((l) => l.trim())
  return lines
    .map((line, idx) => (idx === 0 ? pad + line : pad + " " + line))
    .join("\n")
}

// Rewrites type references so no unsupported globals (Intl, SharedArrayBuffer, etc.) leak into the emitted .d.ts.
function rewriteTypes(text: string): string {
  return text
    .replace(/\bIntl\.LocalesArgument\b/g, "LocaleArgument")
    .replace(/\bIntl\.CollatorOptions\b/g, "LocaleCollatorOptions")
    .replace(/\bIntl\.DateTimeFormatOptions\b/g, "LocaleDateTimeFormatOptions")
    .replace(/\bIntl\.NumberFormatOptions\b/g, "LocaleNumberFormatOptions")
    .replace(/\bIntl\.UnicodeBCP47LocaleIdentifier\b/g, "string")
    .replace(/\bIntl\.Locale\b/g, "string")
    .replace(/\bNodeJS\.ArrayBufferView\b/g, "ArrayBufferView")
    .replace(/\bNodeJS\.TypedArray\b/g, "ArrayBufferView")
    .replace(/\bglobalThis\./g, "")
}

function filterAndFormatInterface(
  name: string,
  group: InterfaceGroup,
  allowedKeys: ReadonlySet<string>,
  opts?: {
    headerOverride?: string
    extraMembers?: ReadonlyArray<MemberDecl>
    dropMember?: (m: MemberDecl) => boolean
    transformMember?: (m: MemberDecl) => MemberDecl
    jsdocOverride?: string
  },
): string {
  const header = opts?.headerOverride ?? group.header
  const jsdoc = opts?.jsdocOverride ?? group.jsdoc
  const seen = new Set<string>()
  const notes = MEMBER_NOTES[name]
  const notedKeys = new Set<string>()
  const kept: Array<MemberDecl> = []

  const allMembers = [...group.members, ...(opts?.extraMembers ?? [])]
  for (const rawMember of allMembers) {
    if (!allowedKeys.has(rawMember.key)) continue
    if (opts?.dropMember?.(rawMember)) continue
    const member = opts?.transformMember ? opts.transformMember(rawMember) : rawMember
    const rewrittenText = rewriteTypes(member.text)
    const sigKey = rewrittenText.replace(/\s+/g, " ")
    if (seen.has(sigKey)) continue
    seen.add(sigKey)
    let doc = member.jsdoc
    if (notes && notes[member.key] && !notedKeys.has(member.key)) {
      doc = appendNote(doc, notes[member.key]!)
      notedKeys.add(member.key)
    }
    kept.push({ key: member.key, jsdoc: doc, text: rewrittenText })
  }

  const parts: Array<string> = []
  if (jsdoc) parts.push(formatJsdoc(jsdoc, 0))
  if (kept.length === 0) {
    parts.push(`${header} {}`)
    return parts.join("\n")
  }
  parts.push(`${header} {`)
  for (const m of kept) {
    if (m.jsdoc) parts.push(formatJsdoc(m.jsdoc, 4))
    parts.push(indentBlock(m.text, 4))
  }
  parts.push("}")
  return parts.join("\n")
}

// ---------- Intl option extraction (without declaring Intl) ----------

function extractLocaleOptionTypes(libDir: string): string {
  const intlDecls: Array<ParsedDecl> = []
  for (const file of INTL_OPTION_FILES) {
    const src = fs.readFileSync(path.join(libDir, file), "utf8")
    for (const d of parseDts(src)) {
      if (d.kind === "namespace" && d.name === "Intl") {
        const open = d.raw.indexOf("{")
        const close = d.raw.lastIndexOf("}")
        intlDecls.push(...parseDts(d.raw.slice(open + 1, close)))
      }
    }
  }

  const ifaces = collectInterfaces(intlDecls)
  const types = collectByKind(intlDecls, "type")

  const wantedIfaces = [
    "CollatorOptions",
    "DateTimeFormatOptions",
    "NumberFormatOptionsStyleRegistry",
    "NumberFormatOptionsCurrencyDisplayRegistry",
    "NumberFormatOptionsUseGroupingRegistry",
    "NumberFormatOptionsSignDisplayRegistry",
    "NumberFormatOptions",
  ]
  const wantedTypes = [
    "NumberFormatOptionsStyle",
    "NumberFormatOptionsCurrencyDisplay",
    "NumberFormatOptionsUseGrouping",
    "NumberFormatOptionsSignDisplay",
  ]
  const renameMap: Record<string, string> = { UnicodeBCP47LocaleIdentifier: "LocaleIdentifier" }
  for (const name of [...wantedIfaces, ...wantedTypes]) renameMap[name] = `Locale${name}`

  const renameIntlRefs = (s: string): string => {
    let out = s
    for (const [from, to] of Object.entries(renameMap)) {
      out = out.replace(new RegExp(`\\b${from}\\b`, "g"), to)
    }
    return out.replace(/\bLocale\b/g, "string")
  }

  const blocks: Array<string> = [
    "// Locale option types used by String.prototype.localeCompare, Date.prototype.toLocale*String,",
    "// Number.prototype.toLocaleString, and BigInt.prototype.toLocaleString. Psychoscript does not expose a global Intl.",
    "type LocaleIdentifier = string;",
    "type LocaleArgument = LocaleIdentifier | readonly LocaleIdentifier[] | undefined;",
  ]



  for (const name of wantedIfaces) {
    const group = ifaces.get(name)
    if (!group) continue
    // Keep the latest declaration when later ES versions widen an option property (e.g. formatMatcher).
    const deduped = new Map<string, MemberDecl>()
    for (const m of group.members) deduped.set(m.key, m)
    const dedupedGroup: InterfaceGroup = { ...group, members: [...deduped.values()] }
    const allKeys = new Set(dedupedGroup.members.map((m) => m.key))
    const formatted = filterAndFormatInterface(renameMap[name]!, dedupedGroup, allKeys, {
      headerOverride: `interface ${renameMap[name]!}`,
      transformMember: (m) => ({ ...m, text: renameIntlRefs(m.text) }),
    })
    blocks.push(formatted)
  }

  for (const name of wantedTypes) {
    const list = types.get(name)
    if (!list || list.length === 0) continue
    const last = list[list.length - 1]!
    blocks.push(renameIntlRefs(last.raw))
  }

  return blocks.join("\n\n")
}

// ---------- Core generation ----------

export async function generateGlobalsDts(): Promise<{ ts: string; rustTypedArrays: string }> {
  const surface = await introspectTsRuntime()
  const rustTables = readRustTables()
  const libDir = resolveTsLibDir()

  // Verify Rust's host::GLOBAL_NAMES matches TS globalNames + RUST_ONLY_TYPED_ARRAYS
  const tsGlobalSet = new Set(Object.keys(surface))
  const rustGlobalSet = new Set(rustTables.globalNames)
  const expectedRustSet = new Set([...tsGlobalSet, ...RUST_ONLY_TYPED_ARRAYS])
  const missingInRust = [...expectedRustSet].filter((n) => !rustGlobalSet.has(n))
  const extraInRust = [...rustGlobalSet].filter((n) => !expectedRustSet.has(n))
  if (missingInRust.length > 0 || extraInRust.length > 0) {
    throw new Error(
      `Rust GLOBAL_NAMES (rust/crates/psychoscript/src/host.rs) drifted from TS globalNames: missing=[${missingInRust.join(", ")}] extra=[${extraInRust.join(", ")}]`,
    )
  }

  // Parse all selected ES lib files
  const esDecls: Array<ParsedDecl> = []
  for (const file of ES_LIB_FILES) {
    const full = path.join(libDir, file)
    if (!fs.existsSync(full)) throw new Error(`Missing TypeScript lib file: ${full}`)
    esDecls.push(...parseDts(fs.readFileSync(full, "utf8")))
  }
  const esIfaces = collectInterfaces(esDecls)
  const esTypes = collectByKind(esDecls, "type")
  const esFns = collectByKind(esDecls, "function")

  // Parse lib.dom.d.ts for the web helpers psychoscript implements
  const domDecls = parseDts(fs.readFileSync(path.join(libDir, "lib.dom.d.ts"), "utf8"))
  const domIfaces = collectInterfaces(domDecls)
  const domFns = collectByKind(domDecls, "function")
  const domVars = collectByKind(domDecls, "var")

  // Parse @types/node Buffer declarations
  const nodeBufDecls = [
    ...parseDts(fs.readFileSync(path.join(ROOT, "node_modules/@types/node/buffer.d.ts"), "utf8")),
    ...parseDts(fs.readFileSync(path.join(ROOT, "node_modules/@types/node/buffer.buffer.d.ts"), "utf8")),
  ]
  const nodeBufIfaces = collectInterfaces(nodeBufDecls)
  const nodeBufTypes = collectByKind(nodeBufDecls, "type")

  const runtimeProps = (globalName: string, extra: ReadonlyArray<string> = []): Set<string> => {
    const info = surface[globalName]
    if (!info) throw new Error(`Missing runtime global: ${globalName}`)
    const ignored = IGNORED_RUNTIME_PROPS[globalName]
    const set = new Set<string>(info.props.filter((p) => p !== "length" && p !== "name" && !ignored?.has(p)))
    if (info.callable) set.add("()")
    if (info.constructible) set.add("new")
    for (const k of extra) set.add(k)
    return set
  }

  const runtimeProto = (globalName: string, extra: ReadonlyArray<string> = []): Set<string> => {
    const info = surface[globalName]
    if (!info?.proto) throw new Error(`Missing runtime prototype for: ${globalName}`)
    const ignored = IGNORED_RUNTIME_PROPS[`${globalName}.prototype`]
    const set = new Set<string>(info.proto.filter((p) => !ignored?.has(p)))
    for (const k of extra) set.add(k)
    return set
  }

  const emitType = (name: string, from: Map<string, Array<ParsedDecl>> = esTypes): string => {
    const list = from.get(name)
    if (!list || list.length === 0) throw new Error(`Missing type declaration: ${name}`)
    const decl = list[list.length - 1]!
    return (decl.jsdoc ? formatJsdoc(decl.jsdoc, 0) + "\n" : "") + rewriteTypes(decl.raw)
  }

  const emitFn = (name: string, from: Map<string, Array<ParsedDecl>> = esFns): string => {
    const list = from.get(name)
    if (!list || list.length === 0) throw new Error(`Missing function declaration: ${name}`)
    return list
      .map((d) => (d.jsdoc ? formatJsdoc(d.jsdoc, 0) + "\n" : "") + rewriteTypes(d.raw))
      .join("\n")
  }

  const emitRawIface = (
    name: string,
    from: Map<string, InterfaceGroup> = esIfaces,
    opts?: {
      headerOverride?: string
      dropMember?: (m: MemberDecl) => boolean
      transformMember?: (m: MemberDecl) => MemberDecl
    },
  ): string => {
    const group = from.get(name)
    if (!group) throw new Error(`Missing interface declaration: ${name}`)
    const all = new Set(group.members.map((m) => m.key))
    return filterAndFormatInterface(name, group, all, opts)
  }

  const sections: Array<string> = []
  const banner = (title: string) => `/////////////////////////////\n/// ${title}\n/////////////////////////////`
  const addSection = (title: string, blocks: ReadonlyArray<string>) =>
    sections.push([banner(title), ...blocks].join("\n\n"))

  const emitBuiltin = (
    name: string,
    opts?: {
      extraProto?: ReadonlyArray<string>
      protoOpts?: Parameters<typeof filterAndFormatInterface>[3]
      ctorOpts?: Parameters<typeof filterAndFormatInterface>[3]
    },
  ): string => {
    const ctorName = `${name}Constructor`
    return [
      filterAndFormatInterface(name, esIfaces.get(name)!, runtimeProto(name, opts?.extraProto), opts?.protoOpts),
      filterAndFormatInterface(ctorName, esIfaces.get(ctorName)!, runtimeProps(name), opts?.ctorOpts),
      `declare var ${name}: ${ctorName};`,
    ].join("\n\n")
  }

  // 1. Global constants and functions
  addSection("Global values & functions", [
    "declare var NaN: number;\ndeclare var Infinity: number;",
    ...[
      "parseInt",
      "parseFloat",
      "isNaN",
      "isFinite",
      "decodeURI",
      "decodeURIComponent",
      "encodeURI",
      "encodeURIComponent",
    ].map((n) => emitFn(n)),
    "/**\n * Loads a host global or configured module by name.\n * Programs cannot load arbitrary packages or files from disk.\n */\ndeclare function require(id: string): any;",
  ])

  // 2. TypeScript utility & core compiler types (pure types, no runtime globals)
  addSection("Core TypeScript utility types", [
    emitType("PropertyKey"),
    emitRawIface("PropertyDescriptor"),
    emitRawIface("PropertyDescriptorMap"),
    emitType("ThisParameterType"),
    emitType("OmitThisParameter"),
    ...[
      "CallableFunction",
      "NewableFunction",
      "IArguments",
      "TemplateStringsArray",
      "ArrayLike",
      "ConcatArray",
      "TypedPropertyDescriptor",
    ].map((n) => emitRawIface(n)),
    ...[
      "FlatArray",
      "Awaited",
      "Partial",
      "Required",
      "Readonly",
      "Pick",
      "Record",
      "Exclude",
      "Extract",
      "Omit",
      "NonNullable",
      "Parameters",
      "ConstructorParameters",
      "ReturnType",
      "InstanceType",
      "Uppercase",
      "Lowercase",
      "Capitalize",
      "Uncapitalize",
      "NoInfer",
    ].map((n) => emitType(n)),
    emitRawIface("ThisType"),
    "// Psychoscript weak collections accept program objects only (not symbols).\ninterface WeakKeyTypes { object: object; }",
    emitType("WeakKey"),
  ])

  // 3. Locale option types (extracted from lib.es*.intl.d.ts without exposing Intl)
  sections.push(extractLocaleOptionTypes(libDir))

  // 4. Symbol, Object & Function
  addSection("Symbol, Object & Function", [
    emitBuiltin("Symbol", {
      ctorOpts: {
        jsdocOverride:
          "/** Psychoscript exposes only `Symbol.asyncIterator`, `Symbol.iterator`, `Symbol.toPrimitive`, and `Symbol.toStringTag`. Calling `Symbol()` is unsupported. */",
      },
    }),
    emitBuiltin("Object"),
    emitBuiltin("Function", {
      extraProto: ["prototype"],
      ctorOpts: {
        jsdocOverride:
          "/** Dynamic code generation (`Function(...)` / `new Function(...)`) is not supported in psychoscript. */",
      },
    }),
  ])

  // 5. Iterators & Generators
  addSection("Iterators & Generators", [
    emitRawIface("IteratorYieldResult"),
    emitRawIface("IteratorReturnResult"),
    emitType("IteratorResult"),
    emitRawIface("Iterator"),
    emitRawIface("Iterable"),
    emitRawIface("IterableIterator"),
    emitType("BuiltinIteratorReturn"),
    filterAndFormatInterface("IteratorObject", esIfaces.get("IteratorObject")!, runtimeProto("Iterator", ["next"]), {
      headerOverride:
        "interface IteratorObject<T, TReturn = unknown, TNext = unknown> extends Iterator<T, TReturn, TNext>",
    }),
    filterAndFormatInterface("IteratorConstructor", esIfaces.get("IteratorConstructor")!, runtimeProps("Iterator"), {
      headerOverride: "interface IteratorConstructor",
      extraMembers: [{ key: "prototype", jsdoc: "", text: "readonly prototype: IteratorObject<any, undefined, unknown>;" }],
    }),
    "declare var Iterator: IteratorConstructor;",
    ...[
      "ArrayIterator",
      "MapIterator",
      "SetIterator",
      "StringIterator",
      "RegExpStringIterator",
      "AsyncIterator",
      "AsyncIterable",
      "AsyncIterableIterator",
    ].map((n) => emitRawIface(n)),
    emitRawIface("AsyncIteratorObject", esIfaces, { dropMember: (m) => m.key === "[Symbol.asyncDispose]" }),
    emitRawIface("Generator"),
    emitRawIface("GeneratorFunction", esIfaces, { dropMember: (m) => m.key === "[Symbol.toStringTag]" }),
    emitRawIface("AsyncGenerator"),
    emitRawIface("AsyncGeneratorFunction", esIfaces, { dropMember: (m) => m.key === "[Symbol.toStringTag]" }),
  ])

  // 6. Primitive wrappers (String, Boolean, Number, BigInt) — callable only, not constructible
  addSection("String, Boolean, Number, BigInt", [
    emitBuiltin("String", {
      extraProto: ["length", "[index]"],
      protoOpts: { dropMember: (m) => /Symbol\.(match|replace|search|split)/.test(m.text) },
    }),
    emitBuiltin("Boolean"),
    emitBuiltin("Number"),
    emitRawIface("BigIntToLocaleStringOptions"),
    emitBuiltin("BigInt"),
  ])

  // 7. Array & ReadonlyArray
  addSection("Array", [
    filterAndFormatInterface("ReadonlyArray", esIfaces.get("ReadonlyArray")!, runtimeProto("Array", ["length", "[index]"])),
    emitBuiltin("Array", { extraProto: ["length", "[index]"] }),
  ])

  // 8. Math & JSON
  addSection("Math & JSON", [
    filterAndFormatInterface("Math", esIfaces.get("Math")!, runtimeProps("Math")),
    "declare var Math: Math;",
    filterAndFormatInterface("JSON", esIfaces.get("JSON")!, runtimeProps("JSON"), {
      dropMember: (m) => m.key === "parse" && !m.text.includes("context:"),
      transformMember: (m) => (m.key === "parse" ? { ...m, text: m.text.replace("reviver:", "reviver?:") } : m),
    }),
    "declare var JSON: JSON;",
  ])

  // 9. Date & RegExp
  const dateExtraMembers: Array<MemberDecl> = runtimeProto("Date").has("toGMTString")
    ? [{ key: "toGMTString", jsdoc: "/** Alias for `toUTCString()`. */", text: "toGMTString(): string;" }]
    : []
  addSection("Date & RegExp", [
    emitBuiltin("Date", { protoOpts: { extraMembers: dateExtraMembers } }),
    emitRawIface("RegExpIndicesArray"),
    emitRawIface("RegExpMatchArray"),
    emitRawIface("RegExpExecArray"),
    emitBuiltin("RegExp"),
  ])

  // 10. Errors
  const errorNames = [
    "Error",
    "EvalError",
    "RangeError",
    "ReferenceError",
    "SyntaxError",
    "TypeError",
    "URIError",
    "AggregateError",
  ] as const
  addSection("Errors", [
    emitRawIface("ErrorOptions"),
    ...errorNames.map((name) => {
      const ctorName = `${name}Constructor`
      const ctorGroup = esIfaces.get(ctorName)!
      const headerOverride =
        name === "Error" || ctorGroup.header.includes("extends")
          ? undefined
          : `interface ${ctorName} extends ErrorConstructor`
      return emitBuiltin(name, {
        extraProto: name === "Error" ? ["stack", "cause"] : name === "AggregateError" ? ["errors"] : [],
        ctorOpts: { headerOverride },
      })
    }),
  ])

  // 11. Promise
  addSection("Promise", [
    emitType("PromiseConstructorLike"),
    emitRawIface("PromiseLike"),
    emitRawIface("PromiseFulfilledResult"),
    emitRawIface("PromiseRejectedResult"),
    emitType("PromiseSettledResult"),
    emitRawIface("PromiseWithResolvers"),
    emitBuiltin("Promise"),
  ])

  // 12. Collections (Map, Set, WeakMap, WeakSet)
  addSection("Collections", [
    emitRawIface("ReadonlySetLike"),
    filterAndFormatInterface("ReadonlyMap", esIfaces.get("ReadonlyMap")!, runtimeProto("Map")),
    emitBuiltin("Map"),
    filterAndFormatInterface("ReadonlySet", esIfaces.get("ReadonlySet")!, runtimeProto("Set")),
    emitBuiltin("Set"),
    emitBuiltin("WeakMap"),
    emitBuiltin("WeakSet"),
  ])

  // 13. Binary types (ArrayBuffer, Uint8Array, Buffer)
  const cleanBufferType = (text: string): string =>
    rewriteTypes(text)
      .replace(/\bSharedArrayBuffer\b/g, "ArrayBuffer")
      .replace(/\bBuffer<ImplicitArrayBuffer<TArrayBuffer>>/g, "Buffer<ArrayBuffer>")

  addSection("Binary types: ArrayBuffer, Uint8Array, Buffer", [
    "interface ArrayBufferTypes {\n    ArrayBuffer: ArrayBuffer;\n}\ntype ArrayBufferLike = ArrayBufferTypes[keyof ArrayBufferTypes];",
    emitBuiltin("ArrayBuffer", {
      ctorOpts: { dropMember: (m) => m.key === "new" && m.text.includes("maxByteLength") },
    }),
    emitRawIface("ArrayBufferView"),
    "type BufferSource = ArrayBufferView<ArrayBuffer> | ArrayBuffer;\ntype AllowSharedBufferSource = ArrayBufferView<ArrayBufferLike> | ArrayBufferLike;",
    emitBuiltin("Uint8Array", { extraProto: ["[index]"] }),
    emitType("BufferEncoding", nodeBufTypes),
    emitType("WithImplicitCoercion", nodeBufTypes),
    "type ImplicitArrayBuffer<T extends WithImplicitCoercion<ArrayBufferLike>> = T extends { valueOf(): infer V extends ArrayBufferLike } ? V : T;",
    filterAndFormatInterface("Buffer", nodeBufIfaces.get("Buffer")!, runtimeProto("Buffer", ["[index]"]), {
      headerOverride:
        "interface Buffer<TArrayBuffer extends ArrayBufferLike = ArrayBufferLike> extends Uint8Array<TArrayBuffer>",
      dropMember: (m) => /Symbol\.species|Blob|DataView/.test(m.text),
      transformMember: (m) => ({ ...m, text: cleanBufferType(m.text) }),
    }),
    filterAndFormatInterface(
      "BufferConstructor",
      nodeBufIfaces.get("BufferConstructor")!,
      new Set([...runtimeProps("Buffer"), "BYTES_PER_ELEMENT", "fromBase64", "fromHex"]),
      {
        headerOverride: "interface BufferConstructor",
        jsdocOverride:
          "/** Node-compatible Buffer constructor, available when the host provides Buffer (Node, Bun, and the Rust runtime). */",
        dropMember: (m) => /Blob|DataView|node:/.test(m.text),
        extraMembers: [
          { key: "prototype", jsdoc: "", text: "readonly prototype: Buffer;" },
          {
            key: "()",
            jsdoc: "",
            text: '(input: string | ArrayLike<number> | ArrayBufferLike | { type: "Buffer"; data: number[] }, encodingOrOffset?: BufferEncoding | number, length?: number): Buffer<ArrayBuffer>;',
          },
          ...esIfaces
            .get("Uint8ArrayConstructor")!
            .members.filter((m) => m.key === "BYTES_PER_ELEMENT" || m.key === "fromBase64" || m.key === "fromHex"),
        ],
        transformMember: (m) => ({ ...m, text: cleanBufferType(m.text) }),
      },
    ),
    "declare var Buffer: BufferConstructor;",
  ])

  // 14. Web platform helpers & console
  const emitDomBuiltin = (
    name: string,
    opts?: {
      protoGroup?: InterfaceGroup
      ctorOpts?: { dropMember?: (m: MemberDecl) => boolean; transformMember?: (m: MemberDecl) => MemberDecl }
    },
  ): string => {
    const ctorName = `${name}Constructor`
    const decl = domVars.get(name)?.[0]
    if (!decl?.members) throw new Error(`Missing DOM var block for ${name}`)
    const ctorGroup: InterfaceGroup = { header: `interface ${ctorName}`, jsdoc: decl.jsdoc, members: [...decl.members] }
    return [
      filterAndFormatInterface(name, opts?.protoGroup ?? domIfaces.get(name)!, runtimeProto(name)),
      filterAndFormatInterface(ctorName, ctorGroup, runtimeProps(name), opts?.ctorOpts),
      `declare var ${name}: ${ctorName};`,
    ].join("\n\n")
  }

  const mergeDom = (name: string, common: string): InterfaceGroup => ({
    header: `interface ${name}`,
    jsdoc: domIfaces.get(name)!.jsdoc,
    members: [...domIfaces.get(common)!.members, ...domIfaces.get(name)!.members],
  })

  addSection("Web platform helpers & console", [
    emitFn("atob", domFns),
    emitFn("btoa", domFns),
    "/**\n * Deep-copies supported data values.\n * Psychoscript note: does not support the `transfer` option; functions, symbols, promises, iterators, URL, Headers, and host references throw a `TypeError` (`DataCloneError:`).\n */\ndeclare function structuredClone<T>(value: T): T;",
    filterAndFormatInterface("Crypto", domIfaces.get("Crypto")!, runtimeProps("crypto"), {
      transformMember: (m) =>
        m.key === "getRandomValues"
          ? { ...m, text: "getRandomValues<T extends ArrayBufferView<ArrayBufferLike>>(array: T): T;" }
          : m,
    }),
    "declare var crypto: Crypto;",
    "interface URLSearchParamsIterator<T> extends IteratorObject<T, BuiltinIteratorReturn, unknown> {\n    [Symbol.iterator](): URLSearchParamsIterator<T>;\n}",
    emitDomBuiltin("URLSearchParams", {
      ctorOpts: {
        transformMember: (m) =>
          m.key === "new"
            ? {
                ...m,
                text: "new (init?: string | string[][] | Record<string, string> | URLSearchParams | Iterable<[string, string]>): URLSearchParams;",
              }
            : m,
      },
    }),
    emitDomBuiltin("URL"),
    "type HeadersInit = [string, string][] | Record<string, string> | Headers | Iterable<[string, string]>;\ninterface HeadersIterator<T> extends IteratorObject<T, BuiltinIteratorReturn, unknown> {\n    [Symbol.iterator](): HeadersIterator<T>;\n}",
    emitDomBuiltin("Headers"),
    emitRawIface("TextEncoderEncodeIntoResult", domIfaces),
    emitDomBuiltin("TextEncoder", { protoGroup: mergeDom("TextEncoder", "TextEncoderCommon") }),
    emitRawIface("TextDecoderOptions", domIfaces),
    emitRawIface("TextDecodeOptions", domIfaces),
    emitDomBuiltin("TextDecoder", { protoGroup: mergeDom("TextDecoder", "TextDecoderCommon") }),
    filterAndFormatInterface("Console", domIfaces.get("Console")!, runtimeProps("console")),
    "declare var console: Console;",
  ])

  const header = [
    "// Generated by `bun run script/globals-dts.ts` — do not edit by hand.",
    "//",
    '// Global library definitions for psychoscript, intended for use with `"noLib": true`.',
    "// Extracted from TypeScript's `lib.es*.d.ts` and `lib.dom.d.ts` (and `@types/node` for `Buffer`),",
    "// filtered to the exact globals and built-in members psychoscript implements.",
    "",
  ].join("\n")

  const tsOutput = header + sections.join("\n\n") + "\n"

  // Rust-only typed arrays delta, merged with psychoscript.d.ts by rust/crates/psychoscript/build.rs.
  const rustTypedProtoAllowed = new Set<string>([...rustTables.typedProto, "[index]"])
  const rustTypedStaticAllowed = new Set<string>([...rustTables.typedStatic, "prototype", "new"])
  const rustTypedBlocks: Array<string> = [
    "// Generated by `bun run script/globals-dts.ts` — do not edit by hand.",
    "// Merged with `psychoscript.d.ts` by `build.rs` into `psychoscript::GLOBALS_DTS`.",
    banner("Rust-only typed arrays"),
  ]
  for (const name of RUST_ONLY_TYPED_ARRAYS) {
    const ctorName = `${name}Constructor`
    rustTypedBlocks.push(filterAndFormatInterface(name, esIfaces.get(name)!, rustTypedProtoAllowed))
    rustTypedBlocks.push(filterAndFormatInterface(ctorName, esIfaces.get(ctorName)!, rustTypedStaticAllowed))
    rustTypedBlocks.push(`declare var ${name}: ${ctorName};`)
  }

  return { ts: tsOutput, rustTypedArrays: rustTypedBlocks.join("\n\n") + "\n" }
}

if (import.meta.main) {
  const { ts, rustTypedArrays } = await generateGlobalsDts()
  await Bun.write(path.join(ROOT, "psychoscript.d.ts"), ts)
  await Bun.write(path.join(ROOT, "rust/crates/psychoscript/src/typed-arrays.d.ts"), rustTypedArrays)
  console.log(
    `Wrote psychoscript.d.ts (${ts.split("\n").length} lines) and rust/crates/psychoscript/src/typed-arrays.d.ts (${rustTypedArrays.split("\n").length} lines)`,
  )
}
