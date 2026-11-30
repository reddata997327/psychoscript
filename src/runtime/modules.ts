import { define, get, Obj, type Value } from "./objects.js"

/**
 * A module registered in `Runtime.make({ modules })`:
 * - a global name string (`{ bun: "Bun" }`) or `{ global, internal? }` mapping to a global (optionally visible only to
 *   host sources);
 * - `{ code, host?, internal? }`: a JavaScript module source linked into multi-module programs that import it.
 */
export type ModuleSpec =
  | string
  | { readonly global: string; readonly internal?: boolean | undefined }
  | {
      readonly code: string
      readonly host?: boolean | undefined
      readonly internal?: boolean | undefined
      /** Parse this module as erasable TypeScript; defaults to true when the module name ends in `.ts` or `.mts`. */
      readonly typescript?: boolean | undefined
    }

/** Whether a module name defaults to TypeScript mode (`.ts` or `.mts`). */
export const isTypeScriptName = (name: string): boolean => name.endsWith(".ts") || name.endsWith(".mts")

/**
 * What `import` and `require` load: a global, by the Node module name that provides it. `fs` loads the `fs` global
 * and `crypto` the `crypto` global; the names below come from globals with different names. A module that would be
 * empty isn't available.
 */
const aliases: Record<string, (global: (name: string) => Value) => Value> = {
  "fs/promises": (global) => {
    const fs = global("fs")
    return fs instanceof Obj ? get(fs, "promises") : undefined
  },
  url: (global) => pick(global, ["URL", "URLSearchParams"]),
  util: (global) => pick(global, ["TextEncoder", "TextDecoder"]),
  buffer: (global) => pick(global, ["Buffer", "atob", "btoa"]),
}

/** `node:fs` names the same module as `fs`. */
export const moduleName = (specifier: string) => (specifier.startsWith("node:") ? specifier.slice(5) : specifier)

/** Whether a specifier is a relative path (`./...`, `../...`, `.`, `..`). */
export const isRelativeSpecifier = (specifier: string): boolean =>
  specifier === "." || specifier === ".." || specifier.startsWith("./") || specifier.startsWith("../")

/**
 * Resolves a relative specifier against `from`, refusing paths that climb above the root.
 */
export const resolveRelative = (from: string, specifier: string): string | undefined => {
  const leadingSlash = from.startsWith("/")
  const parts = from.split("/").filter((part) => part.length > 0)
  parts.pop()
  for (const segment of specifier.split("/")) {
    if (segment === "" || segment === ".") continue
    if (segment === "..") {
      if (parts.length === 0) return undefined
      parts.pop()
    } else {
      parts.push(segment)
    }
  }
  if (parts.length === 0) return undefined
  return (leadingSlash ? "/" : "") + parts.join("/")
}

// Node's core modules, fixed here so every host gives the same answer (Bun's `isBuiltin` also claims `ws` and `undici`).
const core = new Set(
  "assert async_hooks buffer child_process cluster console constants crypto dgram diagnostics_channel dns domain events fs http http2 https inspector module net os path perf_hooks process punycode querystring readline repl stream string_decoder sys timers tls trace_events tty url util v8 vm wasi worker_threads zlib".split(
    " ",
  ),
)

/** Whether a specifier names a module a runtime provides, as Node's and Bun's own modules are, rather than a package. */
export const isRuntimeModule = (specifier: string) =>
  specifier.startsWith("node:") ||
  specifier === "bun" ||
  specifier.startsWith("bun:") ||
  core.has(specifier.split("/")[0]!)

/** Looks up a `ModuleSpec` entry by exact specifier or `node:`-stripped name. */
export const lookupModuleSpec = (
  specifier: string,
  hosted: Readonly<Record<string, ModuleSpec>>,
): ModuleSpec | undefined => {
  if (Object.hasOwn(hosted, specifier)) return hosted[specifier]
  const name = moduleName(specifier)
  if (name !== specifier && Object.hasOwn(hosted, name)) return hosted[name]
  return undefined
}

/** `hosted` names the global a host's own module names load (`{ bun: "Bun" }`). */
export const resolveModule = (
  specifier: string,
  global: (name: string) => Value,
  hosted: Readonly<Record<string, ModuleSpec>> = {},
  allowInternal = false,
): Value => {
  const name = moduleName(specifier)
  const spec = lookupModuleSpec(specifier, hosted)
  let named: string | undefined
  if (typeof spec === "string") {
    named = spec
  } else if (spec !== undefined && "global" in spec) {
    if (spec.internal && !allowInternal) return undefined
    named = spec.global
  }
  return global(name) ?? (named === undefined ? undefined : global(named)) ?? aliases[name]?.(global)
}

function pick(global: (name: string) => Value, names: ReadonlyArray<string>): Value {
  const found = names.flatMap((name) => {
    const value = global(name)
    return value === undefined ? [] : [[name, value] as const]
  })
  if (found.length === 0) return undefined
  const module = new Obj(null)
  for (const [name, value] of found) define(module, name, value)
  return module
}
