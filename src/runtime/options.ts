import type { Json } from "../data.js"
import { type Engine, engines, preferEngine } from "../engine.js"
import type { Run, Setup } from "./execute.js"
import type { ModuleSpec } from "./modules.js"

export type { ModuleSpec }

/** One named source file of a linked-module program. */
export type SourceFile = {
  /** The module's name, used in imports, diagnostics, and stack traces (for example `"init.js"` or `"opencode:plugin"`). */
  readonly name: string
  /** The module's source code. */
  readonly code: string
  /**
   * Marks this source as the host's: errors raised in it (and host calls made from it) are located at the nearest
   * non-host frame on the stack, and it can read internal host globals and import internal host modules.
   */
  readonly host?: boolean | undefined
  /** Only host sources may import this module. */
  readonly internal?: boolean | undefined
  /**
   * Parse this source as erasable TypeScript. Defaults to `true` when `name` ends in `.ts` or `.mts`, or when the
   * program's `typescript` option is `true`; pass an explicit boolean to override the filename default.
   */
  readonly typescript?: boolean | undefined
}

/** A multi-module program: its entry module name and its named sources. */
export type ProgramSources = {
  readonly entry: string
  readonly sources: ReadonlyArray<SourceFile>
}

/** Input to `runtime.compile`: a single source string, or named sources linked at compile time. */
export type ProgramCode = string | ProgramSources

/** Budgets enforced on each run. Time counts active time only, across every resume of a run. */
export type Limits = {
  /** Wall-clock milliseconds before interruption. No default: absent means no timeout. */
  readonly timeoutMs?: number
  /**
   * Maximum UTF-8 bytes retained from the result and logs. Warnings have a separate equal budget; truncation notices
   * are additional.
   */
  readonly maxOutputBytes?: number
}

/**
 * How a host call's arguments carry program values the host can't hold. Every host function in the runtime gets its
 * arguments this way; results are not affected.
 */
export type Translate = {
  /**
   * A program function inside an argument: `"error"` (the default) fails the call; `"drop"` leaves it out, as
   * `JSON.stringify` does: an object's key is left out, an array's item is `null`, and an argument is `undefined`.
   */
  readonly functions?: "error" | "drop" | undefined
  /**
   * A program promise inside an argument: `"error"` (the default) fails the call; `"await"` makes the call wait for it
   * to settle and use its value. A rejection fails the call with its reason.
   */
  readonly promises?: "error" | "await" | undefined
}

/** A runtime's host globals for one run: `Host.fn`, `Host.durableFn`, `Host.namespace`, and plain values of them. */
export type Globals = Readonly<Record<string, unknown>>

/** How `Runtime.make` sets up a runtime: its host globals, module aliases, limits, and argument translation. */
export type Options<G extends Globals = Globals, I extends Globals = Globals> = {
  /**
   * The globals a program reaches, made for each run when it starts and again when it resumes, so they can keep the
   * run's own state in `run.metadata`.
   */
  readonly globals?: ((run: Run) => G) | undefined
  /**
   * Host globals visible only to host-marked sources (`host: true`), made for each run when it starts and again when
   * it resumes. Non-host sources cannot see or import them.
   */
  readonly internalGlobals?: ((run: Run) => I) | undefined
  /**
   * Modules provided by the runtime: global aliases (`{ bun: "Bun" }`, `{ "opencode:host": { global: "__host", internal: true } }`)
   * or host source modules (`{ "opencode:plugin": { code: "...", host: true } }`).
   */
  readonly modules?: Readonly<Record<string, ModuleSpec>> | undefined
  /** Budgets every run gets; none by default. */
  readonly limits?: Limits | undefined
  /** How host calls receive program functions and promises inside arguments; both fail the call by default. */
  readonly translate?: Translate | undefined
  /**
   * The JavaScript engine running psychoscript: `"jsc"` (Bun, Safari), `"v8"` (Node, Chrome) or `"spidermonkey"`
   * (Firefox). Only a speed hint: it picks the program that warms the VM up when the process's first run starts, so
   * the first runtime made with it decides. Without one: `"jsc"` on Bun, `"v8"` on Node and Deno, and elsewhere a
   * guess from `Error.stack`'s layout.
   */
  readonly engine?: Engine | undefined
  /**
   * Whether a run may start from the built-ins an earlier run of this runtime used, instead of making them again (most
   * of a short run's cost). Only built-ins no program changed are handed on, and only by a run that returned with no
   * host work left running; the next run sees nothing of the earlier one. `false` makes them for every run. Default
   * `true`.
   */
  readonly reuse?: boolean | undefined
}

/** Options for compiling or parsing a source. */
export type CompileOptions = {
  /**
   * Parse the source as TypeScript and erase type-only syntax (annotations, `interface`, `type`, `as`, `satisfies`,
   * `!`, generics, `import type`/`export type`, `declare`, and class member modifiers). Non-erasable syntax
   * (`enum`, `namespace` with values, parameter properties, decorators, `import x = require`) fails with
   * `UnsupportedSyntax`. Defaults to `false` (plain JavaScript).
   */
  readonly typescript?: boolean | undefined
}

/** Options for `Runtime.program`. */
export type ProgramOptions = CompileOptions & {
  /** Read-only JSON values bound in the program's outer scope (shadowable by top-level declarations). */
  readonly bindings?: Readonly<Record<string, Json>> | undefined
  /** Names this run's host calls (`<runId>:<callId>`); a random UUID by default. */
  readonly runId?: string | undefined
}

/** How `program.suspend` saves a run's state. */
export type SuspendOptions = {
  /** The most bytes a saved state may take; a larger one fails the suspend, and the run goes on. */
  readonly maxBytes?: number
}

/** A runtime's setup from its options. Throws a `RangeError` for invalid limits or an unknown engine. */
export const makeSetup = <R>(options: Options<Globals, Globals>): Setup<R> => {
  const setup: Setup<R> = {
    limits: {
      timeoutMs: validateLimit("timeoutMs", options.limits?.timeoutMs, 1),
      maxOutputBytes: validateLimit("maxOutputBytes", options.limits?.maxOutputBytes, 0),
    },
    globals: options.globals,
    internalGlobals: options.internalGlobals,
    modules: options.modules,
    translate: {
      functions: options.translate?.functions ?? "error",
      promises: options.translate?.promises ?? "error",
    },
    idle: options.reuse === false ? undefined : [],
  }
  if (options.engine !== undefined) {
    if (!engines.includes(options.engine)) throw new RangeError(`engine must be one of ${engines.join(", ")}.`)
    preferEngine(options.engine)
  }
  return setup
}

const validateLimit = (name: string, value: number | undefined, minimum: number): number | undefined => {
  if (value !== undefined && (!Number.isSafeInteger(value) || value < minimum)) {
    throw new RangeError(`${name} must be a safe integer greater than or equal to ${minimum}.`)
  }
  return value
}
