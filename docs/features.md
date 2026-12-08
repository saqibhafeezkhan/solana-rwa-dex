# Feature Specification — Solana RWA DEX

A complete, feature-by-feature specification of the Solana RWA DEX: all eleven
on-chain programs, the shared Rust libraries, the web trading console, the
off-chain service placeholders, and the build/test/deploy tooling.

**Audience:** smart-contract engineers and auditors. Each feature states what it
does, the mechanism that implements it, the accounts/instructions that expose it,
the guards that constrain it, and where it is verified.

**How this document relates to the other docs**

| Document | Relationship |
| :--- | :--- |
| [`architecture.md`](architecture.md) | System topology and end-to-end trade lifecycle. This document is the feature-level companion. |
| [`risk.md`](risk.md) | The risk taxonomy and five-tier control model that these features implement. |
| [`trading-strategies.md`](trading-strategies.md) | How each AMM feature is used by market makers and traders. |
| [`security-review.md`](security-review.md) | Findings (D-1, H-1, M-1…M-9, L-1…L-8) and the invariants that resulted. |
| `programs/<name>/README.md` | Per-program deep dives: full account structs and error tables. |

> Counts quoted as "reported" (test totals, build status) come from the
> repository READMEs and were not re-executed while authoring this document.
> Everything else — instruction names, PDAs, constants, guards — was read from
> the source tree.

---

## Table of contents

- [1. Feature map](#1-feature-map)
- [2. Program inventory](#2-program-inventory)
- [3. On-chain features](#3-on-chain-features)
  - [3.1 Token-2022 RWA issuance — `rwa_mint`](#31-token-2022-rwa-issuance--rwa_mint)
  - [3.2 Transfer-hook whitelist — `transfer_hook`](#32-transfer-hook-whitelist--transfer_hook)
  - [3.3 Soulbound KYC gate — `kyc_gate`](#33-soulbound-kyc-gate--kyc_gate)
  - [3.4 TWAP oracle & circuit breaker — `oracle`](#34-twap-oracle--circuit-breaker--oracle)
  - [3.5 T+N settlement clearinghouse — `settlement`](#35-tn-settlement-clearinghouse--settlement)
  - [3.6 Post-swap settlement hook — `hooks`](#36-post-swap-settlement-hook--hooks)
  - [3.7 CLMM engine — `clmm`](#37-clmm-engine--clmm)
  - [3.8 DLMM engine — `dlmm`](#38-dlmm-engine--dlmm)
  - [3.9 Maverick DDAMM engine — `maverick`](#39-maverick-ddamm-engine--maverick)
  - [3.10 TWAMM engine — `twamm`](#310-twamm-engine--twamm)
  - [3.11 Protocol fees and transferable positions (all AMMs)](#311-protocol-fees-and-transferable-positions-all-amms)
  - [3.12 Limit order book — `order_book`](#312-limit-order-book--order_book)
- [4. Shared library features](#4-shared-library-features)
  - [4.1 `math_core`](#41-math_core)
  - [4.2 `program_governance`](#42-program_governance)
- [5. Cross-cutting protocol features](#5-cross-cutting-protocol-features)
- [6. Web console features](#6-web-console-features)
- [7. Off-chain services & infrastructure](#7-off-chain-services--infrastructure)
- [8. Tooling, testing & deployment](#8-tooling-testing--deployment)
- [9. Feature status matrix](#9-feature-status-matrix)
- [10. Known gaps & roadmap](#10-known-gaps--roadmap)

---

## 1. Feature map

The protocol is best understood as **compliance rails** (who may hold, trade,
and settle) wrapped around **four AMM engines and a limit order book** (how price
is discovered), all sharing one math library and one authority model.

```mermaid
flowchart LR
    subgraph Rails
        Mint["rwa_mint\nToken-2022 issuance"]
        Hook["transfer_hook\nMerkle whitelist"]
        Kyc["kyc_gate\nSoulbound KYC"]
        Orc["oracle\nTWAP + breaker"]
        Set["settlement\nT+N escrow"]
        Hooks["hooks\npost-swap routing"]
    end
    subgraph Engines
        CLMM["clmm"]
        DLMM["dlmm"]
        MAV["maverick"]
        TWAMM["twamm"]
        OB["order_book"]
    end
    subgraph Shared
        Math["math_core"]
        Gov["program_governance"]
    end
    Engines --> Math
    Engines -.->|CPI| Kyc
    Engines -.->|CPI| Orc
    Engines -.->|CPI| Hooks
    OB -.->|CPI| Kyc
    OB -.->|CPI| Hooks
    Hooks --> Set
    Mint --> Hook
```

| # | Feature | Owner | Status |
| :-- | :--- | :--- | :--- |
| F1 | Permissionless Token-2022 RWA mint factory (hook + metadata + delegate + fee) | `rwa_mint` | Implemented |
| F2 | Dual-proof RFC-6962 Merkle whitelist on every transfer | `transfer_hook` | Implemented |
| F3 | Soulbound, revocable institutional KYC attestations + pre-trade CPI gate | `kyc_gate` | Implemented |
| F4 | 100-slot TWAP ring buffer, deviation guard, permissionless circuit breaker | `oracle` | Implemented |
| F5 | T+N escrow with secp256k1 Transfer Agent release + constrained refunds | `settlement` | Implemented |
| F6 | Post-swap hook routing AMM output into settlement | `hooks` | Implemented |
| F7 | Concentrated liquidity with bitmap-verified tick walk | `clmm` | Implemented |
| F8 | Discrete zero-slippage bins with dynamic fees | `dlmm` | Implemented |
| F9 | Directional, self-migrating bins with move-chain withdrawals | `maverick` | Implemented |
| F10 | Time-sliced block orders with virtual netting | `twamm` | Implemented |
| F11 | Q64.64 / U256 math and CLMM primitives | `math_core` | Implemented |
| F12 | Upgrade-authority gated one-time initializers | `program_governance` | Implemented |
| F13 | Optional KYC / oracle / settlement "wiring rails" per AMM pool | all AMMs | Implemented |
| F14 | Non-trapping pause invariant | all AMMs + settlement | Implemented |
| F15 | Wallet-integrated trading console: one page per protocol, demo mode, RBAC and multisig staging | `app/web` | Implemented |
| F16 | Localnet bootstrap: build + deploy + seed + self-check swap | `app/web` + `scripts` | Implemented |
| F17 | Off-chain indexer / oracle keeper / analytics | `services/*` | Placeholder |
| F18 | Shared TS package for the protocol + frontend | `packages/shared` | Placeholder |
| F19 | Docker / ops configuration for local, devnet, prod | `infra` | Placeholder |
| F20 | Resting limit orders with partial fills, isolated escrow, KYC gate and optional T+N routing | `order_book` | Implemented |

---

## 2. Program inventory

Program IDs are cluster-independent: they are baked into each crate's
`declare_id!` and into the keypairs under `target/deploy`, so client PDAs do not
change between `localnet`, `devnet` and `mainnet-beta`.

| Program | Program ID | Role |
| :--- | :--- | :--- |
| `clmm` | `GKvqhzy7V6MN8YRuQchWahMJLG4cbHWdWzEWyoSG1XNU` | Uniswap-v3-style concentrated liquidity |
| `dlmm` | `5JPnmJouZ3yE9Xwaacjtr5F2E1ShYGxJ1mR4UV9EFE3c` | Discrete bin dynamic liquidity |
| `hooks` | `B5thQMyLNmPsgWVnsscaP4BFUMVW7QFwnufiJKq6Y1DA` | Post-swap escrow routing |
| `kyc_gate` | `7Tqk6HWJcnEPAdNdRy4ZfqreaNuT9nqFSCLdnLCYnDK1` | Soulbound KYC attestations |
| `maverick` | `9hQXDPwodmaTZYaAEDVE8EWRKb3d39Wr2Lb3zFgSaBW4` | Directional dynamic-distribution AMM |
| `oracle` | `4ENC2RRJGUhttqMvqztBBFtP7dn3cvMQZvgfBG1pmFoj` | TWAP + circuit breaker |
| `order_book` | `3ACX2Lc67uZW65PA3QbYRLttmxE766eSDyD9Sd2yggwD` | Limit orders + partial fills |
| `rwa_mint` | `5GbeJh4sySASsdH2zRdFX85LuXnu5y3rBkqhVi76Lzho` | Token-2022 RWA mint factory |
| `settlement` | `58sKC5UqKZrMrSj5bGoEdyfwbckm2CwvrHPDCbESoLJ6` | T+N escrow clearinghouse |
| `transfer_hook` | `fo9ANuG3MfLiiQcqipXLNaSoPoMyp4ArAzJtwNbhxNS` | Merkle whitelist transfer hook |
| `twamm` | `FeApqgNan2ifjbhzK1dvDJxdEM45xEEgFJPpCzKr72H9` | Time-weighted average market maker |

Shared libraries (not deployed; compiled into the programs):

- **`libs/math_core`** — Q64.64 fixed point, U256, tick/sqrt-price math, swap steps.
- **`libs/program_governance`** — `require_upgrade_authority` and `ensure_pda_account`.

---

## 3. On-chain features

Each subsection follows the same shape: **purpose → instructions → mechanisms &
guards → PDAs → verification.**

### 3.1 Token-2022 RWA issuance — `rwa_mint`

**Purpose.** Create and manage SPL Token-2022 mints purpose-built for
tokenized real-world assets: regulatory restrictions enforced by the token
standard itself rather than by a wrapper contract.

**Instructions**

| Instruction | Signature | Notes |
| :--- | :--- | :--- |
| `create_rwa_mint` | `(params: RwaMintParams)` | Permissionless factory; creates the account, initializes extensions, base mint and embedded metadata. |
| `mint_to` | `(amount: u64)` | Mint-authority only. |
| `mint_to_batch` | `(amounts: Vec<u64>)` | Mint-authority only; up to 20 destinations in `remaining_accounts`, validated as a whole before the first CPI. |
| `transfer` | `(amount)` | Moves the tokens through `transfer_checked` with the hook's accounts (the hook program id, meta list, both `WhitelistEntry` PDAs, config) in `remaining_accounts`. Nothing is appended to the data: Token-2022 builds the hook's own data and requires an exact length. |
| `propose_transfer_hook` | `(new_program: Pubkey, delay_slots: u64)` | Upgrade-authority only; records a timelocked hook change at `[b"rwa-hook-proposal", mint]`. |
| `accept_transfer_hook` | `()` | Upgrade-authority only, at or after the proposal's `effective_slot`; signs the Token-2022 hook update with the per-mint PDA. |
| `cancel_transfer_hook` | `()` | Upgrade-authority only; clears a pending hook change before it is accepted. |
| `update_transfer_fee` | `(new_fee_basis_points: u16, new_maximum_fee: u64)` | Fee-authority only. |

**Enabled Token-2022 extensions**

| Extension | Feature enabled |
| :--- | :--- |
| `TransferHook` | Binds the mint to the whitelist hook program. |
| `MetadataPointer` | Points the metadata interface at the mint itself. |
| `TokenMetadata` | Embeds name / symbol / URI (ISIN, CUSIP, prospectus, NAV). |
| `PermanentDelegate` | Regulatory seizure / recovery authority (bypasses owner signature). |
| `TransferFeeConfig` | Basis-point fee with a maximum cap, claimed by the fee authority. |
| `NonTransferable` (optional) | Soulbound tokens (used by `kyc_gate`). |

**Mechanisms & guards**

- **Dynamic sizing.** Mint length is not constant, so the account is created by
  hand, not `#[account(init)]`:
  `space = ExtensionType::try_calculate_account_len::<SplMint>(&MINT_EXTENSIONS) + TokenMetadata::tlv_size_of(metadata)`.
  The four fixed extensions total 284 TLV bytes → **450-byte** base; metadata is
  `92 + |name| + |symbol| + |uri|`. Both numbers are pinned by unit tests.
- **Metadata is funded up front.** The token program's variable-length TLV
  writer assumes rent is already covered, so `create_rwa_mint` funds
  `Rent::minimum_balance(mint_space)`.
- **Strict extension ordering.** Hook → metadata pointer → permanent delegate →
  transfer fee → `initialize_mint2` → metadata. Wrong order fails at the token
  program.
- **Program-controlled hook and metadata authorities (A-1).** The transfer-hook
  authority, the metadata-pointer authority and the metadata update authority
  are the per-mint PDA `[b"rwa-authority", mint]`, not the issuer. This program
  exposes no instruction that signs a metadata update, so the metadata is
  immutable; a hook change goes through the timelocked, upgrade-authority-gated
  `propose_transfer_hook` / `accept_transfer_hook` path. The mint, freeze,
  permanent-delegate and transfer-fee authorities remain the issuer-controlled
  keys passed at creation — the documented residual trust model.
- **Four distinct keys** therefore control one mint: the issuer key (mint and
  freeze), the delegate, the fee authority (fee config and withdraw withheld),
  and the rwa PDA (hook, metadata pointer, metadata update). The permanent
  delegate is the sharpest and should be a multisig/PDA in production.
- **Hook-account forwarding.** `transfer` builds a plain `transfer_checked`
  (nothing appended — Token-2022 requires an exact data length and builds the
  hook's own data itself) and forwards the mint's `extra-account-metas` PDA, the
  sender's and the recipient's `WhitelistEntry` PDAs, and the `transfer_hook`
  config in `remaining_accounts`. Both stored proofs must fold to the published
  root.
- **Transfer-fee math.** `fee = min(ceil(amount × bps / 10_000), maximum_fee)`;
  the destination nets `amount − fee`; withheld fees stay in the destination
  account until the withdraw-withheld authority sweeps them with
  `@solana/spl-token`.
- **No fee-claim instruction** exists in-program by design — sweeping is done
  with the standard token helpers.

**PDAs / accounts.** `RwaAuthority` = `[b"rwa-authority", mint]`; it holds the
hook, metadata-pointer and metadata update authorities and need not exist as an
account. `TransferHookProposal` = `[b"rwa-hook-proposal", mint]`, 81 B
(`mint · new_program · effective_slot · bump`), alive only between propose and
accept/cancel. The mint itself is a keypair account the authority signs.
`Transfers` use `InterfaceAccount<Mint>` / `InterfaceAccount<TokenAccount>` so
both SPL Token and Token-2022 are accepted.

**Verification.** `programs/rwa_mint/README.md` documents the sizing constants
(450 / 92) pinned by unit tests; end-to-end coverage; failure-mode table.

---

### 3.2 Transfer-hook whitelist — `transfer_hook`

**Purpose.** Enforce that **both** the sender and the recipient of an RWA token
are whitelisted institutions, on every transfer, with the whitelist committed as
a single 32-byte Merkle root and each institution's path carried in its own
`WhitelistEntry` PDA (the only carrier Token-2022 offers — see the known-gap note
that this closed).

**Instructions**

| Instruction | Signature | Notes |
| :--- | :--- | :--- |
| `initialize` | `()` | Creates the `Config` PDA; upgrade-authority gated. |
| `update_root` | `(new_root: [u8; 32])` | Authority only; zero root rejected. |
| `publish_root` | `(new_root: [u8; 32], paused: bool)` | Authority only; writes the root and the pause flag atomically. |
| `set_paused` | `(paused: bool)` | Authority only; halts all transfers. |
| `propose_authority` | `(new_authority: Pubkey, delay_slots: u64)` | Authority only; records the successor at `[b"pending-authority"]` with a timelock. |
| `accept_authority` | `()` | The pending successor signs, at or after `effective_slot`; applies the rotation. |
| `cancel_authority_proposal` | `()` | Authority only; clears a pending rotation before it is accepted. |
| `initialize_extra_account_meta_list` | `()` | Registers the two `WhitelistEntry` PDAs (derived from the token accounts' owners) and the `Config` PDA as extra accounts for a mint; requires the mint to point at this hook. |
| `set_whitelist_entry` | `(proof: Vec<[u8; 32]>)` | Authority only; creates or refreshes one institution's entry (`init_if_needed`). The path must fold to the live root (`ProofNotInWhitelist`), at most 20 nodes (`ProofTooLong`). |
| `set_whitelist_entries_batch` | `(entries: Vec<{ owner, proof }>)` | Authority only; registers/refreshes up to 8 entries in one call. Every path is checked against the live root before any entry is written. |
| `close_whitelist_entry` | `()` | Authority only; delists an institution and refunds the entry's rent. |
| `close_whitelist_entries_batch` | `()` | Authority only; closes up to 8 entries named in `remaining_accounts`, refunding all their rent. |
| `execute` | `(_amount)` | The SPL hook entrypoint, invoked by Token-2022. Data is the amount and nothing else. |

**Mechanisms & guards**

- **RFC-6962 domain separation.**
  `leaf = keccak256(0x00 ‖ wallet)`,
  `parent(a,b) = keccak256(0x01 ‖ min(a,b) ‖ max(a,b))`. Prefixes make leaves and
  inner nodes disjoint preimages; sorted pairs remove left/right position bits.
- **Dual verification.** `execute` folds the **source** entry's path first
  (`SourceNotWhitelisted`) and the **destination** entry's path second
  (`DestinationNotWhitelisted`). A delisted holder cannot sell out.
- **Owners come from the token accounts**, never a caller-supplied key (the
  `owner` signer is constrained), and each entry must be the one for the wallet
  it proves for (`InvalidWhitelistEntry`) — Token-2022 derives the entry address
  from `source_token.owner` / `destination_token.owner`, but `execute` is a public
  instruction too, so the binding is re-checked rather than assumed.
- **Proofs arrive as accounts, not instruction data.** Token-2022 constructs the
  hook's data itself (`[SPL_DISC][amount u64]`) and forwards no trailing bytes, so
  the mint's `ExtraAccountMetaList` resolves `[b"whitelist", mint, owner]` for both
  token accounts with `Seed::AccountData` at offset 32 (the `owner` field of the
  base token-account layout). A wallet with no entry cannot be a party to a
  transfer at all: Token-2022 has no account to resolve and the transaction fails
  before the hook runs.
- **Paused / uninitialized guards.** `WhitelistPaused` and
  `WhitelistNotInitialized` precede proof checks.
- **Correct dispatch.** The handler overrides Anchor's sighash with the
  `sha256("spl-transfer-hook-interface:execute")[..8]` tag Token-2022 actually
  sends; the old Anchor tag no longer dispatches.
- **Sizing.** An entry is 681 bytes (8 + 32 owner + 1 depth + 20 × 32 proof
  slots) — roughly 0.0048 SOL of rent, refunded on `close_whitelist_entry`. Paths
  longer than `MAX_PROOF_DEPTH` (20, ≈ a million institutions) cannot be stored,
  so deeper whitelists are sharded per jurisdiction, one registration each.
- **Rotation semantics.** A new root leaves every entry in place and revokes every
  one whose path no longer folds to it: revocation is immediate and cannot be
  forgotten, and re-granting is `update_root` followed by one
  `set_whitelist_entry` per member (or one `set_whitelist_entries_batch` for up
  to eight). Both set instructions are upserts for exactly this reason.
- **Batch guards.** A batch is all-or-nothing on the proof gate: one stale path
  rejects the instruction before any entry is written. Duplicate owners are
  refused, missing entry accounts are created and paid for by the authority, and
  the account/write set is capped at `MAX_WHITELIST_BATCH = 8`.
- **Zero-root rule.** `update_root` refuses the all-zero root because it doubles
  as "no whitelist yet"; use `set_paused` to take transfers out of service.

**PDAs / accounts**

| Account | Seeds |
| :--- | :--- |
| `Config` | `[b"config", mint]` |
| `ExtraAccountMetaList` | `[b"extra-account-metas", mint]` |
| `WhitelistEntry` | `[b"whitelist", mint, owner]` |

`Config` is 106 bytes: `authority (32) · mint (32) · merkle_root (32) · bump (1) · paused (1)`.
`WhitelistEntry` is 713 bytes: `mint (32) · owner (32) · depth (1) · proof (20 × 32)`.

**Multi-tenant by mint.** The config is keyed per mint, not per program: one hook
deployment serves many issuers, each with its own root, pause flag and authority.
`execute` can only read the config resolved from the mint being transferred, so
pausing or re-rooting one asset cannot touch another (`one_mints_pause_and_root_do_not_touch_another`
in the e2e suite pins that).

**Verification.** 21 unit tests in `cargo test -p transfer_hook` (the meta list
resolving to each side's entry PDA and the config, dual-approval,
source-only failure, destination-only failure, entry bound to the wrong wallet,
uninitialized root, paused, un-prefixed proof rejection, duplicate-node tree, tag
dispatch, zero root, pause, rotation, the write-time gate on
`set_whitelist_entry`, and the mint check), plus the LiteSVM tests in `tests/e2e/tests/transfer_hook.rs`: batch create/refresh, duplicate refusal, batch close, and the two-mint isolation case.

**Closed gap — the proofs could not reach `execute`.** Token-2022 builds the
hook's instruction data itself in
`spl_transfer_hook_interface::onchain::invoke_execute` (`[SPL_DISC][amount u64]`)
and forwards **no** trailing bytes from the transfer, so a transfer had no way to
deliver `source_proof` / `destination_proof`; appending them to the
`transfer_checked` data made Token-2022 reject the whole instruction
(`InvalidInstructionData` — it requires an exact data length), and whitelist
enforcement was unreachable. The proofs now travel as per-institution
`WhitelistEntry` PDAs resolved through the `ExtraAccountMetaList`, and both
`tests/ts/rwa-dex.ts` (approved transfer, unregistered destination, proof
rejected at write time, stale entry after a rotation) and the localnet
bootstrap's RWA self-check exercise the real path.

---

### 3.3 Soulbound KYC gate — `kyc_gate`

**Purpose.** Put the answer to "is this wallet an approved institution?" **in the
institution's own wallet**, as a non-transferable Token-2022 token a pool can
verify with accounts a swap already carries.

**Instructions**

| Instruction | Signature | Notes |
| :--- | :--- | :--- |
| `initialize_kyc_mint` | `()` | Creates config + attestation mint; upgrade-authority gated. |
| `issue_kyc` | `()` | Mints exactly 1 token; authority only; account must be empty. |
| `revoke_kyc` | `()` | Burns the attestation via the permanent delegate; holder need not sign. |
| `issue_kyc_batch` | `()` | Mints up to 20 attestations in one call; already-approved accounts skipped. |
| `revoke_kyc_batch` | `()` | Burns up to 20 attestations in one call; empty accounts skipped. |
| `verify_kyc` | `()` | Read-only, permissionless pre-trade check (trader must sign). |
| `propose_authority` | `(new_authority: Pubkey, delay_slots: u64)` | Authority only; records the successor with a timelock. |
| `accept_authority` | `()` | The pending successor signs, at or after `effective_slot`; applies the rotation. |
| `cancel_authority_proposal` | `()` | Authority only; clears a pending rotation before it is accepted. |

**Mechanisms & guards**

- **Soulbound by the token program.** The mint carries `NonTransferable`, so no
  code path can move an attestation to an unapproved wallet.
- **Revocable without cooperation.** The mint's `PermanentDelegate` is the
  `KycConfig` PDA, so `revoke_kyc` burns an attestation without the holder.
- **One token per institution.** `issue_kyc` requires an empty account
  (`AlreadyApproved`); `revoke_kyc` burns exactly one and requires one
  (`NotKycApproved`).
- **Batches preserve that invariant per item.** `issue_kyc_batch` and
  `revoke_kyc_batch` take the institutions' token accounts as
  `remaining_accounts`, apply the same per-account checks, and are
  **skip-and-report**: an account that is already in the target state is
  skipped instead of failing the whole call, so a cohort onboarding or a
  sanctions sweep can be retried. A duplicate account *within one call* is
  refused (`DuplicateInBatch`) before the first mint or burn, because that is a
  caller bug rather than a retry. The ceiling is 20 per call (compute-bound:
  one token CPI plus one event per item).
- **Mint / freeze / delegate authorities are the config PDA** — no wallet can
  mint or burn outside the instructions.
- **Account extensions required by the token program:** the mint is 206 bytes
  (`NonTransferable` + `PermanentDelegate` TLVs); accounts need `ImmutableOwner`
  + `NonTransferableAccount` (174 bytes). Older ATA programs that size only the
  base account fail with `NonTransferableNeedsImmutableOwnership`.
- **`verify_kyc` checks three fields in order:** mint (`WrongMint`), owner
  (`WrongOwner`), amount ≥ 1 (`NotKycApproved`); the trader must sign.

**PDAs / accounts**

| Account | Seeds | Notes |
| :--- | :--- | :--- |
| `KycConfig` | `[b"kyc-config"]` | `authority · kyc_mint · bump · mint_bump` (74 bytes). |
| Attestation mint | `[b"kyc-mint"]` | Token-2022 mint, 206 bytes. |

Both are singletons: one deployment, one DEX, one KYC set.

**Verification.** 6 unit tests (policy outcomes, account sizes) + 9 e2e tests in
LiteSVM against the real Token-2022 image (mint layout, account extensions,
upgrade-authority gate, binary issuance, rotation, non-transferability).

---

### 3.4 TWAP oracle & circuit breaker — `oracle`

**Purpose.** Refuse RWA trades priced off spot when spot has diverged from a
time-weighted average, and provide a latch that pauses a deviating pool in a
transaction that **succeeds**.

**Instructions**

| Instruction | Signature | Notes |
| :--- | :--- | :--- |
| `initialize` | `(max_deviation_bps: u16, owner: Pubkey)` | Pool PDA must sign; creates the per-pool state atomically with the pool. |
| `record_observation` | `(sqrt_price_x64: u128)` | Pool PDA only; appends to the ring buffer. |
| `get_twap` | `(seconds_ago: u32) -> Option<u128>` | Read-only view. |
| `check_deviation` | `(current_sqrt_price_x64: u128)` | The guard; reverts a swap, writes nothing. |
| `trip_breaker` | `(current_sqrt_price_x64: u128)` | The latch; permissionless via the pool; sets `is_paused = 1`. |
| `unpause_pool` | `()` | Owner only. |
| `set_owner` | `(new_owner: Pubkey)` | Pool PDA must sign; rotates the unpause owner. The AMMs call this from `accept_authority`, after the successor has proven it can sign. |
| `set_strict_breaker` | `(strict: bool)` | Oracle owner only; fail-closed mode for a price the breaker cannot verify (`TwapUnavailable`). |

**Mechanisms & guards**

- **100-observation ring buffer** of `(timestamp, sqrt_price_x64, cumulative)`.
- **Genesis-based accumulator.** `cumulative += last_price × Δt` (only while the
  price is known); TWAP over `[t₀, now]` = `(cum_now − cum_t₀) / (now − t₀)`, with
  linear interpolation at the boundary and extrapolation to `now`.
- **Pool-authenticated writes and checks.** Every instruction that consumes a
  caller-supplied price requires the pool PDA as a signer and matches it to
  `oracle_state.pool` (`UnauthorizedPool`). A forged price cannot pause a healthy
  pool or fake a check.
- **Created atomically with the pool** — no front-running window for a hostile
  threshold or unpause owner (`InvalidThreshold`, `InvalidOwner`).
- **Cold start is a policy choice, not a silent skip.** A genesis-only oracle
  has no comparable average. With `strict_breaker = 0` (the default) the trade
  is allowed and the bypass is emitted as a typed `BreakerBypassed` event plus
  an `ALARM:` log; with `strict_breaker = 1` the same trade is refused with
  `TwapUnavailable` and a typed `BreakerBypassRefused`. Strict mode is opt-in
  because observations are written only by successful swaps: a pool that failed
  closed from genesis could never record its first price.
- **Clipped window instead of starvation.** When the 100-slot ring cannot reach
  back the full 30-minute window, the breaker averages the covered portion and
  emits `BreakerCoveragePartial` with `coverage_seconds` / `required_seconds`.
  A covered span shorter than `MIN_BREAKER_COVERAGE_SECONDS` (60 s) still has no
  usable average and takes the cold-start path above. `get_twap` keeps the
  stricter public contract and still returns `None` for an uncovered window.
- **Revert vs. latch.** `check_deviation` reverts the guarded swap but cannot
  persist state; `trip_breaker` persists the pause in its own successful
  transaction. Only pause, never unpause.
- **Timestamps, not slots** (`Clock::unix_timestamp`); backwards time is
  rejected (`TimestampMovedBackwards`).
- **Sqrt-price semantics.** Thresholds are sqrt-price bps; a true-price
  threshold `T` should be passed as ≈ `T/2`.

**PDAs / accounts.** `OracleState` = `[b"oracle", pool]`, 4 079 bytes, one per
pool. `strict_breaker` is the last byte, so the offsets every existing client
decoder reads are unchanged; an account created before the field existed needs a
one-byte realloc in the upgrade.

**Verification.** Unit tests over the ring buffer, accumulator math, clipped
window and cold-start policy; e2e suite `tests/e2e/tests/oracle.rs` pins genesis
layout, ring wrap, TWAP values, the `Option<u128>` return, pool-signer rules,
the `check_deviation → trip_breaker → unpause_pool` lifecycle, strict-mode
arming, and a 10× price deviating on clipped history.

---

### 3.5 T+N settlement clearinghouse — `settlement`

**Purpose.** Mirror institutional T+1/T+2 clearing: swap output is escrowed and
released only after a time lock **and** an off-chain Transfer Agent's secp256k1
signature.

**Instructions**

| Instruction | Signature | Notes |
| :--- | :--- | :--- |
| `initialize` | `(pools_require_gate: bool)` | Upgrade-authority gated; fixes the initiation policy. |
| `set_hooks_authority` | `(hooks_authority: Pubkey)` | Authority only; names the PDA allowed to initiate via hooks. |
| `set_transfer_agent` | `(agent_secp256k1_pubkey: [u8; 64])` | Authority only; uncompressed key; zero key rejected. |
| `initiate_settlement` | `(trade_id, settlement_slot, amount)` | Creates the vault and moves `amount` into escrow. |
| `settle` | `(signature: [u8; 64], recovery_id: u8)` | Permissionless; no signer required. |
| `settle_batch` | `(items: Vec<{ signature, recovery_id, hook_account_count }>)` | Releases up to 8 vaults in one transaction, each with its own agent signature. Non-pending vaults are skipped; an all-skipped batch fails with `NothingToSettle`. |
| `cancel_settlement` | `()` | Config authority or initiating pool; refunds only to `refund_source`. |
| `cancel_settlement_batch` | `(trade_ids: Vec<u64>)` | Config authority only; cancels up to 8 pending trades of one mint; non-pending trades skipped. |
| `refund_expired` | `()` | Permissionless after `expiry_slot`; refunds only to `refund_source`, marks `Expired`. |
| `close_settlement` | `()` | Config authority; closes a terminal trade's empty escrow + vault, returning rent. |
| `propose_authority` | `(new_authority: Pubkey, delay_slots: u64)` | Config authority only; records the successor with a timelock. |
| `accept_authority` | `()` | The pending successor signs, at or after `effective_slot`; applies the rotation. |
| `cancel_authority_proposal` | `()` | Config authority only; clears a pending rotation before it is accepted. |
| `set_mint_agent` | `(agent_secp256k1_pubkey: [u8; 64])` | Authority only; installs/updates the `[b"agent", mint]` override. |
| `clear_mint_agent` | `()` | Authority only; closes the override, reverting the mint to the global key. |
| `set_expiry_window` | `(window_slots: u64)` | Authority only; rotates the T+N → refund deadline horizon, bounded 100 … 2 160 000 slots. |
| `set_agent_policy` | `(per_mint_required: bool)` | Authority only; when on, `settle` must be handed the mint's `[b"agent", mint]` override or it fails closed (`MintAgentRequired`). |
| `set_kyc_policy` | `(kyc_required: bool)` | Authority only; when on, `settle` / `settle_batch` require the recorded taker's live `kyc_gate` attestation (`KycRequired`). |

`initiate_settlement`, `settle`, `cancel_settlement` and `refund_expired` take the mint's **transfer-hook accounts** in `remaining_accounts`, and `settle` / `cancel_settlement` take a `token_mint` account (the vault's own mint) — see the Token-2022 note below. `settle` additionally takes the optional `[b"agent", mint]` account and the optional taker KYC attestation account (the program ID is the `None` sentinel for either).

`settle_batch` lays its `remaining_accounts` out as **six fixed accounts per
item, in the same order as `items`** — vault, escrow token account, mint, taker
token account, the optional `[b"agent", mint]` override, and the optional taker
KYC attestation (the program ID is the `None` sentinel for either) — followed by
that item's `hook_account_count` transfer-hook accounts. Unlike the cancel batch,
one release batch may mix mints and payouts; every per-vault gate still runs per
item, including the KYC check when `kyc_required` is on.

`cancel_settlement_batch` lays its `remaining_accounts` out as **three accounts
per trade id, in the same order** — vault, escrow token account, refund token
account — followed by the transfer-hook accounts shared by every transfer in the
batch (one batch is one mint, which is what makes them shareable). Every gate
of the single-item path still runs per item: the vault must be the canonical
`[b"settlement", trade_id]` PDA, the escrow must be `[b"escrow", trade_id]`
owned by the escrow authority and holding the batch's mint, and the refund must
be the vault's own recorded funder (or recorded taker on a routed trade). A
non-`Pending` vault is skipped, so a retried sweep is idempotent; a duplicate id
is refused. It is authority-only — the pool path stays one trade at a time.

**Mechanisms & guards**

- **Two independent gates inside a closed window.** Release needs
  `settlement_slot <= Clock::slot < expiry_slot` **and** a low-s signature that
  recovers to the agent key for the mint (a per-mint override when passed,
  otherwise the config's global key). Either gate alone is inert. The signature
  must also be low-s: `HighSignatureS` refuses the `(s, n − s)` twin, so each
  authorization has exactly one wire form — otherwise the same release would
  have two valid signatures and an audit log could not key on one.
- **Hard deadline, configurable but not per trade.**
  `expiry_slot = settlement_slot + config.expiry_window_slots`, which defaults
  to `EXPIRY_WINDOW_SLOTS` (216 000) and is rotatable by the config authority
  with `set_expiry_window`, bounded to 100 … 2 160 000 slots. A live vault keeps
  the deadline it was created with, so a policy change can never shorten a trade
  in flight. Past `expiry_slot` `settle` fails (`SettlementExpired`) and anyone
  may call `refund_expired`, which pays only the recorded refund destination
  (`SettlementNotExpired` before the deadline). No `Pending` escrow can be
  stranded.
- **Enforceable per-mint agents.** The `[b"agent", mint]` override is an
  optional account, so omitting it silently fell back to the global key.
  `set_agent_policy(true)` removes that fallback for the whole deployment: while
  it is on, `settle` refuses a trade whose override account is not supplied
  (`MintAgentRequired`), and a mint with no override cannot settle at all — the
  fix for "this mint is cleared by its own Transfer Agent" being a convention
  rather than a rule.
- **Release-time KYC (A-2).** `set_kyc_policy(true)` makes `settle` and
  `settle_batch` re-check the recorded taker's attestation before any tokens
  move: a Token-2022 account owned by the taker, of the canonical
  `[b"kyc-mint"]` PDA of `kyc_gate`, holding at least one token. A revoked
  attestation is burned to zero, so it fails closed (`KycRequired`). The check
  is a direct account read, not a CPI, because `verify_kyc` requires the
  institution's signature and a release is permissionless. Off by default so a
  standalone deployment without the gate still works; a production RWA desk
  should enable it.
- **Message binding.** The agent signs
  `keccak256(trade_id (8 LE) ‖ taker (32) ‖ mint (32) ‖ amount (8 LE))` — all read
  from the vault, not from instruction arguments, so a signature is valid for
  exactly one trade. `keccak256` of the raw preimage; **not** `personal_sign`.
- **Key format.** 64-byte uncompressed secp256k1 (`x ‖ y`), not compressed (33 B)
  and not an Ethereum address (20 B).
- **Measured amount.** `amount` is stated and checked against the source balance,
  then the escrow's own balance delta is recorded, so it is what actually landed
  (`InvalidSettlementAmount`, `EmptySettlement`).
- **Initiation policy (`pools_require_gate`).** When set, trades must be
  initiated either by a wired AMM pool (`UnauthorizedPool`) or by the hooks
  authority; wallet-initiated trades are refused (`GateRequired`).
- **Pinned payout / refund.** `taker_token_account` must be owned by the vault's
  recorded `taker` (`InvalidTakerTokenAccount`); `cancel_settlement` refunds only
  to the recorded `refund_source` (`InvalidRefundAccount`) — the H-1 remediation.
- **Trade ids are forever.** The vault PDA `init` makes every id single-use for
  the program's lifetime, even after settle/cancel.
- **Token-2022, checked transfers.** Every move is `transfer_checked` with the mint attached. The
  legacy `Transfer` CPI is refused by Token-2022 for any account of a mint carrying the
  transfer-hook extension (`MintRequiredForTransfer`, 0x1f), and RWA mints always carry one — which
  is why `settle` and `cancel_settlement` take a `token_mint` account (pinned to the vault's mint).
- **Transfer-hook accounts are forwarded.** Token-2022 resolves the mint's `ExtraAccountMetaList`
  against the *transfer instruction's* account list and fails with `IncorrectAccount` when one is
  missing, and it only passes on the accounts the instruction carries — so the hook program, the
  meta list, both sides' `WhitelistEntry` PDAs and the hook config are appended from the
  caller's `remaining_accounts`. Because the hook checks **both** sides and derives each entry from
  its token account's `owner`, the fixed `[b"escrow_authority"]` PDA must itself be a whitelist
  member: escrowing an RWA mint is one `transfer_hook::set_whitelist_entry` for the escrow plus an
  entry for the funder. That one escrow entry covers every trade, since every escrow token account
  is owned by the same PDA.
  This is why the escrow owner is a fixed PDA rather than the per-trade vault: an entry is only
  valid against the root it was written for, so a per-trade owner would mean a fresh entry — and a
  root rotation, which invalidates every other member's entry — before every single trade. Trade
  identity lives in the `SettlementVault`; the token account has no need to carry it.
- **Events.** `SettlementInitiated`, `TradeSettled`, `SettlementCancelled`,
  `SettlementExpired` and `SettlementClosed` carry the trade lifecycle, and the
  config changes have their own events (§5.5).

**PDAs / accounts**

| Account | Seeds | Size |
| :--- | :--- | :--- |
| `SettlementConfig` | `[b"config"]` | 148 B (`authority · transfer_agent_secp256k1 · pools_require_gate · hooks_authority · expiry_window_slots · per_mint_agents_required · kyc_required · bump`). |
| `SettlementVault` | `[b"settlement", trade_id_le]` | 170 B (`trade_id · taker · token_mint · amount · settlement_slot · expiry_slot · status · pool · refund_source · bump`). |
| `MintAgentKey` | `[b"agent", mint]` | 73 B (`transfer_agent_secp256k1 · bump`). Optional per-mint override. |

`SettlementStatus` = `Pending | Settled | Cancelled | Expired` (everything but `Pending` is terminal).

**Time-lock reference** (≈2.5 slots/s): T+100 ≈ 40 s, T+1 day ≈ 216 000 slots (the expiry window).

**Verification.** TS integration suite (`tests/ts/rwa-dex.ts`) drives the three token moves
against a hook-gated Token-2022 RWA mint: escrow creation (asserting the vault records what the
escrow received), the time lock (`SettlementPeriodNotOver`), a signature-verified release with a
real secp256k1 signature, and a compliance refund — all passing. The suite whitelists the
fixed `[b"escrow_authority"]` PDA alongside the institutions, which is what the hook requires. The seeder runs
the same three instructions plus a `set_mint_agent` → `clear_mint_agent` round trip through the web
client against a plain SPL mint. Unit tests cover the low-s predicate, the account sizes and the
expiry arithmetic.

Rust e2e coverage: `tests/e2e/tests/order_book.rs` drives the routed rail (custody sweep → pending
vault → T+N release with a real secp256k1 signature, the past-expiry refund — reached by writing
`Clock.slot`, not by executing 216 000 slots — the routed cancellation, and the close with its
residual sweep), and `tests/e2e/tests/settlement.rs` drives the standalone flow directly: initiate →
cancel → close over a real 1% Token-2022 `TransferFeeConfig` mint (the escrow's withheld fee is
harvested before the close), the same path over a legacy mint, and the per-mint Transfer Agent
override (`set_mint_agent` stores the key `settle` then verifies against; `clear_mint_agent` closes
it, returns its rent and restores the global key), the bounded `set_expiry_window` rotation (a
live vault keeps its own deadline), and `set_agent_policy` turning an omitted override from a
silent fallback into `MintAgentRequired`.

---

### 3.6 Post-swap settlement hook — `hooks`

**Purpose.** The "Uniswap v4-style hook" that captures AMM output at trade time
and pushes it into the settlement escrow instead of paying the taker directly.

**Instructions**

| Instruction | Signature | Notes |
| :--- | :--- | :--- |
| `after_swap` | `(trade_id, settlement_slots, amount)` | Derives the vault, computes the absolute slot, CPIs `settlement::initiate_settlement`. |
| `fund_hook_authority` | `(lamports: u64)` | Permissionless; tops up the PDA that pays vault rent. |

**Mechanisms & guards**

- **Derived authority, not a declared signer.** `hook_authority` is the PDA
  `[b"hook_authority"]`; its seeds are what make "the hook" non-spoofable.
- **Custody pinned by derivation.** `amm_vault` must be exactly
  `get_associated_token_address_with_program_id(hook_authority, mint, token_program)`
  (`InvalidCustodyAccount`). Ownership alone is insufficient: anyone can create a
  token account owned by a PDA without its signature.
- **Settlement vault pinned by seed** (`InvalidSettlementVault`), escrow token
  account pinned to the settlement program's `[b"escrow", trade_id_le]` PDA
  (`InvalidVaultTokenAccount`), mint agreement (`MintMismatch`).
- **Relative → absolute T+N.** The hook turns `settlement_slots` into
  `Clock::slot + N` (`SettlementSlotOverflow` on overflow).
- **Explicit, bounded amount.** `amount` must be > 0 and ≤ the custody balance
  (`InvalidAmount`), so a trade cannot sweep unrelated leftovers.
- **Stateless.** No state accounts; observability is via settlement vault PDAs.
- **No caller access control** on `after_swap` — the account set is the
  constraint.

**PDAs / accounts.** `HookAuthority` = `[b"hook_authority"]` (a system account
carrying lamports, no data layout).

**Verification.** `after_swap` forwards the caller's `remaining_accounts` into the settlement
CPI, which is how the escrow leg of a hook-gated (RWA) mint gets its hook accounts; the seeder's
CLMM rail check (`bun run bootstrap:localnet --rails oracle,settlement`) routes a real swap into
T+N escrow through it. `tests/e2e/tests/hooks.rs` drives the instruction directly against a
gated clearinghouse: the custody output moves into the program-created escrow, the vault records
the taker, mint, amount, absolute slot (`Clock::slot + settlement_slots`) and deadline (plus the
config's window) as `Pending`, and every guard is pinned by its own error code — a token account
owned by the caller instead of the hook authority's ATA (`InvalidCustodyAccount`), a vault or
escrow that is not the canonical PDA (`InvalidSettlementVault`, `InvalidVaultTokenAccount`), and
an amount of zero or above the custody balance (`InvalidAmount`). The composed path is also
covered through `order_book`'s routed fill, which releases with a real secp256k1 signature.

---

### 3.7 CLMM engine — `clmm`

**Purpose.** Uniswap-v3-style concentrated liquidity for pegged/correlated RWA
pairs (tokenized T-bills, stablecoins), with a **bitmap-verified** tick walk.

**Instructions**

| Instruction | Notes |
| :--- | :--- |
| `initialize_pool` | Price, tick spacing, fee, and the optional rails. |
| `add_liquidity` | `init_if_needed` ticks and position; rounded-up deposits. |
| `remove_liquidity` | Floors checked before any write. |
| `collect_fees` | Claim-style fee withdrawal. |
| `swap` | Walks supplied ticks; partial fills allowed. |
| `swap_exact_out` | Buys an exact output, bounded by `max_amount_in`; reverts if unfilled. |
| `set_protocol_fee` / `collect_protocol_fees` | Admin fee switch; anyone can crank the accrued cut to the recipient. |
| `transfer_position` | Moves a position to another wallet (merges at the recipient's PDA); KYC-gated pools verify the recipient. |
| `trip_breaker` | Permissionless oracle latch via the pool. |
| `set_paused` | Admin: pause swaps/deposits (withdrawals stay open). |
| `propose_authority` | `(new_authority, delay_slots)`; current authority records the successor at `[b"pending-authority", pool]`. |
| `accept_authority` | The successor signs after `effective_slot`; rotates the pool authority and CPIs `oracle::set_owner` for a wired pool. |
| `cancel_authority_proposal` | Current authority clears the pending rotation before acceptance. |

> Note: the pool has two independent halts — the admin `set_paused` (pool
> authority) and the oracle `trip_breaker` latch (unpaused by the oracle owner).
> Neither blocks withdrawals or fee collection. Authority rotation is the
> two-step `propose → accept` handshake described in §5.3.

**Mechanisms & guards**

- **Continuous Q64.64 curve.** `sqrt_price_x64`; ticks via
  `S(t) = 1.0001^(t/2)·2^64`, ticks in `[−443 636, 443 636]`.
- **Bitmap-verified walk.** Remaining tick accounts must be the *next*
  initialized ticks in the walk direction, checked against the pool's tick
  bitmap (`TicksNotInOrder`, `WrongTickAccount`, `TickNotWritable`). A caller
  cannot skip a tick to avoid a liquidity change.
- **Exact fee accounting.** Fee recomputed on the input each step actually
  consumed: `ceil(in × f / (1_000_000 − f))`; budget identity `in + fee ≤ offered`
  is asserted across fee tiers and inputs 0–5 000.
- **Partial fills, never reverts on depth** — unspent input stays in the wallet.
- **Asymmetric rounding** — deposits up, withdrawals/swap outputs down.
- **Claim-style fee growth** via global accumulators and per-tick outside
  mirrors (`tokens_owed`).
- **Tick bitmap sizing.** `BITMAP_BITS_MAX = 65 536`, floor `tick_spacing = 14`
  (`TickSpacingTooFine`), which keeps a pool inside one 10 KiB account.
- **Token-2022 aware.** `InterfaceAccount`/`Interface<TokenInterface>`
  throughout, so a pool's mints may be issued under either token program; the
  vaults are created through whichever one the pool was initialized with, and
  hook accounts arriving after the tick walk are forwarded into every transfer.
- **Exact receipts, fees grossed up.** A mint that carries a Token-2022
  `TransferFee` extension has its inbound transfers grossed up by the fee in
  force (`calculate_pre_fee_amount`), so the vault nets exactly the amount the
  curve priced and the depositor/trader pays the token's fee. The vault's balance
  delta is still measured: a shortfall refuses the transfer
  (`TransferAmountMismatch`) rather than crediting the pool with liquidity it
  never received. Payouts are debited exactly, never grossed up.
- **Rails.** KYC + oracle + settlement wired per pool (see §5.1).

**PDAs**

| Account | Seeds |
| :--- | :--- |
| `Pool` | `[b"clmm-pool", mint_a, mint_b]` |
| `Vault A/B` | `[b"clmm-vault-a"/"b", pool, mint]` |
| `TickState` | `[b"clmm-tick", pool, tick_le]` (little-endian i32) |
| `Position` | `[b"clmm-pos", pool, owner, lower_le, upper_le]` |

**Verification.** Extensive unit tests (fee formula, growth arithmetic, position
splits, tick bookkeeping, spacing floor, bitmap scans) + e2e suite
`tests/e2e/tests/clmm.rs` (bitmap set/clear, walk rejection, crossing
bookkeeping, collect/withdraw, a full deposit-and-swap round trip on a
Token-2022 pool, a 1% fee mint's deposit and swap each netting the exact priced
amount with the fee paid on top, the same holding after the issuer raises the fee
on a funded pool, and each rail against its real program).

---

### 3.8 DLMM engine — `dlmm`

**Purpose.** Discrete price bins for volatile/uncorrelated RWA pairs, with
**zero slippage inside a bin** and a utilization-scaled dynamic fee.

**Instructions**

| Instruction | Notes |
| :--- | :--- |
| `initialize_pool` | Bin step, base fee, active bin, plus rails. |
| `initialize_bin_array` | Permissionless array creation within `MAX_BIN_ARRAY_SPAN`. |
| `add_liquidity` / `remove_liquidity` | Per-bin LP shares; withdrawals keep working while paused. |
| `swap` | Walks bin arrays; rails run around the bin math. |
| `swap_exact_out` | Buys an exact output, bounded by `max_amount_in`. |
| `set_protocol_fee` / `collect_protocol_fees` | Fee switch and claim. |
| `transfer_position` | Moves a bin position to another wallet (merges at the recipient's PDA); KYC-gated pools verify the recipient. |
| `trip_breaker`, `set_paused` | Oracle latch + admin pause. |
| `propose_authority` / `accept_authority` / `cancel_authority_proposal` | Two-step authority rotation at `[b"pending-authority", pool]`; acceptance syncs the oracle owner for a wired pool. |

**Mechanisms & guards**

- **Bin price** `P_whole = 1.0001^(bin_id × bin_step)`, raw price scaled by
  `10^(decimals_a − decimals_b)` (`MAX_MINT_DECIMALS = 9`).
- **Zero slippage in a bin**; drains a bin to exactly zero (`in_needed` rounds
  up, outputs round down).
- **70 bins per `BinArray`**, Euclidean indexing so negative ids map to negative
  arrays.
- **Dynamic fee** `base_fee_bps × (1 + utilization/100)`; 50% balanced, 90%
  one-sided. Fee is taken from what actually arrived.
- **Token-2022 aware.** `transfer_and_measure` handles transfer fees in flight;
  transfer-hook accounts pass through `remaining_accounts`.
- **Constants:** `MAX_BIN_STEP = 100`, `MAX_BASE_FEE_BPS = 100`,
  `MAX_BIN_ARRAY_SPAN = 16`.
- **Rails + non-trapping pause + oracle price recomputation** (a pure function
  proven equal to what the array stores).

**PDAs**

| Account | Seeds |
| :--- | :--- |
| `Pool` | `[b"pool", mint_a, mint_b]` |
| `Vault A/B` | `[b"vault_a"/"b", pool, mint]` |
| `BinArray` | `[b"bin_array", pool, index_le]` |
| `Position` | `[b"position", pool, owner, bin_id_le]` |

**Verification.** Unit tests for quoting/rounding and the `in_needed(quote(x)) ≤ x`
property over inputs 1–5 000; e2e suite `tests/e2e/tests/dlmm.rs`.

---

### 3.9 Maverick DDAMM engine — `maverick`

**Purpose.** Bins that **move with the price**, so out-of-range LP capital is
redeployed next to the price it will trade at — without a swap and without
diluting existing LPs.

**Instructions**

| Instruction | Notes |
| :--- | :--- |
| `initialize_pool` | Bin step, base fee, active bin, plus rails. |
| `initialize_bin_array` | Permissionless; within `MAX_BIN_ARRAY_SPAN`. |
| `add_liquidity` | Sets the bin's `BinKind`; moving kinds need a static baseline. |
| `remove_liquidity` | Follows the move chain; works while paused. |
| `move_bins` | Permissionless keeper relocalization. |
| `swap` | Bin walk; runs the rails. |
| `swap_exact_out` | Buys an exact output, bounded by `max_amount_in`. |
| `set_protocol_fee` / `collect_protocol_fees` | Fee switch and claim. |
| `transfer_position` | Moves a bin position to another wallet (merges at the recipient's PDA); KYC-gated pools verify the recipient. |
| `set_paused`, `trip_breaker` | Admin pause + oracle latch. |
| `propose_authority` / `accept_authority` / `cancel_authority_proposal` | Two-step authority rotation at `[b"pending-authority", pool]`; acceptance syncs the oracle owner for a wired pool. |

**Mechanisms & guards**

- **Bin kinds:** `Static` (never moves), `Right`, `Left`, `Both`.
- **Value-neutral merge.** Destination shares minted at
  `moved_value × dest_supply / dest_value`; destination value-per-share is
  unchanged to the last unit.
- **Move guards (all on-chain):** source in range → refused
  (`BinStillInRange`); direction vs. kind (`WrongMoveDirection`,
  `StaticCannotMove`); destination between source and active bin, within
  `MAX_SHIFT_BINS = 50` (`ShiftTooFar`); destination empty or same kind
  (`BinKindMismatch`); already moved (`BinAlreadyMoved`); pool not paused.
- **Move chain.** A moved bin records `{ moved, to_bin_id, share_ratio }`;
  `remove_liquidity` walks the chain (monotonicity guarded —
  `MergeChainNotMonotonic`) so LP claims are never stranded.
- **Fixed-stride layout.** `Bin::LEN = 70` bytes always; `MoveState` is
  fixed-size, so bins are addressable by `ARRAY_BINS + index × 70`. Cross-array
  reads/writes are done in place to avoid SBF heap OOM.
- **50 bins per array** (vs. DLMM's 70) because a bin carries kind + move state.
- **Rails; static baseline required before directional LPing** (`NoStaticBaseline`).

**PDAs**

| Account | Seeds |
| :--- | :--- |
| `Pool` | `[b"pool", mint_a, mint_b]` |
| `Vault A/B` | `[b"vault_a"/"b", pool, mint]` |
| `BinArray` | `[b"bin_array", pool, index_le]` |
| `Position` | `[b"position", pool, owner, bin_id_le]` (the bin deposited into) |

**Verification.** 41 unit tests (pricing, quoting, share math, dynamic fee, every
`move_bins` guard, merge value invariant, chain monotonicity, withdrawal
slicing) + e2e suite `tests/e2e/tests/maverick.rs`.

---

### 3.10 TWAMM engine — `twamm`

**Purpose.** Execute institutional block orders as a time-sliced stream of
virtual sub-orders, netting opposing flow before the embedded AMM is touched.

**Instructions**

| Instruction | Signature / notes |
| :--- | :--- |
| `initialize_pool` | Reserves + rails; no public `swap`. |
| `add_liquidity` / `remove_liquidity` | LP shares valued in token A at marginal price. |
| `create_long_term_order` | Escrows input; `sell_rate = escrow / duration`; KYC-gated. |
| `execute_virtual_orders` | Permissionless crank; nets, then trades the residual. |
| `execute_virtual_orders_batch` | `(order_counts: Vec<u16>)`; permissionless crank over up to 8 pools in one transaction. |
| `withdraw_proceeds` | `(order_id)`; settlement-routed proceeds. |
| `cancel_order` | `(order_id)`; settles time-to-date then refunds the rest. |
| `set_protocol_fee` / `collect_protocol_fees` | Fee switch on the embedded AMM's cut; claim to the recipient. |
| `transfer_position` | Moves LP shares to another wallet (merges at the recipient's PDA); KYC-gated pools verify the recipient. |
| `set_paused`, `trip_breaker` | Admin pause + oracle latch. |
| `propose_authority` / `accept_authority` / `cancel_authority_proposal` | Two-step authority rotation at `[b"pending-authority", pool]`; acceptance syncs the oracle owner for a wired pool. |

**Mechanisms & guards**

- **Timestamps, not slots** — rates are raw tokens/second.
- **Escrowed, self-contained orders** — an order can never sell more than it
  escrowed.
- **Opposing flow is free.** Crossed volume trades at the marginal price with no
  AMM fee and no slippage; reserves do not move.
- **Residual to the embedded AMM** with a constant-product, 0.30%
  fee-on-input formula (`FEE_BPS = 30`).
- **Per-unit Q64.64 accumulators** (`acc_b_per_a`, `acc_a_per_b`) give O(1)
  settling per order; an order claims `sold × (acc_now − snapshot)`.
- **Expiry-sorted linked list**, verified on every walk; an expired head must be
  supplied (`MissingExpiredOrder`). Equal expiries insert after.
- **Early cancel** settles time-to-date and refunds the remainder; an expired
  order cannot be cancelled (`OrderExpired`).
- **Partial-rate refunds** for integer-division remainders.
- **`MAX_DURATION_SECONDS = 31 536 000`** (365 days).
- **Rails attach to different instructions:** KYC gates only order **creation**;
  oracle runs on `create_long_term_order`, `execute_virtual_orders` and
  `cancel_order`; settlement routes **proceeds** on `withdraw_proceeds` /
  `cancel_order` (the untraded refund is exempt).
- **Non-trapping pause** — executions and withdrawals stay open.

**PDAs**

| Account | Seeds |
| :--- | :--- |
| `Pool` | `[b"twamm-pool"]` |
| `Vault A/B` | `[b"twamm-vault-a"/"b"]` |
| `LongTermOrder` | `[b"twamm-order"]` |
| `LpPosition` | `[b"twamm-lp"]` |

**Verification.** Unit tests including the netting worked example (36 000 A vs.
72 000 B net at exactly 2.0 with reserves untouched); e2e coverage via the
CLMM/oracle harness where shared.

---

### 3.11 Protocol fees and transferable positions (all AMMs)

**Protocol fee switch.** Every AMM carries `protocol_fee_pips` (CLMM,
 millionths) or `protocol_fee_bps` (DLMM/Maverick/TWAMM, basis points), a
recipient, and per-token accrued amounts. The switch is **off at pool
initialization** (0), so deployed behaviour is unchanged until the pool
authority calls `set_protocol_fee`. On each trade the protocol's share is
computed from the LP fee **before** it reaches the LPs, accrued in the pool's
own accumulator, and never enters `fee_growth_global_*` (CLMM) or the bin
reserve (bin engines, TWAMM). `collect_protocol_fees` pays the accrual from the
vaults to the recipient's token accounts; it is permissionless because the
destination is fixed by pool state, and it requires no signature from the
recipient. The cut rounds down, so a vault can never be short.

**Exact-output swaps.** `swap_exact_out` is the mirror of `swap` on CLMM, DLMM
and Maverick: the caller names `amount_out` and a `max_amount_in`, the walk stops
when the output is filled, and the transaction reverts if the required input
exceeds the cap (`MaxAmountInExceeded`) or the walk runs out
(`ExactOutIncomplete`). Fees are grossed up on the net input the walk requires,
so the pool keeps the same LP fee as an exact-input trade of the same size.
CLMM uses `compute_swap_step(..., exact_in = false)`; the bin engines use
`fill_bins_exact_out`, which spends `required_in_for_out` per bin.

**Transferable positions.** `transfer_position` closes the sender's position
PDA and moves its liquidity/shares to the recipient's PDA at the same range or
bin, creating it on first transfer or merging into an existing one. The sender
and recipient both sign, and a KYC-gated pool CPIs `verify_kyc` for the
recipient first, so ownership cannot move to an unverified wallet. Withdrawals
and fee collection then use the recipient's ordinary position instructions —
no parallel redemption path exists. This is an **owner transfer, not a
Token-2022 position token**; tokenized LP receipts remain an open proposal.

---

### 3.12 Limit order book — `order_book`

**Purpose.** A resting maker order that any counterparty can fill, fully or in
pieces, at a price the maker chose. The four AMMs can only trade against a pool;
the book adds the desk primitive the roadmap called out, while reusing the same
KYC and settlement rails.

**Instructions**

| Instruction | Signature | Notes |
| :--- | :--- | :--- |
| `initialize_book` | `(kyc_config, hooks_authority, settlement_slots)` | Upgrade-authority only; creates the book PDA and fixes both rails. |
| `create_order` | `(order_id, side, price, amount, expiry_timestamp)` | Escrows the maker's side into the order PDA's ATA. |
| `fill_order` | `(amount, max_counter_amount, trade_id)` | Partial or full fill; `amount` is in the escrow token. |
| `cancel_order` | `()` | Sweeps the escrow balance back to the maker and closes both accounts. |
| `set_paused` | `(paused: bool)` | Book authority only; exits stay open. |
| `propose_authority` | `(new_authority, delay_slots)` | Book authority only; records the successor at `[b"pending-authority", book]`. |
| `accept_authority` | `()` | The pending successor signs after `effective_slot`; applies the rotation. |
| `cancel_authority_proposal` | `()` | Book authority only; clears a pending rotation before acceptance. |
| `close_expired_order` | `()` | Permissionless once the order's `expiry_timestamp` has passed; sweeps the whole escrow and both rents to the recorded maker. |

**Mechanisms & guards**

- **Per-order escrow, no shared vault.** Each order's funds sit in the order
  PDA's ATA for the side's mint, so one maker's order can never reach another's
  balance. `remaining_amount` is the order's claim on that escrow.
- **Fill denominated in the escrow token.** `amount` always means the escrow
  token (base for an ask, quote for a bid), so partial fills need no other-leg
  guess. The counter-leg is derived and rounded **in the maker's favour**: quote
  rounds up for an ask, base rounds down for a bid; a leg that rounds to zero is
  rejected (`ZeroFillLeg`).
- **Side-bound escrow mint.** The escrow mint must be the one the side escrows
  (`WrongEscrowMint`), and the escrow account must be exactly the order PDA's
  ATA for that mint and token program (`InvalidEscrowAccount`).
- **Measured deposits.** `create_order` credits the post-transfer escrow
  balance, so a Token-2022 transfer fee cannot leave the order promising more
  than it holds. A pre-funded escrow is not credited to the new order.
- **Payment before delivery.** The taker's counter-leg is transferred before the
  escrow is released, so a fill is atomic in value even across two token
  programs (RWA Token-2022 base + legacy quote).
- **State before external calls.** The order's `remaining_amount` and cumulative
  `filled_base`/`filled_quote` are written and `exit`ed before any CPI or token
  transfer, so a transfer hook re-entering the program cannot read a stale
  balance and over-fill.
- **Sweep-on-cancel.** `cancel_order` refunds the escrow's whole balance, not
  just `remaining_amount`: the escrow address is publicly derivable, anyone can
  send tokens to it, and the token program refuses to close a non-empty account.
  A one-unit donation therefore cannot brick the exit or trap the maker's funds.
- **Non-trapping exits.** Pausing refuses `create_order`/`fill_order` only, and
  expiry stops fills only; cancellation ignores pause, KYC and expiry.
- **Opt-in rails with sentinels.** KYC and settlement routing are fixed at
  `initialize_book`. A disabled rail's accounts must be the program-ID sentinel
  (`RailAccountUnexpected`); an enabled rail's accounts are address-pinned
  (canonical KYC config, hooks `[b"hook_authority"]` PDA, settlement
  config/vault/escrow PDAs, the settlement program).
- **Caller-named settlement ids.** A routed fill passes a non-zero `trade_id`
  that keys its settlement vault, exactly as the AMM swaps do; there is no
  book-wide counter, so one taker's fill cannot invalidate another's. A repeated
  id fails closed in the settlement vault's `init`.
- **Maker-bound proceeds.** The routed fill records the **maker** as the
  settlement vault's `taker`, so the Transfer Agent's secp256k1 release signature
  binds to the party that placed the order, not to whoever happened to fill it.
- **Upgrade-authority-gated markets.** The book PDA is deterministic, so only
  the program's upgrade authority can create one; a market cannot be squatted
  with a venue-uncontrolled pause key.

**PDAs / accounts.** `Book` = `[b"book", base_mint, quote_mint]` (178 bytes);
`Order` = `[b"order", book, owner, order_id_le]` (138 bytes); escrow = the order
PDA's ATA for base (ask) or quote (bid). `Book` records the pair, pause key, KYC
config, hooks authority, settlement slots and `paused`; `Order` records the side,
price, original/remaining amount, cumulative legs and expiry.

**Limits.** No matching engine, price-time queue, order crossing or routing — a
fill takes one order. No maker fee or minimum fill. No oracle/circuit breaker:
protection is the maker's price and the taker's `max_counter_amount`.
`BookInitialized`, `OrderCreated`, `OrderFilled` (both legs, remaining amount and
`trade_id`), `OrderCancelled` and `OrderExpiredClosed` are the trade tape (§5.5).
The book cannot be closed or migrated, and
cancellation is maker-only while an order is live (after expiry anyone may call
`close_expired_order`, which pays the maker).

**Verification.** 5 unit tests pin the pricing legs and rounding; 14 LiteSVM
e2e cases cover partial fills, both sides, refunds, dust-proof cancellation, the
side guard, an arbitrary settlement id, the routed escrow → secp256k1 release
path, expiry, slippage, pause, the permissionless close of an expired order,
and the routed refund/cancel/close settlement pair. See
[`programs/order_book/README.md`](../programs/order_book/README.md).

---

## 4. Shared library features

### 4.1 `math_core`

Zero-dependency, `#![no_std]`; the numerical foundation for all four engines.

| Feature | Functions / constants |
| :--- | :--- |
| Q64.64 scaling | `from_u64`, `to_u64`; `Q64 = 2^64` |
| Fixed-point arithmetic | `mul_shr`, `mul_ceil`, `div_shr`, `div_ceil` |
| Square roots | `sqrt`, `isqrt_wide`, `sqrt_price`, `price_from_sqrt_price` |
| Tick math (O(1), bit-decomposed, 19 precomputed ratios) | `sqrt_price_at_tick`, `tick_at_sqrt_price`, `MIN_TICK`/`MAX_TICK`, `MIN_SQRT_PRICE`/`MAX_SQRT_PRICE` |
| Liquidity deltas | `get_amount_0_delta`, `get_amount_1_delta`, `get_next_sqrt_price_from_amount_0/1`, `get_amount_0/1_for_amount_1/0` |
| Swap step | `compute_swap_step` → `SwapStepResult { sqrt_price_next, amount_in, amount_out, fee_amount }`; `FEE_DENOMINATOR = 1_000_000` |
| 256-bit engine (Knuth Algorithm D) | `mul_u128`, `mul_div_floor`, `mul_div_ceil`, `div_shifted` |
| Error model | `MathError { Overflow, DivByZero, TickOutOfBounds, SqrtPriceOutOfBounds, InvalidFee }` |

**Rounding policy (security-relevant):** tokens **into** the pool round **up**,
tokens **out** round **down**, fees round **up** — every operation favours the
pool.

### 4.2 `program_governance`

- **`require_upgrade_authority(program_data, expected_authority)`** parses the
  `UpgradeableLoaderState` header from the BPF loader's `ProgramData` account.
- Used by one-time initializers so the first caller cannot claim a singleton:
  `transfer_hook::initialize`, `kyc_gate::initialize_kyc_mint`,
  `settlement::initialize`. Failing signers get `UnauthorizedInitializer`.
- **`ensure_pda_account(...)`** creates a dynamically sized program-owned PDA,
  or adopts an address somebody pre-funded by topping it up to rent exemption
  and then allocating and assigning it. A donated lamport therefore cannot
  permanently block the KYC mint, a whitelist entry or a settlement escrow; an
  address that already carries data or belongs to another program is refused.

---

## 5. Cross-cutting protocol features

These features span multiple programs and are the core of the protocol's
institutional posture.

### 5.1 Pool wiring rails (KYC · Oracle · Settlement)

Every AMM pool (`clmm`, `dlmm`, `maverick`, `twamm`) fixes an immutable **wiring
policy** at `initialize_pool`. A field left as `Pubkey::default()` disables its
rail.

| Rail | Pool field | Enabled behaviour |
| :--- | :--- | :--- |
| **KYC** | `kyc_config` | CPIs `kyc_gate::verify_kyc` for the trader before any math runs. |
| **Oracle** | `oracle_state` (or `max_deviation_bps`) | `check_deviation` pre-trade, `record_observation` post-trade, both signed by the pool PDA; `trip_breaker` available. |
| **Settlement** | `hooks_authority` + `settlement_slots` | Output is routed to the hook authority's custody ATA and escrowed (`hooks::after_swap` → `settlement::initiate_settlement`). |

**Sentinel convention.** Solana has no null account, so **a disabled rail's
accounts must be passed as the program's own ID**; anything else reverts with
`RailAccountUnexpected`. `order_book` follows the same convention per book:
KYC and settlement routing are fixed at `initialize_book`, with the canonical
PDAs and the same sentinel rule, and there is no oracle rail. The rail *program* (`kyc_program`, `oracle_program`,
`hooks_program`) must be present whenever the rail is on, or the CPI fails.

**Invariants enforced across engines:**

- The custody account is **pinned by ATA derivation** (`InvalidCustodyAccount`).
- `trade_id` is non-zero iff settlement routing is on (`InvalidTradeId`).
- `max_deviation_bps` is non-zero iff the oracle state is present
  (`InvalidOracleThreshold`).
- `settlement_slots` is non-zero iff `hooks_authority` is set
  (`InvalidSettlementSlots`).
- The oracle state is created **atomically with the pool**, signed by the pool
  PDA, so thresholds/owners cannot be front-run.
- The hook authority is passed **writable** (the settlement program charges rent
  and the escrow to it, and a CPI can only pass on privileges already held).

### 5.2 Non-trapping pause invariant

Emergency pauses halt **new exposure only**. The following exits remain
permanently callable while paused:

- `clmm::remove_liquidity`, `clmm::collect_fees`
- `dlmm::remove_liquidity`
- `maverick::remove_liquidity`
- `twamm::withdraw_proceeds`, `twamm::cancel_order`
- `order_book::cancel_order`
- `settlement::cancel_settlement`

Under no circumstance can governance trap LP or user capital.

### 5.3 Authority model & rotation safety

| Role | Program(s) | Powers | Rotation |
| :--- | :--- | :--- | :--- |
| Upgrade authority | all eleven | Code upgrades; one-time initializers (`require_upgrade_authority`), including `order_book::initialize_book`. | Loader upgrade, not an instruction. |
| Transfer Agent | `settlement` | Signs releases (secp256k1, HSM/KMS). | `set_transfer_agent` (authority-gated, single step). |
| KYC authority | `kyc_gate` | Issue / revoke attestations. | `propose → accept` at `[b"pending-authority"]`. |
| Whitelist authority | `transfer_hook` | Publish Merkle roots; pause transfers. | `propose → accept` at `[b"pending-authority", mint]`. |
| Oracle owner | `oracle` | Unpause a tripped pool. | `set_owner`, called by the pool's `accept_authority`. |
| Pool authority | AMMs | Pause swaps/deposits; rotate. | `propose → accept` at `[b"pending-authority", pool]`; acceptance CPIs `oracle::set_owner` for a wired pool. |
| Settlement authority | `settlement` | Cancel, close, rotate the Transfer Agent keys, rotate itself. | `propose → accept` at `[b"pending-authority"]`. |
| Book authority | `order_book` | Pause the book (never cancellation); rotate itself. | `propose → accept` at `[b"pending-authority", book]`. |

**Every mutable admin role is two-step.** `set_authority` no longer exists in any
program. A rotation is `propose_authority(new_authority, delay_slots)` by the
current authority, then `accept_authority` by the successor at or after the
proposal's `effective_slot`; `cancel_authority_proposal` lets the current
authority clear a mistyped successor before it accepts. The successor is passed
as a plain key rather than a signer, so a multisig vault PDA can be named and
only has to sign the acceptance through its own governance flow.

| Property | Behaviour |
| :--- | :--- |
| Pending account | `PendingAuthority { new_authority, effective_slot, bump }`, 49 bytes including the discriminator. `init` makes it single-use: a second proposal fails until the first is accepted or cancelled, so a proposal cannot silently reset someone else's agreed delay. |
| Scope | `transfer_hook` keys by mint and the AMMs/`order_book` key by pool/book, so independent pools rotate independently. `kyc_gate` and `settlement` have one program-wide config and use the unkeyed seed. |
| Timelock | `effective_slot = Clock::slot + delay_slots`, checked. `delay_slots` is bounded by `program_governance::MAX_DELAY_SLOTS` (2 160 000 slots, ≈10 days at 2.5 slots/s); zero is a handshake without a delay. |
| Authority checks | Only the current authority proposes or cancels; only the recorded successor accepts after the timelock. Every path rejects `Pubkey::default()` (`InvalidAuthority`), which would otherwise brick administration. |
| Rent | The proposer pays for the pending PDA; the successor receives its rent on acceptance, the current authority on cancellation. |
| Oracle sync | On acceptance a wired AMM pool must pass `[oracle_state, ORACLE_PROGRAM_ID]` as remaining accounts. The program checks both keys, then CPIs `oracle::set_owner(new_authority)` while the pool PDA signs. A missing or wrong pair fails the whole transaction (`WrongOracleState`), so an accepted rotation cannot leave the old key as the oracle's unpause owner. |
| Events | `AuthorityProposed` (with `effective_slot`), `AuthorityUpdated` (`previous → current`) and `AuthorityProposalCancelled`; the pool/book-scoped programs include that key in the payload. The oracle's own owner change is `OracleOwnerUpdated`. |

### 5.4 Safety invariants (from `security-review.md`)

| Invariant | Where enforced |
| :--- | :--- |
| Two-step authority rotation with a bounded timelock; default key rejected | all mutable admin roles (`program_governance`) |
| Pinned custody & vault accounts | `hooks`, all AMMs, `settlement` |
| Signer-bound token accounts (`token::authority`, `token::mint`) | all AMMs |
| Constrained refund destination (`refund_source`) | `settlement` (H-1 fix) |
| Per-order escrow isolation; no shared vault | `order_book` |
| Payment before delivery + state written before external calls | `order_book` |
| Sweep-on-cancel (a donation cannot brick the exit) | `order_book` |
| Sorted-pair / domain-separated Merkle proofs | `transfer_hook` |
| Checked arithmetic, `overflow-checks = true` in the release profile | `Cargo.toml` + all programs |
| Fixed-stride bin layout (SBF heap safety) | `maverick` (M-9 / L-8 fixes) |
| Upgrade-authority gating | `transfer_hook`, `kyc_gate`, `settlement` |

### 5.5 Typed events

Every program defines Anchor `#[event]` structs and emits them from the
instruction that causes the state change. `emit!` writes
`[8-byte discriminator][Borsh payload]` through the `sol_log_data` syscall, which
the runtime records as a `Program data: <base64>` log line. The discriminator is
the first 8 bytes of `sha256("event:<EventName>")` — the Anchor convention — so
a consumer can identify an event from the log line alone (these docs and the
per-program READMEs record the field order).

Properties that make them safe to add to a deployed protocol:

- **No account, no instruction, no layout change.** Events carry no accounts and
  are not invokable, so no client, PDA derivation or stored account changes.
- **No CPI.** `emit!` is a log syscall (~100 CU), not a self-CPI, so an event
  cannot fail, change account permissions or add a transaction account.
- **Events and `msg!` coexist.** The `msg!` lines remain the human-readable log;
  events are the machine-readable projection of the same transition.
- **IDL-visible.** The `idl-build` feature includes every event in
  `target/idl/<program>.json` under `events`, so a generated client can decode
  them without hand-written coders.
- **Decoded in the SDK.** `decodeEvents(logs)` turns a transaction's log lines
  into typed records (`decodeSettlementInitiated`, `decodeOrderFilled`,
  `decodeSwapExecuted(log, venue)`, …). The discriminator is derived from the
  event **name only**, so it is not namespaced per program: `SwapExecuted` is
  shared by `clmm`, `dlmm` and `maverick` with three different payloads, and the
  decoder takes the venue explicitly.

**Catalog.** One row per program; every event is emitted at most once per
instruction, after the state transition it describes.

| Program | Events | Emitted from |
| :--- | :--- | :--- |
| `rwa_mint` | `MintCreated`, `TokensMinted`, `TokensTransferred`, `TransferFeeUpdated`, `TransferHookProposed`, `TransferHookUpdated`, `TransferHookProposalCancelled` | `create_rwa_mint`, `mint_to`, `mint_to_batch`, `transfer`, `update_transfer_fee`, `propose_transfer_hook`, `accept_transfer_hook`, `cancel_transfer_hook` |
| `transfer_hook` | `WhitelistInitialized`, `RootUpdated`, `RootPublished`, `PausedSet`, `AuthorityProposed`, `AuthorityProposalCancelled`, `AuthorityUpdated`, `ExtraAccountMetaListInitialized`, `WhitelistEntrySet`, `WhitelistEntryClosed`, `TransferApproved` | the matching instruction; `TransferApproved` fires on **every** whitelisted transfer |
| `kyc_gate` | `KycGateInitialized`, `KycIssued`, `KycRevoked`, `AuthorityProposed`, `AuthorityProposalCancelled`, `AuthorityUpdated` | `initialize_kyc_mint`, `issue_kyc`, `revoke_kyc`, `issue_kyc_batch`, `revoke_kyc_batch`, `propose_authority`, `accept_authority`, `cancel_authority_proposal` |
| `oracle` | `OracleInitialized`, `ObservationRecorded`, `BreakerTripped`, `PoolUnpaused`, `OracleOwnerUpdated`, `BreakerModeSet`, `BreakerBypassed`, `BreakerBypassRefused`, `BreakerCoveragePartial` | `initialize`, `record_observation`, `trip_breaker`, `unpause_pool`, `set_owner`, `set_strict_breaker`, `check_deviation` (fallback paths only) |
| `settlement` | `ConfigInitialized`, `HooksAuthorityUpdated`, `TransferAgentUpdated`, `ExpiryWindowUpdated`, `AgentPolicyUpdated`, `KycPolicyUpdated`, `AuthorityProposed`, `AuthorityProposalCancelled`, `AuthorityUpdated`, `SettlementInitiated`, `TradeSettled`, `SettlementCancelled`, `SettlementExpired`, `SettlementClosed`, `MintAgentSet`, `MintAgentCleared` | the matching instruction |
| `hooks` | `SwapRouted`, `HookAuthorityFunded` | `after_swap`, `fund_hook_authority` |
| `clmm` | `PoolInitialized`, `LiquidityAdded`, `LiquidityRemoved`, `FeesCollected`, `SwapExecuted`, `ProtocolFeeUpdated`, `ProtocolFeesCollected`, `PositionTransferred`, `PausedSet`, `AuthorityProposed`, `AuthorityProposalCancelled`, `AuthorityUpdated` | the matching instruction |
| `dlmm` | `PoolInitialized`, `BinArrayInitialized`, `LiquidityAdded`, `LiquidityRemoved`, `SwapExecuted`, `ProtocolFeeUpdated`, `ProtocolFeesCollected`, `PositionTransferred`, `PausedSet`, `AuthorityProposed`, `AuthorityProposalCancelled`, `AuthorityUpdated` | the matching instruction |
| `maverick` | `PoolInitialized`, `BinArrayInitialized`, `LiquidityAdded`, `LiquidityRemoved`, `BinMoved`, `SwapExecuted`, `ProtocolFeeUpdated`, `ProtocolFeesCollected`, `PositionTransferred`, `PausedSet`, `AuthorityProposed`, `AuthorityProposalCancelled`, `AuthorityUpdated` | the matching instruction |
| `twamm` | `PoolInitialized`, `LiquidityAdded`, `LiquidityRemoved`, `OrderCreated`, `VirtualOrdersExecuted`, `ProceedsWithdrawn`, `OrderCancelled`, `ProtocolFeeUpdated`, `ProtocolFeesCollected`, `PositionTransferred`, `PausedSet`, `AuthorityProposed`, `AuthorityProposalCancelled`, `AuthorityUpdated` | the matching instruction |
| `order_book` | `BookInitialized`, `OrderCreated`, `OrderFilled`, `OrderCancelled`, `OrderExpiredClosed`, `PausedSet`, `AuthorityProposed`, `AuthorityProposalCancelled`, `AuthorityUpdated` | the matching instruction; `OrderFilled` carries base/quote legs, the remaining amount, and the settlement `trade_id` |

**What the payloads carry.** Identifiers (`pool`, `book`, `order`, `position`,
`token_mint`), the parties (`owner` / `taker` / `user` / `maker` /
`institution`), amounts as they actually moved (post-transfer-fee), and the
prices/state the transition left behind (`sqrt_price_x64_after`, `tick_after`,
`price_after_x64`, `active_bin_id_after`, `remaining_amount`). Admin events carry
`previous` **and** `current` so a rotation chain is reconstructable without
reading pre-rotation state.

**Authority-rotation payloads.** The AMM and `order_book` events carry the pool
or book as their first field, so one log stream can be filtered per asset; the
`transfer_hook` (per-mint), `kyc_gate` (singleton) and `settlement` (singleton)
events carry only the rotation itself. Fields are in declaration order (Borsh).

| Event | Payload | Emitted by |
| :--- | :--- | :--- |
| `AuthorityProposed` | `current`, `pending`, `effective_slot`; AMMs/`order_book` prepend `pool` / `book` | every `propose_authority` |
| `AuthorityProposalCancelled` | `pending`; AMMs/`order_book` prepend `pool` / `book` | every `cancel_authority_proposal` |
| `AuthorityUpdated` | `previous`, `current`; AMMs/`order_book` prepend `pool` / `book` | every `accept_authority` |
| `OracleOwnerUpdated` | `pool`, `previous`, `current` | `oracle::set_owner`, CPId by a wired pool's `accept_authority` |

**Breaker payloads.** The oracle's fallback paths are typed so a keeper can
alarm without scraping `ALARM:` logs.

| Event | Payload | Meaning |
| :--- | :--- | :--- |
| `OracleInitialized` | `pool`, `owner`, `max_deviation_bps`, `timestamp` | Genesis observation written; no known price yet. |
| `ObservationRecorded` | `pool`, `sqrt_price_x64`, `timestamp`, `index`, `count` | One ring-buffer write; `index` is the newest slot. |
| `BreakerTripped` | `pool`, `deviation_bps`, `max_deviation_bps`, `sqrt_price_x64` | The latch was written; the pool is paused. |
| `BreakerBypassed` | `pool`, `observation_count`, `strict` | Trade allowed because no usable TWAP existed (`strict` is false on this path). |
| `BreakerBypassRefused` | `pool`, `observation_count` | Strict mode refused the trade (`TwapUnavailable`). |
| `BreakerCoveragePartial` | `pool`, `coverage_seconds`, `required_seconds` | The check ran on a clipped window. |
| `BreakerModeSet` | `pool`, `strict`, `owner` | The fail-closed switch changed. |
| `PoolUnpaused` | `pool`, `owner` | The owner cleared the latch. |

**Decoding example (TypeScript).** `decodeEvents` turns `Program data:` log
lines into `{ name, data }` records; the fields are read from `data` in the same
order as the table above. This consumer handles the four breaker events and
leaves the rest of the log stream alone:

```ts
import { Reader, decodeEvents, type EventLog } from '@rwa-dex/sdk'

type BreakerEvent =
  | { event: 'BreakerBypassed'; pool: string; observations: number; strict: boolean }
  | { event: 'BreakerBypassRefused'; pool: string; observations: number }
  | { event: 'BreakerCoveragePartial'; pool: string; coverageSeconds: number; requiredSeconds: number }
  | { event: 'BreakerModeSet'; pool: string; strict: boolean; owner: string }

function decodeBreaker(event: EventLog): BreakerEvent | null {
  const r = new Reader(event.data, 0)

  switch (event.name) {
    case 'BreakerBypassed':
      return {
        event: event.name,
        pool: r.pubkey().toBase58(),
        observations: r.u8(),
        strict: r.bool(),
      }
    case 'BreakerBypassRefused':
      return {
        event: event.name,
        pool: r.pubkey().toBase58(),
        observations: r.u8(),
      }
    case 'BreakerCoveragePartial':
      return {
        event: event.name,
        pool: r.pubkey().toBase58(),
        coverageSeconds: Number(r.i64()),
        requiredSeconds: r.u32(),
      }
    case 'BreakerModeSet':
      return {
        event: event.name,
        pool: r.pubkey().toBase58(),
        strict: r.bool(),
        owner: r.pubkey().toBase58(),
      }
    default:
      return null // not a breaker event; the caller decides what to do with it
  }
}

const tx = await connection.getTransaction(signature, {
  maxSupportedTransactionVersion: 0,
  commitment: 'confirmed',
})

for (const event of await decodeEvents(tx?.meta?.logMessages ?? [])) {
  const breaker = decodeBreaker(event)
  if (breaker) console.log(breaker)
}
```

A clipped-window check therefore prints, for example:

```json
{ "event": "BreakerCoveragePartial", "pool": "…", "coverageSeconds": 300, "requiredSeconds": 1800 }
```

`decodeEvents` identifies an event by its 8-byte discriminator, which is derived
from the event name only. The breaker names are unique to `oracle`, so no
program id is needed here; an event shared by several programs (such as
`SwapExecuted`) needs the emitting program to choose the right layout.

**Joining a trade across programs.** `trade_id` is the join key:

1. an AMM or the order book emits `SwapExecuted` / `OrderFilled` with the id it
   was given;
2. `hooks` emits `SwapRouted` when the output is swept into custody;
3. `settlement` emits `SettlementInitiated` with `trade_id`, the amount the
   escrow actually received, and the unlock/expiry slots;
4. the terminal `TradeSettled`, `SettlementCancelled` or `SettlementExpired`
   closes it, and `SettlementClosed` says the rent was reclaimed.

That sequence is what the [indexer spec](../services/indexer/README.md) now
subscribes to instead of diffing account state.

**What events do not replace.** A consumer that needs the *current* value of a
field (a pool's liquidity, an order's remaining amount) still reads the account:
an event is a transition record, not a snapshot, and an event that a pruned RPC
node dropped cannot be recovered from chain state.

---

## 6. Web console features

`app/web` is a Vite + React + TypeScript institutional console run with **Bun**.
It encodes Anchor instructions directly (**no generated IDL client**).

**Architecture features**

- `app/web/sdk/src/core/borsh.ts` — minimal Borsh writer + Anchor discriminators
  (`sha256("global:<name>")`, cached).
- **Derived inputs** — the console reads linked on-chain state instead of asking
  the operator to type it: `app/web/sdk/src/core/walks.ts` derives the TWAMM
  insertion/crank/cancel walks from the expiry-linked order list and the Maverick
  withdrawal hop arrays from the bin move chain, and `app/web/sdk/src/core/merkle.ts` derives
  the RWA transfer's dual Merkle proofs from the imported whitelist and checks
  them against the published transfer-hook root.
- `app/web/sdk/src/core/pdas.ts` — every PDA derivation mirrored exactly from on-chain seeds.
- `app/web/sdk/src/core/instructions-*.ts` — one builder per program
  (`clmm`, `dlmm`, `maverick`, `twamm`, `rails`); account order matches each
  `#[derive(Accounts)]`; disabled rails use the program-ID sentinel.
- `app/web/sdk/src/core/decoders.ts` — field-exact decoders for pool / position / oracle /
  settlement vault and config / per-mint agent key / bin-array / token accounts,
  plus the Token-2022 TLV scans for the transfer-fee entry and hook program.
  `app/web/tests/decoders.test.ts` pins the TLV scans against fixed layouts.
- `app/web/sdk/src/core/events.ts` — the read side of §5.5: `decodeEvents(logs)`
  attributes `Program data:` lines by discriminator and returns typed records
  (`decodeSettlementInitiated`, `decodeOrderFilled`, `decodeSwapExecuted(log,
  venue)`, …), so the console can render fills and settlement transitions from
  a transaction's logs without diffing accounts.
- `app/web/sdk/src/core/connection.ts` — cluster endpoints, injected-wallet plumbing, error
  formatting, `tokenProgramForMint` (legacy SPL vs Token-2022),
  `transferFeeForMint`, and `hookAccountsForTransfers`, which resolves a mint's
  `ExtraAccountMetaList` into the hook accounts a transfer must carry. The four
  AMM pages and the settlement form resolve the token program (and, for a hook
  mint, the hook accounts) before deriving ATAs or sending, so a Token-2022 or
  whitelist-gated pool works like a plain SPL pool.
- `app/web/sdk/src/core/metadata.ts` — Token-2022 metadata reader plus ISIN/CUSIP detection
  (used by the audit page).
- `app/web/src/ui/eventFeed.ts` — the console's event log: walks the transaction log's `invoke`/`success` stack to attribute each `Program data:` event to the program that emitted it (including events emitted from a CPI), then summarises the payload with the §5.5 layouts. `AppContext` decodes every confirmed send into it, and the Events page merges that live feed with the wallet's recent transactions.
- `app/web/src/ui/sampleData.ts` — fixtures for the demo mode (below).
- `src/ui/` — the app shell, toast transaction feedback, charts,
  `OracleRiskPanel`, `MerkleProofBuilder`, `KeccakShim`, and one page per
  protocol. `AppContext.tsx` / `appContextValue.ts` / `useApp.ts` hold wallet,
  cluster, sample mode, RBAC and execution-mode state; `enterprise.ts` is the
  pure role/permission + address-book model; `useTokenProgram.ts`,
  `useSampleMints.ts` and `useAccountState.ts` are the per-page state helpers.
- **Sample mode.** A top-bar toggle (or `?sample=1`) renders every page from
  `sampleData.ts` — pools, prices, KPI tiles, escrows — and refuses to send a
  transaction, so the console can be demonstrated without a cluster.
- **Execution modes.** `direct` signs and broadcasts; `multisig` stages each
  instruction bundle as a serialized proposal in `localStorage`, which a
  permitted role approves and executes. The proposal is the exact instruction
  bundle, so approval runs what the initiator built.
- **Roles.** `trader`, `treasury`, `compliance` and `admin` gate proposal
  approval and address-book writes. This is a UI convenience, not an on-chain
  control; a production deployment would bind it to multisig membership.
- Cluster selection (localnet default, matching `Anchor.toml`; also `devnet`,
  `testnet`, `mainnet-beta`) persists in `localStorage`.
- Wallet integration via injected providers (Phantom / Backpack), with
  auto-connect and account-switch handling.

**Pages (implemented)**

| Page (nav label) | Features |
| :--- | :--- |
| **Dashboard** (Overview) | KPI tiles, the protocol map, a paged pool-price rail (sample mode — there is no on-chain pool registry to enumerate), live infrastructure status (settlement config, KYC mint, hook authority) and the wallet's T+N escrows. |
| **Portfolio** | Live scan of the wallet's CLMM ranges, per-bin DLMM/Maverick positions, TWAMM LP shares and orders, and settlement escrows. |
| **CLMM** | Create pools (with rails), add/remove range liquidity, collect fees, swap with explicit tick walk, fee-growth/yield analytics, oracle breaker, pause and authority rotation. |
| **DLMM** | Create pools, initialize bin arrays, per-bin liquidity, swap across arrays, bin-depth heatmap, pause and authority rotation. |
| **Maverick** | Bin kinds, permissionless `move_bins` keeper, swap, remove along the derived move chain, migration mode simulator. |
| **TWAMM** | LP shares, long-term orders (create / crank / cancel / withdraw), derived order walks, execution analytics, pool-wired escrows. |
| **Orders** | Resting limit orders: place ask/bid with a scaled price and expiry, list a book's orders, fill partially or fully (with a slippage bound and a caller-chosen settlement `trade_id`), cancel for a refund, pause/resume or rotate the book authority, and permissionlessly close expired orders. |
| **Settlement** | Clearinghouse config (two-step authority rotation, expiry window, per-mint agent policy), global agent key and per-mint overrides, escrow inspector and cluster-wide escrow list, initiate / settle (secp256k1) / settle batch (up to 8 per-vault signatures) / cancel / `cancel_settlement_batch` (up to 8) / `refund_expired` / `close_settlement`. |
| **RWA** | Create Token-2022 RWA mints, mint inspector, mint, transfer with both whitelist entries registered, fee updates, hook-meta registration. |
| **KYC & Whitelist** | Soulbound issue / revoke (single or batch, up to 20) / verify, two-step authority rotation (propose / accept / cancel), atomic root publication, Merkle root governance, proof builder that fills the entry form with a derived path, hook pause/rotation, hook-authority funding. |
| **Enterprise** | Role-based access, direct vs multisig execution, the persisted proposal queue, counterparty address book and imported whitelist. |
| **Audit** | The wallet's transaction history read from RPC (slot, status, block hash, CSV export) and the Token-2022 NAV/metadata viewer with ISIN/CUSIP detection. |
| **Events** | The event log: typed events decoded from each confirmed transaction, attributed to the emitting program and summarised (swap legs, settlement `trade_id`s, fills, KYC, liquidity and admin changes), filterable by program and text, exportable as CSV. Each row expands to every decoded payload field and the raw bytes (`src/ui/eventFields.ts` holds the per-program layouts). |

**Order book page wiring.** The Orders page resolves each mint's token program and
keeps them separate (an ask escrows base under one program and pays quote under
the other), creates any missing ATAs in the same transaction, and appends each
mint's hook accounts (`hookAccountsForTransfers`) to create/fill/cancel. It lists
a book with `getProgramAccounts` on `Order::LEN` plus the book discriminator
offset, seeds a new order id from the clock and advances it after each placement,
and names a random non-zero `trade_id` (`randomTradeId()`) for a routed fill.

**Localnet bootstrap (one command).** `bun run bootstrap:localnet` builds and
deploys all eleven programs, then seeds two SPL mints, the KYC gate with an issued
attestation, the whitelist root, the settlement config and escrow, and all four
AMM pools with liquidity — then trades a swap through the app's own builders
(including escrow initiate / settle with a real secp256k1 signature / cancel) as
a self-check. Options: `--user <pubkey>`, `--rails oracle,kyc,settlement`,
`--skip-deploy`.
Manifest written to `.anchor/seed-localnet.manifest.json`; mint keypairs cached
in `.anchor/seed-localnet.json`.

**Build note.** `./scripts/build-programs.sh` runs `anchor build --ignore-keys`
for the IDLs and then rebuilds every image with `cargo-build-sbf --arch v1`.
Both steps are needed: a bare `anchor build` aborts when
`target/deploy/<name>-keypair.json` does not match `declare_id!` (program
keypairs are not tracked, so that is the state of a fresh clone), and the SBPF
v0 images it emits are rejected by the pinned Agave 3.1.10 toolchain. Override
the image arch with `SBF_ARCH` only if a loader requires a different one.

---

## 7. Off-chain services & infrastructure

These are **placeholders** — README-only, no implementation. They are listed so
the feature set and the gap are both explicit.

| Path | Intended feature | Status |
| :--- | :--- | :--- |
| `services/indexer` | Event-driven indexer for markets, orders, settlement vaults and compliance state: subscribes to the typed events (§5.5), reads accounts for current values, and exports an audit trail. | Placeholder (spec in README) |
| `services/oracle` | Keeper monitoring `is_paused`, `observation_count`, 30-minute deviation and observation age; alerts the owner multisig. It cannot write observations or trip the breaker — those require the pool PDA signature. | Placeholder (spec in README) |
| `services/analytics` | Execution-quality, TWAMM savings, portfolio metrics, regulatory exports, with metric definitions fixed in the README. | Placeholder (spec in README) |
| `infra` | Environments, service topology, secrets, release pipeline, observability. | Placeholder (spec in README) |
| `packages/shared` | Shared TS interfaces, PDAs, decoders, instruction builders and utilities for protocol + frontend + tests. | Placeholder (spec in README) |

Each README now fixes the intended contract (inputs, data model, failure modes,
open decisions) so the implementation has something to be held to; none of it is
implemented in this repository yet.

---

## 8. Tooling, testing & deployment

**Workspace layout.** Root `Cargo.toml` is a workspace over `programs/*` +
`libs/*`. `tests/e2e` is deliberately a **separate workspace** because it links
LiteSVM's Solana stack, which cannot share a Cargo graph with the programs'
`solana-program 5.0`.

**Build & test commands**

```bash
./scripts/build-programs.sh               # IDLs + all programs to target/deploy/*.so
cargo test --workspace                    # unit tests
(cd tests/e2e && cargo test)              # e2e tests against the built SBF images
(cd app/web && bun run build && bun test) # client type-check + decoder fixtures
```

**Test inventory**

| Layer | Location | Coverage |
| :--- | :--- | :--- |
| Unit tests | `programs/*`, `libs/*` | Math, fee formulas, bitmap/ring-buffer logic, guards, account sizes, randomized invariants. Reported: 244 tests. |
| E2E (LiteSVM) | `tests/e2e/tests/{clmm,dlmm,hooks,kyc_gate,maverick,oracle,order_book,rwa_mint,settlement,transfer_hook,twamm}.rs` | Built program images against the real SPL token program, signed transactions. Reported: 113 cases. |
| TS integration | `tests/ts/rwa-dex.ts`, `tests/ts/test_anchor_litesvm.ts` | Runs against a local validator: whitelist enforcement (both sides, plus a root rotation), the Token-2022 escrow → time lock → secp256k1 release → compliance refund flow, mint + `mint_to`, and the anchor harness — all passing. |
| Web unit tests | `app/web/tests` (11 files) | Bun tests pinning the Token-2022 TLV scans (transfer-fee entry in force for the epoch, an extension preceded by another, truncated data, hook program lookup) against fixed byte layouts, plus `confirmTx`, the whitelist Merkle tree, CLMM position amounts, bin pricing, event-schema parity and the SDK client. Reported: 80 tests. Run with `bun test`. |

Every program now has a Rust e2e suite. `settlement` is also exercised from the
`order_book` suite on the routed rail (a real `hooks` → `settlement` CPI).
`twamm` covers genesis liquidity, LP add/remove, long-term order creation, the
expiry crank, withdrawal and cancellation; `transfer_hook` covers init, root
publication, entry registration and close; `rwa_mint` covers
`update_transfer_fee`; `hooks` covers a direct `after_swap` (the vault it has
the settlement program create, plus its custody/vault/escrow/amount guards) and
`fund_hook_authority`.

**Deployment & tooling**

- `scripts/deploy-localnet.sh`, `scripts/deploy-devnet.sh`,
  `scripts/start-local-validator.sh`, `scripts/programs.sh`.
- `Anchor.toml` pins Solana 3.1.10 and the localnet validator config. It
declares no `[[test.validator.account]]` entries: Token-2022 and the Associated
Token program are built into `solana-test-validator` 3.1.10.
- `lefthook.yml` git hooks; `rust-toolchain.toml` pins the Rust toolchain.
- `Cargo.toml` release profile: `overflow-checks = true`, `lto = "fat"`,
  `panic = "abort"`, `codegen-units = 1`.

**Security review artifacts.** `docs/security-review.md` records findings
D-1 (deploy keypairs), H-1 (`cancel_settlement` refund), M-1…M-9 (custody pinning,
source-balance sweep, permissionless `move_bins`, default-pubkey rotation,
signer-bound accounts, permissionless mint factory, read-only mutation, SBF heap)
and L-1…L-8, plus positive findings; findings are fixed or explicitly accepted.

---

## 9. Feature status matrix

| Area | Feature | State |
| :--- | :--- | :--- |
| Issuance | Token-2022 RWA mint factory | ✅ |
| Issuance | Transfer-fee config + updates | ✅ |
| Issuance | Permanent-delegate seizure capacity | ✅ |
| Compliance | Dual-proof Merkle whitelist | ✅ |
| Compliance | Soulbound KYC + revocation | ✅ |
| Compliance | Pre-trade KYC CPI in pools | ✅ |
| Market integrity | TWAP oracle + deviation guard | ✅ |
| Market integrity | Permissionless circuit breaker | ✅ |
| Clearing | T+N escrow + secp256k1 release | ✅ |
| Clearing | Post-swap hook routing | ✅ |
| Engines | CLMM / DLMM / Maverick / TWAMM | ✅ |
| Execution | Resting limit orders + partial fills (ask/bid, expiry, isolated escrow) | ✅ |
| Execution | Per-book rails (KYC/settlement) + T+N routed proceeds | ✅ |
| Engines | Per-pool rails (KYC/oracle/settlement) | ✅ |
| Safety | Non-trapping pause | ✅ |
| Safety | Upgrade-authority initializers | ✅ |
| Client | Web console (all protocol pages) | ✅ |
| Tooling | One-command localnet bootstrap | ✅ |
| Ops | Indexer / oracle keeper / analytics | ⏳ placeholder |
| Ops | Docker / infra | ⏳ placeholder |
| Tooling | Shared TS package | ⏳ placeholder |
| Testing | E2E for all 11 programs | ✅ |
| Observability | Typed Anchor events across all 11 programs | ✅ |
| Ops | Batches: `cancel_settlement_batch`, `settle_batch`, `issue_kyc_batch` / `revoke_kyc_batch`, whitelist set/close batches, `mint_to_batch`, `execute_virtual_orders_batch` | ✅ |
| Safety | Two-step authority handshake + timelock (all eleven programs: program-wide for `transfer_hook`, `kyc_gate`, `settlement`; per pool/book for the four AMMs and `order_book`) | ✅ |
| Safety | Atomic root + pause publication (`transfer_hook::publish_root`) | ✅ |

---

## 10. Known gaps & roadmap

Documented limitations that an engineer or auditor should know before relying on
a feature:

**Protocol-level**

- **`kyc_gate` is not wired into every instruction path by default.** Rails are
  opt-in per pool at `initialize_pool`; a pool created without `kyc_config` runs
  ungated.
- **A hook-gated mint's escrow source is the escrow-authority PDA, not the
  taker,** so `settle` / `cancel_settlement` / `refund_expired` are approved by the
  escrow authority's `WhitelistEntry`, not the taker's KYC grade. Token-2022
  resolves a transfer's hook accounts from the two token accounts' *owners*, and
  the settlement program owns every escrow token account under the fixed
  `[b"escrow_authority"]` PDA — so an escrow transfer's source-side entry is
  always that one PDA. That means a compliance gate on the taker does not block an
  escrow release; only a transfer whose *recipient* is non-whitelisted does. This
  is why a settlement timeout only removes T+N from the escrow window — it does
  not downgrade the taker, and a desk does not route escrow deposits to a
  different transfer-gate pool, because the source side is the escrow-authority
  PDA whichever pool wired the trade (the hook resolves an escrow transfer from
  the token accounts' owners, not the two wallets the trader moves the
  funds between).
- **Per-mint Transfer Agent overrides are opt-in enforcement.** The
  `[b"agent", mint]` account is only honoured when the caller passes it to
  `settle`, so by default a client that omits it falls back to the config key.
  The config authority can make that impossible with `set_agent_policy(true)`,
  after which an omitted override fails closed (`MintAgentRequired`). Mints with
  no override cannot settle while the policy is on.
- **The settlement expiry window defaults to a constant but is configurable.**
  A fresh config expires every trade `EXPIRY_WINDOW_SLOTS` (216 000) after its
  settlement slot; `set_expiry_window` rotates that horizon without an upgrade,
  bounded to 100 … 2 160 000 slots. The window applies to trades initiated
  afterwards — a live vault keeps the `expiry_slot` it was created with — and it
  is program-wide rather than per trade, because a per-trade window would add an
  argument to every AMM/hooks CPI.
- **Authority rotation is two-step everywhere, but the pending account is
  scoped differently.** `transfer_hook`, `kyc_gate` and `settlement` rotate one
  program-wide role and keep it at `[b"pending-authority"]`; the four AMMs and
  `order_book` rotate a per-pool (or per-book) role and key the account by that
  pool or book (`[b"pending-authority", pool]`), so two pools can rotate to
  different successors at once. `set_authority` is gone from every program.
- **`hooks` uses a single global hook authority**; production would namespace it
  per pool.
- **No protocol fee / treasury cut** in the AMM engines or the order book.
- **The order book has no matching engine or routing.** A taker fills one order
  per instruction; there is no price-time queue, order crossing, or multi-order
  fill, and the book never queries an oracle. `trade_id` is caller-named, so a
  repeated id fails closed in the settlement vault's `init`. Cancellation is
  maker-only while an order is live, but `close_expired_order` lets anyone sweep
  an expired order once its deadline passes — the whole escrow and both rents go
  to the recorded maker, so cleanup needs no maker cooperation.
- **Events are transition records, not snapshots.** Every state transition
  emits a typed event (§5.5), but a consumer that needs current values still
  reads the account, and a consumer that needs history must persist the events
  before its RPC provider prunes them. `transfer_hook::execute` emits
  `TransferApproved` on the hot path, so a transfer-heavy mint pays ~100 CU per
  transfer for the compliance trail.

**Engine-level**

- **CLMM** has no price-limit parameter beyond the supplied tick walk; partial
  fills are the mechanism for capping travel.
- **Every transfer path forwards hook accounts, but the caller has to supply
  them.** A hook cannot be satisfied by `remaining_accounts` alone: Token-2022
  only sees the accounts listed in the transfer instruction, so each hook account
  must be appended to that instruction's own account list. All four AMMs do it
  (`remaining_accounts` after the tick/bin/order walk), `rwa_mint::transfer`
  builds its list explicitly, and `hooks` passes what it is given straight into
  the settlement CPI, which assembles its own transfer with them. The web client
  resolves them from the mint's `TransferHook` extension
  (`hookAccountsForTransfers`). A caller that omits them gets the token program's
  failure, not a silent one.
- **A hook-gated pool needs its pool PDA whitelisted.** The hook checks both
  sides of every transfer and the pool PDA owns the vaults, so the pool cannot
  trade until that PDA holds an entry — an operational step before the pool is
  usable, not something the program can arrange.
- **Maverick** move direction/kind constraints are strict by design; keepers act
  on current state.
- **TWAMM** exposes no public `swap`; the embedded AMM is reachable only via
  virtual order execution.

**Services & tooling**

- `services/indexer`, `services/oracle`, `services/analytics`, `infra`,
  `packages/shared` are unfilled placeholders (README specifications only).
- Every program has a Rust e2e suite. `settlement` is also covered on the
  composed `hooks → settlement` rail from `order_book.rs`; `transfer_hook` with
  `rwa_mint` is additionally covered end to end by `tests/ts/rwa-dex.ts` (entry
  registration, an approved transfer, an unregistered destination, a proof
  rejected at write time, and a stale entry after a root rotation).

**Roadmap (from the root README)**

- Order management services (fills index, desk APIs); the on-chain
  limit-order / partial-fill flow itself has shipped.
- Smart routing across pools and venues (including sweeping the book).
- Off-chain indexing and analytics.
- Portfolio strategy automation and rebalancing.
- Production monitoring, observability, and multi-asset risk limits.

For a concrete, costed set of on-chain additions that address what remains
(order-book matching, keeper bounties, AMM position rent reclamation, routing and
the deployment gaps), see [`proposed-features.md`](proposed-features.md) — it
carries only open proposals. The additions that have since shipped (deadline +
`refund_expired`, per-mint agent keys, per-mint whitelist configs, rent
reclamation, the fixed escrow authority, typed events, the order book,
exact-output swaps, protocol fees, transferable positions, two-step authority
rotation on every admin role, and the `cancel_settlement_batch` / `settle_batch`
/ `issue_kyc_batch` / `revoke_kyc_batch` / whitelist set/close batches) are
documented above and in the per-program READMEs.
