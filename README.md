# Stoneale Contracts

**Soroban smart contracts for [Stoneale](https://stoneale.com): a play-to-learn wellness gaming platform built on Stellar.**

[![CI](https://github.com/stoneale-games/stoneale-contracts/actions/workflows/ci.yml/badge.svg)](https://github.com/stoneale-games/stoneale-contracts/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

Stoneale rewards healthy habits like breathing sessions, mood check-ins and journaling streaks. This repo holds the on-chain side of those rewards. It runs on **Stellar** and is written as **Soroban** smart contracts in Rust.

| Contract | What it does |
|---|---|
| [`stone-rewards`](contracts/stone-rewards) | Mints **STONE**, a Stellar asset, to players when the game server reports a completed achievement. Each achievement can be claimed once, and each player has a daily cap. |
| [`wellness-badges`](contracts/wellness-badges) | **Soulbound** (non-transferable) NFTs for wellness milestones. Players can always burn their own badges. |

## 🚀 Live on Stellar testnet

| | Address |
|---|---|
| STONE asset (`STONE:GCPX…L5UI`) SAC | [`CCX55XV3JX5JCAK6PU4NVFH47ABA4KXRIKQCQHRVEXXCFWGHSQLTNCBG`](https://stellar.expert/explorer/testnet/contract/CCX55XV3JX5JCAK6PU4NVFH47ABA4KXRIKQCQHRVEXXCFWGHSQLTNCBG) |
| `stone-rewards` | [`CB5CGHND7BPEJZBUKN4AO3UHNHXGG2U2OJ6ASWERKMMW54KIUKXOC6QC`](https://stellar.expert/explorer/testnet/contract/CB5CGHND7BPEJZBUKN4AO3UHNHXGG2U2OJ6ASWERKMMW54KIUKXOC6QC) |
| `wellness-badges` | [`CBXEHWTFJDNWZNZESWLE67EODOBKSJG333F6ECPARPBXAV476J26RCOZ`](https://stellar.expert/explorer/testnet/contract/CBXEHWTFJDNWZNZESWLE67EODOBKSJG333F6ECPARPBXAV476J26RCOZ) |
| Admin / STONE issuer | [`GCPX2276HEZKHLIPMC553SLBB3UJCQ377IU2DRICTSLFNDCXBOCWL5UI`](https://stellar.expert/explorer/testnet/account/GCPX2276HEZKHLIPMC553SLBB3UJCQ377IU2DRICTSLFNDCXBOCWL5UI) |

`stone-rewards` is the admin of the STONE SAC. These values are also in [`deployments/testnet.env`](deployments/testnet.env), ready to drop into the Frontend's `.env`.

Smoke-tested on 2026-10-21. A demo player received 50 STONE through `award`, `total_earned` returned the same amount, a badge was minted, and a duplicate claim was rejected with `AlreadyClaimed (#2)`.

## How it fits together

```
 Player (Freighter wallet)
        │  plays a session in the Stoneale web app
        ▼
 Stoneale game server ── signs ──► stone-rewards.award(player, achievement, amount)
        │                                   │ (rewards contract is STONE's SAC admin)
        │                                   ▼
        │                          STONE Stellar Asset Contract ──► mint to player
        │
        └──── signs ──► wellness-badges.mint(minter, player, badge_type)
```

* **Why a Stellar asset for STONE?** A classic asset wrapped by the Stellar Asset Contract (SAC) works in every Stellar wallet, DEX and anchor from day one. We only write custom code where we need custom rules: who can mint, and how much.
* **Why soulbound badges?** A badge describes a person's progress. Making it tradeable would reward speculation instead of the habit.
* **Privacy first.** Contracts store only achievement IDs and badge types, never mood data or journal content. Players can burn badges to remove them from their public profile.

## Contract reference

### `stone-rewards`

| Function | Auth | Description |
|---|---|---|
| `__constructor(admin, reporter, token, daily_cap)` | n/a | `token` is the STONE SAC address. `daily_cap` is in stroops (7 decimals). |
| `award(player, achievement: Symbol, amount)` | reporter | Mints STONE. Errors: `InvalidAmount`, `AlreadyClaimed`, `DailyCapExceeded`, `Paused`. |
| `pause()`, `unpause()` | `Pauser` | **Emergency stop** for minting, e.g. if the reporter key leaks. Emits `PauseChanged`. |
| `is_paused()` | none | Whether minting is currently stopped. |
| `is_claimed`, `total_earned`, `earned_today`, `config` | none | Read-only views. |
| `set_reporter`, `set_daily_cap` | `ConfigManager` | Rotate the game-server key, change the cap. |
| `release_token_admin(new_admin)` | `DefaultAdmin` | Hands STONE's SAC admin role to another address, for migration. |
| `grant_role(role, account)`, `revoke_role(role)`, `role(role)` | `DefaultAdmin` (views: none) | See [Roles and upgrades](#roles-and-upgrades). |
| `schedule_upgrade(wasm_hash)`, `execute_upgrade()`, `cancel_upgrade(caller)`, `pending_upgrade()` | `Upgrader` (cancel: `Upgrader` or `DefaultAdmin`) | Timelocked upgrade. |

### `wellness-badges`

| Function | Auth | Description |
|---|---|---|
| `__constructor(admin, name, symbol, base_uri)` | n/a | Metadata lives at `{base_uri}{badge_type}.json`. |
| `mint(minter, to, badge_type: u32) -> u32` | approved minter | One badge per type per player. |
| `burn(owner, token_id)` | owner | Permanently removes the badge. |
| `badge`, `owner_of`, `badges_of`, `balance`, `has_badge`, `is_minter` | none | Read-only views. |
| `set_minter`, `set_base_uri` | `ConfigManager` | Approve minters, change metadata URI. |
| `admin`, `role(role)` | none | Role holders. |
| `grant_role(role, account)`, `revoke_role(role)` | `DefaultAdmin` | See [Roles and upgrades](#roles-and-upgrades). |
| `schedule_upgrade(wasm_hash)`, `execute_upgrade()`, `cancel_upgrade(caller)`, `pending_upgrade()` | `Upgrader` (cancel: `Upgrader` or `DefaultAdmin`) | Timelocked upgrade. |

There is deliberately no `transfer`.

### Roles and upgrades

Privileged functions are split across roles so no single key can both change config and swap the code:

| Role | `stone-rewards` | `wellness-badges` |
|---|---|---|
| `DefaultAdmin` | `grant_role`, `revoke_role`, `release_token_admin`, `cancel_upgrade` | `grant_role`, `revoke_role`, `cancel_upgrade` |
| `ConfigManager` | `set_reporter`, `set_daily_cap` | `set_minter`, `set_base_uri` |
| `Upgrader` | `schedule_upgrade`, `execute_upgrade`, `cancel_upgrade` | same |
| `Pauser` | `pause`, `unpause` | n/a |

* Each role has **one holder**. `grant_role` replaces it, and granting `DefaultAdmin` transfers the admin.
* A role that was never granted, or was revoked, is **held by the `DefaultAdmin`**. A fresh deployment therefore starts with every role on `admin`, and the constructors are unchanged.
* Upgrades take two steps. `schedule_upgrade(hash)` starts a timelock of `UPGRADE_DELAY_LEDGERS` (17,280 ledgers, about 24 hours). `execute_upgrade()` fails with `UpgradeNotReady` until then. Until it runs, the upgrader or the admin can `cancel_upgrade`. Only one upgrade can be pending at a time. Watch for `UpgradeScheduled` events so a hostile schedule can be cancelled within the window.

```bash
HASH=$(stellar contract upload --wasm target/wasm32v1-none/release/stone_rewards.wasm \
  --source stoneale-upgrader --network testnet)
stellar contract invoke --id $REWARDS --source stoneale-upgrader --network testnet -- \
  schedule_upgrade --wasm_hash $HASH
# ~24h later
stellar contract invoke --id $REWARDS --source stoneale-upgrader --network testnet -- execute_upgrade
```

#### Using a Stellar multisig account as admin

Any role holder can be a classic Stellar account with several signers. Soroban checks its signatures against the account's **medium threshold**. For example, a 2-of-3 admin:

```bash
stellar keys generate stoneale-multisig --network testnet --fund
MULTISIG=$(stellar keys address stoneale-multisig)

# Add three signers, then remove the master key's weight and require 2 of 3.
for S in $SIGNER_A $SIGNER_B $SIGNER_C; do
  stellar tx new set-options --source stoneale-multisig --network testnet \
    --signer $S --signer-weight 1
done
stellar tx new set-options --source stoneale-multisig --network testnet \
  --master-weight 0 --low-threshold 2 --med-threshold 2 --high-threshold 2

# Hand the admin role to it (signed by the current admin).
stellar contract invoke --id $REWARDS --source stoneale-admin --network testnet -- \
  grant_role --role DefaultAdmin --account $MULTISIG
```

To act as the multisig, build the transaction with `--build-only --source $MULTISIG`, have each signer run `stellar tx sign`, then `stellar tx send`. Grant the roles you want to keep apart (`Upgrader`, `ConfigManager`, `Pauser`) **before** you hand over `DefaultAdmin`, or sign those grants with the multisig afterwards. A `Pauser` on a single hot key is reasonable: it can only stop minting, never mint.

#### Migrating the live testnet contracts

The testnet contracts above run the pre-roles WASM, where one admin key controls `upgrade`, `set_admin` and config. To migrate each contract:

1. Build and upload the new WASM: `stellar contract build`, then `stellar contract upload --wasm ... --source stoneale-admin --network testnet`.
2. Call the **old** `upgrade --wasm_hash <hash>` with the admin key. This is the last upgrade without a timelock. Existing storage is kept: the current admin becomes `DefaultAdmin`, and every other role falls back to it, so nothing changes in behaviour yet.
3. Check it: `role --role Upgrader` should return the admin address, and `pending_upgrade` should return nothing.
4. Delegate: `grant_role` for `ConfigManager`, `Upgrader` and `Pauser`, then move `DefaultAdmin` to the multisig as shown above.
5. Update the `stoneale-games/Contract-Deployment` scripts. Calls to `set_admin` become `grant_role --role DefaultAdmin --account ...`. Calls to `upgrade` become `schedule_upgrade` plus `execute_upgrade`. `set-reporter.sh` must be signed by the `ConfigManager`.

Breaking API changes for scripts and indexers: `set_admin` and `upgrade` are removed. New error codes are `Unauthorized (#5)`, `UpgradeAlreadyScheduled (#6)`, `NoUpgradeScheduled (#7)`, `UpgradeNotReady (#8)` and `InvalidRole (#9)`. New events are `RoleGranted`, `RoleRevoked`, `UpgradeScheduled`, `UpgradeCancelled` and `Upgraded`.

## Getting started

Prerequisites: [Rust](https://rustup.rs) (stable) and the [Stellar CLI](https://developers.stellar.org/docs/tools/cli).

```bash
rustup target add wasm32v1-none
cargo test                 # run unit tests
stellar contract build     # build optimised WASM into target/wasm32v1-none/release
```

### Deploy to testnet

```bash
stellar keys generate stoneale-admin --network testnet --fund
ADMIN=$(stellar keys address stoneale-admin)

# 1. Issue STONE and deploy its Stellar Asset Contract
stellar contract asset deploy --asset STONE:$ADMIN --source stoneale-admin --network testnet
STONE=$(stellar contract id asset --asset STONE:$ADMIN --network testnet)

# 2. Deploy the rewards contract (1,000 STONE daily cap)
REWARDS=$(stellar contract deploy \
  --wasm target/wasm32v1-none/release/stone_rewards.wasm \
  --source stoneale-admin --network testnet -- \
  --admin $ADMIN --reporter $ADMIN --token $STONE --daily_cap 10000000000)

# 3. Make the rewards contract the only STONE minter
stellar contract invoke --id $STONE --source stoneale-admin --network testnet -- \
  set_admin --new_admin $REWARDS

# 4. Deploy badges
stellar contract deploy \
  --wasm target/wasm32v1-none/release/wellness_badges.wasm \
  --source stoneale-admin --network testnet -- \
  --admin $ADMIN --name "Stoneale Wellness Badges" --symbol STNB \
  --base_uri "https://stoneale.com/badges/"
```

> Players need a STONE **trustline** before they can receive STONE. The web app adds one through Freighter.

## Incident response

If the reporter (game server) key may be compromised:

```bash
stellar contract invoke --id <REWARDS> --source stoneale-pauser --network testnet -- pause
# rotate the key with the ConfigManager (Contract-Deployment/scripts/set-reporter.sh), then
stellar contract invoke --id <REWARDS> --source stoneale-pauser --network testnet -- unpause
```

If an upgrader key may be compromised, check `pending_upgrade`. If anything is scheduled, the admin cancels it within the 24-hour window (`cancel_upgrade --caller <admin>`) and grants `Upgrader` to a new key.

Claims blocked while paused are **not** consumed, so players can claim them again after `unpause`.

## Roadmap

- [x] **Phase 1, foundations:** STONE rewards contract, soulbound badges, CI, unit tests.
- [ ] **Phase 2, testnet launch:** ~~deploy to testnet~~ (done, see above), connect the [Frontend](https://github.com/stoneale-games/Frontend) through Freighter, and have the game server sign `award` calls.
- [ ] **Phase 3, player-owned data:** opt-in, encrypted wellness-progress proofs that players can share selectively with therapists or programs.
- [ ] **Phase 4, impact ledger:** on-chain, aggregated, anonymised impact metrics that sponsors and NGOs can verify.
- [ ] **Phase 5, mainnet:** security audit, multisig admin, mainnet deployment.

## Contributing

Contributions are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md) and look for issues labelled `good first issue` or by complexity (`complexity: trivial`, `complexity: medium` and `complexity: high`).

## License

[Apache-2.0](LICENSE) © Stoneale
