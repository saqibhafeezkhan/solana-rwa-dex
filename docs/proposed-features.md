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

In short: the implemented items — the compliance batches, the settlement deadline
and refund path, per-mint agents, rent reclamation, the fixed escrow authority,
the low-s normalization, the order book and typed events — have been removed from
this list. Their instructions, guards and error codes are documented in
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
| P1 | `settle_batch` — release many T+N escrows per transaction | `settlement` | High | Med | Med |
| P9 | Transferable LP positions (Token-2022 position tokens) | all AMMs | Med | High | Med |
| P10 | `swap_exact_out` on all engines | AMMs | Med | Med | Med |
| P11 | Protocol fee switch (treasury cut) | AMMs | Med | Low | Low |
| P12 | Maverick keeper bounty for `move_bins` | `maverick` | Med | Low | Low |
| P13 | `close_position` / rent reclamation | AMMs | Low | Low | Low |
| P14 | On-chain swap router (`swap_split`) | new program | Med | High | High |
| P15 | Two-step authority handshake + timelock | all | Med | Med | Low |

---

## 1. Batching

Two of the three keeper-driven batches have shipped: compliance exits
(`settlement::cancel_settlement_batch`, up to 8 trades) and KYC administration
(`issue_kyc_batch` / `revoke_kyc_batch`, up to 20 attestations). Both are
**skip-and-report** and both are documented in [`features.md`](features.md) —
they are the working template for what follows, not a proposal.

What remains is the release path, which is the one batch where the
authorization itself, not just the account plumbing, has to be batched.

### P1 — `settlement::settle_batch`

**Mechanism.** One instruction that releases many `Pending` vaults, iterating the
vaults passed as remaining accounts. Each vault keeps its own gates: slot passed
**and** a valid Transfer Agent signature over its own
`keccak256(trade_id ‖ taker ‖ mint ‖ amount)` preimage. Nothing is shared except
the config and the token program — the mint and the payout account can differ per
trade, so unlike the cancellation batch a release batch cannot assume one asset.

**Signature scheme.** Two options:

- **(a) Per-vault signatures.** Each vault carries its own `(signature,
  recovery_id)` — 65 bytes per item in the instruction data, so 8 items is 520
  bytes and 16 is just over 1 KB. Instruction data shares the 1 232-byte
  transaction packet with signatures and account keys, so beyond ~12 items the
  batch stops fitting at all. No new trust assumptions, no new preimage, and the
  Transfer Agent's existing signing backend is unchanged. Cost: one
  `secp256k1_recover` per vault, the dominant CU term (~25k, so ~8 releases
  inside a 200k budget).
- **(b) One signature over a batch Merkle root.** The agent signs a root over the
  batch; the instruction verifies a Merkle path per vault. Cheaper per vault
  (~1 Keccak fold vs. a recover) and mirrors the whitelist design already in the
  codebase, but it is a genuinely new signing convention the agent must adopt,
  and the preimage (and therefore the agent's audit trail) changes.

**Recommendation:** ship (a) first. It is a pure loop over the existing `settle`
body and introduces no new cryptographic surface. Add (b) only if keeper CU
costs prove to be the bottleneck.

**Semantics.** Mirror the shipped compliance batch: skip vaults whose status is
not `Pending` rather than reverting, refuse a duplicate id in one call
(`DuplicateInBatch` precedent), and cap the list with a `MAX_…_BATCH` constant.
The one deliberate difference: a release moves value to a third party, so a
batch that skips **every** item should fail loudly (`NothingToSettle`) instead of
succeeding as a no-op — the shipped cancel batch reports counts and returns
`Ok`, which is right for a sweep but wrong for a release the agent thinks it
authorized. The per-item signature is what makes that distinction cheap: a
signature that was never used is a clear caller error.

**Constraints.** ~4 accounts and ~25k CU per vault, so the ceiling is
**compute, not accounts: ~8 releases per instruction** inside a 200k budget
(~12 if the caller requests more). Expose a `max_batch` constant and let keepers
chunk; do not accept an unbounded number, and do not accept a batch whose data or
account list cannot fit.

**Security.** The batch must not weaken any per-vault check: the slot gate, the
recovery comparison, the low-s requirement, the expiry check, and the
taker-ownership check on the payout account all still apply per item. The main
new risk is **account duplication** — the same vault supplied twice would attempt
a double release; the loop must reject duplicates explicitly (a settled vault's
status flips to `Settled`, so the second visit would skip, but relying on that is
fragile against reentrancy ordering and hides the caller bug). The second risk is
**signature reuse across items**: put the vault index inside the iteration, not
the signature, or a batch could be reordered to release a different trade with
the same signature — the per-trade preimage already prevents that, and the batch
must not weaken it by signing anything batch-wide under option (a).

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

### P13 — Rent reclamation

`close_position` for `clmm`/`dlmm`/`maverick` positions and spent tick/bin
accounts would return rent to LPs who fully exit. Small but concrete, and it
removes the "dust position holds rent hostage" annoyance.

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

1. **P1 `settle_batch`** — the highest-value keeper primitive left, and the
   shipped compliance batches already settled the account layout and
   skip-and-report semantics; only the signature batching and the release
   semantics are new.
2. **Small keeper work** — TWAMM multi-pool cranks, `transfer_hook` atomic
   publish, `rwa_mint::mint_to_batch`. Low effort, each removes a recurring
   operator step.
3. **P15 governance handshake** — operational safety before more authority-bearing
   instructions are added.
4. **P10, P11, P12, P13** — as asset classes and volumes justify them; the fee
   switch is a business decision before it is an engineering one.
5. Everything else as the product demands it.

**Deferred on purpose:** on-chain routing (P14) and transferable LP positions
(P9) are both good ideas whose cost lands before their value; a client-side
router and a documented position model get further per unit of risk.
