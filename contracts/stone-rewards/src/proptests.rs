//! Property-based tests for the reward invariants (issue #10).
//!
//! Every test drives the contract with a random sequence of operations and
//! checks each result against a small reference model (`Harness`). The case
//! count defaults to 64 so CI stays fast; set `PROPTEST_CASES` to run more
//! locally, e.g. `PROPTEST_CASES=5000 cargo test -p stone-rewards proptests`.
#![cfg(test)]
extern crate std;

use super::*;
use proptest::prelude::*;
use soroban_sdk::{
    testutils::{Address as _, EnvTestConfig, Ledger},
    token::{StellarAssetClient, TokenClient},
};
use std::{collections::BTreeSet, vec::Vec};

const CAP: i128 = 1_000;
const PLAYERS: usize = 3;
const ACHIEVEMENTS: [&str; 8] = [
    "breathe", "journal", "mood7", "focus", "sleep", "walk", "hydrate", "stretch",
];
/// Start exactly on a UTC day boundary.
const START: u64 = 20_000 * DAY_IN_SECONDS;
const MAX_OPS: usize = 60;

fn config() -> ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|c| c.parse().ok())
        .unwrap_or(64);
    ProptestConfig {
        cases,
        // Failures are reported with the shrunk input; we don't write
        // `proptest-regressions` files into the source tree.
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

#[derive(Clone, Debug)]
enum Op {
    Award {
        player: usize,
        achievement: usize,
        amount: i128,
    },
    /// Move the ledger timestamp forward by this many seconds.
    Advance(u64),
    /// Admin changes the daily cap.
    SetCap(i128),
}

/// `(player, achievement, amount)`. Amounts include a few non-positive
/// values and values above the cap so every error path is exercised.
fn award_args() -> impl Strategy<Value = (usize, usize, i128)> {
    (0..PLAYERS, 0..ACHIEVEMENTS.len(), -10i128..=CAP + CAP / 2)
}

fn ops(max_advance: u64) -> impl Strategy<Value = Vec<Op>> {
    let op = prop_oneof![
        6 => award_args().prop_map(|(player, achievement, amount)| Op::Award {
            player,
            achievement,
            amount,
        }),
        2 => (0..=max_advance).prop_map(Op::Advance),
        1 => (1..=2 * CAP).prop_map(Op::SetCap),
    ];
    prop::collection::vec(op, 1..MAX_OPS)
}

/// The contract under test plus a reference model of what it should do.
struct Harness {
    env: Env,
    rewards: StoneRewardsClient<'static>,
    token: TokenClient<'static>,
    players: Vec<Address>,
    achievements: Vec<Symbol>,
    // Reference model.
    cap: i128,
    claimed: BTreeSet<(usize, usize)>,
    earned: Vec<i128>,
    /// `(day, amount earned that day)` per player.
    today: Vec<(u64, i128)>,
}

impl Harness {
    fn new() -> Self {
        let env = Env::new_with_config(EnvTestConfig {
            // Hundreds of Envs per test: don't write a snapshot for each.
            capture_snapshot_at_drop: false,
        });
        env.mock_all_auths();
        env.ledger().set_timestamp(START);

        let sac = env.register_stellar_asset_contract_v2(Address::generate(&env));
        let rewards_id = env.register(
            StoneRewards,
            (
                Address::generate(&env),
                Address::generate(&env),
                sac.address(),
                CAP,
            ),
        );
        StellarAssetClient::new(&env, &sac.address()).set_admin(&rewards_id);

        let players = (0..PLAYERS).map(|_| Address::generate(&env)).collect();
        let achievements = ACHIEVEMENTS.iter().map(|a| Symbol::new(&env, a)).collect();
        Harness {
            rewards: StoneRewardsClient::new(&env, &rewards_id),
            token: TokenClient::new(&env, &sac.address()),
            players,
            achievements,
            cap: CAP,
            claimed: BTreeSet::new(),
            earned: std::vec![0; PLAYERS],
            today: std::vec![(START / DAY_IN_SECONDS, 0); PLAYERS],
            env,
        }
    }

    fn day(&self) -> u64 {
        self.env.ledger().timestamp() / DAY_IN_SECONDS
    }

    fn advance(&self, seconds: u64) {
        self.env.ledger().with_mut(|l| l.timestamp += seconds);
    }

    fn apply(&mut self, op: &Op) {
        match *op {
            Op::Award {
                player,
                achievement,
                amount,
            } => {
                let _ = self.award(player, achievement, amount);
            }
            Op::Advance(seconds) => self.advance(seconds),
            Op::SetCap(cap) => {
                self.rewards.set_daily_cap(&cap);
                self.cap = cap;
            }
        }
    }

    /// Call `award` and panic if the contract disagrees with the model.
    fn award(&mut self, p: usize, a: usize, amount: i128) -> Result<(), Error> {
        let day = self.day();
        let today = match self.today[p] {
            (d, total) if d == day => total,
            _ => 0,
        };
        let expected = if amount <= 0 {
            Err(Error::InvalidAmount)
        } else if self.claimed.contains(&(p, a)) {
            Err(Error::AlreadyClaimed)
        } else if today + amount > self.cap {
            Err(Error::DailyCapExceeded)
        } else {
            Ok(())
        };

        let got = match self
            .rewards
            .try_award(&self.players[p], &self.achievements[a], &amount)
        {
            Ok(Ok(())) => Ok(()),
            Err(Ok(e)) => Err(e),
            other => panic!("award failed outside the contract: {other:?}"),
        };
        assert_eq!(
            got, expected,
            "award(player {p}, achievement {a}, {amount})"
        );

        if got.is_ok() {
            self.claimed.insert((p, a));
            self.earned[p] += amount;
            self.today[p] = (day, today + amount);
        }
        got
    }
}

proptest! {
    #![proptest_config(config())]

    /// For any sequence of `award` calls within one UTC day, the STONE
    /// actually minted to a player never exceeds `daily_cap`.
    #[test]
    fn daily_cap_never_exceeded_within_a_day(
        start in 0..DAY_IN_SECONDS / 2,
        awards in prop::collection::vec((award_args(), 0..600u64), 1..MAX_OPS),
    ) {
        let mut h = Harness::new();
        h.advance(start);
        let day = h.day();

        for &((player, achievement, amount), gap) in &awards {
            h.advance(gap);
            let _ = h.award(player, achievement, amount);

            let who = &h.players[player];
            // One day only, so the whole balance was minted today.
            let minted_today = h.token.balance(who);
            prop_assert!(minted_today <= CAP, "minted {} > cap {}", minted_today, CAP);
            prop_assert_eq!(h.rewards.earned_today(who), minted_today);
        }
        prop_assert_eq!(h.day(), day, "test left the starting day");
    }

    /// `total_earned(player)` always equals the STONE this contract minted
    /// to the player (their balance, since nothing else moves STONE here).
    #[test]
    fn total_earned_equals_minted_balance(ops in ops(3 * DAY_IN_SECONDS)) {
        let mut h = Harness::new();
        for op in &ops {
            h.apply(op);
            for (i, player) in h.players.iter().enumerate() {
                let earned = h.rewards.total_earned(player);
                prop_assert_eq!(earned, h.token.balance(player));
                prop_assert_eq!(earned, h.earned[i]);
            }
        }
    }

    /// A `(player, achievement)` pair pays out at most once, even across
    /// days and after the cap changes.
    #[test]
    fn achievement_never_pays_twice(ops in ops(3 * DAY_IN_SECONDS)) {
        let mut h = Harness::new();
        let mut paid = BTreeSet::new();

        for op in &ops {
            if let Op::Award { player, achievement, amount } = *op {
                let before = h.token.balance(&h.players[player]);
                if h.award(player, achievement, amount).is_ok() {
                    prop_assert!(
                        paid.insert((player, achievement)),
                        "player {} paid twice for achievement {}", player, achievement
                    );
                } else {
                    prop_assert_eq!(h.token.balance(&h.players[player]), before);
                }
            } else {
                h.apply(op);
            }
        }

        // New day and an unlimited cap: every paid pair must still be refused.
        h.apply(&Op::Advance(DAY_IN_SECONDS));
        h.apply(&Op::SetCap(i128::MAX));
        for &(p, a) in &paid {
            let who = &h.players[p];
            let before = h.token.balance(who);
            prop_assert_eq!(
                h.rewards.try_award(who, &h.achievements[a], &1),
                Err(Ok(Error::AlreadyClaimed))
            );
            prop_assert_eq!(h.token.balance(who), before);
        }
    }

    /// Moving the ledger timestamp forward, by any amount, never lowers
    /// `total_earned`.
    #[test]
    fn advancing_time_never_lowers_total_earned(ops in ops(400 * DAY_IN_SECONDS)) {
        let mut h = Harness::new();
        let mut last = std::vec![0i128; PLAYERS];

        for op in &ops {
            h.apply(op);
            for (i, player) in h.players.iter().enumerate() {
                let now = h.rewards.total_earned(player);
                prop_assert!(now >= last[i], "total_earned fell from {} to {}", last[i], now);
                if matches!(op, Op::Advance(_)) {
                    // Time alone never changes what was earned.
                    prop_assert_eq!(now, last[i]);
                }
                last[i] = now;
            }
        }
    }
}
