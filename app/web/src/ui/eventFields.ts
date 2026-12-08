/**
 * Field-level decoders for the events in `docs/features.md` §5.5.
 *
 * `eventFeed.ts` renders a one-line summary of each event; this module returns
 * the whole payload as named fields for the expandable row. The layouts are the
 * programs' `#[event]` structs in declaration order — an Anchor event is
 * `[8-byte discriminator][borsh fields]`, and the discriminator is stripped by
 * the caller, so decoding starts at offset 0.
 *
 * The event name alone is not enough to pick a layout (`SwapExecuted` exists in
 * three AMMs, `OrderCreated` in two programs, `PausedSet`/`AuthorityUpdated` in
 * many), so schemas are keyed by `program:event`. A payload whose bytes do not
 * match its schema is returned as no fields rather than a partial record; the
 * page still shows the event name and its raw bytes.
 */
import { Reader, type EventLog } from '@rwa-dex/sdk'

type FieldKind =
  | 'u8'
  | 'u16'
  | 'u32'
  | 'u64'
  | 'u128'
  | 'i32'
  | 'i64'
  | 'bool'
  | 'pubkey'
  | 'bytes32'
  | 'bytes64'
  | 'string'

interface FieldSpec {
  name: string
  kind: FieldKind
}

/** One decoded payload field, ready to render (values are display strings). */
export interface EventField {
  name: string
  value: string
}

const f = (name: string, kind: FieldKind = 'u64'): FieldSpec => ({ name, kind })
const pk = (name: string): FieldSpec => f(name, 'pubkey')

const poolAuthority = [pk('pool'), pk('previous'), pk('current')]
const bookAuthority = [pk('book'), pk('previous'), pk('current')]
const previousCurrent = [pk('previous'), pk('current')]
const poolPaused = [pk('pool'), f('paused', 'bool')]

const binLiquidityAdded = [pk('pool'), pk('position'), pk('owner'), f('bin_id', 'i32'), f('amount_a'), f('amount_b'), f('shares', 'u128')]
const binLiquidityRemoved = [...binLiquidityAdded]
const binSwap = [
  pk('pool'),
  pk('user'),
  f('is_a_to_b', 'bool'),
  f('amount_in'),
  f('amount_out'),
  f('active_bin_id_after', 'i32'),
  f('price_after_x64', 'u128'),
  f('trade_id'),
  f('settlement_routed', 'bool'),
]
const poolInitialized = [
  pk('pool'),
  pk('mint_a'),
  pk('mint_b'),
  f('active_bin_id', 'i32'),
  f('bin_step', 'u16'),
  f('base_fee_bps', 'u16'),
  pk('authority'),
  pk('kyc_config'),
  pk('oracle_state'),
  pk('hooks_authority'),
  f('settlement_slots'),
]

const SCHEMAS: Record<string, FieldSpec[]> = {
  // ---------------------------------------------------------------- clmm
  'clmm:PoolInitialized': [
    pk('pool'),
    pk('mint_a'),
    pk('mint_b'),
    f('sqrt_price_x64', 'u128'),
    f('tick_spacing', 'i32'),
    f('fee_pips', 'u32'),
    pk('kyc_config'),
    pk('oracle_state'),
    pk('hooks_authority'),
    f('settlement_slots'),
  ],
  'clmm:LiquidityAdded': [
    pk('pool'),
    pk('position'),
    pk('owner'),
    f('lower_tick', 'i32'),
    f('upper_tick', 'i32'),
    f('amount_a'),
    f('amount_b'),
    f('liquidity', 'u128'),
  ],
  'clmm:LiquidityRemoved': [
    pk('pool'),
    pk('position'),
    pk('owner'),
    f('lower_tick', 'i32'),
    f('upper_tick', 'i32'),
    f('amount_a'),
    f('amount_b'),
    f('liquidity', 'u128'),
  ],
  'clmm:FeesCollected': [pk('pool'), pk('position'), pk('owner'), f('amount_a'), f('amount_b')],
  'clmm:SwapExecuted': [
    pk('pool'),
    pk('user'),
    f('is_a_to_b', 'bool'),
    f('amount_in'),
    f('amount_out'),
    f('sqrt_price_x64_after', 'u128'),
    f('tick_after', 'i32'),
    f('trade_id'),
    f('settlement_routed', 'bool'),
  ],
  'clmm:PausedSet': poolPaused,
  'clmm:AuthorityUpdated': poolAuthority,

  // ---------------------------------------------------------------- dlmm
  'dlmm:PoolInitialized': poolInitialized,
  'dlmm:BinArrayInitialized': [pk('pool'), f('index', 'i64')],
  'dlmm:LiquidityAdded': binLiquidityAdded,
  'dlmm:LiquidityRemoved': binLiquidityRemoved,
  'dlmm:SwapExecuted': binSwap,
  'dlmm:PausedSet': poolPaused,
  'dlmm:AuthorityUpdated': poolAuthority,

  // ------------------------------------------------------------ maverick
  'maverick:PoolInitialized': poolInitialized,
  'maverick:BinArrayInitialized': [pk('pool'), f('index', 'i64')],
  'maverick:LiquidityAdded': [
    pk('pool'),
    pk('position'),
    pk('owner'),
    f('bin_id', 'i32'),
    f('kind', 'u8'),
    f('amount_a'),
    f('amount_b'),
    f('shares', 'u128'),
  ],
  'maverick:LiquidityRemoved': [
    pk('pool'),
    pk('position'),
    pk('owner'),
    f('bin_id', 'i32'),
    f('terminal_bin_id', 'i32'),
    f('amount_a'),
    f('amount_b'),
    f('shares', 'u128'),
  ],
  'maverick:BinMoved': [
    pk('pool'),
    f('from_bin_id', 'i32'),
    f('to_bin_id', 'i32'),
    f('kind', 'u8'),
    f('active_bin_id', 'i32'),
  ],
  'maverick:SwapExecuted': binSwap,
  'maverick:PausedSet': poolPaused,
  'maverick:AuthorityUpdated': poolAuthority,

  // --------------------------------------------------------------- twamm
  'twamm:PoolInitialized': [
    pk('pool'),
    pk('mint_a'),
    pk('mint_b'),
    f('reserve_a'),
    f('reserve_b'),
    f('lp_supply', 'u128'),
    pk('authority'),
    pk('kyc_config'),
    pk('oracle_state'),
    pk('hooks_authority'),
    f('settlement_slots'),
  ],
  'twamm:LiquidityAdded': [pk('pool'), pk('position'), pk('owner'), f('amount_a'), f('amount_b'), f('shares', 'u128')],
  'twamm:LiquidityRemoved': [pk('pool'), pk('position'), pk('owner'), f('amount_a'), f('amount_b'), f('shares', 'u128')],
  'twamm:OrderCreated': [
    pk('pool'),
    pk('order'),
    pk('owner'),
    f('order_id'),
    f('is_a_to_b', 'bool'),
    f('sell_rate'),
    f('amount_in'),
    f('duration', 'i64'),
    f('expiry_timestamp', 'i64'),
  ],
  'twamm:VirtualOrdersExecuted': [
    pk('pool'),
    f('executed_until', 'i64'),
    f('reserve_a'),
    f('reserve_b'),
    f('sell_rate_a'),
    f('sell_rate_b'),
  ],
  'twamm:ProceedsWithdrawn': [
    pk('pool'),
    pk('order'),
    pk('owner'),
    f('order_id'),
    f('proceeds'),
    f('refund'),
    f('settlement_routed', 'bool'),
  ],
  'twamm:OrderCancelled': [
    pk('pool'),
    pk('order'),
    pk('owner'),
    f('order_id'),
    f('lived'),
    f('proceeds'),
    f('refund'),
    f('settlement_routed', 'bool'),
  ],
  'twamm:PausedSet': poolPaused,
  'twamm:AuthorityUpdated': poolAuthority,
  // ------------------------------------------------- P11 / P9 (all AMMs)
  'clmm:ProtocolFeeUpdated': [pk('pool'), f('protocol_fee_pips', 'u32'), pk('recipient')],
  'dlmm:ProtocolFeeUpdated': [pk('pool'), f('protocol_fee_bps', 'u16'), pk('recipient')],
  'maverick:ProtocolFeeUpdated': [pk('pool'), f('protocol_fee_bps', 'u16'), pk('recipient')],
  'twamm:ProtocolFeeUpdated': [pk('pool'), f('protocol_fee_bps', 'u16'), pk('recipient')],
  'clmm:ProtocolFeesCollected': [pk('pool'), pk('recipient'), f('amount_a'), f('amount_b')],
  'dlmm:ProtocolFeesCollected': [pk('pool'), pk('recipient'), f('amount_a'), f('amount_b')],
  'maverick:ProtocolFeesCollected': [pk('pool'), pk('recipient'), f('amount_a'), f('amount_b')],
  'twamm:ProtocolFeesCollected': [pk('pool'), pk('recipient'), f('amount_a'), f('amount_b')],
  'clmm:PositionTransferred': [
    pk('pool'),
    pk('from'),
    pk('to'),
    f('lower_tick', 'i32'),
    f('upper_tick', 'i32'),
    f('liquidity', 'u128'),
  ],
  'dlmm:PositionTransferred': [pk('pool'), pk('from'), pk('to'), f('bin_id', 'i32'), f('liquidity_shares', 'u128')],
  'maverick:PositionTransferred': [pk('pool'), pk('from'), pk('to'), f('bin_id', 'i32'), f('liquidity_shares', 'u128')],
  'twamm:PositionTransferred': [pk('pool'), pk('from'), pk('to'), f('shares', 'u128')],

  // ---------------------------------------------------------- order_book
  'order_book:BookInitialized': [
    pk('book'),
    pk('mint_base'),
    pk('mint_quote'),
    pk('authority'),
    pk('kyc_config'),
    pk('hooks_authority'),
    f('settlement_slots'),
  ],
  'order_book:OrderCreated': [
    pk('book'),
    pk('order'),
    pk('maker'),
    f('order_id'),
    f('side', 'u8'),
    f('price'),
    f('amount'),
    f('expiry_timestamp', 'i64'),
  ],
  'order_book:OrderFilled': [
    pk('book'),
    pk('order'),
    pk('maker'),
    pk('taker'),
    f('order_id'),
    f('amount'),
    f('base_amount'),
    f('quote_amount'),
    f('remaining_amount'),
    f('trade_id'),
    f('settlement_routed', 'bool'),
  ],
  'order_book:OrderCancelled': [pk('book'), pk('order'), pk('maker'), f('order_id'), f('refund')],
  'order_book:OrderExpiredClosed': [pk('book'), pk('order'), pk('maker'), f('order_id'), f('refund')],
  'order_book:PausedSet': [pk('book'), f('paused', 'bool')],
  'order_book:AuthorityUpdated': bookAuthority,

  // ---------------------------------------------------------- settlement
  'settlement:ConfigInitialized': [pk('authority'), f('pools_require_gate', 'bool')],
  'settlement:HooksAuthorityUpdated': [pk('hooks_authority')],
  'settlement:TransferAgentUpdated': [f('transfer_agent', 'bytes64')],
  'settlement:ExpiryWindowUpdated': [f('window_slots')],
  'settlement:AgentPolicyUpdated': [f('per_mint_required', 'bool')],
  'settlement:KycPolicyUpdated': [f('kyc_required', 'bool')],
  'settlement:AuthorityProposed': [pk('current'), pk('pending'), f('effective_slot')],
  'settlement:AuthorityProposalCancelled': [pk('pending')],
  'settlement:AuthorityUpdated': previousCurrent,
  'settlement:SettlementInitiated': [
    f('trade_id'),
    pk('taker'),
    pk('token_mint'),
    f('amount'),
    f('settlement_slot'),
    f('expiry_slot'),
    pk('pool'),
    pk('refund_source'),
  ],
  'settlement:TradeSettled': [f('trade_id'), pk('taker'), pk('token_mint'), f('amount')],
  'settlement:SettlementCancelled': [f('trade_id'), pk('token_mint'), f('amount'), pk('refund_account')],
  'settlement:SettlementExpired': [f('trade_id'), pk('token_mint'), f('amount'), pk('refund_account')],
  'settlement:SettlementClosed': [f('trade_id'), f('residual')],
  'settlement:MintAgentSet': [pk('token_mint'), f('transfer_agent', 'bytes64')],
  'settlement:MintAgentCleared': [pk('token_mint')],

  // ------------------------------------------------ AMM authority rotation
  // Pool-scoped, unlike the compliance programs: the pool is part of the event
  // and part of the pending-proposal PDA, so two pools can rotate independently.
  'clmm:AuthorityProposed': [pk('pool'), pk('current'), pk('pending'), f('effective_slot')],
  'clmm:AuthorityProposalCancelled': [pk('pool'), pk('pending')],
  'dlmm:AuthorityProposed': [pk('pool'), pk('current'), pk('pending'), f('effective_slot')],
  'dlmm:AuthorityProposalCancelled': [pk('pool'), pk('pending')],
  'maverick:AuthorityProposed': [pk('pool'), pk('current'), pk('pending'), f('effective_slot')],
  'maverick:AuthorityProposalCancelled': [pk('pool'), pk('pending')],
  'twamm:AuthorityProposed': [pk('pool'), pk('current'), pk('pending'), f('effective_slot')],
  'twamm:AuthorityProposalCancelled': [pk('pool'), pk('pending')],
  'order_book:AuthorityProposed': [pk('book'), pk('current'), pk('pending'), f('effective_slot')],
  'order_book:AuthorityProposalCancelled': [pk('book'), pk('pending')],

  // --------------------------------------------------------------- hooks
  'hooks:SwapRouted': [
    f('trade_id'),
    pk('taker'),
    pk('token_mint'),
    f('amount'),
    f('settlement_slot'),
    pk('settlement_vault'),
    pk('escrow'),
  ],
  'hooks:HookAuthorityFunded': [pk('payer'), f('amount')],

  // ------------------------------------------------------------ kyc_gate
  'kyc_gate:KycGateInitialized': [pk('kyc_mint'), pk('authority')],
  'kyc_gate:KycIssued': [pk('kyc_mint'), pk('institution'), pk('token_account'), f('amount')],
  'kyc_gate:KycRevoked': [pk('kyc_mint'), pk('institution'), pk('token_account'), f('amount')],
  'kyc_gate:AuthorityProposed': [pk('current'), pk('pending'), f('effective_slot')],
  'kyc_gate:AuthorityProposalCancelled': [pk('pending')],
  'kyc_gate:AuthorityUpdated': previousCurrent,

  // ------------------------------------------------------- transfer_hook
  'transfer_hook:WhitelistInitialized': [pk('authority')],
  'transfer_hook:RootUpdated': [f('root', 'bytes32'), pk('authority')],
  'transfer_hook:PausedSet': [f('paused', 'bool'), pk('authority')],
  'transfer_hook:AuthorityProposed': [pk('current'), pk('pending'), f('effective_slot')],
  'transfer_hook:AuthorityProposalCancelled': [pk('pending')],
  'transfer_hook:AuthorityUpdated': previousCurrent,
  'transfer_hook:RootPublished': [f('root', 'bytes32'), f('paused', 'bool'), pk('authority')],
  'transfer_hook:ExtraAccountMetaListInitialized': [pk('mint')],
  'transfer_hook:WhitelistEntrySet': [pk('owner'), f('proof_len', 'u32')],
  'transfer_hook:WhitelistEntryClosed': [pk('owner')],
  'transfer_hook:TransferApproved': [pk('source_owner'), pk('destination_owner'), f('amount')],

  // ------------------------------------------------------------ rwa_mint
  'rwa_mint:MintCreated': [
    pk('mint'),
    pk('authority'),
    pk('rwa_authority'),
    f('decimals', 'u8'),
    pk('transfer_hook_program'),
    pk('delegate'),
    pk('fee_authority'),
    f('name', 'string'),
    f('symbol', 'string'),
  ],
  'rwa_mint:TokensMinted': [pk('mint'), pk('authority'), pk('recipient'), f('amount')],
  'rwa_mint:TokensTransferred': [pk('mint'), pk('source'), pk('destination'), pk('authority'), f('amount')],
  'rwa_mint:TransferFeeUpdated': [pk('mint'), f('fee_basis_points', 'u16'), f('maximum_fee')],
  'rwa_mint:TransferHookProposed': [pk('mint'), pk('new_program'), f('effective_slot')],
  'rwa_mint:TransferHookUpdated': [pk('mint'), pk('new_program')],
  'rwa_mint:TransferHookProposalCancelled': [pk('mint')],

  // -------------------------------------------------------------- oracle
  'oracle:OracleInitialized': [pk('pool'), pk('owner'), f('max_deviation_bps', 'u16'), f('timestamp', 'i64')],
  'oracle:ObservationRecorded': [
    pk('pool'),
    f('sqrt_price_x64', 'u128'),
    f('timestamp', 'i64'),
    f('index', 'u8'),
    f('count', 'u8'),
  ],
  'oracle:BreakerTripped': [
    pk('pool'),
    f('deviation_bps', 'u128'),
    f('max_deviation_bps', 'u16'),
    f('sqrt_price_x64', 'u128'),
  ],
  'oracle:BreakerBypassed': [pk('pool'), f('observation_count', 'u8'), f('strict', 'bool')],
  'oracle:BreakerBypassRefused': [pk('pool'), f('observation_count', 'u8')],
  'oracle:BreakerCoveragePartial': [
    pk('pool'),
    f('coverage_seconds', 'i64'),
    f('required_seconds', 'u32'),
  ],
  'oracle:BreakerModeSet': [pk('pool'), f('strict', 'bool'), pk('owner')],
  'oracle:PoolUnpaused': [pk('pool'), pk('owner')],
  'oracle:OracleOwnerUpdated': poolAuthority,
}

/**
 * Decodes one event's payload into named fields, or `[]` when this build has no
 * schema for it. A schema that does not fit the bytes (a program appended or
 * reordered a field) also yields `[]` — a wrong record is worse than none.
 */
export function decodeEventFields(program: string, event: EventLog): EventField[] {
  const schema = SCHEMAS[`${program}:${event.name}`]
  if (!schema) return []
  try {
    const reader = new Reader(event.data, 0)
    return schema.map((spec) => ({ name: spec.name, value: readField(reader, spec.kind) }))
  } catch {
    return []
  }
}

function readField(reader: Reader, kind: FieldKind): string {
  switch (kind) {
    case 'u8':
      return reader.u8().toString()
    case 'u16':
      return reader.u16().toLocaleString('en-US')
    case 'u32':
      return reader.u32().toLocaleString('en-US')
    case 'u64':
      return reader.u64().toLocaleString('en-US')
    case 'u128':
      return reader.u128().toLocaleString('en-US')
    case 'i32':
      return reader.i32().toLocaleString('en-US')
    case 'i64':
      return reader.i64().toLocaleString('en-US')
    case 'bool':
      return reader.bool().toString()
    case 'pubkey':
      return reader.pubkey().toBase58()
    case 'bytes32':
      return toHex(take(reader, 32))
    case 'bytes64':
      return toHex(take(reader, 64))
    case 'string':
      return reader.string()
  }
}

function take(reader: Reader, width: number): Uint8Array {
  const bytes = reader.data.subarray(reader.offset, reader.offset + width)
  if (bytes.length !== width) throw new Error(`payload too short: need ${width} bytes`)
  reader.offset += width
  return bytes
}

function toHex(bytes: Uint8Array): string {
  let out = ''
  for (const byte of bytes) out += byte.toString(16).padStart(2, '0')
  return `0x${out}`
}

/** `amount_in` → `Amount in` for a field label. */
export function eventFieldLabel(name: string): string {
  const text = name.replace(/_/g, ' ')
  return text.charAt(0).toUpperCase() + text.slice(1)
}
