/**
 * Parity between the SDK's hand-written typed decoders and the Rust event
 * structs they read.
 *
 * `sdk/src/core/events.ts` turns the borsh payload after the discriminator into
 * typed objects (`decodeSettlementInitiated`, `decodeSwapExecuted`, …). A Rust
 * field that is appended, reordered or retyped would make those decoders return
 * a wrong record without throwing, because `Reader` reads the fields it knows by
 * position. This test seeds each covered event from its Rust layout and asserts
 * the decoder returns exactly the camelCased fields with the seeded values.
 *
 * Only events with a typed decoder are covered: the rest are returned as raw
 * `EventLog`s by `decodeEvents`.
 */
import { describe, expect, test } from 'bun:test'
import {
  BorshWriter,
  decodeKycIssued,
  decodeKycRevoked,
  decodeOrderCancelled,
  decodeOrderCreated,
  decodeOrderExpiredClosed,
  decodeOrderFilled,
  decodeSettlementCancelled,
  decodeSettlementClosed,
  decodeSettlementExpired,
  decodeSettlementInitiated,
  decodeSwapExecuted,
  decodeSwapRouted,
  decodeTradeSettled,
  type EventLog,
  type EventName,
} from '@rwa-dex/sdk'
import { RUST_EVENTS, camelCase, seedField, sdkValue, type RustEvent } from './rustEvents'

interface DecoderCase {
  program: string
  event: EventName
  decode: (event: EventLog) => object
}

const CASES: DecoderCase[] = [
  { program: 'settlement', event: 'SettlementInitiated', decode: decodeSettlementInitiated },
  { program: 'settlement', event: 'TradeSettled', decode: decodeTradeSettled },
  { program: 'settlement', event: 'SettlementCancelled', decode: decodeSettlementCancelled },
  { program: 'settlement', event: 'SettlementExpired', decode: decodeSettlementExpired },
  { program: 'settlement', event: 'SettlementClosed', decode: decodeSettlementClosed },
  { program: 'hooks', event: 'SwapRouted', decode: decodeSwapRouted },
  { program: 'clmm', event: 'SwapExecuted', decode: (event) => decodeSwapExecuted(event, 'clmm') },
  { program: 'dlmm', event: 'SwapExecuted', decode: (event) => decodeSwapExecuted(event, 'dlmm') },
  {
    program: 'maverick',
    event: 'SwapExecuted',
    decode: (event) => decodeSwapExecuted(event, 'maverick'),
  },
  { program: 'order_book', event: 'OrderCreated', decode: decodeOrderCreated },
  { program: 'order_book', event: 'OrderFilled', decode: decodeOrderFilled },
  { program: 'order_book', event: 'OrderCancelled', decode: decodeOrderCancelled },
  {
    program: 'order_book',
    event: 'OrderExpiredClosed',
    decode: decodeOrderExpiredClosed,
  },
  { program: 'kyc_gate', event: 'KycIssued', decode: decodeKycIssued },
  { program: 'kyc_gate', event: 'KycRevoked', decode: decodeKycRevoked },
]

function rustEvent(program: string, name: string): RustEvent {
  const event = RUST_EVENTS.find((candidate) => candidate.program === program && candidate.name === name)
  if (!event) throw new Error(`no Rust event struct for ${program}:${name}`)
  return event
}

describe('SDK decoder parity', () => {
  test('the covered decoders are exercised', () => {
    expect(CASES.length).toBeGreaterThanOrEqual(15)
  })

  for (const { program, event, decode } of CASES) {
    test(`${program} ${event} decodes its Rust layout`, () => {
      const layout = rustEvent(program, event)
      const writer = new BorshWriter()
      const expected: Record<string, string> = {}

      layout.fields.forEach((field, index) => {
        const display = seedField(writer, field.type, index)
        expected[camelCase(field.name)] =
          // `Side` is the one field the SDK renders as a name rather than its
          // borsh ordinal (`Ask` = 0, `Bid` = 1), as `OrderCreated.side` does.
          field.type === 'Side' ? (index % 2 === 0 ? 'ask' : 'bid') : display
      })

      const decoded = decode({ name: event, data: writer.toUint8Array() }) as Record<string, unknown>
      const actual = Object.fromEntries(
        Object.entries(decoded).map(([name, value]) => [name, sdkValue(value)]),
      )

      expect(actual).toEqual(expected)
    })
  }
})
