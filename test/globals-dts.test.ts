import { describe, expect, test } from "bun:test"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import { fileURLToPath } from "node:url"
import {
  IGNORED_RUNTIME_PROPS,
  generateGlobalsDts,
  introspectTsRuntime,
  parseDts,
} from "../script/globals-dts.js"

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..")
const TS_DTS_PATH = path.join(ROOT, "psychoscript.d.ts")
const RUST_TYPED_DTS_PATH = path.join(ROOT, "rust/crates/psychoscript/src/typed-arrays.d.ts")

function inspectDts(dts: string) {
  const globals = new Set<string>()
  const varTypes = new Map<string, string>()
  const directMembers = new Map<string, Set<string>>()
  const bases = new Map<string, Array<string>>()

  for (const d of parseDts(dts)) {
    if (d.kind === "var" || d.kind === "function") {
      globals.add(d.name)
      const m = d.kind === "var" ? d.raw.match(/declare\s+var\s+\w+\s*:\s*([A-Za-z0-9_$]+)\s*;/) : null
      if (m) varTypes.set(d.name, m[1]!)
    } else if (d.kind === "interface" && d.members) {
      const set = directMembers.get(d.name) ?? new Set<string>()
      for (const m of d.members) set.add(m.key)
      directMembers.set(d.name, set)
      const ext = d.header.match(/\bextends\s+([^{]+)/)
      if (ext) {
        const parents = ext[1]!.split(",").map((p) => p.trim().replace(/<.*$/, "").trim()).filter(Boolean)
        bases.set(d.name, [...(bases.get(d.name) ?? []), ...parents])
      }
    }
  }

  const allMembers = (name: string, seen = new Set<string>()): Set<string> => {
    if (seen.has(name)) return new Set()
    seen.add(name)
    const out = new Set<string>(directMembers.get(name) ?? [])
    for (const parent of bases.get(name) ?? []) for (const k of allMembers(parent, seen)) out.add(k)
    if (name !== "Object" && directMembers.has("Object")) {
      for (const k of directMembers.get("Object")!) out.add(k)
    }
    return out
  }

  return { globals, varTypes, directMembers, allMembers }
}

async function typecheckWithLibs(dtsFiles: ReadonlyArray<string>, source: string) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "ps-globals-dts-"))
  try {
    const entry = path.join(dir, "check.ts")
    const tsconfig = path.join(dir, "tsconfig.json")
    fs.writeFileSync(entry, source)
    fs.writeFileSync(
      tsconfig,
      JSON.stringify({
        compilerOptions: { noLib: true, strict: true, noEmit: true, target: "es2023", module: "esnext", types: [] },
        files: [...dtsFiles, entry],
      }),
    )
    const proc = Bun.spawn(["bun", "tsc", "-p", tsconfig], { cwd: ROOT, stdout: "pipe", stderr: "pipe" })
    const [stdout, stderr, exitCode] = await Promise.all([
      new Response(proc.stdout).text(),
      new Response(proc.stderr).text(),
      proc.exited,
    ])
    return { exitCode, output: (stdout + stderr).trim() }
  } finally {
    fs.rmSync(dir, { recursive: true, force: true })
  }
}

describe("psychoscript.d.ts", () => {
  test("committed .d.ts files match `bun run script/globals-dts.ts`", async () => {
    const fresh = await generateGlobalsDts()
    expect(fs.readFileSync(TS_DTS_PATH, "utf8")).toBe(fresh.ts)
    expect(fs.readFileSync(RUST_TYPED_DTS_PATH, "utf8")).toBe(fresh.rustTypedArrays)
  })

  test("no bidirectional drift between the TS runtime and psychoscript.d.ts", async () => {
    const surface = await introspectTsRuntime()
    const parsed = inspectDts(fs.readFileSync(TS_DTS_PATH, "utf8"))

    const runtimeGlobals = new Set(Object.keys(surface).filter((n) => n !== "undefined"))
    expect([...runtimeGlobals].filter((n) => !parsed.globals.has(n))).toEqual([])
    expect([...parsed.globals].filter((n) => !runtimeGlobals.has(n))).toEqual([])

    const dtsOnlyProto = new Set(["[index]", "constructor", "length", "prototype", "stack", "cause", "errors"])

    for (const [name, info] of Object.entries(surface)) {
      if (name === "undefined" || (info.typeof !== "function" && info.typeof !== "object")) continue
      const ctorType = parsed.varTypes.get(name)
      if (!ctorType) continue

      const dtsStatic = parsed.directMembers.get(ctorType) ?? new Set<string>()
      const rtStatic = new Set(info.props.filter((p) => p !== "length" && p !== "name" && p !== "prototype"))
      if (name === "Buffer") {
        rtStatic.add("BYTES_PER_ELEMENT")
        rtStatic.add("fromBase64")
        rtStatic.add("fromHex")
      }
      expect({
        global: name,
        missingStatic: [...rtStatic].filter((k) => !dtsStatic.has(k)),
        extraStatic: [...dtsStatic].filter((k) => !rtStatic.has(k) && k !== "()" && k !== "new" && k !== "prototype"),
      }).toEqual({ global: name, missingStatic: [], extraStatic: [] })

      if (info.typeof === "function") {
        expect({ global: name, callable: dtsStatic.has("()"), constructible: dtsStatic.has("new") }).toEqual({
          global: name,
          callable: info.callable,
          constructible: info.constructible,
        })
      }

      if (info.proto) {
        const protoType = name === "Iterator" ? "IteratorObject" : name
        const dtsProtoDirect = parsed.directMembers.get(protoType) ?? new Set<string>()
        const dtsProtoAll = parsed.allMembers(protoType)
        const ignored = IGNORED_RUNTIME_PROPS[`${name}.prototype`]
        const rtProto = new Set(info.proto.filter((p) => p !== "constructor" && !ignored?.has(p)))
        expect({
          global: name,
          missingProto: [...rtProto].filter((k) => !dtsProtoAll.has(k)),
          extraProto: [...dtsProtoDirect].filter((k) => !rtProto.has(k) && !dtsOnlyProto.has(k)),
        }).toEqual({ global: name, missingProto: [], extraProto: [] })
      }
    }
  })

  test("`tsc --noLib --strict` accepts supported built-ins and rejects unsupported APIs", async () => {
    const program = `
      const nums: number[] = [10, 9, 1].toSorted().toReversed().toSpliced(0, 1, 2).with(0, 5);
      const grouped: Partial<Record<string, number[]>> = Object.groupBy(nums, (n) => (n > 5 ? "hi" : "lo"));
      const cmp: number = "a".localeCompare("b", "en", { numeric: true, sensitivity: "base" });
      const sum: number = Math.sumPrecise([1, 2, 3]) + Math.f16round(1.5);
      const big: bigint = BigInt.asUintN(8, BigInt("42") + 1n);
      const re = new RegExp(RegExp.escape("a+b"), "dg").exec("a+b")?.indices;
      const dLoc: string = new Date().toLocaleString("en-US", { timeZone: "UTC", dateStyle: "short" });
      const m = new Map<string, number>();
      const v = m.getOrInsert("a", 1) + m.getOrInsertComputed("b", () => 2);
      const u: Set<number> = new Set([1, 2]).union(new Set([2, 3])).difference(new Set([3]));
      const iterArr: number[] = Iterator.from([1, 2, 3]).map((x) => x * 2).take(2).toArray();
      async function* agen(): AsyncGenerator<number> { yield await Promise.resolve(1); }
      async function work(): Promise<number[]> {
        const { promise, resolve } = Promise.withResolvers<number>();
        resolve(7);
        return [...(await Array.fromAsync(agen())), await Promise.try((x: number) => x + 1, await promise)];
      }
      const isErr: boolean = Error.isError(new AggregateError([new Error("e", { cause: 1 })], "m"));
      const ab = new ArrayBuffer(8);
      const b64: string = Uint8Array.fromHex("deadbeef").toBase64({ alphabet: "base64url", omitPadding: true });
      const buf = Buffer.from("hello", "utf8");
      const url: URL | null = URL.parse("https://example.com");
      const headers = new Headers({ "x-test": "1" }).getSetCookie();
      const dec: string = new TextDecoder("utf-8", { fatal: true }).decode(new TextEncoder().encode("hi"));
      const rnd: Uint8Array = crypto.getRandomValues(new Uint8Array(4));
      const parsed = JSON.parse("1.0", (_k, val, ctx) => ctx.source ?? val);
      const custom = { [Symbol.toStringTag]: "X", [Symbol.toPrimitive]() { return 1; }, *[Symbol.iterator]() { yield 1; } };
      console.log(grouped, cmp, sum, big.toLocaleString("en-US"), re, dLoc, v, u, iterArr, work, isErr, ab.byteLength, b64, buf.toString("hex"), url, headers, dec, rnd, structuredClone({ a: 1 }), atob(btoa("x")), parsed, custom, require);

      // Unsupported globals, constructors, and methods must error under --noLib
      // @ts-expect-error Intl is omitted (locale option types do not expose Intl)
      void Intl;
      // @ts-expect-error Proxy is omitted
      void Proxy;
      // @ts-expect-error Float32Array is Rust-only
      new Float32Array(4);
      // @ts-expect-error Symbol() is not callable
      Symbol("x");
      // @ts-expect-error new Function is not constructible
      new Function("return 1");
      // @ts-expect-error new Number is not constructible
      new Number(1);
      // @ts-expect-error Iterator is abstract
      new Iterator();
      // @ts-expect-error Object.setPrototypeOf is omitted
      Object.setPrototypeOf({}, null);
      // @ts-expect-error resizable ArrayBuffer is unsupported
      new ArrayBuffer(8, { maxByteLength: 16 });
      // @ts-expect-error ArrayBuffer.prototype.transfer is omitted
      ab.transfer();
      // @ts-expect-error crypto.subtle is omitted
      void crypto.subtle;
      // @ts-expect-error structuredClone transfer option is omitted
      structuredClone({}, { transfer: [] });
      // @ts-expect-error WeakMap keys cannot be symbols
      new WeakMap().set(Symbol.iterator, 1);
    `
    expect(await typecheckWithLibs([TS_DTS_PATH], program)).toEqual({ exitCode: 0, output: "" })
  })

  test("Rust typed-arrays delta adds the 5 Rust-only typed arrays with their exact methods", async () => {
    const program = `
      const u16 = new Uint16Array(4);
      const u32 = Uint32Array.from([1, 2]);
      const i32 = Int32Array.of(-1, 2);
      const f32 = new Float32Array(new ArrayBuffer(16));
      const f64 = new Float64Array([1.5, 2.5]);
      void [u16.at(0), u32.slice(0, 1), i32.subarray(0), f32.indexOf(0), f64.includes(1.5), f64.join(",")];
      for (const n of f32) { void n; }
      // @ts-expect-error Rust Float32Array does not implement map
      f32.map((x) => x * 2);
      // @ts-expect-error Int8Array is not implemented
      new Int8Array(4);
    `
    expect(await typecheckWithLibs([TS_DTS_PATH, RUST_TYPED_DTS_PATH], program)).toEqual({ exitCode: 0, output: "" })
  })
})
