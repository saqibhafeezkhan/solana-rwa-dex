/**
 * Instruction builders for the CLMM program. Every builder returns an
 * `Instruction` ready to be appended to a transaction; account order matches
 * the program's `#[derive(Accounts)]` structs exactly.
 */
import { PublicKey, TransactionInstruction } from '@solana/web3.js'
import { BorshWriter, encodeInstruction } from './borsh'
import {
  ASSOCIATED_TOKEN_PROGRAM_ID,
  CLMM_PROGRAM_ID,
  HOOKS_PROGRAM_ID,
  KYC_PROGRAM_ID,
  ORACLE_PROGRAM_ID,
  SETTLEMENT_PROGRAM_ID,
  SYSTEM_PROGRAM_ID,
  TOKEN_2022_PROGRAM_ID,
  TOKEN_PROGRAM_ID,
  ata,
  clmmPool,
  clmmPosition,
  clmmTick,
  clmmVaultA,
  clmmVaultB,
  hookAuthority,
  kycConfig,
  kycMint,
  oracleState,
  poolPendingAuthority,
  settlementConfig,
  settlementEscrowToken,
  settlementVault,
} from './pdas'

type AccountKey = { pubkey: PublicKey; isSigner: boolean; isWritable: boolean }

function ix(name: string, keys: AccountKey[], encode: (w: BorshWriter) => void) {
  return encodeInstruction(name, encode).then(
    (data) =>
      new TransactionInstruction({
        programId: CLMM_PROGRAM_ID,
        keys,
        data: Buffer.from(data),
      }),
  )
}

// -----------------------------------------------------------------------
// initialize_pool
// -----------------------------------------------------------------------

export interface ClmmInitializePoolArgs {
  authority: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  initialSqrtPriceX64: bigint
  tickSpacing: number
  feePips: number
  /** Pass a real KYC config PDA to require KYC, or null to leave the rail off. */
  kycConfig: PublicKey | null
  /** Oracle threshold in bps; 0 leaves the oracle rail off. */
  maxDeviationBps: number
  /** Pass the hooks authority PDA to route swaps into settlement, or null. */
  hooksAuthority: PublicKey | null
  /** Required (non-zero) iff hooksAuthority is set. */
  settlementSlots: bigint
  /** Defaults to legacy SPL Token; pass Token-2022 for a 2022-mint pool. */
  tokenProgramId?: PublicKey
}

export async function clmmInitializePool(args: ClmmInitializePoolArgs) {
  const pool = clmmPool(args.mintA, args.mintB)
  const tokenProgram = args.tokenProgramId ?? TOKEN_PROGRAM_ID
  const vaultA = clmmVaultA(pool, args.mintA)
  const vaultB = clmmVaultB(pool, args.mintB)
  const oracleOn = args.maxDeviationBps > 0
  const oracle = oracleOn ? oracleState(pool) : CLMM_PROGRAM_ID
  const settlementOn = args.hooksAuthority !== null
  if (settlementOn && args.settlementSlots === 0n) {
    throw new Error('settlement_slots must be > 0 when the settlement rail is enabled')
  }
  if (!settlementOn && args.settlementSlots !== 0n) {
    throw new Error('settlement_slots must be 0 when the settlement rail is disabled')
  }

  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: true },
    { pubkey: vaultA, isSigner: false, isWritable: true },
    { pubkey: vaultB, isSigner: false, isWritable: true },
    { pubkey: args.mintA, isSigner: false, isWritable: false },
    { pubkey: args.mintB, isSigner: false, isWritable: false },
    { pubkey: args.authority, isSigner: true, isWritable: true },
    { pubkey: oracle, isSigner: false, isWritable: oracleOn },
    { pubkey: args.kycConfig ? KYC_PROGRAM_ID : CLMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: oracleOn ? ORACLE_PROGRAM_ID : CLMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: settlementOn ? HOOKS_PROGRAM_ID : CLMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: tokenProgram, isSigner: false, isWritable: false },
    { pubkey: SYSTEM_PROGRAM_ID, isSigner: false, isWritable: false },
  ]

  return ix('initialize_pool', keys, (w) => {
      w.u128(args.initialSqrtPriceX64)
      w.i32(args.tickSpacing)
      w.u32(args.feePips)
      w.raw((args.kycConfig ?? PublicKey.default).toBytes())
      w.u16(args.maxDeviationBps)
      w.raw((args.hooksAuthority ?? PublicKey.default).toBytes())
      w.u64(args.settlementSlots)
  })
}

// -----------------------------------------------------------------------
// add_liquidity
// -----------------------------------------------------------------------

export interface ClmmAddLiquidityArgs {
  user: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  lowerTick: number
  upperTick: number
  liquidityAmount: bigint
  tokenProgramId?: PublicKey
  /** The mints' transfer-hook accounts; see `hookTransferAccounts`. */
  hookAccounts?: AccountKey[]
}

export async function clmmAddLiquidity(args: ClmmAddLiquidityArgs) {
  const pool = clmmPool(args.mintA, args.mintB)
  const tokenProgram = args.tokenProgramId ?? TOKEN_PROGRAM_ID
  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: true },
    { pubkey: clmmTick(pool, args.lowerTick), isSigner: false, isWritable: true },
    { pubkey: clmmTick(pool, args.upperTick), isSigner: false, isWritable: true },
    { pubkey: clmmPosition(pool, args.user, args.lowerTick, args.upperTick), isSigner: false, isWritable: true },
    { pubkey: args.mintA, isSigner: false, isWritable: false },
    { pubkey: args.mintB, isSigner: false, isWritable: false },
    { pubkey: clmmVaultA(pool, args.mintA), isSigner: false, isWritable: true },
    { pubkey: clmmVaultB(pool, args.mintB), isSigner: false, isWritable: true },
    { pubkey: ata(args.user, args.mintA, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: ata(args.user, args.mintB, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: args.user, isSigner: true, isWritable: true },
    { pubkey: tokenProgram, isSigner: false, isWritable: false },
    { pubkey: SYSTEM_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  keys.push(...(args.hookAccounts ?? []))
  return ix('add_liquidity', keys, (w) => {
    w.i32(args.lowerTick)
    w.i32(args.upperTick)
    w.u128(args.liquidityAmount)
  })
}

// -----------------------------------------------------------------------
// remove_liquidity
// -----------------------------------------------------------------------

export interface ClmmRemoveLiquidityArgs {
  user: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  lowerTick: number
  upperTick: number
  liquidityAmount: bigint
  minAmountA: bigint
  minAmountB: bigint
  tokenProgramId?: PublicKey
  hookAccounts?: AccountKey[]
}

export async function clmmRemoveLiquidity(args: ClmmRemoveLiquidityArgs) {
  const pool = clmmPool(args.mintA, args.mintB)
  const tokenProgram = args.tokenProgramId ?? TOKEN_PROGRAM_ID
  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: true },
    { pubkey: clmmPosition(pool, args.user, args.lowerTick, args.upperTick), isSigner: false, isWritable: true },
    { pubkey: clmmTick(pool, args.lowerTick), isSigner: false, isWritable: true },
    { pubkey: clmmTick(pool, args.upperTick), isSigner: false, isWritable: true },
    { pubkey: args.mintA, isSigner: false, isWritable: false },
    { pubkey: args.mintB, isSigner: false, isWritable: false },
    { pubkey: clmmVaultA(pool, args.mintA), isSigner: false, isWritable: true },
    { pubkey: clmmVaultB(pool, args.mintB), isSigner: false, isWritable: true },
    { pubkey: ata(args.user, args.mintA, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: ata(args.user, args.mintB, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: args.user, isSigner: true, isWritable: true },
    { pubkey: tokenProgram, isSigner: false, isWritable: false },
  ]
  keys.push(...(args.hookAccounts ?? []))
  return ix('remove_liquidity', keys, (w) => {
    w.i32(args.lowerTick)
    w.i32(args.upperTick)
    w.u128(args.liquidityAmount)
    w.u64(args.minAmountA)
    w.u64(args.minAmountB)
  })
}

// -----------------------------------------------------------------------
// collect_fees
// -----------------------------------------------------------------------

export interface ClmmCollectFeesArgs {
  user: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  lowerTick: number
  upperTick: number
  tokenProgramId?: PublicKey
  hookAccounts?: AccountKey[]
}

export async function clmmCollectFees(args: ClmmCollectFeesArgs) {
  const pool = clmmPool(args.mintA, args.mintB)
  const tokenProgram = args.tokenProgramId ?? TOKEN_PROGRAM_ID
  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: false },
    { pubkey: clmmPosition(pool, args.user, args.lowerTick, args.upperTick), isSigner: false, isWritable: true },
    { pubkey: clmmTick(pool, args.lowerTick), isSigner: false, isWritable: false },
    { pubkey: clmmTick(pool, args.upperTick), isSigner: false, isWritable: false },
    { pubkey: args.mintA, isSigner: false, isWritable: false },
    { pubkey: args.mintB, isSigner: false, isWritable: false },
    { pubkey: clmmVaultA(pool, args.mintA), isSigner: false, isWritable: true },
    { pubkey: clmmVaultB(pool, args.mintB), isSigner: false, isWritable: true },
    { pubkey: ata(args.user, args.mintA, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: ata(args.user, args.mintB, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: args.user, isSigner: true, isWritable: true },
    { pubkey: tokenProgram, isSigner: false, isWritable: false },
  ]
  keys.push(...(args.hookAccounts ?? []))
  return ix('collect_fees', keys, (w) => {
    w.i32(args.lowerTick)
    w.i32(args.upperTick)
  })
}

// -----------------------------------------------------------------------
// swap
// -----------------------------------------------------------------------

export interface ClmmSwapArgs {
  user: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  amountIn: bigint
  minAmountOut: bigint
  isAToB: boolean
  /** Non-zero only when the pool routes output into T+N settlement. */
  tradeId: bigint
  /** Initialized ticks the trade may cross, in walk order. */
  ticks: number[]
  /** The pool's wiring; derive from the pool account when known. */
  wiring: {
    kycConfig: boolean
    oracle: boolean
    settlement: boolean
  }
  tokenProgramId?: PublicKey
  /** Appended after the tick walk; the walk stops at the first non-tick account. */
  hookAccounts?: AccountKey[]
}

export async function clmmSwap(args: ClmmSwapArgs) {
  const pool = clmmPool(args.mintA, args.mintB)
  const tokenProgram = args.tokenProgramId ?? TOKEN_PROGRAM_ID
  const { kycConfig: kycOn, oracle: oracleOn, settlement: settlementOn } = args.wiring

  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: true },
    { pubkey: args.mintA, isSigner: false, isWritable: false },
    { pubkey: args.mintB, isSigner: false, isWritable: false },
    { pubkey: clmmVaultA(pool, args.mintA), isSigner: false, isWritable: true },
    { pubkey: clmmVaultB(pool, args.mintB), isSigner: false, isWritable: true },
    { pubkey: ata(args.user, args.mintA, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: ata(args.user, args.mintB, tokenProgram), isSigner: false, isWritable: true },
    { pubkey: args.user, isSigner: true, isWritable: true },
    { pubkey: kycOn ? kycConfig() : CLMM_PROGRAM_ID, isSigner: false, isWritable: kycOn },
    // The trader's attestation account: the ATA of the KYC *mint* (a
    // kyc_gate PDA) under Token-2022 — not of the config PDA, and not under
    // the legacy token program, either of which yields an account that can
    // never exist and fails the gate's mint/owner checks.
    {
      pubkey: kycOn ? ata(args.user, kycMint(), TOKEN_2022_PROGRAM_ID) : CLMM_PROGRAM_ID,
      isSigner: false,
      isWritable: false,
    },
    { pubkey: oracleOn ? oracleState(pool) : CLMM_PROGRAM_ID, isSigner: false, isWritable: oracleOn },
    { pubkey: settlementOn ? hookAuthority() : CLMM_PROGRAM_ID, isSigner: false, isWritable: settlementOn },
    {
      pubkey: settlementOn
        ? ata(hookAuthority(), args.isAToB ? args.mintB : args.mintA, tokenProgram)
        : CLMM_PROGRAM_ID,
      isSigner: false,
      isWritable: settlementOn,
    },
    { pubkey: settlementOn ? settlementConfig() : CLMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: settlementOn ? SETTLEMENT_PROGRAM_ID : CLMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: settlementOn ? settlementVault(args.tradeId) : CLMM_PROGRAM_ID, isSigner: false, isWritable: settlementOn },
    {
      pubkey: settlementOn
        ? settlementEscrowToken(args.tradeId)
        : CLMM_PROGRAM_ID,
      isSigner: false,
      isWritable: settlementOn,
    },
    { pubkey: settlementOn ? ASSOCIATED_TOKEN_PROGRAM_ID : CLMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: kycOn ? KYC_PROGRAM_ID : CLMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: oracleOn ? ORACLE_PROGRAM_ID : CLMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: settlementOn ? HOOKS_PROGRAM_ID : CLMM_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: tokenProgram, isSigner: false, isWritable: false },
    { pubkey: SYSTEM_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  for (const tick of args.ticks) {
    keys.push({ pubkey: clmmTick(pool, tick), isSigner: false, isWritable: true })
  }
  keys.push(...(args.hookAccounts ?? []))
  return ix('swap', keys, (w) => {
    w.u64(args.amountIn)
    w.u64(args.minAmountOut)
    w.bool(args.isAToB)
    w.u64(args.tradeId)
  })
}

// -----------------------------------------------------------------------
// trip_breaker (CPIs oracle::trip_breaker with the pool's own price)
// -----------------------------------------------------------------------

export interface ClmmTripBreakerArgs {
  pool: PublicKey
}

export async function clmmTripBreaker(args: ClmmTripBreakerArgs) {
  const keys: AccountKey[] = [
    { pubkey: args.pool, isSigner: false, isWritable: false },
    { pubkey: oracleState(args.pool), isSigner: false, isWritable: true },
    { pubkey: ORACLE_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  return ix('trip_breaker', keys, () => {})
}

// -----------------------------------------------------------------------
// set_paused / propose_authority / accept_authority / cancel_authority_proposal (admin)
// -----------------------------------------------------------------------

/**
 * Pauses or resumes the pool. While paused `swap` and `add_liquidity` are
 * refused; `remove_liquidity` and `collect_fees` keep working so capital is
 * never trapped.
 */
export async function clmmSetPaused(pool: PublicKey, authority: PublicKey, paused: boolean) {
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
export async function clmmProposeAuthority(
  pool: PublicKey,
  authority: PublicKey,
  newAuthority: PublicKey,
  delaySlots: bigint,
) {
  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: false },
    { pubkey: authority, isSigner: true, isWritable: true },
    { pubkey: poolPendingAuthority(pool, CLMM_PROGRAM_ID), isSigner: false, isWritable: true },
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
export async function clmmAcceptAuthority(pool: PublicKey, newAuthority: PublicKey) {
  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: true },
    { pubkey: poolPendingAuthority(pool, CLMM_PROGRAM_ID), isSigner: false, isWritable: true },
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
export async function clmmCancelAuthorityProposal(pool: PublicKey, authority: PublicKey) {
  const keys: AccountKey[] = [
    { pubkey: pool, isSigner: false, isWritable: false },
    { pubkey: authority, isSigner: true, isWritable: true },
    { pubkey: poolPendingAuthority(pool, CLMM_PROGRAM_ID), isSigner: false, isWritable: true },
  ]
  return ix('cancel_authority_proposal', keys, () => {})
}


// -----------------------------------------------------------------------
// P10 / P11 / P9: exact output, protocol fees, transferable positions
// -----------------------------------------------------------------------

export interface ClmmSwapExactOutArgs
  extends Omit<ClmmSwapArgs, 'amountIn' | 'minAmountOut'> {
  amountOut: bigint
  maxAmountIn: bigint
}

/** Buys exactly `amountOut`, reverting if it costs more than `maxAmountIn`. */
export async function clmmSwapExactOut(args: ClmmSwapExactOutArgs) {
  const ix = await clmmSwap({ ...args, amountIn: 0n, minAmountOut: 0n })
  const data = await encodeInstruction('swap_exact_out', (w) => {
    w.u64(args.amountOut)
    w.u64(args.maxAmountIn)
    w.bool(args.isAToB)
    w.u64(args.tradeId)
  })
  return new TransactionInstruction({ programId: CLMM_PROGRAM_ID, keys: ix.keys, data: Buffer.from(data) })
}

export async function clmmSetProtocolFee(
  authority: PublicKey,
  mintA: PublicKey,
  mintB: PublicKey,
  protocolFeePips: number,
  recipient: PublicKey,
) {
  return ix(
    'set_protocol_fee',
    [
      { pubkey: clmmPool(mintA, mintB), isSigner: false, isWritable: true },
      { pubkey: authority, isSigner: true, isWritable: false },
    ],
    (w) => {
      w.u32(protocolFeePips)
      w.raw(recipient.toBytes())
    },
  )
}

export async function clmmCollectProtocolFees(
  mintA: PublicKey,
  mintB: PublicKey,
  recipient: PublicKey,
  tokenProgramId: PublicKey = TOKEN_PROGRAM_ID,
) {
  const pool = clmmPool(mintA, mintB)
  return ix(
    'collect_protocol_fees',
    [
      { pubkey: pool, isSigner: false, isWritable: true },
      { pubkey: mintA, isSigner: false, isWritable: false },
      { pubkey: mintB, isSigner: false, isWritable: false },
      { pubkey: clmmVaultA(pool, mintA), isSigner: false, isWritable: true },
      { pubkey: clmmVaultB(pool, mintB), isSigner: false, isWritable: true },
      { pubkey: ata(recipient, mintA, tokenProgramId), isSigner: false, isWritable: true },
      { pubkey: ata(recipient, mintB, tokenProgramId), isSigner: false, isWritable: true },
      { pubkey: tokenProgramId, isSigner: false, isWritable: false },
    ],
    () => {},
  )
}

export interface ClmmTransferPositionArgs {
  from: PublicKey
  to: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  lowerTick: number
  upperTick: number
  /** Set when the pool is KYC-gated; the recipient must sign and be verified. */
  kyc?: { config: PublicKey; recipientAttestation: PublicKey }
}

/** Moves a position to another wallet, merging at the recipient's PDA. */
export async function clmmTransferPosition(args: ClmmTransferPositionArgs) {
  const pool = clmmPool(args.mintA, args.mintB)
  return ix(
    'transfer_position',
    [
      { pubkey: pool, isSigner: false, isWritable: false },
      { pubkey: clmmPosition(pool, args.from, args.lowerTick, args.upperTick), isSigner: false, isWritable: true },
      { pubkey: clmmPosition(pool, args.to, args.lowerTick, args.upperTick), isSigner: false, isWritable: true },
      { pubkey: clmmTick(pool, args.lowerTick), isSigner: false, isWritable: false },
      { pubkey: clmmTick(pool, args.upperTick), isSigner: false, isWritable: false },
      { pubkey: args.from, isSigner: true, isWritable: true },
      { pubkey: args.to, isSigner: true, isWritable: false },
      { pubkey: SYSTEM_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: args.kyc?.config ?? CLMM_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: args.kyc?.recipientAttestation ?? CLMM_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: args.kyc ? KYC_PROGRAM_ID : CLMM_PROGRAM_ID, isSigner: false, isWritable: false },
    ],
    (w) => {
      w.i32(args.lowerTick)
      w.i32(args.upperTick)
    },
  )
}
