/**
 * Typed on-chain events, as the programs emit them.
 *
 * An Anchor `#[event]` is written with `sol_log_data`, which the runtime puts in
 * the transaction log as `Program data: <base64>`. The payload is the event's
 * 8-byte discriminator — the first 8 bytes of `sha256("event:<Name>")` — followed
 * by the borsh-serialized fields in declaration order. No account is created and
 * no instruction is added, so a log subscription (or `getTransaction`) is the
 * simplest way to follow the protocol without diffing account state; a closed
 * settlement vault, whose record is gone, still leaves its terminal event behind.
 *
 * ```ts
 * const events = await decodeEvents(signature.meta.logMessages)
 * for (const event of events) {
 *   if (event.name === 'SettlementInitiated') console.log(decodeSettlementInitiated(event))
 * }
 * ```
 *
 * Two things to keep in mind:
 *
 * * Discriminators are derived from the event **name only**, so they are not
 *   namespaced per program. `SwapExecuted` is emitted by `clmm`, `dlmm` and
 *   `maverick` with three different payloads, and `PausedSet` /
 *   `AuthorityUpdated` / `PoolInitialized` / `OrderCreated` / `OrderCancelled`
 *   / `LiquidityAdded` / `LiquidityRemoved` / `BinArrayInitialized` are shared
 *   too — tell the decoder which program the log belongs to (as
 *   {@link decodeSwapExecuted} does with its `venue` argument).
 * * Fields are append-only in practice, but a decoder here reads the fields it
 *   knows by name, so a program that *reorders* a struct would be misread rather
 *   than rejected. `docs/features.md` §5.5 and each program's README carry the
 *   authoritative layout.
 */
import { PublicKey } from '@solana/web3.js'
import { sha256 } from './borsh'
import { Reader } from './decoders'

/** The log prefix a program-data record carries. */
export const PROGRAM_DATA_PREFIX = 'Program data: '

/**
 * Every event name in the protocol — the catalog in `docs/features.md` §5.5.
 * A log line whose discriminator matches none of these is skipped by
 * {@link decodeEvents} (it may be a program-data payload that is not an event).
 */
export const EVENT_NAMES = [
  // rwa_mint
  'MintCreated',
  'TokensMinted',
  'TokensTransferred',
  'TransferFeeUpdated',
  'TransferHookProposed',
  'TransferHookUpdated',
  'TransferHookProposalCancelled',
  // transfer_hook
  'WhitelistInitialized',
  'RootUpdated',
  'RootPublished',
  'PausedSet',
  'AuthorityProposed',
  'AuthorityProposalCancelled',
  'AuthorityUpdated',
  'ExtraAccountMetaListInitialized',
  'WhitelistEntrySet',
  'WhitelistEntryClosed',
  'TransferApproved',
  // kyc_gate
  'KycGateInitialized',
  'KycIssued',
  'KycRevoked',
  // oracle
  'OracleInitialized',
  'ObservationRecorded',
  'BreakerTripped',
  'BreakerBypassed',
  'BreakerBypassRefused',
  'BreakerCoveragePartial',
  'BreakerModeSet',
  'PoolUnpaused',
  'OracleOwnerUpdated',
  // settlement
  'ConfigInitialized',
  'HooksAuthorityUpdated',
  'TransferAgentUpdated',
  'ExpiryWindowUpdated',
  'AgentPolicyUpdated',
  'KycPolicyUpdated',
  'SettlementInitiated',
  'TradeSettled',
  'SettlementCancelled',
  'SettlementExpired',
  'SettlementClosed',
  'MintAgentSet',
  'MintAgentCleared',
  // hooks
  'SwapRouted',
  'HookAuthorityFunded',
  // AMMs
  'PoolInitialized',
  'ProtocolFeeUpdated',
  'ProtocolFeesCollected',
  'PositionTransferred',
  'BinArrayInitialized',
  'LiquidityAdded',
  'LiquidityRemoved',
  'FeesCollected',
  'SwapExecuted',
  'BinMoved',
  // twamm
  'OrderCreated',
  'VirtualOrdersExecuted',
  'ProceedsWithdrawn',
  'OrderCancelled',
  // order_book
  'BookInitialized',
  'OrderFilled',
  'OrderExpiredClosed',
] as const

export type EventName = (typeof EVENT_NAMES)[number]

/** One event read out of a transaction log. */
export interface EventLog {
  name: EventName
  /** The borsh fields, after the 8-byte discriminator. */
  data: Uint8Array
}

const DISCRIMINATOR_CACHE = new Map<string, Uint8Array>()

/** `sha256("event:<name>")[..8]`, the prefix Anchor writes ahead of the fields. */
export async function eventDiscriminator(name: EventName): Promise<Uint8Array> {
  const cached = DISCRIMINATOR_CACHE.get(name)
  if (cached) return cached
  const first8 = (await sha256(`event:${name}`)).slice(0, 8)
  DISCRIMINATOR_CACHE.set(name, first8)
  return first8
}

function base64Bytes(value: string): Uint8Array {
  const binary = atob(value)
  const bytes = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i)
  return bytes
}

function startsWith(bytes: Uint8Array, prefix: Uint8Array): boolean {
  if (bytes.length < prefix.length) return false
  for (let i = 0; i < prefix.length; i++) if (bytes[i] !== prefix[i]) return false
  return true
}

/** Decodes one `Program data:` log line, or null when it is not a known event. */
export async function decodeEventLog(line: string): Promise<EventLog | null> {
  if (!line.startsWith(PROGRAM_DATA_PREFIX)) return null
  let bytes: Uint8Array
  try {
    bytes = base64Bytes(line.slice(PROGRAM_DATA_PREFIX.length))
  } catch {
    return null
  }
  if (bytes.length < 8) return null
  const prefix = bytes.subarray(0, 8)
  for (const name of EVENT_NAMES) {
    if (startsWith(prefix, await eventDiscriminator(name))) {
      return { name, data: bytes.subarray(8) }
    }
  }
  return null
}

/** Every event in a transaction's logs, in the order the transaction emitted them. */
export async function decodeEvents(logs: readonly string[]): Promise<EventLog[]> {
  const events: EventLog[] = []
  for (const line of logs) {
    const event = await decodeEventLog(line)
    if (event) events.push(event)
  }
  return events
}

// -----------------------------------------------------------------------
// Block 1: settlement, the clearinghouse
// -----------------------------------------------------------------------

function readerFor(event: EventLog, name: EventName): Reader {
  if (event.name !== name) {
    throw new Error(`expected a ${name} event, got ${event.name}`)
  }
  return new Reader(event.data, 0)
}

/** A trade was escrowed. `amount` is what the escrow received (net of any transfer fee). */
export interface SettlementInitiatedEvent {
  tradeId: bigint
  taker: PublicKey
  tokenMint: PublicKey
  amount: bigint
  settlementSlot: bigint
  expirySlot: bigint
  /** The AMM pool PDA, or `PublicKey.default` for a standalone trade. */
  pool: PublicKey
  /** The account that funded the escrow, and the only refund destination. */
  refundSource: PublicKey
}

export function decodeSettlementInitiated(event: EventLog): SettlementInitiatedEvent {
  const r = readerFor(event, 'SettlementInitiated')
  return {
    tradeId: r.u64(),
    taker: r.pubkey(),
    tokenMint: r.pubkey(),
    amount: r.u64(),
    settlementSlot: r.u64(),
    expirySlot: r.u64(),
    pool: r.pubkey(),
    refundSource: r.pubkey(),
  }
}

/** A trade was released against a Transfer Agent signature. */
export interface TradeSettledEvent {
  tradeId: bigint
  taker: PublicKey
  tokenMint: PublicKey
  amount: bigint
}

export function decodeTradeSettled(event: EventLog): TradeSettledEvent {
  const r = readerFor(event, 'TradeSettled')
  return { tradeId: r.u64(), taker: r.pubkey(), tokenMint: r.pubkey(), amount: r.u64() }
}

export interface SettlementCancelledEvent {
  tradeId: bigint
  tokenMint: PublicKey
  amount: bigint
  refundAccount: PublicKey
}

export function decodeSettlementCancelled(event: EventLog): SettlementCancelledEvent {
  const r = readerFor(event, 'SettlementCancelled')
  return {
    tradeId: r.u64(),
    tokenMint: r.pubkey(),
    amount: r.u64(),
    refundAccount: r.pubkey(),
  }
}

export function decodeSettlementExpired(event: EventLog): SettlementCancelledEvent {
  const r = readerFor(event, 'SettlementExpired')
  return {
    tradeId: r.u64(),
    tokenMint: r.pubkey(),
    amount: r.u64(),
    refundAccount: r.pubkey(),
  }
}

/** A terminal vault and its escrow were closed; `residual` was swept to the authority. */
export interface SettlementClosedEvent {
  tradeId: bigint
  residual: bigint
}

export function decodeSettlementClosed(event: EventLog): SettlementClosedEvent {
  const r = readerFor(event, 'SettlementClosed')
  return { tradeId: r.u64(), residual: r.u64() }
}

// -----------------------------------------------------------------------
// Block 2: the trade_id join — hooks routings
// -----------------------------------------------------------------------

/** The Hooks program escrowed a routed output into settlement. */
export interface SwapRoutedEvent {
  /** The id the spanning settlement vault is keyed by; 0 when settlement is off. */
  tradeId: bigint
  taker: PublicKey
  tokenMint: PublicKey
  amount: bigint
  settlementSlot: bigint
  settlementVault: PublicKey
  escrow: PublicKey
}

export function decodeSwapRouted(event: EventLog): SwapRoutedEvent {
  const r = readerFor(event, 'SwapRouted')
  return {
    tradeId: r.u64(),
    taker: r.pubkey(),
    tokenMint: r.pubkey(),
    amount: r.u64(),
    settlementSlot: r.u64(),
    settlementVault: r.pubkey(),
    escrow: r.pubkey(),
  }
}

// -----------------------------------------------------------------------
// Block 3: AMM swaps
// -----------------------------------------------------------------------

/** Which AMM emitted a `SwapExecuted` — the payload depends on it. */
export type SwapVenue = 'clmm' | 'dlmm' | 'maverick'

export interface SwapExecutedEvent {
  pool: PublicKey
  user: PublicKey
  isAToB: boolean
  /** Consumed input (a partial fill consumes less than the caller offered). */
  amountIn: bigint
  amountOut: bigint
  /** CLMM only: sqrt(price) as Q64.64 after the walk. */
  sqrtPriceX64After?: bigint
  /** CLMM only: the tick the price sits in after the walk. */
  tickAfter?: number
  /** DLMM/Maverick only: the bin the price sits in after the swap. */
  activeBinIdAfter?: number
  /** DLMM/Maverick only: the bin price as Q64.64 after the swap. */
  priceAfterX64?: bigint
  /** The settlement id when the output was routed, `0` otherwise. */
  tradeId: bigint
  settlementRouted: boolean
}

/**
 * Decodes a `SwapExecuted` for one venue. CLMM reports
 * `sqrt_price_x64_after | tick_after` where the bin AMMs report
 * `active_bin_id_after | price_after_x64`; the discriminator is the same for
 * all three, so the venue cannot be inferred from the log line alone.
 */
export function decodeSwapExecuted(event: EventLog, venue: SwapVenue): SwapExecutedEvent {
  const r = readerFor(event, 'SwapExecuted')
  const base = {
    pool: r.pubkey(),
    user: r.pubkey(),
    isAToB: r.bool(),
    amountIn: r.u64(),
    amountOut: r.u64(),
  }
  if (venue === 'clmm') {
    return {
      ...base,
      sqrtPriceX64After: r.u128(),
      tickAfter: r.i32(),
      tradeId: r.u64(),
      settlementRouted: r.bool(),
    }
  }
  return {
    ...base,
    activeBinIdAfter: r.i32(),
    priceAfterX64: r.u128(),
    tradeId: r.u64(),
    settlementRouted: r.bool(),
  }
}

// -----------------------------------------------------------------------
// Block 4: the order book tape
// -----------------------------------------------------------------------

export type OrderEventSide = 'ask' | 'bid'
const ORDER_EVENT_SIDES: OrderEventSide[] = ['ask', 'bid']

export interface OrderFilledEvent {
  book: PublicKey
  order: PublicKey
  maker: PublicKey
  taker: PublicKey
  orderId: bigint
  /** The amount filled in the order's escrow token (base for an ask, quote for a bid). */
  amount: bigint
  baseAmount: bigint
  quoteAmount: bigint
  remainingAmount: bigint
  /** The per-fill settlement id, or 0 when proceeds were paid directly. */
  tradeId: bigint
  settlementRouted: boolean
}

export function decodeOrderFilled(event: EventLog): OrderFilledEvent {
  const r = readerFor(event, 'OrderFilled')
  return {
    book: r.pubkey(),
    order: r.pubkey(),
    maker: r.pubkey(),
    taker: r.pubkey(),
    orderId: r.u64(),
    amount: r.u64(),
    baseAmount: r.u64(),
    quoteAmount: r.u64(),
    remainingAmount: r.u64(),
    tradeId: r.u64(),
    settlementRouted: r.bool(),
  }
}

export interface OrderCancelledEvent {
  book: PublicKey
  order: PublicKey
  maker: PublicKey
  orderId: bigint
  /** Unfilled escrow returned to the maker. */
  refund: bigint
}

/** `OrderCancelled` and `OrderExpiredClosed` share this layout. */
export function decodeOrderCancelled(event: EventLog): OrderCancelledEvent {
  const r = readerFor(event, 'OrderCancelled')
  return {
    book: r.pubkey(),
    order: r.pubkey(),
    maker: r.pubkey(),
    orderId: r.u64(),
    refund: r.u64(),
  }
}

export function decodeOrderExpiredClosed(event: EventLog): OrderCancelledEvent {
  const r = readerFor(event, 'OrderExpiredClosed')
  return {
    book: r.pubkey(),
    order: r.pubkey(),
    maker: r.pubkey(),
    orderId: r.u64(),
    refund: r.u64(),
  }
}

export interface OrderCreatedEvent {
  book: PublicKey
  order: PublicKey
  maker: PublicKey
  orderId: bigint
  side: OrderEventSide
  price: bigint
  amount: bigint
  expiryTimestamp: bigint
}

export function decodeOrderCreated(event: EventLog): OrderCreatedEvent {
  const r = readerFor(event, 'OrderCreated')
  return {
    book: r.pubkey(),
    order: r.pubkey(),
    maker: r.pubkey(),
    orderId: r.u64(),
    side: ORDER_EVENT_SIDES[r.u8()] ?? 'ask',
    price: r.u64(),
    amount: r.u64(),
    expiryTimestamp: r.i64(),
  }
}

// -----------------------------------------------------------------------
// Block 5: compliance
// -----------------------------------------------------------------------

export interface KycIssuedEvent {
  kycMint: PublicKey
  /** The wallet that now holds the attestation. */
  institution: PublicKey
  /** Its token account for the attestation mint. */
  tokenAccount: PublicKey
  amount: bigint
}

export function decodeKycIssued(event: EventLog): KycIssuedEvent {
  const r = readerFor(event, 'KycIssued')
  return {
    kycMint: r.pubkey(),
    institution: r.pubkey(),
    tokenAccount: r.pubkey(),
    amount: r.u64(),
  }
}

/** `KycRevoked` shares `KycIssued`'s layout; `amount` is what was burned. */
export function decodeKycRevoked(event: EventLog): KycIssuedEvent {
  const r = readerFor(event, 'KycRevoked')
  return {
    kycMint: r.pubkey(),
    institution: r.pubkey(),
    tokenAccount: r.pubkey(),
    amount: r.u64(),
  }
}
