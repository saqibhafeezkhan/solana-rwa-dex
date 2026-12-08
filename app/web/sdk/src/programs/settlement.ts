/**
 * T+N settlement clearinghouse.
 *
 * A trade is one `trade_id`: the vault PDA records the escrow, its unlock slot
 * and its recipient, and release is authorised by a secp256k1 signature from
 * the Transfer Agent (or the mint's own agent override) rather than by a Solana
 * signer. That is why `settle` takes raw signature bytes.
 */
import type { PublicKey } from '@solana/web3.js'
import type { AccountKey } from '../core/connection'
import {
  settlementAcceptAuthority,
  settlementCancel,
  settlementCancelAuthorityProposal,
  settlementCancelBatch,
  settlementClearMintAgent,
  settlementClose,
  settlementInitiate,
  settlementInitialize,
  settlementRefundExpired,
  settlementSetAgentPolicy,
  settlementSetExpiryWindow,
  settlementSetHooksAuthority,
  settlementSetKycPolicy,
  settlementSetMintAgent,
  settlementSetTransferAgent,
  settlementProposeAuthority,
  settlementSettle,
  settlementSettleBatch,
  type SettlementCancelArgs,
  type SettlementCancelBatchArgs,
  type SettlementInitiateArgs,
  type SettlementSettleBatchArgs,
} from '../core/instructions-rails'
import {
  settlementConfig,
  settlementEscrowAuthority,
  settlementEscrowToken,
  settlementMintAgent,
  settlementVault,
} from '../core/pdas'
import { accountsFor } from '../accounts'
import { sendBuilt, type SdkContext, type TxOptions } from '../context'
import { listSettlementVaults } from '../queries'

export interface SettlementSettleArgs {
  tradeId: bigint
  tokenMint: PublicKey
  /** The recipient's token account for the escrowed mint. */
  takerTokenAccount: PublicKey
  /** 64 bytes, `r || s`. */
  signature: Uint8Array
  recoveryId: number
  tokenProgramId: PublicKey
  /** The mint's hook accounts when the escrowed mint is hook-gated. */
  hookAccounts?: AccountKey[]
  /** A per-mint Transfer Agent override, or null for the config's global key. */
  mintAgent?: PublicKey | null
  /** The taker's KYC attestation account when the config requires it. */
  takerKycAccount?: PublicKey | null
}

export function createSettlementModule(ctx: SdkContext) {
  const accounts = accountsFor(ctx.connection)

  return {
    /** One-time setup, upgrade authority only. */
    initialize: (authority: PublicKey, poolsRequireGate: boolean, tx?: TxOptions) =>
      sendBuilt(ctx, settlementInitialize(authority, poolsRequireGate), tx),

    setHooksAuthority: (authority: PublicKey, hooksAuthority: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, settlementSetHooksAuthority(authority, hooksAuthority), tx),

    /**
     * Rotates the clearing horizon (slots between settlement and refund
     * deadline). Bounded on-chain to 100 … 2 160 000, and applied to trades
     * initiated afterwards — a live vault keeps the expiry it was created with.
     */
    setExpiryWindow: (authority: PublicKey, windowSlots: bigint, tx?: TxOptions) =>
      sendBuilt(ctx, settlementSetExpiryWindow(authority, windowSlots), tx),

    /** Requires `settle` to name each mint's Transfer Agent override. */
    setAgentPolicy: (authority: PublicKey, perMintRequired: boolean, tx?: TxOptions) =>
      sendBuilt(ctx, settlementSetAgentPolicy(authority, perMintRequired), tx),

    /** Requires every release to re-check the taker's KYC attestation. */
    setKycPolicy: (authority: PublicKey, kycRequired: boolean, tx?: TxOptions) =>
      sendBuilt(ctx, settlementSetKycPolicy(authority, kycRequired), tx),

    /**
     * Starts a two-step config-authority rotation; the default pubkey is
     * refused on-chain. The successor must call `acceptAuthority` after
     * `delaySlots`, and the current authority can `cancelAuthorityProposal`
     * until then.
     */
    proposeAuthority: (
      authority: PublicKey,
      newAuthority: PublicKey,
      delaySlots: bigint,
      tx?: TxOptions,
    ) => sendBuilt(ctx, settlementProposeAuthority(authority, newAuthority, delaySlots), tx),

    /** Completes the pending rotation; the successor signs. */
    acceptAuthority: (successor: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, settlementAcceptAuthority(successor), tx),

    /** Undoes a pending rotation before it is accepted. */
    cancelAuthorityProposal: (authority: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, settlementCancelAuthorityProposal(authority), tx),

    /** The uncompressed 64-byte secp256k1 key (`x || y`). */
    setTransferAgent: (authority: PublicKey, secp256k1Pubkey: Uint8Array, tx?: TxOptions) =>
      sendBuilt(ctx, settlementSetTransferAgent(authority, secp256k1Pubkey), tx),

    initiate: (args: SettlementInitiateArgs, tx?: TxOptions) =>
      sendBuilt(ctx, settlementInitiate(args), tx),

    /** Releases the escrow against the Transfer Agent's secp256k1 signature. */
    settle: (args: SettlementSettleArgs, tx?: TxOptions) =>
      sendBuilt(
        ctx,
        settlementSettle(
          args.tradeId,
          args.tokenMint,
          args.takerTokenAccount,
          args.signature,
          args.recoveryId,
          args.tokenProgramId,
          args.hookAccounts ?? [],
          args.mintAgent ?? null,
          args.takerKycAccount ?? null,
        ),
        tx,
      ),

    /** Releases up to eight pending escrows, each with its own agent signature. */
    settleBatch: (args: SettlementSettleBatchArgs, tx?: TxOptions) =>
      sendBuilt(ctx, settlementSettleBatch(args), tx),

    /** Compliance exit: refunds the full escrow to the recorded refund account. */
    cancel: (args: SettlementCancelArgs, tx?: TxOptions) =>
      sendBuilt(ctx, settlementCancel(args), tx),

    /** A compliance exit over up to eight pending trades of one mint. */
    cancelBatch: (args: SettlementCancelBatchArgs, tx?: TxOptions) =>
      sendBuilt(ctx, settlementCancelBatch(args), tx),

    /** Permissionless auto-refund once the window has lapsed. */
    refundExpired: (
      args: {
        tradeId: bigint
        tokenMint: PublicKey
        refundTokenAccount: PublicKey
        tokenProgramId: PublicKey
        hookAccounts?: AccountKey[]
      },
      tx?: TxOptions,
    ) => sendBuilt(ctx, settlementRefundExpired(args), tx),

    /** Reclaims the rent of a terminal trade (config authority only). */
    close: (
      args: {
        tradeId: bigint
        tokenMint: PublicKey
        authority: PublicKey
        tokenProgramId: PublicKey
        residualAccount: PublicKey
      },
      tx?: TxOptions,
    ) => sendBuilt(ctx, settlementClose(args), tx),

    /** Installs a per-mint Transfer Agent override. */
    setMintAgent: (
      args: { authority: PublicKey; tokenMint: PublicKey; secp256k1Pubkey: Uint8Array },
      tx?: TxOptions,
    ) => sendBuilt(ctx, settlementSetMintAgent(args), tx),

    clearMintAgent: (args: { authority: PublicKey; tokenMint: PublicKey }, tx?: TxOptions) =>
      sendBuilt(ctx, settlementClearMintAgent(args), tx),

    build: {
      initialize: settlementInitialize,
      proposeAuthority: settlementProposeAuthority,
      acceptAuthority: settlementAcceptAuthority,
      cancelAuthorityProposal: settlementCancelAuthorityProposal,
      setHooksAuthority: settlementSetHooksAuthority,
      setTransferAgent: settlementSetTransferAgent,
      initiate: settlementInitiate,
      settle: settlementSettle,
      settleBatch: settlementSettleBatch,
      cancel: settlementCancel,
      cancelBatch: settlementCancelBatch,
      refundExpired: settlementRefundExpired,
      close: settlementClose,
      setMintAgent: settlementSetMintAgent,
      clearMintAgent: settlementClearMintAgent,
      setKycPolicy: settlementSetKycPolicy,
    },

    // ---------------------------------------------------------------- reads

    /** The fixed owner of every escrow — one whitelist entry for the whole desk. */
    escrowAuthority: settlementEscrowAuthority,
    escrowToken: settlementEscrowToken,
    pda: settlementVault,
    mintAgentPda: settlementMintAgent,

    config: () => accounts.settlementConfig(settlementConfig()),
    vault: (tradeId: bigint) => accounts.settlementVault(settlementVault(tradeId)),
    mintAgent: (mint: PublicKey) => accounts.mintAgent(settlementMintAgent(mint)),
    /** Every vault, or one taker's (program-account listing). */
    list: (options: { taker?: PublicKey } = {}) =>
      listSettlementVaults(ctx.connection, options),
  }
}

export type SettlementModule = ReturnType<typeof createSettlementModule>
