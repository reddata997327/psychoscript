// @typescript true
// Erasable TypeScript: annotations, interfaces, types, generics, as/satisfies/!, import/export type, declare,
// class modifiers, overloads, and async host calls (also exercised under round-trip snapshotting).
import type { Missing } from "does-not-exist"
import { type OnlyType } from "also-does-not-exist"
export type { Missing }
export interface ExportedShape { id: number }
export type ExportedAlias = string
export declare const ignoredAmbient: number

declare const tools: { echo: (x: unknown) => Promise<unknown> }
declare enum AmbientEnum { A, B }
declare namespace AmbientNs { const x: number }

interface Boxed<T> {
  readonly value: T
}

type Pair<A, B = A> = readonly [A, B]

namespace TypeOnly {
  export type Tag = "ok"
  export interface Wrapped<T> { inner: T }
}

function add(a: number, b: number): number
function add(a: string, b: string): string
function add(a: any, b: any): any {
  return a + b
}

abstract class Base<T> {
  public readonly kind: TypeOnly.Tag = "ok"
  declare ghost: number
  [key: string]: unknown
  protected v: T
  protected constructor(v: T) {
    this.v = v
  }
  public abstract get(): T
}

class Box<T> extends Base<T> implements Boxed<T> {
  public readonly value: T
  constructor(v: T)
  constructor(v: T) {
    super(v)
    this.value = v
  }
  public override get(): T {
    return this.v
  }
}

const id = <T,>(x: T): T => x
const asyncId = async <T>(x: T): Promise<T> => (await tools.echo(x)) as T

let total: number = 0
for (let i: number = 1; i <= 3; i++) {
  total += await asyncId<number>(i)
}

const b = new Box<number>(total)
const pair = [b.get(), add(10, 20)] as const satisfies Pair<number>
const maybe: { n?: number } = { n: pair[0]! + pair[1]! }
return {
  kind: b.kind,
  hasGhost: "ghost" in b,
  sum: maybe.n!,
  generic: id<string>("ts"),
}
