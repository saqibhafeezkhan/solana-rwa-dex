/**
 * Parity between the programs' `#[event]` structs and the console's schemas.
 *
 * `src/ui/eventFields.ts` is written by hand, while the layouts are owned by the
 * Rust crates. This test builds a synthetic borsh payload with one distinctive
 * value per field in declaration order and asks `decodeEventFields` to read it
 * back. A field that is renamed, reordered, added or retyped in Rust therefore
 * fails here instead of silently rendering a wrong "decoded payload" in the UI.
 *
 * The SDK's `EVENT_NAMES` catalog is checked against both sides as well.
 */
import { describe, expect, test } from 'bun:test'
import { BorshWriter, EVENT_NAMES, type EventName } from '@rwa-dex/sdk'
import { decodeEventFields } from '../src/ui/eventFields'
import { RUST_EVENTS, emittedEventNames, seedField } from './rustEvents'

describe('event schema parity', () => {
  test('the Rust source has event structs to check', () => {
    expect(RUST_EVENTS.length).toBeGreaterThan(40)
  })

  test('every Rust event decodes through the UI schema with the same fields', () => {
    const problems: string[] = []

    for (const event of RUST_EVENTS) {
      const writer = new BorshWriter()
      const expected = event.fields.map((field, index) => ({
        name: field.name,
        value: seedField(writer, field.type, index),
      }))
      const decoded = decodeEventFields(event.program, {
        name: event.name as EventName,
        data: writer.toUint8Array(),
      })
      const label = `${event.program}:${event.name}`

      if (decoded.length === 0) {
        problems.push(`${label} — no schema decoded the payload`)
        continue
      }
      if (decoded.length !== expected.length) {
        problems.push(`${label} — schema has ${decoded.length} fields, Rust has ${expected.length}`)
        continue
      }
      for (let index = 0; index < expected.length; index++) {
        if (decoded[index]!.name !== expected[index]!.name) {
          problems.push(
            `${label} field ${index} — schema "${decoded[index]!.name}", Rust "${expected[index]!.name}"`,
          )
        } else if (decoded[index]!.value !== expected[index]!.value) {
          problems.push(
            `${label}.${expected[index]!.name} — value "${decoded[index]!.value}", expected "${expected[index]!.value}"`,
          )
        }
      }
    }

    expect(problems).toEqual([])
  })

  test('the SDK catalog and the programs list the same event names', () => {
    const catalog = new Set<string>(EVENT_NAMES)
    const rust = new Set(RUST_EVENTS.map((event) => event.name))
    const emitted = emittedEventNames()

    // A struct without a catalog entry cannot be attributed from a log line;
    // a catalog entry without a struct is a decoder for something that cannot
    // exist. An emitted name outside the catalog is an event the console (and
    // every other SDK consumer) silently drops.
    expect([...rust].filter((name) => !catalog.has(name))).toEqual([])
    expect([...catalog].filter((name) => !rust.has(name))).toEqual([])
    expect([...emitted].filter((name) => !catalog.has(name))).toEqual([])
  })
})
