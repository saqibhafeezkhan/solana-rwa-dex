import { describe, expect, test } from 'bun:test'
import { createHash } from 'node:crypto'
import { PublicKey } from '@solana/web3.js'
import {
  BorshWriter,
  decodeEventLog,
  decodeEvents,
  decodeOrderCancelled,
  decodeOrderFilled,
  decodeSettlementCancelled,
  decodeSettlementInitiated,
  decodeSwapExecuted,
  decodeTradeSettled,
  eventDiscriminator,
  type EventName,
  PROGRAM_DATA_PREFIX,
} from '@rwa-dex/sdk'

/** A deterministic 32-byte key. */
const key = (seed: number) => new PublicKey(new Uint8Array(32).fill(seed))

const payload = (write: (w: BorshWriter) => void) => {
  const w = new BorshWriter()
  write(w)
  return w.toUint8Array()
}

const bytes = (...parts: Uint8Array[]) => {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0))
  let at = 0
  for (const part of parts) {
    out.set(part, at)
    at += part.length
  }
  return out
}

/** The log line a program would emit for `name` with `data` as its fields. */
async function logLine(name: EventName, data: Uint8Array): Promise<string> {
  const discriminator = await eventDiscriminator(name)
  return `${PROGRAM_DATA_PREFIX}${Buffer.from(bytes(discriminator, data)).toString('base64')}`
}

/**
 * The event discriminator is not an implementation detail a caller should have
 * to trust us on: it is `sha256("event:<Name>")[..8]`, the same rule Anchor's
 * `#[event]` macro uses, and it is what makes the decoder work against logs
 * emitted by the deployed programs.
 */
describe('eventDiscriminator', () => {
  test('is the first 8 bytes of sha256("event:<Name>")', async () => {
    const expected = createHash('sha256').update('event:SettlementInitiated').digest().subarray(0, 8)
    expect(Array.from(await eventDiscriminator('SettlementInitiated'))).toEqual(Array.from(expected))
  })

  test('is derived from the name alone, so venues share a SwapExecuted', async () => {
    expect(Array.from(await eventDiscriminator('SwapExecuted'))).toEqual(
      Array.from(createHash('sha256').update('event:SwapExecuted').digest().subarray(0, 8)),
    )
  })
})

describe('decodeEventLog', () => {
  test('ignores lines that are not program data', async () => {
    expect(await decodeEventLog('Program log: Instruction: Swap')).toBeNull()
    expect(await decodeEventLog('Program returned success')).toBeNull()
  })

  test('ignores program data that is not one of our events', async () => {
    const other = Buffer.from(bytes(new Uint8Array(8), new Uint8Array(48))).toString('base64')
    expect(await decodeEventLog(`${PROGRAM_DATA_PREFIX}${other}`)).toBeNull()
  })

  test('ignores a payload shorter than a discriminator', async () => {
    const short = Buffer.from([1, 2, 3]).toString('base64')
    expect(await decodeEventLog(`${PROGRAM_DATA_PREFIX}${short}`)).toBeNull()
  })

  test('returns the fields after the discriminator', async () => {
    const fields = payload((w) => w.u64(42n))
    const event = await decodeEventLog(await logLine('SettlementClosed', fields))
    expect(event?.name).toBe('SettlementClosed')
    expect(Array.from(event?.data ?? [])).toEqual(Array.from(fields))
  })
})

describe('decodeEvents', () => {
  test('keeps log order and skips what it cannot attribute', async () => {
    const initiated = payload((w) => {
      w.raw(key(1).toBytes())
      w.u64(1n)
    })
    const logs = [
      'Program log: Instruction: InitiateSettlement',
      await logLine('SettlementCancelled', payload((w) => w.u64(9n))),
      'Program data: not-base64!!',
      await logLine('TradeSettled', initiated),
    ]
    const events = await decodeEvents(logs)
    expect(events.map((event) => event.name)).toEqual(['SettlementCancelled', 'TradeSettled'])
    expect(events[0].data.length).toBe(8)
  })
})

describe('settlement events', () => {
  test('SettlementInitiated carries the whole trade', async () => {
    const fields = payload((w) => {
      w.u64(7n) // trade_id
      w.raw(key(1).toBytes()) // taker
      w.raw(key(2).toBytes()) // token_mint
      w.u64(1_000n) // amount (what the escrow received)
      w.u64(500n) // settlement_slot
      w.u64(1_500n) // expiry_slot
      w.raw(PublicKey.default.toBytes()) // pool: standalone trade
      w.raw(key(3).toBytes()) // refund_source
    })
    const event = await decodeEventLog(await logLine('SettlementInitiated', fields))
    expect(event?.name).toBe('SettlementInitiated')
    const decoded = decodeSettlementInitiated(event!)
    expect(decoded).toEqual({
      tradeId: 7n,
      taker: key(1),
      tokenMint: key(2),
      amount: 1_000n,
      settlementSlot: 500n,
      expirySlot: 1_500n,
      pool: PublicKey.default,
      refundSource: key(3),
    })
    expect(fields.length).toBe(32 * 4 + 8 * 4)
  })

  test('TradeSettled and SettlementCancelled', async () => {
    const settled = await decodeEventLog(
      await logLine(
        'TradeSettled',
        payload((w) => {
          w.u64(7n)
          w.raw(key(1).toBytes())
          w.raw(key(2).toBytes())
          w.u64(1_000n)
        }),
      ),
    )
    expect(decodeTradeSettled(settled!)).toEqual({
      tradeId: 7n,
      taker: key(1),
      tokenMint: key(2),
      amount: 1_000n,
    })

    const cancelled = await decodeEventLog(
      await logLine(
        'SettlementCancelled',
        payload((w) => {
          w.u64(7n)
          w.raw(key(2).toBytes())
          w.u64(1_000n)
          w.raw(key(4).toBytes())
        }),
      ),
    )
    expect(decodeSettlementCancelled(cancelled!)).toEqual({
      tradeId: 7n,
      tokenMint: key(2),
      amount: 1_000n,
      refundAccount: key(4),
    })
  })

  test('a decoder refuses the wrong event', () => {
    const wrong = { name: 'TradeSettled' as const, data: new Uint8Array(8) }
    expect(() => decodeSettlementInitiated(wrong)).toThrow('expected a SettlementInitiated event')
  })
})

describe('decodeSwapExecuted', () => {
  const base = (w: BorshWriter) => {
    w.raw(key(9).toBytes()) // pool
    w.raw(key(8).toBytes()) // user
    w.bool(true) // a -> b
    w.u64(500n) // amount_in
    w.u64(250n) // amount_out
  }

  test('CLMM reports the price and tick after the walk', async () => {
    const data = payload((w) => {
      base(w)
      w.u128(1n << 64n) // sqrt_price_x64_after
      w.i32(-12) // tick_after
      w.u64(0n) // trade_id
      w.bool(false)
    })
    const event = await decodeEventLog(await logLine('SwapExecuted', data))
    expect(decodeSwapExecuted(event!, 'clmm')).toEqual({
      pool: key(9),
      user: key(8),
      isAToB: true,
      amountIn: 500n,
      amountOut: 250n,
      sqrtPriceX64After: 1n << 64n,
      tickAfter: -12,
      tradeId: 0n,
      settlementRouted: false,
    })
  })

  test('the bin AMMs report the active bin and its price', async () => {
    const data = payload((w) => {
      base(w)
      w.i32(-42) // active_bin_id_after
      w.u128(1n << 63n) // price_after_x64
      w.u64(11n) // trade_id
      w.bool(true)
    })
    const event = await decodeEventLog(await logLine('SwapExecuted', data))
    for (const venue of ['dlmm', 'maverick'] as const) {
      expect(decodeSwapExecuted(event!, venue)).toEqual({
        pool: key(9),
        user: key(8),
        isAToB: true,
        amountIn: 500n,
        amountOut: 250n,
        activeBinIdAfter: -42,
        priceAfterX64: 1n << 63n,
        tradeId: 11n,
        settlementRouted: true,
      })
    }
  })
})

describe('order book events', () => {
  test('OrderFilled is a complete fill record', async () => {
    const event = await decodeEventLog(
      await logLine(
        'OrderFilled',
        payload((w) => {
          w.raw(key(1).toBytes()) // book
          w.raw(key(2).toBytes()) // order
          w.raw(key(3).toBytes()) // maker
          w.raw(key(4).toBytes()) // taker
          w.u64(7n) // order_id
          w.u64(400n) // amount
          w.u64(400n) // base_amount
          w.u64(800n) // quote_amount
          w.u64(600n) // remaining_amount
          w.u64(12n) // trade_id
          w.bool(true) // settlement_routed
        }),
      ),
    )
    expect(decodeOrderFilled(event!)).toEqual({
      book: key(1),
      order: key(2),
      maker: key(3),
      taker: key(4),
      orderId: 7n,
      amount: 400n,
      baseAmount: 400n,
      quoteAmount: 800n,
      remainingAmount: 600n,
      tradeId: 12n,
      settlementRouted: true,
    })
  })

  test('OrderCancelled reports the refund', async () => {
    const event = await decodeEventLog(
      await logLine(
        'OrderCancelled',
        payload((w) => {
          w.raw(key(1).toBytes())
          w.raw(key(2).toBytes())
          w.raw(key(3).toBytes())
          w.u64(7n)
          w.u64(600n)
        }),
      ),
    )
    expect(decodeOrderCancelled(event!)).toEqual({
      book: key(1),
      order: key(2),
      maker: key(3),
      orderId: 7n,
      refund: 600n,
    })
  })
})
