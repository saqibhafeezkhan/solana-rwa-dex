import { describe, expect, test } from 'bun:test'
import { PublicKey } from '@solana/web3.js'
import { BorshWriter } from '@rwa-dex/sdk'
import { decodeEventFields, eventFieldLabel } from '../src/ui/eventFields'

const key = (seed: number) => new PublicKey(new Uint8Array(32).fill(seed))

const payload = (write: (w: BorshWriter) => void) => {
  const w = new BorshWriter()
  write(w)
  return w.toUint8Array()
}

describe('decodeEventFields', () => {
  test('decodes a CLMM LiquidityAdded fully and in field order', () => {
    const data = payload((w) => {
      w.raw(key(1).toBytes()) // pool
      w.raw(key(2).toBytes()) // position
      w.raw(key(3).toBytes()) // owner
      w.i32(-100) // lower_tick
      w.i32(200) // upper_tick
      w.u64(1_000n) // amount_a
      w.u64(2_000n) // amount_b
      w.u128(123_456_789n) // liquidity
    })

    const fields = decodeEventFields('clmm', { name: 'LiquidityAdded', data })
    expect(fields.map((field) => field.name)).toEqual([
      'pool',
      'position',
      'owner',
      'lower_tick',
      'upper_tick',
      'amount_a',
      'amount_b',
      'liquidity',
    ])
    expect(fields[0]!.value).toBe(key(1).toBase58())
    expect(fields[3]!.value).toBe('-100')
    expect(fields[5]!.value).toBe('1,000')
    expect(fields[7]!.value).toBe('123,456,789')
  })

  test('shared event names are decoded with the emitting program layout', () => {
    const bin = payload((w) => {
      w.raw(key(1).toBytes()) // pool
      w.raw(key(2).toBytes()) // position
      w.raw(key(3).toBytes()) // owner
      w.i32(-42) // bin_id
      w.u8(1) // kind (Right)
      w.u64(10n) // amount_a
      w.u64(20n) // amount_b
      w.u128(7n) // shares
    })

    // Same name, different layout: Maverick has `kind`, CLMM has ticks.
    const maverick = decodeEventFields('maverick', { name: 'LiquidityAdded', data: bin })
    expect(maverick.map((field) => field.name)).toContain('kind')
    expect(maverick.map((field) => field.name)).not.toContain('lower_tick')

    const clmm = decodeEventFields('clmm', { name: 'LiquidityAdded', data: bin })
    expect(clmm).toEqual([]) // does not fit the CLMM schema
  })

  test('decodes the settlement config (pubkey + bool)', () => {
    const fields = decodeEventFields('settlement', {
      name: 'ConfigInitialized',
      data: payload((w) => {
        w.raw(key(4).toBytes())
        w.bool(true)
      }),
    })
    expect(fields).toEqual([
      { name: 'authority', value: key(4).toBase58() },
      { name: 'pools_require_gate', value: 'true' },
    ])
  })

  test('decodes borsh strings in an RWA mint event', () => {
    const fields = decodeEventFields('rwa_mint', {
      name: 'MintCreated',
      data: payload((w) => {
        w.raw(key(1).toBytes()) // mint
        w.raw(key(2).toBytes()) // authority
        w.raw(key(6).toBytes()) // rwa_authority
        w.u8(6) // decimals
        w.raw(key(3).toBytes()) // transfer_hook_program
        w.raw(key(4).toBytes()) // delegate
        w.raw(key(5).toBytes()) // fee_authority
        w.string('US T-Bill') // name
        w.string('TBILL') // symbol
      }),
    })
    expect(fields.find((field) => field.name === 'name')?.value).toBe('US T-Bill')
    expect(fields.find((field) => field.name === 'symbol')?.value).toBe('TBILL')
  })

  test('returns no fields for an unknown program or a payload that does not fit', () => {
    expect(decodeEventFields('hooks', { name: 'SwapExecuted', data: new Uint8Array(64) })).toEqual([])
    expect(
      decodeEventFields('clmm', {
        name: 'LiquidityAdded',
        data: payload((w) => w.u64(1n)),
      }),
    ).toEqual([])
  })
})

describe('eventFieldLabel', () => {
  test('turns a snake_case field name into a label', () => {
    expect(eventFieldLabel('amount_in')).toBe('Amount in')
    expect(eventFieldLabel('trade_id')).toBe('Trade id')
  })
})
