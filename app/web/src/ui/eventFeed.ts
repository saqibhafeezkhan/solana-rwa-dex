/**
 * The console's event log: the typed events a transaction emitted, attributed
 * to the program that emitted them.
 *
 * The SDK's `decodeEvents` answers "which event is this" from the
 * `Program data:` log line alone, but the discriminator is derived from the
 * event *name*, so it cannot say which program emitted it (`SwapExecuted` is
 * shared by three AMMs with three payloads). This module walks the runtime's
 * `Program <id> invoke [n]` / `Program <id> success` stack and attributes each
 * event line to the innermost program on it — which also catches events emitted
 * from a CPI, like `hooks::SwapRouted` inside a swap. The event is then
 * summarised with the field layouts in `docs/features.md` §5.5, so the log reads
 * as an action trail instead of a list of names.
 */
import type { Connection } from '@solana/web3.js'
import { decodeEventFields, type EventField } from './eventFields'
import {
  CLMM_PROGRAM_ID,
  DLMM_PROGRAM_ID,
  HOOKS_PROGRAM_ID,
  KYC_PROGRAM_ID,
  MAVERICK_PROGRAM_ID,
  ORACLE_PROGRAM_ID,
  ORDER_BOOK_PROGRAM_ID,
  PROGRAM_DATA_PREFIX,
  RWA_MINT_PROGRAM_ID,
  Reader,
  SETTLEMENT_PROGRAM_ID,
  TRANSFER_HOOK_PROGRAM_ID,
  TWAMM_PROGRAM_ID,
  decodeEventLog,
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
  shortAddress,
  type EventLog,
  type EventName,
  type SwapVenue,
} from '@rwa-dex/sdk'

/** The protocol programs whose events the console can name, in nav order. */
export const EVENT_PROGRAMS = [
  'clmm',
  'dlmm',
  'maverick',
  'twamm',
  'order_book',
  'settlement',
  'hooks',
  'kyc_gate',
  'transfer_hook',
  'rwa_mint',
  'oracle',
] as const

export type EventProgram = (typeof EVENT_PROGRAMS)[number]

/** Display names for the program column and the filter. */
export const PROGRAM_LABELS: Record<EventProgram, string> = {
  clmm: 'CLMM',
  dlmm: 'DLMM',
  maverick: 'Maverick',
  twamm: 'TWAMM',
  order_book: 'Order book',
  settlement: 'Settlement',
  hooks: 'Hooks',
  kyc_gate: 'KYC gate',
  transfer_hook: 'Transfer hook',
  rwa_mint: 'RWA mint',
  oracle: 'Oracle',
}

const PROGRAMS: [string, EventProgram][] = [
  [CLMM_PROGRAM_ID.toBase58(), 'clmm'],
  [DLMM_PROGRAM_ID.toBase58(), 'dlmm'],
  [MAVERICK_PROGRAM_ID.toBase58(), 'maverick'],
  [TWAMM_PROGRAM_ID.toBase58(), 'twamm'],
  [ORDER_BOOK_PROGRAM_ID.toBase58(), 'order_book'],
  [SETTLEMENT_PROGRAM_ID.toBase58(), 'settlement'],
  [HOOKS_PROGRAM_ID.toBase58(), 'hooks'],
  [KYC_PROGRAM_ID.toBase58(), 'kyc_gate'],
  [TRANSFER_HOOK_PROGRAM_ID.toBase58(), 'transfer_hook'],
  [RWA_MINT_PROGRAM_ID.toBase58(), 'rwa_mint'],
  [ORACLE_PROGRAM_ID.toBase58(), 'oracle'],
]

const PROGRAM_BY_ID = new Map(PROGRAMS)

function programName(id: string): EventProgram | null {
  return PROGRAM_BY_ID.get(id) ?? null
}

/** One event line, already attributed and summarised, in log order. */
export interface ParsedEvent {
  /** Index of the `Program data:` line within the transaction's logs. */
  index: number
  program: EventProgram
  name: EventName
  /** Decoded payload summary; empty when this build has no layout for it. */
  summary: string
  /** Every field of the payload, for the expandable row. */
  fields: EventField[]
  /** The borsh bytes after the discriminator, hex-encoded. */
  raw: string
}

/** One row of the event log the console renders. */
export interface ProtocolEvent {
  /** `${signature}:${index}` — unique across a wallet's history. */
  key: string
  signature: string
  index: number
  slot: number
  blockTime: number | null
  program: EventProgram
  name: EventName
  summary: string
  fields: EventField[]
  raw: string
  /** The UI action that produced it, when this tab observed the send. */
  label?: string
}

const INVOKE = /^Program ([1-9A-HJ-NP-Za-km-z]{32,44}) invoke \[\d+\]$/
const EXIT = /^Program ([1-9A-HJ-NP-Za-km-z]{32,44}) (?:success|failed.*)$/

/**
 * Attributes every known event in a transaction's logs to its program and
 * summarises it. Nested CPIs are handled with the invoke stack: the program at
 * the top is the one executing when the `Program data:` line is written.
 */
export async function parseTransactionEvents(logs: readonly string[]): Promise<ParsedEvent[]> {
  const stack: string[] = []
  const events: ParsedEvent[] = []

  for (let index = 0; index < logs.length; index++) {
    const line = logs[index] ?? ''
    const invoke = INVOKE.exec(line)
    if (invoke) {
      stack.push(invoke[1]!)
      continue
    }
    if (line.startsWith(PROGRAM_DATA_PREFIX)) {
      const program = stack.length > 0 ? programName(stack[stack.length - 1]!) : null
      if (!program) continue
      const event = await decodeEventLog(line)
      if (!event) continue
      events.push({
        index,
        program,
        name: event.name,
        summary: summarize(program, event),
        fields: decodeEventFields(program, event),
        raw: hex(event.data, event.data.length),
      })
      continue
    }
    const exit = EXIT.exec(line)
    if (exit) {
      // Truncate to the returning program instead of assuming it is the top:
      // a log set that starts mid-transaction would otherwise leave a stale id
      // above the real emitter for every later event.
      const at = stack.lastIndexOf(exit[1]!)
      if (at >= 0) stack.length = at
    }
  }

  return events
}

/**
 * Reads a confirmed transaction and returns its protocol events. `label` is the
 * action that sent it, so a fresh row can say "CLMM swap" as well as
 * `SwapExecuted`.
 */
export async function collectTransactionEvents(
  connection: Connection,
  signature: string,
  label?: string,
): Promise<ProtocolEvent[]> {
  const tx = await loadTransaction(connection, signature)
  if (!tx?.meta?.logMessages) return []
  const parsed = await parseTransactionEvents(tx.meta.logMessages)
  return parsed.map((event) => ({
    key: `${signature}:${event.index}`,
    signature,
    index: event.index,
    slot: tx.slot,
    blockTime: tx.blockTime ?? null,
    program: event.program,
    name: event.name,
    summary: event.summary,
    fields: event.fields,
    raw: event.raw,
    label,
  }))
}

/**
 * `getTransaction` can trail the confirmation by a moment on a public RPC, so
 * a null result is retried briefly. A request error is the caller's to report.
 */
async function loadTransaction(connection: Connection, signature: string) {
  for (let attempt = 0; attempt < 3; attempt++) {
    const tx = await connection.getTransaction(signature, {
      maxSupportedTransactionVersion: 0,
      commitment: 'confirmed',
    })
    if (tx) return tx
    if (attempt < 2) await new Promise((resolve) => setTimeout(resolve, 500))
  }
  return null
}

// -----------------------------------------------------------------------
// PAYLOAD SUMMARIES
// -----------------------------------------------------------------------

const formatAmount = (value: bigint) => value.toLocaleString('en-US')

const swapVenue = (program: EventProgram): SwapVenue | null =>
  program === 'clmm' || program === 'dlmm' || program === 'maverick' ? program : null

/** The AMM programs whose `AuthorityUpdated`/`PausedSet` carry the pool first. */
const POOL_FIRST: EventProgram[] = ['clmm', 'dlmm', 'maverick', 'twamm', 'order_book']

/**
 * A compact, human-readable rendering of one payload. Unknown layouts (and a
 * payload from a program that has since appended fields in a way `Reader`
 * cannot walk) return an empty string; the row still shows the event name.
 */
function summarize(program: EventProgram, event: EventLog): string {
  try {
    const r = new Reader(event.data, 0)

    switch (event.name) {
      case 'SwapExecuted': {
        const venue = swapVenue(program)
        if (!venue) return ''
        const swap = decodeSwapExecuted(event, venue)
        return `${formatAmount(swap.amountIn)} → ${formatAmount(swap.amountOut)}${
          swap.settlementRouted ? ` · trade ${swap.tradeId}` : ''
        }`
      }

      case 'LiquidityAdded': {
        r.pubkey() // pool
        r.pubkey() // position
        r.pubkey() // owner
        if (program === 'clmm') {
          r.i32() // lower_tick
          r.i32() // upper_tick
        } else if (program !== 'twamm') {
          r.i32() // bin_id
          if (program === 'maverick') r.u8() // kind
        }
        const amountA = r.u64()
        const amountB = r.u64()
        const shares = r.u128()
        const suffix = program === 'clmm' ? `${formatAmount(shares)} liquidity` : `${formatAmount(shares)} shares`
        return `+${formatAmount(amountA)} A / +${formatAmount(amountB)} B · ${suffix}`
      }

      case 'LiquidityRemoved': {
        r.pubkey() // pool
        r.pubkey() // position
        r.pubkey() // owner
        if (program === 'clmm') {
          r.i32() // lower_tick
          r.i32() // upper_tick
        } else if (program !== 'twamm') {
          r.i32() // bin_id
          if (program === 'maverick') r.i32() // terminal_bin_id
        }
        const amountA = r.u64()
        const amountB = r.u64()
        const shares = r.u128()
        const suffix = program === 'clmm' ? `${formatAmount(shares)} liquidity` : `${formatAmount(shares)} shares`
        return `−${formatAmount(amountA)} A / −${formatAmount(amountB)} B · ${suffix}`
      }

      case 'FeesCollected': {
        r.pubkey() // pool
        r.pubkey() // position
        r.pubkey() // owner
        return `${formatAmount(r.u64())} A / ${formatAmount(r.u64())} B`
      }

      case 'PausedSet': {
        // The hook has its own layout: `paused` first, then the authority.
        if (program === 'transfer_hook') return r.bool() ? 'paused' : 'resumed'
        r.pubkey() // pool / book
        return r.bool() ? 'paused' : 'resumed'
      }

      case 'AuthorityUpdated': {
        if (POOL_FIRST.includes(program)) r.pubkey() // pool / book
        const previous = r.pubkey()
        const current = r.pubkey()
        return `${shortAddress(previous)} → ${shortAddress(current)}`
      }

      case 'RootUpdated': {
        const root = hex(r.data.subarray(r.offset, r.offset + 32), 10)
        r.offset += 32
        return `root ${root} · ${shortAddress(r.pubkey())}`
      }

      case 'WhitelistEntrySet': {
        const owner = r.pubkey()
        return `${shortAddress(owner)} · proof depth ${r.u32()}`
      }

      case 'TransferApproved': {
        const source = r.pubkey()
        const destination = r.pubkey()
        return `${formatAmount(r.u64())} · ${shortAddress(source)} → ${shortAddress(destination)}`
      }

      case 'TokensMinted': {
        r.pubkey() // mint
        r.pubkey() // authority
        const recipient = r.pubkey()
        return `${formatAmount(r.u64())} → ${shortAddress(recipient)}`
      }

      case 'TokensTransferred': {
        r.pubkey() // mint
        const source = r.pubkey()
        const destination = r.pubkey()
        r.pubkey() // authority
        return `${formatAmount(r.u64())} · ${shortAddress(source)} → ${shortAddress(destination)}`
      }

      case 'TransferFeeUpdated': {
        r.pubkey() // mint
        return `${r.u16()} bps · max ${formatAmount(r.u64())}`
      }

      case 'BreakerTripped': {
        r.pubkey() // pool
        const deviation = r.u128()
        const threshold = r.u16()
        return `deviation ${formatAmount(deviation)} bps > ${threshold} bps`
      }

      case 'BreakerBypassed': {
        r.pubkey() // pool
        const observations = r.u8()
        const strict = r.bool()
        return `trade allowed · ${observations} observations · strict ${strict ? 'on' : 'off'}`
      }

      case 'BreakerBypassRefused': {
        r.pubkey() // pool
        return `trade refused · ${r.u8()} observations`
      }

      case 'BreakerCoveragePartial': {
        r.pubkey() // pool
        const coverage = r.i64()
        const required = r.u32()
        return `coverage ${formatAmount(coverage)}s of ${required.toLocaleString('en-US')}s`
      }

      case 'BreakerModeSet': {
        r.pubkey() // pool
        const strict = r.bool()
        return `strict ${strict ? 'on' : 'off'} · owner ${shortAddress(r.pubkey())}`
      }

      case 'OracleOwnerUpdated':
      case 'PoolUnpaused': {
        r.pubkey() // pool
        if (event.name === 'PoolUnpaused') return `owner ${shortAddress(r.pubkey())}`
        const previous = r.pubkey()
        return `${shortAddress(previous)} → ${shortAddress(r.pubkey())}`
      }

      case 'BinMoved': {
        r.pubkey() // pool
        const from = r.i32()
        const to = r.i32()
        r.u8() // kind
        return `bin ${from} → ${to} · active ${r.i32()}`
      }

      case 'SwapRouted': {
        const routed = decodeSwapRouted(event)
        return `trade ${routed.tradeId} · ${formatAmount(routed.amount)} · slot ${routed.settlementSlot}`
      }

      case 'SettlementInitiated': {
        const settlement = decodeSettlementInitiated(event)
        return `trade ${settlement.tradeId} · ${formatAmount(settlement.amount)} · expires slot ${settlement.expirySlot}`
      }

      case 'TradeSettled': {
        const settled = decodeTradeSettled(event)
        return `trade ${settled.tradeId} · ${formatAmount(settled.amount)}`
      }

      case 'SettlementCancelled':
      case 'SettlementExpired': {
        const cancelled =
          event.name === 'SettlementCancelled' ? decodeSettlementCancelled(event) : decodeSettlementExpired(event)
        return `trade ${cancelled.tradeId} · refund ${formatAmount(cancelled.amount)}`
      }

      case 'SettlementClosed': {
        const closed = decodeSettlementClosed(event)
        return `trade ${closed.tradeId} · residual ${formatAmount(closed.residual)}`
      }

      case 'OrderCreated': {
        if (program === 'order_book') {
          const order = decodeOrderCreated(event)
          return `${order.side} ${formatAmount(order.amount)} @ ${formatAmount(order.price)} · id ${order.orderId}`
        }
        if (program === 'twamm') {
          r.pubkey() // pool
          r.pubkey() // order
          r.pubkey() // owner
          r.u64() // order_id
          const isAToB = r.bool()
          const sellRate = r.u64()
          const amountIn = r.u64()
          r.i64() // duration
          return `${isAToB ? 'A → B' : 'B → A'} · ${formatAmount(amountIn)} escrowed · ${formatAmount(sellRate)}/s`
        }
        return ''
      }

      case 'OrderFilled': {
        const filled = decodeOrderFilled(event)
        return `order ${filled.orderId} · ${formatAmount(filled.amount)} filled · ${formatAmount(
          filled.remainingAmount,
        )} left`
      }

      case 'OrderCancelled': {
        if (program === 'twamm') {
          r.pubkey() // pool
          r.pubkey() // order
          r.pubkey() // owner
          r.u64() // order_id
          r.u64() // lived
          const proceeds = r.u64()
          const refund = r.u64()
          return `proceeds ${formatAmount(proceeds)} · refund ${formatAmount(refund)}`
        }
        const cancelled = decodeOrderCancelled(event)
        return `order ${cancelled.orderId} · refund ${formatAmount(cancelled.refund)}`
      }

      case 'OrderExpiredClosed': {
        const closed = decodeOrderExpiredClosed(event)
        return `order ${closed.orderId} · refund ${formatAmount(closed.refund)}`
      }

      case 'KycIssued':
        return formatAmount(decodeKycIssued(event).amount)

      case 'KycRevoked':
        return formatAmount(decodeKycRevoked(event).amount)

      case 'VirtualOrdersExecuted': {
        r.pubkey() // pool
        const executedUntil = r.i64()
        r.u64() // reserve_a
        r.u64() // reserve_b
        r.u64() // sell_rate_a
        r.u64() // sell_rate_b
        return `settled until ${new Date(Number(executedUntil) * 1000).toLocaleString()}`
      }

      case 'ProceedsWithdrawn': {
        r.pubkey() // pool
        r.pubkey() // order
        r.pubkey() // owner
        const orderId = r.u64()
        const proceeds = r.u64()
        const refund = r.u64()
        return `order ${orderId} · proceeds ${formatAmount(proceeds)} · refund ${formatAmount(refund)}`
      }

      case 'HookAuthorityFunded': {
        r.pubkey() // payer
        return formatAmount(r.u64())
      }

      case 'BinArrayInitialized': {
        r.pubkey() // pool
        return `array ${r.i64()}`
      }

      case 'ObservationRecorded': {
        r.pubkey() // pool
        const price = r.u128()
        r.i64() // timestamp
        r.u8() // index
        const count = r.u8()
        return `sqrt price ${formatAmount(price)} · ${count} observations`
      }

      default:
        return ''
    }
  } catch {
    // A payload this build cannot walk is not worth failing a log line over;
    // the name and program still identify it.
    return ''
  }
}

/** Lowercase hex, truncated with an ellipsis for display. */
function hex(bytes: Uint8Array, max: number): string {
  let out = ''
  for (let i = 0; i < bytes.length && i < max; i++) out += bytes[i]!.toString(16).padStart(2, '0')
  return `0x${out}${bytes.length > max ? '…' : ''}`
}
