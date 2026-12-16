#![cfg(test)]
//! `grace_secs` boundary, one second at a time (#243).
//!
//! A cycle with a missed contribution settles only when
//! `now > deadline + grace_secs`. These tests pin the four timestamps around
//! that boundary: `deadline`, `deadline + 1`, `deadline + grace_secs` and
//! `deadline + grace_secs + 1`. `deadline + 1` is the moment a circle without
//! grace becomes due, so it shows that grace really moves the boundary.
//! They extend `grace_period_delays_slashing_through_its_boundary` in
//! `test.rs`, which checks `deadline`, `deadline + grace_secs` and
//! `deadline + grace_secs + 1` but not `deadline + 1`.

use crate::errors::Error;
use crate::test_utils::{setup, Fixture, CONTRIB, DEPOSIT, PERIOD};
use soroban_sdk::testutils::Ledger;

const GRACE_SECS: u64 = 300;

fn set_time(f: &Fixture, t: u64) {
    f.env.ledger().with_mut(|l| l.timestamp = t);
}

/// Creates a full three-member circle with `grace_secs`, in which `a` and `b`
/// pay cycle 0 and `c` misses. Returns the circle id and its cycle-0 deadline.
fn circle_with_missed_payment(f: &Fixture, grace_secs: u64) -> (u32, u64) {
    let [a, b, c] = &f.members;
    let id = f.client.create_circle_with_grace(
        a,
        &f.token.address,
        &CONTRIB,
        &DEPOSIT,
        &3,
        &PERIOD,
        &grace_secs,
        &None,
        &0,
        &false,
        &false,
        &0u32,
    );
    f.client.join(&id, b);
    f.client.join(&id, c);
    f.client.contribute(&id, a);
    f.client.contribute(&id, b);
    (id, f.client.cycle_deadline(&id))
}

/// Asserts that settling at `t` reverts `NotDue` and leaves `c` unslashed.
fn assert_not_due_at(f: &Fixture, id: u32, t: u64) {
    let [a, _, c] = &f.members;
    set_time(f, t);
    assert_eq!(
        f.client.try_settle_cycle(&id, a),
        Err(Ok(Error::NotDue.into())),
        "settle at t={t}"
    );
    assert_eq!(f.client.get_member(&id, c).deposit_remaining, DEPOSIT);
    assert_eq!(f.client.get_circle(&id).current_cycle, 0);
}

#[test]
fn grace_settle_reverts_at_deadline() {
    let f = setup();
    let (id, deadline) = circle_with_missed_payment(&f, GRACE_SECS);
    assert_eq!(f.client.get_circle(&id).grace_secs, GRACE_SECS);
    assert_not_due_at(&f, id, deadline);
}

#[test]
fn grace_settle_reverts_at_deadline_plus_one() {
    let f = setup();
    let (id, deadline) = circle_with_missed_payment(&f, GRACE_SECS);
    // Control: the same circle without grace, created at the same time, so it
    // shares the deadline.
    let (no_grace, no_grace_deadline) = circle_with_missed_payment(&f, 0);
    assert_eq!(no_grace_deadline, deadline);

    assert_not_due_at(&f, id, deadline + 1);
    // Without grace the cycle is already due at deadline + 1.
    assert_eq!(
        f.client.try_settle_cycle(&no_grace, &f.members[0]),
        Ok(Ok(()))
    );
}

#[test]
fn grace_settle_reverts_at_deadline_plus_grace() {
    let f = setup();
    let (id, deadline) = circle_with_missed_payment(&f, GRACE_SECS);
    assert_not_due_at(&f, id, deadline + GRACE_SECS);
}

#[test]
fn grace_settle_succeeds_at_deadline_plus_grace_plus_one() {
    let f = setup();
    let [a, _, c] = &f.members;
    let (id, deadline) = circle_with_missed_payment(&f, GRACE_SECS);

    set_time(&f, deadline + GRACE_SECS + 1);
    assert_eq!(f.client.try_settle_cycle(&id, a), Ok(Ok(())));

    // `c` is slashed one contribution and `a` (first in join order) is paid.
    let circle = f.client.get_circle(&id);
    assert_eq!(circle.current_cycle, 1);
    assert_eq!(circle.slashed_total, CONTRIB);
    assert_eq!(
        f.client.get_member(&id, c).deposit_remaining,
        DEPOSIT - CONTRIB
    );
    assert!(!f.client.get_member(&id, c).defaulted);
    assert!(f.client.get_member(&id, a).received);
}

#[test]
fn grace_does_not_delay_a_fully_paid_cycle() {
    // Grace only protects members who have not paid. Once everyone has paid,
    // the cycle settles at the deadline, and before it.
    let f = setup();
    let [a, _, c] = &f.members;
    let (id, deadline) = circle_with_missed_payment(&f, GRACE_SECS);
    f.client.contribute(&id, c);

    set_time(&f, deadline);
    assert_eq!(f.client.try_settle_cycle(&id, a), Ok(Ok(())));
    assert_eq!(f.client.get_circle(&id).slashed_total, 0);
    assert_eq!(f.client.get_member(&id, c).deposit_remaining, DEPOSIT);
}
