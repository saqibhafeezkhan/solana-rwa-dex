//! # KYC Gate Program
//!
//! The institutional bouncer for the RWA DEX.
//!
//! 1. The KYC authority calls `initialize_kyc_mint` once. It creates a
//!    **soulbound** attestation mint: a zero-decimal Token-2022 mint carrying the
//!    `NonTransferable` and `PermanentDelegate` extensions, whose mint, freeze
//!    and permanent-delegate authority is the `KycConfig` PDA.
//! 2. `issue_kyc` mints exactly one attestation token to an approved
//!    institution's token account; `revoke_kyc` burns it again.
//! 3. Before a swap, a pool CPIs into `verify_kyc`. If the trader's token account
//!    holds the attestation the swap proceeds; if not, the CPI fails with
//!    `NotKycApproved` and the swap reverts with it.
//!
//! ## Why a soulbound token instead of a whitelist PDA
//!
//! The attestation lives in the institution's *own* wallet, not in a list this
//! program maintains, so a pool verifies it with the accounts a swap already
//! carries: no extra PDA read per trade, and the answer cannot go stale in a
//! cache. Token-2022 enforces non-transferability itself, so an attestation can
//! never be sold, lent, or moved to a wallet the authority did not approve — the
//! only way to hold one is for the authority to mint it, and the only way to lose
//! one is for the authority to burn it. (The `transfer_hook` program in this repo
//! gates *who may receive an RWA token*; this program gates *who may trade on the
//! DEX*. They are complementary and independent.)
//!
//! ## Trust model
//!
//! Every authority the mint carries — mint, freeze, permanent delegate — is the
//! `KycConfig` PDA, never a wallet: not even the configured authority can mint,
//! burn or freeze outside the instructions below, and there is no instruction
//! that hands that power back to a key. The two-step `propose_authority` /
//! `accept_authority` handshake rotates *which* key the config names — so the
//! gate is not bound to one signer forever — without touching the mint, so the
//! incoming key gains exactly the outgoing key's power
//! and no key ever gains direct mint or burn power. `verify_kyc` is read-only and
//! permissionless: anyone may ask whether a wallet is approved.
//!
//! Two rules of the token program shape the design, and neither is obvious:
//!
//! * **An attestation cannot be moved, by anyone.** `NonTransferable` is checked
//!   on every transfer, so not even the permanent delegate or an operator can
//!   move one to a wallet the authority did not approve.
//! * **Revoking needs a permanent delegate.** Token-2022 reserves burning to the
//!   account's owner (or a delegate); the mint authority cannot burn another
//!   wallet's tokens. Without the permanent delegate, `revoke_kyc` would only
//!   work if the institution signed it — which a sanctioned institution will not
//!   do.

use anchor_lang::prelude::*;
use anchor_lang::solana_program::program::invoke;
use anchor_spl::token_2022::{
    self,
    spl_token_2022::{
        extension::ExtensionType, instruction as token_instruction, state::Mint as SplMint,
    },
    Token2022,
};
use anchor_spl::token_interface::{Mint, TokenAccount};

declare_id!("7Tqk6HWJcnEPAdNdRy4ZfqreaNuT9nqFSCLdnLCYnDK1");

/// Seed of the single `KycConfig` PDA: `[b"kyc-config"]`.
pub const KYC_CONFIG_SEED: &[u8] = b"kyc-config";

/// Seed of the attestation mint PDA: `[b"kyc-mint"]`.
pub const KYC_MINT_SEED: &[u8] = b"kyc-mint";

/// The attestation mint has no decimals: a token is a flag, not a currency.
pub const KYC_MINT_DECIMALS: u8 = 0;

/// One token is what "approved" means.
pub const KYC_ATTESTATION_AMOUNT: u64 = 1;

/// The most attestations one batch may mint or burn.
///
/// Each item is a token-account read plus one CPI (mint or burn) and an event,
/// so the ceiling is the 200k compute budget rather than the account limit; 20
/// leaves room for the token program's own work on a worst-case `MintTo` and
/// keeps a cohort onboarding inside a single transaction.
pub const MAX_KYC_BATCH: usize = 20;

/// The extensions the attestation mint carries, in the order they are
/// initialized — which is the order the mint's TLV region records them.
///
/// * `NonTransferable` is what makes an attestation soulbound: the token program
///   rejects every transfer of this mint, by anyone.
/// * `PermanentDelegate` is what makes it *revocable*. Token-2022 reserves
///   burning to the account's owner (or a permanent delegate) — the mint
///   authority does not have that power — so without a permanent delegate,
///   `revoke_kyc` could not burn an institution's attestation without the
///   institution's own signature. Non-transferability still stops the delegate
///   from moving an attestation anywhere; it exists only to claw one back.
const MINT_EXTENSIONS: [ExtensionType; 2] = [
    ExtensionType::NonTransferable,
    ExtensionType::PermanentDelegate,
];

/// Requires `signer` to be this program's **upgrade authority**, read from the
/// program's own `ProgramData` account.
///
/// `initialize_kyc_mint` hands out the KYC authority - the key that issues and
/// revokes every attestation - so it must not be claimable by whoever gets
/// there first. The upgrade authority is the key that can already change the
/// program, which makes it the natural owner of that one-time setup and needs
/// no key baked into the code.
///
/// The loader-layout parser itself lives in `program_governance` (L-7): the
/// three programs with a one-time initializer — this one, `transfer_hook` and
/// `settlement` — used to carry byte-identical copies, and a loader change
/// would have had to be found and fixed in three places.
fn require_upgrade_authority(program_data: &UncheckedAccount, signer: &Pubkey) -> Result<()> {
    program_governance::require_upgrade_authority(&crate::ID, program_data, signer)
        .map_err(|_| error!(ErrorCode::UnauthorizedInitializer))
}

#[program]
pub mod kyc_gate {
    use super::*;

    /// Creates the `KycConfig` PDA and the soulbound attestation mint.
    ///
    /// The mint is a PDA, so it needs no keypair and any integrator can derive
    /// its address from `KYC_MINT_SEED` alone. It is created by CPI to the system
    /// program — the mint account signs through its own PDA seeds — and every
    /// byte of its token state is written by the Token-2022 program through CPIs.
    /// This program never touches the mint's bytes, which it could not do anyway:
    /// the account belongs to Token-2022.
    pub fn initialize_kyc_mint(ctx: Context<InitializeKycMint>) -> Result<()> {
        // Only the upgrade authority may set the gate up: otherwise the first
        // caller would become the KYC authority for every pool that wires it.
        require_upgrade_authority(&ctx.accounts.program_data, &ctx.accounts.authority.key())?;

        let mint_info = ctx.accounts.kyc_mint.to_account_info();

        // 1. Size the account for both extensions. Token-2022 requires them to
        //    be initialized *before* the base mint and refuses to add one
        //    afterwards, and `process_initialize_mint` checks the account length
        //    against exactly this number, so the space is reserved up front and
        //    the helper is the only place that number comes from.
        let space = ExtensionType::try_calculate_account_len::<SplMint>(&MINT_EXTENSIONS)?;

        // 2. Allocate it rent-exempt and owned by Token-2022.
        //
        //    `ensure_pda_account` rather than a bare `create_account`: the address
        //    is the fixed `[b"kyc_mint"]` PDA, derivable from the published
        //    program id, so anybody can send it a lamport before the gate is ever
        //    set up - and a bare `create_account` would then refuse the address
        //    for good, leaving this deployment with no KYC gate at all (W-1).
        let mint_seeds: &[&[u8]] = &[KYC_MINT_SEED, &[ctx.bumps.kyc_mint]];
        program_governance::ensure_pda_account(
            &ctx.accounts.system_program.key(),
            &ctx.accounts.authority.to_account_info(),
            &mint_info,
            &ctx.accounts.token_program.key(),
            space,
            &[mint_seeds],
        )
        .map_err(|_| error!(ErrorCode::MintNotCreatable))?;

        let config_key = ctx.accounts.kyc_config.key();

        // 3a. Soulbound. The extension's presence *is* the configuration: the
        //     token program now rejects every transfer of this mint.
        token_2022::initialize_non_transferable_mint(CpiContext::new(
            ctx.accounts.token_program.key(),
            token_2022::InitializeNonTransferableMint {
                mint: mint_info.clone(),
            },
        ))?;

        // 3b. Revocable: the config PDA as permanent delegate, so `revoke_kyc` can
        //     burn an attestation the institution is not co-operating with.
        let delegate_ix = token_instruction::initialize_permanent_delegate(
            &ctx.accounts.token_program.key(),
            &mint_info.key(),
            &config_key,
        )?;
        invoke(
            &delegate_ix,
            &[
                mint_info.clone(),
                ctx.accounts.token_program.to_account_info(),
            ],
        )?;

        // 4. Then the base mint: zero decimals, and the config PDA as both mint
        //    and freeze authority. The authority stored in the config can only
        //    reach that power through `issue_kyc` / `revoke_kyc`, which the
        //    program signs for; no key can mint directly.
        token_2022::initialize_mint2(
            CpiContext::new(
                ctx.accounts.token_program.key(),
                token_2022::InitializeMint2 {
                    mint: mint_info.clone(),
                },
            ),
            KYC_MINT_DECIMALS,
            &config_key,
            Some(&config_key),
        )?;

        // 5. Record the config. The bump is cached because signing for the PDA
        //    (issuing, revoking) needs the canonical seeds back.
        let config = &mut ctx.accounts.kyc_config;
        config.authority = ctx.accounts.authority.key();
        config.kyc_mint = mint_info.key();
        config.bump = ctx.bumps.kyc_config;
        config.mint_bump = ctx.bumps.kyc_mint;

        msg!("KYC soulbound mint initialized: {}", mint_info.key());
        emit!(KycGateInitialized {
            kyc_mint: mint_info.key(),
            authority: config.authority,
        });

        Ok(())
    }

    /// Issues one soulbound attestation to an institution.
    ///
    /// Only the configured authority may call this (enforced by `has_one` on the
    /// config, before the handler runs). An institution holds exactly one token:
    /// issuing to a wallet that already holds one is refused, which is what keeps
    /// a later `revoke_kyc` a complete revocation rather than a decrement.
    pub fn issue_kyc(ctx: Context<IssueKyc>) -> Result<()> {
        require!(
            ctx.accounts.institution_kyc_account.amount == 0,
            ErrorCode::AlreadyApproved
        );

        let config = &ctx.accounts.kyc_config;
        let config_seeds: &[&[u8]] = &[KYC_CONFIG_SEED, &[config.bump]];

        token_2022::mint_to(
            CpiContext::new_with_signer(
                ctx.accounts.token_program.key(),
                token_2022::MintTo {
                    mint: ctx.accounts.kyc_mint.to_account_info(),
                    to: ctx.accounts.institution_kyc_account.to_account_info(),
                    authority: ctx.accounts.kyc_config.to_account_info(),
                },
                &[config_seeds],
            ),
            KYC_ATTESTATION_AMOUNT,
        )?;

        msg!(
            "KYC issued to institution {} (token account {})",
            ctx.accounts.institution_kyc_account.owner,
            ctx.accounts.institution_kyc_account.key()
        );
        emit!(KycIssued {
            kyc_mint: ctx.accounts.kyc_mint.key(),
            institution: ctx.accounts.institution_kyc_account.owner,
            token_account: ctx.accounts.institution_kyc_account.key(),
            amount: KYC_ATTESTATION_AMOUNT,
        });

        Ok(())
    }

    /// Revokes KYC by burning the attestation token.
    ///
    /// Token-2022 reserves burning to the account's owner, or to a permanent
    /// delegate — the mint authority cannot burn another wallet's tokens — so the
    /// mint carries the config PDA as its permanent delegate and this handler
    /// signs for it. The token account is left in place: it now simply holds
    /// nothing, and the next `verify_kyc` refuses the institution.
    pub fn revoke_kyc(ctx: Context<RevokeKyc>) -> Result<()> {
        require!(
            ctx.accounts.institution_kyc_account.amount >= KYC_ATTESTATION_AMOUNT,
            ErrorCode::NotKycApproved
        );

        let config = &ctx.accounts.kyc_config;
        let config_seeds: &[&[u8]] = &[KYC_CONFIG_SEED, &[config.bump]];

        token_2022::burn(
            CpiContext::new_with_signer(
                ctx.accounts.token_program.key(),
                token_2022::Burn {
                    mint: ctx.accounts.kyc_mint.to_account_info(),
                    from: ctx.accounts.institution_kyc_account.to_account_info(),
                    authority: ctx.accounts.kyc_config.to_account_info(),
                },
                &[config_seeds],
            ),
            KYC_ATTESTATION_AMOUNT,
        )?;

        msg!(
            "KYC revoked for institution {}",
            ctx.accounts.institution_kyc_account.owner
        );
        emit!(KycRevoked {
            kyc_mint: ctx.accounts.kyc_mint.key(),
            institution: ctx.accounts.institution_kyc_account.owner,
            token_account: ctx.accounts.institution_kyc_account.key(),
            amount: KYC_ATTESTATION_AMOUNT,
        });

        Ok(())
    }

    /// Issues attestations to a cohort in one transaction.
    ///
    /// `remaining_accounts` is the institutions' token accounts for the
    /// attestation mint. Each is validated exactly like the single-item
    /// instruction: the account must be owned by the KYC mint and live under the
    /// Token-2022 program the config names.
    ///
    /// The batch is **skip-and-report**: an account that already holds an
    /// attestation is skipped, not refused, so onboarding can be re-run after a
    /// partial failure without unwinding the institutions that already landed.
    /// Duplicates *within one call* are refused instead, because those are a
    /// caller bug (the same institution passed twice) rather than a re-run.
    ///
    /// Emits one [`KycIssued`] per attestation actually minted.
    pub fn issue_kyc_batch<'info>(ctx: Context<'info, IssueKycBatch<'info>>) -> Result<()> {
        let accounts = ctx.remaining_accounts;
        require!(!accounts.is_empty(), ErrorCode::EmptyBatch);
        require!(accounts.len() <= MAX_KYC_BATCH, ErrorCode::BatchTooLarge);
        require_no_duplicates(accounts)?;

        let config = &ctx.accounts.kyc_config;
        let config_seeds: &[&[u8]] = &[KYC_CONFIG_SEED, &[config.bump]];

        let mut issued: u32 = 0;
        let mut skipped: u32 = 0;
        for info in accounts.iter() {
            let attestation = checked_attestation(info, config, &ctx.accounts.token_program)?;
            if attestation.amount >= KYC_ATTESTATION_AMOUNT {
                skipped += 1;
                continue;
            }

            token_2022::mint_to(
                CpiContext::new_with_signer(
                    ctx.accounts.token_program.key(),
                    token_2022::MintTo {
                        mint: ctx.accounts.kyc_mint.to_account_info(),
                        to: info.clone(),
                        authority: ctx.accounts.kyc_config.to_account_info(),
                    },
                    &[config_seeds],
                ),
                KYC_ATTESTATION_AMOUNT,
            )?;

            emit!(KycIssued {
                kyc_mint: ctx.accounts.kyc_mint.key(),
                institution: attestation.owner,
                token_account: info.key(),
                amount: KYC_ATTESTATION_AMOUNT,
            });
            issued += 1;
        }

        msg!(
            "KYC batch issued {} attestation(s), skipped {}",
            issued,
            skipped
        );
        Ok(())
    }

    /// Revokes attestations from a cohort in one transaction (a sanctions sweep).
    ///
    /// The mirror of [`Self::issue_kyc_batch`]: `remaining_accounts` are the
    /// institutions' token accounts, an account that holds no attestation is
    /// skipped (already revoked, or never approved), and duplicates in one call
    /// are refused. Burned tokens leave the account in place, so the next
    /// `verify_kyc` refuses the institution exactly as the single-item path does.
    ///
    /// Emits one [`KycRevoked`] per attestation actually burned.
    pub fn revoke_kyc_batch<'info>(ctx: Context<'info, RevokeKycBatch<'info>>) -> Result<()> {
        let accounts = ctx.remaining_accounts;
        require!(!accounts.is_empty(), ErrorCode::EmptyBatch);
        require!(accounts.len() <= MAX_KYC_BATCH, ErrorCode::BatchTooLarge);
        require_no_duplicates(accounts)?;

        let config = &ctx.accounts.kyc_config;
        let config_seeds: &[&[u8]] = &[KYC_CONFIG_SEED, &[config.bump]];

        let mut revoked: u32 = 0;
        let mut skipped: u32 = 0;
        for info in accounts.iter() {
            let attestation = checked_attestation(info, config, &ctx.accounts.token_program)?;
            if attestation.amount < KYC_ATTESTATION_AMOUNT {
                skipped += 1;
                continue;
            }

            token_2022::burn(
                CpiContext::new_with_signer(
                    ctx.accounts.token_program.key(),
                    token_2022::Burn {
                        mint: ctx.accounts.kyc_mint.to_account_info(),
                        from: info.clone(),
                        authority: ctx.accounts.kyc_config.to_account_info(),
                    },
                    &[config_seeds],
                ),
                KYC_ATTESTATION_AMOUNT,
            )?;

            emit!(KycRevoked {
                kyc_mint: ctx.accounts.kyc_mint.key(),
                institution: attestation.owner,
                token_account: info.key(),
                amount: KYC_ATTESTATION_AMOUNT,
            });
            revoked += 1;
        }

        msg!(
            "KYC batch revoked {} attestation(s), skipped {}",
            revoked,
            skipped
        );
        Ok(())
    }

    /// The CPI entry point: called by a DEX pool before a swap.
    ///
    /// Read-only and permissionless — anyone may ask whether a wallet is
    /// approved. The wallet must be a signer, which is what stops a pool from
    /// clearing a trade with some *other* wallet's attestation.
    pub fn verify_kyc(ctx: Context<VerifyKyc>) -> Result<()> {
        let account = &ctx.accounts.user_kyc_account;
        check_attestation(
            account.amount,
            &account.mint,
            &ctx.accounts.kyc_config.kyc_mint,
            &account.owner,
            &ctx.accounts.user.key(),
        )
    }

    /// Starts a two-step rotation of the KYC authority, so the gate can move
    /// onto a new multisig (or a new vault) without a redeploy.
    ///
    /// The current authority signs the proposal; the incoming key is stored at
    /// `[b"pending-authority"]` with the slot it may accept from. The role does
    /// not move until that key calls `accept_authority`, so a wrong-but-valid
    /// address is recoverable with `cancel_authority_proposal`.
    ///
    /// The successor is taken as a plain key rather than a signer so a multisig
    /// vault PDA (which cannot sign a transaction) can be named; it signs only
    /// the `accept_authority` call, through its own governance flow. The default
    /// pubkey is refused. `delay_slots` is bounded by
    /// `program_governance::MAX_DELAY_SLOTS`.
    ///
    /// Nothing else changes: the mint's mint, freeze and permanent-delegate
    /// authorities stay the `KycConfig` PDA, so the incoming authority can only
    /// reach that power through `issue_kyc` / `revoke_kyc`, as the outgoing one
    /// did. Existing attestations are unaffected.
    pub fn propose_authority(
        ctx: Context<ProposeAuthority>,
        new_authority: Pubkey,
        delay_slots: u64,
    ) -> Result<()> {
        let config = &ctx.accounts.kyc_config;
        let caller = ctx.accounts.authority.key();
        let now = Clock::get()?.slot;

        let mut pending =
            stage_authority_proposal(config, &caller, &new_authority, delay_slots, now)?;
        pending.bump = ctx.bumps.pending_authority;
        ctx.accounts.pending_authority.set_inner(pending);

        emit!(AuthorityProposed {
            current: config.authority,
            pending: new_authority,
            effective_slot: ctx.accounts.pending_authority.effective_slot,
        });

        msg!(
            "KYC authority rotation proposed to {} (effective at slot {})",
            new_authority,
            ctx.accounts.pending_authority.effective_slot
        );
        Ok(())
    }

    /// Completes a pending KYC rotation. Only the incoming authority may accept,
    /// and only at or after the proposal's `effective_slot`.
    pub fn accept_authority(ctx: Context<AcceptAuthority>) -> Result<()> {
        let now = Clock::get()?.slot;
        let signer = ctx.accounts.authority.key();
        let config = &mut ctx.accounts.kyc_config;
        let pending = &ctx.accounts.pending_authority;
        let previous = config.authority;

        apply_authority_proposal(config, pending, &signer, now)?;

        emit!(AuthorityUpdated {
            previous,
            current: config.authority,
        });

        msg!(
            "KYC authority updated: {} -> {}",
            previous,
            config.authority
        );
        Ok(())
    }

    /// Cancels a pending rotation before it is accepted. Only the current
    /// authority can call this.
    pub fn cancel_authority_proposal(ctx: Context<CancelAuthorityProposal>) -> Result<()> {
        let config = &ctx.accounts.kyc_config;

        require_keys_eq!(
            config.authority,
            ctx.accounts.authority.key(),
            ErrorCode::Unauthorized
        );

        emit!(AuthorityProposalCancelled {
            pending: ctx.accounts.pending_authority.new_authority,
        });

        msg!(
            "KYC authority proposal for {} cancelled",
            ctx.accounts.pending_authority.new_authority
        );
        Ok(())
    }
}

/// Validates a `propose_authority` call and returns the pending account to
/// store. Pure so the rotation policy can be unit-tested without a validator.
fn stage_authority_proposal(
    config: &KycConfig,
    caller: &Pubkey,
    new_authority: &Pubkey,
    delay_slots: u64,
    now_slot: u64,
) -> Result<PendingAuthority> {
    require_keys_eq!(config.authority, *caller, ErrorCode::Unauthorized);
    require_keys_neq!(
        *new_authority,
        Pubkey::default(),
        ErrorCode::InvalidAuthority
    );
    require!(
        delay_slots <= program_governance::MAX_DELAY_SLOTS,
        ErrorCode::DelayTooLong
    );

    Ok(PendingAuthority {
        new_authority: *new_authority,
        effective_slot: program_governance::effective_slot(now_slot, delay_slots)
            .ok_or_else(|| error!(ErrorCode::DelayTooLong))?,
        bump: 0,
    })
}

/// Applies an accepted proposal: only the successor, only after the timelock.
fn apply_authority_proposal(
    config: &mut KycConfig,
    pending: &PendingAuthority,
    signer: &Pubkey,
    now_slot: u64,
) -> Result<()> {
    require_keys_eq!(pending.new_authority, *signer, ErrorCode::Unauthorized);
    require!(
        now_slot >= pending.effective_slot,
        ErrorCode::ProposalNotReady
    );

    config.authority = pending.new_authority;
    Ok(())
}

/// The whole of `verify_kyc`'s policy, as a pure function so it can be tested
/// without a validator: the account must belong to the KYC mint, belong to the
/// wallet being checked, and hold at least one attestation token.
fn check_attestation(
    amount: u64,
    account_mint: &Pubkey,
    expected_mint: &Pubkey,
    account_owner: &Pubkey,
    expected_owner: &Pubkey,
) -> Result<()> {
    require_keys_eq!(*account_mint, *expected_mint, ErrorCode::WrongMint);
    require_keys_eq!(*account_owner, *expected_owner, ErrorCode::WrongOwner);
    require!(amount >= KYC_ATTESTATION_AMOUNT, ErrorCode::NotKycApproved);
    Ok(())
}

// -----------------------------------------------------------------------
// EVENTS
// -----------------------------------------------------------------------

// Typed events (catalog: `docs/features.md` §5.5), emitted through
// `sol_log_data`. Attestation issuance and revocation are the compliance trail
// an indexer or export has to reconstruct, and the attestation token itself
// only ever holds `0` or `1` - it records no history. See `docs/features.md`
// for the catalog.

/// The soulbound attestation mint and its config were created.
#[event]
pub struct KycGateInitialized {
    pub kyc_mint: Pubkey,
    pub authority: Pubkey,
}

/// One attestation was issued to an institution.
#[event]
pub struct KycIssued {
    pub kyc_mint: Pubkey,
    /// The wallet that now holds an attestation.
    pub institution: Pubkey,
    /// Its token account for the attestation mint.
    pub token_account: Pubkey,
    pub amount: u64,
}

/// An attestation was burned, so the institution is no longer approved.
#[event]
pub struct KycRevoked {
    pub kyc_mint: Pubkey,
    pub institution: Pubkey,
    pub token_account: Pubkey,
    pub amount: u64,
}

/// A two-step KYC rotation was started; the role has not moved yet.
#[event]
pub struct AuthorityProposed {
    pub current: Pubkey,
    pub pending: Pubkey,
    pub effective_slot: u64,
}

/// A pending KYC rotation was cancelled by the current authority.
#[event]
pub struct AuthorityProposalCancelled {
    pub pending: Pubkey,
}

/// The KYC authority rotated. Existing attestations are unaffected.
#[event]
pub struct AuthorityUpdated {
    pub previous: Pubkey,
    pub current: Pubkey,
}

// -----------------------------------------------------------------------
// ACCOUNT STRUCTURES & CONTEXTS
// -----------------------------------------------------------------------

/// The one piece of state this program owns. The attestations themselves live in
/// the institutions' wallets.
#[account]
pub struct KycConfig {
    /// The only key allowed to issue or revoke an attestation. A multisig in
    /// production.
    pub authority: Pubkey,
    /// The soulbound attestation mint.
    pub kyc_mint: Pubkey,
    /// Cached bump of this PDA, needed to sign the issue/revoke CPIs.
    pub bump: u8,
    /// Cached bump of the mint PDA, so integrators can derive the mint address
    /// without a `findProgramAddress` search.
    pub mint_bump: u8,
}

impl KycConfig {
    pub const LEN: usize = 8 + 32 + 32 + 1 + 1;
}

/// The one in-flight authority rotation, at `[b"pending-authority"]`.
#[account]
#[derive(Debug)]
pub struct PendingAuthority {
    pub new_authority: Pubkey,
    pub effective_slot: u64,
    pub bump: u8,
}

impl PendingAuthority {
    pub const LEN: usize = 8 + program_governance::PENDING_AUTHORITY_BODY_LEN;
}

#[derive(Accounts)]
pub struct InitializeKycMint<'info> {
    #[account(
        init,
        payer = authority,
        space = KycConfig::LEN,
        seeds = [KYC_CONFIG_SEED],
        bump
    )]
    pub kyc_config: Account<'info, KycConfig>,

    /// The attestation mint. Created here by CPI to the system program, sized for
    /// the `NonTransferable` extension and owned by Token-2022, so its bytes are
    /// never laid out or read by this program.
    /// CHECK: the address is pinned by the `KYC_MINT_SEED` PDA seeds, and the
    /// account is created and initialized by the CPIs in the handler.
    #[account(mut, seeds = [KYC_MINT_SEED], bump)]
    pub kyc_mint: UncheckedAccount<'info>,

    /// Payer, and the authority recorded in the config.
    #[account(mut)]
    pub authority: Signer<'info>,

    /// This program's `ProgramData` account, which carries the upgrade
    /// authority that is allowed to initialize.
    /// CHECK: address and owner are pinned to this program's `ProgramData` PDA
    /// under the upgradeable loader, and the signer is matched against the
    /// authority it records, by `require_upgrade_authority`.
    pub program_data: UncheckedAccount<'info>,

    pub token_program: Program<'info, Token2022>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct IssueKyc<'info> {
    #[account(
        seeds = [KYC_CONFIG_SEED],
        bump = kyc_config.bump,
        has_one = authority @ ErrorCode::Unauthorized,
    )]
    pub kyc_config: Account<'info, KycConfig>,

    #[account(mut, address = kyc_config.kyc_mint @ ErrorCode::WrongMint)]
    pub kyc_mint: InterfaceAccount<'info, Mint>,

    /// The institution's token account for the attestation mint. Token-2022
    /// accounts are required — a legacy token account cannot hold this mint.
    #[account(
        mut,
        constraint = institution_kyc_account.mint == kyc_config.kyc_mint @ ErrorCode::WrongMint,
    )]
    pub institution_kyc_account: InterfaceAccount<'info, TokenAccount>,

    /// The authority recorded in the config; it signs, it does not pay.
    pub authority: Signer<'info>,

    pub token_program: Program<'info, Token2022>,
}

#[derive(Accounts)]
pub struct RevokeKyc<'info> {
    #[account(
        seeds = [KYC_CONFIG_SEED],
        bump = kyc_config.bump,
        has_one = authority @ ErrorCode::Unauthorized,
    )]
    pub kyc_config: Account<'info, KycConfig>,

    #[account(mut, address = kyc_config.kyc_mint @ ErrorCode::WrongMint)]
    pub kyc_mint: InterfaceAccount<'info, Mint>,

    #[account(
        mut,
        constraint = institution_kyc_account.mint == kyc_config.kyc_mint @ ErrorCode::WrongMint,
    )]
    pub institution_kyc_account: InterfaceAccount<'info, TokenAccount>,

    /// The authority recorded in the config; it signs, it does not pay.
    pub authority: Signer<'info>,

    pub token_program: Program<'info, Token2022>,
}

/// One batch of attestations to mint. The institutions' token accounts arrive as
/// remaining accounts; everything that does not vary per item (the config, the
/// attestation mint, the token program) is here.
#[derive(Accounts)]
pub struct IssueKycBatch<'info> {
    #[account(
        seeds = [KYC_CONFIG_SEED],
        bump = kyc_config.bump,
        has_one = authority @ ErrorCode::Unauthorized,
    )]
    pub kyc_config: Account<'info, KycConfig>,

    #[account(mut, address = kyc_config.kyc_mint @ ErrorCode::WrongMint)]
    pub kyc_mint: InterfaceAccount<'info, Mint>,

    /// The authority recorded in the config; it signs, it does not pay.
    pub authority: Signer<'info>,

    pub token_program: Program<'info, Token2022>,
}

/// One batch of attestations to burn. Same shape as [`IssueKycBatch`].
#[derive(Accounts)]
pub struct RevokeKycBatch<'info> {
    #[account(
        seeds = [KYC_CONFIG_SEED],
        bump = kyc_config.bump,
        has_one = authority @ ErrorCode::Unauthorized,
    )]
    pub kyc_config: Account<'info, KycConfig>,

    #[account(mut, address = kyc_config.kyc_mint @ ErrorCode::WrongMint)]
    pub kyc_mint: InterfaceAccount<'info, Mint>,

    /// The authority recorded in the config; it signs, it does not pay.
    pub authority: Signer<'info>,

    pub token_program: Program<'info, Token2022>,
}

#[derive(Accounts)]
pub struct ProposeAuthority<'info> {
    #[account(
        seeds = [KYC_CONFIG_SEED],
        bump = kyc_config.bump,
        has_one = authority @ ErrorCode::Unauthorized,
    )]
    pub kyc_config: Account<'info, KycConfig>,

    /// The current authority; it pays the pending PDA's rent.
    #[account(mut)]
    pub authority: Signer<'info>,

    #[account(
        init,
        payer = authority,
        space = PendingAuthority::LEN,
        seeds = [program_governance::PENDING_AUTHORITY_SEED],
        bump
    )]
    pub pending_authority: Account<'info, PendingAuthority>,

    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct AcceptAuthority<'info> {
    #[account(mut, seeds = [KYC_CONFIG_SEED], bump = kyc_config.bump)]
    pub kyc_config: Account<'info, KycConfig>,

    /// Closed on acceptance; the successor receives the rent.
    #[account(
        mut,
        close = authority,
        seeds = [program_governance::PENDING_AUTHORITY_SEED],
        bump = pending_authority.bump
    )]
    pub pending_authority: Account<'info, PendingAuthority>,

    /// Must be the pending successor.
    #[account(mut)]
    pub authority: Signer<'info>,
}

#[derive(Accounts)]
pub struct CancelAuthorityProposal<'info> {
    #[account(
        seeds = [KYC_CONFIG_SEED],
        bump = kyc_config.bump,
        has_one = authority @ ErrorCode::Unauthorized,
    )]
    pub kyc_config: Account<'info, KycConfig>,

    /// Receives the closed proposal's rent.
    #[account(mut)]
    pub authority: Signer<'info>,

    #[account(
        mut,
        close = authority,
        seeds = [program_governance::PENDING_AUTHORITY_SEED],
        bump = pending_authority.bump
    )]
    pub pending_authority: Account<'info, PendingAuthority>,
}

/// Context for a DEX pool calling `verify_kyc`. Read-only, and the trader is
/// required to be a signer.
#[derive(Accounts)]
pub struct VerifyKyc<'info> {
    #[account(seeds = [KYC_CONFIG_SEED], bump = kyc_config.bump)]
    pub kyc_config: Account<'info, KycConfig>,

    /// The wallet whose swap is being checked.
    pub user: Signer<'info>,

    /// That wallet's token account for the attestation mint.
    pub user_kyc_account: InterfaceAccount<'info, TokenAccount>,
}

#[error_code]
pub enum ErrorCode {
    #[msg("Unauthorized to issue or revoke KYC")]
    Unauthorized,
    #[msg("User is not KYC approved")]
    NotKycApproved,
    #[msg("Token account does not belong to the KYC mint")]
    WrongMint,
    #[msg("Token account does not belong to the user")]
    WrongOwner,
    #[msg("Institution already holds a KYC attestation")]
    AlreadyApproved,
    #[msg("The new authority cannot be the default pubkey")]
    InvalidAuthority,
    #[msg("Only the program's upgrade authority may initialize the KYC gate")]
    UnauthorizedInitializer,
    #[msg("A KYC batch must carry at least one attestation account")]
    EmptyBatch,
    #[msg("A KYC batch may carry at most 20 attestation accounts")]
    BatchTooLarge,
    #[msg("The same attestation account appears twice in one batch")]
    DuplicateInBatch,
    #[msg("The attestation funder must be the KYC mint's Token-2022 program")]
    WrongTokenProgram,
    #[msg("The authority rotation delay is longer than the program allows")]
    DelayTooLong,
    #[msg("The authority proposal's timelock has not elapsed yet")]
    ProposalNotReady,
    #[msg("The KYC mint could not be created at its address")]
    MintNotCreatable,
}

/// Parses one remaining account as an attestation account, checking the three
/// things the single-item context checks: it is a token account, it is owned by
/// the configured KYC mint, and it lives under the configured token program.
/// Returns it parsed so the caller can read `owner`/`amount` without re-parsing.
fn checked_attestation<'info>(
    info: &'info AccountInfo<'info>,
    config: &KycConfig,
    token_program: &Program<'info, Token2022>,
) -> Result<InterfaceAccount<'info, TokenAccount>> {
    require_keys_eq!(
        *info.owner,
        token_program.key(),
        ErrorCode::WrongTokenProgram
    );
    let account = InterfaceAccount::<TokenAccount>::try_from(info)?;
    require_keys_eq!(account.mint, config.kyc_mint, ErrorCode::WrongMint);
    Ok(account)
}

/// Rejects the same attestation account appearing twice: the second mint would
/// fail the `AlreadyApproved` invariant anyway, but only after the first one's
/// CPI, and a batch that half-applies is worse than one that is refused.
fn require_no_duplicates(accounts: &[AccountInfo]) -> Result<()> {
    for (index, account) in accounts.iter().enumerate() {
        require!(
            !accounts[..index]
                .iter()
                .any(|earlier| earlier.key() == account.key()),
            ErrorCode::DuplicateInBatch
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anchor_lang::AccountSerialize;

    fn key(n: u8) -> Pubkey {
        Pubkey::new_from_array([n; 32])
    }

    /// The names all the checks report, so a rejection is explained rather than
    /// merely refused.
    fn rejection(
        amount: u64,
        account_mint: Pubkey,
        account_owner: Pubkey,
        expected_mint: Pubkey,
        expected_owner: Pubkey,
    ) -> String {
        format!(
            "{:?}",
            check_attestation(
                amount,
                &account_mint,
                &expected_mint,
                &account_owner,
                &expected_owner
            )
            .unwrap_err()
        )
    }

    #[test]
    fn an_attestation_verifies_for_the_matching_mint_and_owner() {
        let mint = key(1);
        let trader = key(2);
        // Exactly one token, and more than one, both count as approved.
        assert!(check_attestation(1, &mint, &mint, &trader, &trader).is_ok());
        assert!(check_attestation(7, &mint, &mint, &trader, &trader).is_ok());
    }

    #[test]
    fn an_empty_account_is_not_an_attestation() {
        let mint = key(1);
        let trader = key(2);
        let error = rejection(0, mint, trader, mint, trader);
        assert!(error.contains("NotKycApproved"), "{error}");
    }

    #[test]
    fn another_mints_account_is_refused() {
        let mint = key(1);
        let trader = key(2);
        // A wallet's account for some other token can never stand in.
        let error = rejection(1, key(9), trader, mint, trader);
        assert!(error.contains("WrongMint"), "{error}");
    }

    #[test]
    fn another_wallets_attestation_is_refused() {
        let mint = key(1);
        let trader = key(2);
        // Holding an attestation is not the check: holding *this wallet's* is.
        let error = rejection(1, mint, key(9), mint, trader);
        assert!(error.contains("WrongOwner"), "{error}");
    }

    #[test]
    fn the_attestation_mint_is_sized_for_its_extensions() {
        // The token program pads the account to the base-*account* length with
        // the account-type byte (166), then one TLV per extension: 4 bytes for the
        // zero-length NonTransferable, 4 + a 32-byte pubkey for the permanent
        // delegate. `process_initialize_mint` rejects any other length.
        let space = ExtensionType::try_calculate_account_len::<SplMint>(&MINT_EXTENSIONS).unwrap();
        assert_eq!(space, 206);
    }

    #[test]
    fn the_config_account_has_room_for_everything_it_serializes() {
        let config = KycConfig {
            authority: key(1),
            kyc_mint: key(2),
            bump: 254,
            mint_bump: 255,
        };
        let mut buffer = Vec::new();
        config.try_serialize(&mut buffer).unwrap();
        assert_eq!(
            buffer.len(),
            KycConfig::LEN,
            "LEN must cover the discriminator plus every field"
        );
    }
}
