#!/usr/bin/env bun

// Records the reference's erasable TypeScript behavior — both erasure and compile-time UnsupportedSyntax refusals
// with exact locations and messages — into conformance/typescript.json, replayed by
// crates/psychoscript/tests/typescript.rs.

import { join } from "node:path"
import { writeRecording } from "./recording.js"
import { reference } from "./reference.js"

const ref = await reference(process.argv[2] ?? process.env.PSYCHOSCRIPT_REF)

const makeRuntime = () =>
  ref.Language.Runtime.make({
    globals: () => ({
      double: ref.Language.Host.fn(([n]: ReadonlyArray<unknown>) => Number(n) * 2),
      mod: { a: 10, b: 20 },
    }),
  })

type Case = {
  readonly name: string
  readonly code: string
  readonly typescript?: boolean
}

const cases: ReadonlyArray<Case> = [
  // --- Erasable TypeScript ---
  {
    name: "var annotations and definite assignment",
    code: `const x: number = 1
let y: string = "hi"
let z!: boolean
z = true
var w: number | null = null
const { a, b = 2 }: { a: number; b?: number } = { a: 5 }
const [first, second]: [string, number] = ["k", 9]
return [x, y, z, w, a, b, first, second]`,
  },
  {
    name: "interface, type aliases, and type/value name merging",
    code: `interface Base { id: number }
interface User<T> extends Base {
  readonly name: string
  meta?: T
  (x: number): string
  new (x: number): object
  [key: string]: unknown
}
type ID = string | number
type Mapped<T> = { -readonly [K in keyof T as \`get_\${string & K}\`]-?: T[K] extends number ? string : boolean }
type Tuple = [first: number, second?: string, ...rest: boolean[]]
const obj = { a: 1, b: "x" }
type Key = keyof typeof obj
const k: Key = "a"
const u: Pick<User<ID>, "id" | "name"> = { id: 1, name: "ada" }
type Inferred<T> = T extends infer Q extends string ? Q : never
type Merged = { a: number }
const Merged = 42
interface Bar { x: number }
class Bar { x = 7 }
return [k, u, Merged, new Bar().x]`,
  },
  {
    name: "as and satisfies expressions and precedence",
    code: `const o = { a: 1 as number, b: "x" } satisfies Record<string, unknown>
const sum = (o.a as number) + 1
const sum2 = 1 + 2 as number
const eq = o.a as number === 1
const cmp1 = o.a as number < 2
const cmp2 = 0 < o.a as number
const chained = o.a as unknown as number
const lit = { x: 1, y: [2, 3] } as const
let target: unknown = 0
;(target as any) = 5
target as any = 7
return [sum, sum2, eq, cmp1, cmp2, chained, lit.x, target]`,
  },
  {
    name: "non-null assertions in expressions chains calls and assignments",
    code: `const o: { f?: (x: number) => number; n?: { v: number }; k?: number } = {
  v: 100,
  f(this: { v?: number }, x: number): number { return (this.v ?? 0) + x },
  n: { v: 5 },
  k: 1,
} as any
const a = o.f!(3)
const b = o.n!.v
const c = o?.n!.v
const d = o.n!!.v
let x: number | null = 1
x! = 2
x!++
const obj: { a?: number; b?: number } = { a: 10, b: 20 }
obj.a! += 5
let p: number | null = 0
let q: number | null = 0
;[p!, q!] = [7, 8]
;({ a: p! } = { a: 9 })
delete o!.k
class Sup { v = 1 }
class Sub extends Sup { m() { super.v! = 5; super.v!++; return this.v } }
return [a, b, c, d, x, obj.a, p, q, "k" in o, new Sub().m()]`,
  },
  {
    name: "generics functions arrows classes calls new tagged templates and instantiation",
    code: `function id<T, U extends T = T>(x: T, y?: U): [T, U | undefined] { return [x, y] }
const f = <T,>(x: T): T => x
const f2 = <const T extends string>(x: T): T => x
const af = async <T>(x: T): Promise<T> => x
const fnExpr = function<T>(x: T): T { return x }
const g = id<number>
const opt: { fn?: <T>(x: T) => T } = { fn: id }
const map = new Map<string, Array<number>>([["a", [1, 2]]])
const nested: Record<string, Map<string, Set<number>>> = {}
type Defaulted<T = Array<number>> = T
const defVal: Defaulted = [3]
function tag<T>(s: TemplateStringsArray, v: T): [string, T] { return [s[0]!, v] }
return [
  id<number>(1, 2),
  f<string>("ok"),
  f2("const"),
  await af<number>(4),
  fnExpr<boolean>(true),
  g(5),
  opt.fn?.<number>(6),
  map.get("a"),
  Object.keys(nested),
  defVal,
  tag<number>\`hi \${7 as number}\`,
]`,
  },
  {
    name: "generic vs comparison and ternary disambiguation",
    code: `const a = 1, b = 2, c = 0
const cond = true
const paren = cond ? (a) : b => b
const typed = cond ? (x: number): number => x + 1 : y => y
const body = cond ? x => (a) : y => y
return [a < b > c, a < b > -1, cond ? (1) : 2, (false ? 1 : 2), paren, typed(1), body(0)]`,
  },
  {
    name: "top-level await and for await",
    code: `const seen: number[] = []
for await (const n of [1, 2] as number[]) seen.push(n)
return [seen, await Promise.resolve(3 as number)]`,
  },
  {
    name: "typed arrow functions and optional and rest params",
    code: `const f = (a: number, b?: string, c: number = 10, ...rest: boolean[]): [number, string | undefined, number, number] =>
  [a, b, c, rest.length]
const g = async (x: number): Promise<number> => x * 3
const h = ({ a }: { a: number }, [b]: [number]): number => a + b
return [f(1, undefined, undefined, true, false), await g(4), h({ a: 2 }, [3])]`,
  },
  {
    name: "explicit this parameter and type predicates",
    code: `function greet(this: { name: string }, prefix: string): string {
  return prefix + this.name
}
function isNum(x: unknown): x is number { return typeof x === "number" }
function assertStr(x: unknown): asserts x is string {
  if (typeof x !== "string") throw new Error("not string")
}
function assertOk(x: unknown): asserts x {
  if (!x) throw new Error("falsy")
}
assertStr("ok")
assertOk(1)
return [greet.length, greet.call({ name: "world" }, "hi "), isNum(1), isNum("a")]`,
  },
  {
    name: "function and class overloads in strict mode",
    code: `"use strict"
function combine(a: number, b: number): number;
function combine(a: string, b: string): string;
function combine(a: number | string, b: number | string): number | string {
  return (a as any) + (b as any)
}
class Pair {
  v: number | string
  constructor(x: number);
  constructor(x: string);
  constructor(x: number | string) { this.v = x }
  fmt(prefix: string): string;
  fmt(prefix: number): string;
  fmt(prefix: string | number): string { return String(prefix) + ":" + String(this.v) }
}
return [combine(1, 2), combine("a", "b"), new Pair(7).fmt("n")]`,
  },
  {
    name: "class modifiers abstract declare index signatures and field semantics",
    code: `interface HasTag { readonly tag: string }
abstract class Base<T> implements HasTag {
  public readonly tag: string = "base"
  public static count: number = 0
  private static readonly secret: number = 99
  declare ghost: number
  abstract val: T
  [key: string]: unknown
  protected constructor(protected_v: T) {
    Base.count++
    this._v = protected_v
  }
  private _v: T
  public abstract get(): T
  protected read(): T { return this._v }
  public static getSecret(): number { return Base.secret }
}
class Sub extends Base<number> {
  val: number
  uninit: number
  public override get(): number { return this.read() }
  constructor(n: number) {
    super(n)
    this.val = n
  }
}
const s = new Sub(42)
class ModNames {
  public = 1
  private() { return 2 }
  readonly = 3
  declare = 4
  override = 5
  abstract = 6
  static public = 7
}
const mn = new ModNames()
return [
  s.tag, s.get(), s.val, "uninit" in s, s.uninit === undefined, "ghost" in s, Base.count, Base.getSecret(),
  mn.public, mn.private(), mn.readonly, mn.declare, mn.override, mn.abstract, ModNames.public,
]`,
  },
  {
    name: "object literal typed and generic methods and accessors",
    code: `const obj = {
  _v: 1 as number,
  m<T>(this: { _v: number }, x: T): [number, T] { return [this._v, x] },
  get v(): number { return this._v },
  set v(n: number) { this._v = n },
}
obj.v = 7
return [obj.m<string>("hi"), obj.v]`,
  },
  {
    name: "import type and export type erasure",
    code: `import type { Foo } from "missing-a"
import type Def from "missing-b"
import type * as NS from "missing-c"
import { type Bar } from "missing-d"
import Def2, { type Baz, a } from "mod"
export type { Foo, Def, NS, Bar, Baz }
export type * from "missing-e"
export type * as Re from "missing-f"
export interface ExportedI { x: number }
export type ExportedT = string
export declare const exportedDecl: number
export function exportedOverload(x: number): number;
export namespace ExportedNs { export type Inner = number }
export { type ExportedI }
export as namespace GlobalLib
return [Def2.b, a]`,
  },
  {
    name: "declare ambient does not shadow host globals",
    code: `declare const double: (n: number) => number
declare let x: string
declare var y: number
declare function noop(): void
declare class Ghost { constructor(a: number) }
declare abstract class AbsGhost {}
declare enum AmbientE { A, B }
declare const enum AmbientCE { C }
declare namespace AmbientNS { const k: number }
declare module "ambient-mod" { export const m: number }
declare global { interface Window { custom: number } }
return double(21)`,
  },
  {
    name: "type-only namespaces erased",
    code: `namespace Empty {}
namespace TypesOnly {
  export type T = number
  export interface I { x: T }
  namespace Inner {
    type U = string
  }
}
namespace A.B {
  export type C = boolean
}
const x: TypesOnly.T = 9
const y: A.B.C = true
return [x, y]`,
  },
  {
    name: "catch annotation and repl trailing type declarations",
    code: `let msg: string = ""
try {
  throw new Error("boom")
} catch (e: unknown) {
  msg = (e as Error).message
}
msg
type Trailing = number
interface AlsoTrailing {}`,
  },
  {
    name: "type-only program returns null",
    code: `type A = number
interface B { x: A }`,
  },
  {
    name: "contextual keywords as identifiers and newline rules",
    code: `const type = 1
const declare = 2
const abstract = 3
const namespace = 4
const module = 5
const as = 6
const satisfies = 7
const afterBang = 1
!false
const afterAs = 1
as
const afterSat = 1
satisfies
return [type, declare, abstract, namespace, module, as, satisfies]`,
  },
  {
    name: "Function.prototype.toString on TypeScript functions and methods",
    code: `function f(x: number): number { return x }
const id = <T>(x: T): T => x
abstract class A {
  public m(x: number): number { return x }
  public static sm(x: number): number { return x }
  protected static override async *gen<T>(x: T): AsyncGenerator<T> { yield x }
}
return [f.toString(), id.toString(), A.toString(), A.prototype.m.toString(), A.sm.toString(), A.gen.toString()]`,
  },

  // --- Non-erasable TypeScript refusals (UnsupportedSyntax with exact line & col) ---
  { name: "refuse enum", code: `const a = 1
enum Color { Red, Green }` },
  { name: "refuse const enum in unreached block", code: `if (false) { const enum Dir { Up, Down } }` },
  { name: "refuse export enum", code: `export enum E { A }` },
  { name: "refuse namespace with values", code: `const a = 1
namespace N { export const x = 1 }` },
  { name: "refuse nested namespace with values", code: `namespace Outer {
  type T = number
  namespace Inner { export const x = 1 }
}` },
  { name: "refuse constructor param property", code: `class A {
  constructor(x: number, private readonly y: string = "a") {}
}` },
  { name: "refuse class decorator", code: `const a = 1
@dec
class A {}` },
  { name: "refuse member decorator", code: `class A {
  @dec
  m() {}
}` },
  { name: "refuse param decorator", code: `class A {
  m(@dec x: number) {}
}` },
  { name: "refuse import equals", code: `const a = 1
import fs = require("fs")` },
  { name: "refuse import type equals", code: `import type fs = require("fs")` },
  { name: "refuse export equals", code: `const x = 1
export = x` },
  { name: "refuse angle bracket assertion", code: `const x = 1
const y = <number>x` },

  // --- Mode isolation & value export refusal ---
  { name: "js mode refuses type annotation", code: `const x: number = 1`, typescript: false },
  { name: "js mode refuses decorator as ParseError", code: `@dec class A {}`, typescript: false },
  { name: "ts mode still refuses value export as ParseError", code: `export const x: number = 1`, typescript: true },
  { name: "ts mode refuses an export list as it does in js mode", code: `const x = 1
export { x }`, typescript: true },
]

const describeError = (e: { kind: string; message: string; location?: { line: number; column: number } }) => ({
  kind: e.kind,
  message: e.message,
  ...(e.location ? { location: [e.location.line, e.location.column] } : {}),
})

const recorded = []
for (const c of cases) {
  const typescript = c.typescript ?? true
  const rt = makeRuntime()
  const compiled = rt.compile(c.code, { typescript })
  const executed = await ref.Effect.runPromise(rt.execute(c.code, { typescript }))
  recorded.push({
    name: c.name,
    code: c.code,
    typescript,
    compile: compiled.ok ? { ok: true } : { ok: false, error: describeError(compiled.error) },
    execute: executed.ok
      ? { ok: true, value: executed.value, logs: executed.logs ?? [] }
      : { ok: false, error: describeError(executed.error), logs: executed.logs ?? [] },
  })
}

writeRecording(join(import.meta.dir, "typescript.json"), { cases: recorded })
console.log(`recorded ${recorded.length} TypeScript parity cases`)
