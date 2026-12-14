//! Role-based access control and timelocked upgrades (issue #9).
#![cfg(test)]
extern crate std;

use super::*;
use soroban_sdk::{
    testutils::{Address as _, Ledger, MockAuth, MockAuthInvoke},
    IntoVal, Val,
};

/// A tiny valid contract (soroban-sdk's `test_add_u64` doctest fixture) used
/// as the upgrade target.
const UPGRADE_WASM: &[u8] = include_bytes!("../../../testdata/upgrade_target.wasm");

const ROLES: [Role; 3] = [Role::DefaultAdmin, Role::ConfigManager, Role::Upgrader];

struct Setup {
    env: Env,
    badges: WellnessBadgesClient<'static>,
    /// One distinct holder per role, in `ROLES` order.
    holders: [Address; 3],
    wasm_hash: BytesN<32>,
}

impl Setup {
    fn holder(&self, role: Role) -> &Address {
        &self.holders[ROLES.iter().position(|r| *r == role).unwrap()]
    }

    /// Only `who` signs the next call, `fn_name(args)` on the badges contract.
    fn sign_as(&self, who: &Address, fn_name: &'static str, args: Vec<Val>) {
        self.env.mock_auths(&[MockAuth {
            address: who,
            invoke: &MockAuthInvoke {
                contract: &self.badges.address,
                fn_name,
                args,
                sub_invokes: &[],
            },
        }]);
    }

    fn sequence(&self) -> u32 {
        self.env.ledger().sequence()
    }

    fn set_sequence(&self, sequence: u32) {
        self.env.ledger().with_mut(|l| l.sequence_number = sequence);
    }
}

fn register(env: &Env, admin: &Address) -> WellnessBadgesClient<'static> {
    let id = env.register(
        WellnessBadges,
        (
            admin.clone(),
            String::from_str(env, "Stoneale Wellness Badges"),
            String::from_str(env, "STNB"),
            String::from_str(env, "https://stoneale.com/badges/"),
        ),
    );
    WellnessBadgesClient::new(env, &id)
}

fn setup() -> Setup {
    let env = Env::default();
    // Long TTLs so jumping past the upgrade timelock archives nothing.
    env.ledger().with_mut(|l| {
        l.min_persistent_entry_ttl = 10 * UPGRADE_DELAY_LEDGERS;
        l.min_temp_entry_ttl = 10 * UPGRADE_DELAY_LEDGERS;
    });
    env.mock_all_auths();

    let holders = [(); 3].map(|_| Address::generate(&env));
    let badges = register(&env, &holders[0]);
    for (role, holder) in ROLES.iter().zip(&holders).skip(1) {
        badges.grant_role(role, holder);
    }
    let wasm_hash = env.deployer().upload_contract_wasm(UPGRADE_WASM);

    Setup {
        env,
        badges,
        holders,
        wasm_hash,
    }
}

/// Calls one privileged function with only `who`'s signature and reports
/// whether it succeeded.
type Call = fn(&Setup, &Address) -> bool;

struct Case {
    name: &'static str,
    allowed: &'static [Role],
    call: Call,
}

fn case(name: &'static str, allowed: &'static [Role], call: Call) -> Case {
    Case {
        name,
        allowed,
        call,
    }
}

fn privileged_calls() -> std::vec::Vec<Case> {
    std::vec![
        case("set_minter", &[Role::ConfigManager], |s, who| {
            let minter = Address::generate(&s.env);
            s.sign_as(who, "set_minter", (minter.clone(), true).into_val(&s.env));
            s.badges.try_set_minter(&minter, &true).is_ok()
        }),
        case("set_base_uri", &[Role::ConfigManager], |s, who| {
            let uri = String::from_str(&s.env, "https://example.com/");
            s.sign_as(who, "set_base_uri", (uri.clone(),).into_val(&s.env));
            s.badges.try_set_base_uri(&uri).is_ok()
        }),
        case("grant_role", &[Role::DefaultAdmin], |s, who| {
            let account = Address::generate(&s.env);
            s.sign_as(
                who,
                "grant_role",
                (Role::ConfigManager, account.clone()).into_val(&s.env),
            );
            s.badges
                .try_grant_role(&Role::ConfigManager, &account)
                .is_ok()
        }),
        case("revoke_role", &[Role::DefaultAdmin], |s, who| {
            s.sign_as(who, "revoke_role", (Role::ConfigManager,).into_val(&s.env));
            s.badges.try_revoke_role(&Role::ConfigManager).is_ok()
        }),
        case("schedule_upgrade", &[Role::Upgrader], |s, who| {
            s.sign_as(
                who,
                "schedule_upgrade",
                (s.wasm_hash.clone(),).into_val(&s.env),
            );
            s.badges.try_schedule_upgrade(&s.wasm_hash).is_ok()
        }),
        case("execute_upgrade", &[Role::Upgrader], |s, who| {
            s.env.mock_all_auths();
            s.badges.schedule_upgrade(&s.wasm_hash);
            s.set_sequence(s.sequence() + UPGRADE_DELAY_LEDGERS);
            s.sign_as(who, "execute_upgrade", Vec::new(&s.env));
            s.badges.try_execute_upgrade().is_ok()
        }),
        case(
            "cancel_upgrade",
            &[Role::Upgrader, Role::DefaultAdmin],
            |s, who| {
                s.env.mock_all_auths();
                s.badges.schedule_upgrade(&s.wasm_hash);
                s.sign_as(who, "cancel_upgrade", (who.clone(),).into_val(&s.env));
                s.badges.try_cancel_upgrade(who).is_ok()
            }
        ),
    ]
}

#[test]
fn every_privileged_function_checks_every_role() {
    for c in privileged_calls() {
        for role in ROLES {
            let s = setup();
            let who = s.holder(role).clone();
            assert_eq!(
                (c.call)(&s, &who),
                c.allowed.contains(&role),
                "{} called by {:?}",
                c.name,
                role
            );
        }
        // Someone holding no role at all is always refused.
        let s = setup();
        let outsider = Address::generate(&s.env);
        assert!(!(c.call)(&s, &outsider), "{} called by outsider", c.name);
    }
}

#[test]
fn unset_roles_fall_back_to_the_admin() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let badges = register(&env, &admin);
    for role in ROLES {
        assert_eq!(badges.role(&role), admin);
    }

    // Moving the admin moves every role that was never granted.
    let new_admin = Address::generate(&env);
    badges.grant_role(&Role::DefaultAdmin, &new_admin);
    assert_eq!(badges.admin(), new_admin);
    for role in ROLES {
        assert_eq!(badges.role(&role), new_admin);
    }

    // Revoking hands a role back to the admin.
    let manager = Address::generate(&env);
    badges.grant_role(&Role::ConfigManager, &manager);
    assert_eq!(badges.role(&Role::ConfigManager), manager);
    badges.revoke_role(&Role::ConfigManager);
    assert_eq!(badges.role(&Role::ConfigManager), new_admin);
}

#[test]
fn default_admin_cannot_be_revoked() {
    let s = setup();
    assert_eq!(
        s.badges.try_revoke_role(&Role::DefaultAdmin),
        Err(Ok(Error::InvalidRole))
    );
}

#[test]
fn granted_roles_are_reported() {
    let s = setup();
    for role in ROLES {
        assert_eq!(&s.badges.role(&role), s.holder(role));
    }
}

#[test]
fn upgrade_waits_for_the_timelock() {
    let s = setup();
    let start = s.sequence();

    let ready_at = s.badges.schedule_upgrade(&s.wasm_hash);
    assert_eq!(ready_at, start + UPGRADE_DELAY_LEDGERS);
    assert_eq!(
        s.badges.pending_upgrade(),
        Some(PendingUpgrade {
            wasm_hash: s.wasm_hash.clone(),
            ready_at,
        })
    );

    assert_eq!(
        s.badges.try_execute_upgrade(),
        Err(Ok(Error::UpgradeNotReady))
    );
    s.set_sequence(ready_at - 1);
    assert_eq!(
        s.badges.try_execute_upgrade(),
        Err(Ok(Error::UpgradeNotReady))
    );

    s.set_sequence(ready_at);
    s.badges.execute_upgrade();
    // The contract now runs the new WASM, which has no `name`.
    assert!(s.badges.try_name().is_err());
}

#[test]
fn execute_without_schedule_fails() {
    let s = setup();
    assert_eq!(
        s.badges.try_execute_upgrade(),
        Err(Ok(Error::NoUpgradeScheduled))
    );
}

#[test]
fn only_one_upgrade_can_be_scheduled() {
    let s = setup();
    s.badges.schedule_upgrade(&s.wasm_hash);
    assert_eq!(
        s.badges.try_schedule_upgrade(&s.wasm_hash),
        Err(Ok(Error::UpgradeAlreadyScheduled))
    );
}

#[test]
fn cancel_clears_the_schedule_and_restarts_the_timelock() {
    let s = setup();
    let upgrader = s.holder(Role::Upgrader).clone();
    let admin = s.holder(Role::DefaultAdmin).clone();

    s.badges.schedule_upgrade(&s.wasm_hash);
    s.set_sequence(s.sequence() + UPGRADE_DELAY_LEDGERS - 1);
    s.badges.cancel_upgrade(&admin);
    assert_eq!(s.badges.pending_upgrade(), None);

    s.set_sequence(s.sequence() + 1);
    assert_eq!(
        s.badges.try_execute_upgrade(),
        Err(Ok(Error::NoUpgradeScheduled))
    );
    assert_eq!(
        s.badges.try_cancel_upgrade(&upgrader),
        Err(Ok(Error::NoUpgradeScheduled))
    );

    // Rescheduling starts a full new delay.
    let ready_at = s.badges.schedule_upgrade(&s.wasm_hash);
    assert_eq!(ready_at, s.sequence() + UPGRADE_DELAY_LEDGERS);
    s.badges.cancel_upgrade(&upgrader);
    assert_eq!(s.badges.pending_upgrade(), None);
}

#[test]
fn cancel_by_a_signed_outsider_is_unauthorized() {
    let s = setup();
    s.badges.schedule_upgrade(&s.wasm_hash);
    for who in [
        s.holder(Role::ConfigManager).clone(),
        Address::generate(&s.env),
    ] {
        assert_eq!(
            s.badges.try_cancel_upgrade(&who),
            Err(Ok(Error::Unauthorized))
        );
    }
    assert!(s.badges.pending_upgrade().is_some());
}
