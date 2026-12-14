//! # Wellness Badges
//!
//! Soulbound (non-transferable) NFTs that prove a player reached a wellness
//! milestone in Stoneale, e.g. "30 days of mood check-ins". Badges replace the
//! earlier EVM "winning hand" NFT minter.
//!
//! * Badges cannot be transferred or sold: they describe the player, not an
//!   asset. That keeps the incentive on the habit rather than on speculation.
//! * Only approved **minters** (the Stoneale game server, or another
//!   contract) can issue badges, and a player holds at most one badge per
//!   badge type.
//! * Players can always **burn** their own badges. Because this is
//!   wellness data, users must be able to remove it from their public profile.
//!
//! Privileged functions are split across [`Role`]s, and WASM upgrades are
//! timelocked: `schedule_upgrade`, then `execute_upgrade` no earlier than
//! [`UPGRADE_DELAY_LEDGERS`] later, with `cancel_upgrade` in between.
#![no_std]

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, Address, BytesN,
    ContractExecutable, Env, String, Vec,
};

const DAY_IN_LEDGERS: u32 = 17_280;
const BUMP: u32 = 120 * DAY_IN_LEDGERS;
const THRESHOLD: u32 = BUMP - 7 * DAY_IN_LEDGERS;

/// Minimum ledgers between `schedule_upgrade` and `execute_upgrade`
/// (about 24 hours at 5 seconds per ledger).
pub const UPGRADE_DELAY_LEDGERS: u32 = DAY_IN_LEDGERS;

#[contracttype]
#[derive(Clone)]
enum DataKey {
    /// Holder of `Role::DefaultAdmin`.
    Admin,
    Name,
    Symbol,
    BaseUri,
    NextId,
    Minter(Address),
    Badge(u32),
    Owned(Address),
    HasType(Address, u32),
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
    /// Grants and revokes roles and can cancel a scheduled upgrade.
    DefaultAdmin,
    /// Approves minters and changes the metadata base URI.
    ConfigManager,
    /// Schedules, executes and cancels upgrades.
    Upgrader,
}

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    NotMinter = 1,
    AlreadyHasBadge = 2,
    NotFound = 3,
    NotOwner = 4,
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
pub struct Badge {
    pub owner: Address,
    pub badge_type: u32,
    pub minted_at: u64,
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
pub struct Minted {
    #[topic]
    pub to: Address,
    #[topic]
    pub badge_type: u32,
    pub token_id: u32,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Burned {
    #[topic]
    pub owner: Address,
    pub token_id: u32,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MinterSet {
    #[topic]
    pub minter: Address,
    pub enabled: bool,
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
pub struct WellnessBadges;

#[contractimpl]
impl WellnessBadges {
    /// `admin` holds `Role::DefaultAdmin`, and every other role until it is
    /// granted to someone else.
    pub fn __constructor(env: Env, admin: Address, name: String, symbol: String, base_uri: String) {
        let s = env.storage().instance();
        s.set(&DataKey::Admin, &admin);
        s.set(&DataKey::Name, &name);
        s.set(&DataKey::Symbol, &symbol);
        s.set(&DataKey::BaseUri, &base_uri);
        s.set(&DataKey::NextId, &1u32);
    }

    /// Issue a badge of `badge_type` to `to`. Returns the new token id.
    pub fn mint(env: Env, minter: Address, to: Address, badge_type: u32) -> Result<u32, Error> {
        minter.require_auth();
        if !Self::is_minter(env.clone(), minter) {
            return Err(Error::NotMinter);
        }
        let has_key = DataKey::HasType(to.clone(), badge_type);
        if env.storage().persistent().has(&has_key) {
            return Err(Error::AlreadyHasBadge);
        }

        let token_id: u32 = env.storage().instance().get(&DataKey::NextId).unwrap();
        env.storage()
            .instance()
            .set(&DataKey::NextId, &(token_id + 1));
        env.storage().instance().extend_ttl(THRESHOLD, BUMP);

        let badge = Badge {
            owner: to.clone(),
            badge_type,
            minted_at: env.ledger().timestamp(),
        };
        set_persistent(&env, &DataKey::Badge(token_id), &badge);
        set_persistent(&env, &has_key, &token_id);

        let mut owned = Self::badges_of(env.clone(), to.clone());
        owned.push_back(token_id);
        set_persistent(&env, &DataKey::Owned(to.clone()), &owned);

        Minted {
            to,
            badge_type,
            token_id,
        }
        .publish(&env);
        Ok(token_id)
    }

    /// Permanently delete one of your own badges.
    pub fn burn(env: Env, owner: Address, token_id: u32) -> Result<(), Error> {
        owner.require_auth();
        let badge = Self::badge(env.clone(), token_id)?;
        if badge.owner != owner {
            return Err(Error::NotOwner);
        }

        let p = env.storage().persistent();
        p.remove(&DataKey::Badge(token_id));
        p.remove(&DataKey::HasType(owner.clone(), badge.badge_type));
        let mut owned = Self::badges_of(env.clone(), owner.clone());
        if let Some(i) = owned.first_index_of(token_id) {
            owned.remove(i);
        }
        set_persistent(&env, &DataKey::Owned(owner.clone()), &owned);

        Burned { owner, token_id }.publish(&env);
        Ok(())
    }

    pub fn badge(env: Env, token_id: u32) -> Result<Badge, Error> {
        env.storage()
            .persistent()
            .get(&DataKey::Badge(token_id))
            .ok_or(Error::NotFound)
    }

    pub fn owner_of(env: Env, token_id: u32) -> Result<Address, Error> {
        Ok(Self::badge(env, token_id)?.owner)
    }

    pub fn badges_of(env: Env, owner: Address) -> Vec<u32> {
        env.storage()
            .persistent()
            .get(&DataKey::Owned(owner))
            .unwrap_or(Vec::new(&env))
    }

    pub fn balance(env: Env, owner: Address) -> u32 {
        Self::badges_of(env, owner).len()
    }

    pub fn has_badge(env: Env, owner: Address, badge_type: u32) -> bool {
        env.storage()
            .persistent()
            .has(&DataKey::HasType(owner, badge_type))
    }

    pub fn is_minter(env: Env, minter: Address) -> bool {
        env.storage()
            .persistent()
            .get(&DataKey::Minter(minter))
            .unwrap_or(false)
    }

    pub fn name(env: Env) -> String {
        env.storage().instance().get(&DataKey::Name).unwrap()
    }

    pub fn symbol(env: Env) -> String {
        env.storage().instance().get(&DataKey::Symbol).unwrap()
    }

    /// Metadata lives at `{base_uri}{badge_type}.json`.
    pub fn base_uri(env: Env) -> String {
        env.storage().instance().get(&DataKey::BaseUri).unwrap()
    }

    /// Holder of `Role::DefaultAdmin`.
    pub fn admin(env: Env) -> Address {
        env.storage().instance().get(&DataKey::Admin).unwrap()
    }

    /// Requires `ConfigManager`.
    pub fn set_minter(env: Env, minter: Address, enabled: bool) {
        require_role(&env, Role::ConfigManager);
        if enabled {
            set_persistent(&env, &DataKey::Minter(minter.clone()), &true);
        } else {
            env.storage()
                .persistent()
                .remove(&DataKey::Minter(minter.clone()));
        }
        MinterSet { minter, enabled }.publish(&env);
    }

    /// Requires `ConfigManager`.
    pub fn set_base_uri(env: Env, base_uri: String) {
        require_role(&env, Role::ConfigManager);
        env.storage().instance().set(&DataKey::BaseUri, &base_uri);
    }

    // ---------------------------------------------------------------- roles

    /// Current holder of `role`.
    pub fn role(env: Env, role: Role) -> Address {
        role_holder(&env, role)
    }

    /// Give `role` to `account`, replacing its current holder. Granting
    /// `DefaultAdmin` transfers the admin role. Requires `DefaultAdmin`.
    pub fn grant_role(env: Env, role: Role, account: Address) {
        require_role(&env, Role::DefaultAdmin);
        let key = match role {
            Role::DefaultAdmin => DataKey::Admin,
            other => DataKey::Role(other),
        };
        env.storage().instance().set(&key, &account);
        RoleGranted { role, account }.publish(&env);
    }

    /// Hand `role` back to the `DefaultAdmin`. Requires `DefaultAdmin`.
    pub fn revoke_role(env: Env, role: Role) -> Result<(), Error> {
        require_role(&env, Role::DefaultAdmin);
        if role == Role::DefaultAdmin {
            return Err(Error::InvalidRole);
        }
        env.storage().instance().remove(&DataKey::Role(role));
        RoleRevoked { role }.publish(&env);
        Ok(())
    }

    // -------------------------------------------------------------- upgrade

    /// Step 1 of an upgrade: record `wasm_hash` and start the timelock.
    /// Returns the ledger from which `execute_upgrade` succeeds.
    /// Requires `Upgrader`.
    pub fn schedule_upgrade(env: Env, wasm_hash: BytesN<32>) -> Result<u32, Error> {
        require_role(&env, Role::Upgrader);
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
        s.extend_ttl(THRESHOLD, BUMP);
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
        require_role(&env, Role::Upgrader);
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

fn role_holder(env: &Env, role: Role) -> Address {
    let s = env.storage().instance();
    let admin = || -> Address { s.get(&DataKey::Admin).unwrap() };
    match role {
        Role::DefaultAdmin => admin(),
        other => s.get(&DataKey::Role(other)).unwrap_or_else(admin),
    }
}

fn require_role(env: &Env, role: Role) {
    role_holder(env, role).require_auth();
}

fn set_persistent<V: soroban_sdk::IntoVal<Env, soroban_sdk::Val>>(
    env: &Env,
    key: &DataKey,
    value: &V,
) {
    let p = env.storage().persistent();
    p.set(key, value);
    p.extend_ttl(key, THRESHOLD, BUMP);
}

#[cfg(test)]
mod access_test;
#[cfg(test)]
mod test;
