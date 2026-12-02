# Proposed On-Chain Features — Solana RWA DEX

An engineering assessment of features the eleven programs do **not** have yet.
Each proposal states the mechanism, where it plugs into the existing code, the
constraints that decide whether it is feasible, and the security questions it
raises.

This document only carries open proposals. Work that has shipped has been
removed from it, because a proposal that is already implemented is no longer a
proposal: the instruction tables, guards, account layouts, error codes and test
coverage all live in [`features.md`](features.md) and the per-program READMEs.
The numbering is historical — ids were assigned when the list was first drafted
— so **a gap in the sequence means that item shipped**, not that it was dropped.

In short: the implemented items — the compliance, settlement-release and
whitelist batches, the settlement deadline and refund path, per-mint agents,
settlement rent reclamation (`close_settlement`), the fixed escrow authority, the
low-s normalization, the order book and typed events — have been removed from
this list. Their
instructions, guards and error codes are documented in
[`features.md`](features.md) (§3.3 and §3.5 for the clearinghouse and KYC,
§3.11 for the book, §5.5 for events) and in the per-program READMEs.

---

## How to read this

**Ground rules that shape every proposal**

1. **Solana compute budget.** A transaction is capped at **1.4M compute units**,
   and the default a program gets without a `ComputeBudget` request is 200k —
   which is what a keeper instruction should be sized for. The expensive
   primitives already in the protocol are `secp256k1_recover` (~25k CU per call),
   token transfers (~5–15k CU each), and account deserialization. That ceiling,
   not intent, decides batch sizes.
2. **Account limits.** A transaction can reference **64 accounts** without
   address lookup tables (128 with). A settlement release touches roughly four
   accounts (vault, config, escrow, payout), and the shipped
   `cancel_settlement_batch` is laid out as three per trade plus shared accounts
   — so ~16 trades is the realistic per-instruction ceiling even before compute
   is considered.
3. **Additive by default.** Proposals below avoid changing existing account
   layouts unless explicitly noted, so they do not invalidate deployed state or
   client decoders.
4. **Keepers are the customers.** Batching exists to let a cranker clear many
   trades/orders per slot. If the batch is all-or-nothing, one bad item blocks
   the rest — so batch semantics matter as much as the batch itself.

---

## Priority summary

| # | Proposal | Program(s) | Value | Effort | Risk |
| :-- | :--- | :--- | :--- | :--- | :--- |
| P9 | Transferable LP positions (Token-2022 position tokens) | all AMMs | Med | High | Med |
| P10 | `swap_exact_out` on all engines | AMMs | Med | Med | Med |
| P11 | Protocol fee switch (treasury cut) | AMMs | Med | Low | Low |
| P12 | Maverick keeper bounty for `move_bins` | `maverick` | Med | Low | Low |
| P13 | `close_position` — AMM position rent reclamation | AMMs | Low | Low | Low |
| P14 | On-chain swap router (`swap_split`) | new program | Med | High | High |
| P15 | Two-step authority handshake + timelock | all | Med | Med | Low |

---

## 1. Batching

The keeper-driven batches have shipped: compliance exits
(`settlement::cancel_settlement_batch`, up to 8 trades), KYC administration
(`issue_kyc_batch` / `revoke_kyc_batch`, up to 20 attestations), settlement
release (`settlement::settle_batch`, up to 8 per-vault signatures) and whitelist
maintenance (`set_whitelist_entries_batch` / `close_whitelist_entries_batch`, up
to 8 entries). All are documented in [`features.md`](features.md); they are the
template for the smaller distribution batch below, not proposals themselves.

### `kyc_gate::set_authority` needs no batching

It is a single write. But see P15 (two-step handshake) — this is the one
authority rotation in the protocol where a typo is unrecoverable.

### `transfer_hook`: publish the root and the pause atomically

Transfers cannot be batched at the hook level (Token-2022 invokes the hook once
per transfer). The useful addition is atomicity on the **admin** side: a single
`publish_root(root, paused)` that sets the root and the pause flag together, so
the documented safe sequence (clear off-chain → pause → publish → resume) cannot
be split across transactions with a half-applied state in between. The current
two-instruction `update_root` + `set_paused` is fine but leaves a window.

### `rwa_mint::mint_to_batch`

A distribution to many holders (coupons, redemptions) in one transaction. Each
item is ~2 accounts + a mint CPI. Modest value; only worth it if distributions
are a real workflow.

### What batching does *not* fix

Batching reduces transaction count, not total work — every item still performs
its full validation. It also does not reduce the **account** count, which is the
binding constraint long before compute. A batch that needs 20 vaults (80
accounts) will not fit without address lookup tables.

---

## 2. Order management

The order book has shipped as its own program (`order_book`, plus an `Orders`
page in the console and a LiteSVM suite); its escrow accounting, per-fill
`trade_id` convention and T+N routing are documented in
[`features.md` §3.11](features.md#311-limit-order-book--order_book). What remains
here is the position model and the TWAMM crank.

### P9 — Transferable LP positions

Positions are PDAs keyed by owner (`clmm-pos`, `position`, `twamm-order`), so
they cannot be sold, collateralized, or transferred. If LP exposure is meant to
be a tradable claim on an RWA venue, positions should be Token-2022 tokens
(themselves subject to the KYC gate), with the program holding the underlying
liquidity. This is a large change to the position model but a significant
product unlock.

### TWAMM: batch cranks across pools

`execute_virtual_orders` already batches every order in one pool per call. The
next step is a keeper instruction that cranks **several pools** in one
transaction (remaining accounts grouped per pool). Feasible; bounded by the
per-pool oracle/wiring accounts each pool drags in.

### Order book: matching and crossing

The shipped book fills one resting order per instruction. It has no price-time
queue, no crossing of a taker's order against several makers, and no sweep of
the book. P14's router splits a swap across pools; it does not match orders. A
batch `fill_orders` or an on-chain matching pass that consumes a taker's limit
price across the book would close this gap, bounded by the same account and
compute ceilings as the other batches.

---

## 3. Execution-engine additions

### P10 — `swap_exact_out`

All four engines are exact-input only. Exact-output ("buy exactly 100 000
units") is a common institutional need and is the natural inverse of the
`compute_swap_step` machinery already in `math_core`. Requires a new invariant
(the pool must not spend more input than `max_in`, and the fee-on-output
rounding must again favour the pool).

### P11 — Protocol fee switch

None of the engines has a treasury cut. A `protocol_fee_pips` fixed at pool
initialization, accrued in a separate accumulator and claimable by a designated
recipient, is a small change — but note it is a **rent-extraction** decision, not
a technical one, and it must not change the LP fee-growth accounting
(`fee_growth_global_*` must still reflect only LP fees).

### P12 — Maverick keeper bounty

`move_bins` is permissionless but unpaid, so the incentive is the secondary
arbitrage the relocated depth creates. A small bounty paid from the moved bin's
fees (or a `MaverickConfig` treasury) would make keeper behaviour reliable. Must
be paid only on a successful, value-neutral move, and must not come out of other
LPs' fee growth.

### P13 — AMM position rent reclamation

`close_position` for `clmm`/`dlmm`/`maverick` positions and spent tick/bin
accounts would return rent to LPs who fully exit. Small but concrete, and it
removes the "dust position holds rent hostage" annoyance. Rent reclamation for
terminal settlement vaults (`settlement::close_settlement`), expired orders
(`order_book::close_expired_order`) and whitelist entries
(`transfer_hook::close_whitelist_entry`) has already shipped; this proposal is
only about the AMM position and tick/bin accounts, which still stay alive after
their last liquidity leaves.

### CLMM: price limits and flip staleness

`docs/features.md` notes CLMM has no explicit price limit (the tick walk is the
limit) and no staleness check on tick crossings. An explicit `sqrt_price_limit`
parameter and a `tick_ceil`-style cross-check would make the swap harder to
misuse and the accounting more robust.

---

## 4. Routing

### P14 — On-chain split router

`router::swap_split(legs[])` CPIs into several pools in one transaction, giving
atomic best execution across engines. **Recommendation: do not build this
first.** A client-side router (the web console already derives all PDAs and
builds instructions) gets most of the benefit with none of the account-plumbing
risk, and the cross-engine arbitrage the T+N lag creates is already documented.
An on-chain router becomes worth it when atomicity across venues is required —
at which point the account-count ceiling is the design constraint.

---

## 5. Governance hardening

### P15 — Two-step authority handshake with a timelock

`set_authority` is single-step and takes a plain key (deliberately, so a multisig
vault can be the successor). That is also why a wrong-but-valid address is
unrecoverable. A two-step `propose_authority` / `accept_authority` with an
optional delay removes the footgun without losing the vault-PDA case. The
`docs/features.md` note that "rotation is single-step, with no handshake" is the
gap this closes.

---

## 6. If I were sequencing this

1. **Small keeper work** — TWAMM multi-pool cranks, `transfer_hook` atomic
   publish, `rwa_mint::mint_to_batch`. Low effort, each removes a recurring
   operator step.
2. **P15 governance handshake** — operational safety before more authority-bearing
   instructions are added.
3. **P10, P11, P12, P13, per-mint whitelist config, order-book matching** — as
   asset classes and volumes justify them; the fee switch is a business
   decision before it is an engineering one.
4. Everything else as the product demands it.

**Deferred on purpose:** on-chain routing (P14) and transferable LP positions
(P9) are both good ideas whose cost lands before their value; a client-side
router and a documented position model get further per unit of risk.

---

## 7. Further gaps found in the repository

These limitations are documented in [`features.md`](features.md) or the program
READMEs but are not yet written up as numbered proposals. They are recorded
here so this list does not imply the rest of the protocol is complete.

- **`transfer_hook` has one whitelist config per deployment, not per mint.**
  `Config` is the single `[b"config"]` PDA, so every mint pointing at the same
  hook deployment shares one Merkle root, one pause flag and one authority;
  pausing one mint's compliance gate pauses them all. A per-mint config, or at
  least a documented deployment-per-tree model, is missing.
- **`hooks` uses one global hook authority.** The custody ATA and the signer for
  the settlement CPI are the single `[b"hook_authority"]` PDA, so every
  settlement-routed pool shares one custody account per mint. Per-pool
  authority/custody namespacing is missing.
- **KYC is opt-in per pool.** `initialize_pool` accepts an optional
  `kyc_config`; a pool created without one runs ungated. A protocol-level
  default-deny or required-rail policy is missing.
- **There is no on-chain pool registry.** The console's pool rail is sample
  data because there is no account to enumerate pools or mints from; an indexer
  or registry program is missing.
