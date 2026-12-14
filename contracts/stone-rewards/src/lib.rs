//! # STONE Rewards
//!
//! Pays players in STONE, a Stellar asset, when they complete in-game
//! wellness achievements (finishing a breathing session, a 7-day mood streak,
//! etc).
//!
//! STONE is issued as a classic Stellar asset so it shows up natively in
//! Freighter and every other Stellar wallet. This contract is set as the
//! admin of STONE's Stellar Asset Contract (SAC), which makes it the only
//! party able to mint new STONE. Minting is gated by:
//!
//! * a trusted **reporter** (the Stoneale game server) that must sign every
//!   `award` call,
//! * a one-time claim per `(player, achievement)` pair, and
//! * a per-player **daily cap** so a compromised reporter key cannot drain
//!   unlimited supply in a single day.
//!
//! Privileged functions are split across [`Role`]s, and WASM upgrades are
//! timelocked: `schedule_upgrade`, then `execute_upgrade` no earlier than
//! [`UPGRADE_DELAY_LEDGERS`] later, with `cancel_upgrade` in between.
#![no_std]

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, panic_with_error, token,
    Address, BytesN, ContractExecutable, Env, Symbol,
};

const DAY_IN_SECONDS: u64 = 86_400;
const DAY_IN_LEDGERS: u32 = 17_280;
const PERSISTENT_BUMP: u32 = 90 * DAY_IN_LEDGERS;
const PERSISTENT_THRESHOLD: u32 = PERSISTENT_BUMP - DAY_IN_LEDGERS;
const TEMPORARY_TTL: u32 = 2 * DAY_IN_LEDGERS;

/// Minimum ledgers between `schedule_upgrade` and `execute_upgrade`
/// (about 24 hours at 5 seconds per ledger).
pub const UPGRADE_DELAY_LEDGERS: u32 = DAY_IN_LEDGERS;

#[contracttype]
#[derive(Clone)]
enum DataKey {
    /// Holder of `Role::DefaultAdmin`.
    Admin,
    Reporter,
    Token,
    DailyCap,
    Claimed(Address, Symbol),
    Earned(Address),
    DayTotal(Address, u64),
    Paused,
    /// Holder of any other role. Unset means the admin holds it.
    Role(Role),
    PendingUpgrade,
}

/// Privileged roles. Each role has one holder, which can be a Stellar
/// multisig account. A role that was never granted (or was revoked) is held
/// by the `DefaultAdmin`, so contracts deployed before roles existed keep
/// working after an upgrade.
#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    /// Grants and revokes roles, hands over the STONE SAC admin and can
    /// cancel a scheduled upgrade.
    DefaultAdmin,
    /// Rotates the reporter and changes the daily cap.
    ConfigManager,
    /// Schedules, executes and cancels upgrades.
    Upgrader,
    /// Pauses and unpauses `award`.
    Pauser,
}

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    InvalidAmount = 1,
    AlreadyClaimed = 2,
    DailyCapExceeded = 3,
    /// Minting is stopped by the pauser (e.g. the reporter key leaked).
    Paused = 4,
    /// The caller does not hold a role allowed to do this.
    Unauthorized = 5,
    /// Cancel the scheduled upgrade before scheduling another.
    UpgradeAlreadyScheduled = 6,
    NoUpgradeScheduled = 7,
    /// The upgrade timelock has not elapsed yet.
    UpgradeNotReady = 8,
    /// `DefaultAdmin` can be transferred with `grant_role` but not revoked.
    InvalidRole = 9,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    pub admin: Address,
    pub reporter: Address,
    pub token: Address,
    pub daily_cap: i128,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingUpgrade {
    pub wasm_hash: BytesN<32>,
    /// First ledger sequence at which `execute_upgrade` succeeds.
    pub ready_at: u32,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Awarded {
    #[topic]
    pub player: Address,
    #[topic]
    pub achievement: Symbol,
    pub amount: i128,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigUpdated {
    pub config: Config,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PauseChanged {
    pub paused: bool,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoleGranted {
    #[topic]
    pub role: Role,
    pub account: Address,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoleRevoked {
    #[topic]
    pub role: Role,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpgradeScheduled {
    pub wasm_hash: BytesN<32>,
    pub ready_at: u32,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpgradeCancelled {
    pub wasm_hash: BytesN<32>,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Upgraded {
    pub wasm_hash: BytesN<32>,
}

#[contract]
pub struct StoneRewards;

#[contractimpl]
impl StoneRewards {
    /// * `admin` - holds `Role::DefaultAdmin`, and every other role until it
    ///   is granted to someone else.
    /// * `reporter` - game server key that signs every `award`.
    /// * `token` - address of the STONE Stellar Asset Contract. This
    ///   contract must be made the SAC admin before `award` can mint.
    /// * `daily_cap` - max STONE (in stroops) one player can earn per UTC day.
    pub fn __constructor(
        env: Env,
        admin: Address,
        reporter: Address,
        token: Address,
        daily_cap: i128,
    ) {
        if daily_cap <= 0 {
            panic_with_error!(&env, Error::InvalidAmount);
        }
        let s = env.storage().instance();
        s.set(&DataKey::Admin, &admin);
        s.set(&DataKey::Reporter, &reporter);
        s.set(&DataKey::Token, &token);
        s.set(&DataKey::DailyCap, &daily_cap);
    }

    /// Mint `amount` STONE to `player` for completing `achievement`.
    /// Each achievement can only be rewarded once per player.
    pub fn award(
        env: Env,
        player: Address,
        achievement: Symbol,
        amount: i128,
    ) -> Result<(), Error> {
        let config = Self::config(env.clone());
        config.reporter.require_auth();

        if Self::is_paused(env.clone()) {
            return Err(Error::Paused);
        }
        if amount <= 0 {
            return Err(Error::InvalidAmount);
        }

        let claimed_key = DataKey::Claimed(player.clone(), achievement.clone());
        if env.storage().persistent().has(&claimed_key) {
            return Err(Error::AlreadyClaimed);
        }

        let day = env.ledger().timestamp() / DAY_IN_SECONDS;
        let day_key = DataKey::DayTotal(player.clone(), day);
        let today: i128 = env.storage().temporary().get(&day_key).unwrap_or(0);
        let today = today.checked_add(amount).ok_or(Error::InvalidAmount)?;
        if today > config.daily_cap {
            return Err(Error::DailyCapExceeded);
        }

        let earned_key = DataKey::Earned(player.clone());
        let earned: i128 = env.storage().persistent().get(&earned_key).unwrap_or(0);

        env.storage().persistent().set(&claimed_key, &true);
        bump(&env, &claimed_key);
        env.storage()
            .persistent()
            .set(&earned_key, &(earned + amount));
        bump(&env, &earned_key);
        env.storage().temporary().set(&day_key, &today);
        env.storage()
            .temporary()
            .extend_ttl(&day_key, TEMPORARY_TTL, TEMPORARY_TTL);
        env.storage()
            .instance()
            .extend_ttl(PERSISTENT_THRESHOLD, PERSISTENT_BUMP);

        token::StellarAssetClient::new(&env, &config.token).mint(&player, &amount);

        Awarded {
            player,
            achievement,
            amount,
        }
        .publish(&env);
        Ok(())
    }

    pub fn is_claimed(env: Env, player: Address, achievement: Symbol) -> bool {
        env.storage()
            .persistent()
            .has(&DataKey::Claimed(player, achievement))
    }

    /// Lifetime STONE earned through this contract.
    pub fn total_earned(env: Env, player: Address) -> i128 {
        env.storage()
            .persistent()
            .get(&DataKey::Earned(player))
            .unwrap_or(0)
    }

    /// STONE earned during the current UTC day.
    pub fn earned_today(env: Env, player: Address) -> i128 {
        let day = env.ledger().timestamp() / DAY_IN_SECONDS;
        env.storage()
            .temporary()
            .get(&DataKey::DayTotal(player, day))
            .unwrap_or(0)
    }

    pub fn config(env: Env) -> Config {
        let s = env.storage().instance();
        Config {
            admin: s.get(&DataKey::Admin).unwrap(),
            reporter: s.get(&DataKey::Reporter).unwrap(),
            token: s.get(&DataKey::Token).unwrap(),
            daily_cap: s.get(&DataKey::DailyCap).unwrap(),
        }
    }

    // ---------------------------------------------------------------- roles

    /// Current holder of `role`.
    pub fn role(env: Env, role: Role) -> Address {
        role_holder(&env, role)
    }

    /// Give `role` to `account`, replacing its current holder. Granting
    /// `DefaultAdmin` transfers the admin role. Requires `DefaultAdmin`.
    pub fn grant_role(env: Env, role: Role, account: Address) {
        Self::require_role(&env, Role::DefaultAdmin);
        let key = match role {
            Role::DefaultAdmin => DataKey::Admin,
            other => DataKey::Role(other),
        };
        env.storage().instance().set(&key, &account);
        RoleGranted { role, account }.publish(&env);
        if role == Role::DefaultAdmin {
            Self::emit_config(&env);
        }
    }

    /// Hand `role` back to the `DefaultAdmin`. Requires `DefaultAdmin`.
    pub fn revoke_role(env: Env, role: Role) -> Result<(), Error> {
        Self::require_role(&env, Role::DefaultAdmin);
        if role == Role::DefaultAdmin {
            return Err(Error::InvalidRole);
        }
        env.storage().instance().remove(&DataKey::Role(role));
        RoleRevoked { role }.publish(&env);
        Ok(())
    }

    // ---------------------------------------------------------------- pause

    /// Emergency stop: `award` fails with `Paused` until `unpause`.
    /// Use it first if the reporter key may be compromised, then rotate it.
    /// Requires `Pauser`.
    pub fn pause(env: Env) {
        Self::require_role(&env, Role::Pauser);
        env.storage().instance().set(&DataKey::Paused, &true);
        PauseChanged { paused: true }.publish(&env);
    }

    /// Requires `Pauser`.
    pub fn unpause(env: Env) {
        Self::require_role(&env, Role::Pauser);
        env.storage().instance().remove(&DataKey::Paused);
        PauseChanged { paused: false }.publish(&env);
    }

    pub fn is_paused(env: Env) -> bool {
        env.storage().instance().has(&DataKey::Paused)
    }

    // --------------------------------------------------------------- config

    /// Requires `ConfigManager`.
    pub fn set_reporter(env: Env, reporter: Address) {
        Self::require_role(&env, Role::ConfigManager);
        env.storage().instance().set(&DataKey::Reporter, &reporter);
        Self::emit_config(&env);
    }

    /// Requires `ConfigManager`.
    pub fn set_daily_cap(env: Env, daily_cap: i128) -> Result<(), Error> {
        Self::require_role(&env, Role::ConfigManager);
        if daily_cap <= 0 {
            return Err(Error::InvalidAmount);
        }
        env.storage().instance().set(&DataKey::DailyCap, &daily_cap);
        Self::emit_config(&env);
        Ok(())
    }

    /// Hand STONE's SAC admin role to `new_admin` (e.g. when migrating to a
    /// new rewards contract). After this call `award` can no longer mint.
    /// Requires `DefaultAdmin`.
    pub fn release_token_admin(env: Env, new_admin: Address) {
        Self::require_role(&env, Role::DefaultAdmin);
        let token: Address = env.storage().instance().get(&DataKey::Token).unwrap();
        token::StellarAssetClient::new(&env, &token).set_admin(&new_admin);
    }

    // -------------------------------------------------------------- upgrade

    /// Step 1 of an upgrade: record `wasm_hash` and start the timelock.
    /// Returns the ledger from which `execute_upgrade` succeeds.
    /// Requires `Upgrader`.
    pub fn schedule_upgrade(env: Env, wasm_hash: BytesN<32>) -> Result<u32, Error> {
        Self::require_role(&env, Role::Upgrader);
        let s = env.storage().instance();
        if s.has(&DataKey::PendingUpgrade) {
            return Err(Error::UpgradeAlreadyScheduled);
        }
        let ready_at = env
            .ledger()
            .sequence()
            .saturating_add(UPGRADE_DELAY_LEDGERS);
        let pending = PendingUpgrade {
            wasm_hash: wasm_hash.clone(),
            ready_at,
        };
        s.set(&DataKey::PendingUpgrade, &pending);
        s.extend_ttl(PERSISTENT_THRESHOLD, PERSISTENT_BUMP);
        UpgradeScheduled {
            wasm_hash,
            ready_at,
        }
        .publish(&env);
        Ok(ready_at)
    }

    /// Step 2: swap in the scheduled WASM once the timelock has elapsed.
    /// Requires `Upgrader`.
    pub fn execute_upgrade(env: Env) -> Result<(), Error> {
        Self::require_role(&env, Role::Upgrader);
        let pending = Self::pending_upgrade(env.clone()).ok_or(Error::NoUpgradeScheduled)?;
        if env.ledger().sequence() < pending.ready_at {
            return Err(Error::UpgradeNotReady);
        }
        env.storage().instance().remove(&DataKey::PendingUpgrade);
        Upgraded {
            wasm_hash: pending.wasm_hash.clone(),
        }
        .publish(&env);
        env.deployer()
            .update_current_contract(ContractExecutable::Wasm(pending.wasm_hash));
        Ok(())
    }

    /// Drop the scheduled upgrade. `caller` must hold `Upgrader` or
    /// `DefaultAdmin`, so the admin can veto an upgrader's schedule.
    pub fn cancel_upgrade(env: Env, caller: Address) -> Result<(), Error> {
        caller.require_auth();
        if caller != role_holder(&env, Role::Upgrader)
            && caller != role_holder(&env, Role::DefaultAdmin)
        {
            return Err(Error::Unauthorized);
        }
        let pending = Self::pending_upgrade(env.clone()).ok_or(Error::NoUpgradeScheduled)?;
        env.storage().instance().remove(&DataKey::PendingUpgrade);
        UpgradeCancelled {
            wasm_hash: pending.wasm_hash,
        }
        .publish(&env);
        Ok(())
    }

    pub fn pending_upgrade(env: Env) -> Option<PendingUpgrade> {
        env.storage().instance().get(&DataKey::PendingUpgrade)
    }
}

impl StoneRewards {
    fn require_role(env: &Env, role: Role) {
        role_holder(env, role).require_auth();
    }

    fn emit_config(env: &Env) {
        ConfigUpdated {
            config: Self::config(env.clone()),
        }
        .publish(env);
    }
}

fn role_holder(env: &Env, role: Role) -> Address {
    let s = env.storage().instance();
    let admin = || -> Address { s.get(&DataKey::Admin).unwrap() };
    match role {
        Role::DefaultAdmin => admin(),
        other => s.get(&DataKey::Role(other)).unwrap_or_else(admin),
    }
}

fn bump(env: &Env, key: &DataKey) {
    env.storage()
        .persistent()
        .extend_ttl(key, PERSISTENT_THRESHOLD, PERSISTENT_BUMP);
}

#[cfg(test)]
mod access_test;
#[cfg(test)]
mod proptests;
#[cfg(test)]
mod test;
