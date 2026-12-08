/**
 * Program addresses and every PDA the DEX programs derive. The seeds mirror
 * the on-chain `seeds = [...]` declarations one for one; u64/i64 seeds are
 * little-endian, as Anchor writes them.
 */
import { PublicKey } from '@solana/web3.js'

export const CLMM_PROGRAM_ID = new PublicKey('GKvqhzy7V6MN8YRuQchWahMJLG4cbHWdWzEWyoSG1XNU')
export const DLMM_PROGRAM_ID = new PublicKey('5JPnmJouZ3yE9Xwaacjtr5F2E1ShYGxJ1mR4UV9EFE3c')
export const MAVERICK_PROGRAM_ID = new PublicKey('9hQXDPwodmaTZYaAEDVE8EWRKb3d39Wr2Lb3zFgSaBW4')
export const TWAMM_PROGRAM_ID = new PublicKey('FeApqgNan2ifjbhzK1dvDJxdEM45xEEgFJPpCzKr72H9')
export const ORACLE_PROGRAM_ID = new PublicKey('4ENC2RRJGUhttqMvqztBBFtP7dn3cvMQZvgfBG1pmFoj')
export const KYC_PROGRAM_ID = new PublicKey('7Tqk6HWJcnEPAdNdRy4ZfqreaNuT9nqFSCLdnLCYnDK1')
export const HOOKS_PROGRAM_ID = new PublicKey('B5thQMyLNmPsgWVnsscaP4BFUMVW7QFwnufiJKq6Y1DA')
export const SETTLEMENT_PROGRAM_ID = new PublicKey('58sKC5UqKZrMrSj5bGoEdyfwbckm2CwvrHPDCbESoLJ6')
export const RWA_MINT_PROGRAM_ID = new PublicKey('5GbeJh4sySASsdH2zRdFX85LuXnu5y3rBkqhVi76Lzho')
export const ORDER_BOOK_PROGRAM_ID = new PublicKey('3ACX2Lc67uZW65PA3QbYRLttmxE766eSDyD9Sd2yggwD')
export const TRANSFER_HOOK_PROGRAM_ID = new PublicKey('fo9ANuG3MfLiiQcqipXLNaSoPoMyp4ArAzJtwNbhxNS')

export const TOKEN_PROGRAM_ID = new PublicKey('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA')
export const TOKEN_2022_PROGRAM_ID = new PublicKey('TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb')
export const ASSOCIATED_TOKEN_PROGRAM_ID = new PublicKey('ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL')
export const SYSTEM_PROGRAM_ID = new PublicKey('11111111111111111111111111111111')
export const BPF_LOADER_UPGRADEABLE_ID = new PublicKey('BPFLoaderUpgradeab1e11111111111111111111111')

const textEncoder = new TextEncoder()

function seedOf(seed: string | Uint8Array): Uint8Array {
  return typeof seed === 'string' ? textEncoder.encode(seed) : seed
}

function leBytes(value: number | bigint, width: 4 | 8): Uint8Array {
  const bytes = new Uint8Array(width)
  let v = BigInt(value)
  for (let i = 0; i < width; i++) {
    bytes[i] = Number(v & 0xffn)
    v >>= 8n
  }
  return bytes
}

/** i64/i32 seeds are little-endian, exactly as Anchor's `to_le_bytes()`. */
export const i32Seed = (value: number) => leBytes(value, 4)
export const i64Seed = (value: number | bigint) => leBytes(value, 8)
export const u64Seed = (value: number | bigint) => leBytes(value, 8)

export function findPda(seeds: (Uint8Array | PublicKey)[], programId: PublicKey): PublicKey {
  const parts = seeds.map((seed) => (seed instanceof PublicKey ? seed.toBytes() : seed))
  const [pda] = PublicKey.findProgramAddressSync(parts, programId)
  return pda
}

// -----------------------------------------------------------------------
// CLMM (concentrated liquidity)
// -----------------------------------------------------------------------

export const clmmPool = (mintA: PublicKey, mintB: PublicKey) =>
  findPda([seedOf('clmm-pool'), mintA, mintB], CLMM_PROGRAM_ID)

export const clmmVaultA = (pool: PublicKey, mintA: PublicKey) =>
  findPda([seedOf('clmm-vault-a'), pool, mintA], CLMM_PROGRAM_ID)

export const clmmVaultB = (pool: PublicKey, mintB: PublicKey) =>
  findPda([seedOf('clmm-vault-b'), pool, mintB], CLMM_PROGRAM_ID)

export const clmmTick = (pool: PublicKey, tick: number) =>
  findPda([seedOf('clmm-tick'), pool, i32Seed(tick)], CLMM_PROGRAM_ID)

export const clmmPosition = (pool: PublicKey, owner: PublicKey, lowerTick: number, upperTick: number) =>
  findPda([seedOf('clmm-pos'), pool, owner, i32Seed(lowerTick), i32Seed(upperTick)], CLMM_PROGRAM_ID)

// -----------------------------------------------------------------------
// DLMM (dynamic liquidity, bins)
// -----------------------------------------------------------------------

export const dlmmPool = (mintA: PublicKey, mintB: PublicKey) =>
  findPda([seedOf('pool'), mintA, mintB], DLMM_PROGRAM_ID)

export const dlmmVaultA = (pool: PublicKey, mintA: PublicKey) =>
  findPda([seedOf('vault_a'), pool, mintA], DLMM_PROGRAM_ID)

export const dlmmVaultB = (pool: PublicKey, mintB: PublicKey) =>
  findPda([seedOf('vault_b'), pool, mintB], DLMM_PROGRAM_ID)

/** Bin arrays hold 70 bins each; the array index is part of the seeds. */
export const DLMM_BINS_PER_ARRAY = 70

export const dlmmBinArrayIndex = (binId: number): bigint =>
  BigInt(Math.floor(Number(binId) / DLMM_BINS_PER_ARRAY))

export const dlmmBinArray = (pool: PublicKey, index: number | bigint) =>
  findPda([seedOf('bin_array'), pool, i64Seed(index)], DLMM_PROGRAM_ID)

export const dlmmBinArrayForBin = (pool: PublicKey, binId: number) =>
  dlmmBinArray(pool, dlmmBinArrayIndex(binId))

export const dlmmPosition = (pool: PublicKey, owner: PublicKey, binId: number) =>
  findPda([seedOf('position'), pool, owner, i32Seed(binId)], DLMM_PROGRAM_ID)

// -----------------------------------------------------------------------
// Maverick (dynamic-distribution bins)
// -----------------------------------------------------------------------

export const maverickPool = (mintA: PublicKey, mintB: PublicKey) =>
  findPda([seedOf('pool'), mintA, mintB], MAVERICK_PROGRAM_ID)

export const maverickVaultA = (pool: PublicKey, mintA: PublicKey) =>
  findPda([seedOf('vault_a'), pool, mintA], MAVERICK_PROGRAM_ID)

export const maverickVaultB = (pool: PublicKey, mintB: PublicKey) =>
  findPda([seedOf('vault_b'), pool, mintB], MAVERICK_PROGRAM_ID)

export const MAVERICK_BINS_PER_ARRAY = 50

export const maverickBinArrayIndex = (binId: number): bigint =>
  BigInt(Math.floor(Number(binId) / MAVERICK_BINS_PER_ARRAY))

export const maverickBinArray = (pool: PublicKey, index: number | bigint) =>
  findPda([seedOf('bin_array'), pool, i64Seed(index)], MAVERICK_PROGRAM_ID)

export const maverickBinArrayForBin = (pool: PublicKey, binId: number) =>
  maverickBinArray(pool, maverickBinArrayIndex(binId))

export const maverickPosition = (pool: PublicKey, owner: PublicKey, binId: number) =>
  findPda([seedOf('position'), pool, owner, i32Seed(binId)], MAVERICK_PROGRAM_ID)

// -----------------------------------------------------------------------
// TWAMM (time-weighted)
// -----------------------------------------------------------------------

export const twammPool = (mintA: PublicKey, mintB: PublicKey) =>
  findPda([seedOf('twamm-pool'), mintA, mintB], TWAMM_PROGRAM_ID)

export const twammVaultA = (pool: PublicKey, mintA: PublicKey) =>
  findPda([seedOf('twamm-vault-a'), pool, mintA], TWAMM_PROGRAM_ID)

export const twammVaultB = (pool: PublicKey, mintB: PublicKey) =>
  findPda([seedOf('twamm-vault-b'), pool, mintB], TWAMM_PROGRAM_ID)

export const twammLpPosition = (pool: PublicKey, owner: PublicKey) =>
  findPda([seedOf('twamm-lp'), pool, owner], TWAMM_PROGRAM_ID)

export const twammOrder = (pool: PublicKey, owner: PublicKey, orderId: number | bigint) =>
  findPda([seedOf('twamm-order'), pool, owner, u64Seed(orderId)], TWAMM_PROGRAM_ID)

// -----------------------------------------------------------------------
// Order book (resting limit orders)
// -----------------------------------------------------------------------

export const orderBook = (baseMint: PublicKey, quoteMint: PublicKey) =>
  findPda([seedOf('book'), baseMint, quoteMint], ORDER_BOOK_PROGRAM_ID)

export const orderBookOrder = (
  book: PublicKey,
  owner: PublicKey,
  orderId: number | bigint,
) => findPda([seedOf('order'), book, owner, u64Seed(orderId)], ORDER_BOOK_PROGRAM_ID)

// -----------------------------------------------------------------------
// Shared rails: oracle, KYC gate, hooks, settlement
// -----------------------------------------------------------------------

export const oracleState = (pool: PublicKey) =>
  findPda([seedOf('oracle'), pool], ORACLE_PROGRAM_ID)

export const kycConfig = () => findPda([seedOf('kyc-config')], KYC_PROGRAM_ID)

export const kycMint = () => findPda([seedOf('kyc-mint')], KYC_PROGRAM_ID)

export const hookAuthority = () => findPda([seedOf('hook_authority')], HOOKS_PROGRAM_ID)

export const settlementConfig = () => findPda([seedOf('config')], SETTLEMENT_PROGRAM_ID)

/**
 * The one in-flight authority rotation of a program, at
 * `[b"pending-authority"]`. It exists only between `proposeAuthority` and
 * either `acceptAuthority` or `cancelAuthorityProposal`.
 */
export const pendingAuthority = (programId: PublicKey) =>
  findPda([seedOf('pending-authority')], programId)

/**
 * A pool's (or book's) in-flight authority rotation, at
 * `[b"pending-authority", pool]`.
 *
 * The four AMMs and the order book key the rotation by the pool or book
 * account rather than by the program, so two pools can rotate to different
 * successors at the same time. The three compliance programs rotate a single
 * program-wide role and keep the unscoped `pendingAuthority` above.
 */
export const poolPendingAuthority = (owner: PublicKey, programId: PublicKey) =>
  findPda([seedOf('pending-authority'), owner], programId)

export const settlementVault = (tradeId: number | bigint) =>
  findPda([seedOf('settlement'), u64Seed(tradeId)], SETTLEMENT_PROGRAM_ID)

/**
 * The fixed owner of every settlement escrow token account.
 *
 * One PDA owns every trade's escrow, which is what makes the transfer hook's
 * whitelist stable: the hook checks both sides of a transfer, so the escrow's
 * owner has to have a `WhitelistEntry` — and because this owner never changes,
 * that is one entry for the whole clearinghouse rather than one per trade ID
 * (each of which would also have meant re-publishing the Merkle root).
 */
export const settlementEscrowAuthority = () =>
  findPda([seedOf('escrow_authority')], SETTLEMENT_PROGRAM_ID)

/**
 * One trade's escrow token account. The settlement program creates and
 * initializes it during `initiate_settlement` (it is not an ATA: that would be
 * derived from its owner alone, so a fixed owner would mean one shared account
 * per mint), and it is what `hooks::after_swap` pins before its CPI.
 */
export const settlementEscrowToken = (tradeId: number | bigint) =>
  findPda([seedOf('escrow'), u64Seed(tradeId)], SETTLEMENT_PROGRAM_ID)

/**
 * A per-mint Transfer Agent override. When this account exists the settlement
 * program checks the recovered release key against it instead of the config's
 * global key, so each asset class can be cleared by its own regulated party.
 */
export const settlementMintAgent = (mint: PublicKey) =>
  findPda([seedOf('agent'), mint], SETTLEMENT_PROGRAM_ID)

/**
 * A mint's program-controlled authority. It is the mint's transfer-hook
 * authority, metadata-pointer authority and metadata update authority, so the
 * issuer cannot repoint the whitelist hook or rewrite the metadata by itself.
 */
export const rwaAuthority = (mint: PublicKey) =>
  findPda([seedOf('rwa-authority'), mint], RWA_MINT_PROGRAM_ID)

/** A pending, timelocked transfer-hook change for one mint. */
export const rwaHookProposal = (mint: PublicKey) =>
  findPda([seedOf('rwa-hook-proposal'), mint], RWA_MINT_PROGRAM_ID)

/**
 * A mint's whitelist config: `[b"config", mint]`.
 *
 * Per mint, not per program: each issuer gets its own Merkle root, pause flag and
 * authority from one hook deployment, so pausing one asset does not freeze the
 * others.
 */
export const transferHookConfig = (mint: PublicKey) =>
  findPda([seedOf('config'), mint], TRANSFER_HOOK_PROGRAM_ID)

export const transferHookExtraAccountMetaList = (mint: PublicKey) =>
  findPda([seedOf('extra-account-metas'), mint], TRANSFER_HOOK_PROGRAM_ID)

/**
 * An institution's whitelist entry, which holds its Merkle path.
 *
 * Token-2022 derives exactly this address for the sender and the recipient of
 * every transfer (from each token account's `owner` field), so clients have to
 * pass the two entries in the transfer's remaining accounts — there is no way to
 * forward a proof in the instruction data.
 */
export const transferHookWhitelistEntry = (mint: PublicKey, owner: PublicKey) =>
  findPda([seedOf('whitelist'), mint, owner], TRANSFER_HOOK_PROGRAM_ID)

export const programData = (program: PublicKey) =>
  findPda([program.toBytes()], BPF_LOADER_UPGRADEABLE_ID)

// -----------------------------------------------------------------------
// Token accounts
// -----------------------------------------------------------------------

export const ata = (owner: PublicKey, mint: PublicKey, tokenProgram = TOKEN_PROGRAM_ID) =>
  PublicKey.findProgramAddressSync(
    [owner.toBytes(), tokenProgram.toBytes(), mint.toBytes()],
    ASSOCIATED_TOKEN_PROGRAM_ID,
  )[0]

// -----------------------------------------------------------------------
// Chain-side helpers
// -----------------------------------------------------------------------

/**
 * Q64.64 price used by CLMM pools: `sqrt(price) * 2^64`. `price` is expressed
 * in raw token units of B per raw unit of A. Precision is ~1e-9 relative,
 * which is plenty for an initial price the pool will trade away from.
 */
export function sqrtPriceX64FromPrice(price: number): bigint {
  if (price <= 0 || !Number.isFinite(price)) throw new Error('price must be a positive number')
  // isqrt(price * 1e18) ≈ sqrt(price) * 1e9, so shifting by 64 and dividing
  // by 1e9 yields sqrt(price) * 2^64 exactly as the program reads it.
  const scaled = BigInt(Math.round(price * 1e9)) * 1_000_000_000n
  let x = scaled
  let y = (x + 1n) / 2n
  while (y < x) {
    x = y
    y = (x + scaled / x) / 2n
  }
  return (x << 64n) / 1_000_000_000n
}
