# 09 — Batch keeper operations: release a clearing cohort and rotate the whitelist

Clear a day's T+N cohort in one transaction, then apply a whitelist rotation to
several institutions in one transaction. This is the operational runbook for the
two batch surfaces an issuer/desk runs on a schedule.

Asset example: the same Token-2022 RWA mint and settlement clearinghouse used in
[01](01-tokenized-fund-nav.md). The asset itself does not matter; the batches do.

---

## 0. Prerequisites

| Requirement | Value |
|-------------|-------|
| App / cluster | `bun run dev`, `localnet`, Sample Data **off** |
| Wallets | `ISSUER` (hook + settlement authority or its multisig), `AGENT` (off-chain secp256k1 signer), investors `A`, `B`, `C` |
| Settlement config | Initialized, transfer agent key set, at least two `Pending` escrows |
| Transfer-hook config | Initialized, with a published root and at least two registered entries |
| Roles | `Compliance Officer` or `Admin` for the settlement and whitelist controls |

The settlement batches are authority-only. The whitelist batches are
hook-authority-only. If either authority is a Squads vault, stage the transaction
there; the underlying instruction is the same.

---

## 1. Confirm the release cohort

1. Open `Settlement`.
2. In **Settlement escrows**, read the queue. Rows with status `pending` are the
   only ones a release batch can act on.
3. Check that each row has passed its **Settlement slot** (the queue's
   **Countdown** column shows `ready`) and is still before its **Expiry slot**.
   A trade past expiry can only be refunded with `refund/expired`, never released.
4. For each trade id you intend to release, collect the Transfer Agent
   signature over that vault's own message:

   ```text
   keccak256(trade_id (8 LE) || taker (32) || mint (32) || amount (8 LE))
   ```

   The signature is 64 bytes (`r || s`) and must be low-s. The recovery id is
   normally `0` or `1`.

> The signature is per trade. There is no batch-wide signature and no shared
> message: reusing one leg's signature for another trade fails on chain.

---

## 2. Release the cohort

1. Still on `Settlement`, scroll to the **Batch release** panel.
2. In **Releases (one per line: trade id, signature r‖s, recovery id)**, enter one
   line per vault:

   ```text
   42, 0x9f3c…(128 hex), 0
   43, 0x1a7e…(128 hex), 1
   ```

   Rules the page enforces before sending:

   - one line per trade id, maximum eight;
   - the id is decimal and appears only once;
   - the signature is exactly 128 hex characters (the `0x` prefix is optional);
   - the recovery id is an integer.

3. Press **Release batch (n)**.

The client reloads each vault, resolves the mint's token program, derives the
taker ATA, and includes that mint's transfer-hook accounts and per-mint agent
override when they exist. It creates a missing taker ATA in the same transaction.

**What the program does per line:** checks the canonical vault and escrow PDAs,
the vault's mint and taker, the release window, the low-s form, the recovered
agent key (per-mint override first, otherwise the global key), and then pays the
taker exactly the recorded amount. A vault that is no longer `pending` is skipped.

**A batch that skips every line fails** with `NothingToSettle`. That is
deliberate: a release the agent believes it authorized should not look successful
when it moved nothing. If you see that error, reload the queue — the cohort was
already released or refunded.

---

## 3. Verify the release

1. **Escrow inspector** → enter a released trade id → **Refresh**. The status is
   `settled` and the amount has left the escrow.
2. **Settlement escrows** → **Refresh** (or reload the page). The released rows
   are no longer `pending`.
3. Open `Events`, filter to `settlement`, and find one `TradeSettled` per released
   trade, carrying `trade_id`, `taker`, `token_mint` and `amount`.
4. Optionally, press **Close & reclaim rent** for each terminal escrow. The batch
   does not close vaults; rent reclamation is still a separate authority action.

---

## 4. Prepare a whitelist rotation

A root rotation is a full replacement: every entry whose stored path no longer
folds to the new root stops verifying immediately. Plan the batch before you
publish.

1. Open `KYC` → **Transfer-hook whitelist**.
2. Build the new tree off-chain in **Whitelist (comma/space-separated pubkeys)**
   and read the **Whitelist root (64 hex)** the panel derives.
3. For each institution staying on the list, capture its proof. The proof builder
   shows the path for the selected sender/recipient; a single-member tree has an
   empty proof.
4. Publish the root with **Update root**. Do this while transfers are paused if
   the cohort must never see a half-applied state:
   - **Pause transfers**;
   - **Update root**;
   - register the new entries below;
   - **Resume transfers**.

---

## 5. Register the cohort

1. In the same panel, find **Batch entries (one per line: wallet, proof nodes)**.
2. Enter one line per institution:

   ```text
   WalletA, 0xabc…(64 hex), 0xdef…(64 hex)
   WalletB
   WalletC, 0x123…(64 hex)
   ```

   `WalletB` is a single-member-tree entry, so it has no proof nodes. Proof nodes
   are comma- or space-separated 64-hex strings.
3. Press **Register batch (n)**.

The program checks every path against the **live** root before writing any entry.
One stale path rejects the whole instruction, so a partial registration cannot
hide a bad proof. Missing entry accounts are created and paid for by the hook
authority; existing entries are refreshed in place. Duplicate wallets and more
than eight lines are refused by the page.

> Registering an entry is not the same as publishing the root. The root makes a
> path current; the entry is what Token-2022 resolves for a wallet on a transfer.
> Both are required.

---

## 6. Delist a cohort

1. In **Batch delist wallets (comma/space-separated, max 8)**, enter the wallets
   to remove.
2. Press **Close batch (n)**.

The client derives each `[b"whitelist", owner]` entry PDA. The program reads the
owner from each entry, re-derives the PDA from it, refuses duplicates, emits one
`WhitelistEntryClosed` per entry, and refunds all the entry rent to the authority.

Delisting does not rotate the root. A closed wallet is simply unable to satisfy a
transfer until it is registered again; other members are unaffected.

---

## 7. Failure modes

| Symptom | Cause | Fix |
|---------|-------|-----|
| `NothingToSettle` | Every line was already terminal | Reload the queue; there is nothing left to release |
| `DuplicateInBatch` | Same trade id or wallet twice | Remove the duplicate; a retry is not a duplicate |
| `SettlementExpired` | A line is past its expiry slot | Use **Refund expired escrow** for that trade; do not include it in a release |
| `SettlementPeriodNotOver` | A line has not reached its settlement slot | Wait for the countdown to show `ready` |
| `UnauthorizedTransferAgent` | Wrong signature, wrong mint's agent, or omitted required per-mint override | Re-sign that vault's own message with the correct key |
| `ProofNotInWhitelist` | One path does not fold to the live root | Rebuild the proof from the current tree; nothing was written |
| `BatchAccountsMismatch` | A client built the wrong number of accounts | Use the app's batch controls; do not hand-assemble a partial list |
| `WhitelistPaused` on a transfer | A pause is still active | Press **Resume transfers** after the batch finishes |

---

## 8. Limits worth knowing

- **Eight is the batch cap** for both settlement release and whitelist
  set/close. Chunk a larger cohort; each chunk is its own transaction.
- **Release binds compute, not just accounts.** Each line performs a
  `secp256k1_recover`, so the cap keeps a batch inside a keeper-sized budget.
- **Whitelist set binds packet size.** Proofs travel in the instruction data,
  which is why deep proofs and long lists have to be chunked.
- **Whitelist close needs no data**, only the entry accounts, so its only bound
  is the eight-item cap.
- **Nothing here bypasses a single-item gate.** The batch is a loop over the same
  checks: canonical PDAs, ownership, time window, signature/proof, and payout
  destination.
