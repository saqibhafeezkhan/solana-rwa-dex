//! # DLMM (Dynamic Liquidity Market Maker)
//!
//! Bin-based AMM: each bin quotes one fixed Q64.64 price and holds reserves of
//! both tokens, so a swap fills at that price with zero slippage until the bin's
//! reserves run out. Bin prices step by `bin_step` basis points and are derived
//! with `math_core`, whose ticks are exactly one basis point wide.
//!
//! Those prices are quoted in raw token units - raw A per raw B - because every
//! amount the program moves (deposits, reserves, swap inputs) is in raw units.
//! The two mints' decimals set the conversion from a whole-token price, so a
//! 6-decimal stablecoin against a 9-decimal token prices correctly instead of
//! counting one side a thousand times too large.
//!
//! Bins are packed into `BINS_PER_ARRAY`-sized `BinArray` accounts, so a whole
//! price band costs a handful of accounts instead of one account per bin. An
//! array covers the contiguous bin ids `[index * BINS_PER_ARRAY, ...]`, negative
//! indices included, which is what makes a tight peg band affordable.
//!
//! `swap` walks the bins it needs: it fills the pool's active bin, and whenever a
//! bin runs out of the output token it crosses to the next bin in the direction
//! of trade, moving `active_bin_id` with it. Selling A (buying B) makes B scarcer,
//! so the active bin advances to a higher bin id; selling B walks the other way.
//! The caller passes the bin arrays to walk as remaining accounts, ordered by
//! index in the direction of travel.
//!
//! The pool has an authority, and while the pool is paused it refuses deposits
//! and swaps. Withdrawals are never paused: a pause is there to stop trading and
//! new exposure, not to trap the liquidity that is already in a bin.
//!
//! Vaults are owned by the pool PDA (the program is their only authority), so a
//! caller cannot substitute token accounts it controls.

use anchor_lang::prelude::*;
use anchor_lang::solana_program::program::invoke_signed;
use anchor_spl::associated_token::get_associated_token_address_with_program_id;
use anchor_spl::token_interface::{self, Mint, TokenAccount, TokenInterface, TransferChecked};

declare_id!("5JPnmJouZ3yE9Xwaacjtr5F2E1ShYGxJ1mR4UV9EFE3c");

/// PDA seeds.
const POOL_SEED: &[u8] = b"pool";
const BIN_ARRAY_SEED: &[u8] = b"bin_array";
const VAULT_A_SEED: &[u8] = b"vault_a";
const VAULT_B_SEED: &[u8] = b"vault_b";
const POSITION_SEED: &[u8] = b"position";

/// Basis-point denominator used for every fee computation.
const BPS_DENOMINATOR: u128 = 10_000;

/// Bins stored in one `BinArray` account. 70 keeps an array under 4 KiB while
/// still covering a useful slice of a pegged pair's band.
pub const BINS_PER_ARRAY: usize = 70;

/// Widest bin step the pool accepts, in basis points.
const MAX_BIN_STEP: u16 = 100;
/// Highest base fee the pool accepts, in basis points.
const MAX_BASE_FEE_BPS: u16 = 100;
/// How many bin arrays away from the active bin a new array may be created, so
/// that nobody can open an array whose prices `math_core` cannot represent.
const MAX_BIN_ARRAY_SPAN: i64 = 16;

/// Highest number of decimals a pool's mints may use. This bounds how far a bin
/// price can be scaled when it is converted into raw token units.
const MAX_MINT_DECIMALS: u8 = 9;

/// Shares minted to a bin's first depositor beyond the deposit's own value
/// (L-4). The lock dilutes a first-depositor share-inflation attempt: the
/// attacker would have to burn `MIN_INITIAL_SHARES` of value to move the
/// share price, which makes the economics strictly worse than doing nothing.
/// The extra shares accrue to the bin as a whole, not to any account.
const MIN_INITIAL_SHARES: u128 = 1_000;

#[program]
pub mod dlmm {
    use super::*;

    /// Creates a pool together with its two vaults and the bin array that holds
    /// `active_bin_id`. Every bin in that array is priced up front, so liquidity
    /// can be added anywhere inside it right away.
    ///
    /// `array_index` is the array's place on the number line, i.e.
    /// `bin_array_index(active_bin_id)`. It is an explicit argument rather than a
    /// value derived on chain because it is part of the array's PDA seeds, and
    /// Anchor's IDL builder can only resolve a seed that is an instruction
    /// argument or an account field. It is checked against `active_bin_id` here.
    ///
    /// `authority` becomes the pool's admin - in a regulated market this should
    /// be an institutional multisig - and is the only account that can pause
    /// trading or hand the role on.
    ///
    /// `kyc_config`, `hooks_authority` and the oracle account fix the pool's
    /// wiring policy at birth (`Pubkey::default()` / this program's own ID
    /// leaves a rail disabled):
    ///
    /// * `kyc_config` — every swap CPIs the KYC gate for the trader.
    /// * the `oracle_state` account — the pool's oracle is **created here**,
    ///   with the pool PDA signing, so its deviation threshold
    ///   (`max_deviation_bps`) and unpause owner (`authority`) are fixed
    ///   atomically with the pool and cannot be front-run. Every swap then runs
    ///   the circuit breaker on its start price and records the resulting
    ///   price.
    /// * `hooks_authority` — swap output is routed into the T+N settlement
    ///   escrow (through the hooks program) instead of paid to the trader,
    ///   unlocking `settlement_slots` after the swap.
    ///
    /// The matching program accounts (`kyc_program`, `oracle_program`,
    /// `hooks_program`) must be passed when the policy is set; the context
    /// verifies each against its real program ID, which pins the config
    /// oracle/hook accounts to the genuine programs.
    pub fn initialize_pool<'info>(
        ctx: Context<'info, InitializePool<'info>>,
        array_index: i64,
        active_bin_id: i32,
        bin_step: u16,
        base_fee_bps: u16,
        authority: Pubkey,
        kyc_config: Pubkey,
        max_deviation_bps: u16,
        hooks_authority: Pubkey,
        settlement_slots: u64,
    ) -> Result<()> {
        require!(
            array_index == bin_array_index(active_bin_id),
            ErrorCode::BinNotInArray
        );
        require!(
            bin_step > 0 && bin_step <= MAX_BIN_STEP,
            ErrorCode::InvalidBinStep
        );
        require!(base_fee_bps <= MAX_BASE_FEE_BPS, ErrorCode::FeeTooHigh);
        require!(
            ctx.accounts.mint_a.decimals <= MAX_MINT_DECIMALS
                && ctx.accounts.mint_b.decimals <= MAX_MINT_DECIMALS,
            ErrorCode::UnsupportedDecimals
        );

        // Settlement routing needs both halves of the wiring and a horizon.
        if hooks_authority != Pubkey::default() {
            require!(settlement_slots > 0, ErrorCode::InvalidSettlementSlots);
        } else {
            require!(settlement_slots == 0, ErrorCode::InvalidSettlementSlots);
        }

        // Oracle rail: create the pool's oracle state now, with the pool PDA
        // signing, so its threshold and unpause owner are fixed with the pool
        // and no one can front-run a different configuration. Passing this
        // program's own ID in place of the account leaves the rail off.
        let oracle_state_key = if let Some(oracle_state) = ctx.accounts.oracle_state.as_ref() {
            require!(max_deviation_bps > 0, ErrorCode::InvalidOracleThreshold);
            let (expected, _) = Pubkey::find_program_address(
                &[b"oracle", ctx.accounts.pool.key().as_ref()],
                &oracle::ID,
            );
            require_keys_eq!(oracle_state.key(), expected, ErrorCode::WrongOracleState);

            let mint_a_key = ctx.accounts.mint_a.key();
            let mint_b_key = ctx.accounts.mint_b.key();
            let pool_bump = [ctx.bumps.pool];
            let pool_seeds: &[&[u8]] = &[
                POOL_SEED,
                mint_a_key.as_ref(),
                mint_b_key.as_ref(),
                &pool_bump,
            ];
            let signer_seeds: &[&[&[u8]]] = &[pool_seeds];
            let cpi_accounts = oracle::cpi::accounts::Initialize {
                oracle_state: oracle_state.to_account_info(),
                pool: ctx.accounts.pool.to_account_info(),
                payer: ctx.accounts.payer.to_account_info(),
                system_program: ctx.accounts.system_program.to_account_info(),
            };
            let cpi_ctx = CpiContext::new(oracle::ID, cpi_accounts).with_signer(signer_seeds);
            oracle::cpi::initialize(cpi_ctx, max_deviation_bps, authority)?;
            expected
        } else {
            require!(max_deviation_bps == 0, ErrorCode::InvalidOracleThreshold);
            Pubkey::default()
        };

        let decimals_a = ctx.accounts.mint_a.decimals;
        let decimals_b = ctx.accounts.mint_b.decimals;

        let pool = &mut ctx.accounts.pool;
        pool.mint_a = ctx.accounts.mint_a.key();
        pool.mint_b = ctx.accounts.mint_b.key();
        pool.bin_step = bin_step;
        pool.base_fee_bps = base_fee_bps;
        pool.active_bin_id = active_bin_id;
        pool.authority = authority;
        pool.paused = false;
        pool.decimals_a = decimals_a;
        pool.decimals_b = decimals_b;
        pool.kyc_config = kyc_config;
        pool.oracle_state = oracle_state_key;
        pool.hooks_authority = hooks_authority;
        pool.settlement_slots = settlement_slots;
        pool.bump = ctx.bumps.pool;
        pool.vault_a_bump = ctx.bumps.vault_a;
        pool.vault_b_bump = ctx.bumps.vault_b;
        pool.protocol_fee_bps = 0;
        pool.protocol_fee_recipient = authority;
        pool.protocol_fees_owed_a = 0;
        pool.protocol_fees_owed_b = 0;

        let array = &mut ctx.accounts.bin_array;
        array.pool = pool.key();
        array.index = array_index;
        array.bins = priced_bins(array_index, bin_step, decimals_a, decimals_b)?;

        emit!(PoolInitialized {
            pool: pool.key(),
            mint_a: pool.mint_a,
            mint_b: pool.mint_b,
            active_bin_id: pool.active_bin_id,
            bin_step: pool.bin_step,
            base_fee_bps: pool.base_fee_bps,
            authority: pool.authority,
            kyc_config,
            oracle_state: oracle_state_key,
            hooks_authority,
            settlement_slots,
        });

        msg!(
            "DLMM pool initialized. Active bin {}, array {}, price {} (Q64.64 raw A per raw B), authority {}. Wiring: kyc {}, oracle {}, hooks {} (T+{} slots)",
            active_bin_id,
            array_index,
            array.bins[bin_offset(active_bin_id)].price_x64,
            authority,
            kyc_config,
            oracle_state_key,
            hooks_authority,
            settlement_slots
        );
        Ok(())
    }

    /// Creates one more bin array, priced the same way, so the tradable band can
    /// be widened. Permissionless, but bounded to `MAX_BIN_ARRAY_SPAN` arrays
    /// away from the pool's current active bin.
    pub fn initialize_bin_array(ctx: Context<InitializeBinArray>, index: i64) -> Result<()> {
        let pool = &ctx.accounts.pool;

        let active_array = bin_array_index(pool.active_bin_id);
        let span = index
            .checked_sub(active_array)
            .and_then(i64::checked_abs)
            .ok_or(ErrorCode::MathOverflow)?;
        require!(span <= MAX_BIN_ARRAY_SPAN, ErrorCode::BinArrayOutOfRange);

        let array = &mut ctx.accounts.bin_array;
        array.pool = pool.key();
        array.index = index;
        array.bins = priced_bins(index, pool.bin_step, pool.decimals_a, pool.decimals_b)?;

        emit!(BinArrayInitialized {
            pool: pool.key(),
            index,
        });

        msg!(
            "Bin array {} initialized. First bin {}, price {} (Q64.64 raw A per raw B)",
            index,
            array_first_bin_id(index)?,
            array.bins[0].price_x64
        );
        Ok(())
    }

    /// Deposits both tokens into a bin and mints LP shares to the caller.
    ///
    /// Shares are proportional to the deposit's value in token A, so LPs keep
    /// the same claim no matter when they enter the bin.
    ///
    /// `array_index` is the bin's array, `bin_array_index(bin_id)`; it is passed
    /// explicitly because it is part of the array's PDA seeds and checked here.
    pub fn add_liquidity<'info>(
        ctx: Context<'info, AddLiquidity<'info>>,
        array_index: i64,
        bin_id: i32,
        amount_a: u64,
        amount_b: u64,
    ) -> Result<()> {
        let pool = &ctx.accounts.pool;
        let bin_array = &mut ctx.accounts.bin_array;
        let position = &mut ctx.accounts.position;

        require!(!pool.paused, ErrorCode::PoolPaused);
        require!(
            array_index == bin_array_index(bin_id),
            ErrorCode::BinNotInArray
        );
        require_keys_eq!(bin_array.pool, pool.key(), ErrorCode::WrongBinArrayPool);
        require!(array_is_sized(&bin_array.bins), ErrorCode::InvalidBinArray);
        require!(amount_a > 0 || amount_b > 0, ErrorCode::ZeroAmount);

        let bin = &mut bin_array.bins[bin_offset(bin_id)];
        require!(bin.price_x64 > 0, ErrorCode::BinNotInitialized);

        // 1. Move both legs into the pool-owned vaults and measure what the
        //    vaults actually received: a Token-2022 transfer-fee extension can
        //    skim part of the requested amount.
        let user = ctx.accounts.user.to_account_info();
        let hooks = ctx.remaining_accounts;

        let deposited_a = transfer_and_measure(
            &ctx.accounts.token_program,
            &ctx.accounts.user_token_a,
            &ctx.accounts.mint_a,
            &mut ctx.accounts.vault_a,
            &user,
            hooks,
            &[],
            amount_a,
        )?;
        let deposited_b = transfer_and_measure(
            &ctx.accounts.token_program,
            &ctx.accounts.user_token_b,
            &ctx.accounts.mint_b,
            &mut ctx.accounts.vault_b,
            &user,
            hooks,
            &[],
            amount_b,
        )?;

        // 2. Mint shares against the deposit's value in token A. The first
        //    deposit defines the share unit; later deposits are scaled by the
        //    existing supply so the ratio of shares to value never moves.
        let deposit_value = value_in_a(deposited_a, deposited_b, bin.price_x64)?;
        let shares_to_mint = if bin.supply == 0 {
            // First deposit: the deposit's value plus the L-4 minimum-share
            // lock, so the attacker in that finding pays for the inflation
            // attempt instead of the next depositor.
            deposit_value
                .checked_add(MIN_INITIAL_SHARES)
                .ok_or(ErrorCode::MathOverflow)?
        } else {
            let reserve_value = value_in_a(bin.reserve_a, bin.reserve_b, bin.price_x64)?;
            require!(reserve_value > 0, ErrorCode::InsufficientLiquidity);
            deposit_value
                .checked_mul(bin.supply)
                .ok_or(ErrorCode::MathOverflow)?
                .checked_div(reserve_value)
                .ok_or(ErrorCode::MathOverflow)?
        };
        require!(shares_to_mint > 0, ErrorCode::ZeroAmount);

        // 3. Update bin state and the caller's position.
        bin.reserve_a = bin
            .reserve_a
            .checked_add(deposited_a)
            .ok_or(ErrorCode::MathOverflow)?;
        bin.reserve_b = bin
            .reserve_b
            .checked_add(deposited_b)
            .ok_or(ErrorCode::MathOverflow)?;
        bin.supply = bin
            .supply
            .checked_add(shares_to_mint)
            .ok_or(ErrorCode::MathOverflow)?;

        position.pool = pool.key();
        position.owner = ctx.accounts.user.key();
        position.bin_id = bin_id;
        position.liquidity_shares = position
            .liquidity_shares
            .checked_add(shares_to_mint)
            .ok_or(ErrorCode::MathOverflow)?;

        emit!(LiquidityAdded {
            pool: pool.key(),
            position: position.key(),
            owner: position.owner,
            bin_id,
            amount_a: deposited_a,
            amount_b: deposited_b,
            shares: shares_to_mint,
        });

        msg!(
            "Added liquidity to bin {}. Shares minted: {}",
            bin_id,
            shares_to_mint
        );
        Ok(())
    }

    /// Burns LP shares and pays out the proportional slice of the bin's reserves.
    pub fn remove_liquidity<'info>(
        ctx: Context<'info, RemoveLiquidity<'info>>,
        array_index: i64,
        bin_id: i32,
        shares: u128,
        min_amount_a: u64,
        min_amount_b: u64,
    ) -> Result<()> {
        let pool = &ctx.accounts.pool;
        let bin_array = &mut ctx.accounts.bin_array;
        let position = &mut ctx.accounts.position;

        require!(
            array_index == bin_array_index(bin_id),
            ErrorCode::BinNotInArray
        );
        require_keys_eq!(bin_array.pool, pool.key(), ErrorCode::WrongBinArrayPool);
        require!(array_is_sized(&bin_array.bins), ErrorCode::InvalidBinArray);
        require!(
            position.owner == ctx.accounts.user.key(),
            ErrorCode::Unauthorized
        );
        require!(
            shares > 0 && shares <= position.liquidity_shares,
            ErrorCode::InsufficientShares
        );

        // Deliberately no pause check: a paused pool still lets LPs out.
        let bin = &mut bin_array.bins[bin_offset(bin_id)];
        require!(bin.price_x64 > 0, ErrorCode::BinNotInitialized);
        require!(bin.supply > 0, ErrorCode::InsufficientLiquidity);

        // Shares of the reserves, rounded down: the pool never pays out more
        // than it holds.
        let amount_a = share_of(bin.reserve_a, shares, bin.supply)?;
        let amount_b = share_of(bin.reserve_b, shares, bin.supply)?;
        require!(
            amount_a >= min_amount_a && amount_b >= min_amount_b,
            ErrorCode::SlippageExceeded
        );

        bin.reserve_a = bin
            .reserve_a
            .checked_sub(amount_a)
            .ok_or(ErrorCode::MathOverflow)?;
        bin.reserve_b = bin
            .reserve_b
            .checked_sub(amount_b)
            .ok_or(ErrorCode::MathOverflow)?;
        bin.supply = bin
            .supply
            .checked_sub(shares)
            .ok_or(ErrorCode::MathOverflow)?;
        position.liquidity_shares = position
            .liquidity_shares
            .checked_sub(shares)
            .ok_or(ErrorCode::MathOverflow)?;

        // Pay out of the pool-owned vaults, signed by the pool PDA.
        let mint_a_key = pool.mint_a;
        let mint_b_key = pool.mint_b;
        let bump = [pool.bump];
        let pool_seeds: &[&[u8]] = &[POOL_SEED, mint_a_key.as_ref(), mint_b_key.as_ref(), &bump];
        let pool_info = ctx.accounts.pool.to_account_info();
        let hooks = ctx.remaining_accounts;

        if amount_a > 0 {
            transfer_checked(
                &ctx.accounts.token_program,
                &ctx.accounts.vault_a,
                &ctx.accounts.mint_a,
                &ctx.accounts.user_token_a.to_account_info(),
                &pool_info,
                hooks,
                &[pool_seeds],
                amount_a,
            )?;
        }
        if amount_b > 0 {
            transfer_checked(
                &ctx.accounts.token_program,
                &ctx.accounts.vault_b,
                &ctx.accounts.mint_b,
                &ctx.accounts.user_token_b.to_account_info(),
                &pool_info,
                hooks,
                &[pool_seeds],
                amount_b,
            )?;
        }

        emit!(LiquidityRemoved {
            pool: pool.key(),
            position: position.key(),
            owner: position.owner,
            bin_id,
            amount_a,
            amount_b,
            shares,
        });

        msg!(
            "Removed liquidity from bin {}. Shares burned: {}",
            bin_id,
            shares
        );
        // Note: an emptied position account stays alive; `add_liquidity` reuses
        // it via `init_if_needed`. Closing it here would race with Anchor's
        // account exit, which re-serializes the position after the handler runs.
        Ok(())
    }

    /// Swaps through the bin arrays, starting at the pool's active bin.
    ///
    /// The input is measured on arrival, the fee is taken from what arrived and
    /// left in the bin the trade started in, and the remainder is filled bin by
    /// bin, crossing to the next bin whenever one runs dry. The active bin moves
    /// with the trade, so the next swap starts where this one finished.
    ///
    /// Pool-level rails, each enabled at `initialize_pool`, run around the
    /// swap math:
    /// * **KYC** (`kyc_config` set): the trader must hold a valid attestation
    ///   (`kyc_gate::verify_kyc` CPI) before any math runs.
    /// * **Oracle** (`oracle_state` set): `check_deviation` gates the start
    ///   price, and the settled price is recorded back into the TWAP.
    /// * **Settlement** (`hooks_authority` set): the output is NOT paid to
    ///   the trader. It is routed to the hook authority's custody ATA and
    ///   locked in the T+N escrow (`trade_id` names the trade); the trader
    ///   withdraws after `settlement_slots` and a Transfer Agent signature.
    ///   The output amount is checked against `min_amount_out` *before* it
    ///   leaves the pool's vault.
    ///
    /// Remaining accounts: every `BinArray` the trade may walk, in the order it
    /// will walk them (ascending index when selling A, descending when selling
    /// B), followed by any accounts the Token-2022 transfer hook needs. Bin
    /// arrays are told apart from hook accounts by owner, so hook accounts must
    /// not be owned by this program.
    pub fn swap<'info>(
        ctx: Context<'info, Swap<'info>>,
        amount_in: u64,
        min_amount_out: u64,
        is_a_to_b: bool,
        trade_id: u64,
    ) -> Result<()> {
        require!(amount_in > 0, ErrorCode::ZeroAmount);
        require!(!ctx.accounts.pool.paused, ErrorCode::PoolPaused);

        // 0. Pool-level rails: the accounts the policy demands must be present
        //    and canonical, and the ones it does not demand must be this
        //    program's own ID sentinel (so a caller cannot smuggle an unused
        //    rail's accounts past the policy).
        let pool_key = ctx.accounts.pool.key();
        let settlement_on = ctx.accounts.pool.hooks_authority != Pubkey::default();
        if ctx.accounts.pool.kyc_config != Pubkey::default() {
            let kyc_config = ctx
                .accounts
                .kyc_config
                .as_ref()
                .ok_or(ErrorCode::RailAccountUnexpected)?;
            require_keys_eq!(
                kyc_config.key(),
                ctx.accounts.pool.kyc_config,
                ErrorCode::WrongKycConfig
            );
        } else {
            require!(
                ctx.accounts.kyc_config.is_none(),
                ErrorCode::RailAccountUnexpected
            );
            require_keys_eq!(
                ctx.accounts.user_kyc_account.key(),
                crate::ID,
                ErrorCode::RailAccountUnexpected
            );
        }
        if ctx.accounts.pool.oracle_state != Pubkey::default() {
            let oracle_state = ctx
                .accounts
                .oracle_state
                .as_ref()
                .ok_or(ErrorCode::RailAccountUnexpected)?;
            let (expected, _) =
                Pubkey::find_program_address(&[b"oracle", pool_key.as_ref()], &oracle::ID);
            require_keys_eq!(oracle_state.key(), expected, ErrorCode::WrongOracleState);
        } else {
            require!(
                ctx.accounts.oracle_state.is_none(),
                ErrorCode::RailAccountUnexpected
            );
        }
        if settlement_on {
            let (expected_hooks, _) =
                Pubkey::find_program_address(&[b"hook_authority"], &hooks::ID);
            require_keys_eq!(
                ctx.accounts
                    .hooks_authority
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .key(),
                expected_hooks,
                ErrorCode::WrongHooksAuthority
            );
            require!(trade_id != 0, ErrorCode::InvalidTradeId);
        } else {
            require!(trade_id == 0, ErrorCode::InvalidTradeId);
            require!(
                ctx.accounts.hooks_authority.is_none(),
                ErrorCode::RailAccountUnexpected
            );
            for rail in [
                ctx.accounts.settlement_config.as_ref(),
                ctx.accounts.settlement_program.as_ref(),
                ctx.accounts.associated_token_program.as_ref(),
            ] {
                require_keys_eq!(rail.key(), crate::ID, ErrorCode::RailAccountUnexpected);
            }
            require!(
                ctx.accounts.custody_token_account.is_none(),
                ErrorCode::RailAccountUnexpected
            );
            require!(
                ctx.accounts.settlement_vault.is_none(),
                ErrorCode::RailAccountUnexpected
            );
            require!(
                ctx.accounts.settlement_vault_token.is_none(),
                ErrorCode::RailAccountUnexpected
            );
        }

        // 0a. KYC rail: the trader must hold a valid attestation before any
        //     math runs. `verify_kyc` is read-only on the gate side and
        //     requires the trader to be a signer — which they are, since they
        //     signed this swap.
        if ctx.accounts.pool.kyc_config != Pubkey::default() {
            let cpi_accounts = kyc_gate::cpi::accounts::VerifyKyc {
                kyc_config: ctx
                    .accounts
                    .kyc_config
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .to_account_info(),
                user: ctx.accounts.user.to_account_info(),
                user_kyc_account: ctx.accounts.user_kyc_account.to_account_info(),
            };
            let cpi_ctx = CpiContext::new(kyc_gate::ID, cpi_accounts);
            kyc_gate::cpi::verify_kyc(cpi_ctx)?;
        }

        // 0b. Oracle rail: circuit-break the trade before it is priced. The
        //     start price is the active bin's price - what the walk will
        //     begin from. A price far from the 30-minute TWAP reverts the
        //     whole transaction here. Bin prices are deterministic (an array
        //     prices every bin from `bin_step` and the decimals at creation,
        //     and only reserves move afterwards), so the price comes from
        //     pure math instead of an account read.
        if ctx.accounts.pool.oracle_state != Pubkey::default() {
            let start_price = bin_price_raw(
                ctx.accounts.pool.active_bin_id,
                ctx.accounts.pool.bin_step,
                ctx.accounts.pool.decimals_a,
                ctx.accounts.pool.decimals_b,
            )?;
            // The oracle binds the check to the pool that owns it, so the pool
            // signs the CPI with its own seeds. The price above is priced from
            // pool state, so even a permissionless swap cannot forge it.
            let (mint_a_key, mint_b_key, pool_bump) = (
                ctx.accounts.pool.mint_a,
                ctx.accounts.pool.mint_b,
                ctx.accounts.pool.bump,
            );
            let bump = [pool_bump];
            let pool_seeds: &[&[u8]] =
                &[POOL_SEED, mint_a_key.as_ref(), mint_b_key.as_ref(), &bump];
            let cpi_accounts = oracle::cpi::accounts::CheckDeviation {
                oracle_state: ctx
                    .accounts
                    .oracle_state
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .to_account_info(),
                pool: ctx.accounts.pool.to_account_info(),
            };
            let signer_seeds: &[&[&[u8]]] = &[pool_seeds];
            let cpi_ctx = CpiContext::new(oracle::ID, cpi_accounts).with_signer(signer_seeds);
            oracle::cpi::check_deviation(cpi_ctx, start_price)?;
        }

        let program_id = ctx.program_id;
        let remaining_accounts = ctx.remaining_accounts;
        let hooks = hook_accounts(program_id, remaining_accounts);
        require!(
            remaining_accounts.iter().any(|a| a.owner == program_id),
            ErrorCode::NoBinArrays
        );

        let pool_bump = ctx.accounts.pool.bump;
        let pool_info = ctx.accounts.pool.to_account_info();
        let mint_a_key = ctx.accounts.pool.mint_a;
        let mint_b_key = ctx.accounts.pool.mint_b;

        // 1. Take the input token and measure what the vault received.
        let user = ctx.accounts.user.to_account_info();
        let amount_in_received = if is_a_to_b {
            transfer_and_measure(
                &ctx.accounts.token_program,
                &ctx.accounts.user_token_a,
                &ctx.accounts.mint_a,
                &mut ctx.accounts.vault_a,
                &user,
                &hooks,
                &[],
                amount_in,
            )?
        } else {
            transfer_and_measure(
                &ctx.accounts.token_program,
                &ctx.accounts.user_token_b,
                &ctx.accounts.mint_b,
                &mut ctx.accounts.vault_b,
                &user,
                &hooks,
                &[],
                amount_in,
            )?
        };

        // 2. Walk the bins. Selling A moves up the bins (B gets scarcer), selling
        //    B moves down them.
        let dir: i32 = if is_a_to_b { 1 } else { -1 };
        let mut out_total: u128 = 0;

        {
            let pool = &mut ctx.accounts.pool;
            let mut cursor = pool.active_bin_id;
            let mut active_bin_id = pool.active_bin_id;
            let mut remaining: u64 = 0;
            let mut started = false;

            for account in remaining_accounts.iter() {
                if account.owner != program_id {
                    // A transfer-hook account, not a bin array: the walk ignores it.
                    continue;
                }
                if started && remaining == 0 {
                    break;
                }
                require!(account.is_writable, ErrorCode::BinArrayNotWritable);

                let mut array = Account::<BinArray>::try_from(account)?;
                require_keys_eq!(array.pool, pool_key, ErrorCode::WrongBinArrayPool);
                require!(array_is_sized(&array.bins), ErrorCode::InvalidBinArray);

                // The arrays must arrive in the order the trade walks them, and
                // each one must be the canonical bin array for its index.
                let expected_index = bin_array_index(cursor);
                require!(
                    array.index == expected_index,
                    ErrorCode::BinArrayIndexMismatch
                );
                let (expected_key, _) = bin_array_pda(&pool_key, expected_index, program_id);
                require_keys_eq!(expected_key, account.key(), ErrorCode::InvalidBinArray);

                if !started {
                    // 2a. Fee on what actually arrived, credited to the starting
                    //     bin so it accrues to that bin's LPs.
                    let bin = &mut array.bins[bin_offset(cursor)];
                    require!(bin.price_x64 > 0, ErrorCode::BinNotInitialized);

                    let fee = u64::try_from(
                        (amount_in_received as u128)
                            .checked_mul(compute_dynamic_fee(pool, bin)?)
                            .ok_or(ErrorCode::MathOverflow)?
                            .checked_div(BPS_DENOMINATOR)
                            .ok_or(ErrorCode::MathOverflow)?,
                    )
                    .map_err(|_| error!(ErrorCode::MathOverflow))?;

                    remaining = amount_in_received
                        .checked_sub(fee)
                        .ok_or(ErrorCode::MathOverflow)?;
                    require!(remaining > 0, ErrorCode::ZeroAmount);

                    // P11: the protocol's share is accrued separately; only the
                    // LP share is credited to the bin that charged the fee.
                    let (lp_fee, protocol_cut) = split_protocol_fee(fee, pool.protocol_fee_bps)?;
                    if protocol_cut > 0 {
                        if is_a_to_b {
                            pool.protocol_fees_owed_a = pool
                                .protocol_fees_owed_a
                                .checked_add(protocol_cut)
                                .ok_or(ErrorCode::MathOverflow)?;
                        } else {
                            pool.protocol_fees_owed_b = pool
                                .protocol_fees_owed_b
                                .checked_add(protocol_cut)
                                .ok_or(ErrorCode::MathOverflow)?;
                        }
                    }
                    if is_a_to_b {
                        bin.reserve_a = bin
                            .reserve_a
                            .checked_add(lp_fee)
                            .ok_or(ErrorCode::MathOverflow)?;
                    } else {
                        bin.reserve_b = bin
                            .reserve_b
                            .checked_add(lp_fee)
                            .ok_or(ErrorCode::MathOverflow)?;
                    }
                    started = true;
                }

                // 2b. Fill what this array can, starting at the cursor.
                let mut cursor_offset = bin_offset(cursor) as i32;
                fill_bins(
                    &mut array.bins,
                    &mut cursor_offset,
                    &mut active_bin_id,
                    dir,
                    &mut remaining,
                    &mut out_total,
                )?;
                array.exit(program_id)?;

                if remaining == 0 {
                    break;
                }
                // The cursor ran off the edge of this array: the next account has
                // to cover the next bin.
                cursor = array_first_bin_id(array.index)?
                    .checked_add(cursor_offset)
                    .ok_or(ErrorCode::MathOverflow)?;
            }

            require!(remaining == 0, ErrorCode::InsufficientLiquidity);
            pool.active_bin_id = active_bin_id;
        }

        // 3. Pay the output out of the opposite vault, signed by the pool PDA.
        //    The destination is the trader's wallet — or, when settlement
        //    routing is on, the hook authority's custody ATA, which the same
        //    transaction immediately sweeps into the escrow. The trader never
        //    holds the output; `min_amount_out` is checked against what the
        //    vault actually paid either way, before it leaves the pool.
        let out = u64::try_from(out_total).map_err(|_| error!(ErrorCode::MathOverflow))?;
        require!(out > 0, ErrorCode::ZeroAmount);

        let bump = [pool_bump];
        let pool_seeds: &[&[u8]] = &[POOL_SEED, mint_a_key.as_ref(), mint_b_key.as_ref(), &bump];

        let (out_vault, out_mint) = if is_a_to_b {
            (&ctx.accounts.vault_b, &ctx.accounts.mint_b)
        } else {
            (&ctx.accounts.vault_a, &ctx.accounts.mint_a)
        };

        // When settlement is on the output goes to the hook authority's
        // custody ATA, passed unchecked; the custody balance is measured by
        // the settlement sweep instead, so the payout helper is not used for
        // that leg. When it is off the payout is measured on the trader's
        // token account exactly like the input leg.
        let received_out = if settlement_on {
            transfer_checked(
                &ctx.accounts.token_program,
                out_vault,
                out_mint,
                ctx.accounts
                    .custody_token_account
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?,
                &pool_info,
                &hooks,
                &[pool_seeds],
                out,
            )?;
            out
        } else if is_a_to_b {
            transfer_and_measure(
                &ctx.accounts.token_program,
                out_vault,
                out_mint,
                &mut ctx.accounts.user_token_b,
                &pool_info,
                &hooks,
                &[pool_seeds],
                out,
            )?
        } else {
            transfer_and_measure(
                &ctx.accounts.token_program,
                out_vault,
                out_mint,
                &mut ctx.accounts.user_token_a,
                &pool_info,
                &hooks,
                &[pool_seeds],
                out,
            )?
        };
        require!(received_out >= min_amount_out, ErrorCode::SlippageExceeded);

        // 4. Oracle rail: record the settled price so the TWAP stays current
        //    for the next trade's circuit-breaker check. `record_observation`
        //    requires the pool PDA as a signer; this CPI supplies it via the
        //    pool's own seeds, inside the transaction the pool is executing.
        //    The recorded price is the active bin's (post-trade) raw-unit
        //    price — the same quantity the pre-trade check compared.
        let oracle_on = ctx.accounts.pool.oracle_state != Pubkey::default();
        if oracle_on {
            let settled_price = bin_price_raw(
                ctx.accounts.pool.active_bin_id,
                ctx.accounts.pool.bin_step,
                ctx.accounts.pool.decimals_a,
                ctx.accounts.pool.decimals_b,
            )?;
            let cpi_accounts = oracle::cpi::accounts::RecordObservation {
                oracle_state: ctx
                    .accounts
                    .oracle_state
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .to_account_info(),
                authority: ctx.accounts.pool.to_account_info(),
            };
            let signer_seeds: &[&[&[u8]]] =
                &[&[POOL_SEED, mint_a_key.as_ref(), mint_b_key.as_ref(), &bump]];
            let cpi_ctx = CpiContext::new(oracle::ID, cpi_accounts).with_signer(signer_seeds);
            oracle::cpi::record_observation(cpi_ctx, settled_price)?;
        }

        // 5. Lock the routed output in the T+N settlement escrow through the
        //    hooks program. `hooks::after_swap` CPIs the settlement program,
        //    which creates the escrow accounts under this trade's vault PDA
        //    (unlocking at `Clock::slot + settlement_slots`) and sweeps the
        //    custody balance — exactly this trade's output — into it. The
        //    taker is the trader who sold here, so the Transfer Agent's
        //    signature — which binds (trade_id, taker, mint, amount) —
        //    releases to the same party that executed the swap.
        if settlement_on {
            let output_mint_account = if is_a_to_b {
                ctx.accounts.mint_b.to_account_info()
            } else {
                ctx.accounts.mint_a.to_account_info()
            };
            // The custody account must be the hook authority's ATA for this
            // trade's output mint. Pinned by derivation rather than by
            // ownership alone: a PDA can own any number of token accounts and
            // the token program lets anyone create one owned by a PDA, so
            // ownership by itself would let a caller choose where the output
            // goes.
            require_keys_eq!(
                ctx.accounts
                    .custody_token_account
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .key(),
                get_associated_token_address_with_program_id(
                    &ctx.accounts
                        .hooks_authority
                        .as_ref()
                        .ok_or(ErrorCode::RailAccountUnexpected)?
                        .key(),
                    &output_mint_account.key(),
                    &ctx.accounts.token_program.key(),
                ),
                ErrorCode::InvalidCustodyAccount
            );

            let cpi_accounts = hooks::cpi::accounts::AfterSwap {
                hook_authority: ctx
                    .accounts
                    .hooks_authority
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .to_account_info(),
                taker: ctx.accounts.user.to_account_info(),
                amm_vault: ctx
                    .accounts
                    .custody_token_account
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .to_account_info(),
                token_mint: output_mint_account,
                settlement_vault: ctx
                    .accounts
                    .settlement_vault
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .to_account_info(),
                settlement_vault_token: ctx
                    .accounts
                    .settlement_vault_token
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .to_account_info(),
                settlement_config: ctx.accounts.settlement_config.to_account_info(),
                settlement_program: ctx.accounts.settlement_program.to_account_info(),
                token_program: ctx.accounts.token_program.to_account_info(),
                system_program: ctx.accounts.system_program.to_account_info(),
            };
            // The CPI callee is the hooks program; the settlement program
            // account in the list is the hooks program's own CPI target. The
            // hook accounts go along too: the escrow leg is a second transfer
            // of the same (possibly hook-bearing) mint, and Token-2022 has to
            // resolve the mint's meta list against that instruction as well.
            // For a mint without a hook the slice is empty and ignored.
            let cpi_ctx =
                CpiContext::new(hooks::ID, cpi_accounts).with_remaining_accounts(hooks.clone());
            hooks::cpi::after_swap(cpi_ctx, trade_id, ctx.accounts.pool.settlement_slots, out)?;
        }

        let active_bin_id_after = ctx.accounts.pool.active_bin_id;
        emit!(SwapExecuted {
            pool: ctx.accounts.pool.key(),
            user: ctx.accounts.user.key(),
            is_a_to_b,
            amount_in,
            amount_out: received_out,
            active_bin_id_after,
            price_after_x64: bin_price_raw(
                active_bin_id_after,
                ctx.accounts.pool.bin_step,
                ctx.accounts.pool.decimals_a,
                ctx.accounts.pool.decimals_b,
            )?,
            trade_id: if settlement_on { trade_id } else { 0 },
            settlement_routed: settlement_on,
        });

        msg!(
            "Swap executed. In: {}, Out: {}, active bin: {}",
            amount_in,
            received_out,
            active_bin_id_after
        );
        Ok(())
    }

    /// Permissionless circuit-breaker latch: pause the pool when its active
    /// bin's price deviates from its 30-minute oracle TWAP by more than the
    /// pool's threshold. Anyone may pay for it; the price is read from pool
    /// state and the oracle's `trip_breaker` requires the pool PDA's
    /// signature, so the price can never be forged.
    pub fn trip_breaker(ctx: Context<TripOracle>) -> Result<()> {
        let pool = &ctx.accounts.pool;
        require!(
            pool.oracle_state != Pubkey::default(),
            ErrorCode::OracleNotConfigured
        );
        let (expected, _) =
            Pubkey::find_program_address(&[b"oracle", pool.key().as_ref()], &oracle::ID);
        require_keys_eq!(
            ctx.accounts.oracle_state.key(),
            expected,
            ErrorCode::WrongOracleState
        );

        let price = bin_price_raw(
            pool.active_bin_id,
            pool.bin_step,
            pool.decimals_a,
            pool.decimals_b,
        )?;
        let mint_a_key = pool.mint_a;
        let mint_b_key = pool.mint_b;
        let bump = [pool.bump];
        let pool_seeds: &[&[u8]] = &[POOL_SEED, mint_a_key.as_ref(), mint_b_key.as_ref(), &bump];
        let signer_seeds: &[&[&[u8]]] = &[pool_seeds];
        let cpi_accounts = oracle::cpi::accounts::TripBreaker {
            oracle_state: ctx.accounts.oracle_state.to_account_info(),
            pool: ctx.accounts.pool.to_account_info(),
        };
        let cpi_ctx = CpiContext::new(oracle::ID, cpi_accounts).with_signer(signer_seeds);
        oracle::cpi::trip_breaker(cpi_ctx, price)
    }

    /// Pauses or resumes the pool. While paused, swaps and deposits are refused;
    /// `remove_liquidity` deliberately still works, so LPs are never trapped in a
    /// paused pool. Add a harder freeze - one that also blocks withdrawals - if a
    /// jurisdiction ever needs it.
    pub fn set_paused(ctx: Context<Admin>, paused: bool) -> Result<()> {
        let pool = &mut ctx.accounts.pool;
        pool.paused = paused;
        emit!(PausedSet {
            pool: pool.key(),
            paused,
        });

        msg!("Pool {} paused: {}", pool.key(), paused);
        Ok(())
    }

    /// Hands the pool's admin role to `new_authority`, so the pause key can be
    /// rotated onto a new multisig without redeploying the pool.
    /// Buys an exact amount of output, paying at most `max_amount_in`. The
    /// mirror of [`swap`](Self::swap): the bin walk stops when the output is
    /// filled and the whole trade reverts if the input requirement exceeds the
    /// cap. The fee is grossed up on the net input the walk requires and
    /// credited to the starting bin, exactly as an exact-input trade does.
    pub fn swap_exact_out<'info>(
        ctx: Context<'info, Swap<'info>>,
        amount_out: u64,
        max_amount_in: u64,
        is_a_to_b: bool,
        trade_id: u64,
    ) -> Result<()> {
        require!(amount_out > 0, ErrorCode::ZeroAmount);
        require!(max_amount_in > 0, ErrorCode::ZeroAmount);
        require!(!ctx.accounts.pool.paused, ErrorCode::PoolPaused);

        // Same rail policy as `swap`.
        let pool_key = ctx.accounts.pool.key();
        let settlement_on = ctx.accounts.pool.hooks_authority != Pubkey::default();
        if ctx.accounts.pool.kyc_config != Pubkey::default() {
            let kyc_config = ctx
                .accounts
                .kyc_config
                .as_ref()
                .ok_or(ErrorCode::RailAccountUnexpected)?;
            require_keys_eq!(
                kyc_config.key(),
                ctx.accounts.pool.kyc_config,
                ErrorCode::WrongKycConfig
            );
        } else {
            require!(
                ctx.accounts.kyc_config.is_none(),
                ErrorCode::RailAccountUnexpected
            );
            require_keys_eq!(
                ctx.accounts.user_kyc_account.key(),
                crate::ID,
                ErrorCode::RailAccountUnexpected
            );
        }
        if ctx.accounts.pool.oracle_state != Pubkey::default() {
            let oracle_state = ctx
                .accounts
                .oracle_state
                .as_ref()
                .ok_or(ErrorCode::RailAccountUnexpected)?;
            let (expected, _) =
                Pubkey::find_program_address(&[b"oracle", pool_key.as_ref()], &oracle::ID);
            require_keys_eq!(oracle_state.key(), expected, ErrorCode::WrongOracleState);
        } else {
            require!(
                ctx.accounts.oracle_state.is_none(),
                ErrorCode::RailAccountUnexpected
            );
        }
        if settlement_on {
            let (expected_hooks, _) =
                Pubkey::find_program_address(&[b"hook_authority"], &hooks::ID);
            require_keys_eq!(
                ctx.accounts
                    .hooks_authority
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .key(),
                expected_hooks,
                ErrorCode::WrongHooksAuthority
            );
            require!(trade_id != 0, ErrorCode::InvalidTradeId);
        } else {
            require!(trade_id == 0, ErrorCode::InvalidTradeId);
            require!(
                ctx.accounts.hooks_authority.is_none(),
                ErrorCode::RailAccountUnexpected
            );
            for rail in [
                ctx.accounts.settlement_config.as_ref(),
                ctx.accounts.settlement_program.as_ref(),
                ctx.accounts.associated_token_program.as_ref(),
            ] {
                require_keys_eq!(rail.key(), crate::ID, ErrorCode::RailAccountUnexpected);
            }
            require!(
                ctx.accounts.custody_token_account.is_none(),
                ErrorCode::RailAccountUnexpected
            );
            require!(
                ctx.accounts.settlement_vault.is_none(),
                ErrorCode::RailAccountUnexpected
            );
            require!(
                ctx.accounts.settlement_vault_token.is_none(),
                ErrorCode::RailAccountUnexpected
            );
        }

        if ctx.accounts.pool.kyc_config != Pubkey::default() {
            let cpi_accounts = kyc_gate::cpi::accounts::VerifyKyc {
                kyc_config: ctx
                    .accounts
                    .kyc_config
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .to_account_info(),
                user: ctx.accounts.user.to_account_info(),
                user_kyc_account: ctx.accounts.user_kyc_account.to_account_info(),
            };
            kyc_gate::cpi::verify_kyc(CpiContext::new(kyc_gate::ID, cpi_accounts))?;
        }

        if ctx.accounts.pool.oracle_state != Pubkey::default() {
            let start_price = bin_price_raw(
                ctx.accounts.pool.active_bin_id,
                ctx.accounts.pool.bin_step,
                ctx.accounts.pool.decimals_a,
                ctx.accounts.pool.decimals_b,
            )?;
            let (mint_a_key, mint_b_key, pool_bump) = (
                ctx.accounts.pool.mint_a,
                ctx.accounts.pool.mint_b,
                ctx.accounts.pool.bump,
            );
            let bump = [pool_bump];
            let pool_seeds: &[&[u8]] =
                &[POOL_SEED, mint_a_key.as_ref(), mint_b_key.as_ref(), &bump];
            let cpi_accounts = oracle::cpi::accounts::CheckDeviation {
                oracle_state: ctx
                    .accounts
                    .oracle_state
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .to_account_info(),
                pool: ctx.accounts.pool.to_account_info(),
            };
            let signer_seeds: &[&[&[u8]]] = &[pool_seeds];
            let cpi_ctx = CpiContext::new(oracle::ID, cpi_accounts).with_signer(signer_seeds);
            oracle::cpi::check_deviation(cpi_ctx, start_price)?;
        }

        let program_id = ctx.program_id;
        let remaining_accounts = ctx.remaining_accounts;
        let hooks = hook_accounts(program_id, remaining_accounts);
        require!(
            remaining_accounts.iter().any(|a| a.owner == program_id),
            ErrorCode::NoBinArrays
        );

        let pool_bump = ctx.accounts.pool.bump;
        let mint_a_key = ctx.accounts.pool.mint_a;
        let mint_b_key = ctx.accounts.pool.mint_b;
        let dir: i32 = if is_a_to_b { 1 } else { -1 };
        let start_bin_id = ctx.accounts.pool.active_bin_id;
        let net_in: u64;
        let fee: u64;

        {
            let pool = &mut ctx.accounts.pool;
            let mut cursor = start_bin_id;
            let mut active_bin_id = start_bin_id;
            let mut remaining_out: u64 = amount_out;
            let mut started = false;
            let mut net: u128 = 0;
            let mut fee_rate: u128 = 0;

            for account in remaining_accounts.iter() {
                if account.owner != program_id {
                    continue;
                }
                if started && remaining_out == 0 {
                    break;
                }
                require!(account.is_writable, ErrorCode::BinArrayNotWritable);

                let mut array = Account::<BinArray>::try_from(account)?;
                require_keys_eq!(array.pool, pool_key, ErrorCode::WrongBinArrayPool);
                require!(array_is_sized(&array.bins), ErrorCode::InvalidBinArray);

                let expected_index = bin_array_index(cursor);
                require!(
                    array.index == expected_index,
                    ErrorCode::BinArrayIndexMismatch
                );
                let (expected_key, _) = bin_array_pda(&pool_key, expected_index, program_id);
                require_keys_eq!(expected_key, account.key(), ErrorCode::InvalidBinArray);

                if !started {
                    let bin = &array.bins[bin_offset(cursor)];
                    require!(bin.price_x64 > 0, ErrorCode::BinNotInitialized);
                    fee_rate = compute_dynamic_fee(pool, bin)?;
                    started = true;
                }

                let mut cursor_offset = bin_offset(cursor) as i32;
                fill_bins_exact_out(
                    &mut array.bins,
                    &mut cursor_offset,
                    &mut active_bin_id,
                    dir,
                    &mut remaining_out,
                    &mut net,
                )?;
                array.exit(program_id)?;

                if remaining_out == 0 {
                    break;
                }
                cursor = array_first_bin_id(array.index)?
                    .checked_add(cursor_offset)
                    .ok_or(ErrorCode::MathOverflow)?;
            }

            require!(remaining_out == 0, ErrorCode::ExactOutIncomplete);
            require!(fee_rate < BPS_DENOMINATOR, ErrorCode::MathOverflow);
            net_in = u64::try_from(net).map_err(|_| error!(ErrorCode::MathOverflow))?;
            fee = u64::try_from(
                net.checked_mul(fee_rate)
                    .ok_or(ErrorCode::MathOverflow)?
                    .checked_add(
                        BPS_DENOMINATOR
                            .checked_sub(fee_rate)
                            .ok_or(ErrorCode::MathOverflow)?
                            - 1,
                    )
                    .ok_or(ErrorCode::MathOverflow)?
                    / (BPS_DENOMINATOR - fee_rate),
            )
            .map_err(|_| error!(ErrorCode::MathOverflow))?;

            let (_, protocol_cut) = split_protocol_fee(fee, pool.protocol_fee_bps)?;
            if protocol_cut > 0 {
                if is_a_to_b {
                    pool.protocol_fees_owed_a = pool
                        .protocol_fees_owed_a
                        .checked_add(protocol_cut)
                        .ok_or(ErrorCode::MathOverflow)?;
                } else {
                    pool.protocol_fees_owed_b = pool
                        .protocol_fees_owed_b
                        .checked_add(protocol_cut)
                        .ok_or(ErrorCode::MathOverflow)?;
                }
            }
            pool.active_bin_id = active_bin_id;
        }
        let gross = u64::try_from(u128::from(net_in) + u128::from(fee))
            .map_err(|_| error!(ErrorCode::MathOverflow))?;
        require!(gross <= max_amount_in, ErrorCode::MaxAmountInExceeded);

        // Credit the LP share of the fee to the bin that charged it.
        let (lp_fee, _) = split_protocol_fee(fee, ctx.accounts.pool.protocol_fee_bps)?;
        for account in remaining_accounts.iter() {
            if account.owner != program_id {
                continue;
            }
            let mut array = Account::<BinArray>::try_from(account)?;
            if array.index == bin_array_index(start_bin_id) {
                let bin = &mut array.bins[bin_offset(start_bin_id)];
                if is_a_to_b {
                    bin.reserve_a = bin
                        .reserve_a
                        .checked_add(lp_fee)
                        .ok_or(ErrorCode::MathOverflow)?;
                } else {
                    bin.reserve_b = bin
                        .reserve_b
                        .checked_add(lp_fee)
                        .ok_or(ErrorCode::MathOverflow)?;
                }
                array.exit(program_id)?;
                break;
            }
        }

        // Take the gross input. A transfer-fee mint must still net us the
        // amount the curve charged for, or the vault is short and the trade
        // reverts.
        let user = ctx.accounts.user.to_account_info();
        let received = if is_a_to_b {
            transfer_and_measure(
                &ctx.accounts.token_program,
                &ctx.accounts.user_token_a,
                &ctx.accounts.mint_a,
                &mut ctx.accounts.vault_a,
                &user,
                &hooks,
                &[],
                gross,
            )?
        } else {
            transfer_and_measure(
                &ctx.accounts.token_program,
                &ctx.accounts.user_token_b,
                &ctx.accounts.mint_b,
                &mut ctx.accounts.vault_b,
                &user,
                &hooks,
                &[],
                gross,
            )?
        };
        require!(received >= gross, ErrorCode::TransferAmountMismatch);

        let bump = [pool_bump];
        let pool_seeds: &[&[u8]] = &[POOL_SEED, mint_a_key.as_ref(), mint_b_key.as_ref(), &bump];
        let pool_info = ctx.accounts.pool.to_account_info();
        let (out_vault, out_mint) = if is_a_to_b {
            (&ctx.accounts.vault_b, &ctx.accounts.mint_b)
        } else {
            (&ctx.accounts.vault_a, &ctx.accounts.mint_a)
        };

        let received_out = if settlement_on {
            transfer_checked(
                &ctx.accounts.token_program,
                out_vault,
                out_mint,
                ctx.accounts
                    .custody_token_account
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?,
                &pool_info,
                &hooks,
                &[pool_seeds],
                amount_out,
            )?;
            amount_out
        } else if is_a_to_b {
            transfer_and_measure(
                &ctx.accounts.token_program,
                out_vault,
                out_mint,
                &mut ctx.accounts.user_token_b,
                &pool_info,
                &hooks,
                &[pool_seeds],
                amount_out,
            )?
        } else {
            transfer_and_measure(
                &ctx.accounts.token_program,
                out_vault,
                out_mint,
                &mut ctx.accounts.user_token_a,
                &pool_info,
                &hooks,
                &[pool_seeds],
                amount_out,
            )?
        };
        require!(
            received_out >= amount_out,
            ErrorCode::TransferAmountMismatch
        );

        let oracle_on = ctx.accounts.pool.oracle_state != Pubkey::default();
        if oracle_on {
            let settled_price = bin_price_raw(
                ctx.accounts.pool.active_bin_id,
                ctx.accounts.pool.bin_step,
                ctx.accounts.pool.decimals_a,
                ctx.accounts.pool.decimals_b,
            )?;
            let cpi_accounts = oracle::cpi::accounts::RecordObservation {
                oracle_state: ctx
                    .accounts
                    .oracle_state
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .to_account_info(),
                authority: ctx.accounts.pool.to_account_info(),
            };
            let signer_seeds: &[&[&[u8]]] =
                &[&[POOL_SEED, mint_a_key.as_ref(), mint_b_key.as_ref(), &bump]];
            let cpi_ctx = CpiContext::new(oracle::ID, cpi_accounts).with_signer(signer_seeds);
            oracle::cpi::record_observation(cpi_ctx, settled_price)?;
        }

        if settlement_on {
            let output_mint_account = if is_a_to_b {
                ctx.accounts.mint_b.to_account_info()
            } else {
                ctx.accounts.mint_a.to_account_info()
            };
            require_keys_eq!(
                ctx.accounts
                    .custody_token_account
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .key(),
                get_associated_token_address_with_program_id(
                    &ctx.accounts
                        .hooks_authority
                        .as_ref()
                        .ok_or(ErrorCode::RailAccountUnexpected)?
                        .key(),
                    &output_mint_account.key(),
                    &ctx.accounts.token_program.key(),
                ),
                ErrorCode::InvalidCustodyAccount
            );

            let cpi_accounts = hooks::cpi::accounts::AfterSwap {
                hook_authority: ctx
                    .accounts
                    .hooks_authority
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .to_account_info(),
                taker: ctx.accounts.user.to_account_info(),
                amm_vault: ctx
                    .accounts
                    .custody_token_account
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .to_account_info(),
                token_mint: output_mint_account,
                settlement_vault: ctx
                    .accounts
                    .settlement_vault
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .to_account_info(),
                settlement_vault_token: ctx
                    .accounts
                    .settlement_vault_token
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .to_account_info(),
                settlement_config: ctx.accounts.settlement_config.to_account_info(),
                settlement_program: ctx.accounts.settlement_program.to_account_info(),
                token_program: ctx.accounts.token_program.to_account_info(),
                system_program: ctx.accounts.system_program.to_account_info(),
            };
            let cpi_ctx =
                CpiContext::new(hooks::ID, cpi_accounts).with_remaining_accounts(hooks.clone());
            hooks::cpi::after_swap(
                cpi_ctx,
                trade_id,
                ctx.accounts.pool.settlement_slots,
                amount_out,
            )?;
        }

        let active_bin_id_after = ctx.accounts.pool.active_bin_id;
        emit!(SwapExecuted {
            pool: ctx.accounts.pool.key(),
            user: ctx.accounts.user.key(),
            is_a_to_b,
            amount_in: gross,
            amount_out,
            active_bin_id_after,
            price_after_x64: bin_price_raw(
                active_bin_id_after,
                ctx.accounts.pool.bin_step,
                ctx.accounts.pool.decimals_a,
                ctx.accounts.pool.decimals_b,
            )?,
            trade_id: if settlement_on { trade_id } else { 0 },
            settlement_routed: settlement_on,
        });

        msg!("Exact-out swap. In: {}, Out: {}", gross, amount_out);
        Ok(())
    }

    /// Transfers a bin position to another wallet (P9). The sender's position
    /// is closed and its shares are moved to the recipient's position for the
    /// same bin, created on first transfer or merged if it already exists.
    ///
    /// A KYC-gated pool gates ownership too: the recipient signs and is
    /// verified against the pool's KYC config before the shares move.
    pub fn transfer_position(ctx: Context<TransferPosition>, bin_id: i32) -> Result<()> {
        let from = ctx.accounts.from.key();
        let to = ctx.accounts.to.key();
        require_keys_neq!(from, to, ErrorCode::PositionTransferToSelf);
        require!(
            ctx.accounts.position.bin_id == bin_id,
            ErrorCode::BinNotInArray
        );

        if ctx.accounts.pool.kyc_config != Pubkey::default() {
            let kyc_config = ctx
                .accounts
                .kyc_config
                .as_ref()
                .ok_or(ErrorCode::RailAccountUnexpected)?;
            require_keys_eq!(
                kyc_config.key(),
                ctx.accounts.pool.kyc_config,
                ErrorCode::WrongKycConfig
            );
            require_keys_eq!(
                ctx.accounts
                    .kyc_program
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .key(),
                kyc_gate::ID,
                ErrorCode::RailAccountUnexpected
            );
            let cpi_accounts = kyc_gate::cpi::accounts::VerifyKyc {
                kyc_config: kyc_config.to_account_info(),
                user: ctx.accounts.to.to_account_info(),
                user_kyc_account: ctx
                    .accounts
                    .recipient_kyc_account
                    .as_ref()
                    .ok_or(ErrorCode::RailAccountUnexpected)?
                    .to_account_info(),
            };
            kyc_gate::cpi::verify_kyc(CpiContext::new(kyc_gate::ID, cpi_accounts))?;
        }

        let position = &mut ctx.accounts.position;
        let moved = position.liquidity_shares;
        position.liquidity_shares = 0;

        let new_position = &mut ctx.accounts.new_position;
        if new_position.owner == Pubkey::default() {
            new_position.pool = ctx.accounts.pool.key();
            new_position.owner = to;
            new_position.bin_id = bin_id;
        } else {
            require!(
                new_position.owner == to
                    && new_position.pool == ctx.accounts.pool.key()
                    && new_position.bin_id == bin_id,
                ErrorCode::BinNotInArray
            );
        }
        new_position.liquidity_shares = new_position
            .liquidity_shares
            .checked_add(moved)
            .ok_or(ErrorCode::MathOverflow)?;

        emit!(PositionTransferred {
            pool: ctx.accounts.pool.key(),
            from,
            to,
            bin_id,
            liquidity_shares: moved,
        });
        msg!("Transferred {} shares from {} to {}", moved, from, to);
        Ok(())
    }

    /// Sets the protocol fee switch (P11): `protocol_fee_bps` is the share of
    /// each LP fee diverted to `recipient`, in basis points of that fee.
    pub fn set_protocol_fee(
        ctx: Context<Admin>,
        protocol_fee_bps: u16,
        recipient: Pubkey,
    ) -> Result<()> {
        require!(
            u128::from(protocol_fee_bps) <= BPS_DENOMINATOR,
            ErrorCode::ProtocolFeeTooHigh
        );
        require_keys_neq!(recipient, Pubkey::default(), ErrorCode::InvalidAuthority);

        let pool = &mut ctx.accounts.pool;
        pool.protocol_fee_bps = protocol_fee_bps;
        pool.protocol_fee_recipient = recipient;

        emit!(ProtocolFeeUpdated {
            pool: pool.key(),
            protocol_fee_bps,
            recipient,
        });
        msg!("Protocol fee: {} bps to {}", protocol_fee_bps, recipient);
        Ok(())
    }

    /// Pays accrued protocol fees to the recipient's token accounts. Anyone may
    /// crank it; the destination is fixed by pool state.
    pub fn collect_protocol_fees<'info>(
        ctx: Context<'info, CollectProtocolFees<'info>>,
    ) -> Result<()> {
        let pool = &mut ctx.accounts.pool;
        let (owed_a, owed_b) = (pool.protocol_fees_owed_a, pool.protocol_fees_owed_b);
        if owed_a == 0 && owed_b == 0 {
            msg!("No protocol fees to collect");
            return Ok(());
        }
        pool.protocol_fees_owed_a = 0;
        pool.protocol_fees_owed_b = 0;

        let (pool_key, mint_a_key, mint_b_key, pool_bump) =
            (pool.key(), pool.mint_a, pool.mint_b, pool.bump);
        let recipient = pool.protocol_fee_recipient;
        let pool_seeds: &[&[u8]] = &[
            POOL_SEED,
            mint_a_key.as_ref(),
            mint_b_key.as_ref(),
            &[pool_bump],
        ];
        let pool_info = ctx.accounts.pool.to_account_info();
        let hooks = hook_accounts(ctx.program_id, ctx.remaining_accounts);

        if owed_a > 0 {
            transfer_checked(
                &ctx.accounts.token_program,
                &ctx.accounts.vault_a,
                &ctx.accounts.mint_a,
                &ctx.accounts.recipient_token_a.to_account_info(),
                &pool_info,
                &hooks,
                &[pool_seeds],
                owed_a,
            )?;
        }
        if owed_b > 0 {
            transfer_checked(
                &ctx.accounts.token_program,
                &ctx.accounts.vault_b,
                &ctx.accounts.mint_b,
                &ctx.accounts.recipient_token_b.to_account_info(),
                &pool_info,
                &hooks,
                &[pool_seeds],
                owed_b,
            )?;
        }

        emit!(ProtocolFeesCollected {
            pool: pool_key,
            recipient,
            amount_a: owed_a,
            amount_b: owed_b,
        });
        msg!("Collected {} A and {} B of protocol fees", owed_a, owed_b);
        Ok(())
    }

    /// Starts a two-step rotation of the pool's admin role.
    ///
    /// The current authority signs the proposal; the incoming key is recorded in
    /// the pool's own `[b"pending-authority", pool]` PDA together with the slot
    /// it may accept from, and nothing changes until that key calls
    /// `accept_authority`. A wrong-but-valid address is therefore recoverable:
    /// `cancel_authority_proposal` clears it before the successor has accepted.
    ///
    /// The successor is taken as a plain key rather than a signer so a multisig
    /// vault PDA (which cannot sign a transaction) can be named; it only has to
    /// sign `accept_authority`, which such a vault makes through its own
    /// governance flow. `delay_slots` is the timelock before the earliest
    /// acceptance, bounded by `program_governance::MAX_DELAY_SLOTS`; zero is a
    /// handshake without a delay.
    ///
    /// A pool has one pending proposal at a time: a second `propose_authority`
    /// fails while the PDA exists, so the current authority has to cancel first.
    /// An overwrite would silently reset someone else's agreed delay.
    pub fn propose_authority(
        ctx: Context<ProposeAuthority>,
        new_authority: Pubkey,
        delay_slots: u64,
    ) -> Result<()> {
        let pool = &ctx.accounts.pool;
        let caller = ctx.accounts.authority.key();
        let now = Clock::get()?.slot;

        let mut pending =
            stage_authority_proposal(&pool.authority, &caller, &new_authority, delay_slots, now)?;
        pending.bump = ctx.bumps.pending_authority;
        ctx.accounts.pending_authority.set_inner(pending);

        emit!(AuthorityProposed {
            pool: pool.key(),
            current: pool.authority,
            pending: new_authority,
            effective_slot: ctx.accounts.pending_authority.effective_slot,
        });

        msg!(
            "Pool {} authority rotation proposed to {} (effective at slot {})",
            pool.key(),
            new_authority,
            ctx.accounts.pending_authority.effective_slot
        );
        Ok(())
    }

    /// Completes a pending rotation. Only the incoming authority may accept, and
    /// only at or after the proposal's `effective_slot`; the pending account is
    /// closed and its rent goes to the successor.
    ///
    /// The oracle's unpause owner moves here rather than in the proposal: the
    /// successor is only known to be live once it has accepted, and pointing the
    /// oracle at a key that never accepts would leave the old key holding the
    /// only unpause power.
    pub fn accept_authority<'info>(ctx: Context<'info, AcceptAuthority<'info>>) -> Result<()> {
        let now = Clock::get()?.slot;
        let signer = ctx.accounts.authority.key();
        let new_authority = ctx.accounts.pending_authority.new_authority;

        apply_authority_proposal(&ctx.accounts.pending_authority, &signer, now)?;

        // Keep the oracle's unpause owner in step with the pool authority (see
        // `clmm::accept_authority`). A wired pool passes `[oracle_state,
        // oracle_program]` as remaining accounts; the pool PDA signs the CPI.
        let oracle_state_key = ctx.accounts.pool.oracle_state;
        if oracle_state_key != Pubkey::default() {
            let oracle_state = ctx
                .remaining_accounts
                .first()
                .ok_or(ErrorCode::WrongOracleState)?;
            let oracle_program = ctx
                .remaining_accounts
                .get(1)
                .ok_or(ErrorCode::WrongOracleState)?;
            require_keys_eq!(
                oracle_state.key(),
                oracle_state_key,
                ErrorCode::WrongOracleState
            );
            require_keys_eq!(
                oracle_program.key(),
                oracle::ID,
                ErrorCode::WrongOracleState
            );

            let mint_a_key = ctx.accounts.pool.mint_a;
            let mint_b_key = ctx.accounts.pool.mint_b;
            let pool_bump = [ctx.accounts.pool.bump];
            let pool_seeds: &[&[u8]] = &[
                POOL_SEED,
                mint_a_key.as_ref(),
                mint_b_key.as_ref(),
                &pool_bump,
            ];
            let signer_seeds: &[&[&[u8]]] = &[pool_seeds];
            let cpi_accounts = oracle::cpi::accounts::SetOwner {
                oracle_state: oracle_state.to_account_info(),
                pool: ctx.accounts.pool.to_account_info(),
            };
            let cpi_ctx = CpiContext::new_with_signer(oracle::ID, cpi_accounts, signer_seeds);
            oracle::cpi::set_owner(cpi_ctx, new_authority)?;
        }

        let pool = &mut ctx.accounts.pool;
        let previous = pool.authority;
        pool.authority = new_authority;
        emit!(AuthorityUpdated {
            pool: pool.key(),
            previous,
            current: new_authority,
        });

        msg!("Pool {} authority: {}", pool.key(), new_authority);
        Ok(())
    }

    /// Cancels a pending rotation before it is accepted. Only the current
    /// authority can call this; the pending account is closed and its rent
    /// returns to the current authority.
    pub fn cancel_authority_proposal(ctx: Context<CancelAuthorityProposal>) -> Result<()> {
        let pool = &ctx.accounts.pool;

        require_keys_eq!(
            pool.authority,
            ctx.accounts.authority.key(),
            ErrorCode::Unauthorized
        );

        emit!(AuthorityProposalCancelled {
            pool: pool.key(),
            pending: ctx.accounts.pending_authority.new_authority,
        });

        msg!(
            "Pool {} authority proposal for {} cancelled",
            pool.key(),
            ctx.accounts.pending_authority.new_authority
        );
        Ok(())
    }
}

// -----------------------------------------------------------------------
// BIN INDEXING
//
// A bin array owns a contiguous run of `BINS_PER_ARRAY` bin ids, so bin ids
// below zero belong to array -1 and up, exactly like Meteora's DLMM. Both
// helpers use Euclidean division, which is what keeps bin -1 at offset
// BINS_PER_ARRAY - 1 of array -1 rather than in array 0.
// -----------------------------------------------------------------------

/// Array that holds `bin_id`.
fn bin_array_index(bin_id: i32) -> i64 {
    (bin_id as i64).div_euclid(BINS_PER_ARRAY as i64)
}

/// Position of `bin_id` inside its array.
fn bin_offset(bin_id: i32) -> usize {
    (bin_id as i64).rem_euclid(BINS_PER_ARRAY as i64) as usize
}

/// Lowest bin id of an array.
fn array_first_bin_id(array_index: i64) -> Result<i32> {
    let first = array_index
        .checked_mul(BINS_PER_ARRAY as i64)
        .ok_or(ErrorCode::MathOverflow)?;
    i32::try_from(first).map_err(|_| error!(ErrorCode::MathOverflow))
}

/// Canonical address of a pool's bin array.
fn bin_array_pda(pool: &Pubkey, index: i64, program_id: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(
        &[BIN_ARRAY_SEED, pool.as_ref(), &index.to_le_bytes()],
        program_id,
    )
}

/// Whether a bin array holds the expected number of bins. Guards the indexing
/// below against a corrupted or hand-made account.
fn array_is_sized(bins: &[Bin]) -> bool {
    bins.len() == BINS_PER_ARRAY
}

/// Prices every bin of an array, in raw token units.
///
/// The array's first bin is priced exactly, and the rest are stepped from it by
/// the bin's own price ratio. That costs one multiplication per bin instead of a
/// full tick conversion, which matters because these run inside an instruction.
fn priced_bins(
    array_index: i64,
    bin_step: u16,
    decimals_a: u8,
    decimals_b: u8,
) -> Result<Vec<Bin>> {
    let first_bin_id = array_first_bin_id(array_index)?;
    // Bin 1 spans exactly one bin step above parity, so it is the step ratio.
    let step_price = calculate_bin_price(1, bin_step)?;

    let first_price = calculate_bin_price(first_bin_id, bin_step)?;
    let mut price_x64 = price_in_raw_units(first_price, decimals_a, decimals_b)?;
    let mut bins = Vec::with_capacity(BINS_PER_ARRAY);
    for offset in 0..BINS_PER_ARRAY {
        if offset > 0 {
            price_x64 = math_core::mul_shr(price_x64, step_price)
                .map_err(|_| error!(ErrorCode::MathOverflow))?;
        }
        bins.push(Bin {
            price_x64,
            reserve_a: 0,
            reserve_b: 0,
            supply: 0,
        });
    }
    Ok(bins)
}

// -----------------------------------------------------------------------
// INTERNAL FUNCTIONS
//
// These are plain free functions: the `#[program]` macro treats every function
// declared inside the program module as an instruction handler (or, with three
// named arguments, as the fallback handler), so helpers cannot live in there.
// -----------------------------------------------------------------------

/// Q64.64 price of a bin in whole tokens, i.e. whole token A per whole token B
/// at that bin: `1.0001 ^ (bin_id * bin_step)`.
///
/// `math_core` ticks are one basis point wide (`1.0001^tick`), so a bin of
/// `bin_step` basis points spans `bin_step` ticks. Note that this compounds
/// `bin_step` times rather than multiplying a linear `bin_step / 10_000` step, so
/// a 100 bps bin is 1.010049 above parity, not 1.01.
///
/// This is the price a human would quote. Bins store `price_in_raw_units` of it,
/// which is the form the rest of the program can consume directly.
fn calculate_bin_price(bin_id: i32, bin_step: u16) -> Result<u128> {
    let tick = bin_id
        .checked_mul(bin_step as i32)
        .ok_or(ErrorCode::MathOverflow)?;
    let sqrt_price =
        math_core::sqrt_price_at_tick(tick).map_err(|_| error!(ErrorCode::MathOverflow))?;
    math_core::price_from_sqrt_price(sqrt_price).map_err(|_| error!(ErrorCode::MathOverflow))
}

/// Converts a whole-token price into the raw-unit price bins store, by
/// `10 ^ (decimals_a - decimals_b)`.
///
/// A whole token of A is `10^decimals_a` raw units and a whole token of B is
/// `10^decimals_b`, so the price of one raw unit of B in raw units of A is the
/// whole-token price scaled by that factor. A 6-decimal stablecoin quoted
/// against a 9-decimal token needs a price a thousand times smaller, because one
/// raw unit of the 9-decimal token is a thousandth of a raw unit of the
/// stablecoin. Skipping this is what would make the two sides of a bin worth
/// wildly different amounts.
///
/// Scaling up is exact; scaling down can only be represented to the nearest
/// Q64.64 value and rounds down, which is under one part in 10^19.
fn price_in_raw_units(price_x64: u128, decimals_a: u8, decimals_b: u8) -> Result<u128> {
    require!(
        decimals_a <= MAX_MINT_DECIMALS && decimals_b <= MAX_MINT_DECIMALS,
        ErrorCode::UnsupportedDecimals
    );

    let diff = decimals_a.abs_diff(decimals_b);
    if diff == 0 {
        return Ok(price_x64);
    }
    let factor = 10u64
        .checked_pow(diff as u32)
        .ok_or(ErrorCode::UnsupportedDecimals)?;
    let factor = math_core::from_u64(factor);

    let scaled = if decimals_a > decimals_b {
        math_core::mul_shr(price_x64, factor)
    } else {
        math_core::div_shr(price_x64, factor)
    };
    scaled.map_err(|_| error!(ErrorCode::MathOverflow))
}

/// Value of `(amount_a, amount_b)` in token A, in Q64.64.
///
/// Both amounts are raw token units and `price_x64` is the bin's raw-unit price,
/// so the two legs are directly comparable no matter what decimals the mints
/// use. The result is in raw A units, which is what shares are denominated in.
///
/// Single-sided pricing (L-6, accepted): shares are denominated in token A
/// only, so for a bin composed almost entirely of token B all of the deposit
/// and withdrawal rounding error lands on the A leg. The round-up-on-deposit /
/// round-down-on-withdrawal split means the error always favours the pool,
/// never the user, so this is awareness-only.
fn value_in_a(amount_a: u64, amount_b: u64, price_x64: u128) -> Result<u128> {
    let a = (amount_a as u128)
        .checked_mul(math_core::Q64)
        .ok_or(ErrorCode::MathOverflow)?;
    let b = (amount_b as u128)
        .checked_mul(price_x64)
        .ok_or(ErrorCode::MathOverflow)?;
    a.checked_add(b)
        .ok_or_else(|| error!(ErrorCode::MathOverflow))
}

/// `reserve * shares / supply`, rounded down and range-checked against `u64`.
fn share_of(reserve: u64, shares: u128, supply: u128) -> Result<u64> {
    let share = (reserve as u128)
        .checked_mul(shares)
        .ok_or(ErrorCode::MathOverflow)?
        .checked_div(supply)
        .ok_or(ErrorCode::MathOverflow)?;
    u64::try_from(share).map_err(|_| error!(ErrorCode::MathOverflow))
}

/// Dynamic fee in basis points: the pool's base fee plus a utilization penalty
/// that grows while a bin is one-sided, which is when LPs are most exposed.
/// Split a fee into the LP share and the protocol's cut (P11). The cut rounds
/// down, so the vault can never be short.
fn split_protocol_fee(fee: u64, protocol_fee_bps: u16) -> Result<(u64, u64)> {
    let cut = u128::from(fee)
        .checked_mul(u128::from(protocol_fee_bps))
        .ok_or(ErrorCode::MathOverflow)?
        / BPS_DENOMINATOR;
    let cut = u64::try_from(cut).map_err(|_| error!(ErrorCode::MathOverflow))?;
    Ok((fee.checked_sub(cut).ok_or(ErrorCode::MathOverflow)?, cut))
}

fn compute_dynamic_fee(pool: &Pool, bin: &Bin) -> Result<u128> {
    let utilization = if bin.reserve_a > 0 && bin.reserve_b > 0 {
        50u128 // balanced bin
    } else {
        90u128 // imbalanced bin
    };

    // fee = base_fee + base_fee * utilization / 100
    let fee = (pool.base_fee_bps as u128)
        .checked_mul(utilization)
        .ok_or(ErrorCode::MathOverflow)?
        .checked_div(100)
        .ok_or(ErrorCode::MathOverflow)?
        .checked_add(pool.base_fee_bps as u128)
        .ok_or(ErrorCode::MathOverflow)?;

    Ok(fee)
}

/// The raw-unit Q64.64 price of `bin_id` for a pool with this step and
/// decimals, recomputed from pure math instead of read from an account.
///
/// Bin arrays price every bin deterministically at creation
/// (`priced_bins`), and afterwards only reserves move - so the oracle rail
/// can quote the active bin's price without an account read, exactly as
/// `swap` sees it. This walk replicates `priced_bins` bit for bit: the
/// array's first bin is priced exactly and every later bin compounds one
/// `mul_shr` per bin step. (Chained multiplications round differently from
/// a single direct `1.0001^(tick)` evaluation, which is why this does not
/// just call `calculate_bin_price(bin_id)`.)
fn bin_price_raw(bin_id: i32, bin_step: u16, decimals_a: u8, decimals_b: u8) -> Result<u128> {
    let first = array_first_bin_id(bin_array_index(bin_id))?;
    let step_price = calculate_bin_price(1, bin_step)?;

    let mut price = price_in_raw_units(
        calculate_bin_price(first, bin_step)?,
        decimals_a,
        decimals_b,
    )?;
    for _ in first..bin_id {
        price =
            math_core::mul_shr(price, step_price).map_err(|_| error!(ErrorCode::MathOverflow))?;
    }
    Ok(price)
}

/// Output a bin would pay for `amount_in`, rounded down so the pool never pays
/// out more than the price says. `is_a_to_b` sells A for B.
fn quote_out(bin: &Bin, amount_in: u64, is_a_to_b: bool) -> Result<u128> {
    // Selling A: out B = in A * Q64 / price. Selling B: out A = in B * price / Q64.
    let (factor, divisor) = if is_a_to_b {
        (math_core::Q64, bin.price_x64)
    } else {
        (bin.price_x64, math_core::Q64)
    };
    require!(divisor > 0, ErrorCode::BinNotInitialized);

    Ok((amount_in as u128)
        .checked_mul(factor)
        .ok_or(ErrorCode::MathOverflow)?
        / divisor)
}

/// Input a bin needs to pay out `amount_out`, rounded up, which is the exact
/// amount that drains the bin when the fill is quoted with `quote_out`.
fn required_in_for_out(bin: &Bin, amount_out: u64, is_a_to_b: bool) -> Result<u64> {
    let (factor, divisor) = if is_a_to_b {
        (bin.price_x64, math_core::Q64)
    } else {
        (math_core::Q64, bin.price_x64)
    };
    require!(divisor > 0, ErrorCode::BinNotInitialized);

    let product = (amount_out as u128)
        .checked_mul(factor)
        .ok_or(ErrorCode::MathOverflow)?;
    let needed = product
        .checked_add(divisor - 1)
        .ok_or(ErrorCode::MathOverflow)?
        .checked_div(divisor)
        .ok_or(ErrorCode::MathOverflow)?;

    u64::try_from(needed).map_err(|_| error!(ErrorCode::MathOverflow))
}

/// Fills `remaining` against the bins of one array, starting at `cursor` and
/// moving in `dir` (+1 when selling A, -1 when selling B).
///
/// Each bin pays what it holds: a bin with enough of the output token fills the
/// rest of the trade at its fixed price, and a bin without enough is drained to
/// exactly zero and the walk continues past it. Bins that hold none of the
/// output token are skipped without moving the active bin, so the pool's price
/// only moves for liquidity that was actually traded.
///
/// `cursor` is left either on the bin that filled the trade, or just past the
/// edge of the array - one more than the last offset, or -1 - meaning the caller
/// must continue the walk in the neighbouring array. `active` is left on the last
/// bin that took part, which is always a bin from a validated array.
fn fill_bins(
    bins: &mut [Bin],
    cursor: &mut i32,
    active: &mut i32,
    dir: i32,
    remaining: &mut u64,
    out_total: &mut u128,
) -> Result<()> {
    while *remaining > 0 {
        if *cursor < 0 || *cursor as usize >= bins.len() {
            return Ok(());
        }

        let bin = &mut bins[*cursor as usize];
        require!(bin.price_x64 > 0, ErrorCode::BinNotInitialized);

        let available = if dir > 0 {
            bin.reserve_b
        } else {
            bin.reserve_a
        };
        if available == 0 {
            *cursor += dir;
            continue;
        }

        let quoted = quote_out(bin, *remaining, dir > 0)?;
        if quoted <= available as u128 {
            // The bin can fill the rest of the trade at its price.
            let out = u64::try_from(quoted).map_err(|_| error!(ErrorCode::MathOverflow))?;
            if dir > 0 {
                bin.reserve_a = bin
                    .reserve_a
                    .checked_add(*remaining)
                    .ok_or(ErrorCode::MathOverflow)?;
                bin.reserve_b = bin
                    .reserve_b
                    .checked_sub(out)
                    .ok_or(ErrorCode::MathOverflow)?;
            } else {
                bin.reserve_b = bin
                    .reserve_b
                    .checked_add(*remaining)
                    .ok_or(ErrorCode::MathOverflow)?;
                bin.reserve_a = bin
                    .reserve_a
                    .checked_sub(out)
                    .ok_or(ErrorCode::MathOverflow)?;
            }
            *out_total += out as u128;
            *remaining = 0;
            *active = *cursor;
            return Ok(());
        }

        // Not enough output in this bin: take exactly what drains it and cross.
        // `required_in_for_out` rounds up and `quote_out` rounds down, so the
        // amount needed is always at most what is left to spend.
        let spend = required_in_for_out(bin, available, dir > 0)?;
        require!(spend <= *remaining, ErrorCode::MathOverflow);

        if dir > 0 {
            bin.reserve_a = bin
                .reserve_a
                .checked_add(spend)
                .ok_or(ErrorCode::MathOverflow)?;
            bin.reserve_b = 0;
        } else {
            bin.reserve_b = bin
                .reserve_b
                .checked_add(spend)
                .ok_or(ErrorCode::MathOverflow)?;
            bin.reserve_a = 0;
        }
        *out_total += available as u128;
        *remaining -= spend;
        *active = *cursor;
        *cursor += dir;
    }
    Ok(())
}

/// Exact-output mirror of [`fill_bins`]: spends whatever input is needed to
/// deliver `remaining_out`, walking the same bins in the same direction and
/// leaving `net_in` as the total input (excluding fees) the fill consumed.
fn fill_bins_exact_out(
    bins: &mut [Bin],
    cursor: &mut i32,
    active: &mut i32,
    dir: i32,
    remaining_out: &mut u64,
    net_in: &mut u128,
) -> Result<()> {
    while *remaining_out > 0 {
        if *cursor < 0 || *cursor as usize >= bins.len() {
            return Ok(());
        }

        let bin = &mut bins[*cursor as usize];
        require!(bin.price_x64 > 0, ErrorCode::BinNotInitialized);

        let available = if dir > 0 {
            bin.reserve_b
        } else {
            bin.reserve_a
        };
        if available == 0 {
            *cursor += dir;
            continue;
        }

        let take = (*remaining_out).min(available);
        let spend = required_in_for_out(bin, take, dir > 0)?;

        if dir > 0 {
            bin.reserve_a = bin
                .reserve_a
                .checked_add(spend)
                .ok_or(ErrorCode::MathOverflow)?;
            bin.reserve_b = bin
                .reserve_b
                .checked_sub(take)
                .ok_or(ErrorCode::MathOverflow)?;
        } else {
            bin.reserve_b = bin
                .reserve_b
                .checked_add(spend)
                .ok_or(ErrorCode::MathOverflow)?;
            bin.reserve_a = bin
                .reserve_a
                .checked_sub(take)
                .ok_or(ErrorCode::MathOverflow)?;
        }

        *net_in = net_in
            .checked_add(u128::from(spend))
            .ok_or(ErrorCode::MathOverflow)?;
        *remaining_out -= take;
        *active = *cursor;

        if *remaining_out > 0 {
            *cursor += dir;
        }
    }
    Ok(())
}

/// The remaining accounts that a Token-2022 transfer hook needs: everything this
/// program does not own. The bin arrays are picked out of the same slice by
/// owner, in the order the swap walks them.
fn hook_accounts<'info>(
    program_id: &Pubkey,
    remaining: &[AccountInfo<'info>],
) -> Vec<AccountInfo<'info>> {
    remaining
        .iter()
        .filter(|account| account.owner != program_id)
        .cloned()
        .collect()
}

/// Transfers `amount` into `to`, returning how much `to` actually gained.
///
/// The delta is measured rather than assumed because Token-2022 transfer-fee
/// extensions can skim part of the amount in flight.
#[allow(clippy::too_many_arguments)]
fn transfer_and_measure<'info>(
    token_program: &Interface<'info, TokenInterface>,
    from: &InterfaceAccount<'info, TokenAccount>,
    mint: &InterfaceAccount<'info, Mint>,
    to: &mut InterfaceAccount<'info, TokenAccount>,
    authority: &AccountInfo<'info>,
    hooks: &[AccountInfo<'info>],
    signer_seeds: &[&[&[u8]]],
    amount: u64,
) -> Result<u64> {
    if amount == 0 {
        return Ok(0);
    }

    let balance_before = to.amount;
    transfer_checked(
        token_program,
        from,
        mint,
        &to.to_account_info(),
        authority,
        hooks,
        signer_seeds,
        amount,
    )?;
    to.reload()?;

    to.amount
        .checked_sub(balance_before)
        .ok_or_else(|| error!(ErrorCode::MathOverflow))
}

/// `transfer_checked` (which validates the mint's decimals) for either the
/// legacy SPL Token program or Token-2022.
///
/// `to` is a plain `AccountInfo` because not every caller holds a typed
/// token account: the settlement rail pays into an unchecked custody
/// account whose type is pinned by address (the hook authority's ATA) and
/// re-validated downstream by the settlement program. The token program
/// itself still verifies the account is a token account of `mint`.
///
/// Token-2022 mints may carry a transfer hook, and the hook's extra accounts
/// must be appended to the transfer instruction itself - Anchor's
/// `transfer_checked` CPI does not do that, so those accounts (supplied by the
/// caller as remaining accounts) are added here.
#[allow(clippy::too_many_arguments)]
fn transfer_checked<'info>(
    token_program: &Interface<'info, TokenInterface>,
    from: &InterfaceAccount<'info, TokenAccount>,
    mint: &InterfaceAccount<'info, Mint>,
    to: &AccountInfo<'info>,
    authority: &AccountInfo<'info>,
    hooks: &[AccountInfo<'info>],
    signer_seeds: &[&[&[u8]]],
    amount: u64,
) -> Result<()> {
    // Only Token-2022 can have hooks, so only there do we need to hand-build the
    // instruction with the hook accounts appended.
    if token_program.key() == token_interface::ID && !hooks.is_empty() {
        let mut ix = token_interface::spl_token_2022::instruction::transfer_checked(
            token_program.key,
            &from.key(),
            &mint.key(),
            &to.key(),
            &authority.key(),
            &[],
            amount,
            mint.decimals,
        )?;
        ix.accounts.extend(hooks.iter().map(|account| {
            if account.is_writable {
                AccountMeta::new(*account.key, false)
            } else {
                AccountMeta::new_readonly(*account.key, false)
            }
        }));

        let mut infos: Vec<AccountInfo<'info>> = vec![
            from.to_account_info(),
            mint.to_account_info(),
            to.clone(),
            authority.clone(),
        ];
        infos.extend_from_slice(hooks);

        invoke_signed(&ix, &infos, signer_seeds)?;
        return Ok(());
    }

    token_interface::transfer_checked(
        CpiContext::new_with_signer(
            token_program.key(),
            TransferChecked {
                from: from.to_account_info(),
                mint: mint.to_account_info(),
                to: to.clone(),
                authority: authority.clone(),
            },
            signer_seeds,
        ),
        amount,
        mint.decimals,
    )
}

// -----------------------------------------------------------------------
// EVENTS
// -----------------------------------------------------------------------

// Typed events (catalog: `docs/features.md` §5.5), emitted through
// `sol_log_data`. Bins hold cumulative reserves and a position holds one share
// count, so a swap tape and per-deposit history exist nowhere in account state.
// See `docs/features.md` for the catalog.

/// A pool was created with its active bin array and rails fixed.
#[event]
pub struct PoolInitialized {
    pub pool: Pubkey,
    pub mint_a: Pubkey,
    pub mint_b: Pubkey,
    pub active_bin_id: i32,
    pub bin_step: u16,
    pub base_fee_bps: u16,
    pub authority: Pubkey,
    /// `Pubkey::default()` for a rail that is off.
    pub kyc_config: Pubkey,
    pub oracle_state: Pubkey,
    pub hooks_authority: Pubkey,
    pub settlement_slots: u64,
}

/// One bin array was priced and created, widening the tradable band.
#[event]
pub struct BinArrayInitialized {
    pub pool: Pubkey,
    pub index: i64,
}

/// Liquidity was added to a bin.
#[event]
pub struct LiquidityAdded {
    pub pool: Pubkey,
    pub position: Pubkey,
    pub owner: Pubkey,
    pub bin_id: i32,
    /// What the vaults received, net of any Token-2022 transfer fee.
    pub amount_a: u64,
    pub amount_b: u64,
    /// LP shares minted for this deposit.
    pub shares: u128,
}

/// LP shares were burned and the proportional reserves paid out.
#[event]
pub struct LiquidityRemoved {
    pub pool: Pubkey,
    pub position: Pubkey,
    pub owner: Pubkey,
    pub bin_id: i32,
    pub amount_a: u64,
    pub amount_b: u64,
    pub shares: u128,
}

/// A swap across bins. `amount_in` is the requested input (the fee is taken
/// from it on arrival) and the price fields are the pool's state after the
/// trade.
#[event]
pub struct SwapExecuted {
    pub pool: Pubkey,
    pub user: Pubkey,
    pub is_a_to_b: bool,
    pub amount_in: u64,
    pub amount_out: u64,
    pub active_bin_id_after: i32,
    pub price_after_x64: u128,
    /// The settlement id when the output was routed, `0` otherwise.
    pub trade_id: u64,
    pub settlement_routed: bool,
}

/// The pool's pause flag changed. Withdrawals stay open.
#[event]
pub struct PausedSet {
    pub pool: Pubkey,
    pub paused: bool,
}

/// The pool's admin role rotated (and the oracle's unpause owner with it).
#[event]
pub struct AuthorityUpdated {
    pub pool: Pubkey,
    pub previous: Pubkey,
    pub current: Pubkey,
}

/// A two-step authority rotation was started for a pool; it is not in effect
/// yet. `effective_slot` is the earliest slot `accept_authority` may succeed.
#[event]
pub struct AuthorityProposed {
    pub pool: Pubkey,
    pub current: Pubkey,
    pub pending: Pubkey,
    pub effective_slot: u64,
}

/// A pending rotation was cancelled by the current authority before it was
/// accepted.
#[event]
pub struct AuthorityProposalCancelled {
    pub pool: Pubkey,
    pub pending: Pubkey,
}

/// The protocol fee switch changed.
#[event]
pub struct ProtocolFeeUpdated {
    pub pool: Pubkey,
    pub protocol_fee_bps: u16,
    pub recipient: Pubkey,
}

/// Accrued protocol fees were paid to the recipient.
#[event]
pub struct ProtocolFeesCollected {
    pub pool: Pubkey,
    pub recipient: Pubkey,
    pub amount_a: u64,
    pub amount_b: u64,
}

/// A position moved to another wallet.
#[event]
pub struct PositionTransferred {
    pub pool: Pubkey,
    pub from: Pubkey,
    pub to: Pubkey,
    pub bin_id: i32,
    pub liquidity_shares: u128,
}

// -----------------------------------------------------------------------
// ACCOUNT STRUCTURES
// -----------------------------------------------------------------------

#[account]
pub struct Pool {
    pub mint_a: Pubkey,
    pub mint_b: Pubkey,
    pub bin_step: u16,
    pub base_fee_bps: u16,
    /// Bin the next swap starts in. Moves as trades cross bins.
    pub active_bin_id: i32,
    /// The only account that can pause the pool or rotate itself.
    pub authority: Pubkey,
    /// While paused the pool refuses swaps and deposits. Withdrawals stay open.
    pub paused: bool,
    /// Decimals of the two mints, which set the scale between whole-token prices
    /// and the raw-unit prices bins store. Needed to price new bin arrays.
    pub decimals_a: u8,
    pub decimals_b: u8,
    // -----------------------------------------------------------------
    // Pool-level wiring (all optional; set at `initialize_pool`).
    // -----------------------------------------------------------------
    /// KYC gate config PDA (`kyc_gate::KYC_CONFIG_SEED`). `Pubkey::default()`
    /// means the pool does not require KYC; otherwise every swap CPIs
    /// `kyc_gate::verify_kyc` for the trader first.
    pub kyc_config: Pubkey,
    /// Oracle state PDA (`oracle` program, seed `[b"oracle", pool_key]`).
    /// When set, every swap CPIs `check_deviation` with the price it is about
    /// to trade at and `record_observation` after the trade settles.
    pub oracle_state: Pubkey,
    /// Hooks program authority PDA (`[b"hook_authority"]`). When set, swap
    /// output is NOT paid to the trader: it is routed to a per-trade custody
    /// account owned by this PDA and locked in the T+N settlement escrow.
    pub hooks_authority: Pubkey,
    /// T+N length in slots, relative to the swap slot, for trades routed
    /// through settlement. Only meaningful when `hooks_authority` is set.
    pub settlement_slots: u64,
    pub bump: u8,
    pub vault_a_bump: u8,
    pub vault_b_bump: u8,
    // P11 protocol fee switch. Off by default.
    /// Share of each LP fee diverted to the treasury, in basis points of that
    /// fee (10_000 would divert all of it).
    pub protocol_fee_bps: u16,
    pub protocol_fee_recipient: Pubkey,
    pub protocol_fees_owed_a: u64,
    pub protocol_fees_owed_b: u64,
}

impl Pool {
    pub const LEN: usize = 8
        + 32
        + 32
        + 2
        + 2
        + 4
        + 32
        + 1
        + 1
        + 1
        + 1
        + 32
        + 32
        + 32
        + 8
        + 1
        + 1
        + 1
        + 2
        + 32
        + 8
        + 8;
}

/// One bin's state: a fixed price and the reserves backing it.
///
/// The bin id is implicit - a `Bin` is addressed by its index inside a
/// `BinArray` - which is what lets an array hold a whole band in one account.
#[derive(AnchorSerialize, AnchorDeserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bin {
    /// Raw token A per raw token B, in Q64.64. See `price_in_raw_units`.
    pub price_x64: u128,
    pub reserve_a: u64,
    pub reserve_b: u64,
    /// Total LP shares outstanding for this bin.
    pub supply: u128,
}

impl Bin {
    pub const LEN: usize = 16 + 8 + 8 + 16;
}

/// A contiguous run of bins, from `index * BINS_PER_ARRAY` upwards.
#[account]
#[derive(Debug)]
pub struct BinArray {
    pub pool: Pubkey,
    /// Which run of bin ids this array covers.
    pub index: i64,
    /// Exactly `BINS_PER_ARRAY` bins, ordered by ascending bin id.
    pub bins: Vec<Bin>,
}

impl BinArray {
    /// Discriminator + pool + index + the bins vector's length prefix + the bins.
    pub const LEN: usize = 8 + 32 + 8 + 4 + BINS_PER_ARRAY * Bin::LEN;
}

#[account]
pub struct Position {
    pub pool: Pubkey,
    pub owner: Pubkey,
    pub bin_id: i32,
    pub liquidity_shares: u128,
}

impl Position {
    pub const LEN: usize = 8 + 32 + 32 + 4 + 16;
}

// -----------------------------------------------------------------------
// INSTRUCTION ACCOUNTS
// -----------------------------------------------------------------------

#[derive(Accounts)]
#[instruction(array_index: i64)]
pub struct InitializePool<'info> {
    /// Pays for the pool, its vaults and its first bin array. This is not the
    /// pool's admin - the `authority` in the instruction is.
    #[account(mut)]
    pub payer: Signer<'info>,

    pub mint_a: Box<InterfaceAccount<'info, Mint>>,
    pub mint_b: Box<InterfaceAccount<'info, Mint>>,

    #[account(
        init,
        payer = payer,
        space = Pool::LEN,
        seeds = [POOL_SEED, mint_a.key().as_ref(), mint_b.key().as_ref()],
        bump
    )]
    pub pool: Box<Account<'info, Pool>>,

    /// Bin array holding the pool's first active bin. Created with every bin in
    /// it priced, so liquidity can be added across the band immediately.
    #[account(
        init,
        payer = payer,
        space = BinArray::LEN,
        seeds = [BIN_ARRAY_SEED, pool.key().as_ref(), &array_index.to_le_bytes()],
        bump
    )]
    pub bin_array: Box<Account<'info, BinArray>>,

    /// Pool-owned vault for mint A.
    #[account(
        init,
        payer = payer,
        seeds = [VAULT_A_SEED, pool.key().as_ref(), mint_a.key().as_ref()],
        bump,
        token::mint = mint_a,
        token::authority = pool,
    )]
    pub vault_a: Box<InterfaceAccount<'info, TokenAccount>>,

    /// Pool-owned vault for mint B.
    #[account(
        init,
        payer = payer,
        seeds = [VAULT_B_SEED, pool.key().as_ref(), mint_b.key().as_ref()],
        bump,
        token::mint = mint_b,
        token::authority = pool,
    )]
    pub vault_b: Box<InterfaceAccount<'info, TokenAccount>>,

    /// The pool's oracle state PDA, created here with the pool PDA signing.
    /// Pass this program's own ID in place of the account to leave the rail
    /// off.
    /// Oracle state, created here by the oracle program with the pool signing.
    /// Optional: an off-rail pool passes this program's own ID as the sentinel
    /// (Anchor reads that as `None`, so the `mut` requirement is skipped), while
    /// a wired pool passes the writable `[b"oracle", pool]` PDA.
    /// CHECK: address-pinned to `[b"oracle", pool]` in the handler, then created
    /// by the oracle program's own `initialize` CPI.
    #[account(mut)]
    pub oracle_state: Option<UncheckedAccount<'info>>,

    /// The KYC gate program. Required whenever `kyc_config` is set, so a
    /// pool cannot record a "KYC-required" policy backed by a look-alike
    /// program. Pass the KYC program itself when leaving KYC off.
    pub kyc_program: Option<Program<'info, kyc_gate::program::KycGate>>,

    /// The oracle program, required whenever `oracle_state` is set.
    pub oracle_program: Option<Program<'info, oracle::program::Oracle>>,

    /// The hooks program, required whenever `hooks_authority` is set.
    pub hooks_program: Option<Program<'info, hooks::program::Hooks>>,

    pub token_program: Interface<'info, TokenInterface>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
#[instruction(index: i64)]
pub struct InitializeBinArray<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,

    #[account(
        seeds = [POOL_SEED, pool.mint_a.as_ref(), pool.mint_b.as_ref()],
        bump = pool.bump
    )]
    pub pool: Box<Account<'info, Pool>>,

    #[account(
        init,
        payer = payer,
        space = BinArray::LEN,
        seeds = [BIN_ARRAY_SEED, pool.key().as_ref(), &index.to_le_bytes()],
        bump
    )]
    pub bin_array: Box<Account<'info, BinArray>>,

    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
#[instruction(array_index: i64, bin_id: i32)]
pub struct AddLiquidity<'info> {
    #[account(
        seeds = [POOL_SEED, mint_a.key().as_ref(), mint_b.key().as_ref()],
        bump = pool.bump
    )]
    pub pool: Box<Account<'info, Pool>>,

    #[account(
        mut,
        seeds = [BIN_ARRAY_SEED, pool.key().as_ref(), &array_index.to_le_bytes()],
        bump
    )]
    pub bin_array: Box<Account<'info, BinArray>>,

    #[account(
        init_if_needed,
        payer = user,
        space = Position::LEN,
        seeds = [POSITION_SEED, pool.key().as_ref(), user.key().as_ref(), &bin_id.to_le_bytes()],
        bump
    )]
    pub position: Box<Account<'info, Position>>,

    pub mint_a: Box<InterfaceAccount<'info, Mint>>,
    pub mint_b: Box<InterfaceAccount<'info, Mint>>,

    #[account(
        mut,
        seeds = [VAULT_A_SEED, pool.key().as_ref(), mint_a.key().as_ref()],
        bump = pool.vault_a_bump,
        token::mint = mint_a,
        token::authority = pool,
    )]
    pub vault_a: Box<InterfaceAccount<'info, TokenAccount>>,

    #[account(
        mut,
        seeds = [VAULT_B_SEED, pool.key().as_ref(), mint_b.key().as_ref()],
        bump = pool.vault_b_bump,
        token::mint = mint_b,
        token::authority = pool,
    )]
    pub vault_b: Box<InterfaceAccount<'info, TokenAccount>>,

    // Bound to the signer and to the pool's mints (M-6): the input leg is
    // authorized by `user` signing anyway, but pinning the owner means a
    // mis-wired integrator cannot route the swap output to an account the
    // trader does not control.
    #[account(mut, token::mint = mint_a, token::authority = user)]
    pub user_token_a: Box<InterfaceAccount<'info, TokenAccount>>,

    #[account(mut, token::mint = mint_b, token::authority = user)]
    pub user_token_b: Box<InterfaceAccount<'info, TokenAccount>>,

    #[account(mut)]
    pub user: Signer<'info>,

    pub token_program: Interface<'info, TokenInterface>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
#[instruction(array_index: i64, bin_id: i32)]
pub struct RemoveLiquidity<'info> {
    #[account(
        seeds = [POOL_SEED, mint_a.key().as_ref(), mint_b.key().as_ref()],
        bump = pool.bump
    )]
    pub pool: Box<Account<'info, Pool>>,

    #[account(
        mut,
        seeds = [BIN_ARRAY_SEED, pool.key().as_ref(), &array_index.to_le_bytes()],
        bump
    )]
    pub bin_array: Box<Account<'info, BinArray>>,

    #[account(
        mut,
        seeds = [POSITION_SEED, pool.key().as_ref(), user.key().as_ref(), &bin_id.to_le_bytes()],
        bump
    )]
    pub position: Box<Account<'info, Position>>,

    pub mint_a: Box<InterfaceAccount<'info, Mint>>,
    pub mint_b: Box<InterfaceAccount<'info, Mint>>,

    #[account(
        mut,
        seeds = [VAULT_A_SEED, pool.key().as_ref(), mint_a.key().as_ref()],
        bump = pool.vault_a_bump,
        token::mint = mint_a,
        token::authority = pool,
    )]
    pub vault_a: Box<InterfaceAccount<'info, TokenAccount>>,

    #[account(
        mut,
        seeds = [VAULT_B_SEED, pool.key().as_ref(), mint_b.key().as_ref()],
        bump = pool.vault_b_bump,
        token::mint = mint_b,
        token::authority = pool,
    )]
    pub vault_b: Box<InterfaceAccount<'info, TokenAccount>>,

    // Bound to the signer and to the pool's mints (M-6): the input leg is
    // authorized by `user` signing anyway, but pinning the owner means a
    // mis-wired integrator cannot route the swap output to an account the
    // trader does not control.
    #[account(mut, token::mint = mint_a, token::authority = user)]
    pub user_token_a: Box<InterfaceAccount<'info, TokenAccount>>,

    #[account(mut, token::mint = mint_b, token::authority = user)]
    pub user_token_b: Box<InterfaceAccount<'info, TokenAccount>>,

    #[account(mut)]
    pub user: Signer<'info>,

    pub token_program: Interface<'info, TokenInterface>,
}

#[derive(Accounts)]
pub struct Swap<'info> {
    /// Mutable because the swap moves the active bin.
    #[account(
        mut,
        seeds = [POOL_SEED, mint_a.key().as_ref(), mint_b.key().as_ref()],
        bump = pool.bump
    )]
    pub pool: Box<Account<'info, Pool>>,

    pub mint_a: Box<InterfaceAccount<'info, Mint>>,
    pub mint_b: Box<InterfaceAccount<'info, Mint>>,

    #[account(
        mut,
        seeds = [VAULT_A_SEED, pool.key().as_ref(), mint_a.key().as_ref()],
        bump = pool.vault_a_bump,
        token::mint = mint_a,
        token::authority = pool,
    )]
    pub vault_a: Box<InterfaceAccount<'info, TokenAccount>>,

    #[account(
        mut,
        seeds = [VAULT_B_SEED, pool.key().as_ref(), mint_b.key().as_ref()],
        bump = pool.vault_b_bump,
        token::mint = mint_b,
        token::authority = pool,
    )]
    pub vault_b: Box<InterfaceAccount<'info, TokenAccount>>,

    // Bound to the signer and to the pool's mints (M-6): the input leg is
    // authorized by `user` signing anyway, but pinning the owner means a
    // mis-wired integrator cannot route the swap output to an account the
    // trader does not control.
    #[account(mut, token::mint = mint_a, token::authority = user)]
    pub user_token_a: Box<InterfaceAccount<'info, TokenAccount>>,

    #[account(mut, token::mint = mint_b, token::authority = user)]
    pub user_token_b: Box<InterfaceAccount<'info, TokenAccount>>,

    #[account(mut)]
    pub user: Signer<'info>,

    /// KYC gate config, required iff `pool.kyc_config` is set (pass the pool
    /// PDA itself when the rail is off). The handler checks it against the
    /// pool's recorded policy; the KYC program validates its structure in the
    /// CPI.
    /// CHECK: equality-checked against `pool.kyc_config` in the handler. Optional:
    /// the program-ID sentinel means the rail is off.
    #[account(mut)]
    pub kyc_config: Option<UncheckedAccount<'info>>,

    /// The trader's KYC attestation account, required iff the KYC rail is on.
    /// CHECK: validated inside `kyc_gate::verify_kyc` via CPI.
    pub user_kyc_account: UncheckedAccount<'info>,

    /// Oracle state, required iff `pool.oracle_state` is set. The handler
    /// CPIs `check_deviation` with the pre-trade price and
    /// `record_observation` with the post-trade price.
    /// CHECK: seeds-verified as `[b"oracle", pool]` in the handler. Optional:
    /// the program-ID sentinel means the rail is off.
    #[account(mut)]
    pub oracle_state: Option<UncheckedAccount<'info>>,

    /// Hooks authority PDA, required iff `pool.hooks_authority` is set. Owns
    /// the custody account the swap output is routed into, and **pays for the
    /// escrow** the hooks CPI creates (it is the settlement program's rent
    /// payer), so it has to be writable here or that CPI escalates its
    /// privileges and fails.
    /// CHECK: seeds-verified as the hooks program's `[b"hook_authority"]`
    /// PDA in the handler.
    #[account(mut)]
    pub hooks_authority: Option<UncheckedAccount<'info>>,

    /// The settlement custody account — the hook authority's ATA for the
    /// output mint — required iff the settlement rail is on. It receives the
    /// swap output; the same transaction then routes it into escrow, so its
    /// balance at hook time is exactly this trade's output.
    /// CHECK: address-pinned to the hook authority's ATA in the handler; the
    /// settlement program re-checks it as the escrow's source. Optional: the
    /// program-ID sentinel means the rail is off.
    #[account(mut)]
    pub custody_token_account: Option<UncheckedAccount<'info>>,

    /// The settlement clearinghouse config, required iff the settlement rail
    /// is on. Passed through to the hooks CPI.
    /// CHECK: validated by the settlement program via the hooks CPI.
    pub settlement_config: UncheckedAccount<'info>,

    /// The settlement program, required iff the settlement rail is on.
    /// CHECK: validated by the hooks program (typed `Program<Settlement>`).
    pub settlement_program: UncheckedAccount<'info>,

    /// The settlement vault PDA for `trade_id`, required iff the settlement
    /// rail is on. The hooks program re-derives and checks it.
    /// CHECK: seeds-verified by the hooks program against `trade_id`. Optional:
    /// the program-ID sentinel means the rail is off.
    #[account(mut)]
    pub settlement_vault: Option<UncheckedAccount<'info>>,

    /// The escrow token account of the settlement vault PDA, required iff
    /// the settlement rail is on. Created by the settlement program.
    /// CHECK: address-pinned to the vault's ATA by the hooks program. Optional:
    /// the program-ID sentinel means the rail is off.
    #[account(mut)]
    pub settlement_vault_token: Option<UncheckedAccount<'info>>,

    /// The associated-token program. Part of the settlement rail's account list:
    /// the rail-off branch pins it to the program-ID sentinel like the other rail
    /// accounts. The rail itself no longer needs it - a settlement escrow is a
    /// PDA of the settlement program, not the vault's ATA, so the settlement
    /// program creates it with the system and token programs - but the account
    /// stays in the list to keep the wired pools' instruction layout unchanged.
    /// CHECK: pinned to this program's ID when the settlement rail is off.
    pub associated_token_program: UncheckedAccount<'info>,

    /// The KYC gate program, required whenever the KYC rail is on. The handler
    /// CPIs into it, and a CPI target has to appear in the instruction's account
    /// list for the runtime to resolve it.
    pub kyc_program: Option<Program<'info, kyc_gate::program::KycGate>>,

    /// The oracle program, required whenever the oracle rail is on. Both oracle
    /// CPIs (`check_deviation`, `record_observation`) go through it.
    pub oracle_program: Option<Program<'info, oracle::program::Oracle>>,

    /// The hooks program, required whenever the settlement rail is on (it is the
    /// program that locks the output in escrow).
    pub hooks_program: Option<Program<'info, hooks::program::Hooks>>,

    pub token_program: Interface<'info, TokenInterface>,
    pub system_program: Program<'info, System>,
    // Remaining accounts are, in order:
    // - The `BinArray` accounts the swap walks, in walk order
    // - The transfer-hook accounts, if the mint has a hook
}

#[derive(Accounts)]
pub struct TripOracle<'info> {
    #[account(
        seeds = [POOL_SEED, pool.mint_a.as_ref(), pool.mint_b.as_ref()],
        bump = pool.bump
    )]
    pub pool: Box<Account<'info, Pool>>,

    /// The pool's oracle state PDA. Writable: a trip latches `is_paused`.
    /// CHECK: address-pinned to `[b"oracle", pool]` in the handler.
    #[account(mut)]
    pub oracle_state: UncheckedAccount<'info>,

    /// The oracle program. The CPI target must appear in the instruction's
    /// account list for the runtime to resolve it.
    pub oracle_program: Program<'info, oracle::program::Oracle>,
}

/// Admin-only instructions: the pool's authority and nobody else.
#[derive(Accounts)]
pub struct Admin<'info> {
    #[account(
        mut,
        seeds = [POOL_SEED, pool.mint_a.as_ref(), pool.mint_b.as_ref()],
        bump = pool.bump,
        has_one = authority
    )]
    pub pool: Box<Account<'info, Pool>>,

    pub authority: Signer<'info>,
}

/// A pool's in-flight authority rotation, at `[b"pending-authority", pool]`.
/// It exists only between `propose_authority` and either `accept_authority` or
/// `cancel_authority_proposal`, so its presence is the "a proposal is pending"
/// state. Keyed by the pool rather than by the program, which is what lets two
/// pools rotate to different successors at the same time.
#[account]
#[derive(Debug)]
pub struct PendingAuthority {
    pub new_authority: Pubkey,
    /// Earliest slot `accept_authority` may succeed.
    pub effective_slot: u64,
    pub bump: u8,
}

impl PendingAuthority {
    pub const LEN: usize = 8 + program_governance::PENDING_AUTHORITY_BODY_LEN;
}

#[derive(Accounts)]
pub struct ProposeAuthority<'info> {
    #[account(
        seeds = [POOL_SEED, pool.mint_a.as_ref(), pool.mint_b.as_ref()],
        bump = pool.bump,
        has_one = authority @ ErrorCode::Unauthorized,
    )]
    pub pool: Box<Account<'info, Pool>>,

    /// The current authority; it pays the pending PDA's rent.
    #[account(mut)]
    pub authority: Signer<'info>,

    #[account(
        init,
        payer = authority,
        space = PendingAuthority::LEN,
        seeds = [program_governance::PENDING_AUTHORITY_SEED, pool.key().as_ref()],
        bump
    )]
    pub pending_authority: Account<'info, PendingAuthority>,

    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct AcceptAuthority<'info> {
    #[account(
        mut,
        seeds = [POOL_SEED, pool.mint_a.as_ref(), pool.mint_b.as_ref()],
        bump = pool.bump,
    )]
    pub pool: Box<Account<'info, Pool>>,

    /// Closed on acceptance; the successor receives the rent.
    #[account(
        mut,
        close = authority,
        seeds = [program_governance::PENDING_AUTHORITY_SEED, pool.key().as_ref()],
        bump = pending_authority.bump
    )]
    pub pending_authority: Account<'info, PendingAuthority>,

    /// Must be the pending successor, and only after the timelock.
    #[account(mut)]
    pub authority: Signer<'info>,
}

#[derive(Accounts)]
pub struct CancelAuthorityProposal<'info> {
    #[account(
        seeds = [POOL_SEED, pool.mint_a.as_ref(), pool.mint_b.as_ref()],
        bump = pool.bump,
        has_one = authority @ ErrorCode::Unauthorized,
    )]
    pub pool: Box<Account<'info, Pool>>,

    /// Receives the closed proposal's rent.
    #[account(mut)]
    pub authority: Signer<'info>,

    #[account(
        mut,
        close = authority,
        seeds = [program_governance::PENDING_AUTHORITY_SEED, pool.key().as_ref()],
        bump = pending_authority.bump
    )]
    pub pending_authority: Account<'info, PendingAuthority>,
}

#[derive(Accounts)]
pub struct CollectProtocolFees<'info> {
    #[account(
        mut,
        seeds = [POOL_SEED, mint_a.key().as_ref(), mint_b.key().as_ref()],
        bump = pool.bump
    )]
    pub pool: Box<Account<'info, Pool>>,

    pub mint_a: Box<InterfaceAccount<'info, Mint>>,
    pub mint_b: Box<InterfaceAccount<'info, Mint>>,

    #[account(
        mut,
        seeds = [VAULT_A_SEED, pool.key().as_ref(), pool.mint_a.as_ref()],
        bump = pool.vault_a_bump,
        token::mint = mint_a,
        token::authority = pool,
    )]
    pub vault_a: Box<InterfaceAccount<'info, TokenAccount>>,

    #[account(
        mut,
        seeds = [VAULT_B_SEED, pool.key().as_ref(), pool.mint_b.as_ref()],
        bump = pool.vault_b_bump,
        token::mint = mint_b,
        token::authority = pool,
    )]
    pub vault_b: Box<InterfaceAccount<'info, TokenAccount>>,

    #[account(
        mut,
        token::authority = pool.protocol_fee_recipient,
        constraint = recipient_token_a.mint == pool.mint_a @ ErrorCode::WrongMint
    )]
    pub recipient_token_a: Box<InterfaceAccount<'info, TokenAccount>>,

    #[account(
        mut,
        token::authority = pool.protocol_fee_recipient,
        constraint = recipient_token_b.mint == pool.mint_b @ ErrorCode::WrongMint
    )]
    pub recipient_token_b: Box<InterfaceAccount<'info, TokenAccount>>,

    pub token_program: Interface<'info, TokenInterface>,
}

#[derive(Accounts)]
#[instruction(bin_id: i32)]
pub struct TransferPosition<'info> {
    #[account(
        seeds = [POOL_SEED, pool.mint_a.as_ref(), pool.mint_b.as_ref()],
        bump = pool.bump
    )]
    pub pool: Box<Account<'info, Pool>>,

    #[account(
        mut,
        close = from,
        seeds = [POSITION_SEED, pool.key().as_ref(), from.key().as_ref(), &bin_id.to_le_bytes()],
        bump,
        constraint = position.owner == from.key() @ ErrorCode::Unauthorized,
    )]
    pub position: Box<Account<'info, Position>>,

    #[account(
        init_if_needed,
        payer = from,
        space = Position::LEN,
        seeds = [POSITION_SEED, pool.key().as_ref(), to.key().as_ref(), &bin_id.to_le_bytes()],
        bump,
    )]
    pub new_position: Box<Account<'info, Position>>,

    #[account(mut)]
    pub from: Signer<'info>,
    pub to: Signer<'info>,
    pub system_program: Program<'info, System>,

    pub kyc_config: Option<UncheckedAccount<'info>>,
    pub recipient_kyc_account: Option<UncheckedAccount<'info>>,
    pub kyc_program: Option<UncheckedAccount<'info>>,
}

/// Validates a `propose_authority` call and returns the pending account to
/// store. Pure so the rotation policy can be unit-tested without a validator.
fn stage_authority_proposal(
    current_authority: &Pubkey,
    caller: &Pubkey,
    new_authority: &Pubkey,
    delay_slots: u64,
    now_slot: u64,
) -> Result<PendingAuthority> {
    require_keys_eq!(*current_authority, *caller, ErrorCode::Unauthorized);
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
    pending: &PendingAuthority,
    signer: &Pubkey,
    now_slot: u64,
) -> Result<()> {
    require_keys_eq!(pending.new_authority, *signer, ErrorCode::Unauthorized);
    require!(
        now_slot >= pending.effective_slot,
        ErrorCode::ProposalNotReady
    );
    Ok(())
}

#[error_code]
pub enum ErrorCode {
    #[msg("Invalid bin step")]
    InvalidBinStep,
    #[msg("Fee too high")]
    FeeTooHigh,
    #[msg("Math overflow")]
    MathOverflow,
    #[msg("Slippage exceeded")]
    SlippageExceeded,
    #[msg("Insufficient liquidity to fill the swap")]
    InsufficientLiquidity,
    #[msg("Bin has no price: its bin array was never initialized")]
    BinNotInitialized,
    #[msg("Amount must be greater than zero")]
    ZeroAmount,
    #[msg("Not enough LP shares")]
    InsufficientShares,
    #[msg("Position does not belong to this owner")]
    Unauthorized,
    #[msg("Pool is paused")]
    PoolPaused,
    #[msg("Mint decimals above the supported maximum")]
    UnsupportedDecimals,
    #[msg("No bin array was supplied to swap through")]
    NoBinArrays,
    #[msg("Bin array does not belong to this pool")]
    WrongBinArrayPool,
    #[msg("Bin array is not the canonical PDA for its index")]
    InvalidBinArray,
    #[msg("Bin arrays must be supplied in the order the swap walks them")]
    BinArrayIndexMismatch,
    #[msg("Bin does not belong to the given bin array")]
    BinNotInArray,
    #[msg("Bin array is too far from the active bin")]
    BinArrayOutOfRange,
    #[msg("Bin array must be passed as writable")]
    BinArrayNotWritable,
    #[msg("Settlement routing policy is inconsistent: hooks authority and settlement slots must be set together")]
    InvalidSettlementSlots,
    #[msg("KYC config account does not match the pool's recorded KYC policy")]
    WrongKycConfig,
    #[msg("Oracle state account does not match the pool's recorded oracle policy")]
    WrongOracleState,
    #[msg("Hooks authority account is not the hooks program's hook_authority PDA")]
    WrongHooksAuthority,
    #[msg("A rail account must be this program's own ID when its rail is disabled")]
    RailAccountUnexpected,
    #[msg("Trade id must be non-zero when settlement routing is on, zero when off")]
    InvalidTradeId,
    #[msg("Oracle deviation threshold must be non-zero when the rail is on, zero when off")]
    InvalidOracleThreshold,
    #[msg("This pool has no oracle configured")]
    OracleNotConfigured,
    #[msg("The new authority cannot be the default pubkey")]
    InvalidAuthority,
    #[msg("Settlement custody account is not the hook authority's ATA for the output mint")]
    InvalidCustodyAccount,
    // P11 / P10 / P9 additions (appended).
    #[msg("Protocol fee exceeds the LP fee it is taken from")]
    ProtocolFeeTooHigh,
    #[msg("The required input exceeds the caller's maximum")]
    MaxAmountInExceeded,
    #[msg("The walk ran out of bins before the exact output was filled")]
    ExactOutIncomplete,
    #[msg("A position cannot be transferred to its current owner")]
    PositionTransferToSelf,
    #[msg("The vault received less than the transfer requested (Token-2022 transfer fee)")]
    TransferAmountMismatch,
    #[msg("Token mint does not match the pool")]
    WrongMint,
    // P16 additions (appended, so no existing code shifts).
    #[msg("The rotation timelock is longer than the protocol maximum")]
    DelayTooLong,
    #[msg("The pending authority proposal is not yet effective")]
    ProposalNotReady,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decodes a Q64.64 value into an `f64` for comparison against a reference.
    fn as_f64(value: u128) -> f64 {
        value as f64 / 2f64.powi(64)
    }

    fn assert_close(actual: u128, expected: f64) {
        let actual = as_f64(actual);
        let relative_error = (actual - expected).abs() / expected;
        assert!(
            relative_error < 1e-9,
            "expected ~{expected}, got {actual} (relative error {relative_error})"
        );
    }

    /// An array of bins with no reserves. Real arrays are priced in full when
    /// they are created, so these are priced at parity.
    fn empty_bins() -> Vec<Bin> {
        vec![
            Bin {
                price_x64: math_core::Q64,
                reserve_a: 0,
                reserve_b: 0,
                supply: 0,
            };
            BINS_PER_ARRAY
        ]
    }

    fn bin_with(price_x64: u128, reserve_a: u64, reserve_b: u64) -> Bin {
        Bin {
            price_x64,
            reserve_a,
            reserve_b,
            supply: 1,
        }
    }

    // -- bin pricing ----------------------------------------------------

    #[test]
    fn bin_zero_is_parity() {
        // Bin 0 is the reference bin, so its price is exactly 1.0.
        assert_eq!(calculate_bin_price(0, 1).unwrap(), math_core::Q64);
        assert_eq!(calculate_bin_price(0, 100).unwrap(), math_core::Q64);
    }

    #[test]
    fn bin_price_steps_one_basis_point_per_tick() {
        // A bin of 10 bps spans 10 ticks, so adjacent bins differ by 1.0001^10.
        let previous = calculate_bin_price(4, 10).unwrap();
        let current = calculate_bin_price(5, 10).unwrap();
        let ratio = as_f64(current) / as_f64(previous);
        assert!(
            (ratio - 1.0001f64.powi(10)).abs() < 1e-9,
            "bin step of 10 bps should be +0.100045%, got {ratio}"
        );
    }

    #[test]
    fn bin_price_is_geometric_not_linear() {
        // A hundred 10 bps steps compound to 1.0001^1000 = 1.1052, which is more
        // than the 1 + 100 * 0.001 = 1.1 that a linear approximation would give.
        let price = calculate_bin_price(100, 10).unwrap();
        assert_close(price, 1.0001f64.powi(1_000));
        assert!(as_f64(price) > 1.1);
    }

    #[test]
    fn negative_bins_price_below_parity() {
        assert_close(calculate_bin_price(-1, 1).unwrap(), 1.0 / 1.0001);
    }

    #[test]
    fn out_of_range_bin_is_rejected() {
        // A bin that maps past the last usable tick cannot be priced.
        assert!(calculate_bin_price(i32::MAX, 100).is_err());
    }

    // -- bin arrays -----------------------------------------------------

    #[test]
    fn bin_arrays_tile_the_number_line() {
        assert_eq!(bin_array_index(0), 0);
        assert_eq!(bin_offset(0), 0);
        assert_eq!(bin_array_index(69), 0);
        assert_eq!(bin_offset(69), 69);
        assert_eq!(bin_array_index(70), 1);
        assert_eq!(bin_offset(70), 0);

        // Negative bins belong to array -1, counted down from its top.
        assert_eq!(bin_array_index(-1), -1);
        assert_eq!(bin_offset(-1), BINS_PER_ARRAY - 1);
        assert_eq!(bin_array_index(-70), -1);
        assert_eq!(bin_offset(-70), 0);
        assert_eq!(bin_array_index(-71), -2);

        // A bin id always maps back to itself through its array and offset.
        for bin_id in -200..200i32 {
            let round_trip =
                array_first_bin_id(bin_array_index(bin_id)).unwrap() + bin_offset(bin_id) as i32;
            assert_eq!(round_trip, bin_id);
        }
    }

    #[test]
    fn priced_bins_span_the_whole_array() {
        let bins = priced_bins(0, 10, 0, 0).unwrap();
        assert_eq!(bins.len(), BINS_PER_ARRAY);
        // Array 0 starts at bin 0, which is parity.
        assert_eq!(bins[bin_offset(0)].price_x64, math_core::Q64);

        // Each step is one bin step of the previous price.
        let ratio = as_f64(bins[1].price_x64) / as_f64(bins[0].price_x64);
        assert!(
            (ratio - 1.0001f64.powi(10)).abs() < 1e-12,
            "expected a 10 bps step, got {ratio}"
        );

        // An array below zero is priced below parity, and every bin in an array
        // is priced so that liquidity can be added anywhere in it.
        let below = priced_bins(-1, 10, 0, 0).unwrap();
        assert_close(below[0].price_x64, 1.0001f64.powi(-700));
        assert!(below.iter().all(|bin| bin.price_x64 > 0));
        assert!(below
            .windows(2)
            .all(|pair| pair[0].price_x64 < pair[1].price_x64));
    }

    // -- quoting and filling --------------------------------------------

    #[test]
    fn value_in_a_uses_the_bin_price() {
        // At parity, 1 000 A plus 500 B is worth 1 500 A (in Q64.64).
        assert_eq!(
            value_in_a(1_000, 500, math_core::Q64).unwrap(),
            1_500 * math_core::Q64
        );
        // B is worth two A each at price 2.0.
        assert_eq!(
            value_in_a(0, 500, 2 * math_core::Q64).unwrap(),
            1_000 * math_core::Q64
        );
    }

    #[test]
    fn quoting_at_parity_is_one_for_one() {
        let bin = bin_with(math_core::Q64, 1_000, 1_000);
        assert_eq!(quote_out(&bin, 100, true).unwrap(), 100);
        assert_eq!(quote_out(&bin, 100, false).unwrap(), 100);
        assert_eq!(required_in_for_out(&bin, 100, true).unwrap(), 100);
    }

    #[test]
    fn quoting_never_pays_out_more_than_the_input_is_worth() {
        // Price 2.0 A per B: selling B yields 2 A each, selling A yields half a B.
        let bin = bin_with(2 * math_core::Q64, 10_000, 10_000);
        assert_eq!(quote_out(&bin, 100, false).unwrap(), 200);
        assert_eq!(quote_out(&bin, 100, true).unwrap(), 50);

        // A price that does not divide evenly must not round in the trader's
        // favour: topping a quote back up always costs at most what was spent.
        let bin = bin_with(3 * math_core::Q64 / 2, 10_000, 10_000);
        for direction in [true, false] {
            for amount_in in 1..=5_000u64 {
                let out = u64::try_from(quote_out(&bin, amount_in, direction).unwrap()).unwrap();
                let needed = required_in_for_out(&bin, out, direction).unwrap();
                assert!(needed <= amount_in, "{needed} needed for {amount_in} spent");
            }
        }
    }

    #[test]
    fn fill_bins_fills_the_active_bin_at_its_price() {
        let mut bins = empty_bins();
        bins[3] = bin_with(math_core::Q64, 1_000, 1_000);

        let mut cursor = 3i32;
        let mut active = 3i32;
        let mut remaining = 100u64;
        let mut out_total = 0u128;
        fill_bins(
            &mut bins,
            &mut cursor,
            &mut active,
            1,
            &mut remaining,
            &mut out_total,
        )
        .unwrap();

        assert_eq!(remaining, 0, "the whole input should be filled");
        assert_eq!(out_total, 100);
        assert_eq!(active, 3, "the active bin stays on the bin that filled");
        assert_eq!(bins[3].reserve_a, 1_100);
        assert_eq!(bins[3].reserve_b, 900);
    }

    #[test]
    fn fill_bins_crosses_when_a_bin_runs_out() {
        let mut bins = empty_bins();
        // The first bin can only pay 100 B, the second has plenty more.
        bins[0] = bin_with(math_core::Q64, 0, 100);
        bins[1] = bin_with(math_core::Q64, 0, 1_000);

        let mut cursor = 0i32;
        let mut active = 0i32;
        let mut remaining = 150u64;
        let mut out_total = 0u128;
        fill_bins(
            &mut bins,
            &mut cursor,
            &mut active,
            1,
            &mut remaining,
            &mut out_total,
        )
        .unwrap();

        assert_eq!(remaining, 0);
        assert_eq!(out_total, 150);
        // The first bin is drained exactly, and it is left holding the A it took.
        assert_eq!(bins[0].reserve_b, 0);
        assert_eq!(bins[0].reserve_a, 100);
        // The rest of the trade filled in the second bin.
        assert_eq!(bins[1].reserve_a, 50);
        assert_eq!(bins[1].reserve_b, 950);
        assert_eq!(active, 1, "the active bin moved with the trade");
        assert_eq!(cursor, 1);
    }

    #[test]
    fn fill_bins_skips_bins_with_nothing_to_pay_out() {
        let mut bins = empty_bins();
        bins[1] = bin_with(math_core::Q64, 0, 100);

        let mut cursor = 0i32;
        let mut active = 0i32;
        let mut remaining = 40u64;
        let mut out_total = 0u128;
        fill_bins(
            &mut bins,
            &mut cursor,
            &mut active,
            1,
            &mut remaining,
            &mut out_total,
        )
        .unwrap();

        assert_eq!(remaining, 0);
        assert_eq!(out_total, 40);
        // The empty bin was crossed without becoming the active bin.
        assert_eq!(active, 1);
        assert_eq!(bins[0].reserve_a, 0);
        assert_eq!(bins[1].reserve_a, 40);
    }

    #[test]
    fn fill_bins_hands_the_rest_of_the_array_back_to_the_caller() {
        // Only the last bin of the array can pay out, and it cannot cover the
        // whole trade: the caller has to continue in the next array.
        let mut bins = empty_bins();
        bins[BINS_PER_ARRAY - 1] = bin_with(math_core::Q64, 0, 10);

        let mut cursor = (BINS_PER_ARRAY - 1) as i32;
        let mut active = 0i32;
        let mut remaining = 50u64;
        let mut out_total = 0u128;
        fill_bins(
            &mut bins,
            &mut cursor,
            &mut active,
            1,
            &mut remaining,
            &mut out_total,
        )
        .unwrap();

        assert_eq!(remaining, 40, "the trade is not finished");
        assert_eq!(out_total, 10);
        assert_eq!(
            cursor, BINS_PER_ARRAY as i32,
            "one past the end of the array"
        );
        assert_eq!(active, (BINS_PER_ARRAY - 1) as i32);
    }

    #[test]
    fn fill_bins_walks_downwards_when_selling_b() {
        let mut bins = empty_bins();
        bins[5] = bin_with(math_core::Q64, 100, 0);
        bins[4] = bin_with(math_core::Q64, 1_000, 0);

        let mut cursor = 5i32;
        let mut active = 5i32;
        let mut remaining = 150u64;
        let mut out_total = 0u128;
        fill_bins(
            &mut bins,
            &mut cursor,
            &mut active,
            -1,
            &mut remaining,
            &mut out_total,
        )
        .unwrap();

        assert_eq!(remaining, 0);
        assert_eq!(out_total, 150);
        assert_eq!(bins[5].reserve_a, 0);
        assert_eq!(bins[5].reserve_b, 100);
        assert_eq!(bins[4].reserve_a, 950);
        assert_eq!(active, 4);
        assert_eq!(cursor, 4);
    }

    #[test]
    fn fill_bins_leaves_the_trade_unfilled_when_every_bin_is_empty() {
        let mut bins = empty_bins();
        let mut cursor = 0i32;
        let mut active = 0i32;
        let mut remaining = 50u64;
        let mut out_total = 0u128;
        fill_bins(
            &mut bins,
            &mut cursor,
            &mut active,
            1,
            &mut remaining,
            &mut out_total,
        )
        .unwrap();

        // Nothing was traded, so the caller reports InsufficientLiquidity.
        assert_eq!(remaining, 50);
        assert_eq!(out_total, 0);
        assert_eq!(cursor, BINS_PER_ARRAY as i32);
    }

    #[test]
    fn fill_bins_never_drains_more_than_a_bin_holds() {
        // Whatever the price, the pooled reserves move by exactly what the
        // quoted output costs - the pool can never pay out more than it holds.
        let mut bins = empty_bins();
        bins[0] = bin_with(3 * math_core::Q64 / 2, 250, 10);
        bins[1] = bin_with(math_core::Q64, 0, 5_000);

        let mut cursor = 0i32;
        let mut active = 0i32;
        let mut remaining = 1_000u64;
        let mut out_total = 0u128;
        fill_bins(
            &mut bins,
            &mut cursor,
            &mut active,
            1,
            &mut remaining,
            &mut out_total,
        )
        .unwrap();

        assert_eq!(remaining, 0);
        // The first bin was drained for exactly 15 A (10 B at 1.5 A each), and the
        // rest of the trade filled in the second bin at parity.
        assert_eq!(bins[0].reserve_b, 0);
        assert_eq!(bins[0].reserve_a, 250 + 15);
        assert_eq!(out_total, 995);
        assert_eq!(bins[1].reserve_a, 985);
        assert_eq!(bins[1].reserve_b, 5_000 - 985);
    }

    // -- decimals --------------------------------------------------------

    #[test]
    fn bin_prices_are_quoted_in_raw_units() {
        // Equal decimals: the raw-unit price is the whole-token price.
        assert_eq!(
            price_in_raw_units(math_core::Q64, 6, 6).unwrap(),
            math_core::Q64
        );

        // A has 9 decimals and B has 6, so one whole A is a thousand raw A per
        // raw B: the price scales up by 10^3, exactly.
        assert_eq!(
            price_in_raw_units(math_core::Q64, 9, 6).unwrap(),
            1_000 * math_core::Q64
        );

        // The other way round the price scales down by 10^3, which is not
        // representable exactly and rounds down.
        assert_eq!(
            price_in_raw_units(math_core::Q64, 6, 9).unwrap(),
            math_core::Q64 / 1_000
        );

        // A pool can never be created with decimals past the cap.
        assert!(price_in_raw_units(math_core::Q64, 10, 0).is_err());
        assert!(price_in_raw_units(math_core::Q64, 0, 200).is_err());
    }

    #[test]
    fn raw_unit_prices_price_whole_tokens_across_decimals() {
        // A 6-decimal stablecoin against a 9-decimal token, pegged at one for
        // one. Without the decimal scaling the bin would pay out a thousand times
        // too much of the 9-decimal token for the same input.
        let price = priced_bins(0, 1, 6, 9).unwrap()[bin_offset(0)].price_x64;
        assert_eq!(price, math_core::Q64 / 1_000);

        let bin = Bin {
            price_x64: price,
            reserve_a: 1_000_000_000,
            reserve_b: 1_000_000_000_000,
            supply: 1,
        };

        // 1e6 raw A is one whole stablecoin, and it buys one whole token (1e9 raw).
        assert_eq!(quote_out(&bin, 1_000_000, true).unwrap(), 1_000_000_000);
        // Selling a whole token back returns a whole stablecoin, to within one raw
        // unit of the rounded-down reciprocal price.
        let back = quote_out(&bin, 1_000_000_000, false).unwrap();
        assert!((999_999..=1_000_000).contains(&back), "got {back}");
    }

    #[test]
    fn share_values_are_comparable_across_decimals() {
        // One whole token of each side is worth the same at parity, so a deposit
        // of one whole token of each weighs equally on both legs. Before the fix
        // the 9-decimal leg was valued a thousand times too large.
        let price = math_core::Q64 / 1_000;
        let value = value_in_a(1_000_000, 1_000_000_000, price).unwrap();

        let one_whole_a = 1_000_000u128 * math_core::Q64;
        let a_side = 1_000_000u128 * math_core::Q64;
        let b_side = value - a_side;
        let relative_error = (b_side as f64 - one_whole_a as f64).abs() / one_whole_a as f64;
        assert!(
            relative_error < 1e-12,
            "the B leg should be worth one whole A, off by {relative_error}"
        );

        // Together the two legs are worth two whole tokens, to within one raw unit.
        assert!(value / math_core::Q64 >= 1_999_999);
    }

    // -- shares and fees ------------------------------------------------

    #[test]
    fn withdrawals_round_in_the_pools_favour() {
        // 1 of 3 shares of 1 000 is 333.33, paid out as 333.
        assert_eq!(share_of(1_000, 1, 3).unwrap(), 333);
        assert_eq!(share_of(1_000, 3, 3).unwrap(), 1_000);
        assert_eq!(share_of(1_000, 0, 3).unwrap(), 0);
    }

    #[test]
    fn fees_rise_while_a_bin_is_one_sided() {
        let pool = Pool {
            mint_a: Pubkey::default(),
            mint_b: Pubkey::default(),
            bin_step: 10,
            base_fee_bps: 30,
            active_bin_id: 0,
            authority: Pubkey::default(),
            paused: false,
            decimals_a: 0,
            decimals_b: 0,
            kyc_config: Pubkey::default(),
            oracle_state: Pubkey::default(),
            hooks_authority: Pubkey::default(),
            settlement_slots: 0,
            bump: 0,
            vault_a_bump: 0,
            vault_b_bump: 0,
            protocol_fee_bps: 0,
            protocol_fee_recipient: Pubkey::default(),
            protocol_fees_owed_a: 0,
            protocol_fees_owed_b: 0,
        };
        let balanced = bin_with(math_core::Q64, 1, 1);
        let one_sided = bin_with(math_core::Q64, 1, 0);

        assert_eq!(compute_dynamic_fee(&pool, &balanced).unwrap(), 45); // 30 + 30 * 50%
        assert_eq!(compute_dynamic_fee(&pool, &one_sided).unwrap(), 57); // 30 + 30 * 90%
    }

    #[test]
    fn bin_price_raw_matches_the_priced_array() {
        // The oracle rail quotes the active bin's price from pure math; it
        // must land exactly on what a created bin array stores for that bin,
        // for both directions of decimal scaling.
        for (decimals_a, decimals_b) in [(6u8, 6u8), (6, 9), (9, 6), (0, 0)] {
            for step in [1u16, 10, 100] {
                for bin_id in [0i32, 5, -5, 69, -70] {
                    let from_array =
                        priced_bins(bin_array_index(bin_id), step, decimals_a, decimals_b).unwrap()
                            [bin_offset(bin_id)]
                        .price_x64;
                    assert_eq!(
                        bin_price_raw(bin_id, step, decimals_a, decimals_b).unwrap(),
                        from_array,
                        "bin {bin_id} (step {step}, decimals {decimals_a}/{decimals_b})"
                    );
                }
            }
        }
    }

    // -- P16: the two-step authority handshake policy ---------------------

    fn test_key(byte: u8) -> Pubkey {
        Pubkey::new_from_array([byte; 32])
    }

    #[test]
    fn only_the_current_authority_can_stage_a_rotation() {
        // A stranger cannot name a successor...
        assert!(stage_authority_proposal(&test_key(1), &test_key(2), &test_key(3), 0, 10).is_err());

        // ...the current authority can, and nothing has moved yet: the policy
        // only records the successor and the earliest acceptance slot.
        let pending = stage_authority_proposal(&test_key(1), &test_key(1), &test_key(3), 0, 10)
            .expect("the current authority may propose");
        assert_eq!(pending.new_authority, test_key(3));
        assert_eq!(pending.effective_slot, 10);
    }

    #[test]
    fn a_proposal_refuses_the_default_pubkey_and_an_unbounded_timelock() {
        // The default pubkey can never satisfy `has_one = authority`, so it
        // would strand the role - refused at proposal time, not acceptance.
        assert!(
            stage_authority_proposal(&test_key(1), &test_key(1), &Pubkey::default(), 0, 10)
                .is_err()
        );

        assert!(stage_authority_proposal(
            &test_key(1),
            &test_key(1),
            &test_key(3),
            program_governance::MAX_DELAY_SLOTS + 1,
            10,
        )
        .is_err());

        // The bound itself is allowed.
        assert!(stage_authority_proposal(
            &test_key(1),
            &test_key(1),
            &test_key(3),
            program_governance::MAX_DELAY_SLOTS,
            10,
        )
        .is_ok());
    }

    #[test]
    fn an_acceptance_needs_the_successor_at_or_after_the_timelock() {
        let pending = stage_authority_proposal(&test_key(1), &test_key(1), &test_key(3), 5, 10)
            .expect("proposal stages");

        // The outgoing authority signing its own rotation is not enough.
        assert!(apply_authority_proposal(&pending, &test_key(1), 15).is_err());
        // Nor is a stranger.
        assert!(apply_authority_proposal(&pending, &test_key(2), 15).is_err());
        // The successor, one slot early, is refused...
        assert!(apply_authority_proposal(&pending, &test_key(3), 14).is_err());
        // ...and at the effective slot it is accepted.
        assert!(apply_authority_proposal(&pending, &test_key(3), 15).is_ok());
    }
}
