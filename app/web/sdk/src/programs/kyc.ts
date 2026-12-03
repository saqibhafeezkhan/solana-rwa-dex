/**
 * KYC gate: one soulbound Token-2022 attestation per institution, minted by the
 * issuing authority. A pool wired to the gate checks the trader's attestation
 * ATA (not a balance list), so `verify` is the exact check a swap will run.
 */
import type { PublicKey } from '@solana/web3.js'
import {
  kycAcceptAuthority,
  kycCancelAuthorityProposal,
  kycInitializeMint,
  kycIssue,
  kycIssueBatch,
  kycProposeAuthority,
  kycRevoke,
  kycRevokeBatch,
  kycVerify,
} from '../core/instructions-rails'
import { TOKEN_2022_PROGRAM_ID, ata, kycConfig, kycMint } from '../core/pdas'
import { accountsFor } from '../accounts'
import { sendBuilt, type SdkContext, type TxOptions } from '../context'

export function createKycModule(ctx: SdkContext) {
  const accounts = accountsFor(ctx.connection)

  return {
    /** One-time setup, upgrade authority only. */
    initializeMint: (authority: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, kycInitializeMint(authority), tx),

    /** Mints one attestation to `institution`. */
    issue: (authority: PublicKey, institution: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, kycIssue(authority, institution), tx),

    /** Burns the attestation; the institution does not sign. */
    revoke: (authority: PublicKey, institution: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, kycRevoke(authority, institution), tx),

    /**
     * Onboards a cohort (up to 20) in one transaction. Already-approved wallets
     * are skipped, so a re-run after a partial onboarding is safe.
     */
    issueBatch: (
      authority: PublicKey,
      institutions: PublicKey[],
      tx?: TxOptions,
    ) => sendBuilt(ctx, kycIssueBatch(authority, institutions), tx),

    /** A sanctions sweep over up to 20 wallets; empty wallets are skipped. */
    revokeBatch: (
      authority: PublicKey,
      institutions: PublicKey[],
      tx?: TxOptions,
    ) => sendBuilt(ctx, kycRevokeBatch(authority, institutions), tx),

    /** The gate's own check — succeeds only if the attestation is valid today. */
    verify: (user: PublicKey, tx?: TxOptions) => sendBuilt(ctx, kycVerify(user), tx),

    /** Starts a two-step rotation of the issuing authority. */
    proposeAuthority: (
      currentAuthority: PublicKey,
      newAuthority: PublicKey,
      delaySlots: bigint,
      tx?: TxOptions,
    ) => sendBuilt(ctx, kycProposeAuthority(currentAuthority, newAuthority, delaySlots), tx),

    /** Completes the pending rotation; the successor signs. */
    acceptAuthority: (successor: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, kycAcceptAuthority(successor), tx),

    /** Undoes a pending rotation before it is accepted. */
    cancelAuthorityProposal: (currentAuthority: PublicKey, tx?: TxOptions) =>
      sendBuilt(ctx, kycCancelAuthorityProposal(currentAuthority), tx),

    build: {
      initializeMint: kycInitializeMint,
      issue: kycIssue,
      revoke: kycRevoke,
      issueBatch: kycIssueBatch,
      revokeBatch: kycRevokeBatch,
      verify: kycVerify,
      proposeAuthority: kycProposeAuthority,
      acceptAuthority: kycAcceptAuthority,
      cancelAuthorityProposal: kycCancelAuthorityProposal,
    },

    // ---------------------------------------------------------------- reads

    /** The gate's config and mint PDAs. */
    configPda: kycConfig,
    mintPda: kycMint,
    config: () => accounts.kycConfig(kycConfig()),
    /** The attestation account a wallet's KYC is proven by. */
    attestation: (owner: PublicKey) => ata(owner, kycMint(), TOKEN_2022_PROGRAM_ID),
    attestationBalance: (owner: PublicKey) =>
      accounts.tokenAccount(ata(owner, kycMint(), TOKEN_2022_PROGRAM_ID)),
  }
}

export type KycModule = ReturnType<typeof createKycModule>
