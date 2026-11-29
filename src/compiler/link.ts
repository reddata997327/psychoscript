import type {
  Identifier,
  ImportDeclaration,
  Literal,
  ModuleDeclaration,
  Pattern,
  Statement,
} from "acorn"
import { BigIntLimitParser, isAcornError, parseDiagnostic, TsBigIntLimitParser } from "../runtime/execute.js"
import { type AstNode, type Diagnostic, type DiagnosticKind, formatLocation, sourceLocation } from "../runtime/model.js"
import {
  isRelativeSpecifier,
  isTypeScriptName,
  lookupModuleSpec,
  moduleName,
  type ModuleSpec,
  resolveRelative,
} from "../runtime/modules.js"
import type { ProgramSources } from "../runtime/options.js"
import { Source } from "../runtime/source.js"
import { parseTypeScriptProgram } from "./typescript.js"

export type ExportOrigin =
  | { readonly kind: "local"; readonly localName: string }
  | { readonly kind: "reexport"; readonly targetIndex: number; readonly targetName: string }
  | { readonly kind: "hostReexport"; readonly specifier: string; readonly targetName: string; readonly node: AstNode }

export type ImportTarget =
  | { readonly kind: "source"; readonly index: number }
  | { readonly kind: "host"; readonly specifier: string }

export type LinkedModule = {
  readonly index: number
  readonly name: string
  readonly host: boolean
  readonly isEntry: boolean
  readonly source: Source
  /** Maps each `ImportDeclaration` to either a linked module index or a host specifier. */
  readonly importTargets: ReadonlyMap<ImportDeclaration, ImportTarget>
  readonly exports: ReadonlyMap<string, ExportOrigin>
}

export type LinkedGraph = {
  readonly entry: string
  readonly modules: ReadonlyArray<LinkedModule>
}

const identName = (node: Identifier | Literal): string => (node.type === "Identifier" ? node.name : String(node.value))

const fail = (
  message: string,
  node?: AstNode,
  module?: string,
  kind: DiagnosticKind = "ParseError",
): { readonly ok: false; readonly error: Diagnostic } => {
  const location = node?.loc ? sourceLocation(node, module) : undefined
  return {
    ok: false,
    error: {
      kind,
      message: `${message}${formatLocation(location)}`,
      ...(location !== undefined ? { location } : {}),
    },
  }
}

const parseModuleSource = (
  name: string,
  code: string,
  host: boolean,
  isEntry: boolean,
  typescript: boolean,
): { readonly ok: true; readonly source: Source } | { readonly ok: false; readonly error: Diagnostic } => {
  const parseOptions = {
    ecmaVersion: "latest" as const,
    sourceType: "module" as const,
    allowReturnOutsideFunction: isEntry,
    allowAwaitOutsideFunction: true,
    locations: true,
  }
  try {
    const program = typescript
      ? parseTypeScriptProgram(code, parseOptions, name, TsBigIntLimitParser)
      : { ok: true as const, program: BigIntLimitParser.parse(code, parseOptions) }
    if (!program.ok) return program
    return { ok: true, source: new Source(name, code, program.program, { moduleName: name, host, typescript }) }
  } catch (error) {
    if (!(error instanceof SyntaxError) || !isAcornError(error)) throw error
    return { ok: false, error: parseDiagnostic(error, name) }
  }
}

type SourceEntry = {
  readonly name: string
  readonly code: string
  readonly host: boolean
  readonly internal: boolean
  readonly typescript: boolean
}

type Target =
  | { readonly kind: "source"; readonly entry: SourceEntry }
  | { readonly kind: "host"; readonly specifier: string }

/**
 * Parses and links a multi-module program starting at `input.entry`, resolving relative imports, runtime modules,
 * evaluation order, cycles, and export/import bindings.
 */
export const linkProgram = (
  input: ProgramSources,
  runtimeModules: Readonly<Record<string, ModuleSpec>> = {},
  programTypescript = false,
): { readonly ok: true; readonly graph: LinkedGraph } | { readonly ok: false; readonly error: Diagnostic } => {
  const inputMap = new Map<string, SourceEntry>()
  for (const file of input.sources) {
    if (inputMap.has(file.name)) return fail(`Duplicate module "${file.name}".`)
    inputMap.set(file.name, {
      name: file.name,
      code: file.code,
      host: file.host ?? false,
      internal: file.internal ?? false,
      typescript: (file.typescript ?? isTypeScriptName(file.name)) || programTypescript,
    })
  }
  const entryFile = inputMap.get(input.entry)
  if (entryFile === undefined) return fail(`Entry module "${input.entry}" not found.`)

  const isRuntimeSource = (name: string): boolean => {
    const spec = Object.hasOwn(runtimeModules, name) ? runtimeModules[name] : undefined
    return typeof spec === "object" && "code" in spec
  }

  const resolveTarget = (
    from: SourceEntry,
    specifier: string,
    node: AstNode,
  ): { readonly ok: true; readonly target: Target } | { readonly ok: false; readonly error: Diagnostic } => {
    const checkInternal = (internal: boolean) =>
      internal && !from.host ? fail(`Cannot import internal module "${specifier}" from "${from.name}".`, node, from.name) : undefined

    if (isRelativeSpecifier(specifier)) {
      const resolved = resolveRelative(from.name, specifier)
      // A module is known by its name, so a file named as one of the runtime's source modules is not a second module
      // of that name: a path never reaches it, or it would stand in for the runtime's module, or be it.
      const target = resolved === undefined || isRuntimeSource(resolved) ? undefined : inputMap.get(resolved)
      if (target === undefined) return fail(`Cannot resolve module "${specifier}" from "${from.name}".`, node, from.name)
      return checkInternal(target.internal) ?? { ok: true, target: { kind: "source", entry: target } }
    }

    const runtimeSpec = lookupModuleSpec(specifier, runtimeModules)
    if (runtimeSpec !== undefined) {
      if (typeof runtimeSpec === "string") return { ok: true, target: { kind: "host", specifier } }
      const err = checkInternal(runtimeSpec.internal ?? false)
      if (err !== undefined) return err
      if ("code" in runtimeSpec) {
        return {
          ok: true,
          target: {
            kind: "source",
            entry: {
              // The name it is registered by: `node:x` and `x` are one module, which runs once.
              name: Object.hasOwn(runtimeModules, specifier) ? specifier : moduleName(specifier),
              code: runtimeSpec.code,
              host: runtimeSpec.host ?? false,
              internal: runtimeSpec.internal ?? false,
              typescript: (runtimeSpec.typescript ?? isTypeScriptName(specifier)) || programTypescript,
            },
          },
        }
      }
      return { ok: true, target: { kind: "host", specifier } }
    }

    const namedSource = inputMap.get(specifier)
    if (namedSource !== undefined) {
      return checkInternal(namedSource.internal) ?? { ok: true, target: { kind: "source", entry: namedSource } }
    }

    return fail(`Cannot resolve module "${specifier}" from "${from.name}".`, node, from.name)
  }

  type ParsedModule = {
    readonly entry: SourceEntry
    readonly isEntry: boolean
    readonly source: Source
    readonly depTargets: Map<Statement | ModuleDeclaration, Target>
  }

  const visiting: Array<string> = []
  const visited = new Set<string>()
  const order: Array<ParsedModule> = []

  const visit = (entry: SourceEntry, isEntry: boolean): Diagnostic | undefined => {
    visiting.push(entry.name)
    const parsed = parseModuleSource(entry.name, entry.code, entry.host, isEntry, entry.typescript)
    if (!parsed.ok) return parsed.error
    const parsedMod: ParsedModule = { entry, isEntry, source: parsed.source, depTargets: new Map() }

    for (const stmt of parsed.source.program.body) {
      if (stmt.type === "ExportAllDeclaration") {
        return fail("'export *' is not supported.", stmt, entry.name, "UnsupportedSyntax").error
      }
      const specNode: Literal | undefined =
        stmt.type === "ImportDeclaration"
          ? stmt.source
          : stmt.type === "ExportNamedDeclaration" && stmt.source
            ? stmt.source
            : undefined
      if (specNode === undefined) continue

      const specifier = String(specNode.value)
      const resolved = resolveTarget(entry, specifier, specNode)
      if (!resolved.ok) return resolved.error
      parsedMod.depTargets.set(stmt, resolved.target)

      if (resolved.target.kind === "source") {
        const targetEntry = resolved.target.entry
        const cycleAt = visiting.indexOf(targetEntry.name)
        if (cycleAt !== -1) {
          const chain = [...visiting.slice(cycleAt), targetEntry.name].join(" -> ")
          return fail(`Circular dependency: ${chain}.`, specNode, entry.name).error
        }
        if (!visited.has(targetEntry.name)) {
          const err = visit(targetEntry, false)
          if (err !== undefined) return err
        }
      }
    }

    visiting.pop()
    visited.add(entry.name)
    order.push(parsedMod)
    return undefined
  }

  const visitErr = visit(entryFile, true)
  if (visitErr !== undefined) return { ok: false, error: visitErr }

  const indexByName = new Map<string, number>()
  order.forEach((mod, index) => indexByName.set(mod.entry.name, index))

  const linked: Array<LinkedModule> = []

  for (let index = 0; index < order.length; index++) {
    const mod = order[index]!
    const name = mod.entry.name
    const body = mod.source.program.body
    const importTargets = new Map<ImportDeclaration, ImportTarget>()
    const exports = new Map<string, ExportOrigin>()

    const addExport = (exportName: string, origin: ExportOrigin, node: AstNode): Diagnostic | undefined => {
      if (exports.has(exportName)) return fail(`Duplicate export "${exportName}".`, node, name).error
      exports.set(exportName, origin)
      return undefined
    }

    for (const stmt of body) {
      if (stmt.type === "ImportDeclaration") {
        const target = mod.depTargets.get(stmt)!
        if (target.kind === "source") {
          const targetIdx = indexByName.get(target.entry.name)!
          const targetMod = linked[targetIdx]!
          importTargets.set(stmt, { kind: "source", index: targetIdx })
          for (const spec of stmt.specifiers) {
            if (spec.type === "ImportNamespaceSpecifier") continue
            const imported = spec.type === "ImportDefaultSpecifier" ? "default" : identName(spec.imported)
            if (!targetMod.exports.has(imported)) {
              return fail(`Module "${targetMod.name}" has no export named "${imported}".`, spec, name)
            }
          }
        } else {
          importTargets.set(stmt, { kind: "host", specifier: target.specifier })
        }
        continue
      }

      if (stmt.type === "ExportDefaultDeclaration") {
        const decl = stmt.declaration
        const localName =
          (decl.type === "FunctionDeclaration" || decl.type === "ClassDeclaration") && decl.id ? decl.id.name : "%default"
        const err = addExport("default", { kind: "local", localName }, stmt)
        if (err !== undefined) return { ok: false, error: err }
        continue
      }

      if (stmt.type !== "ExportNamedDeclaration") continue

      if (stmt.source) {
        const target = mod.depTargets.get(stmt)!
        if (target.kind === "source") {
          const targetIdx = indexByName.get(target.entry.name)!
          const targetMod = linked[targetIdx]!
          for (const spec of stmt.specifiers) {
            const local = identName(spec.local)
            const exported = identName(spec.exported)
            if (!targetMod.exports.has(local)) {
              return fail(`Module "${targetMod.name}" has no export named "${local}".`, spec, name)
            }
            const err = addExport(exported, { kind: "reexport", targetIndex: targetIdx, targetName: local }, spec)
            if (err !== undefined) return { ok: false, error: err }
          }
        } else {
          for (const spec of stmt.specifiers) {
            const err = addExport(
              identName(spec.exported),
              { kind: "hostReexport", specifier: target.specifier, targetName: identName(spec.local), node: spec },
              spec,
            )
            if (err !== undefined) return { ok: false, error: err }
          }
        }
        continue
      }

      if (stmt.declaration) {
        const decl = stmt.declaration
        if (decl.type === "VariableDeclaration") {
          for (const d of decl.declarations) {
            for (const varName of patternNames(d.id)) {
              const err = addExport(varName, { kind: "local", localName: varName }, d)
              if (err !== undefined) return { ok: false, error: err }
            }
          }
        } else if ((decl.type === "FunctionDeclaration" || decl.type === "ClassDeclaration") && decl.id) {
          const err = addExport(decl.id.name, { kind: "local", localName: decl.id.name }, decl)
          if (err !== undefined) return { ok: false, error: err }
        }
        continue
      }

      for (const spec of stmt.specifiers) {
        const err = addExport(identName(spec.exported), { kind: "local", localName: identName(spec.local) }, spec)
        if (err !== undefined) return { ok: false, error: err }
      }
    }

    linked.push({
      index,
      name,
      host: mod.entry.host,
      isEntry: mod.isEntry,
      source: mod.source,
      importTargets,
      exports,
    })
  }

  return { ok: true, graph: { entry: input.entry, modules: linked } }
}

const patternNames = (pattern: Pattern): Array<string> => {
  switch (pattern.type) {
    case "Identifier":
      return [pattern.name]
    case "AssignmentPattern":
      return patternNames(pattern.left)
    case "RestElement":
      return patternNames(pattern.argument)
    case "ArrayPattern":
      return pattern.elements.flatMap((el) => (el ? patternNames(el) : []))
    case "ObjectPattern":
      return pattern.properties.flatMap((prop) =>
        prop.type === "RestElement" ? patternNames(prop.argument) : patternNames(prop.value),
      )
    default:
      return []
  }
}
