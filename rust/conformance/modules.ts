#!/usr/bin/env bun

// Regenerates conformance/modules.json: linked ES modules against the TypeScript reference (src/).
// Replayed by both test/modules.test.ts (TS) and rust/crates/psychoscript/tests/modules.rs (Rust).

import { join } from "node:path"
import { writeRecording } from "./recording.js"
import { reference } from "./reference.js"

const ref = await reference(process.argv[2] ?? process.env.PSYCHOSCRIPT_REF)
const Effect = ref.Effect
const Fiber = ref.Fiber
const Host = ref.Language.Host
const Runtime = ref.Language.Runtime

type SourceEntry = {
  readonly name: string
  readonly code: string
  readonly host?: boolean
  readonly internal?: boolean
  readonly typescript?: boolean
}

type ModuleConfig =
  | { readonly kind: "global"; readonly name: string; readonly internal?: boolean }
  | {
      readonly kind: "source"
      readonly code: string
      readonly host?: boolean
      readonly internal?: boolean
      readonly typescript?: boolean
    }

type ExecuteCase = {
  readonly name: string
  readonly entry: string
  readonly sources: ReadonlyArray<SourceEntry>
  readonly modules?: Readonly<Record<string, ModuleConfig>>
  readonly compiled?: boolean
  readonly typescript?: boolean
}

type SuspendCase = {
  readonly name: string
  readonly entry: string
  readonly sources: ReadonlyArray<SourceEntry>
  readonly modules?: Readonly<Record<string, ModuleConfig>>
}

const toRuntimeModules = (modules?: Readonly<Record<string, ModuleConfig>>) => {
  if (!modules) return undefined
  const out: Record<string, unknown> = {}
  for (const [key, spec] of Object.entries(modules)) {
    out[key] =
      spec.kind === "global"
        ? spec.internal
          ? { global: spec.name, internal: true }
          : spec.name
        : {
            code: spec.code,
            ...(spec.host ? { host: true } : {}),
            ...(spec.internal ? { internal: true } : {}),
            ...(spec.typescript !== undefined ? { typescript: spec.typescript } : {}),
          }
  }
  return out
}

const make = (modules?: Readonly<Record<string, ModuleConfig>>) => {
  const log: Array<unknown> = []
  const state = { resumed: false, started: () => {} }
  const waiting = new Promise<void>((resolve) => (state.started = resolve))
  const pending = () => Effect.callback(() => state.started())
  const runtime = Runtime.make({
    modules: toRuntimeModules(modules),
    globals: () => ({
      record: Host.fn(([tag]: ReadonlyArray<unknown>) => void log.push(String(tag))),
      pub: Host.fn(() => "public"),
      load: Host.fn(([n]: ReadonlyArray<unknown>) => Effect.succeed(Number(n)), { type: "async", idempotent: true }),
      Bun: { file: Host.fn(([name]: ReadonlyArray<unknown>) => ({ name: String(name) })) },
      api: Host.namespace({
        keys: (path: ReadonlyArray<string>) => (path.length === 0 ? ["ping"] : []),
        resolve: (path: ReadonlyArray<string>) =>
          path.join(".") === "ping"
            ? Host.fn(() => "ns-pong")
            : Host.missing(`No api.${path.join(".")}`, [], "NotFound"),
      }),
    }),
    internalGlobals: () => ({
      __secret: Host.fn(([x]: ReadonlyArray<unknown>) => `secret:${String(x)}`),
      __hostApi: {
        ping: Host.fn(() => "pong"),
        register: Host.fn(([name]: ReadonlyArray<unknown>) => void log.push(["register", String(name)])),
        emit: Host.fn(([msg]: ReadonlyArray<unknown>) => void log.push(["emit", String(msg)])),
      },
      __wait: Host.fn(
        ([n]: ReadonlyArray<unknown>) =>
          Effect.suspend(() => (state.resumed ? Effect.succeed(Number(n) * 10) : pending())),
        { type: "async", idempotent: true },
      ),
    }),
  })
  return { runtime, log, state, waiting }
}

const executes: ReadonlyArray<ExecuteCase> = [
  {
    name: "imports-exports-defaults-reexports",
    entry: "app/init.js",
    sources: [
      {
        name: "lib/math.js",
        code: `
export const PI = 3
export function add(a, b) { return a + b }
export class Box { constructor(v) { this.v = v } }
const hidden = 10
export { hidden as ten }
export default function mul(a, b) { return a * b }
`,
      },
      { name: "lib/anon-fn.js", code: `export default function() { return 1 }` },
      { name: "lib/anon-cls.js", code: `export default class { value() { return 2 } }` },
      { name: "lib/anon-val.js", code: `export default 40 + 2` },
      {
        name: "app/re.js",
        code: `
export { add as sum, ten, default as multiply } from "../lib/math.js"
import * as mathNs from "../lib/math.js"
export { mathNs }
export const { x, y: [z] } = { x: 4, y: [5] }
export default class Pair { constructor(a, b) { this.total = a + b } }
`,
      },
      {
        name: "app/init.js",
        code: `
import Pair, { sum, ten, multiply, mathNs, x, z } from "./re.js"
import * as re from "./re.js"
import fn from "../lib/anon-fn.js"
import Cls from "../lib/anon-cls.js"
import val from "../lib/anon-val.js"
return {
  calc: multiply(sum(2, 3), ten),
  box: new mathNs.Box(mathNs.PI).v,
  pair: new Pair(x, z).total,
  anon: [fn.name, fn(), Cls.name, new Cls().value(), val],
  tag: Object.prototype.toString.call(re),
  proto: Object.getPrototypeOf(re),
}
`,
      },
    ],
  },
  {
    name: "readonly-namespace-imports-and-this",
    entry: "main.js",
    sources: [
      {
        name: "dep.js",
        code: `
export let x = 1
x = 2
export function who() { return this }
`,
      },
      {
        name: "main.js",
        code: `
import * as dep from "./dep.js"
import { x, who } from "./dep.js"
const errors = []
for (const fn of [
  () => { dep.x = 9 },
  () => { dep.extra = 1 },
  () => { delete dep.x },
  () => { x = 9 },
]) {
  try { fn() } catch (e) { errors.push(e.name) }
}
return { x, keys: Object.keys(dep).sort(), errors, fnThis: who() === undefined, nsThis: dep.who() === dep }
`,
      },
    ],
  },
  {
    name: "evaluation-order-and-once",
    entry: "main.js",
    sources: [
      { name: "unused.js", code: `record("unused")` },
      { name: "shared.js", code: `record("shared"); export const id = { n: 1 }` },
      { name: "side.js", code: `record("side")` },
      { name: "a.js", code: `import { id } from "./shared.js"; record("a"); export const a = id` },
      { name: "b.js", code: `import "./side.js"; import { id } from "./shared.js"; record("b"); export const b = id` },
      { name: "main.js", code: `import { a } from "./a.js"; import { b } from "./b.js"; record("main"); return a === b` },
    ],
  },
  {
    name: "top-level-await-order",
    entry: "main.js",
    sources: [
      { name: "dep.js", code: `record("dep-start"); export const v = await load(21); record("dep-end")` },
      { name: "main.js", code: `import { v } from "./dep.js"; record("main"); return v * 2` },
    ],
  },
  {
    name: "cycle-self",
    entry: "a.js",
    sources: [{ name: "a.js", code: `import "./a.js"` }],
  },
  {
    name: "cycle-three-way",
    entry: "a.js",
    sources: [
      { name: "a.js", code: `import "./b.js"` },
      { name: "b.js", code: `export { x } from "./c.js"` },
      { name: "c.js", code: `import "./a.js"; export const x = 1` },
    ],
  },
  {
    name: "unknown-relative",
    entry: "init.js",
    sources: [{ name: "init.js", code: `import { x } from "./missing.js"` }],
  },
  {
    name: "escaping-relative",
    entry: "dir/init.js",
    // Climbing above the root is refused, not stopped there: `outside.js` exists at the root.
    sources: [
      { name: "outside.js", code: `export const x = 1` },
      { name: "dir/init.js", code: `import { x } from "../../outside.js"` },
    ],
  },
  {
    name: "unknown-bare",
    entry: "init.js",
    sources: [{ name: "init.js", code: `import x from "unknown-pkg"` }],
  },
  {
    name: "missing-named-export",
    entry: "main.js",
    sources: [
      { name: "a.js", code: `export const x = 1` },
      { name: "main.js", code: `import { nope } from "./a.js"` },
    ],
  },
  {
    name: "missing-default-export",
    entry: "main.js",
    sources: [
      { name: "a.js", code: `export const x = 1` },
      { name: "main.js", code: `import def from "./a.js"` },
    ],
  },
  {
    name: "undeclared-export",
    entry: "main.js",
    sources: [{ name: "main.js", code: `export { ghost }` }],
  },
  {
    name: "export-star-unsupported",
    entry: "main.js",
    sources: [
      { name: "a.js", code: `export const x = 1` },
      { name: "main.js", code: `export * from "./a.js"` },
    ],
  },
  {
    name: "runtime-error-location",
    entry: "init.js",
    sources: [
      { name: "shout.js", code: `export function shout(s) {\n  return s.toUpperCase()\n}` },
      { name: "init.js", code: `import { shout } from "./shout.js"\nreturn shout(null)` },
    ],
  },
  {
    name: "stack-names-modules",
    entry: "init.js",
    sources: [
      { name: "shout.js", code: `export function boom() {\n  return new Error("kaboom")\n}` },
      { name: "mid.js", code: `import { boom } from "./shout.js"\nexport const wrap = () => boom()` },
      { name: "init.js", code: `import { wrap } from "./mid.js"\nreturn wrap().stack.split("\\n")` },
    ],
  },
  {
    name: "host-source-and-internal-globals",
    entry: "init.js",
    modules: {
      bun: { kind: "global", name: "Bun" },
      "my:api": { kind: "global", name: "api" },
      "opencode:host": { kind: "global", name: "__hostApi", internal: true },
      "opencode:plugin": {
        kind: "source",
        host: true,
        code: `
import { ping } from "opencode:host"
export function callSecret(v) { return __secret(v) + ":" + ping() }
export function makeErr() { return new Error("from-host") }
`,
      },
    },
    sources: [
      { name: "shout.js", code: `export const shout = (s) => s.toUpperCase()` },
      {
        name: "init.js",
        code: `
import { callSecret, makeErr } from "opencode:plugin"
import { file } from "bun"
import api from "my:api"
import { shout } from "./shout.js"
let caught = null
try { __secret("x") } catch (e) { caught = e.name }
let reqCaught = null
try { require("opencode:host") } catch (e) { reqCaught = e.name }
return {
  viaHost: callSecret(shout("hi")),
  pub: pub(),
  bun: file("a").name,
  ns: api.ping(),
  typeofSecret: typeof __secret,
  caught,
  reqCaught,
  stack: makeErr().stack.split("\\n"),
}
`,
      },
    ],
  },
  {
    name: "non-host-cannot-import-internal-module",
    entry: "init.js",
    modules: { "opencode:host": { kind: "global", name: "__hostApi", internal: true } },
    sources: [{ name: "init.js", code: `import { ping } from "opencode:host"` }],
  },
  {
    name: "non-host-cannot-import-internal-source-module",
    entry: "init.js",
    modules: { "opencode:host": { kind: "source", host: true, internal: true, code: `export const secret = 1` } },
    sources: [{ name: "init.js", code: `import { secret } from "opencode:host"` }],
  },
  {
    // A file named as a runtime source module is not that module, and no path reaches one in its place: the host's
    // module would otherwise import the file, or the program the internal module.
    name: "runtime-source-module-name-is-not-a-file",
    entry: "init.js",
    modules: {
      "opencode:host": { kind: "source", host: true, internal: true, code: `export const secret = () => __secret("x")` },
      "opencode:plugin": {
        kind: "source",
        host: true,
        code: `import { secret } from "opencode:host"\nexport const viaHost = () => secret()`,
      },
    },
    sources: [
      { name: "opencode:host", code: `export const secret = 0` },
      {
        name: "init.js",
        code: `import { viaHost } from "opencode:plugin"\nimport { secret } from "./opencode:host"\nreturn [viaHost(), secret]`,
      },
    ],
  },
  {
    name: "node-prefix-names-the-same-module",
    entry: "init.js",
    modules: { state: { kind: "source", code: `record("state")\nexport const box = {}` } },
    sources: [
      {
        name: "init.js",
        code: `import { box } from "node:state"\nimport { box as again } from "state"\nreturn box === again`,
      },
    ],
  },
  {
    name: "host-reexport-of-a-missing-name",
    entry: "init.js",
    modules: { bun: { kind: "global", name: "Bun" } },
    sources: [
      { name: "re.js", code: `export const one = 1\nexport { file, nope } from "bun"` },
      { name: "init.js", code: `import { one } from "./re.js"\nreturn one` },
    ],
  },
  {
    name: "host-source-call-names-its-own-callee",
    entry: "init.js",
    modules: { "opencode:plugin": { kind: "source", host: true, code: `export function run(f) { return f() }` } },
    sources: [{ name: "init.js", code: `import { run } from "opencode:plugin"\nrun(undefined)` }],
  },
  {
    name: "host-source-vm-error-locates-at-plugin",
    entry: "init.js",
    modules: { "opencode:plugin": { kind: "source", host: true, code: `export function readProp(o) { return o.x }` } },
    sources: [{ name: "init.js", code: `import { readProp } from "opencode:plugin"\nreadProp(null)` }],
  },
  {
    name: "host-source-throw-locates-at-plugin",
    entry: "init.js",
    modules: {
      "opencode:plugin": { kind: "source", host: true, code: `export function failType() { throw new TypeError("bad arg") }` },
    },
    sources: [{ name: "init.js", code: `import { failType } from "opencode:plugin"\nfailType()` }],
  },
  {
    name: "plugin-carrier-compiled",
    entry: "opencode:entry",
    compiled: true,
    modules: {
      "opencode:host": { kind: "global", name: "__hostApi", internal: true },
      "opencode:plugin": {
        kind: "source",
        host: true,
        code: `
import { register, emit } from "opencode:host"
const handlers = {}
export function define(setup) { return { setup } }
export function run(name, arg) { return handlers[name](arg) }
export function tasked() {
  return {
    command(name, fn) { register(name); handlers[name] = fn },
    toast(msg) { emit(msg) },
  }
}
`,
      },
    },
    sources: [
      {
        name: "opencode:entry",
        host: true,
        code: `
import plugin from "plugin:entry"
import { run, tasked } from "opencode:plugin"
const api = tasked()
plugin.setup(api)
return run("hello", "world")
`,
      },
      { name: "shout.js", code: `export function shout(s) { return s.toUpperCase() + "!" }` },
      {
        name: "plugin:entry",
        code: `
import { define } from "opencode:plugin"
import { shout } from "./shout.js"
export default define((setup) => {
  setup.command("hello", (who) => {
    const msg = shout("hello " + who)
    setup.toast(msg)
    return msg
  })
})
`,
      },
    ],
  },
  {
    name: "ts-linked-mixed-and-type-reexports",
    entry: "init.ts",
    modules: {
      "opencode:host": { kind: "global", name: "__hostApi", internal: true },
      "opencode:plugin": {
        kind: "source",
        host: true,
        typescript: true,
        code: `
import { ping } from "opencode:host"
export interface Cfg { readonly prefix: string }
export function tag(s: string, cfg: Cfg): string {
  return cfg.prefix + ":" + s + ":" + ping()
}
`,
      },
    },
    sources: [
      {
        name: "types.ts",
        code: `
export interface Item { id: number; label: string }
export type Pair<A, B> = [A, B]
export const version: string = "v2"
export function format(x: number): string;
export function format(x: string): string;
export function format(x: number | string): string { return String(x) }
`,
      },
      {
        name: "barrel.ts",
        code: `
export type { Item, Pair } from "./types.ts"
export { type Item as AliasItem, version, format } from "./types.ts"
export type * from "./types.ts"
export { type NeverLoaded } from "./missing-types.ts"
`,
      },
      { name: "plain.js", code: `export function shout(s) { return s.toUpperCase() }` },
      {
        name: "init.ts",
        code: `
import type { Item, Pair } from "./barrel.ts"
import { type AliasItem, version, format } from "./barrel.ts"
import type { Cfg } from "opencode:plugin"
import { tag } from "opencode:plugin"
import { shout } from "./plain.js"
const item: Item = { id: 7, label: shout("ok") }
const p: Pair<string, string> = [format(item.id), item.label] satisfies [string, string]
const cfg: Cfg = { prefix: version }
return [p, tag(item.label, cfg)]
type Trailing = AliasItem
`,
      },
    ],
  },
  {
    // Export lists with no type in them, and a module with neither import nor export, which is still a module.
    name: "ts-export-lists-and-top-level-for-await",
    entry: "init.ts",
    sources: [
      {
        name: "values.ts",
        code: `const one: number = 1\nconst two: number = 2\nexport { one, two as deux }\nexport { one as default }`,
      },
      { name: "barrel.ts", code: `export { one, deux } from "./values.ts"\nexport { default as uno } from "./values.ts"` },
      { name: "effects.ts", code: `for await (const n of [1, 2] as number[]) record(String(n))` },
      { name: "init.ts", code: `import "./effects.ts"\nimport { one, deux, uno } from "./barrel.ts"\nreturn [one, deux, uno]` },
    ],
  },
  {
    name: "ts-type-only-cycle-allowed",
    entry: "a.ts",
    sources: [
      { name: "b.ts", code: `import type { A } from "./a.ts"\nexport type B = { a?: A }\nexport const n: number = 9` },
      { name: "a.ts", code: `import { n, type B } from "./b.ts"\nexport type A = { b?: B }\nreturn n` },
    ],
  },
  {
    name: "ts-non-erasable-enum-refused-with-module",
    entry: "init.ts",
    sources: [
      { name: "bad.ts", code: `const a: number = 1\nexport enum Color { Red, Blue }` },
      { name: "init.ts", code: `import { Color } from "./bad.ts"\nreturn Color` },
    ],
  },
  {
    name: "ts-value-import-of-type-refused",
    entry: "init.ts",
    sources: [
      { name: "types.ts", code: `export type Foo = number` },
      { name: "init.ts", code: `import { Foo } from "./types.ts"\nreturn Foo` },
    ],
  },
  {
    name: "ts-js-file-rejects-annotations-by-default",
    entry: "plain.js",
    sources: [{ name: "plain.js", code: `const x: number = 1\nreturn x` }],
  },
  {
    name: "ts-explicit-source-flag-on-js",
    entry: "plain.js",
    sources: [{ name: "plain.js", code: `const x: number = 11\nreturn x`, typescript: true }],
  },
  {
    name: "ts-program-option-enables-js-source",
    entry: "plain.js",
    typescript: true,
    compiled: true,
    sources: [{ name: "plain.js", code: `const x: number = 13\nreturn x` }],
  },
]

const suspensions: ReadonlyArray<SuspendCase> = [
  {
    name: "suspend-during-module-top-level-await",
    entry: "init.js",
    modules: {
      "opencode:plugin": { kind: "source", host: true, code: `export async function load(n) { return await __wait(n) }` },
    },
    sources: [
      {
        name: "dep.js",
        code: `
import { load } from "opencode:plugin"
record("dep-before")
export const count = await load(3)
record("dep-after")
`,
      },
      {
        name: "init.js",
        code: `
import { count } from "./dep.js"
record("init")
return count + 12
`,
      },
    ],
  },
  {
    name: "suspend-during-ts-module-top-level-await",
    entry: "init.ts",
    modules: {
      "opencode:plugin": {
        kind: "source",
        host: true,
        typescript: true,
        code: `export async function load(n: number): Promise<number> { return await __wait(n) as number }`,
      },
    },
    sources: [
      {
        name: "dep.ts",
        code: `
import { load } from "opencode:plugin"
export type Num = number
record("ts-dep-before")
export const count: Num = await load(3)
record("ts-dep-after")
`,
      },
      {
        name: "init.ts",
        code: `
import { count, type Num } from "./dep.ts"
record("ts-init")
const step: Num = 12
return count + step
`,
      },
    ],
  },
]

const runExecute = async (entry: ExecuteCase) => {
  const made = make(entry.modules)
  const input = { entry: entry.entry, sources: entry.sources }
  const tsOpt = entry.typescript ? { typescript: true } : undefined
  if (entry.compiled) {
    const compiled = made.runtime.compile(input, tsOpt)
    if (!compiled.ok) {
      return { ...entry, compile: { ok: false, error: compiled.error }, outcome: null, again: null, log: made.log }
    }
    const outcome = await Effect.runPromise(made.runtime.execute(compiled.compiled))
    const again = await Effect.runPromise(made.runtime.execute(compiled.compiled))
    return { ...entry, compile: { ok: true }, outcome, again, log: made.log }
  }
  const outcome = await Effect.runPromise(made.runtime.execute(input, tsOpt))
  return { ...entry, outcome, log: made.log }
}

const runSuspend = async (entry: SuspendCase) => {
  const made = make(entry.modules)
  const input = { entry: entry.entry, sources: entry.sources }
  const program = made.runtime.program(input)
  const fiber = Effect.runFork(program.run())
  await made.waiting
  const suspended = await Effect.runPromise(program.suspend())
  const ran = await Effect.runPromise(Fiber.join(fiber))
  if (suspended.ok !== "suspended") throw new Error(`Expected suspended for ${entry.name}`)
  const bytes = ref.Language.toBytes(suspended.state)
  made.state.resumed = true
  const resume = await Effect.runPromise(made.runtime.resume(bytes).run())
  return { ...entry, same: ran === suspended, resume, log: made.log }
}

const record = async () => ({
  executes: await Promise.all(executes.map(runExecute)),
  suspensions: await Promise.all(suspensions.map(runSuspend)),
})

const first = await record()
const second = await record()
if (JSON.stringify(first) !== JSON.stringify(second)) {
  throw new Error("Non-deterministic modules recording!")
}
await writeRecording(join(import.meta.dir, "modules.json"), first)
console.log(`Wrote ${first.executes.length} executes and ${first.suspensions.length} suspensions to modules.json`)
