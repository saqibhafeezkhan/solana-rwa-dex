import { describe, expect, test } from 'bun:test'
import { PublicKey } from '@solana/web3.js'
import {
  BorshWriter,
  CLMM_PROGRAM_ID,
  HOOKS_PROGRAM_ID,
  ORACLE_PROGRAM_ID,
  PROGRAM_DATA_PREFIX,
  eventDiscriminator,
  type EventName,
} from '@rwa-dex/sdk'
import { parseTransactionEvents } from '../src/ui/eventFeed'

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

async function logLine(name: EventName, data: Uint8Array): Promise<string> {
  const discriminator = await eventDiscriminator(name)
  return `${PROGRAM_DATA_PREFIX}${Buffer.from(bytes(discriminator, data)).toString('base64')}`
}

const invoke = (id: PublicKey, depth: number) => `Program ${id.toBase58()} invoke [${depth}]`
const success = (id: PublicKey) => `Program ${id.toBase58()} success`

describe('parseTransactionEvents', () => {
  test('attributes the AMM event to the AMM and the hook event to its CPI', async () => {
    const swap = payload((w) => {
      w.raw(key(1).toBytes()) // pool
      w.raw(key(2).toBytes()) // user
      w.bool(true) // a -> b
      w.u64(1_000n) // amount_in
      w.u64(990n) // amount_out
      w.u128(1n << 64n) // sqrt_price_x64_after
      w.i32(-12) // tick_after
      w.u64(0n) // trade_id
      w.bool(false) // settlement_routed
    })
    const routed = payload((w) => {
      w.u64(5n) // trade_id
      w.raw(key(2).toBytes()) // taker
      w.raw(key(3).toBytes()) // token_mint
      w.u64(990n) // amount
      w.u64(500n) // settlement_slot
      w.raw(key(4).toBytes()) // settlement_vault
      w.raw(key(5).toBytes()) // escrow
    })

    const events = await parseTransactionEvents([
      invoke(CLMM_PROGRAM_ID, 1),
      'Program log: Instruction: Swap',
      await logLine('SwapExecuted', swap),
      invoke(HOOKS_PROGRAM_ID, 2),
      await logLine('SwapRouted', routed),
      success(HOOKS_PROGRAM_ID),
      success(CLMM_PROGRAM_ID),
    ])

    expect(events.map((event) => [event.program, event.name])).toEqual([
      ['clmm', 'SwapExecuted'],
      ['hooks', 'SwapRouted'],
    ])
    expect(events[0]!.summary).toBe('1,000 → 990')
    expect(events[0]!.fields.find((field) => field.name === 'amount_in')?.value).toBe('1,000')
    expect(events[0]!.raw.startsWith('0x')).toBe(true)
    expect(events[1]!.summary).toContain('trade 5')
  })

  test('skips program data from a program that is not a protocol program', async () => {
    const events = await parseTransactionEvents([
      invoke(new PublicKey(new Uint8Array(32).fill(9)), 1),
      await logLine('SettlementClosed', payload((w) => w.u64(1n))),
      success(new PublicKey(new Uint8Array(32).fill(9))),
    ])
    expect(events).toEqual([])
  })

  test('summarises the oracle breaker events', async () => {
    const events = await parseTransactionEvents([
      invoke(ORACLE_PROGRAM_ID, 1),
      await logLine(
        'BreakerBypassed',
        payload((w) => {
          w.raw(key(1).toBytes()) // pool
          w.u8(3) // observation_count
          w.bool(false) // strict
        }),
      ),
      await logLine(
        'BreakerBypassRefused',
        payload((w) => {
          w.raw(key(1).toBytes()) // pool
          w.u8(2) // observation_count
        }),
      ),
      await logLine(
        'BreakerCoveragePartial',
        payload((w) => {
          w.raw(key(1).toBytes()) // pool
          w.i64(120n) // coverage_seconds
          w.u32(1_800) // required_seconds
        }),
      ),
      await logLine(
        'BreakerModeSet',
        payload((w) => {
          w.raw(key(1).toBytes()) // pool
          w.bool(true) // strict
          w.raw(key(2).toBytes()) // owner
        }),
      ),
      success(ORACLE_PROGRAM_ID),
    ])

    expect(events.map((event) => event.name)).toEqual([
      'BreakerBypassed',
      'BreakerBypassRefused',
      'BreakerCoveragePartial',
      'BreakerModeSet',
    ])
    expect(events.map((event) => event.summary)).toEqual([
      'trade allowed · 3 observations · strict off',
      'trade refused · 2 observations',
      'coverage 120s of 1,800s',
      `strict on · owner ${key(2).toBase58().slice(0, 4)}…${key(2).toBase58().slice(-4)}`,
    ])
  })

  test('a truncated payload keeps its name but yields no details', async () => {
    const events = await parseTransactionEvents([
      invoke(CLMM_PROGRAM_ID, 1),
      await logLine('LiquidityAdded', payload((w) => w.u64(1n))),
      success(CLMM_PROGRAM_ID),
    ])
    expect(events).toHaveLength(1)
    expect(events[0]!.name).toBe('LiquidityAdded')
    expect(events[0]!.summary).toBe('')
  })

  test('the return of a nested program does not let later events inherit it', async () => {
    const events = await parseTransactionEvents([
      invoke(CLMM_PROGRAM_ID, 1),
      invoke(HOOKS_PROGRAM_ID, 2),
      success(HOOKS_PROGRAM_ID),
      await logLine('SettlementClosed', payload((w) => w.u64(1n))),
    ])
    // Top of the stack is the CLMM again, and SettlementClosed is not its event
    // name layout problem: it belongs to the CLMM program here.
    expect(events.map((event) => event.program)).toEqual(['clmm'])
  })
})
