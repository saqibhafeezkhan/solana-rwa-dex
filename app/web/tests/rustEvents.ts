/**
 * The programs' `#[event]` structs, read from the Rust sources, for the parity
 * tests. Kept in one place so the UI-schema test and the SDK-decoder test seed
 * the same payloads: both fail for the same drift.
 */
import { readFileSync, readdirSync } from 'node:fs'
import { join } from 'node:path'
import { PublicKey } from '@solana/web3.js'
import { BorshWriter } from '@rwa-dex/sdk'

export interface RustField {
  name: string
  type: string
}

export interface RustEvent {
  program: string
  name: string
  fields: RustField[]
}

export const PROGRAMS_DIR = join(import.meta.dir, '..', '..', '..', 'programs')

export const PROGRAM_NAMES = readdirSync(PROGRAMS_DIR).filter((name) => {
  try {
    readFileSync(join(PROGRAMS_DIR, name, 'src', 'lib.rs'))
    return true
  } catch {
    return false
  }
})

function parseProgramEvents(program: string): RustEvent[] {
  const source = readFileSync(join(PROGRAMS_DIR, program, 'src', 'lib.rs'), 'utf8')
  const events: RustEvent[] = []
  for (const match of source.matchAll(/#\[event\]\s*pub struct (\w+)\s*\{([\s\S]*?)\n\}/g)) {
    const fields: RustField[] = []
    for (const line of (match[2] ?? '').split('\n')) {
      const field = line.match(/^\s*pub (\w+): (.+),$/)
      if (field) fields.push({ name: field[1]!, type: field[2]!.trim() })
    }
    events.push({ program, name: match[1]!, fields })
  }
  return events
}

export const RUST_EVENTS: RustEvent[] = PROGRAM_NAMES.flatMap(parseProgramEvents)

/** Every `emit!(EventName)` across the programs, for catalog cross-checks. */
export function emittedEventNames(): Set<string> {
  return new Set(
    PROGRAM_NAMES.flatMap((program) => {
      const source = readFileSync(join(PROGRAMS_DIR, program, 'src', 'lib.rs'), 'utf8')
      return [...source.matchAll(/emit!\(\s*(\w+)/g)].map((match) => match[1]!)
    }),
  )
}

/**
 * Writes one field with a deterministic value that depends on its position, so
 * a reordered field cannot compare equal by accident. Returns the value as the
 * console renders it (`toLocaleString` for integers, base58 for pubkeys, hex
 * for fixed byte arrays).
 */
export function seedField(writer: BorshWriter, type: string, index: number): string {
  switch (type) {
    case 'Pubkey': {
      const key = new PublicKey(new Uint8Array(32).fill(index + 1))
      writer.raw(key.toBytes())
      return key.toBase58()
    }
    case 'u8': {
      const value = index + 1
      writer.u8(value)
      return String(value)
    }
    case 'u16':
    case 'u32': {
      const value = 100 + index
      if (type === 'u16') writer.u16(value)
      else writer.u32(value)
      return value.toLocaleString('en-US')
    }
    case 'u64': {
      const value = 100_000n + BigInt(index)
      writer.u64(value)
      return value.toLocaleString('en-US')
    }
    case 'u128': {
      const value = 10_000_000n + BigInt(index)
      writer.u128(value)
      return value.toLocaleString('en-US')
    }
    case 'i32': {
      const value = -(index + 1)
      writer.i32(value)
      return value.toLocaleString('en-US')
    }
    case 'i64': {
      const value = -(1_000n + BigInt(index))
      writer.i64(value)
      return value.toLocaleString('en-US')
    }
    case 'bool': {
      const value = index % 2 === 0
      writer.bool(value)
      return String(value)
    }
    case 'String': {
      const value = `field-${index}`
      writer.string(value)
      return value
    }
    case '[u8; 32]':
    case '[u8; 64]': {
      const width = type === '[u8; 32]' ? 32 : 64
      const bytes = new Uint8Array(width).fill(index + 1)
      writer.raw(bytes)
      return `0x${[...bytes].map((byte) => byte.toString(16).padStart(2, '0')).join('')}`
    }
    // Enums are a single u8 variant index (Side: Ask=0/Bid=1, BinKind: 4 variants).
    case 'Side':
    case 'BinKind': {
      const value = type === 'Side' ? index % 2 : index % 4
      writer.u8(value)
      return String(value)
    }
    default:
      throw new Error(`unknown event field type: ${type}`)
  }
}

/** `trade_id` -> `tradeId`, the key the SDK's typed decoders return. */
export function camelCase(name: string): string {
  return name.replace(/_([a-z0-9])/g, (_match, letter: string) => letter.toUpperCase())
}

/** Bigints and numbers as the SDK would render them for comparison. */
export function sdkValue(value: unknown): string {
  if (value instanceof PublicKey) return value.toBase58()
  if (typeof value === 'bigint') return value.toLocaleString('en-US')
  if (typeof value === 'number') return value.toLocaleString('en-US')
  return String(value)
}
