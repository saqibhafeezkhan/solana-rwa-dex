/**
 * Hook programs: whitelist governance (`transfer_hook`) and the settlement
 * escrow router (`hooks`).
 *
 * The router's `after_swap` is invoked by the AMM pools through CPI, not by a
 * wallet; it is exposed for tooling and tests. `fund` keeps its authority PDA
 * rent-exempt.
 */
import type { PublicKey } from '@solana/web3.js'
import {
  hooksAfterSwap,
  hooksFundHookAuthority,
  transferHookCloseWhitelistEntriesBatch,
  transferHookCloseWhitelistEntry,
  transferHookInitExtraAccountMetaList,
  transferHookAcceptAuthority,
  transferHookCancelAuthorityProposal,
  transferHookInitialize,
  transferHookProposeAuthority,
  transferHookSetPaused,
  transferHookSetWhitelistEntriesBatch,
  transferHookSetWhitelistEntry,
  transferHookUpdateRoot,
  type HooksAfterSwapArgs,
  type TransferHookWhitelistEntryInput,
} from '../core/instructions-rails'
import { hookAuthority, transferHookConfig, transferHookWhitelistEntry } from '../core/pdas'
import { accountsFor } from '../accounts'
import { hexToBytes } from '../merkle'
import { sendBuilt, type SdkContext, type TxOptions } from '../context'

export function createHooksModule(ctx: SdkContext) {
  const accounts = accountsFor(ctx.connection)

  return {
    /** Tops up the hook authority PDA with lamports; permissionless. */
    fund: (payer: PublicKey, lamports: bigint, tx?: TxOptions) =>
      sendBuilt(ctx, hooksFundHookAuthority(payer, lamports), tx),

    /** CPI-only on chain; exposed for tooling and local tests. */
    afterSwap: (args: HooksAfterSwapArgs, tx?: TxOptions) =>
      sendBuilt(ctx, hooksAfterSwap(args), tx),

    // ------------------------------------------------- whitelist governance

    /** One-time transfer-hook setup for one mint, upgrade authority only. */
    initialize: (authority: PublicKey, mint: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, transferHookInitialize(authority, mint), tx),

    /** Publishes a mint's new whitelist root; a hex string or the raw 32 bytes. */
    updateRoot: (
      authority: PublicKey,
      mint: PublicKey,
      root: Uint8Array | string,
      tx?: TxOptions,
    ) =>
      sendBuilt(
        ctx,
        transferHookUpdateRoot(
          authority,
          mint,
          typeof root === 'string' ? hexToBytes(root) : root,
        ),
        tx,
      ),

    /**
     * Creates or refreshes one institution's entry. Re-running this with the
     * path for the new root is how a rotation is applied.
     */
    setWhitelistEntry: (
      authority: PublicKey,
      mint: PublicKey,
      owner: PublicKey,
      proof: Uint8Array[],
      tx?: TxOptions,
    ) => sendBuilt(ctx, transferHookSetWhitelistEntry(authority, mint, owner, proof), tx),

    /** Registers or refreshes up to eight entries, all against the live root. */
    setWhitelistEntriesBatch: (
      authority: PublicKey,
      mint: PublicKey,
      entries: TransferHookWhitelistEntryInput[],
      tx?: TxOptions,
    ) => sendBuilt(ctx, transferHookSetWhitelistEntriesBatch(authority, mint, entries), tx),

    closeWhitelistEntry: (authority: PublicKey, mint: PublicKey, owner: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, transferHookCloseWhitelistEntry(authority, mint, owner), tx),

    /** Closes up to eight entries in one transaction, refunding all their rent. */
    closeWhitelistEntriesBatch: (
      authority: PublicKey,
      mint: PublicKey,
      owners: PublicKey[],
      tx?: TxOptions,
    ) => sendBuilt(ctx, transferHookCloseWhitelistEntriesBatch(authority, mint, owners), tx),

    setPaused: (authority: PublicKey, mint: PublicKey, paused: boolean, tx?: TxOptions) =>
      sendBuilt(ctx, transferHookSetPaused(authority, mint, paused), tx),

    /** Starts a two-step rotation of the whitelist authority. */
    proposeAuthority: (
      currentAuthority: PublicKey,
      mint: PublicKey,
      newAuthority: PublicKey,
      delaySlots: bigint,
      tx?: TxOptions,
    ) =>
      sendBuilt(
        ctx,
        transferHookProposeAuthority(currentAuthority, mint, newAuthority, delaySlots),
        tx,
      ),

    /** Completes the pending rotation; the successor signs. */
    acceptAuthority: (successor: PublicKey, mint: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, transferHookAcceptAuthority(successor, mint), tx),

    /** Undoes a pending rotation before it is accepted. */
    cancelAuthorityProposal: (currentAuthority: PublicKey, mint: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, transferHookCancelAuthorityProposal(currentAuthority, mint), tx),

    /** Registers a mint's extra-account-metas so Token-2022 resolves its hook. */
    initExtraAccountMetaList: (payer: PublicKey, rwaMint: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, transferHookInitExtraAccountMetaList(payer, rwaMint), tx),

    build: {
      fund: hooksFundHookAuthority,
      afterSwap: hooksAfterSwap,
      initialize: transferHookInitialize,
      updateRoot: transferHookUpdateRoot,
      setWhitelistEntry: transferHookSetWhitelistEntry,
      setWhitelistEntriesBatch: transferHookSetWhitelistEntriesBatch,
      closeWhitelistEntry: transferHookCloseWhitelistEntry,
      closeWhitelistEntriesBatch: transferHookCloseWhitelistEntriesBatch,
      setPaused: transferHookSetPaused,
      proposeAuthority: transferHookProposeAuthority,
      acceptAuthority: transferHookAcceptAuthority,
      cancelAuthorityProposal: transferHookCancelAuthorityProposal,
      initExtraAccountMetaList: transferHookInitExtraAccountMetaList,
    },

    // ---------------------------------------------------------------- reads

    authorityPda: hookAuthority,
    entryPda: transferHookWhitelistEntry,
    config: (mint: PublicKey) => accounts.hookConfig(transferHookConfig(mint)),
    whitelistEntry: (mint: PublicKey, owner: PublicKey) =>
      accounts.account(transferHookWhitelistEntry(mint, owner)),
  }
}

export type HooksModule = ReturnType<typeof createHooksModule>
