#![cfg(test)]
//! A future `start_at` delays activation (#241).
//!
//! When the last member joins, a circle goes Active with
//! `started_at = max(now, start_at)`. The first settlement deadline is
//! `started_at + period_secs`, so a future `start_at` pushes back the earliest
//! time `settle_cycle` can run. Until `start_at`, nobody can contribute, so the
//! cycle cannot be fully paid. An unpaid cycle settles only once the deadline
//! has passed (`now > deadline`).

use crate::errors::Error;
use crate::test_utils::{setup, Fixture, CONTRIB, DEPOSIT, PERIOD};
use crate::types::CircleStatus;
use soroban_sdk::testutils::Ledger;

/// Ledger time at which the circle is created and filled.
const NOW: u64 = 5_000;
/// The scheduled start, well after `NOW + PERIOD`, so a deadline wrongly
/// counted from activation would fall before it.
const START_AT: u64 = 20_000;
const _: () = assert!(NOW + PERIOD + 1 < START_AT);

fn set_time(f: &Fixture, t: u64) {
    f.env.ledger().with_mut(|l| l.timestamp = t);
}

/// Creates a three-member circle at `NOW` that is scheduled to start at
/// `START_AT`, and fills it so it activates immediately.
fn scheduled_circle(f: &Fixture) -> u32 {
    let [a, b, c] = &f.members;
    set_time(f, NOW);
    let id = f.client.create_circle(
        a,
        &f.token.address,
        &CONTRIB,
        &DEPOSIT,
        &3,
        &PERIOD,
        &None,
        &START_AT,
        &false,
        &false,
        &0u32,
    );
    f.client.join(&id, b);
    f.client.join(&id, c);
    id
}

#[test]
fn deadline_is_counted_from_start_at_not_activation() {
    let f = setup();
    let id = scheduled_circle(&f);

    let circle = f.client.get_circle(&id);
    assert_eq!(circle.status, CircleStatus::Active);
    assert_eq!(circle.started_at, START_AT);
    assert_eq!(f.client.cycle_deadline(&id), START_AT + PERIOD);
}

#[test]
fn settle_reverts_before_start_at() {
    let f = setup();
    let [a, _, _] = &f.members;
    let id = scheduled_circle(&f);

    // From activation up to the last second before the scheduled start, the
    // circle cannot be settled, and nobody can pay into it.
    for t in [NOW, START_AT - 1] {
        set_time(&f, t);
        assert_eq!(
            f.client.try_settle_cycle(&id, a),
            Err(Ok(Error::NotDue.into())),
            "settle at t={t}"
        );
        assert_eq!(
            f.client.try_contribute(&id, a),
            Err(Ok(Error::NotStarted.into())),
            "contribute at t={t}"
        );
    }

    // A deadline counted from activation (NOW + PERIOD) would already have
    // passed here. It must not count: the circle has not started yet.
    set_time(&f, NOW + PERIOD + 1);
    assert_eq!(
        f.client.try_settle_cycle(&id, a),
        Err(Ok(Error::NotDue.into()))
    );

    // Nothing moved: no slash and no payout.
    let circle = f.client.get_circle(&id);
    assert_eq!(circle.current_cycle, 0);
    assert_eq!(circle.slashed_total, 0);
    for m in f.members.iter() {
        let st = f.client.get_member(&id, m);
        assert_eq!(st.deposit_remaining, DEPOSIT);
        assert!(!st.received);
    }
}

#[test]
fn unpaid_cycle_settles_only_after_start_at_plus_period() {
    let f = setup();
    let [a, _, _] = &f.members;
    let id = scheduled_circle(&f);

    // At the scheduled start, and at exactly start_at + period_secs, an unpaid
    // cycle is still inside its window. The deadline is inclusive.
    for t in [START_AT, START_AT + PERIOD] {
        set_time(&f, t);
        assert_eq!(
            f.client.try_settle_cycle(&id, a),
            Err(Ok(Error::NotDue.into())),
            "settle at t={t}"
        );
    }

    // One second later the cycle is due: every member is slashed one
    // contribution and the first member in payout order takes the pot.
    set_time(&f, START_AT + PERIOD + 1);
    assert_eq!(f.client.try_settle_cycle(&id, a), Ok(Ok(())));

    let circle = f.client.get_circle(&id);
    assert_eq!(circle.current_cycle, 1);
    assert_eq!(circle.slashed_total, 3 * CONTRIB);
    assert!(f.client.get_member(&id, a).received);
    for m in f.members.iter() {
        assert_eq!(
            f.client.get_member(&id, m).deposit_remaining,
            DEPOSIT - CONTRIB
        );
    }
}

#[test]
fn fully_paid_cycle_settles_exactly_at_start_at_plus_period() {
    let f = setup();
    let [a, _, _] = &f.members;
    let id = scheduled_circle(&f);

    // Contributions open at exactly start_at (the check is `now < started_at`).
    set_time(&f, START_AT);
    for m in f.members.iter() {
        f.client.contribute(&id, m);
    }

    set_time(&f, START_AT + PERIOD);
    let before = f.token.balance(a);
    assert_eq!(f.client.try_settle_cycle(&id, a), Ok(Ok(())));

    // Nobody was slashed; `a` (first in join order) received the full pot.
    let circle = f.client.get_circle(&id);
    assert_eq!(circle.current_cycle, 1);
    assert_eq!(circle.slashed_total, 0);
    assert!(f.client.get_member(&id, a).received);
    assert_eq!(f.token.balance(a), before + 3 * CONTRIB);
    // The next cycle's deadline is still anchored to start_at.
    assert_eq!(f.client.cycle_deadline(&id), START_AT + 2 * PERIOD);
}
