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
pub(super) fn example(id: &str) -> Task {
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

#[test]
fn occupied_conflict_retries_three_times_then_fails_and_clears_label_on_defer() {
    let mut s = scheduler();
    s.pools[0].truncate(1);
    s.pools[0][0].chain = true;
    s.pools[0][0].session = "01a2bf57-20f0-75c0-ba14-26065a08f73c".into();
    s.pools[0][0].turn = "01a2bf57-244c-7bb2-bfc0-5f2bc0cd20a2".into();
    for n in 1..=3 {
        let now = 200 + n * 60;
        s.finished(0, 0, Err(trace::BUSY.into()), now);
        assert_eq!(s.pools[0][0].status, Armed);
        assert_eq!(s.pools[0][0].conflicts, n as u8);
        assert_eq!(s.pools[0][0].retry_at, now + 60);
        assert_eq!(s.pools[0][0].summary, "占用，稍后复核");
        assert!(s.pools[0][0].chain);
    }
    // 顺延任务剩余额度低于 6% 延期到下次重置时，应清掉旧的“占用，稍后复核”文案
    s.checked(0, 0, Ok(quota(4, 80, Some(900))), 440);
    assert_eq!(s.pools[0][0].fire_at, 1020);
    assert_eq!(s.pools[0][0].summary, "等额度恢复");
    assert_eq!(s.pools[0][0].retry_at, 0);
    // 第 4 次占用直接转为失败态，明确提示未接上
    s.finished(0, 0, Err(trace::BUSY.into()), 1030);
    assert_eq!(s.pools[0][0].status, Failed);
    assert_eq!(s.pools[0][0].summary, trace::BUSY);
    assert!(s.pools[0][0].can_retry());
}

#[test]
fn auto_discovery_respects_since_dedup_filters_and_disable() {
    let root = std::env::temp_dir().join(format!("hcue-unit-{}", unique_id()));
    let repo = root.join("real-repo");
    fs::create_dir_all(&repo).unwrap();
    let out = std::process::Command::new("git").args(["init", "-q"]).current_dir(&repo).output().unwrap();
    assert!(out.status.success());

    let mut s = Scheduler::load(&root);
    s.auto(true, 1000).unwrap();
    let mk = |id: &str, turn: &str, cwd: PathBuf, at: u64, state: &'static str| sessions::Session {
        id: id.into(), turn: turn.into(), cwd, at, state, modified: String::new(), title: "测试会话标题".into(), ..Default::default()
    };
    let good_id = "01a2bf57-20f0-75c0-ba14-26065a08f73c";
    let good_turn = "01a2bf57-244c-7bb2-bfc0-5f2bc0cd20a2";
    let old_id = "01a2bf57-20f0-75c0-ba14-26065a08f73d";
    let old_turn = "01a2bf57-244c-7bb2-bfc0-5f2bc0cd20a3";
    let skip_id1 = "01a2bf57-20f0-75c0-ba14-26065a08f741";
    let skip_id2 = "01a2bf57-20f0-75c0-ba14-26065a08f742";
    let skip_id3 = "01a2bf57-20f0-75c0-ba14-26065a08f743";
    let test_dir = std::env::temp_dir().join("hcue-check-skipme");
    let wt_dir = std::env::temp_dir().join("hcue-wt").join("1");
    let items = vec![
        mk(old_id, old_turn, repo.clone(), 999, sessions::LIMITED),   // 开启前历史中断：忽略
        mk(skip_id1, good_turn, test_dir, 1010, sessions::LIMITED),   // 测试目录：忽略
        mk(skip_id2, good_turn, wt_dir, 1010, sessions::LIMITED),     // 副桌目录：忽略
        mk(skip_id3, good_turn, repo.clone(), 1010, "已中断"),         // 非额度耗尽：忽略
        mk(good_id, good_turn, repo.clone(), 1010, sessions::LIMITED), // 合法命中
    ];
    assert!(s.discover(items.clone(), 1050));
    assert_eq!(s.pools[0].len(), 1);
    assert!(s.pools[0][0].automatic);
    assert_eq!(s.pools[0][0].session, good_id);
    // 取消该自动预约后，再次扫描不应重复挂入
    s.action(0, 0, false, None).unwrap();
    assert!(s.pools[0].is_empty());
    assert!(!s.discover(items, 1060));
    assert!(s.pools[0].is_empty());
    // 再挂入一条自动预约和一条手动预约，关闭自动续跑后仅撤销未发出的自动预约
    let next_id = "01a2bf57-20f0-75c0-ba14-26065a08f73e";
    let next_turn = "01a2bf57-244c-7bb2-bfc0-5f2bc0cd20a4";
    assert!(s.discover(vec![mk(next_id, next_turn, repo.clone(), 1070, sessions::LIMITED)], 1080));
    let manual = mk("01a2bf57-20f0-75c0-ba14-26065a08f73f", "01a2bf57-244c-7bb2-bfc0-5f2bc0cd20a5", repo.clone(), 1075, "本轮已结束");
    s.bind(0, &manual, &repo, 2000, None, "gpt-6.3-astra", "high").unwrap();
    assert_eq!(s.pools[0].len(), 2);
    assert_eq!(s.pools[0][1].model, "gpt-6.3-astra");
    assert_eq!(s.pools[0][1].effort, "high");
    assert_eq!(s.pools[0][1].title, "测试会话标题");
    assert_eq!(s.prefs[0].model, "gpt-6.3-astra");
    assert_eq!(s.prefs[0].effort, "high");
    s.auto(false, 1090).unwrap();
    assert_eq!(s.since, 0);
    assert_eq!(s.pools[0].len(), 1);
    assert!(!s.pools[0][0].automatic);
    let reloaded = Scheduler::load(&root);
    assert_eq!(reloaded.prefs[0].model, "gpt-6.3-astra");
    assert_eq!(reloaded.prefs[0].effort, "high");
    assert_eq!(reloaded.pools[0][0].model, "gpt-6.3-astra");
    assert_eq!(reloaded.pools[0][0].effort, "high");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn v1_upgrade_backs_up_and_reconciles_running_from_trace() {
    let root = std::env::temp_dir().join(format!("hcue-v1-{}", unique_id()));
    fs::create_dir_all(&root).unwrap();
    let v1 = json!({
        "codex": [
            {"kind":"resume","id":"100-1","repo_root":root,"branch":"","status":"Armed","resume_opt_in":false,"fire_at":500,"attempt_at":0,"summary":""},
            {"kind":"resume","id":"100-2","repo_root":root,"branch":"","status":"Running","resume_opt_in":false,"fire_at":500,"attempt_at":600,"summary":""}
        ],
        "gemini": [],
        "claude": []
    });
    fs::write(root.join("tasks-state.json"), v1.to_string()).unwrap();
    // 为 100-2 写入已完成回执的 trace
    let hist_dir = root.join("task-history");
    fs::create_dir_all(&hist_dir).unwrap();
    fs::write(
        hist_dir.join("100-2.json"),
        json!({"task":"100-2","pool":0,"kind":"续跑","summary":"本轮完成","updated":610,"attempts":[{"id":"a1","scheduled":500,"session":"01a2bf57-20f0-75c0-ba14-26065a08f73c","turn":"01a2bf57-244c-7bb2-bfc0-5f2bc0cd20a2","auto":false,"events":[[605,"已触发"],[610,"本轮完成"]]}]}).to_string()
    ).unwrap();

    let s = Scheduler::load(&root);
    assert!(root.join("tasks-state.v1.bak").is_file());
    // 旧无 session 续跑任务不能猜目标，应转为 Paused 并提示重新绑定
    assert_eq!(s.pools[0][0].status, Paused);
    assert_eq!(s.pools[0][0].summary, trace::NEED_BIND);
    // 有完成回执的 Running 任务应安全对账为 Done，不重复派发
    assert_eq!(s.pools[0][1].status, Done);
    assert!(s.pools[0][1].unread);
    assert_eq!(s.pools[0][1].session, "01a2bf57-20f0-75c0-ba14-26065a08f73c");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn trace_retention_protects_pending_and_diagnostics_is_readonly() {
    let root = std::env::temp_dir().join(format!("hcue-diag-{}", unique_id()));
    fs::create_dir_all(root.join("task-history")).unwrap();
    for i in 1..=12u64 {
        let id = format!("100-{i}");
        fs::write(
            root.join("task-history").join(format!("{id}.json")),
            json!({"task":id,"pool":0,"kind":"续跑","summary":trace::BUSY,"updated":1000+i,"attempts":[{"id":format!("att-{i}"),"scheduled":900,"session":"","turn":"","auto":false,"events":[[1000+i,trace::BUSY]]}]}).to_string()
        ).unwrap();
    }
    // 最老的 100-1 在受保护集合内，裁剪时不得删掉
    trace::prune(&root, &["100-1"]);
    assert!(trace::read(&root, "100-1").is_some());
    assert!(trace::read(&root, "100-2").is_none());
    assert_eq!(trace::history(&root).len(), 11);

    let snap = json!({"version":2,"auto_since":0,"consumed":[],"codex":[],"gemini":[],"claude":[]}).to_string();
    fs::write(root.join("tasks-state.json"), &snap).unwrap();
    let report = diagnostics::query(&root, "diagnose_failure", &json!({"id":"100-12"})).unwrap();
    assert_eq!(report["result"]["summary"], trace::BUSY);
    assert_eq!(report["result"]["log_available"], false);
    assert!(diagnostics::query(&root, "diagnose_failure", &json!({"id":"../escape"})).is_err());
    assert_eq!(fs::read_to_string(root.join("tasks-state.json")).unwrap(), snap);
    let _ = fs::remove_dir_all(root);
}

#[test]
#[ignore = "Uses a signed-in Codex CLI in an isolated temporary Git repository"]
fn live_short_md(){live_md(0,true)}
#[test]
#[ignore = "Uses a signed-in Gemini CLI in an isolated temporary Git repository"]
fn live_gemini_md(){live_md(1,false)}
fn live_md(pool:usize,chain:bool){
 use std::process::Command;
 let d=std::env::temp_dir().join(format!("hcue-check-{}",unique_id()));
 let repo=d.join("sample");
 fs::create_dir_all(&repo).unwrap();
 let git=|args:&[&str]|{
 let out=Command::new("git").args(args).current_dir(&repo).output().unwrap();
 assert!(out.status.success(),"{:?}",out.stderr);
 String::from_utf8_lossy(&out.stdout).trim().to_owned()
 };
 git(&["init","-q"]);
 git(&["config","user.name","H-Cue Trial"]);git(&["config","user.email","trial@example.invalid"]);
 fs::write(repo.join("keep.txt"),"base").unwrap();
 git(&["add","keep.txt"]);git(&["commit","-qm","base"]);
 let base=git(&["rev-parse","HEAD"]);
 fs::write(repo.join("keep.txt"),"local-only").unwrap();
 let spec=repo.join("trial.md");
 let token=unique_id();
 fs::write(&spec,format!("只创建 proof.txt，内容仅为 {token}。读回核对。按调用方要求提供提交清单，不执行 Git。")).unwrap();
 let before=git(&["status","--short"]);
 let mut s=Scheduler::load(&d);
 let now=prewarm::now();
 s.add_with_model(pool,&spec,true,now+60, if pool==0{"gpt-6.3-astra"}else{"gemini-4-neon-medium"}, if pool==0{"low"}else{"Medium"}).unwrap();
 s.pools[pool][0].chain=chain;
 println!("pool={pool} chain={chain}");
 println!("dir={} token={token} scheduled={} due={}",d.display(),now,now+60);
 let mut last=String::new();
 loop{
 let ts=prewarm::now();s.tick(ts);
 let t=&s.pools[pool][0];
 if t.label()!=last{println!("{} {} {}",ts,t.id,t.label());last=t.label().into()}
 assert!(t.attempt_at==0||t.attempt_at>=now+60);
 if !t.pending()||t.status==Paused{break}
 if ts>now+360{s.shutdown();panic!("timeout")}
 thread::sleep(Duration::from_millis(200))
 }
 let t=&s.pools[pool][0];
 println!("trace={}",trace::read(&d,&t.id).unwrap_or_default());
 assert_eq!(t.status,Done);
 assert_eq!(git(&["show",&format!("{}:proof.txt",t.branch)]),token);
 assert_eq!(git(&["diff","--name-only",&base,&t.branch]),"proof.txt");
 assert_eq!(git(&["rev-list","--count",&format!("{base}..{}",t.branch)]),"1");
 assert_eq!(git(&["rev-parse","HEAD"]),base);
 assert_eq!(git(&["status","--short"]),before);
 assert_eq!(fs::read_to_string(repo.join("keep.txt")).unwrap(),"local-only");
 assert!(!runner::worktree(&t.id).exists());
 println!("verified branch={} file=proof.txt commits=1 token_match=true original_unchanged=true worktree_removed=true",t.branch);
}

#[test]
fn opted_in_resume_binds_reset_even_if_balance_looks_high() {
    let mut s=scheduler();
    let t=&mut s.pools[0][0];
    t.status=Paused;
    t.resume_opt_in=true;
    t.fire_at=0;
    // No CLI may be invoked in this test.
    s.root=std::env::temp_dir().join(unique_id()); // non-existent root also blocks sends on regression
    s.checked(0,0,Ok(quota(96,23,Some(1000))),400);
    assert_eq!(s.pools[0][0].fire_at,1120);
    assert_eq!(s.pools[0][0].status,Paused);
    assert!(s.workers[0].is_none());
}
#[test]
fn unavailable_repo_retries_after_restart_without_duplicate() {
    let root=std::env::temp_dir().join(unique_id());
    fs::create_dir_all(&root).unwrap();
    let repo=root.join("offline");
    let mut s=Scheduler::load(&root);
    s.auto(true,100).unwrap();
    let item=Session{id:"00000000-0000-0000-0000-000000000001".into(),turn:"00000000-0000-0000-0000-000000000002".into(),cwd:repo.clone(),at:111,state:sessions::LIMITED,..Default::default()};
    s.discover(vec![item.clone()],120);
    assert!(s.discovery_error.is_some());
    assert!(std::process::Command::new("git").args(["init","-q"]).arg(&repo).output().unwrap().status.success());
    let mut s=Scheduler::load(&root);
    s.discover(vec![item.clone()],180);
    s.discover(vec![item],240);
    assert_eq!(s.pools[0].len(),1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore="Real isolated Codex owner, two conversations plus resume"]
fn live_owner_resume(){
    use std::time::Instant;
    let root=std::env::temp_dir().join(format!("hcue-check-{}",unique_id()));
    let repo=root.join("sample");
    fs::create_dir_all(&repo).unwrap();
    for args in [vec!["init","-q"],vec!["-c","user.name=H-Cue Trial","-c","user.email=trial@example.invalid","commit","--allow-empty","-qm","start"]] {
        assert!(std::process::Command::new("git").args(args).current_dir(&repo).output().unwrap().status.success());
    }
    let stop=AtomicBool::new(false);
    let mut owner=sessions::Client::open(&repo,&stop,true).unwrap();
    let mut observer=sessions::Client::open(&root,&stop,true).unwrap();
    let repo=runner::validate(&repo,false).unwrap().0;
    let model="gpt-6-luna";
    let token=format!("HC{}",unique_id());
    let mut pair=Vec::new();
    for prompt in [format!("Test only. Remember {token}. When asked to continue (including in Chinese), return just the remembered code. No tools. Now reply OK only."),"Test only. No tools. Reply B only.".into()]{
        let id=owner.call("thread/start",json!({"cwd":repo,"model":model,"sandbox":"read-only","approvalPolicy":"never"}),&stop).unwrap()["thread"]["id"].as_str().unwrap().to_owned();
        let init=owner.call("turn/start",json!({"threadId":id,"input":[{"type":"text","text":prompt}],"effort":"low"}),&stop).unwrap();
        let start=Instant::now();
        loop {
            assert!(start.elapsed()<Duration::from_secs(100));
            thread::sleep(Duration::from_millis(500));
            let head=observer.call("thread/turns/list",json!({"threadId":id,"limit":1,"itemsView":"notLoaded"}),&stop).unwrap();
            if head["data"][0]["status"]=="completed"{
                assert_eq!(head["data"][0]["id"],init["turn"]["id"]);
                break
            }
        }
        pair.push(sessions::list(&root,0,Some(&id),None,&stop).unwrap().remove(0));
    }
    assert_ne!(pair[0].id,pair[1].id);
    let mut sched=Scheduler::load(&root);
    // Use the real follow-on threshold on a partially used account.
    let due=prewarm::now()+2;
    sched.bind(0,&pair[0],&repo,due,None,model,"low").unwrap();
    sched.pools[0][0].chain=true;
    let started=Instant::now();
    let mut last=String::new();
    loop {
        sched.tick(prewarm::now());
        let t=&sched.pools[0][0];
        if last!=t.label(){last=t.label().into();println!("{}: {}",prewarm::now(),last)}
        if !t.pending()||t.status==Paused||started.elapsed()>Duration::from_secs(120){break}
        thread::sleep(Duration::from_millis(200));
    }
    sched.shutdown();
    let t=&sched.pools[0][0];
    let history=trace::read(&root,&t.id).unwrap();
    let events=trace::recent(&history)["events"].as_array().unwrap();
    println!("events={events:?}");
    assert_eq!(t.status,Done);
    assert!(events.iter().any(|e|e[1]==super::owner::OBSERVING));
    for (i,s) in pair.iter().enumerate(){
        let head=observer.call("thread/turns/list",json!({"threadId":s.id,"limit":5,"itemsView":"notLoaded"}),&stop).unwrap();
        let turns=head["data"].as_array().unwrap();
        assert_eq!(turns.len(),2-i);
        assert_eq!(turns[1-i]["id"],s.turn);
        if i==0{
            let items=observer.call("thread/items/list",json!({"threadId":s.id,"turnId":turns[0]["id"],"limit":10}),&stop).unwrap();
            assert!(items["data"].as_array().unwrap().iter().any(|it|it["item"]["type"]=="agentMessage"&&it["item"]["text"].as_str().is_some_and(|v|v.trim()==token)));
        }
    }
    println!("real app-server owner held; A turns 1->2 token_match=true; newer B turns 1->1; duplicate=0; chain quota; no lock takeover");
}

#[test]
fn discovery_skips_long_form_worktree_and_does_not_queue_or_wake(){
    let root=std::env::temp_dir().join(unique_id());
    fs::create_dir_all(&root).unwrap();
    let mut s=Scheduler::load(&root);
    s.auto(true,100).unwrap();
    let cwd=std::env::temp_dir().canonicalize().unwrap().join("hcue-wt").join("inactive");
    let item=Session{id:"00000000-0000-0000-0000-000000000001".into(),turn:"00000000-0000-0000-0000-000000000002".into(),cwd,at:111,state:sessions::LIMITED,..Default::default()};
    assert!(!s.discover(vec![item],120));
    assert!(s.discovery_error.is_none()&&s.pools[0].is_empty()&&!s.active());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn diagnostics_list_prompts_returns_bank_and_usage_readonly() {
    let root = std::env::temp_dir().join(format!("hcue-prompts-diag-{}", unique_id()));
    fs::create_dir_all(&root).unwrap();
    let md = "## 需求\n### [p01] 对齐目标\n<!-- prompt -->\n先对齐目标。\n<!-- /prompt -->\n## 优化\n### [p06] 性能优化\n<!-- prompt -->\n提速。\n<!-- /prompt -->\n";
    fs::write(root.join("PROMPTS.md"), md).unwrap();

    let now = prewarm::now();
    crate::usage::record(&root, "p01", false, now.saturating_sub(2 * 86_400)).unwrap();
    crate::usage::record(&root, "p01", true, now).unwrap();
    crate::usage::record(&root, "legacy_removed", false, now).unwrap();
    let before = fs::read_to_string(root.join(crate::usage::FILE_NAME)).unwrap();

    let full = diagnostics::query(&root, "list_prompts", &json!({})).unwrap();
    let res = &full["result"];
    assert_eq!(res["usage_available"], true);
    assert_eq!(res["prompts"].as_array().unwrap().len(), 2);
    assert_eq!(res["prompts"][0]["id"], "p01");
    assert_eq!(res["prompts"][0]["stage_name"], "需求");
    assert_eq!(res["prompts"][0]["body"], "先对齐目标。");
    assert_eq!(res["prompts"][0]["usage"]["total"], 2);
    assert_eq!(res["prompts"][0]["usage"]["composed"], 1);
    assert_eq!(res["prompts"][0]["usage"]["uses_7d"], 2);
    assert_eq!(res["prompts"][1]["usage"]["total"], 0);
    assert_eq!(res["retired_usage"].as_array().unwrap().len(), 1);
    assert_eq!(res["retired_usage"][0]["id"], "legacy_removed");

    let filtered = diagnostics::query(&root, "list_prompts", &json!({"stage": 1, "include_body": false})).unwrap();
    assert_eq!(filtered["result"]["prompts"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["result"]["prompts"][0]["id"], "p06");
    assert!(filtered["result"]["prompts"][0].get("body").is_none());

    assert!(diagnostics::query(&root, "list_prompts", &json!({"stage": 3})).is_err());
    assert!(diagnostics::query(&root, "list_prompts", &json!({"include_body": "yes"})).is_err());
    assert_eq!(fs::read_to_string(root.join(crate::usage::FILE_NAME)).unwrap(), before);

    // 损坏统计文件时优雅降级返回词库，不修改坏文件
    fs::write(root.join(crate::usage::FILE_NAME), "{corrupt").unwrap();
    let degraded = diagnostics::query(&root, "list_prompts", &json!({})).unwrap();
    assert_eq!(degraded["result"]["usage_available"], false);
    assert_eq!(degraded["result"]["prompts"].as_array().unwrap().len(), 2);
    assert_eq!(fs::read_to_string(root.join(crate::usage::FILE_NAME)).unwrap(), "{corrupt");

    let _ = fs::remove_dir_all(root);
}
