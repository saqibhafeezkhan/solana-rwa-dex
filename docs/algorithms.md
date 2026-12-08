# Algorithm Field Guide — Solana RWA DEX

Every algorithm that moves money in this protocol, explained with one picture, one
worked example, and the use case it was built for.

The goal is that you can read a single section and come away knowing *what the
algorithm does to a price, a balance, or a proof* — without opening the source.
Numbers are the repository's own defaults and its test-pinned worked examples, so
you can reproduce them.

---

## How to read this guide

| Diagram kind | Means |
| :--- | :--- |
| plain `text` blocks | **State space**: a price line, a bin ladder, a byte layout — something geometric you can count on. |
| `mermaid` blocks | **Flow**: the order of steps, gates, and CPI hops inside a transaction. |

Conventions used throughout:

- **Raw units** everywhere. `1 USDC` at 6 decimals is `1_000_000`. Algorithms never
  see human prices; clients convert at the edge.
- **Q64.64** means a fixed-point number stored as `real_value × 2^64`. The unit is
  `Q64 = 2^64 = 18_446_744_073_709_551_616`.
- `A` is the base token, `B` the quote token. `P` is *B per A*.
- Every division **rounds in the pool's favour**: deposits up, payouts down.

---

## 0. The map — which algorithm lives where

| # | Algorithm | Program | One-line job | Primary use case |
| ---: | :--- | :--- | :--- | :--- |
| 1 | Q64.64 fixed-point + tick transform | `libs/math_core` | Make prices exact without floats | Everything below |
| 2 | Continuous curve + tick walk | `clmm` | Concentrate capital in a price range | Pegged: T-bills, stable FX |
| 3 | Discrete bins | `dlmm` | Zero slippage inside a band | Private credit, structured debt |
| 4 | Dynamic moving bins | `maverick` | Liquidity follows the price | Trending: commodities, NAV tokens |
| 5 | Time slicing + netting | `twamm` | Hide a block order inside time | Institutional block allocation |
| 6 | Resting limit orders | `order_book` | Let a price sit and wait | Discretionary quotes, illiquid RWAs |
| 7 | TWAP accumulator + breaker | `oracle` | Define "the fair price" and halt | Manipulation defence |
| 8 | Merkle inclusion proof | `transfer_hook` | Prove both sides may hold the token | Regulatory transfer restriction |
| 9 | Soulbound attestation | `kyc_gate` | Prove an institution is verified | Pre-trade eligibility |
| 10 | Two-gate escrow release | `settlement` | Delay delivery until signed off | T+1/T+2 clearing (DvP) |
| 11 | Post-swap interception | `hooks` | Redirect output into the escrow | Wiring AMM → clearing |
| 12 | Dynamic TLV sizing | `rwa_mint` | Build a Token-2022 mint correctly | Asset issuance |

Read in that order. §1 is the lens for §2–§5; §7–§11 are the rails that wrap any
of the execution venues.

---

## 1. Q64.64 fixed point — the spine

**Problem.** The BPF runtime has no floating point, and an AMM that rounds prices
to integers is exploitable in the last digits. Every price, rate and accumulator
is therefore an integer that represents a fraction.

```text
   stored integer                real value
   ──────────────                ──────────
   2^64                     =    1.0
   2^63                     =    0.5
   3 × 2^63                 =    1.5
   1_000_000 × 2^64         =    1_000_000.0 (a raw token amount)

   real → stored:  stored = real × 2^64          (shift left 64)
   stored → real:  real   = stored / 2^64        (shift right 64)
   multiply:       (a × b) / 2^64                (a u128 product, needs 256-bit room)
```

**Why it matters for reading the rest.** Every formula below that shows `>> 64`
or `× 2^64` is a decimal point moving, not a scaling decision. When you see

```text
out = in_A × 2^64 / P_raw
```

read it as `out = in_A / (P_raw / 2^64)` — i.e. divide by the real price.

**Tick transform.** A CLMM tick `t` is the price `1.0001^t`, and the pool stores
`sqrt(price)`, so a tick step of 1 is a 0.01% price move and a `sqrt` step of
1 is ~0.005%:

```text
S(t) = 1.0001^(t/2) × 2^64        stored sqrt-price (u128)
P(t) = (S(t) / 2^64)^2            true price in B per A
```

`sqrt_price_at_tick` and `tick_at_sqrt_price` are exact inverses across the whole
usable range `[-443_636, +443_636]` (a price ratio of roughly `2^±64`).

> **Trap for learners:** a "50 bps deviation" measured on **sqrt-price** is about
> **100 bps** on true price (for small moves). The oracle's threshold is a
> sqrt-price threshold — see §7.

---

## 2. CLMM — continuous curve inside tick ranges

**Problem.** A constant-product pool spreads liquidity over `[0, ∞)`. A tokenized
T-bill that never leaves `$0.999–$1.001` only ever uses a sliver of that, so
almost all LP capital sits idle.

**The idea.** Let each LP choose the range `[lower_tick, upper_tick]` where their
capital is allowed to work. The pool keeps **one** global price; a position earns
fees only while that price is inside its range.

```text
 tick    -1200        -600          0          +600
 price   0.8869      0.9418       1.0000      1.0618
           │            │            │            │
           │◀─ pos B ──▶│◀──────── pos A ────────▶│
           │            │        L = 5,000,000    │
           │            │            ▲            │
           │            │          spot           │
           └────────────┴────────────┴────────────┘
                        ▲
              swap selling A walks this way →
              (price falls, crosses -600 first)
```

Within a range, the deposit splits between the two tokens depending on where spot
sits, and converges to a single token at the edges:

```text
 S ≤ S_l  (below range)  →  100% A   (waiting to buy B as price rises)
 S ≥ S_u  (above range)  →  100% B   (already sold into B)
 inside                  →  a mix that shifts with the price
```

This is why a range order behaves like a limit order: put a position entirely
below spot and you are bidding; entirely above and you are offering.

### The swap walk (the part that is easy to get wrong)

A swap cannot loop over all ticks — it would run out of compute. Instead the
**caller supplies the ticks that may be crossed**, and the program validates them
against the pool's **tick bitmap**.

```mermaid
flowchart TD
    A["swap: sell 1,000,000 A, supply tick -600"] --> B["step 1: trade within active L<br/>toward S(-600)"]
    B --> C{"reached S(-600)?"}
    C -->|"no: input exhausted"| Z["settle at last reachable price<br/>(partial fill, no revert)"]
    C -->|"yes"| D["cross tick -600:<br/>flip fee_growth_outside<br/>L += liquidity_net"]
    D --> E{"L > 0 and input left?"}
    E -->|"no"| Z
    E -->|"yes"| F{"next tick supplied<br/>and matches bitmap?"}
    F -->|"no"| Z
    F -->|"yes"| B
```

The bitmap check is the security-critical bit: `L` is the one piece of pool state a
trader cannot recompute, so skipping a tick would leave every later quote priced
against the wrong active set. A supplied tick that is not the *very next*
initialised tick fails the walk.

### Fee accounting

The fee is charged on the input each step **actually consumed**, not on the whole
offered amount:

```text
fee = ceil(in_consumed × f / (1_000_000 − f))        f in pips (1e6 denominator)
```

That keeps the identity `in_consumed + fee ≤ offered` true, which is what lets a
walk stop early and hand the rest of the trader's tokens back unspent.

Fees are then credited per unit of active liquidity, Uniswap-v3 style:

```text
fee_growth_global += fee × 2^64 / L_active

position fees = L_position × (growth_inside_now − growth_inside_snapshot) / 2^64
growth_inside = global − below(lower_tick) − above(upper_tick)
```

A position claims by multiplying its own `L` by how much growth passed it — no
per-position iteration, no fee dust.

### Worked example — crossing one tick

Pool at tick 0, `f = 3_000` pips (0.3%), `L = 5_000_000` on `[-600, +600]`, plus a
second position on `[-1_200, -600]`. A trader sells **1,000,000 raw A** and
supplies tick `[-600]`.

| Step | Value |
| :--- | :--- |
| Input needed to reach `S(-600)` | ≈ 152,265 net |
| Fee on that input | `ceil(152,265 × 3,000 / 997,000)` = **459** |
| Consumed so far | 152,265 + 459 = **152,724** |
| Output at `S(-600)` | `≈ 147,771 B` |
| Cross `-600` | `L ← 5,000,000 − 5,000,000 = 0` |
| Walk | stops — no liquidity left, even though 847,276 A was offered |
| **Settled** | pool pulls **152,724 A**, pays **≈147,771 B** |

The trader keeps the other 847,276 A. That is a *partial fill*, and it is the
designed way to cap price travel.

### Use cases

| Use it when | Avoid it when |
| :--- | :--- |
| The asset is pegged or highly correlated (T-bills vs USDC, EUR/USD stable pairs) — 0.999→1.001 gives ≈1,000× the fee density of a full-range pool | The price genuinely trends far, so ranges go out of range and stop earning |
| You want a synthetic limit order (range entirely above or below spot) | You cannot afford to monitor and re-range actively |
| You can supply the tick walk yourself (client, bot, or router) | The trade must be one-shot with no account list |

Repository: `programs/clmm/README.md` (§Mathematical Model has the full walk).

---

## 3. DLMM — discrete bins, zero slippage inside a bin

**Problem.** A continuous curve pays you slightly worse the larger your trade. An
institution quoting a private-credit tranche wants an *exact* rate for a size, not
a curve.

**The idea.** Chop the price line into **bins**, each with one fixed exchange rate
and its own reserves. A trade fills at the bin's rate until that bin runs out of
the token being paid out, then steps to the next bin.

```text
 before                           after selling 1,500 A
 bin     69          70           bin     69          70
 price 1.071432    1.071540       A res 2,078        422
 A res  1,000         0           B res     0        607
 B res  1,000     1,000           active bin → 70

 sell 1,500 A
   ├─ fee 6 A credited to bin 69 (its LPs)
   ├─ bin 69: holds 1,000 B → pays 1,000 B, takes ceil(1000×1.071432)=1,072 A,
   │          bin drained to (2,078 A, 0 B), 422 A left over
   └─ bin 70: floor(422 / 1.071540) = 393 B, has it → trade done
              active bin becomes 70
   total: 1,500 A in, 1,393 B out  (1,000 + 393)
```

Note what "zero slippage" means precisely: **inside one bin**, price is constant.
Crossing a bin is a discrete step. A trade that spans three bins pays three fixed
rates — the average is worse than the best bin, but there is no continuous drift.

### Bin indexing (negative numbers are the subtle part)

Bins tile the whole number line, and bin `-1` belongs to **array -1**, not array 0.
Euclidean division is what makes that true:

```text
 index  = floor(bin_id / 70)      Euclidean floor, rounds toward −∞
 offset = bin_id mod 70           always 0..69

 bin 0   → array  0, offset  0
 bin 69  → array  0, offset 69
 bin 70  → array  1, offset  0
 bin -1  → array -1, offset 69     ← the last slot of the previous array
 bin -70 → array -1, offset  0
```

A peg band *below* parity (e.g. an asset trading at 0.98) is therefore cheap to
host: it lives in array `-1`/`-2`, not in a stretched positive range.

### Dynamic fee

```text
fee_bps = base_fee_bps + base_fee_bps × utilization / 100

 balanced bin (both reserves > 0)  → utilization 50  → base 30 → 45 bps
 one-sided bin (one reserve = 0)   → utilization 90  → base 30 → 57 bps
```

The surcharge shows up exactly when a bin has been drained on one side — i.e.
right after aggressive flow — which is when LPs most need compensating.

### Use cases

| Use it when | Avoid it when |
| :--- | :--- |
| You want a quoted exact rate for a size (private credit, structured debt, high-yield tranches) | The asset gapping across many bins at once (each step is a new rate) |
| You are harvesting volatile flow: the 50→90% utilization surcharge pays LPs during churn | You need sub-basis-point price continuity (that is CLMM's job) |
| You want cheap tight bands around/below parity | You cannot pass bin-array accounts in walk order |

Repository: `programs/dlmm/README.md` (§Worked example crosses an array boundary).

---

## 4. Maverick — bins that follow the price

**Problem.** In DLMM, a bin that the price walks away from sits dormant until
someone withdraws and re-deposits. For an asset with a steady drift (a NAV token
that accrues yield, a commodity in an uptrend) that dormancy is permanent loss of
fee income.

**The idea.** Give each bin a **kind** and let out-of-range liquidity *migrate*
toward the price, permissionlessly, without trading.

```text
 kind     moves when                              analogue
 ────     ─────────                               ────────
 Static   never                                   a fixed limit order
 Right    price climbs above the bin              trailing ask
 Left     price falls below the bin               trailing bid
 Both     either direction                        a market-making band
```

A move is a **merge**: the source bin's reserves are re-priced at the
destination's price and converted into destination shares.

```text
 moved_value = value(source reserves, at destination price)
 minted      = moved_value × dest_supply / dest_value     (or = moved_value if dest empty)
 share_ratio = minted × 2^64 / source_supply              (Q64.64, stored on the source bin)
```

The destination's value-per-share is unchanged by construction:

```text
 (V + moved_value) / (S + moved_value × S / V) = V / S
```

so existing LPs are not diluted, and the moved bin's LPs now hold `share_ratio`
destination shares per share — the same value, at a better location.

### Moves chain, and withdrawal walks the chain

```text
  deposited            hop 1                  hop 2                 withdraw
  ────────             ─────                  ─────                 ────────
  bin 0    ──move──▶   bin 5     ──move──▶    bin 9  ◀── active
  1,000 sh   ratio 2×  2,000 sh   ratio 0.5×  1,000 terminal sh
                                                    │
  position account still says bin_id = 0 ───────────┘
  remove_liquidity() walks 0 → 5 → 9 every call
```

The position's `bin_id` never changes — it records where you deposited. Withdrawal
converts the **whole** position along the chain first, then slices it:

```text
 burn = terminal_shares × shares_requested / position_shares
```

Converting-then-slicing is why partial withdrawals add back up to the whole and a
full withdrawal empties the claim to exactly zero.

### Worked example — a single merge

Pool at parity, `bin_step = 10`, active bin 10 (price ≈ 1.010):

| | Bin 0 (kind `Right`) | Bin 10 (active, kind `Both`) |
| :--- | :--- | :--- |
| Before | 1,000 B, 1,020 Q64 shares | 1,000 A + 1,000 B, 2,010 Q64 shares |
| `move_bins(0, 0, 10)` | reserves 0, supply 1,020, `move_state = {10, ratio}` | 1,000 A + 2,000 B, shares + 1,010 Q64 |
| After | claims nothing locally | value per share unchanged (≈1.0 A/share both before and after) |

### Use cases

| Use it when | Avoid it when |
| :--- | :--- |
| The asset trends directionally (yield-accruing RWA, carbon credits, real-estate equity) and you want liquidity to trail the price without manual rebalancing | You need deterministic fixed quotes (moves change where liquidity sits) |
| You are willing to run (or incentivise) a keeper calling `move_bins` | Nobody will crank: unmoved bins earn nothing |
| You want one position to serve as a trailing bid/ask | The asset oscillates so violently that bins get dragged back and forth |

**Why it is safe without an authority:** a move requires the source to be *out of
range*, only relocates reserves, and mints shares against them. It cannot extract
value, so anyone may call it.

Repository: `programs/maverick/README.md` (§How a move is guarded, §Worked example).

---

## 5. TWAMM — hide a block order inside time

**Problem.** A 36,000-unit block order into a constant-product pool pays for its
own size: the first unit gets the quoted price, the last gets what is left of the
curve, and every sandwich bot in between gets a cut.

**The idea (two ideas, actually).**

1. **Slice over time.** Escrow the whole amount, state a duration, and sell it at
   a constant rate per second.
2. **Net before touching the curve.** If opposing orders have flow in the same
   period, match them against each other at the marginal price. Netted volume pays
   **no fee and no impact** — the AMM is never used.

```text
 t=0                                                  t=3600
  │                                                      │
  │ Order 1: escrows 36,000 A, sells 10 A/s ────────────▶│  36,000 A sold
  │ Order 2: escrows 72,000 B, sells 20 B/s ────────────▶│  72,000 B sold
  │                                                      │
  │  each second, P = 2.0 B/A:                           │
  │    offered_a = 10 A                                  │
  │    offered_b = 20 B  →  in A terms 20/2 = 10 A       │
  │    cross_a = min(10, 10) = 10 A                      │
  │    cross_b = 10 × 2.0  = 20 B                        │
  │    residual to the curve = 0 A, 0 B  ✅ fully netted  │
  ▼                                                      ▼
```

Only the **residual imbalance** reaches the embedded constant-product AMM, once
per period, with the standard 0.30% fee on input.

### Proceeds without per-order bookkeeping

You cannot loop over every order every second. Instead output is credited per
**unit sold**, through two Q64.64 accumulators:

```text
 acc_b_per_a += (cross_b + out_b) / offered_a        B paid per raw A sold
 acc_a_per_b += (cross_a + out_a) / offered_b        A paid per raw B sold

 an order claims:
   sold      = sell_rate × time_live
   proceeds  = sold × (acc_now − acc_snapshot) >> 64
```

An order snapshots the accumulator at creation, so it earns exactly the periods it
was live for and **nothing** that happened before it existed. One addition per side
per period, no matter how many orders are open.

### The order list is expiry-sorted

Orders form a linked list sorted by expiry, and every instruction that advances
time walks it from the pool's cached head:

```mermaid
flowchart LR
    H["pool.order_head<br/>expiry 100"] --> O1["order<br/>expiry 100"]
    O1 --> O2["order<br/>expiry 200"]
    O2 --> O3["order<br/>expiry 350"]
    O3 --> N["null"]
    X["expired order at head"] -.->|"must be supplied<br/>(MissingExpiredOrder)"| H
```

Two rules make it trustworthy:

- An **expired order at the head must be supplied**, or the walk fails. The pool
  refuses to keep selling for an escrow that ran out.
- Each supplied account must be the key the previous one points at. You cannot
  skip, reorder, or over-supply the list.

### Worked example — netting vs a plain swap

Same 36,000 A order, two ways:

```text
 settled alone through the curve   69,296 B    →  1.9249 B per A   (0.30% fee + impact)
 netted against 72,000 B of flow   72,000 B    →  2.0000 B per A   (no fee, no impact)
                                   ─────────────────────────────
                                   +2,704 B    =  what the offsetting flow is worth
```

Neither curve nor reserves moved: `R_a`/`R_b` stay at 1,000,000 / 2,000,000.

### Use cases

| Use it when | Avoid it when |
| :--- | :--- |
| An institution must move size without signalling it (treasury rebalancing, secondary syndication, block allocation) | You need a fill *now* — there is no public `swap`; the curve is reachable only through order execution |
| There is a reasonable chance of opposing flow — that flow is where the savings come from | Nobody cranks `execute_virtual_orders`: rates and reserves stay at `last_execution_timestamp` |
| You want sandwich resistance by construction (no single moment to front-run) | The order is small relative to 1 unit/second (`RateTooSmall`) |

Repository: `programs/twamm/README.md` (§Worked example: netting two facing orders).

---

## 6. Order book — a price that rests

**Problem.** A curve quotes continuously; an illiquid RWA sometimes just needs
someone to say "I will sell 25 units at 2.50 until Friday."

**The idea.** A maker escrows **one side** into an account only that order can
spend, states a scaled price and an expiry, and any taker fills it whole or in
part.

```text
                        ┌──────────────────────────────┐
    maker ──deposit──▶  │  order PDA's OWN token ATA   │  ← no pooling, ever
                        └──────────────┬───────────────┘
                                       │ release signed by the order PDA
   taker ──counter-leg transfer───────▶│
                                       ▼
                                   taker receives escrow token
```

Per-order escrow is the whole security story: an order can never draw on another
order's balance, and a fill is bounded by its own `remaining_amount`.

### Price scale

`price` = **quote raw units per 1 base raw unit, × 1e9**. Decimals are a client
concern:

```text
 raw_price = human_price × 10^(quote_decimals − base_decimals) × 1e9

 base/quote 6/6,  2.50 per base  →  2_500_000_000
 base/quote 9/6,  2.50 per base  →  2_500_000
 base/quote 6/9,  2.50 per base  →  2_500_000_000_000
```

### Fill legs round in the maker's favour

`fill_order(amount)` always denominates `amount` in the **escrow token**:

| Side | Escrow token | Base leg | Quote leg |
| :--- | :--- | :--- | :--- |
| `Ask` | base | `amount` | `ceil(amount × price / 1e9)` ← quote rounded **up** |
| `Bid` | quote | `floor(amount × 1e9 / price)` ← base rounded **down** | `amount` |

A leg that rounds to zero rejects the fill (`ZeroFillLeg`) rather than giving value
away. `max_counter_amount` is a *bound*, not a negotiation — the program computes
the leg from the maker's price.

```text
 Ask example: 10 tokens at 2.50 (6-decimal)
   quote = ceil(10_000_000 × 2_500_000_000 / 1e9) = 25_000_000   → 25.00 paid
   remaining 25 → 15 tokens

 Bid example: taker fills 20.00 quote at 2.00
   base  = floor(20_000_000 × 1e9 / 2_000_000_000) = 10_000_000   → 10 tokens delivered
```

### Ordering of effects (CEI)

A fill writes its state **first**, then moves tokens:

```mermaid
sequenceDiagram
    autonumber
    actor Taker
    participant OB as order_book
    participant KYC as kyc_gate
    participant Token as SPL Token / Token-2022
    participant Hooks as hooks

    Taker->>OB: fill_order(amount, max_counter, trade_id)
    OB->>KYC: verify_kyc(taker)  [if gated]
    Note over OB: write remaining_amount + filled, then exit()  ← CEI
    OB->>Token: transfer counter-leg (taker → maker ATA | custody ATA)
    opt settlement rail on
        OB->>Hooks: after_swap(trade_id, slots, received)
        Note over Hooks: beneficiary = the MAKER
    end
    OB->>Token: transfer escrow → taker (order PDA signs)
```

Writing and `exit`ing state before the external calls is what stops a transfer
hook from re-entering against a stale `remaining_amount`.

### Use cases

| Use it when | Avoid it when |
| :--- | :--- |
| The right price is discretionary and should sit on the book (illiquid RWA, block quote, OTC-style flow) | You need a continuous two-sided quote (that is an AMM) |
| You want partial fills at a maker-set price with maker-favourable rounding | You need multi-order matching/sweeping — **there is no matching engine**: one instruction fills one order |
| You want T+N clearing on the counter-leg (the maker becomes the settlement beneficiary) | The maker may vanish mid-order — until expiry only they can cancel, though `close_expired_order` lets anyone clean up afterwards |

Repository: `programs/order_book/README.md` (§Price & amount model, §Lifecycle).

---

## 7. TWAP oracle + circuit breaker — what "fair" means

**Problem.** "Is this price manipulated?" needs a definition that a flash loan
cannot satisfy. A spot price is one trade away from anything.

**The idea.** Write down a price periodically, and integrate it. The integral of
price over time divided by elapsed time *is* the time-weighted average — no
floating point, no history replay.

```text
 cumulative (price × seconds)
   ▲
 6 │                              ╱  slope = S_newest, extrapolated to now
 4 │                    ┌────────╱
 2 │        ┌───────────┘
 0 └────────┴───────┴───────┴────────────▶ t
            1       2       3       4
            │                       │
            t₀ (interpolated)       now
```

```text
 each observation:   cumulative += S_last × (t − t_last)
 window [t₀, now]:   TWAP = (cumulative_now − cumulative_t₀) / (now − t₀)

 t₀ between two observations a < b:
   cumulative_t₀ = cumulative_a + (cumulative_b − cumulative_a) × (t₀ − t_a) / (t_b − t_a)
```

Buffer is a **100-observation ring**. A window the buffer cannot reach back to
returns `None` — it does not guess.

### Worked example — the flash loan that fails

```text
 t   S      cumulative
 ─   ─      ──────────
 0   0      0            genesis price unknown, nothing accrues
 1   2.0    0
 2   2.0    2.0          += 2.0 × 1
 3   2.0    4.0

 TWAP over last 2s at t=3:  (4.0 − 0) / 2 = 2.0   ✔

 now a flash loan pumps spot to S = 4.0 at t = 4:
   cumulative_now = 4.0 + 2.0 × 1 = 6.0
   TWAP = (6.0 − 0) / 3 = 2.0            ← barely moved
   deviation = |4.0 − 2.0| × 10,000 / 2.0 = 10,000 bps = 100%
```

### Two instructions, two behaviours

```mermaid
flowchart TD
    P["pool about to swap / execute"] --> CD["check_deviation(spot)<br/>signed by the pool PDA"]
    CD --> D{"deviation > max_deviation_bps?"}
    D -->|"no"| GO["swap proceeds"]
    D -->|"yes"| REV["PriceDeviationExceeded → whole tx reverts<br/>(a reverted write cannot persist a pause)"]

    K["anyone: trip_breaker(spot)"] --> D2{"deviation > threshold?"}
    D2 -->|"yes"| LATCH["is_paused = true, instruction SUCCEEDS<br/>pause survives the tx"]
    D2 -->|"no"| ERR["PriceWithinThreshold (keeper cannot pause a sane pool)"]
    LATCH --> UN["only owner calls unpause_pool"]
```

That asymmetry is deliberate: `check_deviation` **reverts** the trade (its own
writes would be discarded anyway), while `trip_breaker` **succeeds** so the latch
persists.

### Use cases

| Use it when | Avoid it when |
| :--- | :--- |
| Every pool that wants manipulation resistance — wire it at `initialize_pool` | The market has no honest price history yet: an uncovered window returns `None` and the guard is a no-op |
| You want a permissionless kill switch anyone can pay for | You expect a keeper to *set* prices — it cannot; `record_observation` requires the pool PDA signature |
| You need the same definition of "fair" across all four AMMs | You need a threshold in true-price terms — remember sqrt-price bps ≈ half |

**Wiring note:** an enabled oracle rail with its program account missing fails with
`Unknown program`, not a skipped check. Disabled rails must be passed as the
program's own ID (the repo's "unused here" sentinel).

Repository: `programs/oracle/README.md` (§Circuit breaker, §Worked example).

---

## 8. Transfer hook — prove both sides may hold it

**Problem.** A regulated token must be untransferable to a non-verified wallet —
through *every* interface: wallet transfer, DEX swap, OTC, escrow release. Wrapping
the token leaves a hole; the restriction has to live in the token program.

**The idea.** Token-2022's transfer-hook extension lets the mint name a program
that runs on every transfer. Ours verifies **two** Merkle inclusion proofs — the
source owner *and* the destination owner — against one 32-byte root.

```text
                    root  (32 bytes, in the hook Config)
                  ╱                                   ╲
        H(0x01, A‖B)                              H(0x01, C‖D)
        ╱          ╲                              ╱          ╲
   leaf A        leaf B                      leaf C       leaf D
 H(0x00‖A)    H(0x00‖B)                  H(0x00‖C)    H(0x00‖D)

 a transfer  X ──▶ Y  must supply:
   proof(X)  and  proof(Y)          ← both sides, every time
```

Two details make it sound:

```text
 leaf   = H(0x00 ‖ pubkey)          domain separation (RFC 6962)
 node   = H(0x01 ‖ min(a,b) ‖ max(a,b))   position-sorted → no second-preimage tricks
```

Checking **both** sides is what stops a delisted institution from dumping its
position onto an unsuspecting counterparty — a destination-only or source-only
check leaves an obvious exit.

### Why proofs live in PDAs

Token-2022 builds the hook's instruction data itself and forwards nothing from the
original transfer, so the hook cannot receive a proof as instruction data. Each
institution's path is instead stored in its own `WhitelistEntry` PDA (~0.0048 SOL
rent-exempt, refunded on delisting), and the hook reads the two entries it is
handed. Rotating the whitelist is **one write** to the root.

```mermaid
sequenceDiagram
    autonumber
    participant TP as SPL Token-2022
    participant TH as transfer_hook
    participant Root as Config (merkle_root)

    Note over TP: transfer_checked(source, dest, amount)
    TP->>TH: execute (hook accounts from ExtraAccountMetaList)
    TH->>Root: read merkle_root
    TH->>TH: verify proof for source owner
    TH->>TH: verify proof for destination owner
    alt either proof fails
        TH-->>TP: error → transfer reverts
    else both valid
        TH-->>TP: ok
        TP->>TP: move tokens
    end
```

> **Operational gotchas learners hit:**
> 1. A **hook-gated pool needs its own pool PDA whitelisted**, because the hook
>    checks both sides and the pool PDA owns the vaults.
> 2. Every caller must **append the hook accounts** to its own instruction — the
>    programs forward them, but the client has to resolve them from the mint's
>    `ExtraAccountMetaList` (`hookAccountsForTransfers` in the web client).
> 3. A settlement escrow's *source* side is always the fixed `escrow_authority`
>    PDA, not the taker — see §10.

### Use cases

| Use it when | Avoid it when |
| :--- | :--- |
| The asset is legally transfer-restricted (accredited investors only, sanctions screening, jurisdictional limits) | You need per-transfer logic that depends on the amount or the venue — the hook sees neither |
| You want a single on-chain commitment rather than a mutable allowlist | Your user base changes so fast that root rotations (and the rent for entries) dominate ops |
| You want the restriction to survive every interface automatically | You cannot make clients append hook accounts |

Repository: `programs/transfer_hook/README.md`; proofs are test-pinned in
`tests/e2e/tests/transfer_hook.rs` and `tests/ts/rwa-dex.ts`.

---

## 9. KYC gate — a credential that cannot be sold

**Problem.** Whitelisting is a *transfer* restriction. Trading eligibility is a
*different* question: is this counterparty verified **before** the swap happens?

**The idea.** Mint exactly one soulbound token to each verified institution, and
have every venue CPI into `verify_kyc` before doing anything.

```text
   kyc_gate authority                     institution
        │                                     │
        │ issue_kyc                           │
        ▼                                     ▼
   ┌─────────────────────────────────────────────────┐
   │  KYC mint (PDA [b"kyc-mint"])                   │
   │  Token-2022 + NonTransferable  ← cannot be sold │
   │  PermanentDelegate = KycConfig → can be burned  │
   └─────────────────────────────────────────────────┘
        │                                     │
        │ revoke_kyc (burn, no holder consent)│
        ▼                                     ▼
     revoked                            1 token, forever

   before ANY swap / order / deposit:
   venue ──CPI verify_kyc(user, user_kyc_ata)──▶ kyc_gate ──▶ ok | NoKyc
```

The `NonTransferable` extension is enforced by the **SPL runtime**, not by our
code — there is no path to loan, sell, or duplicate the credential. And because
the mint's `PermanentDelegate` is the config PDA, revocation needs no cooperation
from the holder when AML monitoring fails.

### Use cases

| Use it when | Avoid it when |
| :--- | :--- |
| Trading eligibility must be checked pre-trade (accreditation, sanctions, jurisdiction) | You only need transfer restriction — that is §8 |
| You want a revocable, non-marketable credential | You need graded tiers/limits — the credential is binary (present or not) |
| You want one check shared by all venues and the book | The pool was created without `kyc_config`: rails are opt-in per pool, so it runs ungated |

**Remember:** KYC gating is **per-pool at initialisation**. A pool created with
`kyc_config = Pubkey::default()` is ungated forever.

Repository: `programs/kyc_gate/README.md`.

---

## 10. Settlement — two independent gates before delivery

**Problem.** Real-world assets do not settle at the swap. The output must be held
until a regulated Transfer Agent has checked tax/regulatory details, exactly like
T+1/T+2 delivery-versus-payment.

**The idea.** The swap output goes into a per-trade escrow, and release requires
**both** a time gate and a cryptographic one. Either alone is inert.

```mermaid
stateDiagram-v2
    [*] --> Pending: hooks::initiate_settlement<br/>(output swept into escrow)
    Pending --> Settled: settle(sig)<br/>[slot ≥ settlement_slot AND agent sig valid]
    Pending --> Cancelled: cancel_settlement<br/>(config authority, compliance exit)
    Pending --> Expired: refund_expired<br/>[slot ≥ expiry_slot, permissionless]
    Settled --> [*]: close_settlement (rent back)
    Cancelled --> [*]: close_settlement
    Expired --> [*]: close_settlement
```

```text
 gate 1  TIME      settlement_slot ≤ Clock::slot < expiry_slot
                   expiry = settlement_slot + 216_000 slots (~1 day at 400ms)

 gate 2  SIGNATURE Recovery of the Transfer Agent's secp256k1 key
                   over keccak256(trade_id ‖ taker ‖ mint ‖ amount)
                   and the recovered key == config.transfer_agent_secp256k1
                   (or the [b"agent", mint] override, if passed)

 both  →  release to the taker.   Neither alone releases anything.
```

### The signed message is exactly 80 bytes

```text
 trade_id   u64 LE     8 bytes
 taker      Pubkey    32 bytes
 token_mint Pubkey    32 bytes
 amount     u64 LE     8 bytes
 ─────────────────────────────
 preimage             80 bytes   →  message = keccak256(preimage)
```

All four fields are read **from the vault**, never from instruction arguments, so a
signature cannot be replayed on another trade, taker, mint, or amount. Two signing
caveats:

- **Not** Ethereum's `personal_sign` / `eth_sign` prefix — hash the raw
  concatenation.
- Only **low-s** signatures are accepted (`is_low_s`); the `(s, n−s)` twin is
  rejected so each authorization has exactly one wire form in audit logs.

### Worked flow — where the tokens actually go

```mermaid
sequenceDiagram
    autonumber
    actor Trader
    participant AMM as clmm / dlmm / maverick / twamm
    participant Cust as hook_authority custody ATA
    participant Hooks as hooks
    participant Settle as settlement
    actor TA as Transfer Agent

    Trader->>AMM: swap(...)
    AMM->>Cust: pay output (not to the trader)
    AMM->>Hooks: after_swap(trade_id, settlement_slots, amount)
    Hooks->>Settle: initiate_settlement(trade_id, taker, mint, amount)
    Settle->>Settle: escrow PDA [b"escrow", trade_id]<br/>owner = [b"escrow_authority"]
    Note over Trader,TA: time passes (T+N)
    TA->>TA: sign keccak256(trade_id‖taker‖mint‖amount)
    Trader->>Settle: settle(sig, recovery_id)   ← permissionless, no signer needed
    Settle->>Trader: escrow → taker  [escrow_authority signs]
```

### Why the escrow authority is fixed

Every escrow account is owned by one deterministic `[b"escrow_authority"]` PDA
rather than the taker. That means **one whitelist entry** covers every trade —
otherwise each new taker would need its own entry before the escrow could move.

The cost of that choice is a real, documented gap: for a hook-gated mint, an escrow
release is approved by the **escrow authority's** whitelist entry, not the taker's
KYC grade. A transfer whose *recipient* is non-whitelisted still fails, but the
source side is always that one PDA.

### Use cases

| Use it when | Avoid it when |
| :--- | :--- |
| Delivery must wait for compliance sign-off (regulated RWA, DvP, tax reporting) | The asset needs instant finality — proceeds are locked for T+N |
| You want an auditable, single-use authorization per trade | You cannot operate an HSM-backed secp256k1 signing service |
| You need a compliance exit (`cancel_settlement`) and a hard deadline (`refund_expired`) | You need a **per-trade** expiry window — the horizon is program-wide (`set_expiry_window`, default 216,000 slots) and fixed for a trade once its vault exists |

Repository: `programs/settlement/README.md`.

---

## 11. Post-swap hook — one place where T+N is wired

**Problem.** Four AMMs plus an order book all need to route proceeds into escrow.
If each did it itself, the unlock-slot rule and account pinning would exist in five
places and drift.

**The idea.** The venue never calls `settlement` directly. It pays the custody ATA
and calls `hooks::after_swap`, which does the escrow hop.

```text
   venue (clmm | dlmm | maverick | twamm | order_book)
      │  1. output  ──▶  hook_authority custody ATA
      │  2. CPI
      ▼
   hooks::after_swap(trade_id, settlement_slots, amount)
      │  unlocks at  Clock::slot + settlement_slots
      ▼
   settlement::initiate_settlement  ──▶  escrow [b"escrow", trade_id]
```

Two independent rails, both **fixed at pool creation** and both using the
"program ID means off" sentinel:

| Rail field | Enables | If off |
| :--- | :--- | :--- |
| `kyc_config` | pre-trade `verify_kyc` | pool trades ungated |
| `oracle_state` + `max_deviation_bps` | TWAP breaker | no price guard |
| `hooks_authority` + `settlement_slots` | T+N routing | proceeds paid directly |

`hooks_authority` and `settlement_slots` must be set **together**
(`InvalidSettlementSlots`), and the custody account is pinned by derivation, not by
address — `InvalidCustodyAccount` otherwise.

### Use cases

| Use it when | Avoid it when |
| :--- | :--- |
| You want the same clearing behaviour across every venue | You want instant settlement (leave the rail off) |
| You need one place to reason about unlock slots and account pinning | You need per-pool custody namespacing — today the authority is one global PDA |

Repository: `programs/hooks/README.md`, `docs/architecture.md` §4.6.

---

## 12. `rwa_mint` — dynamic Token-2022 sizing

**Problem.** A legacy SPL mint is 82 bytes. A Token-2022 mint with four extensions
plus embedded metadata is a *computed* size with a strict initialisation order, and
getting either wrong produces an unusable mint.

```text
 mint account bytes
 ┌──────────────┬───────────────────────────────────────────────┬────────────┐
 │ base mint    │ TLV extension block                           │ metadata   │
 │              │ ┌────────────┬────────────┬─────────┬───────┐ │ (pointer)  │
 │              │ │TransferHook│MetadataPtr │PermDel  │FeeCfg │ │ name/sym/  │
 │              │ └────────────┴────────────┴─────────┴───────┘ │ uri        │
 └──────────────┴───────────────────────────────────────────────┴────────────┘
   space L = 166 + Σ (4 + |extension|) + TokenMetadata::tlv_size_of(metadata)
```

Initialisation order is not optional:

```text
 1. create_account (rent-exempt, sized L)
 2. initialise extensions FIRST:  TransferHook → MetadataPointer → PermanentDelegate → TransferFeeConfig
 3. initialise_mint2 (base mint last)
 4. write TokenMetadata through the pointer (ISIN / CUSIP / NAV docs)
```

Step 2 before step 3 is what makes the extension block coherent; reversing it
leaves a mint the runtime will not honour. The **permanent delegate** is the
regulatory seizure/recovery key — a power that must sit behind a multisig. The
hook and metadata authorities are not issuer keys: they are the per-mint
`[b"rwa-authority", mint]` PDA, and a hook change goes through a timelocked,
upgrade-authority-gated proposal while metadata has no update instruction.

### Use cases

| Use it when | Avoid it when |
| :--- | :--- |
| Issuing a new RWA (treasury, private credit, real estate, carbon) with compliance built in | The asset already exists — this is a factory, not a migration tool |
| You want fee + hook + metadata + delegate configured atomically | You need a legacy SPL mint (use plain SPL Token) |

Repository: `programs/rwa_mint/README.md`.

---

## 13. Choosing a venue — one decision tree

```mermaid
flowchart TD
    START["I need to trade / quote an RWA"] --> Q1{"Is the right price<br/>discretionary and should rest?"}
    Q1 -->|"yes"| OB["order_book<br/>resting limit order, partial fills"]
    Q1 -->|"no"| Q2{"Is the order large enough<br/>to move the market?"}
    Q2 -->|"yes"| TW["twamm<br/>slice over time, net opposing flow"]
    Q2 -->|"no"| Q3{"Does the price<br/>trend and stay away?"}
    Q3 -->|"yes"| MAV["maverick<br/>bins that follow the price"]
    Q3 -->|"no"| Q4{"Must each size get<br/>one exact rate?"}
    Q4 -->|"yes"| DL["dlmm<br/>discrete bins, zero slippage in-bin"]
    Q4 -->|"no"| Q5{"Pegged or<br/>tightly correlated?"}
    Q5 -->|"yes"| CL["clmm<br/>concentrated range, max fee density"]
    Q5 -->|"no"| DL

    CL --> RAILS["then wrap with the rails you need"]
    DL --> RAILS
    MAV --> RAILS
    TW --> RAILS
    OB --> RAILS
    RAILS --> R1["kyc_gate — pre-trade eligibility"]
    RAILS --> R2["oracle — deviation guard + kill switch"]
    RAILS --> R3["hooks → settlement — T+N clearing"]
```

Rule of thumb on the **tradeoff between the four AMMs**:

| | Price continuity | Liquidity mobility | Fee density | Best when |
| :--- | :--- | :--- | :--- | :--- |
| **clmm** | continuous | manual re-range | highest | pegged, actively managed |
| **dlmm** | stepped | manual | high in-bin | exact-rate quoting |
| **maverick** | stepped | automatic (keeper) | moderate | directional drift |
| **twamm** | n/a (no swap) | n/a | lowest on netted flow | block size |

---

## Appendix A — reproduce these numbers

The examples above are the repository's own documented worked examples, and every
property they rely on is asserted by a test (the examples themselves are
illustrative, not fixtures):

```bash
cargo test --workspace            # 209 unit tests across programs + libs
(cd tests/e2e && cargo test)      # 79 end-to-end cases against the built SBF images
```

Per-algorithm properties the suites pin:

| Algorithm | Property asserted |
| :--- | :--- |
| CLMM | `in_consumed + fee ≤ offered` for every input 1..5,000 across 7 fee tiers |
| DLMM | `in_needed(quote_out(x)) ≤ x` for every input 1..5,000; drained bin ends at 0 |
| Maverick | destination value-per-share unchanged by a merge; chain withdrawal sums exactly |
| TWAMM | `k` rises monotonically over 500 two-sided segments; netting leaves reserves untouched; 1,000 slices within 1% of one swap |
| Order book | `fill_legs(Ask, 3, 1_500_000_000) = (3, 5)`; `fill_legs(Bid, 5, 2_000_000_000) = (2, 5)` |
| Oracle | TWAP interpolation/extrapolation, uncovered window returns `None` |
| Settlement | high-s rejected, wrong-key rejected, wrong-slot rejected, refund pinned |

## Appendix B — repo gap check (checked 2026-11-28)

Verified consistent:

- Program IDs match across `Anchor.toml`, `scripts/programs.sh`, the root README
  and `docs/architecture.md` (all 11 programs).
- All 11 programs and both libs have a README; `docs/README.md` indexes every doc.
- Claimed test counts are accurate: 209 unit `#[test]`s outside `tests/e2e`
  (288 total − 79 e2e), and 79 e2e cases.
- No `TODO` / `FIXME` / `unimplemented!` markers anywhere in the tree.

Two documentation defects were found while writing this guide and have since been
fixed:

| # | Where | Issue | Resolution |
| ---: | :--- | :--- | :--- |
| D-1 | `programs/settlement/README.md` (§1, constants table, `settle` flow, pitfalls) + `docs/risk.md` §T+N | Said "signs a **104-byte** preimage", contradicting its own `8 + 32 + 32 + 8` layout. The code builds **80** bytes (`lib.rs`, `settle`). | All five occurrences corrected to 80 bytes; §10 above uses the code's 80. |
| D-2 | `app/web-README.md` | Legacy pointer linked to `./app/web/README.md`, resolving to `app/app/web/README.md` (a dead path from that file's own directory). | Link target changed to `web/README.md`; display text still reads `app/web/README.md`. |

Known gaps that are **documented in `features.md` §10 and still open** — worth
knowing before you rely on a feature:

- `services/indexer`, `services/oracle`, `services/analytics`, `infra` and
  `packages/shared` are **README-only specifications**; no code ships.
- **Events are transitions, not snapshots** — every state change emits a typed
  event (catalog: [`features.md` §5.5](features.md#55-typed-events)), but current
  values still come from account reads.
- **No smart routing / matching engine** — one trade hits one pool or one order.
- **TWAMM exposes no public `swap`** by design.
- **No protocol fee / treasury cut** in any engine or the book.
- Rails are **opt-in per pool**; a pool created without `kyc_config` is ungated.
- `hooks` uses **one global** hook authority (production would namespace per pool).
- Settlement windows are **program-wide, not per trade**: `set_expiry_window`
  rotates the horizon (default 216,000 slots), but an individual trade cannot
  pick its own.
- The `[b"agent", mint]` override still **defaults to optional**; a deployment
  that needs it enforced turns on `set_agent_policy(true)`, and then mints with
  no override cannot settle.
- Release-time KYC is **opt-in**: `set_kyc_policy(true)` makes `settle` and
  `settle_batch` re-read the taker's canonical attestation and fail closed after
  revocation. It is off by default for standalone deployments, so a production
  RWA desk must enable it.
- `order_book` cancellation is maker-only **while an order is live**;
  `close_expired_order` opens the same cleanup to anyone after expiry.
- **No routing/matching engine**, no protocol fee, no public TWAMM `swap` — as
  listed in `features.md` §10.

See also: [`architecture.md`](architecture.md) for topology,
[`trading-strategies.md`](trading-strategies.md) for strategy,
[`features.md`](features.md) §10 for the authoritative gap list.
