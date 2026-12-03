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
   accounts (vault, config, escrow, payout), and a multi-item release is laid
   out as three accounts per trade plus shared accounts — so ~16 trades is the
   realistic per-instruction ceiling even before compute is considered.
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
| P12 | Maverick keeper bounty for `move_bins` | `maverick` | Med | Low | Low |
| P13 | `close_position` — AMM position rent reclamation | AMMs | Low | Low | Low |
| P14 | On-chain swap router (`swap_split`) | new program | Med | High | High |
| P16 | Two-step authority handshake for the AMMs and `order_book` | AMMs + `order_book` | Med | Med | Low |

---

## 1. Order management

### Order book: matching and crossing

The book fills one resting order per instruction. It has no price-time queue,
no crossing of a taker's order against several makers, and no sweep of the
book. P14's router splits a swap across pools; it does not match orders. A
batch `fill_orders` or an on-chain matching pass that consumes a taker's limit
price across the book would close this gap, bounded by the same account and
compute ceilings as the other batches.

---

## 2. Execution-engine additions

### P12 — Maverick keeper bounty

`move_bins` is permissionless but unpaid, so the incentive is the secondary
arbitrage the relocated depth creates. A small bounty paid from the moved bin's
fees (or a `MaverickConfig` treasury) would make keeper behaviour reliable. Must
be paid only on a successful, value-neutral move, and must not come out of other
LPs' fee growth.

### P13 — AMM position rent reclamation

`close_position` for `clmm`/`dlmm`/`maverick` positions and spent tick/bin
accounts would return rent to LPs who fully exit. Small but concrete, and it
removes the "dust position holds rent hostage" annoyance. This proposal covers
only the AMM position and tick/bin accounts, which stay alive after their last
liquidity leaves.

### CLMM: price limits and flip staleness

`docs/features.md` notes CLMM has no explicit price limit (the tick walk is the
limit) and no staleness check on tick crossings. An explicit `sqrt_price_limit`
parameter and a `tick_ceil`-style cross-check would make the swap harder to
misuse and the accounting more robust.

---

## 3. Routing

### P14 — On-chain split router

`router::swap_split(legs[])` CPIs into several pools in one transaction, giving
atomic best execution across engines. **Recommendation: do not build this
first.** A client-side router (the web console already derives all PDAs and
builds instructions) gets most of the benefit with none of the account-plumbing
risk, and the cross-engine arbitrage the T+N lag creates is already documented.
An on-chain router becomes worth it when atomicity across venues is required —
at which point the account-count ceiling is the design constraint.

---

## 4. Governance hardening

### P16 — Two-step authority handshake for the AMMs and `order_book`

`clmm`, `dlmm`, `maverick`, `twamm` and `order_book` still expose the
single-step `set_authority`, which takes a plain key (so a multisig vault can be
the successor) but makes a wrong-but-valid address unrecoverable. The
`transfer_hook`, `kyc_gate` and `settlement` programs already use the two-step
handshake (`propose_authority` → `accept_authority`, with
`cancel_authority_proposal` and a bounded timelock); porting the same state
account and instructions to the remaining five programs closes the gap without
changing their config layouts.

The AMM variant also has to preserve the existing oracle side effect: a wired
pool's rotation CPIs `oracle::set_owner` so the unpause owner follows the new
authority. That CPI belongs in `accept_authority`, after the successor is known,
not in the proposal.

---

## 5. If I were sequencing this

1. **P16 governance handshake for the AMMs and `order_book`** — the three
   compliance programs already use it; this is the remaining operational-safety
   gap.
2. **P13 `close_position` and the per-mint whitelist config** (see §6) — low
   effort, each removes a concrete operator or LP annoyance.
3. **P12 and order-book matching** — as asset classes and volumes justify
   them.
4. Everything else as the product demands it.

**Deferred on purpose:** on-chain routing (P14) is a good idea whose cost lands
before its value; a client-side router gets further per unit of risk.

---

## 6. Further gaps found in the repository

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
