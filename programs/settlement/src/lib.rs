//! # T+N Settlement Escrow
//!
//! This program acts as the clearinghouse for RWA trades.
//! When an institution buys an RWA token, the tokens are locked here.
//! They cannot be withdrawn until `settlement_slot` has passed AND
//! the off-chain Transfer Agent provides a valid secp256k1 signature
//! authorizing the release. This mimics the T+1/T+2 clearing cycle of
//! traditional securities.
//!
//! The Transfer Agent signs keccak256(trade_id || taker || mint || amount)
//! with a secp256k1 key. The program recovers the public key from the
//! signature and compares it against the key stored in the `config` PDA.
//! (A secp256k1 key can never equal a Solana ed25519 address, so the
//! authorized key has to live on-chain in its native form.)
//!
//! ## Pool-gated initiation
//!
//! A `SettlementConfig` may set `pools_require_gate`, which routes every
//! `initiate_settlement` call through a pool check: the signer must be a
//! **pool PDA** of one of the wired AMM programs (their IDs are pinned in
//! `POOL_PROGRAMS`). The check is ownership + signature, not
//! deserialization: the pool account is required to be *owned by* a wired
//! AMM program and to be the `authority` signer itself. That is sound
//! because a PDA signature can only be produced by `invoke_signed` from
//! the program that owns it — a wallet cannot make an AMM-owned account
//! sign, and no other program can sign for it either. Gated configs
//! refuse wallet-initiated trades entirely (`GateRequired`); ungated
//! configs keep the original "authority owns the source" flow, in which
//! the escrow is funded from a custody account the authority controls.
//!
//! ## Custody vs. reserves
//!
//! In the pool flow the swept account (`source_token_account`) must be
//! owned by the pool PDA. The AMM programs route each trade's swap output
//! into a per-trade **custody account** (seeded with the trade id) before
//! calling here, so the pool's shared reserves are never the source: the
//! handler cannot derive every AMM's custody seeds, but the ownership
//! rule plus the per-trade routing convention keeps reserves out of
//! reach — and `vault.pool` records which pool initiated, so its own
//! cancellation path can be audited.
//!
//! ## Token-2022 and transfer-hook accounts
//!
//! Every move this program makes uses the **checked** transfer instruction.
//! A legacy `Transfer` fails with `MintRequiredForTransfer` (0x1f) for any
//! account of a Token-2022 mint carrying the transfer-hook extension — the
//! token program needs the mint to know which hook to run — and RWA mints
//! (`rwa_mint::create_rwa_mint`) always carry one.
//!
//! A hook-bearing mint additionally needs its hook's accounts inside the
//! transfer instruction: Token-2022 resolves the mint's
//! `ExtraAccountMetaList` against the instruction's account list and fails
//! with `IncorrectAccount` if a resolved address is missing. Those accounts
//! are caller-supplied through the instruction's `remaining_accounts` (the
//! hook program, the meta list, both whitelist entries, the hook config) and
//! are appended to the transfer's account list verbatim. They are *not*
//! trusted: Token-2022 re-derives each one from the mint's own list and the
//! token accounts' `owner` fields, and the hook re-checks the binding itself.
//!
//! The consequence worth knowing: the hook checks **both** sides of every
//! transfer, so the escrow token account's owner has to be a whitelist member.
//! Every escrow is owned by one **fixed** PDA of this program,
//! `[b"escrow_authority"]`, and holds its own rent-exempt token account at
//! `[b"escrow", trade_id]`: one `set_whitelist_entry` for the escrow authority
//! covers every trade, instead of one entry (and one root rotation) per trade
//! ID. The per-trade account is what keeps trades isolated — two escrows of the
//! same mint never share a balance — while the shared owner is what keeps the
//! whitelist stable. See `programs/settlement/README.md`.
//!
//! Those escrow accounts are created here, not by the associated-token program
//! (an ATA is derived from its owner, so a fixed owner would mean one shared
//! account per mint). Token-2022 refuses `InitializeAccount*` unless the new
//! account already has room for the extensions the mint requires on its
//! accounts — `TransferHookAccount` and `TransferFeeAmount` for an RWA mint —
//! so the length is computed here from the mint's own extension list.

use anchor_lang::prelude::*;
use anchor_lang::solana_program::instruction::AccountMeta;
use anchor_lang::solana_program::program::{invoke, invoke_signed};
use anchor_spl::{
    associated_token::get_associated_token_address_with_program_id,
    token_2022::spl_token_2022::{
        extension::{
            transfer_fee::{instruction::harvest_withheld_tokens_to_mint, TransferFeeAmount},
            BaseStateWithExtensions, ExtensionType, StateWithExtensions,
        },
        instruction as token_instruction,
        state::{Account as SplAccount, Mint as SplMint},
    },
    token_interface::{Mint, TokenAccount, TokenInterface},
};
use solana_keccak_hasher::hash;
use solana_secp256k1_recover::secp256k1_recover;

declare_id!("58sKC5UqKZrMrSj5bGoEdyfwbckm2CwvrHPDCbESoLJ6");

/// The AMM programs whose pool PDAs may route trades into settlement.
///
/// Pinned by address rather than crate dependency on purpose: the AMM
/// programs depend on this one for their CPI, so this crate cannot depend
/// back on them. A pool passes the gate only when
/// `pool.owner` is one of these programs AND `pool.key() == authority`
/// (the signer) — the PDA-signature property does the rest.
pub const POOL_PROGRAMS: [Pubkey; 4] = [
    // clmm
    pubkey!("GKvqhzy7V6MN8YRuQchWahMJLG4cbHWdWzEWyoSG1XNU"),
    // dlmm
    pubkey!("5JPnmJouZ3yE9Xwaacjtr5F2E1ShYGxJ1mR4UV9EFE3c"),
    // maverick
    pubkey!("9hQXDPwodmaTZYaAEDVE8EWRKb3d39Wr2Lb3zFgSaBW4"),
    // twamm
    pubkey!("FeApqgNan2ifjbhzK1dvDJxdEM45xEEgFJPpCzKr72H9"),
];

/// The `hooks` program, whose `[b"hook_authority"]` PDA funds every routed
/// escrow. Pinned by address for the same reason `POOL_PROGRAMS` is: `hooks`
/// depends on this crate for its CPI, so this crate cannot depend back on it.
/// The refund path needs to recognise this program's custody ATA - see
/// `require_refund_destination`.
pub const HOOKS_PROGRAM_ID: Pubkey = pubkey!("B5thQMyLNmPsgWVnsscaP4BFUMVW7QFwnufiJKq6Y1DA");

/// The KYC gate whose canonical attestation mint a release checks when the
/// config turns KYC enforcement on.
///
/// Pinned by address rather than a crate dependency: settlement only needs the
/// one deterministic mint address, and depending on `kyc_gate` would link a
/// second program's entrypoint into this crate's build for a constant.
pub const KYC_GATE_PROGRAM_ID: Pubkey = pubkey!("7Tqk6HWJcnEPAdNdRy4ZfqreaNuT9nqFSCLdnLCYnDK1");

/// The KYC mint is the canonical `[b"kyc-mint"]` PDA of `kyc_gate`; storing an
/// arbitrary mint in the config would let a misconfiguration point the check
/// at a token the gate never issues.
pub const KYC_MINT_SEED: &[u8] = b"kyc-mint";

/// The attestation amount `kyc_gate` issues (a 0-decimal token). A revoked
/// attestation is burned back to zero, so any positive balance is the check.
pub const KYC_ATTESTATION_AMOUNT: u64 = 1;

/// The one attestation mint every KYC-gated release checks against.
pub fn canonical_kyc_mint() -> Pubkey {
    Pubkey::find_program_address(&[KYC_MINT_SEED], &KYC_GATE_PROGRAM_ID).0
}

/// Slots after `settlement_slot` at which a still-`Pending` escrow opens the
/// permissionless auto-refund path (`refund_expired`). The Transfer Agent can
/// release only before this point; after it, anyone may send the escrow back to
/// the account that funded it. Roughly one day at 2.5 slots/s — a program
/// constant rather than a per-trade argument so the hooks/AMM CPIs (which only
/// carry `settlement_slots`) did not have to change.
pub const EXPIRY_WINDOW_SLOTS: u64 = 216_000;

/// Bounds on the config's `expiry_window_slots`.
///
/// The window is how long a `Pending` trade can still be released before it
/// becomes refund-only. It used to be the fixed `EXPIRY_WINDOW_SLOTS`, which
/// meant a desk needing a different clearing horizon had to upgrade the
/// program. It is now a config field the authority can rotate, bounded here:
/// a floor so a typo cannot close the release window before a Transfer Agent
/// could plausibly sign, and a ceiling so a typo cannot lock escrow for years.
pub const MIN_EXPIRY_WINDOW_SLOTS: u64 = 100; // ~40 s at 400 ms slots
pub const MAX_EXPIRY_WINDOW_SLOTS: u64 = 2_160_000; // ~10 days

/// The most trades one `cancel_settlement_batch` may refund.
///
/// Each item costs two PDA derivations, a transfer and an event, so the ceiling
/// is compute rather than transaction size: eight keeps a hook-bearing mint's
/// transfers inside the 200k budget with headroom for the token program's own
/// work, and still turns an eight-trade compliance exit into one transaction.
pub const MAX_SETTLEMENT_BATCH: usize = 8;

/// One leg of `settle_batch`: the Transfer Agent's signature for that vault and
/// the number of transfer-hook accounts appended after the leg's fixed accounts.
#[derive(AnchorSerialize, AnchorDeserialize, Clone, Debug)]
pub struct SettleBatchItem {
    /// Compact secp256k1 signature (`r || s`) over this vault's own preimage.
    pub signature: [u8; 64],
    /// The recovery id (0 or 1 in practice).
    pub recovery_id: u8,
    /// How many remaining accounts after the leg's six fixed accounts belong to
    /// this leg's transfer (the mint's whitelist entries, hook program, config).
    pub hook_account_count: u8,
}

/// secp256k1 curve order / 2, big-endian. `settle` rejects `s > n/2` so a
/// signature has exactly one valid form (no `(s, n-s)` twin), which matters if
/// signatures are kept as compliance/audit artifacts.
const HALF_CURVE_ORDER: [u8; 32] = [
    0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0x5d, 0x57, 0x6e, 0x73, 0x57, 0xa4, 0x50, 0x1d, 0xdf, 0xe9, 0x2f, 0x46, 0x68, 0x1b, 0x20, 0xa0,
];

/// Big-endian `s <= n/2` check on the compact `r || s` signature.
fn is_low_s(signature: &[u8; 64]) -> bool {
    for i in 0..32 {
        let byte = signature[32 + i];
        if byte != HALF_CURVE_ORDER[i] {
            return byte < HALF_CURVE_ORDER[i];
        }
    }
    true
}

/// Requires `signer` to be this program's **upgrade authority**, read from the
/// program's own `ProgramData` account.
///
/// `initialize` hands out the settlement authority - the key that names the
/// Transfer Agent and can cancel trades - so it must not be claimable by
/// whoever gets there first. The upgrade authority is the key that can already
/// change the program, which makes it the natural owner of that one-time setup
/// and needs no key baked into the code.
///
/// The loader-layout parser itself lives in `program_governance` (L-7): the
/// three programs with a one-time initializer — this one, `transfer_hook` and
/// `kyc_gate` — used to carry byte-identical copies, and a loader change would
/// have had to be found and fixed in three places.
fn require_upgrade_authority(program_data: &UncheckedAccount, signer: &Pubkey) -> Result<()> {
    program_governance::require_upgrade_authority(&crate::ID, program_data, signer)
        .map_err(|_| error!(ErrorCode::UnauthorizedInitializer))
}

/// Moves `amount` with the **checked** transfer instruction, carrying whatever
/// transfer-hook accounts the caller supplied.
///
/// Both halves matter for an RWA mint:
///
/// * **Checked, not legacy.** A mint carrying the transfer-hook extension makes
///   Token-2022 reject `Transfer` for any of its accounts
///   (`MintRequiredForTransfer`, 0x1f): the token program needs the mint to know
///   which hook to run and with what decimals. `transfer_checked` carries it.
/// * **Hook accounts in the account list.** Token-2022 resolves the mint's
///   `ExtraAccountMetaList` against the *instruction's* account list and fails
///   (`IncorrectAccount`) if a resolved address is not there, and it only ever
///   passes the accounts the instruction carries on to the hook. Anchor's
///   `anchor_spl::token_interface::transfer_checked` builds a fixed four-account
///   instruction and ignores `remaining_accounts`, so the instruction has to be
///   assembled here for `hook_accounts` to reach the token program at all.
///
/// The escrow's own whitelist entry is part of `hook_accounts`, and the hook
/// checks **both** sides of every transfer - so escrowing an RWA mint means the
/// escrow token account's owner is a whitelist member like any institution.
/// See the module docs and the integration tests.
#[allow(clippy::too_many_arguments)]
fn transfer_checked_with_hook<'info>(
    token_program: &Pubkey,
    from: &AccountInfo<'info>,
    mint: &AccountInfo<'info>,
    to: &AccountInfo<'info>,
    authority: &AccountInfo<'info>,
    decimals: u8,
    amount: u64,
    hook_accounts: &[AccountInfo<'info>],
    signer_seeds: &[&[&[u8]]],
) -> Result<()> {
    let mut ix = token_instruction::transfer_checked(
        token_program,
        from.key,
        mint.key,
        to.key,
        authority.key,
        &[],
        amount,
        decimals,
    )?;
    ix.accounts.extend(hook_accounts.iter().map(|account| {
        if account.is_writable {
            AccountMeta::new(*account.key, false)
        } else {
            AccountMeta::new_readonly(*account.key, false)
        }
    }));

    let mut account_infos = vec![from.clone(), mint.clone(), to.clone(), authority.clone()];
    account_infos.extend_from_slice(hook_accounts);

    // Empty seeds are `invoke`; the escrow release passes the escrow
    // authority's, since that PDA owns the token account being spent.
    invoke_signed(&ix, &account_infos, signer_seeds)?;
    Ok(())
}

/// The account a refund may be paid into.
///
/// H-1 pinned every refund to `refund_source`, the account that funded the
/// escrow, so that a cancellation cannot be redirected to an account the
/// canceller picks. That is right for the standalone flow, where the funder is
/// the desk's own custody account - but on the settlement rail the funder is the
/// `hooks` program's custody ATA: a PDA-owned account with **no instruction that
/// can ever move tokens out of it**, so paying it would strand the trader's
/// output where only a fabricated trade could name a new beneficiary (S-1).
///
/// When the funder is that custody ATA, the refund therefore has to go to the
/// vault's recorded `taker` instead - the same key `settle` pays. In both
/// branches the destination is a function of what the trade recorded at
/// initiation, never of the caller's choice, so H-1's property is intact.
fn require_refund_destination(
    vault: &SettlementVault,
    refund: &InterfaceAccount<TokenAccount>,
    token_program: &Pubkey,
) -> Result<()> {
    require_keys_eq!(refund.mint, vault.token_mint, ErrorCode::MintMismatch);

    let (hooks_authority, _) =
        Pubkey::find_program_address(&[b"hook_authority"], &HOOKS_PROGRAM_ID);
    let custody = get_associated_token_address_with_program_id(
        &hooks_authority,
        &vault.token_mint,
        token_program,
    );

    if vault.refund_source == custody {
        // Routed trade: the funder is the hook authority's custody ATA, which
        // nothing can pay out of. Return the output to the trader.
        require_keys_eq!(refund.owner, vault.taker, ErrorCode::InvalidRefundAccount);
    } else {
        // Standalone trade: the funder is the desk's own account, as in H-1.
        require_keys_eq!(
            refund.key(),
            vault.refund_source,
            ErrorCode::InvalidRefundAccount
        );
    }
    Ok(())
}

/// The data length a fresh escrow token account needs for `mint`.
///
/// Token-2022 refuses `InitializeAccount*` unless the account it is initializing
/// is already long enough for every extension the mint requires on its
/// accounts (`TransferHookAccount` for a hook-bearing RWA mint,
/// `TransferFeeAmount` for a fee-bearing one), and it sizes that set with
/// `get_required_init_account_extensions` — the same helper used here, so the
/// account matches what the token program expects byte for byte. The
/// associated-token program did this for the vault's ATA; an escrow PDA has to
/// do it itself.
///
/// A mint of the legacy token program has no extensions and every account is
/// exactly `SplAccount::LEN`; `unpack` is only reached for a Token-2022 mint,
/// whose account layout the helper is defined against.
fn escrow_account_len(token_mint: &InterfaceAccount<Mint>) -> Result<usize> {
    let mint_info = token_mint.to_account_info();
    if mint_info.owner != &anchor_spl::token_2022::ID {
        // No extensions to size for: the helper returns the base length, 165.
        return ExtensionType::try_calculate_account_len::<SplAccount>(&[]).map_err(Into::into);
    }

    let data = mint_info.try_borrow_data()?;
    let mint = StateWithExtensions::<SplMint>::unpack(&data)
        .map_err(|_| error!(ErrorCode::InvalidVaultTokenAccount))?;
    let required =
        ExtensionType::get_required_init_account_extensions(&mint.get_extension_types()?);

    ExtensionType::try_calculate_account_len::<SplAccount>(&required).map_err(Into::into)
}

/// Reads a token account's `amount` field straight out of its bytes.
///
/// The escrow is passed as an `UncheckedAccount` because Anchor cannot validate
/// a token account that does not exist yet — this program creates it a few lines
/// before it reads it — so it cannot be a typed `InterfaceAccount`. Both SPL
/// Token and Token-2022 begin with the same base layout, so the offset is the
/// same for either: `mint (32) | owner (32) | amount (8, little endian)`.
fn token_amount(account: &UncheckedAccount) -> Result<u64> {
    let data = account.try_borrow_data()?;
    require!(data.len() >= 72, ErrorCode::InvalidVaultTokenAccount);

    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&data[64..72]);
    Ok(u64::from_le_bytes(bytes))
}

/// Enforces the config's KYC policy at release time without a signature from
/// the taker.
///
/// `kyc_gate::verify_kyc` cannot be used here: it requires the institution to
/// sign, and a settlement release is deliberately permissionless (the Transfer
/// Agent's secp256k1 signature is the authorization). The on-chain fact is the
/// same one that instruction checks - a Token-2022 account owned by the taker,
/// of the canonical KYC mint, holding at least one attestation - so it is read
/// directly. A revoked attestation has been burned to zero and fails closed.
fn require_taker_kyc(
    config: &SettlementConfig,
    taker: &Pubkey,
    kyc_account: &Option<UncheckedAccount>,
) -> Result<()> {
    if config.kyc_required == 0 {
        return Ok(());
    }

    let account = kyc_account
        .as_ref()
        .ok_or_else(|| error!(ErrorCode::KycRequired))?;
    require_keys_eq!(
        *account.owner,
        anchor_spl::token_2022::ID,
        ErrorCode::InvalidKycAccount
    );

    let data = account.try_borrow_data()?;
    require!(data.len() >= 72, ErrorCode::InvalidKycAccount);

    let mint = Pubkey::new_from_array(data[0..32].try_into().unwrap());
    let owner = Pubkey::new_from_array(data[32..64].try_into().unwrap());
    let amount = u64::from_le_bytes(data[64..72].try_into().unwrap());

    require_keys_eq!(mint, canonical_kyc_mint(), ErrorCode::InvalidKycAccount);
    require_keys_eq!(owner, *taker, ErrorCode::InvalidKycAccount);
    require!(amount >= KYC_ATTESTATION_AMOUNT, ErrorCode::KycRequired);
    Ok(())
}

#[program]
pub mod settlement {
    use super::*;

    /// Initializes the clearinghouse config: an authority (multisig), and,
    /// later, the authorized Transfer Agent's secp256k1 public key.
    ///
    /// `pools_require_gate` fixes the initiation policy: `true` means only
    /// pool PDAs of the wired AMM programs may route trades into escrow
    /// (wallet initiations are refused); `false` keeps the standalone flow
    /// in which the config authority initiates from its own custody
    /// account. The flag is immutable after initialization so the policy
    /// cannot be quietly relaxed by a key rotation.
    pub fn initialize(ctx: Context<Initialize>, pools_require_gate: bool) -> Result<()> {
        // Only the upgrade authority may set the clearinghouse up: otherwise the
        // first caller would name itself the Transfer Agent's counterparty and
        // own every cancellation.
        require_upgrade_authority(&ctx.accounts.program_data, &ctx.accounts.authority.key())?;

        let config = &mut ctx.accounts.settlement_config;
        config.authority = ctx.accounts.authority.key();
        config.transfer_agent_secp256k1 = [0u8; 64]; // Not set until `set_transfer_agent`
        config.hooks_authority = Pubkey::default(); // Not set until `set_hooks_authority`
        config.pools_require_gate = u8::from(pools_require_gate);
        config.expiry_window_slots = EXPIRY_WINDOW_SLOTS;
        config.per_mint_agents_required = 0; // Off until `set_agent_policy`
        config.kyc_required = 0; // Off until `set_kyc_policy`
        config.bump = ctx.bumps.settlement_config;

        emit!(ConfigInitialized {
            authority: config.authority,
            pools_require_gate: config.pools_require_gate == 1,
        });

        msg!(
            "Settlement config initialized. Authority: {}, pools_require_gate: {}",
            config.authority,
            config.pools_require_gate == 1
        );
        Ok(())
    }

    /// Whitelists the Hooks program's `hook_authority` PDA as a valid
    /// initiator, so swap output routed through the Hooks program can be
    /// escrowed even when the config is pool-gated (a PDA cannot present a
    /// pool account of its own). Only the config authority can call this;
    /// passing the default pubkey disables hook routing.
    pub fn set_hooks_authority(
        ctx: Context<SetTransferAgent>,
        hooks_authority: Pubkey,
    ) -> Result<()> {
        ctx.accounts.settlement_config.hooks_authority = hooks_authority;
        emit!(HooksAuthorityUpdated { hooks_authority });

        msg!("Hooks authority set: {}", hooks_authority);
        Ok(())
    }

    /// Sets (or rotates) the Transfer Agent's secp256k1 public key.
    /// Only the config authority can call this.
    pub fn set_transfer_agent(
        ctx: Context<SetTransferAgent>,
        agent_secp256k1_pubkey: [u8; 64],
    ) -> Result<()> {
        require!(
            agent_secp256k1_pubkey != [0u8; 64],
            ErrorCode::InvalidTransferAgentKey
        );

        ctx.accounts.settlement_config.transfer_agent_secp256k1 = agent_secp256k1_pubkey;
        emit!(TransferAgentUpdated {
            transfer_agent: agent_secp256k1_pubkey,
        });

        msg!("Transfer Agent secp256k1 key updated");
        Ok(())
    }

    /// Sets the clearing horizon: the slots between a trade's `settlement_slot`
    /// and its refund deadline.
    ///
    /// Only the config authority can call this. The window applies to trades
    /// initiated after the call - a live vault keeps the `expiry_slot` it was
    /// created with, so changing the policy can never shorten a trade already
    /// in flight. Bounded by [`MIN_EXPIRY_WINDOW_SLOTS`] /
    /// [`MAX_EXPIRY_WINDOW_SLOTS`] so a typo cannot close the release window
    /// before a Transfer Agent could sign, or lock escrow for years.
    pub fn set_expiry_window(ctx: Context<SetExpiryWindow>, window_slots: u64) -> Result<()> {
        require!(
            (MIN_EXPIRY_WINDOW_SLOTS..=MAX_EXPIRY_WINDOW_SLOTS).contains(&window_slots),
            ErrorCode::InvalidExpiryWindow
        );

        ctx.accounts.settlement_config.expiry_window_slots = window_slots;
        emit!(ExpiryWindowUpdated { window_slots });

        msg!("Settlement expiry window set to {} slots", window_slots);
        Ok(())
    }

    /// Turns "every settle must name the mint's Transfer Agent" on or off.
    ///
    /// Only the config authority can call this. While on, `settle` refuses a
    /// trade whose `[b"agent", mint]` override account is not supplied
    /// (`MintAgentRequired`), so the clearing party for a mint is enforced by
    /// the program instead of depending on a client remembering to pass it.
    pub fn set_agent_policy(ctx: Context<SetExpiryWindow>, per_mint_required: bool) -> Result<()> {
        ctx.accounts.settlement_config.per_mint_agents_required = u8::from(per_mint_required);
        emit!(AgentPolicyUpdated { per_mint_required });

        msg!("Per-mint agent overrides required: {}", per_mint_required);
        Ok(())
    }

    /// Turns the release-time KYC check on or off. Only the config authority
    /// can call this.
    ///
    /// While on, `settle` and `settle_batch` require each vault's recorded
    /// taker to still hold a `kyc_gate` attestation at release time, read from
    /// the taker's Token-2022 account for the canonical `[b"kyc-mint"]` mint.
    /// A taker revoked after initiation therefore cannot receive the escrow,
    /// which is what closes the gap between "KYC-gated entry" and a T+N payout
    /// that happens days later. Off by default so a standalone deployment that
    /// does not run the gate is unaffected; a production RWA desk should turn
    /// it on.
    pub fn set_kyc_policy(ctx: Context<SetExpiryWindow>, kyc_required: bool) -> Result<()> {
        ctx.accounts.settlement_config.kyc_required = u8::from(kyc_required);
        emit!(KycPolicyUpdated { kyc_required });

        msg!("KYC required at release: {}", kyc_required);
        Ok(())
    }

    /// Starts a two-step rotation of the clearinghouse config authority.
    ///
    /// Only the current config authority may call this; the default pubkey is
    /// rejected, because `has_one = authority` could never be satisfied again,
    /// which would permanently freeze cancellation, rent reclamation and
    /// Transfer Agent rotation. The successor is a plain key so it may be a
    /// multisig vault PDA, and it must sign `accept_authority` (through its own
    /// governance flow) after `delay_slots` have elapsed. Until it does, a typo
    /// in the address is recoverable with `cancel_authority_proposal`.
    pub fn propose_authority(
        ctx: Context<ProposeAuthority>,
        new_authority: Pubkey,
        delay_slots: u64,
    ) -> Result<()> {
        let config = &ctx.accounts.settlement_config;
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
            "Settlement authority rotation proposed to {} (effective at slot {})",
            new_authority,
            ctx.accounts.pending_authority.effective_slot
        );
        Ok(())
    }

    /// Completes a pending rotation. Only the incoming authority may accept,
    /// and only at or after the proposal's `effective_slot`.
    pub fn accept_authority(ctx: Context<AcceptAuthority>) -> Result<()> {
        let now = Clock::get()?.slot;
        let signer = ctx.accounts.authority.key();
        let config = &mut ctx.accounts.settlement_config;
        let pending = &ctx.accounts.pending_authority;
        let previous = config.authority;

        apply_authority_proposal(config, pending, &signer, now)?;

        emit!(AuthorityUpdated {
            previous,
            current: config.authority,
        });

        msg!("Settlement authority rotated to {}", config.authority);
        Ok(())
    }

    /// Cancels a pending rotation before it is accepted. Only the current
    /// config authority can call this.
    pub fn cancel_authority_proposal(ctx: Context<CancelAuthorityProposal>) -> Result<()> {
        let config = &ctx.accounts.settlement_config;

        require_keys_eq!(
            config.authority,
            ctx.accounts.authority.key(),
            ErrorCode::Unauthorized
        );

        emit!(AuthorityProposalCancelled {
            pending: ctx.accounts.pending_authority.new_authority,
        });

        msg!(
            "Settlement authority proposal for {} cancelled",
            ctx.accounts.pending_authority.new_authority
        );
        Ok(())
    }

    /// Called by the AMM pool programs (directly or through the Hooks
    /// program) immediately after a swap.
    ///
    /// Locks the swap output in the SettlementVault PDA. When the config
    /// requires the pool gate, the signer must be a pool PDA of a wired
    /// AMM program; otherwise the original authority-owned-custody flow
    /// applies.
    /// `remaining_accounts` carries the transfer's hook accounts (see the
    /// module docs): the hook program, the mint's `extra-account-metas` PDA,
    /// the sender's and the escrow's whitelist entries, and the hook config.
    /// They are required for a hook-bearing RWA mint and harmless for a mint
    /// without a hook.
    pub fn initiate_settlement<'info>(
        ctx: Context<'info, InitiateSettlement<'info>>,
        trade_id: u64,
        settlement_slot: u64,
        amount: u64,
    ) -> Result<()> {
        let clock = Clock::get()?;

        // 1. Verify we are in the future
        require!(
            settlement_slot > clock.slot,
            ErrorCode::InvalidSettlementSlot
        );

        // 1a. The amount is the caller's claim about *this trade's* flow, and it
        //     is checked against the account funding the escrow. Without it a
        //     caller would be escrowing whatever balance happened to be in the
        //     account, which is not necessarily the flow it is settling.
        require!(amount > 0, ErrorCode::InvalidSettlementAmount);
        require!(
            ctx.accounts.source_token_account.amount >= amount,
            ErrorCode::InvalidSettlementAmount
        );

        // 1b. The taker is recorded and bound into the agent's signed message
        //     at settle time. A default pubkey can never own a token account,
        //     so such a trade could only ever be cancelled or refunded: refuse
        //     it up front rather than escrowing an unsettleable position.
        require!(
            ctx.accounts.taker.key() != Pubkey::default(),
            ErrorCode::InvalidTaker
        );

        // 2. Enforce the initiation policy and pick the trade's initiator.
        //
        //    `pool` is optional: callers omit it by passing the settlement
        //    program ID in its place (Anchor's `Option<T>` treats the
        //    executing program's own ID as the `None` sentinel). When
        //    present it must be owned by a wired AMM program and be the
        //    signer itself — see the module docs for why that is sound.
        let pool = match &ctx.accounts.pool {
            Some(info) => {
                require!(
                    POOL_PROGRAMS.contains(info.owner),
                    ErrorCode::UnauthorizedPool
                );
                require_keys_eq!(
                    info.key(),
                    ctx.accounts.authority.key(),
                    ErrorCode::UnauthorizedPool
                );
                Some(info.key())
            }
            None => None,
        };

        let config = &ctx.accounts.settlement_config;
        let hooks_initiated = config.hooks_authority != Pubkey::default()
            && ctx.accounts.authority.key() == config.hooks_authority;
        if config.pools_require_gate == 1 && pool.is_none() && !hooks_initiated {
            return Err(error!(ErrorCode::GateRequired));
        }

        // 3. Setup Vault State. `amount` is written by step 5, once the escrow
        //    has reported what it actually received.
        {
            let vault = &mut ctx.accounts.settlement_vault;
            vault.trade_id = trade_id;
            vault.taker = ctx.accounts.taker.key();
            vault.token_mint = ctx.accounts.token_mint.key();
            vault.amount = 0;
            vault.settlement_slot = settlement_slot;
            // The release window closes one configured window after T+N; past
            // it only `refund_expired` can move the escrow, so a Pending trade
            // can no longer be stranded (nor released) indefinitely. The window
            // is read from the config so a desk can change its clearing
            // horizon with `set_expiry_window` instead of an upgrade.
            let window = if ctx.accounts.settlement_config.expiry_window_slots == 0 {
                EXPIRY_WINDOW_SLOTS
            } else {
                ctx.accounts.settlement_config.expiry_window_slots
            };
            vault.expiry_slot = settlement_slot
                .checked_add(window)
                .ok_or(ErrorCode::InvalidSettlementSlot)?;
            vault.status = SettlementStatus::Pending;
            vault.pool = pool.unwrap_or_default();
            // The account that funded this escrow, and the only account
            // `cancel_settlement` is allowed to refund. Recording it here is
            // what stops a cancellation redirecting the escrow elsewhere.
            vault.refund_source = ctx.accounts.source_token_account.key();
            vault.bump = ctx.bumps.settlement_vault;
        }

        // 4. Create this trade's escrow token account. The account is a PDA of
        //    this program - `[b"escrow", trade_id]`, pinned by the accounts
        //    struct - and is owned by the fixed `[b"escrow_authority"]` PDA, so
        //    the balance itself is per-trade (two trades of the same mint never
        //    share one) while its owner is the same key for every trade. That is
        //    what lets one whitelist entry, instead of one per trade ID, cover
        //    every escrow the transfer hook will ever see.
        //
        //    Nobody else can create an account at this address: `create_account`
        //    needs the new account's own signature, and only this program can
        //    sign for its own PDA. `settlement_vault` is `init`, so this runs at
        //    most once per trade ID, always in the same transaction that funds
        //    the escrow - a failure leaves neither account behind. (The one thing
        //    a stranger can do is *fund* the address, which
        //    `ensure_pda_account` handles: see W-1.)
        //
        //    The length comes from the mint, and the rent for it is paid by the
        //    initiator, as it was for the ATA this replaces.
        let escrow_len = escrow_account_len(&ctx.accounts.token_mint)?;
        let escrow_bump = [ctx.bumps.settlement_vault_token];
        let escrow_seeds: &[&[u8]] = &[b"escrow", &trade_id.to_le_bytes(), &escrow_bump];
        // `ensure_pda_account` rather than a bare `create_account`: the address is
        // `[b"escrow", trade_id]`, so anybody who can guess the trade id can fund
        // it with a lamport first, and a bare `create_account` would then refuse
        // that trade for good (W-1). The escrow carries no data yet, so the helper
        // adopts a funded address by topping it up to rent exemption, allocating
        // it and assigning it to the token program.
        program_governance::ensure_pda_account(
            &ctx.accounts.system_program.key(),
            &ctx.accounts.authority.to_account_info(),
            &ctx.accounts.settlement_vault_token.to_account_info(),
            &ctx.accounts.token_program.key(),
            escrow_len,
            &[escrow_seeds],
        )
        .map_err(|_| error!(ErrorCode::EscrowNotCreatable))?;

        // 5. Initialize it as a token account of this mint owned by the escrow
        //    authority. `initialize_account3` (tag 18) carries the owner in its
        //    data and needs no rent sysvar; it also writes every extension the
        //    mint requires on its accounts, which is why step 4 had to create
        //    the account at exactly the length the token program expects.
        let (escrow_authority, _) =
            Pubkey::find_program_address(&[b"escrow_authority"], &crate::ID);
        invoke(
            &token_instruction::initialize_account3(
                &ctx.accounts.token_program.key(),
                &ctx.accounts.settlement_vault_token.key(),
                &ctx.accounts.token_mint.key(),
                &escrow_authority,
            )?,
            &[
                ctx.accounts.settlement_vault_token.to_account_info(),
                ctx.accounts.token_mint.to_account_info(),
            ],
        )?;

        // 6. Transfer the trade's output out of the custody account and into the
        //    escrow, then record what the escrow actually received rather than
        //    what was asked for: a Token-2022 transfer-fee extension can skim
        //    part of the amount in flight, and `settle` pays out exactly the
        //    amount recorded here.
        //
        //    In the pool flow the source is the pool's per-trade custody
        //    account (owned by the pool PDA, seeded with this trade id) — so a
        //    pool cannot sweep its shared reserves into an escrow. In the
        //    standalone flow it is any custody account the signing authority
        //    owns.
        //
        //    The transfer is `transfer_checked` with the caller's hook accounts
        //    appended: a legacy `Transfer` is rejected outright by Token-2022
        //    for an RWA mint (`MintRequiredForTransfer`, 0x1f).
        let escrow_before = token_amount(&ctx.accounts.settlement_vault_token)?;
        transfer_checked_with_hook(
            &ctx.accounts.token_program.key(),
            &ctx.accounts.source_token_account.to_account_info(),
            &ctx.accounts.token_mint.to_account_info(),
            &ctx.accounts.settlement_vault_token.to_account_info(),
            &ctx.accounts.authority.to_account_info(),
            ctx.accounts.token_mint.decimals,
            amount,
            ctx.remaining_accounts,
            &[],
        )?;

        let received = token_amount(&ctx.accounts.settlement_vault_token)?
            .checked_sub(escrow_before)
            .ok_or(ErrorCode::InvalidVaultTokenAccount)?;
        require!(received > 0, ErrorCode::EmptySettlement);
        ctx.accounts.settlement_vault.amount = received;

        emit!(SettlementInitiated {
            trade_id,
            taker: ctx.accounts.taker.key(),
            token_mint: ctx.accounts.token_mint.key(),
            amount: received,
            settlement_slot,
            expiry_slot: ctx.accounts.settlement_vault.expiry_slot,
            pool: ctx.accounts.settlement_vault.pool,
            refund_source: ctx.accounts.source_token_account.key(),
        });

        msg!(
            "Settlement initiated. Trade ID: {} unlocks at slot {}",
            trade_id,
            settlement_slot
        );
        Ok(())
    }

    /// Allows the taker to withdraw funds after settlement_slot has passed
    /// AND the Transfer Agent has signed off.
    ///
    /// `remaining_accounts` carries the release transfer's hook accounts, as in
    /// `initiate_settlement`; here the escrow is the sender, so the entry needed
    /// on that side is the escrow authority's own (the same entry for every
    /// trade).
    pub fn settle<'info>(
        ctx: Context<'info, Settle<'info>>,
        signature: [u8; 64],
        recovery_id: u8,
    ) -> Result<()> {
        let clock = Clock::get()?;

        // 1. Check status
        require!(
            ctx.accounts.settlement_vault.status == SettlementStatus::Pending,
            ErrorCode::AlreadySettled
        );

        // 1a. The release window closes at `expiry_slot`: a trade whose T+N
        //     window has lapsed is refunded via `refund_expired`, never
        //     released, so a stale signature cannot move funds after the desk's
        //     deadline.
        require!(
            clock.slot < ctx.accounts.settlement_vault.expiry_slot,
            ErrorCode::SettlementExpired
        );

        // 2. Check time lock (T+N has passed)
        require!(
            clock.slot >= ctx.accounts.settlement_vault.settlement_slot,
            ErrorCode::SettlementPeriodNotOver
        );

        // 2b. When the deployment requires per-mint agents, the override account
        //     is not optional: omitting it would silently fall back to the
        //     global key and bypass the mint's own Transfer Agent.
        require!(
            ctx.accounts.settlement_config.per_mint_agents_required == 0
                || ctx.accounts.mint_agent.is_some(),
            ErrorCode::MintAgentRequired
        );

        // 2a. Reject high-`s` forms of an otherwise valid signature: the curve
        //     admits `(s, n - s)` twins, and keeping only `s <= n/2` gives each
        //     authorization exactly one wire form for audit logs.
        require!(is_low_s(&signature), ErrorCode::HighSignatureS);

        // 3. Verify Transfer Agent Signature
        // The Transfer Agent signs keccak256(trade_id || taker || mint || amount).
        // We recover the secp256k1 public key and check it against the
        // authorized key stored in the config PDA.
        let trade_id = ctx.accounts.settlement_vault.trade_id;
        let amount = ctx.accounts.settlement_vault.amount;

        let mut message = Vec::new();
        message.extend_from_slice(&trade_id.to_le_bytes());
        message.extend_from_slice(ctx.accounts.settlement_vault.taker.as_ref());
        message.extend_from_slice(ctx.accounts.settlement_vault.token_mint.as_ref());
        message.extend_from_slice(&amount.to_le_bytes());

        let message_hash = hash(&message).to_bytes();

        let recovered_pubkey = secp256k1_recover(&message_hash, recovery_id, &signature)
            .map_err(|_| error!(ErrorCode::SignatureVerificationFailed))?;

        // A per-mint override wins over the config's global key. The account is
        // optional (the settlement program ID is the None sentinel); when
        // present it must be the canonical `[b"agent", mint]` PDA, so a caller
        // cannot substitute a key of their own choosing.
        let expected_agent_key = match &ctx.accounts.mint_agent {
            Some(agent) => {
                let (canonical, _) = Pubkey::find_program_address(
                    &[b"agent", ctx.accounts.settlement_vault.token_mint.as_ref()],
                    &crate::ID,
                );
                require_keys_eq!(agent.key(), canonical, ErrorCode::InvalidMintAgent);
                agent.transfer_agent_secp256k1
            }
            None => ctx.accounts.settlement_config.transfer_agent_secp256k1,
        };

        require!(
            recovered_pubkey.0 == expected_agent_key,
            ErrorCode::UnauthorizedTransferAgent
        );

        // 3b. When the deployment requires KYC, the recorded taker must still
        //     hold an unrevoked attestation. This is checked after the agent
        //     signature so a release can never bypass the policy by choosing a
        //     different signature path, and before any tokens move.
        require_taker_kyc(
            &ctx.accounts.settlement_config,
            &ctx.accounts.settlement_vault.taker,
            &ctx.accounts.taker_kyc_account,
        )?;

        // 4. Release funds. The escrow token account is owned by the escrow
        //    authority PDA, so the transfer CPI has to be signed with that
        //    PDA's seeds - the vault PDA no longer signs here, and without the
        //    escrow authority's signature the token program rejects the move.
        let escrow_bump = [ctx.bumps.escrow_authority];
        let signer_seeds: &[&[&[u8]]] = &[&[b"escrow_authority", &escrow_bump]];

        transfer_checked_with_hook(
            &ctx.accounts.token_program.key(),
            &ctx.accounts.vault_token_account.to_account_info(),
            &ctx.accounts.token_mint.to_account_info(),
            &ctx.accounts.taker_token_account.to_account_info(),
            &ctx.accounts.escrow_authority.to_account_info(),
            ctx.accounts.token_mint.decimals,
            amount,
            ctx.remaining_accounts,
            signer_seeds,
        )?;

        ctx.accounts.settlement_vault.status = SettlementStatus::Settled;
        emit!(TradeSettled {
            trade_id,
            taker: ctx.accounts.settlement_vault.taker,
            token_mint: ctx.accounts.settlement_vault.token_mint,
            amount,
        });

        msg!("Trade ID {} settled successfully.", trade_id);
        Ok(())
    }

    /// Releases many `Pending` T+N escrows in one transaction, each against its
    /// own Transfer Agent signature.
    ///
    /// This is the release counterpart to `cancel_settlement_batch`, but unlike
    /// a refund sweep the authorization itself is per item: the agent signs each
    /// vault's `keccak256(trade_id || taker || mint || amount)` preimage, so the
    /// batch is handed a signature and recovery id per vault in `items`.
    ///
    /// `remaining_accounts` is laid out as **six fixed accounts per item** —
    /// vault, escrow token account, mint, taker token account, the optional
    /// `[b"agent", mint]` override, and the optional taker KYC attestation
    /// (the settlement program ID is the `None` sentinel for either option) —
    /// followed by that item's `hook_account_count` transfer-hook accounts. The
    /// shared config, escrow authority and token program are the instruction's
    /// own accounts.
    ///
    /// Non-`Pending` vaults are skipped, so a keeper list can be retried. A batch
    /// that skips **every** item fails with `NothingToSettle`: a release the agent
    /// thinks it authorized must not silently do nothing. Duplicate trade ids are
    /// rejected as a caller bug.
    pub fn settle_batch<'info>(
        ctx: Context<'info, SettleBatch<'info>>,
        items: Vec<SettleBatchItem>,
    ) -> Result<()> {
        require!(!items.is_empty(), ErrorCode::EmptyBatch);
        require!(
            items.len() <= MAX_SETTLEMENT_BATCH,
            ErrorCode::BatchTooLarge
        );

        let clock = Clock::get()?;
        let config = &ctx.accounts.settlement_config;
        let escrow_bump = [ctx.bumps.escrow_authority];
        let signer_seeds: &[&[&[u8]]] = &[&[b"escrow_authority", &escrow_bump]];

        let mut cursor = 0usize;
        let mut settled: u32 = 0;
        let mut skipped: u32 = 0;
        let mut seen = [0u64; MAX_SETTLEMENT_BATCH];

        for (index, item) in items.iter().enumerate() {
            let fixed_end = cursor
                .checked_add(6)
                .ok_or_else(|| error!(ErrorCode::BatchAccountsMismatch))?;
            require!(
                ctx.remaining_accounts.len() >= fixed_end,
                ErrorCode::BatchAccountsMismatch
            );

            let vault_info = &ctx.remaining_accounts[cursor];
            let vault_token_info = &ctx.remaining_accounts[cursor + 1];
            let token_mint_info = &ctx.remaining_accounts[cursor + 2];
            let taker_token_info = &ctx.remaining_accounts[cursor + 3];
            let mint_agent_info = &ctx.remaining_accounts[cursor + 4];
            let taker_kyc_info = &ctx.remaining_accounts[cursor + 5];

            let hooks_end = fixed_end
                .checked_add(usize::from(item.hook_account_count))
                .ok_or_else(|| error!(ErrorCode::BatchAccountsMismatch))?;
            require!(
                ctx.remaining_accounts.len() >= hooks_end,
                ErrorCode::BatchAccountsMismatch
            );
            let hook_accounts = &ctx.remaining_accounts[fixed_end..hooks_end];
            cursor = hooks_end;

            require!(vault_info.is_writable, ErrorCode::BatchAccountNotWritable);
            let mut vault = Account::<SettlementVault>::try_from(vault_info)?;

            // The vault address is derived from its own stored id, so a vault
            // paired with another trade's slot is refused before any release.
            let expected_vault = Pubkey::find_program_address(
                &[b"settlement", &vault.trade_id.to_le_bytes()],
                &crate::ID,
            )
            .0;
            require_keys_eq!(
                vault_info.key(),
                expected_vault,
                ErrorCode::InvalidBatchAccount
            );
            require!(
                !seen[..index].contains(&vault.trade_id),
                ErrorCode::DuplicateInBatch
            );
            seen[index] = vault.trade_id;

            if vault.status != SettlementStatus::Pending {
                skipped += 1;
                continue;
            }

            require!(clock.slot < vault.expiry_slot, ErrorCode::SettlementExpired);
            require!(
                clock.slot >= vault.settlement_slot,
                ErrorCode::SettlementPeriodNotOver
            );

            require_keys_eq!(
                token_mint_info.key(),
                vault.token_mint,
                ErrorCode::MintMismatch
            );
            require_keys_eq!(
                *token_mint_info.owner,
                ctx.accounts.token_program.key(),
                ErrorCode::MintMismatch
            );
            let token_mint = InterfaceAccount::<Mint>::try_from(token_mint_info)?;

            let expected_escrow = Pubkey::find_program_address(
                &[b"escrow", &vault.trade_id.to_le_bytes()],
                &crate::ID,
            )
            .0;
            require_keys_eq!(
                vault_token_info.key(),
                expected_escrow,
                ErrorCode::InvalidVaultTokenAccount
            );
            require!(
                vault_token_info.is_writable && taker_token_info.is_writable,
                ErrorCode::BatchAccountNotWritable
            );

            require_keys_eq!(
                *vault_token_info.owner,
                ctx.accounts.token_program.key(),
                ErrorCode::MintMismatch
            );
            let vault_token = InterfaceAccount::<TokenAccount>::try_from(vault_token_info)?;
            require_keys_eq!(vault_token.mint, vault.token_mint, ErrorCode::MintMismatch);
            require_keys_eq!(
                vault_token.owner,
                ctx.accounts.escrow_authority.key(),
                ErrorCode::InvalidVaultTokenAccount
            );

            require_keys_eq!(
                *taker_token_info.owner,
                ctx.accounts.token_program.key(),
                ErrorCode::MintMismatch
            );
            let taker_token = InterfaceAccount::<TokenAccount>::try_from(taker_token_info)?;
            require_keys_eq!(taker_token.mint, vault.token_mint, ErrorCode::MintMismatch);
            require_keys_eq!(
                taker_token.owner,
                vault.taker,
                ErrorCode::InvalidTakerTokenAccount
            );

            // A per-mint override wins over the config key. The sentinel is the
            // settlement program id, exactly as in the single-item path.
            let mint_agent = if mint_agent_info.key() == crate::ID {
                None
            } else {
                Some(Account::<MintAgentKey>::try_from(mint_agent_info)?)
            };
            require!(
                config.per_mint_agents_required == 0 || mint_agent.is_some(),
                ErrorCode::MintAgentRequired
            );

            let taker_kyc = if taker_kyc_info.key() == crate::ID {
                None
            } else {
                Some(UncheckedAccount::try_from(taker_kyc_info))
            };
            require_taker_kyc(config, &vault.taker, &taker_kyc)?;

            let expected_agent_key = match &mint_agent {
                Some(agent) => {
                    let (canonical, _) = Pubkey::find_program_address(
                        &[b"agent", vault.token_mint.as_ref()],
                        &crate::ID,
                    );
                    require_keys_eq!(agent.key(), canonical, ErrorCode::InvalidMintAgent);
                    agent.transfer_agent_secp256k1
                }
                None => config.transfer_agent_secp256k1,
            };

            require!(is_low_s(&item.signature), ErrorCode::HighSignatureS);
            let trade_id = vault.trade_id;
            let amount = vault.amount;
            let mut message = Vec::new();
            message.extend_from_slice(&trade_id.to_le_bytes());
            message.extend_from_slice(vault.taker.as_ref());
            message.extend_from_slice(vault.token_mint.as_ref());
            message.extend_from_slice(&amount.to_le_bytes());
            let message_hash = hash(&message).to_bytes();
            let recovered_pubkey =
                secp256k1_recover(&message_hash, item.recovery_id, &item.signature)
                    .map_err(|_| error!(ErrorCode::SignatureVerificationFailed))?;
            require!(
                recovered_pubkey.0 == expected_agent_key,
                ErrorCode::UnauthorizedTransferAgent
            );

            transfer_checked_with_hook(
                &ctx.accounts.token_program.key(),
                vault_token_info,
                token_mint_info,
                taker_token_info,
                &ctx.accounts.escrow_authority.to_account_info(),
                token_mint.decimals,
                amount,
                hook_accounts,
                signer_seeds,
            )?;

            vault.status = SettlementStatus::Settled;
            vault.exit(&crate::ID)?;
            emit!(TradeSettled {
                trade_id,
                taker: vault.taker,
                token_mint: vault.token_mint,
                amount,
            });
            settled += 1;
        }

        require!(
            cursor == ctx.remaining_accounts.len(),
            ErrorCode::BatchAccountsMismatch
        );
        require!(settled > 0, ErrorCode::NothingToSettle);

        msg!(
            "Settlement batch released {} trade(s), skipped {} not pending",
            settled,
            skipped
        );
        Ok(())
    }

    /// Cancels a pending trade and returns the funds to a refund account.
    ///
    /// Two paths, chosen by what was passed:
    /// * **Config path** - the config account is present and the signer is
    ///   its `authority`. This is the standalone flow (and the compliance
    ///   escape hatch for gated pools: the settlement authority can always
    ///   refund a stuck trade).
    /// * **Pool path** - the config is omitted (the settlement program ID is
    ///   passed in its place), the signer is the pool PDA recorded on the
    ///   vault at initiation, and the `pool` account proves it. The pool (a
    ///   hooks-governed desk) can unwind its own trade before settlement
    ///   without holding the config key.
    ///
    /// `remaining_accounts` carries the refund transfer's hook accounts, as in
    /// `initiate_settlement`; the escrow is the sender here, so the entry needed
    /// on that side is the escrow authority's own.
    pub fn cancel_settlement<'info>(ctx: Context<'info, CancelSettlement<'info>>) -> Result<()> {
        require!(
            ctx.accounts.settlement_vault.status == SettlementStatus::Pending,
            ErrorCode::NotPending
        );

        let authorized = if let Some(config) = &ctx.accounts.settlement_config {
            // The config path: the account must be the canonical config PDA
            // (its `Option` wrapper only proved settlement owns it) and the
            // signer must be its recorded authority.
            let (canonical, _) = Pubkey::find_program_address(&[b"config"], &crate::ID);
            config.key() == canonical && config.authority == ctx.accounts.authority.key()
        } else if let Some(pool) = &ctx.accounts.pool {
            pool.key() == ctx.accounts.authority.key()
                && ctx.accounts.settlement_vault.pool == pool.key()
                && POOL_PROGRAMS.contains(pool.owner)
        } else {
            false
        };
        require!(authorized, ErrorCode::Unauthorized);

        // Where the refund may go (S-1): the account that funded the escrow, or
        // the vault's recorded taker when that funder is the hooks custody ATA.
        // See `require_refund_destination`.
        require_refund_destination(
            &ctx.accounts.settlement_vault,
            &ctx.accounts.refund_token_account,
            &ctx.accounts.token_program.key(),
        )?;

        // Return funds to the designated refund account. As in `settle`, the
        // escrow's owner is the escrow authority PDA, and only its own seeds can
        // authorize a transfer out.
        let trade_id = ctx.accounts.settlement_vault.trade_id;
        // The whole balance rather than the recorded amount: a refund has no
        // signed amount to honour (unlike `settle`, where the Transfer Agent
        // authorized exactly `vault.amount`), and a donated unit left behind
        // would block `close_settlement` forever (S-3).
        let amount = ctx.accounts.vault_token_account.amount;
        let escrow_bump = [ctx.bumps.escrow_authority];
        let signer_seeds: &[&[&[u8]]] = &[&[b"escrow_authority", &escrow_bump]];

        transfer_checked_with_hook(
            &ctx.accounts.token_program.key(),
            &ctx.accounts.vault_token_account.to_account_info(),
            &ctx.accounts.token_mint.to_account_info(),
            &ctx.accounts.refund_token_account.to_account_info(),
            &ctx.accounts.escrow_authority.to_account_info(),
            ctx.accounts.token_mint.decimals,
            amount,
            ctx.remaining_accounts,
            signer_seeds,
        )?;

        ctx.accounts.settlement_vault.status = SettlementStatus::Cancelled;
        emit!(SettlementCancelled {
            trade_id,
            token_mint: ctx.accounts.settlement_vault.token_mint,
            amount,
            refund_account: ctx.accounts.refund_token_account.key(),
        });

        msg!("Trade ID {} cancelled and refunded.", trade_id);
        Ok(())
    }

    /// Cancels and refunds many `Pending` trades in one authority-signed
    /// transaction — a sanctions sweep, a jurisdiction change, or a desk-wide
    /// unwind.
    ///
    /// `trade_ids` is the batch, in any order. `remaining_accounts` is laid out
    /// as **three accounts per id**, in the same order — the vault, its escrow
    /// token account and its refund token account — followed by any transfer-hook
    /// accounts, appended to every transfer in the batch.
    ///
    /// Every per-trade gate the single-item path enforces still runs per item:
    /// the vault must be the canonical `[b"settlement", trade_id]` PDA, the
    /// escrow must be `[b"escrow", trade_id]` owned by the escrow authority and
    /// holding the batch's mint, the refund destination must be the vault's own
    /// recorded funder (or the recorded taker for a routed trade, per S-1), and
    /// the batch's mint must match the vault's. A batch therefore cannot divert a
    /// refund to an account the caller picks any more than a single cancel can.
    ///
    /// **Skip-and-report**: a vault that is no longer `Pending` is skipped, not
    /// refused, so a retried sweep is idempotent. Duplicates in one call are
    /// refused (that is a caller bug, not a retry). Only the config authority may
    /// call it; the pool path stays one trade at a time.
    ///
    /// Emits one [`SettlementCancelled`] per trade actually refunded.
    pub fn cancel_settlement_batch<'info>(
        ctx: Context<'info, CancelSettlementBatch<'info>>,
        trade_ids: Vec<u64>,
    ) -> Result<()> {
        require!(!trade_ids.is_empty(), ErrorCode::EmptyBatch);
        require!(
            trade_ids.len() <= MAX_SETTLEMENT_BATCH,
            ErrorCode::BatchTooLarge
        );
        for (index, trade_id) in trade_ids.iter().enumerate() {
            require!(
                !trade_ids[..index].contains(trade_id),
                ErrorCode::DuplicateInBatch
            );
        }

        // Three per trade (vault, escrow, refund); the rest are hook accounts,
        // shared by every transfer in the batch, because the mint is shared.
        let entries = trade_ids.len() * 3;
        require!(
            ctx.remaining_accounts.len() >= entries,
            ErrorCode::BatchAccountsMismatch
        );
        let hook_accounts = &ctx.remaining_accounts[entries..];

        let escrow_bump = [ctx.bumps.escrow_authority];
        let signer_seeds: &[&[&[u8]]] = &[&[b"escrow_authority", &escrow_bump]];

        let mut cancelled: u32 = 0;
        let mut skipped: u32 = 0;

        for (index, trade_id) in trade_ids.iter().enumerate() {
            let base = index * 3;
            let vault_info = &ctx.remaining_accounts[base];
            let vault_token_info = &ctx.remaining_accounts[base + 1];
            let refund_token_info = &ctx.remaining_accounts[base + 2];

            // The vault address is derived from the id, so a mismatched pair
            // (`trade_ids[0]` with trade 4's vault) is refused before any read.
            let vault_key =
                Pubkey::find_program_address(&[b"settlement", &trade_id.to_le_bytes()], &crate::ID)
                    .0;
            require_keys_eq!(vault_info.key(), vault_key, ErrorCode::InvalidBatchAccount);
            require!(vault_info.is_writable, ErrorCode::BatchAccountNotWritable);

            let mut vault = Account::<SettlementVault>::try_from(vault_info)?;
            require_keys_eq!(
                vault.token_mint,
                ctx.accounts.token_mint.key(),
                ErrorCode::MintMismatch
            );

            if vault.status != SettlementStatus::Pending {
                skipped += 1;
                continue;
            }

            let escrow_key =
                Pubkey::find_program_address(&[b"escrow", &trade_id.to_le_bytes()], &crate::ID).0;
            require_keys_eq!(
                vault_token_info.key(),
                escrow_key,
                ErrorCode::InvalidVaultTokenAccount
            );
            require!(
                vault_token_info.is_writable && refund_token_info.is_writable,
                ErrorCode::BatchAccountNotWritable
            );

            let vault_token = InterfaceAccount::<TokenAccount>::try_from(vault_token_info)?;
            require_keys_eq!(
                *vault_token_info.owner,
                ctx.accounts.token_program.key(),
                ErrorCode::MintMismatch
            );
            require_keys_eq!(vault_token.mint, vault.token_mint, ErrorCode::MintMismatch);
            require_keys_eq!(
                vault_token.owner,
                ctx.accounts.escrow_authority.key(),
                ErrorCode::InvalidVaultTokenAccount
            );

            let refund_token = InterfaceAccount::<TokenAccount>::try_from(refund_token_info)?;
            require_keys_eq!(
                *refund_token_info.owner,
                ctx.accounts.token_program.key(),
                ErrorCode::MintMismatch
            );
            require_refund_destination(&vault, &refund_token, &ctx.accounts.token_program.key())?;

            // The whole balance, as in the single-item path: a donated unit left
            // behind would block `close_settlement` forever (S-3).
            let amount = vault_token.amount;
            transfer_checked_with_hook(
                &ctx.accounts.token_program.key(),
                &vault_token_info.clone(),
                &ctx.accounts.token_mint.to_account_info(),
                &refund_token_info.clone(),
                &ctx.accounts.escrow_authority.to_account_info(),
                ctx.accounts.token_mint.decimals,
                amount,
                hook_accounts,
                signer_seeds,
            )?;

            vault.status = SettlementStatus::Cancelled;
            vault.exit(&crate::ID)?;
            emit!(SettlementCancelled {
                trade_id: *trade_id,
                token_mint: vault.token_mint,
                amount,
                refund_account: refund_token.key(),
            });
            cancelled += 1;
        }

        msg!(
            "Settlement batch cancelled {} trade(s), skipped {} not pending",
            cancelled,
            skipped
        );
        Ok(())
    }

    /// Permissionless auto-refund for a trade whose T+N release window lapsed
    /// without a Transfer Agent signature. Returns the full escrow to the
    /// account that funded it and marks the trade `Expired`.
    ///
    /// No signer and no config are required: the destination is pinned to the
    /// vault's own `refund_source`, so a keeper (or anyone) can trigger the
    /// refund but cannot redirect a single unit.
    ///
    /// `remaining_accounts` carries the refund transfer's hook accounts, exactly
    /// as `cancel_settlement` does.
    pub fn refund_expired<'info>(ctx: Context<'info, RefundExpired<'info>>) -> Result<()> {
        let clock = Clock::get()?;
        let vault = &mut ctx.accounts.settlement_vault;

        require!(
            vault.status == SettlementStatus::Pending,
            ErrorCode::NotPending
        );
        require!(
            clock.slot >= vault.expiry_slot,
            ErrorCode::SettlementNotExpired
        );

        // Where the refund may go (S-1): the account that funded the escrow, or
        // the vault's recorded taker when that funder is the hooks custody ATA.
        // See `require_refund_destination`.
        require_refund_destination(
            vault,
            &ctx.accounts.refund_token_account,
            &ctx.accounts.token_program.key(),
        )?;

        let trade_id = vault.trade_id;
        // The whole balance, exactly as in `cancel_settlement` (S-3): a donated
        // unit would otherwise block `close_settlement` forever.
        let amount = ctx.accounts.vault_token_account.amount;
        let escrow_bump = [ctx.bumps.escrow_authority];
        let signer_seeds: &[&[&[u8]]] = &[&[b"escrow_authority", &escrow_bump]];

        transfer_checked_with_hook(
            &ctx.accounts.token_program.key(),
            &ctx.accounts.vault_token_account.to_account_info(),
            &ctx.accounts.token_mint.to_account_info(),
            &ctx.accounts.refund_token_account.to_account_info(),
            &ctx.accounts.escrow_authority.to_account_info(),
            ctx.accounts.token_mint.decimals,
            amount,
            ctx.remaining_accounts,
            signer_seeds,
        )?;

        vault.status = SettlementStatus::Expired;
        emit!(SettlementExpired {
            trade_id,
            token_mint: vault.token_mint,
            amount,
            refund_account: ctx.accounts.refund_token_account.key(),
        });

        msg!("Trade ID {} expired and refunded.", trade_id);
        Ok(())
    }

    /// Reclaims the rent of a terminal trade: closes the (empty) escrow token
    /// account and the vault PDA, paying both to the config authority. Only the
    /// config authority may call it, and only once the trade is `Settled`,
    /// `Cancelled` or `Expired` — a `Pending` escrow still holds value.
    pub fn close_settlement<'info>(ctx: Context<'info, CloseSettlement<'info>>) -> Result<()> {
        require!(
            ctx.accounts.settlement_vault.status != SettlementStatus::Pending,
            ErrorCode::StillPending
        );
        // A terminal escrow can still hold a balance: `settle` moves exactly the
        // amount the Transfer Agent signed for, so anything sent to the escrow
        // afterwards stays behind, and the token program refuses to close a
        // non-zero account - a one-unit donation would otherwise make the rent
        // unreclaimable forever (S-3). Sweep it to the config authority's ATA
        // (pinned by derivation in the context), then require the account to be
        // genuinely empty before closing it.
        let residual = ctx.accounts.vault_token_account.amount;

        // A fee-bearing mint withholds its transfer fee in the account that
        // *received* the transfer, and refuses to close an account that still
        // holds one (`TokenError::AccountHasWithheldTransferFees`). The escrow
        // received the trade's amount, so it holds that transfer's fee - the
        // balance sweep below cannot move it, because it is not in `amount` (T-1).
        // Harvest it to the mint first; the issuer's own withdraw instruction
        // collects it there. Harvesting needs no authority, so this is the
        // program cleaning up after itself rather than a privileged step.
        if ctx.accounts.token_program.key() == anchor_spl::token_2022::ID {
            let withheld = {
                let escrow_info = ctx.accounts.vault_token_account.to_account_info();
                let data = escrow_info.try_borrow_data()?;
                let state = StateWithExtensions::<SplAccount>::unpack(&data)
                    .map_err(|_| error!(ErrorCode::InvalidVaultTokenAccount))?;
                state
                    .get_extension::<TransferFeeAmount>()
                    .map(|fee| u64::from(fee.withheld_amount))
                    .unwrap_or(0)
            };
            if withheld > 0 {
                invoke(
                    &harvest_withheld_tokens_to_mint(
                        &ctx.accounts.token_program.key(),
                        &ctx.accounts.token_mint.key(),
                        &[&ctx.accounts.vault_token_account.key()],
                    )?,
                    &[
                        ctx.accounts.token_mint.to_account_info(),
                        ctx.accounts.vault_token_account.to_account_info(),
                    ],
                )?;
            }
        }
        let escrow_bump = [ctx.bumps.escrow_authority];
        let signer_seeds: &[&[&[u8]]] = &[&[b"escrow_authority", &escrow_bump]];
        if residual > 0 {
            transfer_checked_with_hook(
                &ctx.accounts.token_program.key(),
                &ctx.accounts.vault_token_account.to_account_info(),
                &ctx.accounts.token_mint.to_account_info(),
                &ctx.accounts.residual_account.to_account_info(),
                &ctx.accounts.escrow_authority.to_account_info(),
                ctx.accounts.token_mint.decimals,
                residual,
                ctx.remaining_accounts,
                signer_seeds,
            )?;
            // The sweep is an external call, so the in-memory balance is stale.
            ctx.accounts.vault_token_account.reload()?;
        }
        require!(
            ctx.accounts.vault_token_account.amount == 0,
            ErrorCode::EscrowNotEmpty
        );

        // Empty the token account into the config authority, signed by the
        // escrow authority that owns it. Closing is not a transfer, so a
        // hook-bearing mint needs no hook accounts here.
        invoke_signed(
            &token_instruction::close_account(
                &ctx.accounts.token_program.key(),
                &ctx.accounts.vault_token_account.key(),
                &ctx.accounts.authority.key(),
                &ctx.accounts.escrow_authority.key(),
                &[],
            )?,
            &[
                ctx.accounts.vault_token_account.to_account_info(),
                ctx.accounts.authority.to_account_info(),
                ctx.accounts.escrow_authority.to_account_info(),
            ],
            signer_seeds,
        )?;

        // `settlement_vault` is `close = authority`, so Anchor returns the
        // vault's rent as this instruction returns.
        emit!(SettlementClosed {
            trade_id: ctx.accounts.settlement_vault.trade_id,
            residual,
        });

        msg!(
            "Settlement {} closed; rent returned to the config authority.",
            ctx.accounts.settlement_vault.trade_id
        );
        Ok(())
    }

    /// Sets (or creates) the per-mint Transfer Agent key. Config authority only.
    /// Passing the config's global key here is allowed too, so a desk can
    /// override one mint and later revert with `clear_mint_agent`.
    pub fn set_mint_agent(
        ctx: Context<SetMintAgent>,
        agent_secp256k1_pubkey: [u8; 64],
    ) -> Result<()> {
        require!(
            agent_secp256k1_pubkey != [0u8; 64],
            ErrorCode::InvalidTransferAgentKey
        );
        ctx.accounts.mint_agent.transfer_agent_secp256k1 = agent_secp256k1_pubkey;
        ctx.accounts.mint_agent.bump = ctx.bumps.mint_agent;
        emit!(MintAgentSet {
            token_mint: ctx.accounts.token_mint.key(),
            transfer_agent: agent_secp256k1_pubkey,
        });

        msg!("Mint agent key set for {}", ctx.accounts.token_mint.key());
        Ok(())
    }

    /// Removes a per-mint override, reverting that mint to the config's global
    /// key, and refunds the override PDA's rent to the config authority.
    pub fn clear_mint_agent<'info>(ctx: Context<'info, ClearMintAgent<'info>>) -> Result<()> {
        emit!(MintAgentCleared {
            token_mint: ctx.accounts.token_mint.key(),
        });

        msg!(
            "Mint agent key cleared for {}",
            ctx.accounts.token_mint.key()
        );
        Ok(())
    }
}

// -----------------------------------------------------------------------
// ACCOUNT STRUCTURES & ENUMS
// -----------------------------------------------------------------------

#[derive(AnchorSerialize, AnchorDeserialize, Clone, Copy, PartialEq, Eq)]
pub enum SettlementStatus {
    Pending,
    Settled,
    Cancelled,
    /// The T+N window passed without a Transfer Agent release; the escrow was
    /// returned to its funder by the permissionless `refund_expired` path.
    Expired,
}

#[account]
pub struct SettlementVault {
    pub trade_id: u64,
    pub taker: Pubkey,
    pub token_mint: Pubkey,
    pub amount: u64,
    /// Absolute slot the Transfer Agent may release from (T+N).
    pub settlement_slot: u64,
    /// Absolute slot after which a still-`Pending` escrow can only be refunded
    /// (`settlement_slot + EXPIRY_WINDOW_SLOTS`). Set at initiation.
    pub expiry_slot: u64,
    pub status: SettlementStatus,
    /// The AMM pool PDA that initiated this trade, or the default pubkey for
    /// a standalone (authority-initiated) trade. Only this pool may cancel
    /// via the pool path.
    pub pool: Pubkey,
    /// The token account that funded the escrow at initiation. Only this
    /// account can receive a cancellation refund.
    pub refund_source: Pubkey,
    pub bump: u8,
}

impl SettlementVault {
    pub const LEN: usize = 8 + 8 + 32 + 32 + 8 + 8 + 8 + 1 + 32 + 32 + 1;
}

/// Global clearinghouse settings: who may cancel trades, which
/// secp256k1 key the Transfer Agent signs with, and whether pool PDAs are
/// the only parties allowed to route trades into escrow.
#[account]
pub struct SettlementConfig {
    pub authority: Pubkey,
    /// Uncompressed secp256k1 public key (x || y, 64 bytes) of the Transfer
    /// Agent. Secp256k1 keys are not Solana addresses; they must be stored
    /// in their native form to be comparable with a recovered key.
    pub transfer_agent_secp256k1: [u8; 64],
    /// `1` when only pool PDAs of the wired AMM programs (or the whitelisted
    /// Hooks authority) may initiate settlements; `0` keeps the standalone
    /// authority-custody flow. Fixed at initialization.
    pub pools_require_gate: u8,
    /// The Hooks program's `hook_authority` PDA, whitelisted by the config
    /// authority so hook-routed swap output can be escrowed. The default
    /// pubkey disables hook routing.
    pub hooks_authority: Pubkey,
    /// Slots between a trade's `settlement_slot` and its `expiry_slot`, i.e. how
    /// long a `Pending` trade stays releasable before it becomes refund-only.
    /// `0` is read as the legacy [`EXPIRY_WINDOW_SLOTS`] default, so a config
    /// written before this field existed keeps its old behaviour.
    pub expiry_window_slots: u64,
    /// `1` when `settle` must be handed the mint's `[b"agent", mint]` override.
    ///
    /// The override is an optional account, so a caller that omits it silently
    /// fell back to the global key - the policy was an operational habit rather
    /// than an enforced rule. With this set, omission fails closed
    /// (`MintAgentRequired`), which is what makes "this mint is cleared by its
    /// own Transfer Agent" a guarantee. Mints with no override cannot settle
    /// while it is on, so it is opt-in per deployment.
    pub per_mint_agents_required: u8,
    /// `1` when `settle` / `settle_batch` must verify that the recorded taker
    /// still holds a `kyc_gate` attestation at release time. Off by default;
    /// `set_kyc_policy` toggles it. The check reads the canonical KYC mint, so
    /// there is no mint address here to misconfigure.
    pub kyc_required: u8,
    pub bump: u8,
}

impl SettlementConfig {
    pub const LEN: usize = 8 + 32 + 64 + 1 + 32 + 8 + 1 + 1 + 1;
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

/// Validates a `propose_authority` call and returns the pending account to
/// store. Pure so the rotation policy can be unit-tested without a validator.
fn stage_authority_proposal(
    config: &SettlementConfig,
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
    config: &mut SettlementConfig,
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

/// Per-mint Transfer Agent override. The config's `transfer_agent_secp256k1` is
/// the fallback; a `[b"agent", mint]` PDA set by the config authority replaces
/// it for that one mint, so different asset classes can be cleared by different
/// regulated parties. `settle` reads this account when the caller passes it.
#[account]
pub struct MintAgentKey {
    /// Uncompressed secp256k1 public key (`x || y`), same encoding as the
    /// config's global key.
    pub transfer_agent_secp256k1: [u8; 64],
    pub bump: u8,
}

impl MintAgentKey {
    pub const LEN: usize = 8 + 64 + 1;
}

// -----------------------------------------------------------------------
// EVENTS
// -----------------------------------------------------------------------

// Typed events (catalog: `docs/features.md` §5.5). They are emitted through
// `sol_log_data`, so they land in the transaction's program data without
// changing any account layout or adding an instruction: an indexer can follow
// the clearinghouse from these instead of diffing account state, and a closed
// vault (whose record is gone after `close_settlement`) still leaves its
// terminal event behind. `docs/features.md` carries the full catalog.

/// The clearinghouse config was created. `pools_require_gate` is the immutable
/// initiation policy recorded at initialization.
#[event]
pub struct ConfigInitialized {
    pub authority: Pubkey,
    pub pools_require_gate: bool,
}

/// The Hooks program PDA allowed to route trades into escrow changed (the
/// default pubkey disables hook routing).
#[event]
pub struct HooksAuthorityUpdated {
    pub hooks_authority: Pubkey,
}

/// The Transfer Agent's secp256k1 key was set or rotated.
#[event]
pub struct TransferAgentUpdated {
    pub transfer_agent: [u8; 64],
}

/// The clearing horizon changed. It applies to trades initiated afterwards.
#[event]
pub struct ExpiryWindowUpdated {
    pub window_slots: u64,
}

/// Whether `settle` must be handed a per-mint agent override was turned on or
/// off.
#[event]
pub struct AgentPolicyUpdated {
    pub per_mint_required: bool,
}

/// Whether releases must verify the taker's KYC attestation was turned on or
/// off.
#[event]
pub struct KycPolicyUpdated {
    pub kyc_required: bool,
}

/// The config authority rotated. Both keys are emitted so an indexer can follow
/// the chain of custody without reading the old account state.
#[event]
pub struct AuthorityUpdated {
    pub previous: Pubkey,
    pub current: Pubkey,
}

/// A trade was escrowed. `amount` is what the escrow actually received (a
/// Token-2022 transfer fee can skim part of the transfer in flight), not what
/// the caller asked to settle.
#[event]
pub struct SettlementInitiated {
    pub trade_id: u64,
    pub taker: Pubkey,
    pub token_mint: Pubkey,
    pub amount: u64,
    pub settlement_slot: u64,
    pub expiry_slot: u64,
    /// The AMM pool PDA that initiated the trade, or the default pubkey for a
    /// standalone (authority-funded) trade.
    pub pool: Pubkey,
    /// The account that funded the escrow and is the only refund destination.
    pub refund_source: Pubkey,
}

/// A two-step authority rotation was started; the role has not moved yet.
#[event]
pub struct AuthorityProposed {
    pub current: Pubkey,
    pub pending: Pubkey,
    pub effective_slot: u64,
}

/// A pending authority rotation was cancelled by the current authority.
#[event]
pub struct AuthorityProposalCancelled {
    pub pending: Pubkey,
}

/// A trade was released against a Transfer Agent signature.
#[event]
pub struct TradeSettled {
    pub trade_id: u64,
    pub taker: Pubkey,
    pub token_mint: Pubkey,
    pub amount: u64,
}

/// A pending trade was cancelled and refunded by the config authority or the
/// initiating pool. `amount` is the whole escrow balance, which is what a
/// refund returns.
#[event]
pub struct SettlementCancelled {
    pub trade_id: u64,
    pub token_mint: Pubkey,
    pub amount: u64,
    pub refund_account: Pubkey,
}

/// A pending trade passed its release window and was refunded by the
/// permissionless `refund_expired` path.
#[event]
pub struct SettlementExpired {
    pub trade_id: u64,
    pub token_mint: Pubkey,
    pub amount: u64,
    pub refund_account: Pubkey,
}

/// A terminal trade's vault and escrow were closed and their rent reclaimed.
/// `residual` is any donated balance swept to the config authority first.
#[event]
pub struct SettlementClosed {
    pub trade_id: u64,
    pub residual: u64,
}

/// A per-mint Transfer Agent override was written.
#[event]
pub struct MintAgentSet {
    pub token_mint: Pubkey,
    pub transfer_agent: [u8; 64],
}

/// A per-mint override was removed; the mint falls back to the config's global
/// key.
#[event]
pub struct MintAgentCleared {
    pub token_mint: Pubkey,
}

// -----------------------------------------------------------------------
// INSTRUCTION ACCOUNTS
// -----------------------------------------------------------------------

// Anchor's `Option<T>` treats an account whose key equals the executing
// program's own ID as the `None` sentinel: callers omit an optional account
// by passing the settlement program ID in its place — there is no system
// "null account". Both optional accounts below use that convention, and
// every consumer of them handles the `None` case explicitly.

#[derive(Accounts)]
pub struct Initialize<'info> {
    #[account(
        init,
        payer = authority,
        space = SettlementConfig::LEN,
        seeds = [b"config"],
        bump
    )]
    pub settlement_config: Account<'info, SettlementConfig>,

    #[account(mut)]
    pub authority: Signer<'info>,

    /// This program's `ProgramData` account, which carries the upgrade
    /// authority that is allowed to initialize.
    /// CHECK: address and owner are pinned to this program's `ProgramData` PDA
    /// under the upgradeable loader, and the signer is matched against the
    /// authority it records, by `require_upgrade_authority`.
    pub program_data: UncheckedAccount<'info>,

    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct SetExpiryWindow<'info> {
    #[account(
        mut,
        seeds = [b"config"],
        bump = settlement_config.bump,
        has_one = authority @ ErrorCode::Unauthorized
    )]
    pub settlement_config: Account<'info, SettlementConfig>,

    pub authority: Signer<'info>,
}

#[derive(Accounts)]
pub struct SetTransferAgent<'info> {
    #[account(
        mut,
        seeds = [b"config"],
        bump = settlement_config.bump,
        has_one = authority @ ErrorCode::Unauthorized
    )]
    pub settlement_config: Account<'info, SettlementConfig>,

    pub authority: Signer<'info>,
}

#[derive(Accounts)]
pub struct ProposeAuthority<'info> {
    #[account(
        seeds = [b"config"],
        bump = settlement_config.bump,
        has_one = authority @ ErrorCode::Unauthorized
    )]
    pub settlement_config: Account<'info, SettlementConfig>,

    /// The current config authority; it pays the pending PDA's rent.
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
    #[account(mut, seeds = [b"config"], bump = settlement_config.bump)]
    pub settlement_config: Account<'info, SettlementConfig>,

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
        seeds = [b"config"],
        bump = settlement_config.bump,
        has_one = authority @ ErrorCode::Unauthorized
    )]
    pub settlement_config: Account<'info, SettlementConfig>,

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

#[derive(Accounts)]
#[instruction(trade_id: u64)]
pub struct InitiateSettlement<'info> {
    #[account(
        init,
        payer = authority,
        space = SettlementVault::LEN,
        seeds = [b"settlement", trade_id.to_le_bytes().as_ref()],
        bump
    )]
    pub settlement_vault: Account<'info, SettlementVault>,

    /// The pool's per-trade custody account holding this trade's swap
    /// output (pool flow), or any account owned by the signing authority
    /// (standalone flow). The signer must own it, since it is the authority
    /// on the transferring CPI — this is what keeps a pool's shared
    /// reserves out of reach of a trade it did not route into custody.
    #[account(
        mut,
        constraint =
            source_token_account.owner == authority.key()
            @ ErrorCode::SourceNotOwnedByAuthority
    )]
    pub source_token_account: InterfaceAccount<'info, TokenAccount>,

    /// This trade's escrow token account, owned by the fixed escrow authority
    /// PDA. It does not exist before this instruction, so it is passed
    /// unchecked (Anchor cannot validate an account that is not there yet) and
    /// its address is pinned by the `seeds` constraint instead. The handler
    /// creates and initializes it, which is what writes the mint and the owner
    /// the later `settle`/`cancel_settlement` calls re-check.
    /// CHECK: address pinned by `seeds`; created and initialized by the handler.
    #[account(mut, seeds = [b"escrow", trade_id.to_le_bytes().as_ref()], bump)]
    pub settlement_vault_token: UncheckedAccount<'info>,

    pub token_mint: InterfaceAccount<'info, Mint>,

    /// CHECK: The eventual recipient of the tokens. Stored in the vault and
    /// bound into the Transfer Agent's signed message at settle time.
    pub taker: UncheckedAccount<'info>,

    /// The AMM pool PDA moving the tokens (pool flow), or the config
    /// authority moving its custody account (standalone flow). Signs the CPI.
    #[account(mut)]
    pub authority: Signer<'info>,

    /// The AMM pool, when the caller is one (pool flow). Omitted — replaced
    /// by the settlement program ID — on the standalone path. Ownership by
    /// a wired AMM program is checked in the handler.
    /// CHECK: owner-whitelisted against `POOL_PROGRAMS` in the handler; the
    /// PDA-signature property makes it a genuine pool PDA.
    pub pool: Option<UncheckedAccount<'info>>,

    /// The clearinghouse config. Required: it decides the gate policy and
    /// (at settle time) the Transfer Agent key.
    #[account(
        seeds = [b"config"],
        bump = settlement_config.bump
    )]
    pub settlement_config: Account<'info, SettlementConfig>,

    pub token_program: Interface<'info, TokenInterface>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct Settle<'info> {
    #[account(
        mut,
        seeds = [b"settlement", &settlement_vault.trade_id.to_le_bytes()],
        bump = settlement_vault.bump
    )]
    pub settlement_vault: Account<'info, SettlementVault>,

    #[account(
        seeds = [b"config"],
        bump = settlement_config.bump
    )]
    pub settlement_config: Account<'info, SettlementConfig>,

    /// Optional per-mint Transfer Agent override. Callers pass the settlement
    /// program ID (the Option None sentinel) when the mint has no override; the
    /// handler pins a supplied account to the canonical `[b"agent", mint]` PDA
    /// and uses its key instead of the config's global key.
    pub mint_agent: Option<Account<'info, MintAgentKey>>,

    /// The escrowed mint, required by the checked transfer Token-2022 needs for
    /// a hook-bearing (RWA) mint. Pinned to the mint the vault recorded.
    #[account(
        constraint =
            token_mint.key() == settlement_vault.token_mint
            @ ErrorCode::MintMismatch
    )]
    pub token_mint: InterfaceAccount<'info, Mint>,

    /// This trade's escrow token account: the `[b"escrow", trade_id]` PDA of
    /// this program, owned by `escrow_authority`. Address, mint and owner are
    /// all pinned, so a release can only ever move the tokens this vault
    /// recorded.
    #[account(
        mut,
        seeds = [b"escrow", settlement_vault.trade_id.to_le_bytes().as_ref()],
        bump,
        constraint =
            vault_token_account.mint == settlement_vault.token_mint
            @ ErrorCode::MintMismatch,
        constraint =
            vault_token_account.owner == escrow_authority.key()
            @ ErrorCode::InvalidVaultTokenAccount
    )]
    pub vault_token_account: InterfaceAccount<'info, TokenAccount>,

    /// The PDA that owns every escrow token account. It is the transfer's
    /// authority - signed by this program's `invoke_signed`, never by the
    /// transaction - which is what makes the escrow unreachable to anyone else.
    /// CHECK: derived by seed and pinned by the `seeds` constraint; it holds no
    /// data of its own (it may not even exist as an account yet).
    #[account(seeds = [b"escrow_authority"], bump)]
    pub escrow_authority: UncheckedAccount<'info>,

    #[account(
        mut,
        constraint =
            taker_token_account.mint == settlement_vault.token_mint
            @ ErrorCode::MintMismatch,
        constraint =
            taker_token_account.owner == settlement_vault.taker
            @ ErrorCode::InvalidTakerTokenAccount
    )]
    pub taker_token_account: InterfaceAccount<'info, TokenAccount>,

    /// The recorded taker's KYC attestation account, required when the config
    /// sets `kyc_required`. Callers pass the settlement program ID (the Option
    /// None sentinel) when the policy is off. The handler pins the account to
    /// the canonical KYC mint, the vault's recorded taker and a positive
    /// balance; the address is not pinned because `kyc_gate` does not require
    /// attestations to live at an ATA.
    /// CHECK: owner, mint and amount are checked in `require_taker_kyc`.
    pub taker_kyc_account: Option<UncheckedAccount<'info>>,

    pub token_program: Interface<'info, TokenInterface>,
}

#[derive(Accounts)]
pub struct SettleBatch<'info> {
    #[account(
        seeds = [b"config"],
        bump = settlement_config.bump
    )]
    pub settlement_config: Account<'info, SettlementConfig>,

    /// The fixed owner of every escrow; signs each release inside the program.
    /// CHECK: derived by seed and pinned by the `seeds` constraint.
    #[account(seeds = [b"escrow_authority"], bump)]
    pub escrow_authority: UncheckedAccount<'info>,

    pub token_program: Interface<'info, TokenInterface>,
}

#[derive(Accounts)]
pub struct CancelSettlement<'info> {
    #[account(
        mut,
        seeds = [b"settlement", &settlement_vault.trade_id.to_le_bytes()],
        bump = settlement_vault.bump
    )]
    pub settlement_vault: Account<'info, SettlementVault>,

    /// The clearinghouse config on the standalone/authority path. Omitted
    /// (the settlement program ID is passed in its place) on the pool path.
    /// Deliberately constraint-free: Anchor's constraint evaluation on
    /// `Option` accounts is not the place to gamble, so the handler checks
    /// the canonical address and the `authority` link itself.
    pub settlement_config: Option<Account<'info, SettlementConfig>>,

    /// The initiating pool, on the pool path. Omitted — replaced by the
    /// settlement program ID — on the config path.
    /// CHECK: on the pool path the handler requires ownership by a wired
    /// AMM program and equality with both the signer and the vault's
    /// recorded `pool`.
    pub pool: Option<UncheckedAccount<'info>>,

    /// The escrowed mint, required by the checked transfer Token-2022 needs for
    /// a hook-bearing (RWA) mint. Pinned to the mint the vault recorded.
    #[account(
        constraint =
            token_mint.key() == settlement_vault.token_mint
            @ ErrorCode::MintMismatch
    )]
    pub token_mint: InterfaceAccount<'info, Mint>,

    /// This trade's escrow token account, pinned exactly as in `settle`.
    #[account(
        mut,
        seeds = [b"escrow", settlement_vault.trade_id.to_le_bytes().as_ref()],
        bump,
        constraint =
            vault_token_account.mint == settlement_vault.token_mint
            @ ErrorCode::MintMismatch,
        constraint =
            vault_token_account.owner == escrow_authority.key()
            @ ErrorCode::InvalidVaultTokenAccount
    )]
    pub vault_token_account: InterfaceAccount<'info, TokenAccount>,

    /// The PDA that owns every escrow token account; the refund's authority.
    /// CHECK: derived by seed and pinned by the `seeds` constraint.
    #[account(seeds = [b"escrow_authority"], bump)]
    pub escrow_authority: UncheckedAccount<'info>,

    /// The escrow's refund destination. Its *address* cannot be pinned in the
    /// context, because which account is correct depends on whether the trade
    /// was routed (S-1): the funder, except when the funder is the hooks custody
    /// ATA, in which case the recorded taker. `require_refund_destination` holds
    /// the rule and runs in the handler; both branches are derived from vault
    /// state, so a cancellation still cannot be redirected to an account the
    /// canceller picks.
    #[account(
        mut,
        constraint =
            refund_token_account.mint == settlement_vault.token_mint
            @ ErrorCode::MintMismatch
    )]
    pub refund_token_account: InterfaceAccount<'info, TokenAccount>,

    /// The config authority (standalone path) or the initiating pool PDA
    /// (pool path) cancelling the trade.
    pub authority: Signer<'info>,

    pub token_program: Interface<'info, TokenInterface>,
}

/// The batch mirror of [`CancelSettlement`]: the config authority, the shared
/// mint and the escrow authority are named here, and each trade's vault, escrow
/// and refund accounts arrive as remaining accounts (see
/// [`crate::settlement::cancel_settlement_batch`]).
#[derive(Accounts)]
pub struct CancelSettlementBatch<'info> {
    #[account(
        seeds = [b"config"],
        bump = config.bump,
        has_one = authority @ ErrorCode::Unauthorized,
    )]
    pub config: Account<'info, SettlementConfig>,

    /// The config authority; the only party allowed to sweep a cohort.
    pub authority: Signer<'info>,

    /// The escrowed mint. One batch is one asset, which is what makes the hook
    /// accounts shareable: every transfer in the batch runs against this mint.
    pub token_mint: InterfaceAccount<'info, Mint>,

    /// The PDA that owns every escrow token account and signs the refunds.
    /// CHECK: derived by seed and pinned by the `seeds` constraint.
    #[account(seeds = [b"escrow_authority"], bump)]
    pub escrow_authority: UncheckedAccount<'info>,

    pub token_program: Interface<'info, TokenInterface>,
}

#[derive(Accounts)]
pub struct RefundExpired<'info> {
    #[account(
        mut,
        seeds = [b"settlement", &settlement_vault.trade_id.to_le_bytes()],
        bump = settlement_vault.bump
    )]
    pub settlement_vault: Account<'info, SettlementVault>,

    /// The escrowed mint; pinned to the vault's recorded mint.
    #[account(
        constraint = token_mint.key() == settlement_vault.token_mint @ ErrorCode::MintMismatch
    )]
    pub token_mint: InterfaceAccount<'info, Mint>,

    /// This trade's escrow token account, pinned exactly as in `settle`.
    #[account(
        mut,
        seeds = [b"escrow", settlement_vault.trade_id.to_le_bytes().as_ref()],
        bump,
        constraint =
            vault_token_account.mint == settlement_vault.token_mint
            @ ErrorCode::MintMismatch,
        constraint =
            vault_token_account.owner == escrow_authority.key()
            @ ErrorCode::InvalidVaultTokenAccount
    )]
    pub vault_token_account: InterfaceAccount<'info, TokenAccount>,

    /// The PDA that owns every escrow token account; signs the refund.
    /// CHECK: derived by seed and pinned by the `seeds` constraint.
    #[account(seeds = [b"escrow_authority"], bump)]
    pub escrow_authority: UncheckedAccount<'info>,

    /// Derived from vault state exactly as in `cancel_settlement`
    /// (`require_refund_destination`): the auto-refund cannot be redirected to
    /// an account of the caller's choosing, and on a routed trade it pays the
    /// recorded taker rather than the custody ATA that funded it.
    #[account(
        mut,
        constraint =
            refund_token_account.mint == settlement_vault.token_mint
            @ ErrorCode::MintMismatch
    )]
    pub refund_token_account: InterfaceAccount<'info, TokenAccount>,

    pub token_program: Interface<'info, TokenInterface>,
}

#[derive(Accounts)]
pub struct CloseSettlement<'info> {
    /// `close` returns the vault's rent to the config authority on success.
    #[account(
        mut,
        seeds = [b"settlement", &settlement_vault.trade_id.to_le_bytes()],
        bump = settlement_vault.bump,
        close = authority
    )]
    pub settlement_vault: Account<'info, SettlementVault>,

    #[account(
        seeds = [b"config"],
        bump = settlement_config.bump,
        has_one = authority @ ErrorCode::Unauthorized
    )]
    pub settlement_config: Account<'info, SettlementConfig>,

    /// The config authority: receives both rent refunds.
    #[account(mut)]
    pub authority: Signer<'info>,

    /// Writable because a mint that charges a transfer fee is credited the
    /// escrow's withheld fees before the close (T-1).
    #[account(
        mut,
        constraint = token_mint.key() == settlement_vault.token_mint @ ErrorCode::MintMismatch
    )]
    pub token_mint: InterfaceAccount<'info, Mint>,

    /// The trade's escrow token account; must be empty and is closed by the
    /// handler via the token program.
    #[account(
        mut,
        seeds = [b"escrow", settlement_vault.trade_id.to_le_bytes().as_ref()],
        bump,
        constraint =
            vault_token_account.mint == settlement_vault.token_mint
            @ ErrorCode::MintMismatch,
        constraint =
            vault_token_account.owner == escrow_authority.key()
            @ ErrorCode::InvalidVaultTokenAccount
    )]
    pub vault_token_account: InterfaceAccount<'info, TokenAccount>,

    /// CHECK: derived by seed and pinned by the `seeds` constraint; signs the
    /// token account's close.
    #[account(seeds = [b"escrow_authority"], bump)]
    pub escrow_authority: UncheckedAccount<'info>,

    pub token_program: Interface<'info, TokenInterface>,

    /// Where a terminal escrow's residual balance is swept before the account is
    /// closed. This is a donation, never the trade's amount (`settle` moves that
    /// to the taker), so it goes to the config authority and is pinned to that
    /// authority's ATA for the mint: the sweep cannot be pointed anywhere else.
    #[account(
        mut,
        token::mint = token_mint,
        token::authority = authority,
        constraint = residual_account.key()
            == get_associated_token_address_with_program_id(
                &authority.key(),
                &token_mint.key(),
                &token_program.key(),
            ) @ ErrorCode::InvalidRefundAccount
    )]
    pub residual_account: InterfaceAccount<'info, TokenAccount>,
}

#[derive(Accounts)]
pub struct SetMintAgent<'info> {
    #[account(
        seeds = [b"config"],
        bump = settlement_config.bump,
        has_one = authority @ ErrorCode::Unauthorized
    )]
    pub settlement_config: Account<'info, SettlementConfig>,

    #[account(mut)]
    pub authority: Signer<'info>,

    /// The mint the override applies to; also names the `[b"agent", mint]` PDA.
    pub token_mint: InterfaceAccount<'info, Mint>,

    #[account(
        init_if_needed,
        payer = authority,
        space = MintAgentKey::LEN,
        seeds = [b"agent", token_mint.key().as_ref()],
        bump
    )]
    pub mint_agent: Account<'info, MintAgentKey>,

    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct ClearMintAgent<'info> {
    #[account(
        seeds = [b"config"],
        bump = settlement_config.bump,
        has_one = authority @ ErrorCode::Unauthorized
    )]
    pub settlement_config: Account<'info, SettlementConfig>,

    #[account(mut)]
    pub authority: Signer<'info>,

    pub token_mint: InterfaceAccount<'info, Mint>,

    /// `close` refunds the override's rent to the config authority.
    #[account(
        mut,
        seeds = [b"agent", token_mint.key().as_ref()],
        bump = mint_agent.bump,
        close = authority
    )]
    pub mint_agent: Account<'info, MintAgentKey>,
}

// -----------------------------------------------------------------------
// ERROR CODES
// -----------------------------------------------------------------------

#[error_code]
pub enum ErrorCode {
    #[msg("Settlement slot must be in the future")]
    InvalidSettlementSlot,
    #[msg("Settlement period has not yet ended")]
    SettlementPeriodNotOver,
    #[msg("Trade is already settled, cancelled or expired")]
    AlreadySettled,
    #[msg("Trade is not pending")]
    NotPending,
    #[msg("Transfer Agent signature verification failed")]
    SignatureVerificationFailed,
    #[msg("Recovered key does not match the authorized Transfer Agent")]
    UnauthorizedTransferAgent,
    #[msg("The configured Transfer Agent key cannot be empty")]
    InvalidTransferAgentKey,
    #[msg("The source token account is not owned by the signing authority")]
    SourceNotOwnedByAuthority,
    #[msg("Token account mint does not match the settlement mint")]
    MintMismatch,
    #[msg("Escrow token account is not the trade's escrow PDA, or it is not owned by the escrow authority")]
    InvalidVaultTokenAccount,
    #[msg("The taker token account does not belong to the vault's taker")]
    InvalidTakerTokenAccount,
    #[msg("Nothing to settle: the source account is empty")]
    EmptySettlement,
    #[msg("Only the config authority may perform this action")]
    Unauthorized,
    #[msg("Caller is not a pool authorized to route trades into settlement")]
    UnauthorizedPool,
    #[msg("This settlement config requires initiation by a wired AMM pool")]
    GateRequired,
    #[msg("Only the program's upgrade authority may initialize the settlement config")]
    UnauthorizedInitializer,
    #[msg("Refund account is not the account that funded this escrow")]
    InvalidRefundAccount,
    #[msg("The settlement amount must be greater than zero and no larger than the source balance")]
    InvalidSettlementAmount,
    #[msg("The trade's T+N release window has expired; it can only be refunded")]
    SettlementExpired,
    #[msg("The trade has not reached its refund deadline yet")]
    SettlementNotExpired,
    #[msg("The secp256k1 signature is not in low-s form")]
    HighSignatureS,
    #[msg("The recorded taker cannot be the default pubkey")]
    InvalidTaker,
    #[msg("The per-mint agent account is not the canonical [b\"agent\", mint] PDA")]
    InvalidMintAgent,
    #[msg("The escrow still holds tokens; settle, cancel or refund it first")]
    EscrowNotEmpty,
    #[msg("The trade is still pending; settle, cancel or expire it before closing")]
    StillPending,
    #[msg("The new authority cannot be the default pubkey")]
    InvalidAuthority,
    // Appended last on purpose: Anchor derives each code from the variant's
    // position, so inserting earlier would renumber every code after it.
    #[msg("The expiry window is outside the allowed range")]
    InvalidExpiryWindow,
    #[msg("This mint must be settled through its per-mint agent override account")]
    MintAgentRequired,
    #[msg("A settlement batch must carry at least one trade id")]
    EmptyBatch,
    #[msg("A settlement batch may carry at most 8 trade ids")]
    BatchTooLarge,
    #[msg("The same trade id appears twice in one batch")]
    DuplicateInBatch,
    #[msg("A batch account is not the canonical PDA for its trade id")]
    InvalidBatchAccount,
    #[msg("A settlement batch is missing its per-trade accounts or hook accounts")]
    BatchAccountsMismatch,
    #[msg("A batch account must be writable")]
    BatchAccountNotWritable,
    #[msg("Nothing to settle: every item in the batch was already terminal")]
    NothingToSettle,
    #[msg("The authority rotation delay is longer than the program allows")]
    DelayTooLong,
    #[msg("The authority proposal's timelock has not elapsed yet")]
    ProposalNotReady,
    #[msg("The trade's escrow token account could not be created at its address")]
    EscrowNotCreatable,
    #[msg("This settlement requires the taker to hold a valid KYC attestation")]
    KycRequired,
    #[msg("The taker's KYC attestation account is not valid")]
    InvalidKycAccount,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signature_with_s(s: [u8; 32]) -> [u8; 64] {
        let mut signature = [0u8; 64];
        signature[32..].copy_from_slice(&s);
        signature
    }

    #[test]
    fn low_s_accepts_zero_and_the_half_order_boundary() {
        assert!(is_low_s(&signature_with_s([0u8; 32])));
        assert!(is_low_s(&signature_with_s(HALF_CURVE_ORDER)));
    }

    #[test]
    fn low_s_rejects_the_high_twin_and_maximum() {
        let mut above = HALF_CURVE_ORDER;
        // n/2 + 1: the smallest high-s value.
        for i in (0..32).rev() {
            if above[i] != 0xff {
                above[i] += 1;
                break;
            }
            above[i] = 0;
        }
        assert!(!is_low_s(&signature_with_s(above)));
        assert!(!is_low_s(&signature_with_s([0xffu8; 32])));
    }

    /// xorshift64*, so the corpus is reproducible from the seed alone.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn scalar(&mut self) -> [u8; 32] {
            let mut out = [0u8; 32];
            for chunk in out.chunks_mut(8) {
                chunk.copy_from_slice(&self.next().to_le_bytes());
            }
            out
        }
    }

    /// Little-endian byte-wise addition, for building `s + 1` in a test.
    fn inc_be(mut v: [u8; 32]) -> [u8; 32] {
        for byte in v.iter_mut().rev() {
            let (sum, carry) = byte.overflowing_add(1);
            *byte = sum;
            if !carry {
                break;
            }
        }
        v
    }

    /// `v - 1`, big-endian. Only called on values the test knows are non-zero.
    fn dec_be(mut v: [u8; 32]) -> [u8; 32] {
        for byte in v.iter_mut().rev() {
            let (diff, borrow) = byte.overflowing_sub(1);
            *byte = diff;
            if !borrow {
                break;
            }
        }
        v
    }

    /// `n - s` for the secp256k1 order `n = 2 * (n/2) + 1`, byte-wise.
    fn twin_be(s: [u8; 32]) -> [u8; 32] {
        let n = {
            let mut n = [0u8; 32];
            let mut carry = 0u16;
            for i in (0..32).rev() {
                let doubled = u16::from(HALF_CURVE_ORDER[i]) * 2 + carry;
                n[i] = (doubled & 0xff) as u8;
                carry = doubled >> 8;
            }
            assert_eq!(carry, 0, "the order fits in 256 bits");
            inc_be(n)
        };
        let mut out = [0u8; 32];
        let mut borrow = 0u16;
        for i in (0..32).rev() {
            let lhs = u16::from(n[i]);
            let rhs = u16::from(s[i]) + borrow;
            if lhs >= rhs {
                out[i] = (lhs - rhs) as u8;
                borrow = 0;
            } else {
                out[i] = (lhs + 256 - rhs) as u8;
                borrow = 1;
            }
        }
        out
    }

    /// The low-s rule is the only thing that stops a signature and its `(n-s)`
    /// twin both being accepted as distinct authorizations, so it is the one
    /// predicate here worth fuzzing: for every non-zero `s` below the order,
    /// exactly one of the pair is accepted.
    #[test]
    fn exactly_one_of_a_signature_and_its_twin_is_low_s() {
        let mut rng = Rng(0xFACE_B00C_1357_9BDF);
        for _ in 0..2_000 {
            let s = rng.scalar();
            // Stay strictly inside (0, n/2] so the twin is a legal scalar.
            let s = if is_low_s(&signature_with_s(s)) && s != [0u8; 32] {
                s
            } else {
                [0u8; 32]
            };
            let s = if s == [0u8; 32] {
                // A fixed non-zero, low half scalar.
                let mut v = HALF_CURVE_ORDER;
                v[31] = v[31].saturating_sub(1);
                v
            } else {
                s
            };

            let twin = twin_be(s);
            assert!(is_low_s(&signature_with_s(s)));
            assert!(
                !is_low_s(&signature_with_s(twin)),
                "the (n-s) twin of a low signature must be refused"
            );
        }
    }

    /// Boundary and monotonicity: the predicate is a byte-wise comparison, so a
    /// scalar below a low one is low and a scalar above a high one is high.
    #[test]
    fn low_s_is_monotone_around_the_boundary() {
        let at_boundary = HALF_CURVE_ORDER;
        assert!(is_low_s(&signature_with_s(at_boundary)));
        let above = inc_be(at_boundary);
        assert!(!is_low_s(&signature_with_s(above)));

        let mut rng = Rng(0x0BAD_C0DE_DEAD_BEEF);
        for _ in 0..500 {
            let s = rng.scalar();
            let low = is_low_s(&signature_with_s(s));
            if s != [0u8; 32] {
                assert_eq!(low, is_low_s(&signature_with_s(dec_be(s))));
            }
            // Saturating at 0xff..ff, the largest scalar stays high.
            if s != [0xffu8; 32] {
                assert_eq!(low, is_low_s(&signature_with_s(inc_be(s))));
            }
        }
    }

    #[test]
    fn account_sizes_match_the_documented_layouts() {
        // 8 discriminator + 8 id + 32 taker + 32 mint + 8 amount +
        // 8 settlement_slot + 8 expiry_slot + 1 status + 32 pool +
        // 32 refund_source + 1 bump.
        assert_eq!(SettlementVault::LEN, 170);
        assert_eq!(MintAgentKey::LEN, 73);
        assert_eq!(SettlementConfig::LEN, 138 + 8 + 1 + 1);
    }

    #[test]
    fn the_expiry_window_extends_past_the_settlement_slot() {
        const { assert!(EXPIRY_WINDOW_SLOTS > 0) };
        let settlement_slot = 1_000u64;
        let expiry = settlement_slot
            .checked_add(EXPIRY_WINDOW_SLOTS)
            .expect("no overflow for a realistic slot");
        assert!(expiry > settlement_slot);
    }
}
