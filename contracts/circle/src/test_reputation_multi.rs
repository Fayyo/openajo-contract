#![cfg(test)]
//! Two `circle` instances reporting to one `reputation` contract (#242).
//!
//! `test_reputation` runs every circle through a single circle instance. Here
//! two separately deployed instances share one reputation contract. The checks:
//!
//! - a member's record adds up the outcomes from both instances;
//! - each `rep` event carries, as its `context`, the id of the circle that
//!   produced it;
//! - the two instances keep separate circle state.
//!
//! A circle id is local to its instance: both instances number their circles
//! from 0. The context identifies a circle only together with the instance
//! that reported it. To make the two contexts distinguishable here, instance B
//! first creates and cancels a placeholder circle, so the circle it runs is
//! id 1, while instance A runs id 0.

use crate::errors::Error;
use crate::test_utils::{CONTRIB, DEPOSIT, PERIOD};
use crate::types::CircleStatus;
use crate::{CircleContract, CircleContractClient};
use soroban_sdk::{
    symbol_short,
    testutils::{Address as _, Events, Ledger},
    token::{StellarAssetClient, TokenClient},
    vec, Address, Env, IntoVal, Val, Vec,
};

struct TwoInstances<'a> {
    env: Env,
    rep: reputation::ReputationContractClient<'a>,
    circle_a: CircleContractClient<'a>,
    circle_b: CircleContractClient<'a>,
    token: TokenClient<'a>,
    members: [Address; 3],
}

/// One reputation contract, two circle instances (both allow-listed as
/// reporters), one token, and three members with 1_000 units each.
fn setup_two_instances<'a>() -> TwoInstances<'a> {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);

    let rep_id = env.register(reputation::ReputationContract, ());
    let rep = reputation::ReputationContractClient::new(&env, &rep_id);
    rep.initialize(&admin);

    let circle_a = CircleContractClient::new(&env, &env.register(CircleContract, ()));
    let circle_b = CircleContractClient::new(&env, &env.register(CircleContract, ()));
    for circle in [&circle_a, &circle_b] {
        circle.initialize(&admin, &rep_id);
        rep.set_reporter(&admin, &circle.address, &true);
    }
    assert_ne!(circle_a.address, circle_b.address);

    let sac = env.register_stellar_asset_contract_v2(admin.clone());
    let token = TokenClient::new(&env, &sac.address());
    let mint = StellarAssetClient::new(&env, &sac.address());
    let members = [
        Address::generate(&env),
        Address::generate(&env),
        Address::generate(&env),
    ];
    for m in members.iter() {
        mint.mint(m, &1_000);
    }

    TwoInstances {
        env,
        rep,
        circle_a,
        circle_b,
        token,
        members,
    }
}

/// Creates a full three-member circle on `circle`, created by `members[0]`.
fn create_full_circle(t: &TwoInstances, circle: &CircleContractClient) -> u32 {
    let [a, b, c] = &t.members;
    let id = circle.create_circle(
        a,
        &t.token.address,
        &CONTRIB,
        &DEPOSIT,
        &3,
        &PERIOD,
        &None,
        &0,
        &false,
        &false,
        &0u32,
    );
    circle.join(&id, b);
    circle.join(&id, c);
    id
}

/// The `(rep, <action>)` event for `member` with `context`, as emitted by the
/// reputation contract.
fn rep_event(
    t: &TwoInstances,
    action: soroban_sdk::Symbol,
    member: &Address,
    context: u64,
) -> (Address, Vec<Val>, Val) {
    let topics: Vec<Val> = vec![
        &t.env,
        symbol_short!("rep").into_val(&t.env),
        action.into_val(&t.env),
    ];
    (
        t.rep.address.clone(),
        topics,
        (member.clone(), context).into_val(&t.env),
    )
}

#[test]
fn reputation_aggregates_across_two_circle_instances() {
    let t = setup_two_instances();
    let [a, b, c] = &t.members;

    // ---- Instance A: circle 0, everyone pays every cycle. ------------------
    let id_a = create_full_circle(&t, &t.circle_a);
    assert_eq!(id_a, 0);
    for cycle in 0..3u32 {
        for m in t.members.iter() {
            t.circle_a.contribute(&id_a, m);
        }
        t.circle_a.settle_cycle(&id_a, a);
        if cycle == 2 {
            // events().all() holds only the last invocation: read it now.
            // The final settlement reports a completion for every member,
            // tagged with instance A's circle id.
            let events = t.env.events().all().filter_by_contract(&t.rep.address);
            let expected = vec![
                &t.env,
                rep_event(&t, symbol_short!("complete"), a, id_a as u64),
                rep_event(&t, symbol_short!("complete"), b, id_a as u64),
                rep_event(&t, symbol_short!("complete"), c, id_a as u64),
            ];
            assert_eq!(events, expected);
        }
    }
    assert_eq!(t.circle_a.get_circle(&id_a).status, CircleStatus::Completed);

    // ---- Instance B: a placeholder circle 0 (cancelled), then circle 1, -----
    // ---- in which `c` never pays and defaults in cycle 1. ------------------
    let placeholder = t.circle_b.create_circle(
        a,
        &t.token.address,
        &CONTRIB,
        &DEPOSIT,
        &3,
        &PERIOD,
        &None,
        &0,
        &false,
        &false,
        &0u32,
    );
    assert_eq!(placeholder, 0);
    t.circle_b.cancel(&placeholder, a);

    let id_b = create_full_circle(&t, &t.circle_b);
    assert_eq!(id_b, 1);
    // Instance A never saw a circle 1: the instances' state is separate.
    assert_eq!(t.circle_a.total_circles(), 1);
    assert_eq!(
        t.circle_a.try_get_circle(&id_b).err(),
        Some(Ok(Error::NotFound.into()))
    );

    // Cycle 0: `c` is slashed CONTRIB out of DEPOSIT, leaving less than one
    // contribution, but does not default yet.
    t.circle_b.contribute(&id_b, a);
    t.circle_b.contribute(&id_b, b);
    let deadline = t.circle_b.cycle_deadline(&id_b);
    t.env.ledger().with_mut(|l| l.timestamp = deadline + 1);
    t.circle_b.settle_cycle(&id_b, a);
    assert!(t
        .env
        .events()
        .all()
        .filter_by_contract(&t.rep.address)
        .events()
        .is_empty());

    // Cycle 1: the remaining deposit cannot cover the miss, so `c` defaults.
    // `a` and `b` have both been paid, so the circle completes in the same
    // settlement. Every outcome is tagged with instance B's circle id.
    t.circle_b.contribute(&id_b, a);
    t.circle_b.contribute(&id_b, b);
    let deadline = t.circle_b.cycle_deadline(&id_b);
    t.env.ledger().with_mut(|l| l.timestamp = deadline + 1);
    t.circle_b.settle_cycle(&id_b, a);
    let events = t.env.events().all().filter_by_contract(&t.rep.address);
    let expected = vec![
        &t.env,
        rep_event(&t, symbol_short!("default"), c, id_b as u64),
        rep_event(&t, symbol_short!("complete"), a, id_b as u64),
        rep_event(&t, symbol_short!("complete"), b, id_b as u64),
    ];
    assert_eq!(events, expected);
    assert_eq!(t.circle_b.get_circle(&id_b).status, CircleStatus::Completed);
    assert!(t.circle_b.get_member(&id_b, c).defaulted);

    // Instance A's finished circle is untouched by instance B's run.
    assert_eq!(t.circle_a.get_circle(&id_a).status, CircleStatus::Completed);
    assert!(!t.circle_a.get_member(&id_a, c).defaulted);

    // ---- One record per member, summed over both instances. ----------------
    for m in [a, b] {
        let rep = t.rep.get_reputation(m);
        assert_eq!(rep.completed, 2, "one completion from each instance");
        assert_eq!(rep.defaulted, 0);
        assert_eq!(t.rep.score(m), 10_000);
    }
    let rep_c = t.rep.get_reputation(c);
    assert_eq!(rep_c.completed, 1, "completion from instance A");
    assert_eq!(rep_c.defaulted, 1, "default from instance B");
    assert_eq!(t.rep.score(c), 5_000);
}

#[test]
fn revoking_one_instance_does_not_affect_the_other() {
    // Each instance is allow-listed separately. Revoking B stops B's reports;
    // A keeps reporting into the same record.
    let t = setup_two_instances();
    let admin = t.circle_a.get_config().admin;
    t.rep.set_reporter(&admin, &t.circle_b.address, &false);
    assert!(t.rep.is_reporter(&t.circle_a.address));
    assert!(!t.rep.is_reporter(&t.circle_b.address));

    // Instance A completes a circle and its outcomes are recorded.
    let id_a = create_full_circle(&t, &t.circle_a);
    for _cycle in 0..3u32 {
        for m in t.members.iter() {
            t.circle_a.contribute(&id_a, m);
        }
        t.circle_a.settle_cycle(&id_a, &t.members[0]);
    }
    for m in t.members.iter() {
        assert_eq!(t.rep.get_reputation(m).completed, 1);
    }

    // Instance B's final settlement must report, so it reverts as a whole:
    // the circle stays Active and nothing more is recorded.
    let id_b = create_full_circle(&t, &t.circle_b);
    for _cycle in 0..2u32 {
        for m in t.members.iter() {
            t.circle_b.contribute(&id_b, m);
        }
        t.circle_b.settle_cycle(&id_b, &t.members[0]);
    }
    for m in t.members.iter() {
        t.circle_b.contribute(&id_b, m);
    }
    assert!(t.circle_b.try_settle_cycle(&id_b, &t.members[0]).is_err());
    assert_eq!(t.circle_b.get_circle(&id_b).status, CircleStatus::Active);
    for m in t.members.iter() {
        assert_eq!(t.rep.get_reputation(m).completed, 1);
    }
}
