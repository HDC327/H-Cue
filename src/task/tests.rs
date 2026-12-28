use super::*;
use crate::quota::{task_state, CapsuleState::*};

fn quota(five: u8, week: u8, reset: Option<u64>) -> ProviderQuota {
    ProviderQuota {
        five_pct: five,
        week_pct: week,
        five_reset: reset,
        week_reset: None,
    }
}
fn example(id: &str) -> Task {
    Task::parse(&json!({"kind":"resume","id":id,"repo_root":std::env::temp_dir(),
        "branch":"","status":"Armed","resume_opt_in":false,"fire_at":200,"attempt_at":0,"summary":""})).unwrap()
}
fn scheduler() -> Scheduler {
    let mut s = Scheduler::default();
    s.pools[0] = vec![example("1"), example("2")];
    s
}
#[test]
fn reset_plus_two_and_both_thresholds() {
    assert_eq!(trigger(Some(quota(73, 100, Some(900))), 600), Ok(1020));
    assert!(trigger(Some(quota(100, 99, None)), 600)
        .unwrap_err()
        .contains("已满"));
    assert!(trigger(Some(quota(10, 99, Some(599))), 600).is_err());
    for (five, week, first, follow) in [
        (80, 1, true, true),
        (79, 1, false, true),
        (100, 0, false, false),
        (6, 5, false, true),
        (5, 5, false, false),
    ] {
        let q = quota(five, week, None);
        assert_eq!(eligible(q, false), first);
        assert_eq!(eligible(q, true), follow);
    }
}
#[test]
fn no_early_launch_and_three_retries_per_window() {
    let mut s = scheduler();
    assert!(!s.tick(199));
    assert!(s.workers[0].is_none());
    for n in 0..3 {
        let now = 200 + n * 60;
        s.checked(0, 0, Ok(quota(79, 100, None)), now);
        assert_eq!(s.pools[0][0].retry_at, now + 60);
        assert!(!s.tick(now + 59));
        assert!(s.workers[0].is_none());
    }
    s.checked(0, 0, Err("offline".into()), 380);
    assert!(s.pools[0]
        .iter()
        .all(|t| t.status == Failed && t.attempt_at == 0));
    assert!(!s.active());
}
#[test]
fn rate_limit_blocks_followers_until_opted_in() {
    let mut s = scheduler();
    s.finished(0, 0, Ok(runner::Exit::Limited("original".into())), 210);
    assert_eq!(s.pools[0][0].status, Paused);
    assert!(!s.pools[0][0].resume_opt_in);
    assert!(s.active()); // the follower is still Armed
    assert!(!s.tick(10_000));
    assert!(s.workers[0].is_none());
    let first = Task::parse(&s.pools[0][0].json()).unwrap();
    assert_eq!(first.base, "original");
    s.pools[0][0].resume_opt_in = true;
    s.checked(0, 0, Ok(quota(0, 9, Some(600))), 300);
    assert_eq!(s.pools[0][0].fire_at, 720);
    s.finished(0, 0, Ok(runner::Exit::Complete), 780);
    assert!(s.pools[0][1].chain);
    s.checked(0, 1, Ok(quota(5, 1, Some(1000))), 785);
    assert!(!s.pools[0][1].chain);
    assert_eq!(s.pools[0][1].fire_at, 1120);
}
#[test]
fn pause_alone_releases_wake_and_opt_in_reacquires() {
    let mut s = scheduler();
    s.pools[0].truncate(1);
    s.finished(0, 0, Ok(runner::Exit::Limited(String::new())), 310);
    assert!(!s.active());
    s.pools[0][0].resume_opt_in = true;
    assert!(s.active());
    s.finished(0, 0, Ok(runner::Exit::Limited(String::new())), 450);
    assert!(!s.active());
}
#[test]
fn persisted_running_is_never_dispatched_twice() {
    let root = std::env::temp_dir().join(unique_id());
    fs::create_dir(&root).unwrap();
    let mut s = scheduler();
    s.root = root.clone();
    s.pools[0].truncate(1);
    s.pools[0][0].status = Running;
    s.pools[0][0].attempt_at = 302;
    s.save().unwrap();
    let mut recovered = Scheduler::load(&root);
    assert!(recovered.failed());
    assert_eq!(recovered.pools[0][0].attempt_at, 302);
    assert!(!recovered.tick(999));
    assert!(recovered.workers[0].is_none());
    assert_eq!(Scheduler::load(&root).pools[0][0].status, Failed);
    fs::write(root.join("tasks-state.json"), "invalid").unwrap();
    let s = Scheduler::load(&root);
    assert!(s.error.is_some());
    assert_eq!(
        fs::read_to_string(root.join("tasks-state.json")).unwrap(),
        "invalid"
    );
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn capsule_priority_including_done_unread() {
    assert_eq!(task_state(Error, false, true, true), Error);
    assert_eq!(task_state(Connected, true, true, true), Error);
    assert_eq!(task_state(Low, false, true, true), TaskActive);
    assert_eq!(task_state(Low, false, false, true), Low);
    assert_eq!(task_state(Off, false, false, true), Refilled);
    assert_eq!(task_state(Connected, false, false, false), Connected);
    assert_eq!(TaskActive.color(), 0x8b9cff);
}
