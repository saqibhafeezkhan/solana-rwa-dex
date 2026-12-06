# Indexer service

> **Status: planned.** This directory contains no code yet. The scope below is
> the contract the service should meet, written against what the programs
> actually expose today.

## Why it is needed

The console reads chain state directly over RPC, which is correct for "what is
true now" and wrong for everything else: fill history, realised spread, T+N
latency, a maker's fill rate, or "what did this book look like an hour ago".

The programs now emit **typed Anchor events** for every state transition (catalog
in [`docs/features.md` §5.5](../../docs/features.md#55-typed-events)), so the
service is built on a named event stream and uses account reads only for
current-value snapshots. Events are `sol_log_data` payloads —
`[8-byte discriminator][Borsh]`, discriminator `sha256("event:<Name>")[..8]` —
and the decoder can be generated from each program's IDL `events` section.

Before that work landed the only durable record was account state, so the
historical/backfill path below still matters: a pruned node drops logs, and a
closed vault or order account leaves no state to diff. Keep decoding
instructions as well as events, and treat the two as complementary:

* **events** name what happened (fill, settle, move, revoke) and carry the ids
  and amounts;
* **account reads/diffs** say what the state is now and what it was, including
  for anything that no longer exists.

## What it ingests

| Source | Program | Notes |
| :--- | :--- | :--- |
| Pools, vaults, tick/bin arrays, positions | `clmm`, `dlmm`, `maverick` | PDA per pool (`[b"clmm-pool", mint_a, mint_b]`, `[POOL_SEED, …]`), vaults and arrays keyed under the pool |
| TWAMM orders and slices | `twamm` | Order state carries the schedule; executions are per-slice |
| Resting orders, fills | `order_book` | `Book` per mint pair, `Order` per maker id; a fill mutates both and moves tokens |
| Escrows and releases | `settlement`, `hooks` | `SettlementVault` (`[b"settlement", trade_id_le]`) with `Pending` / released / refunded status |
| Compliance state | `kyc_gate` | `[b"kyc-config"]` config, attestation mint, per-user attestations |
| Whitelist root | `transfer_hook` | Root rotations and `WhitelistEntry` PDAs (`[b"whitelist", mint, owner]`) |
| Breaker state | `oracle` | `[b"oracle", pool]` `OracleState` (4 079 bytes), pause flag, `strict_breaker`, observations |

Two ingestion paths, both required:

* **Backfill** — `getSignaturesForAddress` per program id, then
  `getTransaction` with `maxSupportedTransactionVersion: 0`, decoding inner
  instructions too (the hook and settlement work happens inside CPIs).
* **Live** — `logsSubscribe` (or `blockSubscribe`) on the program ids for the
  typed events and instruction logs, plus `accountSubscribe` for the handful of
  accounts that matter to the UI (books, pools, vaults). Account subscriptions
  alone would miss history; log subscriptions alone would miss state.

`getProgramAccounts` with a discriminator `memcmp` and a `dataSize` filter is the
right way to bootstrap each table (books, pools, open orders, pending vaults).
Prefer it over replaying history at first boot, and use replay only to fill in
events.

## Decoding breaker events

`decodeEvents` turns the `Program data:` lines into `{ name, data }` records.
The four breaker events are emitted by `oracle` only, but decode them behind a
program check anyway: discriminators are derived from the name alone, so a
future event in another program could collide with a shared name. The field
order below is the on-chain `#[event]` declaration order.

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
      return null
  }
}

const tx = await connection.getTransaction(signature, {
  maxSupportedTransactionVersion: 0,
  commitment: 'confirmed',
})

const events = await decodeEvents(tx?.meta?.logMessages ?? [])
for (const [eventIndex, event] of events.entries()) {
  const breaker = decodeBreaker(event)
  if (!breaker) continue

  // Idempotency is per event, not just per transaction: one swap can emit
  // several `Program data` lines, and a retried backfill replays all of them.
  await breakerEvents.upsert({
    signature,
    slot: tx!.slot,
    eventIndex,
    program: 'oracle',
    name: breaker.event,
    pool: breaker.pool,
    payload: breaker,
  })
}
```

Two details matter for alerting:

* **`BreakerCoveragePartial` is not a failure.** The check ran on a shorter
  window; store `coverageSeconds` and `requiredSeconds` and alert on the ratio,
  not on the event's existence.
* **`BreakerBypassed` means an unguarded trade happened.** It is emitted only
  when strict mode is off and no usable TWAP existed, so it is an alarm for the
  pool, not routine noise. `BreakerBypassRefused` is the same condition with
  strict mode on, where the trade reverted.

`breakerEvents` is a derived table, not a replacement for the raw event/delta
log: keep `event.data` bytes so a decoder change can be replayed without a chain
rescan.

## Normalised model

Floor the schema at these entities; everything else is a view over them:

* `market` — venue (`clmm` | `dlmm` | `maverick` | `order_book`), base/quote
  mint, pool/book address, fee tier, tick spacing or bin step, paused flag.
* `pool_snapshot` — per slot: reserves, price, liquidity; keeps history usable
  after the pool account is closed.
* `order` — book, maker, side, price, original/remaining size, expiry, status.
* `fill` — book, taker, price, size, `trade_id`, signature, slot, settlement
  vault address.
* `settlement_vault` — `trade_id`, taker, mint, amount, unlock slot, status,
  release signature.
* `kyc_attestation` / `whitelist_entry` — subject, issuer, whether the attestation
  or entry exists, and the whitelist root version. Attestations carry **no
  on-chain expiry**: they stay valid until an explicit `revoke_kyc` (the annual
  review is an off-chain process), so do not model an on-chain expiry field.
* `account_delta` — raw before/after bytes per touched account, keyed by
  signature + instruction index. This is the escape hatch: when a view is wrong,
  the raw diff is what lets you rebuild it.

## Correctness rules

1. **Idempotency.** Primary key `(signature, instruction_index)`. Re-delivery of
   a log, a retried backfill or an overlapping live stream must not double-count
   a fill.
2. **Slot ordering, not arrival ordering.** Apply by `(slot, tx_index,
   instruction_index)`; a websocket can deliver a later slot first.
3. **Finality.** Two levels: `confirmed` for UI responsiveness, `finalized` for
   balances, fills and settlement status. Never mark a vault released on a
   confirmed-but-unfinalised signature.
4. **Account existence is evidence.** A closed order account (rent reclaimed on
   cancel) means "cancelled", not "never existed" — the creation signature in the
   delta log is what distinguishes them.
5. **`trade_id` is caller-chosen.** Do not assume monotonicity; order by slot and
   treat the id as an opaque key scoped to its book/pool.
6. **Token amounts need mint decimals.** Store raw `u64` amounts plus the mint's
   decimals at the time of the event; decimals are mutable only by the mint
   authority, so snapshot them.

## Read API (proposed)

The frontend and analytics service consume the same endpoints:

```
GET /markets?venue=order_book
GET /markets/:address
GET /markets/:address/candles?interval=1m&from=…&to=…
GET /orders?book=…&status=open
GET /orders/:address
GET /fills?book=…&maker=…&limit=…
GET /settlements?status=pending&taker=…
GET /accounts/:address            # decoded, venue-aware
GET /health                        # lag, last indexed slot, queue depth
```

`/health` must report **indexer lag** (cluster slot − last applied slot). A stale
indexer that returns 200 is the failure mode that silently breaks a dashboard.

## Failure modes to design for

| Failure | Symptom | Handling |
| :--- | :--- | :--- |
| RPC rate limit / 429 | Backfill stalls | Bounded concurrency, exponential backoff, resumable cursor per program |
| Websocket drop | Live stream silently stops | Heartbeat on slot; fall back to polling `getSlot` + reconcile |
| Reorg (devnet/localnet) | Applied-then-reverted rows | Keep an unfinalised buffer; delete rows above the reorg slot |
| Unknown account layout | Decoder throws | Store the raw delta and skip the view; never crash the pipeline |
| Program upgrade | New discriminator / layout | Decode by (program id, account owner, size, discriminator); keep old layouts readable |

## Open decisions

* Storage: Postgres for entities + slot history, with Parquet exports for
  analytics. ClickHouse only if query volume justifies it.
* Process shape: one binary with per-program workers, so a slow venue cannot
  starve the others.
* Event persistence window: how long raw `Program data` logs are kept before
  compaction. A consumer that misses more than its RPC provider retains must be
  able to rebuild from instruction decoding plus the delta log.
* Hosting: managed RPC vs a dedicated node. The backfill volume decides it.

## Non-goals

No trading logic, no key custody, no price discovery. The indexer is read-only
with respect to the chain and must never hold a signer.
