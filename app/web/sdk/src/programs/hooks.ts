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

    /** One-time transfer-hook setup, upgrade authority only. */
    initialize: (authority: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, transferHookInitialize(authority), tx),

    /** Publishes a new whitelist root; a hex string or the raw 32 bytes. */
    updateRoot: (authority: PublicKey, root: Uint8Array | string, tx?: TxOptions) =>
      sendBuilt(
        ctx,
        transferHookUpdateRoot(authority, typeof root === 'string' ? hexToBytes(root) : root),
        tx,
      ),

    /**
     * Creates or refreshes one institution's entry. Re-running this with the
     * path for the new root is how a rotation is applied.
     */
    setWhitelistEntry: (
      authority: PublicKey,
      owner: PublicKey,
      proof: Uint8Array[],
      tx?: TxOptions,
    ) => sendBuilt(ctx, transferHookSetWhitelistEntry(authority, owner, proof), tx),

    /** Registers or refreshes up to eight entries, all against the live root. */
    setWhitelistEntriesBatch: (
      authority: PublicKey,
      entries: TransferHookWhitelistEntryInput[],
      tx?: TxOptions,
    ) => sendBuilt(ctx, transferHookSetWhitelistEntriesBatch(authority, entries), tx),

    closeWhitelistEntry: (authority: PublicKey, owner: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, transferHookCloseWhitelistEntry(authority, owner), tx),

    /** Closes up to eight entries in one transaction, refunding all their rent. */
    closeWhitelistEntriesBatch: (authority: PublicKey, owners: PublicKey[], tx?: TxOptions) =>
      sendBuilt(ctx, transferHookCloseWhitelistEntriesBatch(authority, owners), tx),

    setPaused: (authority: PublicKey, paused: boolean, tx?: TxOptions) =>
      sendBuilt(ctx, transferHookSetPaused(authority, paused), tx),

    /** Starts a two-step rotation of the whitelist authority. */
    proposeAuthority: (
      currentAuthority: PublicKey,
      newAuthority: PublicKey,
      delaySlots: bigint,
      tx?: TxOptions,
    ) =>
      sendBuilt(
        ctx,
        transferHookProposeAuthority(currentAuthority, newAuthority, delaySlots),
        tx,
      ),

    /** Completes the pending rotation; the successor signs. */
    acceptAuthority: (successor: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, transferHookAcceptAuthority(successor), tx),

    /** Undoes a pending rotation before it is accepted. */
    cancelAuthorityProposal: (currentAuthority: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, transferHookCancelAuthorityProposal(currentAuthority), tx),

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
    config: () => accounts.hookConfig(transferHookConfig()),
    whitelistEntry: (owner: PublicKey) =>
      accounts.account(transferHookWhitelistEntry(owner)),
  }
}

export type HooksModule = ReturnType<typeof createHooksModule>
