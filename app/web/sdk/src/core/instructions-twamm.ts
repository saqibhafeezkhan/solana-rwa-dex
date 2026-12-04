/**
 * Instruction builders for the TWAMM program (time-weighted AMM with long-term
 * orders). Account order matches the program's `#[derive(Accounts)]` structs
 * exactly; the order-list walks are passed as remaining accounts.
 */
import { PublicKey, TransactionInstruction } from '@solana/web3.js'
import { BorshWriter, encodeInstruction } from './borsh'
import {
  ASSOCIATED_TOKEN_PROGRAM_ID,
  HOOKS_PROGRAM_ID,
  KYC_PROGRAM_ID,
  ORACLE_PROGRAM_ID,
  SETTLEMENT_PROGRAM_ID,
  SYSTEM_PROGRAM_ID,
  TOKEN_2022_PROGRAM_ID,
  TOKEN_PROGRAM_ID,
  TWAMM_PROGRAM_ID,
  ata,
  hookAuthority,
  kycConfig,
  kycMint,
  oracleState,
  poolPendingAuthority,
  settlementConfig,
  settlementEscrowToken,
  settlementVault,
  twammLpPosition,
  twammOrder,
  twammPool,
  twammVaultA,
  twammVaultB,
} from './pdas'

type AccountKey = { pubkey: PublicKey; isSigner: boolean; isWritable: boolean }

function ix(name: string, keys: AccountKey[], encode: (w: BorshWriter) => void) {
  return encodeInstruction(name, encode).then(
    (data) => new TransactionInstruction({ programId: TWAMM_PROGRAM_ID, keys, data: Buffer.from(data) }),
  )
}

const ZERO_KEY = PublicKey.default

// -----------------------------------------------------------------------
// initialize_pool
// -----------------------------------------------------------------------

export interface TwammInitializePoolArgs {
  payer: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  /** Both non-zero; the ratio is the genesis price P = initial_b / initial_a. */
  initialAmountA: bigint
  initialAmountB: bigint
  authority: PublicKey
  kycConfig: PublicKey | null
  maxDeviationBps: number
  hooksAuthority: PublicKey | null
  settlementSlots: bigint
  /** Defaults to legacy SPL Token; pass Token-2022 for a 2022-mint pool. */
  tokenProgramId?: PublicKey
  /** The mints' transfer-hook accounts; see `hookTransferAccounts`. */
  hookAccounts?: AccountKey[]
}

export async function twammInitializePool(args: TwammInitializePoolArgs) {
  const pool = twammPool(args.mintA, args.mintB)
  const tokenProgram = args.tokenProgramId ?? TOKEN_PROGRAM_ID
  const oracleOn = args.maxDeviationBps > 0
  const settlementOn = args.hooksAuthority !== null
  if (args.initialAmountA === 0n || args.initialAmountB === 0n) {
    throw new Error('both initial amounts must be non-zero')
  }
  if (settlementOn !== (args.settlementSlots > 0n)) {
    throw new Error('hooks_authority and settlement_slots must be set together')
  }

  const keys: AccountKey[] = [
    { pubkey: args.payer, isSigner: true, isWritable: true },
    { pubkey: args.mintA, isSigner: false, isWritable: false },
    { pubkey: args.mintB, isSigner: false, isWritable: false },
    { pubkey: pool, isSigner: false, isWritable: true },
    { pubkey: twammVaultA(pool, args.mintA), isSigner: false, isWritable: true },
    { pubkey: twammVaultB(pool, args.mintB), isSigner: false, isWritable: true },
    { pubkey: twammLpPosition(pool, args.payer), isSigner: false, isWritable: true },
    { pubkey: ata(args.payer, args.mintA, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: ata(args.payer, args.mintB, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: oracleOn ? oracleState(pool) : TWAMM_PROGRAM_ID, isSigner: false, isWritable: oracleOn },
    { pubkey: args.kycConfig ? KYC_PROGRAM_ID : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: oracleOn ? ORACLE_PROGRAM_ID : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: settlementOn ? HOOKS_PROGRAM_ID : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: tokenProgram, isSigner: false, isWritable: false },
    { pubkey: SYSTEM_PROGRAM_ID, isSigner: false, isWritable: false },
  ]

  keys.push(...(args.hookAccounts ?? []))
  return ix('initialize_pool', keys, (w) => {
    w.u64(args.initialAmountA)
    w.u64(args.initialAmountB)
    w.raw(args.authority.toBytes())
    w.raw((args.kycConfig ?? ZERO_KEY).toBytes())
    w.u16(args.maxDeviationBps)
    w.raw((args.hooksAuthority ?? ZERO_KEY).toBytes())
    w.u64(args.settlementSlots)
  })
}

// -----------------------------------------------------------------------
// add_liquidity
// -----------------------------------------------------------------------

export interface TwammAddLiquidityArgs {
  owner: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  amountA: bigint
  amountB: bigint
  tokenProgramId?: PublicKey
  hookAccounts?: AccountKey[]
}

export async function twammAddLiquidity(args: TwammAddLiquidityArgs) {
  const pool = twammPool(args.mintA, args.mintB)
  const tokenProgram = args.tokenProgramId ?? TOKEN_PROGRAM_ID
  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: true },
    { pubkey: twammLpPosition(pool, args.owner), isSigner: false, isWritable: true },
    { pubkey: args.mintA, isSigner: false, isWritable: false },
    { pubkey: args.mintB, isSigner: false, isWritable: false },
    { pubkey: twammVaultA(pool, args.mintA), isSigner: false, isWritable: true },
    { pubkey: twammVaultB(pool, args.mintB), isSigner: false, isWritable: true },
    { pubkey: ata(args.owner, args.mintA, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: ata(args.owner, args.mintB, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: args.owner, isSigner: true, isWritable: true },
    { pubkey: tokenProgram, isSigner: false, isWritable: false },
    { pubkey: SYSTEM_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  keys.push(...(args.hookAccounts ?? []))
  return ix('add_liquidity', keys, (w) => {
    w.u64(args.amountA)
    w.u64(args.amountB)
  })
}

// -----------------------------------------------------------------------
// remove_liquidity
// -----------------------------------------------------------------------

export interface TwammRemoveLiquidityArgs {
  owner: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  shares: bigint
  minAmountA: bigint
  minAmountB: bigint
  tokenProgramId?: PublicKey
  hookAccounts?: AccountKey[]
}

export async function twammRemoveLiquidity(args: TwammRemoveLiquidityArgs) {
  const pool = twammPool(args.mintA, args.mintB)
  const tokenProgram = args.tokenProgramId ?? TOKEN_PROGRAM_ID
  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: true },
    { pubkey: twammLpPosition(pool, args.owner), isSigner: false, isWritable: true },
    { pubkey: args.mintA, isSigner: false, isWritable: false },
    { pubkey: args.mintB, isSigner: false, isWritable: false },
    { pubkey: twammVaultA(pool, args.mintA), isSigner: false, isWritable: true },
    { pubkey: twammVaultB(pool, args.mintB), isSigner: false, isWritable: true },
    { pubkey: ata(args.owner, args.mintA, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: ata(args.owner, args.mintB, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: args.owner, isSigner: true, isWritable: true },
    { pubkey: tokenProgram, isSigner: false, isWritable: false },
  ]
  keys.push(...(args.hookAccounts ?? []))
  return ix('remove_liquidity', keys, (w) => {
    w.u128(args.shares)
    w.u64(args.minAmountA)
    w.u64(args.minAmountB)
  })
}

// -----------------------------------------------------------------------
// create_long_term_order
// -----------------------------------------------------------------------

export interface TwammCreateOrderArgs {
  owner: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  orderId: bigint
  amountIn: bigint
  /** Seconds; the rate `amountIn / duration` must be at least 1 unit/second. */
  durationSeconds: number
  isAToB: boolean
  /** The live order accounts from `pool.order_head` up to (not including) the
   * first order expiring after this one, in list order. */
  walkOrders: PublicKey[]
  wiring: { kycConfig: boolean; oracle: boolean }
  tokenProgramId?: PublicKey
  /** Appended after the order walk (the walk stops at the first non-order). */
  hookAccounts?: AccountKey[]
}

export async function twammCreateLongTermOrder(args: TwammCreateOrderArgs) {
  const pool = twammPool(args.mintA, args.mintB)
  const tokenProgram = args.tokenProgramId ?? TOKEN_PROGRAM_ID
  const { kycConfig: kycOn, oracle: oracleOn } = args.wiring

  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: true },
    { pubkey: twammOrder(pool, args.owner, args.orderId), isSigner: false, isWritable: true },
    { pubkey: args.mintA, isSigner: false, isWritable: false },
    { pubkey: args.mintB, isSigner: false, isWritable: false },
    { pubkey: twammVaultA(pool, args.mintA), isSigner: false, isWritable: true },
    { pubkey: twammVaultB(pool, args.mintB), isSigner: false, isWritable: true },
    { pubkey: ata(args.owner, args.mintA, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: ata(args.owner, args.mintB, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: args.owner, isSigner: true, isWritable: true },
    { pubkey: kycOn ? kycConfig() : TWAMM_PROGRAM_ID, isSigner: false, isWritable: kycOn },
    // Attestation account: the ATA of the KYC mint under Token-2022 (the
    // config PDA is not a mint, so an ATA of it can never exist).
    {
      pubkey: kycOn ? ata(args.owner, kycMint(), TOKEN_2022_PROGRAM_ID) : TWAMM_PROGRAM_ID,
      isSigner: false,
      isWritable: false,
    },
    { pubkey: oracleOn ? oracleState(pool) : TWAMM_PROGRAM_ID, isSigner: false, isWritable: oracleOn },
    { pubkey: kycOn ? KYC_PROGRAM_ID : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: oracleOn ? ORACLE_PROGRAM_ID : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: tokenProgram, isSigner: false, isWritable: false },
    { pubkey: SYSTEM_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  for (const order of args.walkOrders) {
    keys.push({ pubkey: order, isSigner: false, isWritable: true })
  }
  keys.push(...(args.hookAccounts ?? []))
  return ix('create_long_term_order', keys, (w) => {
    w.u64(args.orderId)
    w.u64(args.amountIn)
    w.i64(args.durationSeconds)
    w.bool(args.isAToB)
  })
}

// -----------------------------------------------------------------------
// execute_virtual_orders (permissionless crank)
// -----------------------------------------------------------------------

export interface TwammExecuteArgs {
  mintA: PublicKey
  mintB: PublicKey
  /** Expired orders at the head of the list, in list order (if any). */
  expiredOrders: PublicKey[]
  wiring: { oracle: boolean }
}

export async function twammExecuteVirtualOrders(args: TwammExecuteArgs) {
  const pool = twammPool(args.mintA, args.mintB)
  const oracleOn = args.wiring.oracle
  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: true },
    { pubkey: args.mintA, isSigner: false, isWritable: false },
    { pubkey: args.mintB, isSigner: false, isWritable: false },
    { pubkey: oracleOn ? oracleState(pool) : TWAMM_PROGRAM_ID, isSigner: false, isWritable: oracleOn },
    { pubkey: oracleOn ? ORACLE_PROGRAM_ID : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  for (const order of args.expiredOrders) {
    keys.push({ pubkey: order, isSigner: false, isWritable: true })
  }
  return ix('execute_virtual_orders', keys, () => {})
}

export interface TwammExecuteBatchPool {
  mintA: PublicKey
  mintB: PublicKey
  /** Expired orders at this pool's head, in list order. */
  expiredOrders: PublicKey[]
  wiring: { oracle: boolean }
}

/**
 * Cranks up to eight pools in one permissionless transaction. Remaining
 * accounts are grouped per pool: the pool PDA, its oracle slot (the sentinel
 * when its rail is off), then its expired orders. A single `oracle_program`
 * account covers the batch and is required when any pool has the rail on.
 */
export async function twammExecuteVirtualOrdersBatch(pools: TwammExecuteBatchPool[]) {
  if (pools.length === 0) throw new Error('a crank batch needs at least one pool')
  if (pools.length > 8) throw new Error('a crank batch carries at most 8 pools')

  const anyOracle = pools.some((pool) => pool.wiring.oracle)
  const keys: AccountKey[] = [
    { pubkey: anyOracle ? ORACLE_PROGRAM_ID : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  for (const pool of pools) {
    const poolPda = twammPool(pool.mintA, pool.mintB)
    keys.push({ pubkey: poolPda, isSigner: false, isWritable: true })
    keys.push({
      pubkey: pool.wiring.oracle ? oracleState(poolPda) : TWAMM_PROGRAM_ID,
      isSigner: false,
      isWritable: pool.wiring.oracle,
    })
    for (const order of pool.expiredOrders) {
      keys.push({ pubkey: order, isSigner: false, isWritable: true })
    }
  }

  return ix('execute_virtual_orders_batch', keys, (w) => {
    w.u32(pools.length)
    for (const pool of pools) w.u16(pool.expiredOrders.length)
  })
}

// -----------------------------------------------------------------------
// cancel_order
// -----------------------------------------------------------------------

export interface TwammCancelOrderArgs {
  owner: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  orderId: bigint
  /** Whether the order being cancelled sells A (fixes the output mint for settlement routing). */
  isAToB: boolean
  /** The order list from `order_head` up to (not including) this order. */
  prefixOrders: PublicKey[]
  wiring: { oracle: boolean; settlement: boolean }
  tokenProgramId?: PublicKey
  hookAccounts?: AccountKey[]
}

export async function twammCancelOrder(args: TwammCancelOrderArgs) {
  const pool = twammPool(args.mintA, args.mintB)
  const tokenProgram = args.tokenProgramId ?? TOKEN_PROGRAM_ID
  const oracleOn = args.wiring.oracle
  const settlementOn = args.wiring.settlement
  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: true },
    { pubkey: twammOrder(pool, args.owner, args.orderId), isSigner: false, isWritable: true },
    { pubkey: args.mintA, isSigner: false, isWritable: false },
    { pubkey: args.mintB, isSigner: false, isWritable: false },
    { pubkey: twammVaultA(pool, args.mintA), isSigner: false, isWritable: true },
    { pubkey: twammVaultB(pool, args.mintB), isSigner: false, isWritable: true },
    { pubkey: ata(args.owner, args.mintA, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: ata(args.owner, args.mintB, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: args.owner, isSigner: true, isWritable: true },
    { pubkey: oracleOn ? oracleState(pool) : TWAMM_PROGRAM_ID, isSigner: false, isWritable: oracleOn },
    { pubkey: settlementOn ? hookAuthority() : TWAMM_PROGRAM_ID, isSigner: false, isWritable: settlementOn },
    {
      pubkey: settlementOn
        ? ata(hookAuthority(), args.isAToB ? args.mintB : args.mintA, tokenProgram)
        : TWAMM_PROGRAM_ID,
      isSigner: false,
      isWritable: settlementOn,
    },
    { pubkey: settlementOn ? settlementConfig() : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: settlementOn ? SETTLEMENT_PROGRAM_ID : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: settlementOn ? settlementVault(args.orderId) : TWAMM_PROGRAM_ID, isSigner: false, isWritable: settlementOn },
    {
      pubkey: settlementOn
        ? settlementEscrowToken(args.orderId)
        : TWAMM_PROGRAM_ID,
      isSigner: false,
      isWritable: settlementOn,
    },
    { pubkey: settlementOn ? ASSOCIATED_TOKEN_PROGRAM_ID : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: oracleOn ? ORACLE_PROGRAM_ID : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: settlementOn ? HOOKS_PROGRAM_ID : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: tokenProgram, isSigner: false, isWritable: false },
    // `CancelOrder` closes the order back to its owner, so the system program
    // must be present before the remaining prefix-order accounts.
    { pubkey: SYSTEM_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  for (const order of args.prefixOrders) {
    keys.push({ pubkey: order, isSigner: false, isWritable: true })
  }
  keys.push(...(args.hookAccounts ?? []))
  return ix('cancel_order', keys, (w) => w.u64(args.orderId))
}

// -----------------------------------------------------------------------
// withdraw_proceeds
// -----------------------------------------------------------------------

export interface TwammWithdrawArgs {
  owner: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  orderId: bigint
  isAToB: boolean
  wiring: { settlement: boolean }
  tokenProgramId?: PublicKey
  hookAccounts?: AccountKey[]
}

export async function twammWithdrawProceeds(args: TwammWithdrawArgs) {
  const pool = twammPool(args.mintA, args.mintB)
  const tokenProgram = args.tokenProgramId ?? TOKEN_PROGRAM_ID
  const settlementOn = args.wiring.settlement
  const outputMint = args.isAToB ? args.mintB : args.mintA
  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: false },
    { pubkey: twammOrder(pool, args.owner, args.orderId), isSigner: false, isWritable: true },
    { pubkey: args.mintA, isSigner: false, isWritable: false },
    { pubkey: args.mintB, isSigner: false, isWritable: false },
    { pubkey: twammVaultA(pool, args.mintA), isSigner: false, isWritable: true },
    { pubkey: twammVaultB(pool, args.mintB), isSigner: false, isWritable: true },
    { pubkey: ata(args.owner, args.mintA, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: ata(args.owner, args.mintB, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: args.owner, isSigner: true, isWritable: true },
    { pubkey: settlementOn ? hookAuthority() : TWAMM_PROGRAM_ID, isSigner: false, isWritable: settlementOn },
    {
      pubkey: settlementOn ? ata(hookAuthority(), outputMint, tokenProgram) : TWAMM_PROGRAM_ID,
      isSigner: false,
      isWritable: settlementOn,
    },
    { pubkey: settlementOn ? settlementConfig() : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: settlementOn ? SETTLEMENT_PROGRAM_ID : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: settlementOn ? settlementVault(args.orderId) : TWAMM_PROGRAM_ID, isSigner: false, isWritable: settlementOn },
    {
      pubkey: settlementOn ? settlementEscrowToken(args.orderId) : TWAMM_PROGRAM_ID,
      isSigner: false,
      isWritable: settlementOn,
    },
    { pubkey: settlementOn ? ASSOCIATED_TOKEN_PROGRAM_ID : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: settlementOn ? HOOKS_PROGRAM_ID : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: tokenProgram, isSigner: false, isWritable: false },
    { pubkey: SYSTEM_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  keys.push(...(args.hookAccounts ?? []))
  return ix('withdraw_proceeds', keys, (w) => w.u64(args.orderId))
}

// -----------------------------------------------------------------------
// admin
// -----------------------------------------------------------------------

export async function twammSetPaused(pool: PublicKey, authority: PublicKey, paused: boolean) {
  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: true },
    { pubkey: authority, isSigner: true, isWritable: false },
  ]
  return ix('set_paused', keys, (w) => w.bool(paused))
}

/**
 * Starts a two-step rotation of the pool's admin role. The incoming key is
 * recorded in `[b"pending-authority", pool]` and nothing changes until it
 * calls `accept_authority`, so a wrong-but-valid successor is recoverable with
 * `cancel_authority_proposal`.
 */
export async function twammProposeAuthority(
  pool: PublicKey,
  authority: PublicKey,
  newAuthority: PublicKey,
  delaySlots: bigint,
) {
  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: false },
    { pubkey: authority, isSigner: true, isWritable: true },
    { pubkey: poolPendingAuthority(pool, TWAMM_PROGRAM_ID), isSigner: false, isWritable: true },
    { pubkey: SYSTEM_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  return ix('propose_authority', keys, (w) => {
    w.raw(newAuthority.toBytes())
    w.u64(delaySlots)
  })
}

/**
 * Completes a pending rotation. Must be signed by the incoming authority at or
 * after the proposal's `effective_slot`; the pending account's rent goes to it.
 */
export async function twammAcceptAuthority(pool: PublicKey, newAuthority: PublicKey) {
  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: true },
    { pubkey: poolPendingAuthority(pool, TWAMM_PROGRAM_ID), isSigner: false, isWritable: true },
    { pubkey: newAuthority, isSigner: true, isWritable: true },
    // Ignored when the pool has no oracle: the program only reads these two
    // remaining accounts when `oracle_state` is set, and it CPIs
    // `oracle::set_owner` from `accept_authority` so the unpause owner follows
    // the successor only once it has actually accepted.
    { pubkey: oracleState(pool), isSigner: false, isWritable: true },
    { pubkey: ORACLE_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  return ix('accept_authority', keys, () => {})
}

/**
 * Cancels a pending rotation before it is accepted. Only the current authority
 * may call this; its rent comes back to the signer.
 */
export async function twammCancelAuthorityProposal(pool: PublicKey, authority: PublicKey) {
  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: false },
    { pubkey: authority, isSigner: true, isWritable: true },
    { pubkey: poolPendingAuthority(pool, TWAMM_PROGRAM_ID), isSigner: false, isWritable: true },
  ]
  return ix('cancel_authority_proposal', keys, () => {})
}


// -----------------------------------------------------------------------
// P11 / P9: protocol fees and transferable LP positions
// -----------------------------------------------------------------------

export async function twammSetProtocolFee(
  authority: PublicKey,
  mintA: PublicKey,
  mintB: PublicKey,
  protocolFeeBps: number,
  recipient: PublicKey,
) {
  return ix(
    'set_protocol_fee',
    [
      { pubkey: twammPool(mintA, mintB), isSigner: false, isWritable: true },
      { pubkey: authority, isSigner: true, isWritable: false },
    ],
    (w) => {
      w.u16(protocolFeeBps)
      w.raw(recipient.toBytes())
    },
  )
}

export async function twammCollectProtocolFees(
  mintA: PublicKey,
  mintB: PublicKey,
  recipient: PublicKey,
  tokenProgramId: PublicKey = TOKEN_PROGRAM_ID,
) {
  const pool = twammPool(mintA, mintB)
  return ix(
    'collect_protocol_fees',
    [
      { pubkey: pool, isSigner: false, isWritable: true },
      { pubkey: mintA, isSigner: false, isWritable: false },
      { pubkey: mintB, isSigner: false, isWritable: false },
      { pubkey: twammVaultA(pool, mintA), isSigner: false, isWritable: true },
      { pubkey: twammVaultB(pool, mintB), isSigner: false, isWritable: true },
      { pubkey: ata(recipient, mintA, tokenProgramId), isSigner: false, isWritable: true },
      { pubkey: ata(recipient, mintB, tokenProgramId), isSigner: false, isWritable: true },
      { pubkey: tokenProgramId, isSigner: false, isWritable: false },
    ],
    () => {},
  )
}

export interface TwammTransferPositionArgs {
  from: PublicKey
  to: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  kyc?: { config: PublicKey; recipientAttestation: PublicKey }
}

export async function twammTransferPosition(args: TwammTransferPositionArgs) {
  const pool = twammPool(args.mintA, args.mintB)
  return ix(
    'transfer_position',
    [
      { pubkey: pool, isSigner: false, isWritable: false },
      { pubkey: twammLpPosition(pool, args.from), isSigner: false, isWritable: true },
      { pubkey: twammLpPosition(pool, args.to), isSigner: false, isWritable: true },
      { pubkey: args.from, isSigner: true, isWritable: true },
      { pubkey: args.to, isSigner: true, isWritable: false },
      { pubkey: SYSTEM_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: args.kyc?.config ?? TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: args.kyc?.recipientAttestation ?? TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: args.kyc ? KYC_PROGRAM_ID : TWAMM_PROGRAM_ID, isSigner: false, isWritable: false },
    ],
    () => {},
  )
}
