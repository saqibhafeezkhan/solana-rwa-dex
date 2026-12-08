# RWA DEX Frontend

This folder contains the Vite + React + TypeScript trading interface for the Solana-based RWA DEX.

## Runtime

This project uses Bun instead of npm for package management and local tooling.

## Commands

```bash
bun install
bun run dev
bun run build
bun run preview
bun test
bun run knip
bun run fallow
bun run doctor
```

`bun test` runs the unit suite in `tests/`. `bun run build` typechecks the app
(`tsconfig.app.json`), the scripts, the tests and `examples/pdas.ts`
(`tsconfig.node.json`) before bundling.

`bun run knip` reports unused files, exports and dependencies across the app and
the SDK workspace. `knip.json` holds the single deliberate exception: `buffer`,
which `src/main.tsx` installs as the browser polyfill that web3.js v1 needs while
knip classifies it as a Node builtin.

`bun run fallow` (Fallow) and `bun run doctor` (React Doctor) are the second
opinion: Fallow reads the import graph for unused code, cycles and dependency
hygiene across the app and the SDK, React Doctor runs React-specific checks over
`src/`. Fallow's `unused-class-member` rule is off in `.fallowrc.json`: the three
classes it flags (`BorshWriter`, `Reader`, `RwaDexClient`) are the SDK's published
API, so their members have no in-repo consumers by design.

Eight React Doctor rules are switched off in `doctor.config.json` because they
are deliberate here: per-protocol page components are large and branchy by
design, their panel JSX repeats, table rows and Merkle proof nodes are positional
(index keys are correct), the localnet scripts must send transactions one at a
time, and the mobile nav drawer is a CSS-anchored overlay rather than a modal
`<dialog>`. Everything else — state and effect correctness, context memoization,
accessibility — is fixed rather than ignored.

## Git hooks

`bun install` also installs the repository's git hooks, because the `prepare`
script runs `lefthook install && bun run fix:hooks`. [`lefthook.yml`](../../lefthook.yml)
at the repository root runs commitlint on every commit message, so messages must
follow [Conventional Commits](https://www.conventionalcommits.org/) —
`feat(web): …`, `fix(web): …`, `chore: …`.

`bun run fix:hooks` (`scripts/fix-git-hooks.ts`) rewrites the generated hooks to
quote the path they probe for the lefthook binary. lefthook's stock hook leaves
it unquoted, which breaks in a checkout whose path contains a space: the hook
fails to find the binary, skips commitlint, and still exits 0. The script is
idempotent, and `prepare` always runs it after `lefthook install`; if you run
`lefthook install` by hand, re-run `bun run fix:hooks` afterwards.

The `pre-commit` stage scans the staged diff for secrets with
[gitleaks](https://github.com/gitleaks/gitleaks) (`scripts/gitleaks-staged.sh` at
the repository root). Run `bash scripts/install-gitleaks.sh` once to install the
pinned release into `.tools/`; without it the hook warns and lets the commit
through.

Bypass both checks for one commit with `LEFTHOOK=0 git commit …` or
`git commit --no-verify`. Nothing in CI validates commit messages or scans for
secrets, so these hooks are the only gate.

## Trying it against real state (localnet)

One command builds and deploys all eleven programs to a local validator and seeds
it with everything the pages read — two SPL mints, the KYC gate with an issued
attestation, the whitelist root, the settlement config and escrow, and all four
AMM pools with liquidity — then trades a swap through the app's own instruction
builders as a self-check:

```bash
bun run bootstrap:localnet                       # build + deploy + seed
bun run bootstrap:localnet -- --user <pubkey>    # fund/KYC a browser wallet too
bun run bootstrap:localnet -- --rails oracle,kyc # wire the KYC rail into the pools
bun run bootstrap:localnet -- --skip-deploy      # re-seed only

bun run smoke:localnet                           # verify seeded state through the SDK
bun run smoke:localnet -- --dry-run              # reads + simulate only, no send
```

The smoke test deploys and seeds nothing. It checks that all eleven programs are
executable, decodes the seeded mints, KYC attestation, whitelist root,
settlement config and all four pools through `@rwa-dex/sdk`, simulates a CLMM
swap, and then sends one — asserting either the direct payout or the T+N vault
`hooks::after_swap` created. It exits non-zero if any check fails.

The deploy half is `../../scripts/deploy-localnet.sh`; the seed half is
`scripts/seed-localnet.ts`, which uses `@rwa-dex/sdk` (the same builders, PDAs and
decoders the browser uses) and is safe to re-run — existing accounts are skipped
and the mint keypairs are remembered in `../../.anchor/seed-localnet.json`.

Then `bun run dev`, connect the wallet it printed (localnet), and paste the two
mints it printed into the Orders / CLMM / DLMM / Maverick / TWAMM pages. The manifest with
every address it created is written to `../../.anchor/seed-localnet.manifest.json`.

Note: build with `./scripts/build-programs.sh`, not `anchor build`. The script
generates the IDLs and then rebuilds the images for SBPF **v1**; a bare
`anchor build` emits v0 images, which the Agave 3.1.10 toolchain this repo pins
rejects (`Failed to parse ELF file: invalid file header`), and it aborts outright
when a `target/deploy/*-keypair.json` does not match its `declare_id!`. Override
with `SBF_ARCH` only when a cluster's loader needs a different arch.

## Stack

- Vite
- React
- TypeScript
- Bun
- Solana wallet integration (Phantom / Backpack via injection)
- Institutional trading console for every program in the workspace

## TypeScript SDK

`sdk/` is a self-contained npm package (`@rwa-dex/sdk`): program IDs, PDAs,
instruction builders, account decoders, Merkle helpers and account listings,
plus an `RwaDexClient` with one module per program (`clmm`, `dlmm`, `maverick`,
`twamm`, `orders`, `settlement`, `kyc`, `rwa`, `hooks`, `oracle`) whose actions
sign, send and confirm for you.

```bash
bun run build:sdk     # sdk/dist/index.js (ESM) + sdk/dist/types (declarations)
```

The app consumes it by package name: `sdk` is a Bun workspace and
`@rwa-dex/sdk` is a `workspace:*` dependency, so every import resolves to the
built package (`dist/index.js`, types from `dist/types`). `bun run dev` and
`bun run build` build the SDK first; run `bun run build:sdk` after editing it.
See [`sdk/README.md`](sdk/README.md) for the API and publishing notes.

## Example playbooks

`examples/` contains step-by-step UI playbooks: six asset-class walkthroughs (a
NAV-bearing fund share, a carbon credit, a treasury bill, a private-credit
receivable, tokenized gold, and a two-class fund with a lifecycle runbook) plus
three operational runbooks — one desk clearing several assets under different
per-mint Transfer Agents, the oracle circuit breaker from arming to incident
response, and batch keeper operations for settlement releases and whitelist
rotation. Each quotes the exact page, panel and button labels, with units,
verification checklists and failure modes.
Start at [`examples/README.md`](examples/README.md).

## Pages

- **Overview** — protocol map, live infrastructure status (settlement config, KYC mint, hook authority), your T+N escrows
- **Orders** — resting limit orders (ask/bid) with isolated escrow and expiry, partial or full fills with a slippage bound and caller-named settlement ids, cancellation for a refund, book pause/authority admin, and permissionless cleanup of expired orders
- **CLMM** — create pools, add/remove concentrated liquidity over tick ranges, collect fees, swap with an explicit tick walk, trip the circuit breaker
- **DLMM** — create pools, initialize bin arrays, per-bin liquidity, swap across bin arrays, pause/rotate authority
- **Maverick** — bin kinds (static/right/left/both), permissionless `move_bins` keeper, swap, remove along the move chain
- **TWAMM** — LP shares, long-term orders (create / crank / cancel / withdraw), virtual-order execution
- **Settlement** — clearinghouse config (authority rotation, expiry window, per-mint agent policy, release-time KYC policy), global and per-mint transfer-agent keys, escrow initiate / settle (secp256k1, with the taker's attestation when KYC is on) / cancel, batch cancel (up to 8), batch release (up to 8 per-vault signatures), residual close
- **KYC & Whitelist** — soulbound attestations (single or batch issue/revoke, up to 20; rotate), transfer-hook Merkle root governance, batch whitelist registration/delisting (up to 8), hook-authority funding
- **RWA Assets** — create Token-2022 RWA mints (hook + metadata + transfer fee), mint, transfer with dual Merkle proofs, fee updates
- **Portfolio** — every position you hold: CLMM / DLMM / Maverick liquidity, TWAMM LP shares and long-term orders, resting orders, T+N escrows
- **Enterprise** — address book and whitelist import, role permissions, and the Direct / Multisig proposal queue
- **Audit** — mint identifier and Token-2022 metadata lookup, plus your wallet's on-chain transaction trail
- **Events** — the typed events each confirmed action emitted, attributed to their program and decoded (swap amounts, settlement trades, order fills, KYC, liquidity and admin changes), with filters, CSV export, an expandable row that shows every payload field plus the raw bytes, and an event/transaction grouped view
- **Oracle & risk** — the panel on the pool pages: deviation-breaker state and the owner-only `unpausePool`

### Orders page (limit order book)

The Orders page is the client for `programs/order_book`:

- **Market**: the book is keyed by the base/quote pair, so the pair and its order
  matter (`orderBook(base, quote)`). Only the program's upgrade authority can
  create a book; the initialize form appears when the pair has none.
- **Place**: choose ask/bid, a human quote-per-base price (converted with
  `toRawPrice`, i.e. `human × 10^(quote_decimals − base_decimals) × 1e9`), the
  amount **in the escrow token**, an expiry in minutes and an order id. The id
  is part of the order PDA `(book, wallet, order_id)`, so the field is seeded
  from the clock and advanced after each placement; reusing one collides with
  the existing order.
- **Fill**: select a resting order. The amount is the escrow leg (base for an
  ask, quote for a bid) and "Max pay" is the counter-leg slippage bound. The
  page resolves both mints' token programs, creates any missing taker/proceeds
  ATAs in the same transaction, and appends each mint's transfer-hook accounts.
  On a settlement-routed book it names a fresh random `trade_id`
  (`randomTradeId()`), because ids live in a cluster-wide settlement namespace
  shared with the AMM swaps.
- **Cancel**: shown for your own orders only. It refunds the escrow's whole
  balance (the unfilled amount plus anything donated to the escrow) and returns
  the order + escrow rent. It stays available while the book is paused and after
  expiry.

## Client architecture

The app does not use generated IDL clients; it encodes Anchor instructions
directly through the SDK package, whose `sdk/src/core` holds the shared encoders:

- `sdk/src/core/borsh.ts` — minimal borsh writer + Anchor discriminators (sha256 of `global:<name>`, cached)
- `sdk/src/core/pdas.ts` — every PDA derivation, mirroring the on-chain seeds exactly
- `sdk/src/core/instructions-*.ts` — one builder per program (`clmm`, `dlmm`, `maverick`, `twamm`, `order_book`, `rails`); account order matches each `#[derive(Accounts)]` struct; optional rails are left off with the program-ID sentinel
- `sdk/src/core/decoders.ts` — field-exact decoders for pool, position, oracle, settlement, order, bin-array and token accounts
- `sdk/src/core/walks.ts` — derives the TWAMM order-list walks (insertion, expired crank, cancel prefix) and the Maverick move-chain hop arrays from on-chain links, so neither list is typed by hand
- `sdk/src/core/merkle.ts` — RFC-6962 Keccak Merkle tree shared by the whitelist proof builder and the RWA transfer form, which checks its derived root against the transfer-hook config. The proofs are what the form registers on chain (`set_whitelist_entry`), since the transfer itself carries only the two resulting entry PDAs
- `sdk/src/` — `RwaDexClient` and one module per program (framework-free)
- `src/ui/sampleData.ts` — demo fixtures used by the pages in sample mode
- `src/ui/` — wallet/cluster context, toast transaction feedback, one page per protocol

Cluster selection (localnet by default, matching `Anchor.toml`) persists in `localStorage`.
