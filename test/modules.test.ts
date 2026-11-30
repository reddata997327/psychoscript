import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { join } from "node:path"
import { Effect } from "effect"
import { type Diagnostic, fromBytes, Host, type ModuleSpec, Runtime, SnapshotError, toBytes } from "../src/index.js"
import { Host as EffectHost, Runtime as EffectRuntime } from "../src/effect/index.js"

type ModuleConfig =
  | { readonly kind: "global"; readonly name: string; readonly internal?: boolean }
  | {
      readonly kind: "source"
      readonly code: string
      readonly host?: boolean
      readonly internal?: boolean
      readonly typescript?: boolean
    }

type RecordedCase = {
  readonly name: string
  readonly entry: string
  readonly sources: ReadonlyArray<{
    readonly name: string
    readonly code: string
    readonly host?: boolean
    readonly internal?: boolean
    readonly typescript?: boolean
  }>
  readonly modules?: Readonly<Record<string, ModuleConfig>>
  readonly compiled?: boolean
  readonly typescript?: boolean
  readonly compile?: { readonly ok: boolean; readonly error?: Diagnostic }
  readonly outcome?: Runtime.Result
  readonly again?: Runtime.Result
  readonly resume?: Runtime.Outcome
  readonly log: Array<unknown>
}

const fixture = JSON.parse(
  readFileSync(join(import.meta.dir, "../rust/conformance/modules.json"), "utf8"),
) as { readonly executes: ReadonlyArray<RecordedCase>; readonly suspensions: ReadonlyArray<RecordedCase> }

const toRuntimeModules = (modules?: Readonly<Record<string, ModuleConfig>>): Record<string, ModuleSpec> | undefined => {
  if (!modules) return undefined
  const out: Record<string, ModuleSpec> = {}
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
  let resumed = false
  let started!: () => void
  const waiting = new Promise<void>((resolve) => (started = resolve))
  const runtime = Runtime.make({
    modules: toRuntimeModules(modules),
    globals: () => ({
      record: Host.fn(([tag]) => void log.push(String(tag))),
      pub: Host.fn(() => "public"),
      load: Host.fn(([n]) => Promise.resolve(Number(n)), { type: "async", idempotent: true }),
      Bun: { file: Host.fn(([name]) => ({ name: String(name) })) },
      api: Host.namespace({
        keys: (path) => (path.length === 0 ? ["ping"] : []),
        resolve: (path) =>
          path.join(".") === "ping" ? Host.fn(() => "ns-pong") : Host.missing(`No api.${path.join(".")}`, [], "NotFound"),
      }),
    }),
    internalGlobals: () => ({
      __secret: Host.fn(([x]) => `secret:${String(x)}`),
      __hostApi: {
        ping: Host.fn(() => "pong"),
        register: Host.fn(([name]) => void log.push(["register", String(name)])),
        emit: Host.fn(([msg]) => void log.push(["emit", String(msg)])),
      },
      __wait: Host.fn(
        ([n]) => {
          if (!resumed) {
            started()
            return new Promise(() => {})
          }
          return Promise.resolve(Number(n) * 10)
        },
        { type: "async", idempotent: true },
      ),
    }),
  })
  return { runtime, log, waiting, markResumed: () => (resumed = true) }
}

describe("linked modules", () => {
  test("executes match recorded conformance cases", async () => {
    expect(fixture.executes.length).toBeGreaterThanOrEqual(18)
    for (const entry of fixture.executes) {
      const made = make(entry.modules)
      const input = { entry: entry.entry, sources: entry.sources }
      const tsOpt = entry.typescript ? { typescript: true } : undefined
      if (entry.compiled) {
        const compiled = made.runtime.compile(input, tsOpt)
        expect(compiled.ok, entry.name).toBe(entry.compile!.ok)
        if (compiled.ok) {
          expect(await made.runtime.execute(compiled.compiled), `${entry.name} first`).toEqual(entry.outcome!)
          expect(await made.runtime.execute(compiled.compiled), `${entry.name} again`).toEqual(entry.again!)
        } else {
          expect(compiled.error, entry.name).toEqual(entry.compile!.error!)
        }
      } else {
        expect(await made.runtime.execute(input, tsOpt), entry.name).toEqual(entry.outcome!)
      }
      expect(made.log, `${entry.name} log`).toEqual(entry.log)
    }
    // Pin key recording values so a bad regeneration cannot silently pass.
    const carrier = fixture.executes.find((c) => c.name === "plugin-carrier-compiled")
    expect(carrier?.outcome).toEqual({ ok: true, value: "HELLO WORLD!", metadata: null })
    const cycle = fixture.executes.find((c) => c.name === "cycle-three-way")
    expect((cycle?.outcome as { error?: { message?: string } })?.error?.message).toContain("Circular dependency: a.js -> b.js -> c.js -> a.js.")
  })

  test("suspend, resume from bytes, and snapshot validation", async () => {
    for (const entry of fixture.suspensions) {
      const made = make(entry.modules)
      const program = made.runtime.program({ entry: entry.entry, sources: entry.sources })
      const running = program.run()
      await made.waiting
      const suspended = await program.suspend()
      expect(suspended.ok, entry.name).toBe("suspended")
      expect(await running, entry.name).toEqual(suspended)
      if (suspended.ok !== "suspended") continue

      const bytes = toBytes(suspended.state)
      made.markResumed()
      expect(await made.runtime.resume(bytes).run(), entry.name).toEqual(entry.resume!)
      expect(made.log, entry.name).toEqual(entry.log)

      // Mismatched internalGlobals, tampered saved sources and a forged host mark are refused.
      const wrong = Runtime.make({ modules: toRuntimeModules(entry.modules) })
      await expect(wrong.resume(bytes).run()).rejects.toThrow(SnapshotError)
      const tampered = fromBytes(bytes) as { header: { sources: Array<{ code: string }> } }
      tampered.header.sources[0]!.code += " "
      await expect(made.runtime.resume(tampered as never).run()).rejects.toThrow(SnapshotError)
      const forged = fromBytes(bytes) as { header: { sources: Array<{ host?: boolean }> } }
      forged.header.sources.find((source) => !source.host)!.host = true
      await expect(made.runtime.resume(forged as never).run()).rejects.toThrow(SnapshotError)
    }
  })

  test("works with psychoscript/effect Runtime", async () => {
    const rt = EffectRuntime.make({
      internalGlobals: () => ({ __tag: EffectHost.fn(([s]) => Effect.succeed(`[${s}]`)) }),
      modules: { "opencode:plugin": { host: true, code: `export const wrap = (s) => __tag(s)` } },
    })
    const result = await Effect.runPromise(
      rt.execute({
        entry: "main.js",
        sources: [
          { name: "dep.js", code: `export const name = "ok"` },
          { name: "main.js", code: `import { wrap } from "opencode:plugin"; import { name } from "./dep.js"; return wrap(name)` },
        ],
      }),
    )
    expect(result).toEqual({ ok: true, value: "[ok]", metadata: null })
  })
})
