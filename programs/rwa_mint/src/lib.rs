//! # RWA Mint Program
//!
//! Creates Token-2022 mints with all required extensions for RWA tokens:
//! - TransferHook:      Points to our whitelist enforcement program
//! - MetadataPointer:   Points to on-chain metadata (ISIN/CUSIP/NAV URI)
//! - TokenMetadata:     Embedded metadata (name/symbol/uri)
//! - TransferFee:       Captures maker/taker fees at the token layer
//! - PermanentDelegate: Enables regulatory seizure by the issuer's delegate
//!
//! The mint account is created manually (not via Anchor `init`) because
//! Token-2022 extension sizes are dynamic and must be calculated first.
//!
//! ## Program-controlled authorities (A-1)
//!
//! The **transfer-hook authority**, the **metadata-pointer authority** and the
//! **metadata update authority** are the per-mint PDA
//! `[b"rwa-authority", mint]`, not the issuer. The PDA has no private key and
//! this program exposes no instruction that signs a metadata update, so the
//! metadata is immutable and the issuer cannot point the hook at a different
//! program by itself. A hook change is a two-step, timelocked action gated on
//! this program's **upgrade authority** (`propose_transfer_hook` →
//! `accept_transfer_hook`), which keeps a compromised issuer key from silently
//! disabling the whitelist.
//!
//! The mint, freeze, permanent-delegate and transfer-fee authorities still
//! belong to the issuer-controlled keys passed at creation. That is the
//! documented residual trust model: the program does not take away an issuer's
//! ability to mint, freeze or seize its own asset.

use anchor_lang::prelude::*;
use anchor_lang::solana_program::instruction::AccountMeta;
use anchor_lang::solana_program::program::{invoke, invoke_signed};
use anchor_lang::system_program::{create_account, CreateAccount};

use anchor_spl::token_2022::{
    spl_token_2022::{
        extension::{metadata_pointer, transfer_fee, transfer_hook, ExtensionType},
        instruction as token_instruction,
        state::Mint as SplMint,
    },
    Token2022,
};
use anchor_spl::token_interface::{
    spl_token_metadata_interface::{instruction as metadata_instruction, state::TokenMetadata},
    Mint, TokenAccount,
};

declare_id!("5GbeJh4sySASsdH2zRdFX85LuXnu5y3rBkqhVi76Lzho");

/// Seed of the per-mint authority PDA. It is the mint's transfer-hook
/// authority, metadata-pointer authority and metadata update authority, so
/// none of those can be changed by a key that does not go through this
/// program's governance path.
pub const RWA_AUTHORITY_SEED: &[u8] = b"rwa-authority";

/// Seed of the pending transfer-hook change, at
/// `[b"rwa-hook-proposal", mint]`.
pub const HOOK_PROPOSAL_SEED: &[u8] = b"rwa-hook-proposal";

/// The most destinations one `mint_to_batch` call may credit. Each item is one
/// token CPI plus one event, so 20 fits the default 200k CU budget - the same
/// ceiling the KYC batches use.
pub const MAX_MINT_BATCH: usize = 20;

#[program]
pub mod rwa_mint {
    use super::*;

    /// Creates a new RWA token with all required Token-2022 extensions.
    pub fn create_rwa_mint(ctx: Context<CreateRwaMint>, params: RwaMintParams) -> Result<()> {
        let mint_info = ctx.accounts.mint.to_account_info();
        let payer_info = ctx.accounts.authority.to_account_info();
        let token_program_info = ctx.accounts.token_program.to_account_info();

        // ---------------------------------------------------------------
        // 1. Calculate required space for all extensions
        //
        //    This is the fixed extensions *and* the metadata entry. The token
        //    program writes the metadata in step 5 by reallocating the mint, so
        //    the account has to be both large enough and rent-exempt for the
        //    final size up front - `try_calculate_account_len` alone is the
        //    extensions only.
        // ---------------------------------------------------------------
        let final_space = mint_space(&params.metadata)?;
        let lamports = Rent::get()?.minimum_balance(final_space);
        // The data length the account is *created* with, which is the extensions
        // only: `InitializeMint2` (step 4) rejects any account whose length is
        // not exactly `try_calculate_account_len(initialized extensions)`, so the
        // metadata entry can only be added by the reallocating CPI in step 5.
        let create_space = ExtensionType::try_calculate_account_len::<SplMint>(&MINT_EXTENSIONS)?;

        // ---------------------------------------------------------------
        // 2. Create the mint account, already rent-exempt for its final size
        //    (The mint must be a signer, which it is in the accounts struct.)
        // ---------------------------------------------------------------
        create_account(
            CpiContext::new(
                ctx.accounts.system_program.key(),
                CreateAccount {
                    from: payer_info.clone(),
                    to: mint_info.clone(),
                },
            ),
            lamports,
            create_space as u64,
            ctx.accounts.token_program.key,
        )?;

        // ---------------------------------------------------------------
        // 3. Initialize each extension BEFORE the base mint.
        //    Order matters: Token-2022 requires extensions to be set up
        //    before the base mint is initialized.
        // ---------------------------------------------------------------

        // 3a. TransferHook extension
        let hook_ix = transfer_hook::instruction::initialize(
            ctx.accounts.token_program.key,
            &mint_info.key(),
            Some(ctx.accounts.rwa_authority.key()), // program-controlled hook authority
            Some(params.transfer_hook_program),     // hook program id
        )?;
        invoke(&hook_ix, &[mint_info.clone(), token_program_info.clone()])?;

        // 3b. MetadataPointer extension (points to the mint itself)
        let metadata_pointer_ix = metadata_pointer::instruction::initialize(
            ctx.accounts.token_program.key,
            &mint_info.key(),
            Some(ctx.accounts.rwa_authority.key()), // program-controlled pointer authority
            Some(mint_info.key()),                  // metadata address = mint
        )?;
        invoke(
            &metadata_pointer_ix,
            &[mint_info.clone(), token_program_info.clone()],
        )?;

        // 3c. PermanentDelegate extension
        let permanent_delegate_ix = token_instruction::initialize_permanent_delegate(
            ctx.accounts.token_program.key,
            &mint_info.key(),
            &params.delegate,
        )?;
        invoke(
            &permanent_delegate_ix,
            &[mint_info.clone(), token_program_info.clone()],
        )?;

        // 3d. TransferFeeConfig extension (initial fee: 0 bps, 0 max)
        let transfer_fee_ix = transfer_fee::instruction::initialize_transfer_fee_config(
            &ctx.accounts.token_program.key(),
            &mint_info.key(),
            Some(&params.fee_authority.key()), // config authority
            Some(&params.fee_authority.key()), // withdraw withheld authority
            0,                                 // transfer_fee_basis_points
            0,                                 // maximum_fee
        )?;
        invoke(
            &transfer_fee_ix,
            &[mint_info.clone(), token_program_info.clone()],
        )?;

        // ---------------------------------------------------------------
        // 4. Initialize the base mint (must come AFTER extensions)
        // ---------------------------------------------------------------
        let init_mint_ix = token_instruction::initialize_mint2(
            ctx.accounts.token_program.key,
            &mint_info.key(),
            &ctx.accounts.authority.key(),
            Some(&ctx.accounts.authority.key()),
            params.decimals,
        )?;
        invoke(
            &init_mint_ix,
            &[mint_info.clone(), token_program_info.clone()],
        )?;

        // ---------------------------------------------------------------
        // 5. Initialize on-chain token metadata (name, symbol, URI)
        // ---------------------------------------------------------------
        let metadata_init_ix = metadata_instruction::initialize(
            &ctx.accounts.token_program.key(),
            &mint_info.key(),                  // metadata account (== mint)
            &ctx.accounts.rwa_authority.key(), // update authority (PDA)
            &mint_info.key(),                  // mint
            &ctx.accounts.authority.key(),     // mint authority
            params.metadata.name.clone(),
            params.metadata.symbol.clone(),
            params.metadata.uri.clone(),
        );
        invoke(
            &metadata_init_ix,
            &[
                mint_info.clone(),                            // metadata account
                ctx.accounts.rwa_authority.to_account_info(), // update authority
                mint_info.clone(),                            // mint
                ctx.accounts.authority.to_account_info(),     // mint authority
            ],
        )?;

        msg!("RWA Mint created: {}", mint_info.key());
        emit!(MintCreated {
            mint: mint_info.key(),
            authority: ctx.accounts.authority.key(),
            rwa_authority: ctx.accounts.rwa_authority.key(),
            decimals: params.decimals,
            transfer_hook_program: params.transfer_hook_program,
            delegate: params.delegate,
            fee_authority: params.fee_authority,
            name: params.metadata.name.clone(),
            symbol: params.metadata.symbol.clone(),
        });

        Ok(())
    }

    /// Proposes a new transfer-hook program for one mint. Only this program's
    /// **upgrade authority** may call it, and the change does not take effect
    /// until `accept_transfer_hook` runs at or after `effective_slot`.
    ///
    /// This is the governed path for the one authority that is otherwise
    /// program-controlled: a hook upgrade should be visible for a delay rather
    /// than instant, and it should not be reachable with an issuer key.
    pub fn propose_transfer_hook(
        ctx: Context<ProposeTransferHook>,
        new_program: Pubkey,
        delay_slots: u64,
    ) -> Result<()> {
        require_hook_governance(&ctx.accounts.program_data, &ctx.accounts.authority.key())?;
        require_keys_neq!(
            new_program,
            Pubkey::default(),
            ErrorCode::InvalidTransferHookProgram
        );
        require_keys_neq!(
            new_program,
            ctx.accounts.token_program.key(),
            ErrorCode::InvalidTransferHookProgram
        );
        let now = Clock::get()?.slot;
        let effective_slot = stage_hook_proposal(delay_slots, now)?;

        let proposal = &mut ctx.accounts.proposal;
        proposal.mint = ctx.accounts.mint.key();
        proposal.new_program = new_program;
        proposal.effective_slot = effective_slot;
        proposal.bump = ctx.bumps.proposal;

        emit!(TransferHookProposed {
            mint: proposal.mint,
            new_program,
            effective_slot,
        });

        msg!(
            "Transfer hook change proposed for {}: {} at slot {}",
            proposal.mint,
            new_program,
            effective_slot
        );
        Ok(())
    }

    /// Applies a pending transfer-hook change. Only the upgrade authority may
    /// call it, only after the proposal's delay, and only the mint the proposal
    /// was created for (the PDA seeds bind the two).
    pub fn accept_transfer_hook(ctx: Context<AcceptTransferHook>) -> Result<()> {
        require_hook_governance(&ctx.accounts.program_data, &ctx.accounts.authority.key())?;

        let now = Clock::get()?.slot;
        let proposal = &ctx.accounts.proposal;
        require!(now >= proposal.effective_slot, ErrorCode::ProposalNotReady);

        let mint_key = ctx.accounts.mint.key();
        require_keys_eq!(proposal.mint, mint_key, ErrorCode::HookProposalMintMismatch);

        let bump = [ctx.bumps.rwa_authority];
        let signer_seeds: &[&[&[u8]]] = &[&[RWA_AUTHORITY_SEED, mint_key.as_ref(), &bump]];

        let update_ix = transfer_hook::instruction::update(
            ctx.accounts.token_program.key,
            &mint_key,
            &ctx.accounts.rwa_authority.key(),
            &[],
            Some(proposal.new_program),
        )?;
        invoke_signed(
            &update_ix,
            &[
                ctx.accounts.mint.to_account_info(),
                ctx.accounts.rwa_authority.to_account_info(),
                ctx.accounts.token_program.to_account_info(),
            ],
            signer_seeds,
        )?;

        emit!(TransferHookUpdated {
            mint: mint_key,
            new_program: proposal.new_program,
        });

        msg!(
            "Transfer hook for {} updated to {}",
            mint_key,
            proposal.new_program
        );
        Ok(())
    }

    /// Cancels a pending transfer-hook change and returns its rent to the
    /// upgrade authority. This is the escape hatch for a wrong proposal.
    pub fn cancel_transfer_hook(ctx: Context<CancelTransferHook>) -> Result<()> {
        require_hook_governance(&ctx.accounts.program_data, &ctx.accounts.authority.key())?;

        emit!(TransferHookProposalCancelled {
            mint: ctx.accounts.proposal.mint,
        });

        msg!(
            "Transfer hook change cancelled for {}",
            ctx.accounts.proposal.mint
        );
        Ok(())
    }

    /// Mints RWA tokens to an approved institution.
    /// Only the mint authority (multisig) can call this.
    pub fn mint_to(ctx: Context<MintTo>, amount: u64) -> Result<()> {
        let cpi_accounts = anchor_spl::token_2022::MintTo {
            mint: ctx.accounts.mint.to_account_info(),
            to: ctx.accounts.destination.to_account_info(),
            authority: ctx.accounts.authority.to_account_info(),
        };
        let cpi_ctx = CpiContext::new(ctx.accounts.token_program.key(), cpi_accounts);

        anchor_spl::token_2022::mint_to(cpi_ctx, amount)?;

        emit!(TokensMinted {
            mint: ctx.accounts.mint.key(),
            authority: ctx.accounts.authority.key(),
            recipient: ctx.accounts.destination.owner,
            amount,
        });

        msg!(
            "Minted {} RWA tokens to {}",
            amount,
            ctx.accounts.destination.owner
        );
        Ok(())
    }

    /// Mints RWA tokens to many approved institutions in one transaction
    /// (coupon payments, redemptions, allocations).
    ///
    /// `amounts[i]` is credited to `remaining_accounts[i]`, which must be that
    /// recipient's token account for **this** mint. Each destination is
    /// validated before the first CPI: it must be owned by the token program the
    /// mint was created under, carry the same mint, and be writable. Duplicate
    /// destinations are refused as a caller bug (the same account passed twice),
    /// and the batch is capped at `MAX_MINT_BATCH`.
    ///
    /// All-or-nothing: unlike the KYC batches there is no "already in the target
    /// state" to skip, so one bad amount or account refuses the whole call and
    /// no mint happens.
    ///
    /// Emits one [`TokensMinted`] per destination.
    pub fn mint_to_batch<'info>(
        ctx: Context<'info, MintToBatch<'info>>,
        amounts: Vec<u64>,
    ) -> Result<()> {
        let destinations = ctx.remaining_accounts;
        require!(!amounts.is_empty(), ErrorCode::EmptyBatch);
        require!(amounts.len() <= MAX_MINT_BATCH, ErrorCode::BatchTooLarge);
        require!(
            destinations.len() == amounts.len(),
            ErrorCode::BatchAccountsMismatch
        );

        let mint_key = ctx.accounts.mint.key();
        let token_program_key = ctx.accounts.token_program.key();

        // Validate the whole batch first so a bad item cannot leave the earlier
        // ones minted: the CPIs below only start once every entry is known good.
        for (index, info) in destinations.iter().enumerate() {
            require!(amounts[index] > 0, ErrorCode::ZeroAmount);
            require!(info.is_writable, ErrorCode::DestinationNotWritable);
            require_keys_eq!(*info.owner, token_program_key, ErrorCode::WrongTokenProgram);

            let destination = InterfaceAccount::<TokenAccount>::try_from(info)?;
            require_keys_eq!(destination.mint, mint_key, ErrorCode::WrongMint);

            require!(
                !destinations[..index]
                    .iter()
                    .any(|earlier| earlier.key() == info.key()),
                ErrorCode::DuplicateInBatch
            );
        }

        for (index, info) in destinations.iter().enumerate() {
            let amount = amounts[index];
            let destination = InterfaceAccount::<TokenAccount>::try_from(info)?;

            anchor_spl::token_2022::mint_to(
                CpiContext::new(
                    ctx.accounts.token_program.key(),
                    anchor_spl::token_2022::MintTo {
                        mint: ctx.accounts.mint.to_account_info(),
                        to: info.clone(),
                        authority: ctx.accounts.authority.to_account_info(),
                    },
                ),
                amount,
            )?;

            emit!(TokensMinted {
                mint: mint_key,
                authority: ctx.accounts.authority.key(),
                recipient: destination.owner,
                amount,
            });
        }

        msg!("Minted to {} destinations in one batch", destinations.len());
        Ok(())
    }

    /// Transfers RWA tokens. The Transfer Hook is automatically invoked by
    /// Token-2022, and it whitelists **both** sides of the transfer.
    ///
    /// The hook's proofs are accounts, not instruction data: Token-2022 builds
    /// the hook's data itself (`[discriminator][amount]`) and forwards no
    /// trailing bytes from a transfer, so appending proofs to the
    /// `transfer_checked` payload is rejected outright (`InvalidInstructionData`
    /// - the token program requires an exact data length). What this instruction
    /// has to do instead is forward the accounts the transfer's hook needs, in
    /// `remaining_accounts`:
    ///
    ///   1. the mint's `extra-account-metas` PDA,
    ///   2. the sender's whitelist entry (`transfer_hook` PDA `[b"whitelist",
    ///      source.owner]`),
    ///   3. the recipient's whitelist entry,
    ///   4. the `transfer_hook` config PDA.
    ///
    /// Token-2022 re-derives 2 and 3 from each token account's own `owner` field,
    /// so a caller cannot substitute entries for wallets that are not the ones
    /// actually sending and receiving.
    pub fn transfer<'info>(ctx: Context<'info, Transfer<'info>>, amount: u64) -> Result<()> {
        // 1. The standard transfer_checked instruction. Its *data* stays
        //    untouched - Token-2022 builds the hook's own data and requires an
        //    exact length - but the hook's accounts have to be appended to its
        //    **account list**, because Token-2022 only sees the accounts the
        //    instruction carries: one left in `remaining_accounts` alone is
        //    invisible to it, and the hook CPI then fails as "Unknown program"
        //    (the callee program account has to be in the list too).
        let mut transfer_ix = token_instruction::transfer_checked(
            &ctx.accounts.token_program.key(),
            &ctx.accounts.source.key(),
            &ctx.accounts.mint.key(),
            &ctx.accounts.destination.key(),
            &ctx.accounts.authority.key(),
            &[],
            amount,
            ctx.accounts.mint.decimals,
        )?;
        transfer_ix
            .accounts
            .extend(ctx.remaining_accounts.iter().map(|account| {
                if account.is_writable {
                    AccountMeta::new(*account.key, false)
                } else {
                    AccountMeta::new_readonly(*account.key, false)
                }
            }));

        // 2. Collect accounts: the four standard token accounts, then the hook
        //    accounts listed above.
        let mut account_infos = vec![
            ctx.accounts.source.to_account_info(),
            ctx.accounts.mint.to_account_info(),
            ctx.accounts.destination.to_account_info(),
            ctx.accounts.authority.to_account_info(),
        ];
        for acc in ctx.remaining_accounts.iter() {
            account_infos.push(acc.clone());
        }

        invoke(&transfer_ix, &account_infos)?;

        emit!(TokensTransferred {
            mint: ctx.accounts.mint.key(),
            source: ctx.accounts.source.key(),
            destination: ctx.accounts.destination.key(),
            authority: ctx.accounts.authority.key(),
            amount,
        });

        msg!("Transferred {} RWA tokens", amount);
        Ok(())
    }

    /// Updates the transfer fee (only fee authority can call this).
    pub fn update_transfer_fee(
        ctx: Context<UpdateTransferFee>,
        new_fee_basis_points: u16,
        new_maximum_fee: u64,
    ) -> Result<()> {
        let ix = transfer_fee::instruction::set_transfer_fee(
            ctx.accounts.token_program.key,
            &ctx.accounts.mint.key(),
            &ctx.accounts.authority.key(),
            &[], // no multisig co-signers
            new_fee_basis_points,
            new_maximum_fee,
        )?;

        invoke(
            &ix,
            &[
                ctx.accounts.mint.to_account_info(),
                ctx.accounts.authority.to_account_info(),
                ctx.accounts.token_program.to_account_info(),
            ],
        )?;

        msg!(
            "Transfer fee updated: {} bps, max {}",
            new_fee_basis_points,
            new_maximum_fee
        );
        emit!(TransferFeeUpdated {
            mint: ctx.accounts.mint.key(),
            fee_basis_points: new_fee_basis_points,
            maximum_fee: new_maximum_fee,
        });

        Ok(())
    }
}

// -----------------------------------------------------------------------
// EVENTS
// -----------------------------------------------------------------------

// Typed events (catalog: `docs/features.md` §5.5), emitted through
// `sol_log_data`. They describe the issuance lifecycle so an indexer does not
// have to decode Token-2022 mint state to know what was issued. See
// `docs/features.md` for the catalog.

/// A Token-2022 RWA mint was created. The name and symbol are repeated here
/// because the metadata entry lives inside the mint and reading it costs an
/// account fetch per issuance.
#[event]
pub struct MintCreated {
    pub mint: Pubkey,
    pub authority: Pubkey,
    /// The per-mint PDA that holds the hook, metadata-pointer and metadata
    /// update authorities.
    pub rwa_authority: Pubkey,
    pub decimals: u8,
    pub transfer_hook_program: Pubkey,
    pub delegate: Pubkey,
    pub fee_authority: Pubkey,
    pub name: String,
    pub symbol: String,
}

/// Tokens were minted to an approved institution.
#[event]
pub struct TokensMinted {
    pub mint: Pubkey,
    pub authority: Pubkey,
    pub recipient: Pubkey,
    pub amount: u64,
}

/// Tokens moved between two token accounts, with the whitelist hook applied by
/// Token-2022.
#[event]
pub struct TokensTransferred {
    pub mint: Pubkey,
    pub source: Pubkey,
    pub destination: Pubkey,
    pub authority: Pubkey,
    pub amount: u64,
}

/// The mint's Token-2022 transfer fee was changed.
#[event]
pub struct TransferFeeUpdated {
    pub mint: Pubkey,
    pub fee_basis_points: u16,
    pub maximum_fee: u64,
}

/// A timelocked transfer-hook change was proposed.
#[event]
pub struct TransferHookProposed {
    pub mint: Pubkey,
    pub new_program: Pubkey,
    pub effective_slot: u64,
}

/// A mint's transfer-hook program changed, after the proposal's delay.
#[event]
pub struct TransferHookUpdated {
    pub mint: Pubkey,
    pub new_program: Pubkey,
}

/// A pending transfer-hook change was cancelled.
#[event]
pub struct TransferHookProposalCancelled {
    pub mint: Pubkey,
}

// -----------------------------------------------------------------------
// PARAMETERS
// -----------------------------------------------------------------------

#[derive(AnchorSerialize, AnchorDeserialize, Clone)]
pub struct RwaMintParams {
    pub decimals: u8,
    pub transfer_hook_program: Pubkey,
    pub delegate: Pubkey,
    pub fee_authority: Pubkey,
    pub metadata: TokenMetadataParams,
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone)]
pub struct TokenMetadataParams {
    pub name: String,
    pub symbol: String,
    pub uri: String, // Points to off-chain ISIN/CUSIP/NAV data
}

// -----------------------------------------------------------------------
// ACCOUNT CONTEXTS
// -----------------------------------------------------------------------

#[derive(Accounts)]
pub struct CreateRwaMint<'info> {
    /// The mint account — created manually with dynamic size.
    /// It must be a signer so the System Program can create it.
    #[account(mut)]
    pub mint: Signer<'info>,

    /// Payer + mint authority + freeze authority.
    #[account(mut)]
    pub authority: Signer<'info>,

    /// The per-mint authority PDA. It is the mint's transfer-hook authority,
    /// metadata-pointer authority and metadata update authority; no key can
    /// sign for it, and this program has no metadata-update instruction.
    /// CHECK: derived from `[RWA_AUTHORITY_SEED, mint]`; holds no data and may
    /// not exist yet.
    #[account(seeds = [RWA_AUTHORITY_SEED, mint.key().as_ref()], bump)]
    pub rwa_authority: UncheckedAccount<'info>,

    pub token_program: Program<'info, Token2022>,

    pub system_program: Program<'info, System>,
}

/// A timelocked change to one mint's transfer-hook program.
#[account]
pub struct TransferHookProposal {
    pub mint: Pubkey,
    pub new_program: Pubkey,
    pub effective_slot: u64,
    pub bump: u8,
}

impl TransferHookProposal {
    pub const LEN: usize = 8 + 32 + 32 + 8 + 1;
}

#[derive(Accounts)]
pub struct ProposeTransferHook<'info> {
    /// The mint whose hook would change. Its hook authority must be this
    /// mint's `[b"rwa-authority"]` PDA; the token program enforces that when
    /// the change is accepted.
    #[account(mut)]
    pub mint: InterfaceAccount<'info, Mint>,

    #[account(mut)]
    pub authority: Signer<'info>,

    #[account(
        init,
        payer = authority,
        space = TransferHookProposal::LEN,
        seeds = [HOOK_PROPOSAL_SEED, mint.key().as_ref()],
        bump
    )]
    pub proposal: Account<'info, TransferHookProposal>,

    /// This program's `ProgramData`, which carries the upgrade authority.
    /// CHECK: address, owner and recorded authority are checked by
    /// `require_hook_governance`.
    pub program_data: UncheckedAccount<'info>,

    pub token_program: Program<'info, Token2022>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct AcceptTransferHook<'info> {
    #[account(mut)]
    pub mint: InterfaceAccount<'info, Mint>,

    /// Closed on acceptance; the upgrade authority receives the rent.
    #[account(
        mut,
        close = authority,
        seeds = [HOOK_PROPOSAL_SEED, mint.key().as_ref()],
        bump = proposal.bump
    )]
    pub proposal: Account<'info, TransferHookProposal>,

    /// Signs the token program's hook update in this program's name.
    /// CHECK: derived from `[RWA_AUTHORITY_SEED, mint]`; holds no data.
    #[account(seeds = [RWA_AUTHORITY_SEED, mint.key().as_ref()], bump)]
    pub rwa_authority: UncheckedAccount<'info>,

    #[account(mut)]
    pub authority: Signer<'info>,

    /// CHECK: checked by `require_hook_governance`.
    pub program_data: UncheckedAccount<'info>,

    pub token_program: Program<'info, Token2022>,
}

#[derive(Accounts)]
pub struct CancelTransferHook<'info> {
    /// The mint the proposal belongs to; the seeds bind the two.
    pub mint: InterfaceAccount<'info, Mint>,

    /// Closed on cancellation; the upgrade authority receives the rent.
    #[account(
        mut,
        close = authority,
        seeds = [HOOK_PROPOSAL_SEED, mint.key().as_ref()],
        bump = proposal.bump
    )]
    pub proposal: Account<'info, TransferHookProposal>,

    #[account(mut)]
    pub authority: Signer<'info>,

    /// CHECK: checked by `require_hook_governance`.
    pub program_data: UncheckedAccount<'info>,
}

#[derive(Accounts)]
pub struct MintTo<'info> {
    #[account(mut)]
    pub mint: InterfaceAccount<'info, Mint>,

    #[account(mut)]
    pub destination: InterfaceAccount<'info, TokenAccount>,

    #[account(mut)]
    pub authority: Signer<'info>,

    pub token_program: Program<'info, Token2022>,
}

#[derive(Accounts)]
pub struct MintToBatch<'info> {
    #[account(mut)]
    pub mint: InterfaceAccount<'info, Mint>,

    #[account(mut)]
    pub authority: Signer<'info>,

    pub token_program: Program<'info, Token2022>,
    // Remaining accounts: one destination token account per amount, in order.
}

#[derive(Accounts)]
pub struct Transfer<'info> {
    #[account(mut)]
    pub source: InterfaceAccount<'info, TokenAccount>,

    #[account(mut)]
    pub destination: InterfaceAccount<'info, TokenAccount>,

    pub mint: InterfaceAccount<'info, Mint>,

    pub authority: Signer<'info>,

    pub token_program: Program<'info, Token2022>,
    // Remaining accounts are forwarded to the transfer hook:
    // - The hook program
    // - The `extra-account-metas` PDA
    // - The hook `config` PDA
    // - Any other accounts required by the hook
}

#[derive(Accounts)]
pub struct UpdateTransferFee<'info> {
    #[account(mut)]
    pub mint: InterfaceAccount<'info, Mint>,

    #[account(mut)]
    pub authority: Signer<'info>,

    pub token_program: Program<'info, Token2022>,
}

// -----------------------------------------------------------------------
// SIZING HELPERS
// -----------------------------------------------------------------------

/// Extensions every RWA mint carries, in the order Token-2022 requires them to
/// be initialized (hook -> metadata pointer -> delegate -> fee).
///
/// Uncomment `NonTransferable` for soul-bound / non-transferable tokens.
const MINT_EXTENSIONS: [ExtensionType; 4] = [
    ExtensionType::TransferHook,
    ExtensionType::MetadataPointer,
    ExtensionType::PermanentDelegate,
    ExtensionType::TransferFeeConfig,
];

/// Length of the `TokenMetadata` TLV entry the token program writes for these
/// strings: the 12-byte TLV header (an 8-byte SPL type discriminator and a
/// 4-byte length) plus the Borsh length of the struct: `update_authority` (32),
/// `mint` (32), the three 4-byte-length-prefixed strings and the
/// `additional_metadata` vector (4 while it is empty). In other words
/// `92 + |name| + |symbol| + |uri|` bytes.
///
/// `tlv_size_of` is the same helper the TLV writer sizes the entry with
/// (`VariableLenPack::get_packed_len`), so this is the written length rather
/// than a copy of it. The fields we do not fill in are left as fixed-width
/// defaults, which cannot change it.
fn metadata_tlv_len(metadata: &TokenMetadataParams) -> Result<usize> {
    let token_metadata = TokenMetadata {
        name: metadata.name.clone(),
        symbol: metadata.symbol.clone(),
        uri: metadata.uri.clone(),
        ..Default::default()
    };

    Ok(token_metadata.tlv_size_of()?)
}

/// Total size of a new RWA mint account once the metadata has been written: the
/// fixed extensions plus the metadata entry, which the account must be
/// rent-exempt for before the metadata `initialize` CPI in `create_rwa_mint`
/// reallocates the mint to write it.
///
/// This is deliberately **not** the size the account is created with. Token-2022
/// checks `InitializeMint2` against the extensions alone -
/// `try_calculate_account_len(get_extension_types()) != data_len` is
/// `InvalidAccountData` (`spl-token-2022` `_process_initialize_mint`) - so the
/// account has to be created at `create_space` below and grown by the metadata
/// CPI. It is created rent-exempt for *this* size instead, because the runtime
/// refuses a resize that would leave the account under-funded for the new
/// length.
fn mint_space(metadata: &TokenMetadataParams) -> Result<usize> {
    let extensions = ExtensionType::try_calculate_account_len::<SplMint>(&MINT_EXTENSIONS)?;
    let metadata_len = metadata_tlv_len(metadata)?;

    extensions
        .checked_add(metadata_len)
        .ok_or_else(|| anchor_lang::error::Error::from(ProgramError::InvalidAccountData))
}

/// The hook proposal is a governance action, not an issuer action: it is gated
/// on this program's upgrade authority, never on the mint authority.
fn require_hook_governance(program_data: &UncheckedAccount, signer: &Pubkey) -> Result<()> {
    program_governance::require_upgrade_authority(&crate::ID, program_data, signer)
        .map_err(|_| error!(ErrorCode::UnauthorizedHookUpdate))
}

/// The slot a hook proposal becomes acceptable at, with the same ten-day bound
/// the other governance timelocks use.
fn stage_hook_proposal(delay_slots: u64, now_slot: u64) -> Result<u64> {
    require!(delay_slots > 0, ErrorCode::DelayTooShort);
    require!(
        delay_slots <= program_governance::MAX_DELAY_SLOTS,
        ErrorCode::DelayTooLong
    );
    program_governance::effective_slot(now_slot, delay_slots)
        .ok_or_else(|| error!(ErrorCode::DelayTooLong))
}

#[error_code]
pub enum ErrorCode {
    #[msg("A batch must carry at least one amount")]
    EmptyBatch,
    #[msg("A batch may credit at most 20 destinations")]
    BatchTooLarge,
    #[msg("The number of destinations does not match the number of amounts")]
    BatchAccountsMismatch,
    #[msg("A destination token account must be writable")]
    DestinationNotWritable,
    #[msg("A destination is not a token account of this mint")]
    WrongMint,
    #[msg("Only the mint's token program may own a destination account")]
    WrongTokenProgram,
    #[msg("The same destination appears twice in one batch")]
    DuplicateInBatch,
    #[msg("Amount must be greater than zero")]
    ZeroAmount,
    #[msg("Only this program's upgrade authority may change a transfer hook")]
    UnauthorizedHookUpdate,
    #[msg("The new transfer-hook program is not usable")]
    InvalidTransferHookProgram,
    #[msg("The hook-change delay must be at least one slot")]
    DelayTooShort,
    #[msg("The hook-change delay is too long")]
    DelayTooLong,
    #[msg("The hook change is still in its timelock")]
    ProposalNotReady,
    #[msg("The proposal belongs to a different mint")]
    HookProposalMintMismatch,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata(name: &str, symbol: &str, uri: &str) -> TokenMetadataParams {
        TokenMetadataParams {
            name: name.to_string(),
            symbol: symbol.to_string(),
            uri: uri.to_string(),
        }
    }

    /// Empty strings still occupy the TLV header, the two pubkeys and the four
    /// length prefixes: 12 + 32 + 32 + 3 * 4 + 4 = 92 bytes.
    #[test]
    fn metadata_tlv_len_is_the_written_entry() {
        assert_eq!(metadata_tlv_len(&metadata("", "", "")).unwrap(), 92);

        // "RWA Fund" (8) + "RWA" (3) + "https://example.com/rwa.json" (28).
        assert_eq!(
            metadata_tlv_len(&metadata("RWA Fund", "RWA", "https://example.com/rwa.json",))
                .unwrap(),
            92 + 8 + 3 + 28
        );
    }

    /// The four fixed extensions sum to 450 bytes, and the account has to be
    /// funded for 450 + the metadata because the metadata is written into the
    /// same account.
    #[test]
    fn mint_space_covers_the_metadata_entry() {
        let fixed = ExtensionType::try_calculate_account_len::<SplMint>(&MINT_EXTENSIONS).unwrap();
        assert_eq!(fixed, 450);

        let metadata = metadata("RWA Fund", "RWA", "https://example.com/rwa.json");
        assert_eq!(
            mint_space(&metadata).unwrap(),
            fixed + metadata_tlv_len(&metadata).unwrap()
        );
        assert_eq!(mint_space(&metadata).unwrap(), 450 + 92 + 8 + 3 + 28);
    }

    #[test]
    fn hook_proposal_delay_is_bounded() {
        assert!(stage_hook_proposal(0, 100).is_err());
        assert_eq!(stage_hook_proposal(1, 100).unwrap(), 101);
        assert_eq!(
            stage_hook_proposal(program_governance::MAX_DELAY_SLOTS, 100).unwrap(),
            100 + program_governance::MAX_DELAY_SLOTS
        );
        assert!(stage_hook_proposal(program_governance::MAX_DELAY_SLOTS + 1, 100).is_err());
    }

    #[test]
    fn hook_proposal_layout_is_stable() {
        assert_eq!(TransferHookProposal::LEN, 8 + 32 + 32 + 8 + 1);
    }
}
