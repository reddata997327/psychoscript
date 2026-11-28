import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { join } from "node:path"
import { Effect } from "effect"
import { type Diagnostic, Host, parseProgram, Runtime, toBytes } from "../src/index.js"
import { Host as EffectHost, Runtime as EffectRuntime } from "../src/effect/index.js"

// What `rust/conformance/typescript.ts` records from this implementation, and Rust is held to.
const recording = JSON.parse(readFileSync(join(import.meta.dir, "../rust/conformance/typescript.json"), "utf8")) as {
  readonly cases: ReadonlyArray<{
    readonly name: string
    readonly code: string
    readonly typescript: boolean
    readonly compile: unknown
    readonly execute: unknown
  }>
}

const recorded = (error: Diagnostic) => ({
  kind: error.kind,
  message: error.message,
  ...(error.location ? { location: [error.location.line, error.location.column] } : {}),
})

describe("erasable TypeScript", () => {
  const makeRuntime = () =>
    Runtime.make({
      globals: () => ({
        double: Host.fn(([n]) => Number(n) * 2),
        mod: { a: 10, b: 20 },
      }),
    })

  test("matches the parity recording Rust replays: erasure, refusals with their locations, and JavaScript mode", async () => {
    expect(recording.cases.length).toBeGreaterThan(30)
    for (const entry of recording.cases) {
      const rt = makeRuntime()
      const options = { typescript: entry.typescript }
      const compiled = rt.compile(entry.code, options)
      expect<unknown>(compiled.ok ? { ok: true } : { ok: false, error: recorded(compiled.error) }, entry.name).toEqual(
        entry.compile,
      )
      const executed = await rt.execute(entry.code, options)
      expect<unknown>(
        executed.ok
          ? { ok: true, value: executed.value, logs: executed.logs ?? [] }
          : { ok: false, error: recorded(executed.error), logs: executed.logs ?? [] },
        entry.name,
      ).toEqual(entry.execute)
    }
  })

  test("erases type-only syntax in execute, program, compile, and parseProgram", async () => {
    const rt = makeRuntime()
    const code = `
      import type { Unused } from "nonexistent"
      import { type T, a } from "mod"
      export type { Unused, T }
      export interface Shape { value: number }
      declare const double: (n: number) => number
      type Pair<A, B = A> = readonly [A, B]
      namespace TypesOnly { export type Tag = "ok" }
      function add(x: number, y: number): number
      function add(x: number, y: number): number { return x + y }
      abstract class Base<V> {
        declare ghost: string
        public readonly tag: TypesOnly.Tag = "ok";
        [k: string]: unknown
        public abstract get(): V
      }
      class Box<V> extends Base<V> {
        private v: V
        constructor(v: V) { super(); this.v = v }
        public override get(): V { return this.v }
      }
      const id = <X,>(x: X): X => x
      const pair = [double(a), add(1, 2)] as const satisfies Pair<number>
      const b = new Box<number>(pair[0]! + pair[1]!)
      return [b.tag, id<number>(b.get()), "ghost" in b]
    `

    const parsed = parseProgram(code, { typescript: true })
    expect(parsed.ok).toBe(true)

    const compiled = rt.compile(code, { typescript: true })
    expect(compiled.ok).toBe(true)
    if (!compiled.ok) return

    const fromSource = await rt.execute(code, { typescript: true })
    expect(fromSource).toEqual({ ok: true, value: ["ok", 23, false], metadata: null })

    const fromCompiled = await rt.execute(compiled.compiled)
    expect(fromCompiled).toEqual(fromSource)

    const viaProgram = await rt.program(code, { typescript: true }).run()
    expect(viaProgram).toEqual(fromSource)
  })

  test("Effect API supports typescript: true on compile, program, and execute", async () => {
    const rt = EffectRuntime.make({
      globals: () => ({
        double: EffectHost.fn(([n]) => Effect.succeed(Number(n) * 2)),
      }),
    })
    const code = "declare const double: (n: number) => number; const x: number = 21; return double(x)"
    const compiled = rt.compile(code, { typescript: true })
    expect(compiled.ok).toBe(true)
    const r = await Effect.runPromise(rt.execute(code, { typescript: true }))
    expect(r).toEqual({ ok: true, value: 42, metadata: null })
  })

  test("suspends and resumes a TypeScript program through bytes", async () => {
    const code = `
      declare const fetchNum: (n: number) => Promise<number>
      interface Acc { total: number }
      const acc: Acc = { total: 0 }
      for (const n of [1, 2, 3] as readonly number[]) {
        acc.total += await fetchNum(n)
      }
      return acc.total
    `
    const reached = Promise.withResolvers<void>()
    const waiting = Runtime.make({
      globals: () => ({
        fetchNum: Host.fn(
          ([n]) => {
            if (n === 2) {
              reached.resolve()
              return new Promise(() => {})
            }
            return Number(n) * 10
          },
          { type: "async", idempotent: true },
        ),
      }),
    })
    const program = waiting.program(code, { typescript: true })
    const running = program.run()
    await reached.promise
    const suspended = await program.suspend()
    await running
    expect(suspended.ok).toBe("suspended")
    if (suspended.ok !== "suspended") return

    const bytes = toBytes(suspended.state)
    const resuming = Runtime.make({
      globals: () => ({
        fetchNum: Host.fn(([n]) => Number(n) * 10, { type: "async", idempotent: true }),
      }),
    })
    const finished = await resuming.resume(bytes).run()
    expect(finished).toEqual({ ok: true, value: 60, metadata: null })
  })
})
